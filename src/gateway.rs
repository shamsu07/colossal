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
//! goes out as `Idempotency-Key`. Register only endpoints that atomically deduplicate this key
//! and return the original result for as long as an outstanding call can be recovered.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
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

/// The runtime must be able to journal any result we accept.
const MAX_BODY: usize = 8 << 20;
const MAX_RESULT: usize = 16 + 1 + 8 + MAX_BODY;
/// How long one call may take, sending included.
const CALL_TIME: Duration = Duration::from_secs(30);
/// A gateway answers every call within `CALL_TIME`, made or failed, so one that takes longer has
/// stopped.
const ANSWER_TIME: Duration = CALL_TIME.saturating_add(Duration::from_secs(5));
/// One thread per active call. A tenant can't occupy all of them.
const MAX_ACTIVE: usize = 64;
// Reserve the largest legal reply before sending. Completed bodies that have
// not reached a partition use the same space as calls still on the wire.
const MAX_REPLY_BYTES: usize = MAX_ACTIVE * MAX_BODY;
const PER_TENANT: usize = 16;
const MAX_PENDING: usize = 256;
const MAX_PENDING_BYTES: usize = 64 << 20;

/// Makes agents' calls beside the caller's loop, in a gateway process per tenant that holds only
/// that tenant's endpoints.
pub struct Gateways {
    program: PathBuf,
    /// Each tenant's endpoints, as its gateway is sent them.
    endpoints: HashMap<TenantId, Vec<u8>>,
    running: HashMap<TenantId, Child>,
    /// A call retains its slot and key until its result is collected.
    pending: HashMap<CallId, Call>,
    pending_bytes: usize,
    out: HashMap<CallId, (TenantId, Instant)>,
    queued: VecDeque<CallId>,
    results: Vec<(CallId, Result<Vec<u8>>)>,
}

impl Gateways {
    /// Gateways run `program`, the `colossal` program, as `colossal gateway`.
    pub fn new(program: &Path) -> Self {
        Self {
            program: program.to_path_buf(),
            endpoints: HashMap::new(),
            running: HashMap::new(),
            pending: HashMap::new(),
            pending_bytes: 0,
            out: HashMap::new(),
            queued: VecDeque::new(),
            results: Vec::new(),
        }
    }

    /// Lets `tenant`'s agents call `name`, which the gateway POSTs to `url` with `credential` as a
    /// bearer token. It must atomically deduplicate `Idempotency-Key` and return the original
    /// result throughout the recovery window. Use HTTPS, or loopback HTTP in tests. Register
    /// all endpoints before starting calls.
    pub fn add_endpoint(&mut self, tenant: TenantId, name: &str, url: &str, credential: &str) {
        let endpoints = self.endpoints.entry(tenant).or_default();
        for field in [name, url, credential] {
            put_bytes(endpoints, field.as_bytes());
        }
    }

    /// Adds the endpoints in `lines`, each a tenant, name, URL and credential separated by tabs,
    /// as [`Gateways::add_endpoint`] does. A line that is malformed, repeats a tenant's name or has
    /// a URL no gateway would call is an error that gives only its number, since it may hold a
    /// credential.
    pub fn add_endpoints(&mut self, lines: &str) -> Result<()> {
        let mut seen = HashSet::new();
        for (number, line) in lines.lines().enumerate() {
            if line.is_empty() {
                continue;
            }
            let invalid = || {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid or duplicate endpoint on line {}", number + 1),
                )
            };
            let fields: Vec<_> = line.split('\t').collect();
            let [tenant, name, url, credential] = fields.as_slice() else {
                return Err(invalid().into());
            };
            let tenant = TenantId(tenant.parse().map_err(|_| invalid())?);
            if fields
                .iter()
                .any(|field| field.is_empty() || field.chars().any(char::is_control))
                || !seen.insert((tenant, *name))
                || secure_uri(url).is_none()
            {
                return Err(invalid().into());
            }
            self.add_endpoint(tenant, name, url, credential);
        }
        Ok(())
    }

    /// Remaining call slots, including those that can queue. Even when a slot is available,
    /// a request that would take all pending requests over 64 MiB gets [`Error::Busy`].
    pub fn capacity(&self) -> usize {
        MAX_PENDING - self.pending.len()
    }

    /// Sends or queues a call once until its result is collected. Busy means this call was
    /// not admitted. Calling again after collection can send the request again.
    pub fn start(&mut self, call: Call) -> Result<()> {
        self.start_reserving(call, 0, 0)
    }

    /// Completed calls waiting for partition space still own both bodies.
    pub(crate) fn start_reserving(
        &mut self,
        call: Call,
        retained_requests: usize,
        retained_replies: usize,
    ) -> Result<()> {
        if let Some(previous) = self.pending.get(&call.id) {
            if previous != &call {
                return Err(Error::CallFailed("conflicting call id".into()));
            }
            return Ok(());
        }
        let bytes = call.request.len();
        if bytes > MAX_BODY {
            return Err(Error::CallFailed("request exceeds 8 MiB".into()));
        }
        let room = (MAX_PENDING_BYTES - self.pending_bytes).saturating_sub(retained_requests);
        if self.capacity() == 0 || bytes > room {
            return Err(Error::Busy);
        }
        let id = call.id;
        self.pending_bytes += bytes;
        if !self.endpoints.contains_key(&call.tenant) {
            self.results.push((id, Err(Failure::Missing.error())));
            self.pending.insert(id, call);
            return Ok(());
        }
        self.queued.push_back(id);
        self.pending.insert(id, call);
        if let Err(error) = self.dispatch(retained_replies) {
            // The new call was last in the queue. A startup error leaves it undispatched.
            self.queued.retain(|queued| *queued != id);
            self.pending.remove(&id);
            self.pending_bytes -= bytes;
            return Err(error);
        }
        Ok(())
    }

    /// Waits until a call out returns or its gateway stops answering, and returns the results so
    /// far. A failed call may still have run. Retry only while the provider honors its key.
    pub fn wait(&mut self) -> Result<Vec<(Call, Result<Vec<u8>>)>> {
        while self.results.is_empty() {
            self.dispatch(0)?;
            let Some(deadline) = self.deadline() else {
                break;
            };
            let left = deadline.saturating_duration_since(Instant::now());
            let left = Timespec::try_from(left).map_err(io::Error::other)?;
            let mut pipes: Vec<_> = self.poll_fds().collect();
            match event::poll(&mut pipes, Some(&left)) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(err) => return Err(io::Error::from(err).into()),
            }
            self.pump();
        }
        Ok(self.take_results())
    }

    pub(crate) fn take_results(&mut self) -> Vec<(Call, Result<Vec<u8>>)> {
        mem::take(&mut self.results)
            .into_iter()
            .map(|(id, result)| {
                let call = self.pending.remove(&id).expect("a result owns its slot");
                self.pending_bytes -= call.request.len();
                (call, result)
            })
            .collect()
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
    /// stopped answering. Collect replies before dispatching more work.
    pub(crate) fn pump(&mut self) {
        let now = Instant::now();
        let mut broken = Vec::new();
        for (tenant, gateway) in &mut self.running {
            let answered = gateway.exchange(MAX_RESULT).and_then(|frames| {
                for frame in frames {
                    let (id, result) = decode_result(&frame)?;
                    if self.out.get(&id).is_none_or(|(owner, _)| owner != tenant) {
                        return Err(Error::Corrupt("gateway: unexpected call id".into()));
                    }
                    self.out.remove(&id);
                    self.results.push((id, result));
                }
                Ok(())
            });
            if answered.is_err() {
                broken.push(*tenant);
            }
        }
        let late = self.out.values().filter(|(_, deadline)| *deadline <= now);
        broken.extend(late.map(|(tenant, _)| *tenant));
        broken.sort_unstable();
        broken.dedup();
        for tenant in broken {
            // It may be compromised, so it makes nothing more.
            self.running.remove(&tenant);
            let failed = self.out.extract_if(|_, (owner, _)| *owner == tenant);
            self.results.extend(
                failed.map(|(id, _)| (id, Err(Error::CallFailed("the gateway stopped".into())))),
            );
        }
    }

    pub(crate) fn dispatch(&mut self, retained_replies: usize) -> Result<()> {
        debug_assert!(self.results.iter().all(|(_, reply)| reply.is_err()));
        let limit = MAX_REPLY_BYTES.saturating_sub(retained_replies) / MAX_BODY;
        if self.queued.is_empty() || self.out.len() >= limit {
            return Ok(());
        }
        let mut active: HashMap<TenantId, usize> = HashMap::new();
        for (tenant, _) in self.out.values() {
            *active.entry(*tenant).or_default() += 1;
        }
        for _ in 0..self.queued.len() {
            if self.out.len() >= limit {
                break;
            }
            let id = self.queued[0];
            let call = &self.pending[&id];
            if active.get(&call.tenant) == Some(&PER_TENANT) {
                self.queued.rotate_left(1);
                continue;
            }
            if self.running.len() == MAX_ACTIVE && !self.running.contains_key(&call.tenant) {
                self.running.retain(|tenant, _| active.contains_key(tenant));
            }
            let gateway = match self.running.entry(call.tenant) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let mut gateway = Child::start(Command::new(&self.program).arg("gateway"))?;
                    gateway.send(&self.endpoints[&call.tenant]);
                    entry.insert(gateway)
                }
            };
            let mut request = id.0.to_le_bytes().to_vec();
            put_bytes(&mut request, &call.request);
            gateway.send(&request);
            self.queued.pop_front();
            *active.entry(call.tenant).or_default() += 1;
            self.out
                .insert(id, (call.tenant, Instant::now() + ANSWER_TIME));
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

/// Only these codes may escape into the node's logs. The HTTP library's error and a provider's
/// error page may both contain a URL, credentials, or part of an agent's request.
enum Failure {
    Missing,
    Insecure,
    Provider,
    Oversized,
    Unavailable,
}

impl Failure {
    fn error(self) -> Error {
        let reason = match self {
            Self::Missing => "no configured endpoint",
            Self::Insecure => "invalid or insecure endpoint",
            Self::Provider => "provider outcome unknown",
            Self::Oversized => "provider response exceeds 8 MiB",
            Self::Unavailable => "gateway thread unavailable",
        };
        Error::CallFailed(reason.into())
    }
}

/// How a call went, after its id in a gateway's answer: the body follows `OK`, and the rest are
/// [`Failure`]s.
mod code {
    pub(super) const OK: u8 = 0;
    pub(super) const MISSING: u8 = 1;
    pub(super) const INSECURE: u8 = 2;
    pub(super) const PROVIDER: u8 = 3;
    pub(super) const OVERSIZED: u8 = 4;
    pub(super) const UNAVAILABLE: u8 = 5;
}

fn decode_result(frame: &[u8]) -> Result<(CallId, Result<Vec<u8>>)> {
    let mut frame = Reader(frame);
    let id = CallId(frame.u128()?);
    let result = match frame.byte()? {
        code::OK => Ok(frame.bytes()?.to_vec()),
        code::MISSING => Err(Failure::Missing.error()),
        code::INSECURE => Err(Failure::Insecure.error()),
        code::PROVIDER => Err(Failure::Provider.error()),
        code::OVERSIZED => Err(Failure::Oversized.error()),
        code::UNAVAILABLE => Err(Failure::Unavailable.error()),
        _ => return Err(Error::Corrupt("gateway: unknown result".into())),
    };
    if !frame.0.is_empty() {
        return Err(Error::Corrupt("gateway: trailing result data".into()));
    }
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
            let request = match read_frame(&mut requests, 16 + 8 + MAX_BODY as u64) {
                Ok(request) => request,
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(err) => return Err(err.into()),
            };
            let mut request = Reader(&request);
            let id = CallId(request.u128()?);
            let body = request.bytes()?.to_vec();
            let gateway = &gateway;
            let thread = thread::Builder::new();
            let made = thread.spawn_scoped(scope, move || answer(id, gateway.call(id, &body)));
            if made.is_err() {
                answer(id, Err(Failure::Unavailable));
            }
        }
    })
}

fn answer(id: CallId, result: Result<Vec<u8>, Failure>) {
    let mut frame = id.0.to_le_bytes().to_vec();
    match result {
        Ok(body) => {
            frame.push(code::OK);
            put_bytes(&mut frame, &body);
        }
        Err(Failure::Missing) => frame.push(code::MISSING),
        Err(Failure::Insecure) => frame.push(code::INSECURE),
        Err(Failure::Provider) => frame.push(code::PROVIDER),
        Err(Failure::Oversized) => frame.push(code::OVERSIZED),
        Err(Failure::Unavailable) => frame.push(code::UNAVAILABLE),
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
    fn call(&self, id: CallId, request: &[u8]) -> Result<Vec<u8>, Failure> {
        let (name, body) = match request.iter().position(|&byte| byte == b'\n') {
            Some(newline) => (&request[..newline], &request[newline + 1..]),
            None => (request, &[][..]),
        };
        let endpoint = self.endpoints.get(name).ok_or(Failure::Missing)?;
        let uri = secure_uri(&endpoint.url).ok_or(Failure::Insecure)?;
        let mut response = self
            .http
            .post(uri)
            .header("Authorization", format!("Bearer {}", endpoint.credential))
            .header("Idempotency-Key", id.to_string())
            .send(body)
            .map_err(|_| Failure::Provider)?;
        if !response.status().is_success() {
            return Err(Failure::Provider);
        }
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_BODY as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Failure::Provider)?;
        if bytes.len() > MAX_BODY {
            return Err(Failure::Oversized);
        }
        Ok(bytes)
    }
}

/// `url` parsed, if a credential may be sent there: over HTTPS, or to this host.
fn secure_uri(url: &str) -> Option<ureq::http::Uri> {
    let uri: ureq::http::Uri = url.parse().ok()?;
    matches!(
        (uri.scheme_str(), uri.host()),
        (Some("https"), Some(_)) | (Some("http"), Some("localhost" | "127.0.0.1" | "[::1]"))
    )
    .then_some(uri)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentId;

    #[test]
    fn retained_requests_and_pending_calls_share_one_byte_budget() {
        let mut gateways = Gateways::new(Path::new("unused"));
        let call = |id| Call {
            agent: AgentId(1),
            tenant: TenantId(1),
            id: CallId(id),
            request: vec![1],
        };
        let retained = MAX_PENDING_BYTES - 1;
        gateways.start_reserving(call(1), retained, 0).unwrap();
        assert!(matches!(
            gateways.start_reserving(call(2), retained, 0),
            Err(Error::Busy)
        ));
        assert_eq!(gateways.capacity(), MAX_PENDING - 1);
        gateways.start_reserving(call(2), retained - 1, 0).unwrap();
        assert_eq!(gateways.capacity(), MAX_PENDING - 2);
    }

    #[test]
    fn a_queued_call_waits_for_room_for_its_largest_possible_reply() {
        let dir = tempfile::tempdir().unwrap();
        let mut gateways = Gateways::new(&dir.path().join("missing-gateway"));
        let tenant = TenantId(1);
        gateways.add_endpoint(tenant, "lookup", "http://127.0.0.1/", "");
        let call = Call {
            agent: AgentId(1),
            tenant,
            id: CallId(2),
            request: b"lookup".to_vec(),
        };
        gateways
            .out
            .insert(CallId(1), (tenant, Instant::now() + ANSWER_TIME));
        let full = MAX_REPLY_BYTES - 2 * MAX_BODY + 1;
        gateways.start_reserving(call, 0, full).unwrap();
        assert_eq!(gateways.queued, [CallId(2)]);
        gateways.dispatch(full).unwrap();
        assert!(gateways.running.is_empty());
        // Freeing one byte permits startup. The missing executable makes the
        // attempt observable without issuing a provider request.
        assert!(matches!(
            gateways.dispatch(full - 1),
            Err(Error::Io(err)) if err.kind() == io::ErrorKind::NotFound
        ));
        assert_eq!(gateways.queued, [CallId(2)]);
    }
}
