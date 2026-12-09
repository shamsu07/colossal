//! Makes agents' external calls in a gateway process per tenant, which holds that tenant's URLs
//! and credentials and nothing else of the node's (L5-D8). Agents never see them either.
//!
//! The node never waits on a call: it sends calls to the gateway and polls for their results, as
//! it does for workers' answers. A gateway makes each call on a thread of its own, since a call
//! mostly waits on the network, and answers it by id as soon as it returns.
//!
//! Before it takes its endpoints, a gateway locks itself down (see `sandbox`): it may connect out
//! over IP and resolve names, but it can open no other file and reach no Unix socket. So a server
//! whose response takes a gateway over gets one tenant's credentials, never the journal or another
//! tenant's.
//!
//! A request is an endpoint name, optionally followed by a newline and a body to POST. The call id
//! goes out as `Idempotency-Key`, so a server that honours it runs a repeated call once.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{fmt, io, mem, thread};

use rustix::event::{self, PollFd, Timespec};
use rustix::io::Errno;

use crate::agent::{Call, CallId, TenantId};
use crate::child::Child;
use crate::record::{Reader, put_bytes, read_frame, write_frame};
use crate::sandbox::{Sandbox, lock_down};
use crate::{Error, Result};

/// Bounds what a compromised gateway can make the node allocate.
const MAX_RESULT: usize = 64 << 20;
/// How long one call may take, sending included.
const CALL_TIME: Duration = Duration::from_secs(30);
/// A gateway answers every call within `CALL_TIME`, made or failed, so one that takes longer has
/// stopped.
const ANSWER_TIME: Duration = CALL_TIME.saturating_add(Duration::from_secs(5));
/// Calls a gateway makes at once, each on a thread. The rest wait in the node.
const MAX_CALLS: usize = 256;

/// Makes agents' calls beside the caller's loop, in a gateway process per tenant that holds only
/// that tenant's endpoints.
pub struct Gateways {
    program: PathBuf,
    /// Each tenant's endpoints, as its gateway is sent them.
    endpoints: HashMap<TenantId, Vec<u8>>,
    running: HashMap<TenantId, Child>,
    /// Calls sent, by id, and when their gateway must have answered.
    out: HashMap<CallId, (Call, Instant)>,
    queued: VecDeque<Call>,
    results: Vec<(Call, Result<Vec<u8>>)>,
}

impl Gateways {
    /// Gateways run `program`, the `colossal` program, as `colossal gateway`.
    pub fn new(program: &Path) -> Self {
        Self {
            program: program.to_path_buf(),
            endpoints: HashMap::new(),
            running: HashMap::new(),
            out: HashMap::new(),
            queued: VecDeque::new(),
            results: Vec::new(),
        }
    }

    /// Lets `tenant`'s agents call `name`, which the gateway POSTs to `url` with `credential` as a
    /// bearer token. A gateway already running keeps the endpoints it started with.
    pub fn add_endpoint(&mut self, tenant: TenantId, name: &str, url: &str, credential: &str) {
        let endpoints = self.endpoints.entry(tenant).or_default();
        for field in [name, url, credential] {
            put_bytes(endpoints, field.as_bytes());
        }
    }

    /// Sends `call` to its tenant's gateway, starting one if needed, or queues it while that
    /// gateway makes as many calls as it may. A call already out isn't sent again. Fails only if a
    /// gateway doesn't start.
    pub fn start(&mut self, call: Call) -> Result<()> {
        if !self.out.contains_key(&call.id) {
            self.queued.push_back(call);
        }
        self.dispatch()
    }

    /// Waits until a call out returns or its gateway stops answering, and returns the results so
    /// far. A failed call may still have run, and retrying it is safe because it keeps its id.
    pub fn wait(&mut self) -> Result<Vec<(Call, Result<Vec<u8>>)>> {
        while self.results.is_empty()
            && let Some(deadline) = self.deadline()
        {
            let left = deadline.saturating_duration_since(Instant::now());
            let left = Timespec::try_from(left).map_err(io::Error::other)?;
            let mut pipes: Vec<_> = self.poll_fds().collect();
            match event::poll(&mut pipes, Some(&left)) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(err) => return Err(io::Error::from(err).into()),
            }
            self.pump()?;
        }
        Ok(self.take_results())
    }

    pub(crate) fn take_results(&mut self) -> Vec<(Call, Result<Vec<u8>>)> {
        mem::take(&mut self.results)
    }

    /// The pipes to poll for calls to move along, and for gateways that go away.
    pub(crate) fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        self.running.values().flat_map(Child::poll_fds)
    }

    /// When the next call out runs out of time.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.out.values().map(|(_, deadline)| *deadline).min()
    }

    /// Moves calls along as far as their pipes allow now, and gives up on gateways that broke or
    /// stopped answering. Fails as [`Gateways::start`] does.
    pub(crate) fn pump(&mut self) -> Result<()> {
        let now = Instant::now();
        let mut broken = Vec::new();
        for (tenant, gateway) in &mut self.running {
            let answered = gateway.exchange(MAX_RESULT).and_then(|frames| {
                for frame in frames {
                    let (id, result) = decode_result(&frame)?;
                    if let Some((call, _)) = self.out.remove(&id) {
                        self.results.push((call, result));
                    }
                }
                Ok(())
            });
            if answered.is_err() {
                broken.push(*tenant);
            }
        }
        let late = self.out.values().filter(|(_, deadline)| *deadline <= now);
        broken.extend(late.map(|(call, _)| call.tenant));
        for tenant in broken {
            // It may be compromised, so it makes nothing more.
            self.running.remove(&tenant);
            let failed = self.out.extract_if(|_, (call, _)| call.tenant == tenant);
            self.results.extend(failed.map(|(_, (call, _))| {
                (call, Err(Error::CallFailed("the gateway stopped".into())))
            }));
        }
        self.dispatch()
    }

    fn dispatch(&mut self) -> Result<()> {
        let mut making: HashMap<TenantId, usize> = HashMap::new();
        for (call, _) in self.out.values() {
            *making.entry(call.tenant).or_default() += 1;
        }
        for call in mem::take(&mut self.queued) {
            let making = making.entry(call.tenant).or_default();
            if *making == MAX_CALLS {
                self.queued.push_back(call);
                continue;
            }
            let gateway = match self.running.entry(call.tenant) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let mut gateway = Child::start(Command::new(&self.program).arg("gateway"))?;
                    gateway.send(self.endpoints.get(&call.tenant).map_or(&[], Vec::as_slice));
                    entry.insert(gateway)
                }
            };
            let mut request = call.id.0.to_le_bytes().to_vec();
            put_bytes(&mut request, &call.request);
            gateway.send(&request);
            *making += 1;
            self.out
                .insert(call.id, (call, Instant::now() + ANSWER_TIME));
        }
        Ok(())
    }
}

impl fmt::Debug for Gateways {
    // Counts only: URLs and credentials stay out of logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gateways")
            .field("program", &self.program)
            .field("running", &self.running.len())
            .field("out", &self.out.len())
            .field("queued", &self.queued.len())
            .finish_non_exhaustive()
    }
}

fn decode_result(frame: &[u8]) -> Result<(CallId, Result<Vec<u8>>)> {
    let mut frame = Reader(frame);
    let id = CallId(frame.u128()?);
    let result = match frame.byte()? {
        0 => Ok(frame.bytes()?.to_vec()),
        1 => Err(Error::CallFailed(frame.string()?)),
        _ => return Err(Error::Corrupt("gateway: unknown result".into())),
    };
    Ok((id, result))
}

/// Runs this process as a tenant's gateway: takes the tenant's endpoints, then makes the calls the
/// node sends on stdin, each on a thread of its own, and answers each on stdout as it returns,
/// until stdin closes.
pub fn serve_gateway() -> Result<()> {
    lock_down(Sandbox::Gateway)?;
    write_frame(&mut io::stdout().lock(), &[])?;
    let mut requests = io::stdin().lock();
    let gateway = Gateway::new(Reader(&read_frame(&mut requests, u64::MAX)?))?;
    thread::scope(|scope| {
        loop {
            let request = match read_frame(&mut requests, u64::MAX) {
                Ok(request) => request,
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(err) => return Err(err.into()),
            };
            let mut request = Reader(&request);
            let id = CallId(request.u128()?);
            let body = request.bytes()?.to_vec();
            let gateway = &gateway;
            let thread = thread::Builder::new();
            let made = thread.spawn_scoped(scope, move || answer(id, &gateway.call(id, &body)));
            if let Err(err) = made {
                answer(id, &Err(err.into()));
            }
        }
    })
}

fn answer(id: CallId, result: &Result<Vec<u8>>) {
    let mut frame = id.0.to_le_bytes().to_vec();
    match result {
        Ok(body) => {
            frame.push(0);
            put_bytes(&mut frame, body);
        }
        Err(err) => {
            frame.push(1);
            put_bytes(&mut frame, err.to_string().as_bytes());
        }
    }
    // If the node has gone, nothing waits for the answer.
    let _ = write_frame(&mut io::stdout().lock(), &frame);
}

/// A tenant's endpoints, inside its gateway.
struct Gateway {
    http: ureq::Agent,
    endpoints: HashMap<Vec<u8>, Endpoint>,
}

struct Endpoint {
    url: String,
    /// A bearer token.
    credential: String,
}

impl Gateway {
    fn new(mut endpoints: Reader<'_>) -> Result<Self> {
        // Never follow a redirect: a server must not steer a credential elsewhere.
        let config = ureq::Agent::config_builder()
            .max_redirects(0)
            .timeout_global(Some(CALL_TIME))
            .build();
        let mut gateway = Self {
            http: config.into(),
            endpoints: HashMap::new(),
        };
        while !endpoints.0.is_empty() {
            let name = endpoints.bytes()?.to_vec();
            let endpoint = Endpoint {
                url: endpoints.string()?,
                credential: endpoints.string()?,
            };
            gateway.endpoints.insert(name, endpoint);
        }
        Ok(gateway)
    }

    /// Returns the response body.
    fn call(&self, id: CallId, request: &[u8]) -> Result<Vec<u8>> {
        let (name, body) = match request.iter().position(|&byte| byte == b'\n') {
            Some(newline) => (&request[..newline], &request[newline + 1..]),
            None => (request, &[][..]),
        };
        let endpoint = self.endpoints.get(name).ok_or_else(|| {
            Error::CallFailed(format!("no endpoint {:?}", String::from_utf8_lossy(name)))
        })?;
        let failed = |err: ureq::Error| Error::CallFailed(err.to_string());
        let mut response = self
            .http
            .post(&endpoint.url)
            .header("Authorization", format!("Bearer {}", endpoint.credential))
            .header("Idempotency-Key", id.to_string())
            .send(body)
            .map_err(failed)?;
        response.body_mut().read_to_vec().map_err(failed)
    }
}
