//! Makes agents' external calls in a gateway process per tenant, which holds that tenant's URLs
//! and credentials and nothing else of the node's (L5-D8). Agents never see them either.
//!
//! The node never waits on a call: it sends calls to the gateway and polls for their results, as
//! it does for workers' answers. A gateway that stops is replaced, and the calls it had are made once
//! more, with the same ids. Those that a second gateway stops with have failed.
//!
//! A request is an endpoint name, optionally followed by a newline and a body to POST. The call id
//! goes out as `Idempotency-Key`. An endpoint must atomically deduplicate this key and return the
//! original result for as long as an outstanding call can be recovered. One that doesn't is a once
//! endpoint: its calls are tried again only if the provider can't have acted, and a call that it may
//! have acted on without saying so ends with [`Error::OutcomeUnknown`].

mod preview;
mod process;

pub use preview::Preview;
pub use process::serve_gateway;

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{fmt, io, mem};

use rustix::event::{self, PollFd, Timespec};
use rustix::io::Errno;
use rustix::process::{Resource, getrlimit, setrlimit};

use crate::agent::{Call, CallId, TenantId};
use crate::child::Child;
use crate::record::{Reader, put_bytes};
use crate::{Error, Result};

/// The runtime must be able to journal any result we accept.
const MAX_BODY: usize = 8 << 20;
const MAX_RESULT: usize = 16 + 1 + 8 + MAX_BODY;
/// How long one call may take, with all its attempts. A model can take minutes over a long answer, and
/// its provider's SDK waits as long by default.
pub(crate) const CALL_TIME: Duration = Duration::from_mins(10);
/// A gateway answers every call within `CALL_TIME`, made or failed. One that takes this much longer,
/// while the node reads what it says, has stopped.
pub(crate) const GRACE: Duration = Duration::from_secs(5);
/// Calls from `start` until their results are collected, on the way and queued.
const MAX_PENDING: usize = 1_024;
const MAX_PENDING_BYTES: usize = 64 << 20;
/// A tenant's calls on the way, each on a thread of its gateway. A tenant can't take all the slots.
pub(crate) const PER_TENANT: usize = 256;
/// Past this many gateways, starting one stops those that are idle.
const MAX_IDLE: usize = 64;
/// Replies the node may hold, those for a busy partition included, before it stops reading more.
const MAX_REPLY_BYTES: usize = 512 << 20;
/// Enough for a node's 1,024 connections and the two pipes of each of 1,024 gateways, and for a
/// gateway's connections, in use and idle, and its lookups of names. Systems often start a process
/// with 256 or 1,024, and let it ask for more.
const OPEN_FILES: u64 = 4_096;

/// Makes agents' calls beside the caller's loop, in a gateway process per tenant that holds only
/// that tenant's endpoints.
pub struct Gateways {
    program: PathBuf,
    /// Each tenant's endpoints, as its gateway is sent them.
    endpoints: HashMap<TenantId, Vec<u8>>,
    /// The kind of each endpoint, by its tenant and name.
    kinds: HashMap<TenantId, HashMap<Vec<u8>, Kind>>,
    running: HashMap<TenantId, Running>,
    /// A call retains its slot and key until its result is collected.
    pending: HashMap<CallId, Pending>,
    pending_bytes: usize,
    /// Calls that wait for their tenant to have fewer on the way. Few tenants can be at that limit,
    /// so a turn of the caller's loop costs little however many calls wait.
    queued: HashMap<TenantId, VecDeque<CallId>>,
    results: Vec<(CallId, Result<Vec<u8>>)>,
    /// What calls to streaming endpoints have received since the last look.
    parts: Vec<(CallId, Preview)>,
    /// The bytes of replies collected that their partitions have yet to take.
    retained: usize,
}

/// What sending a call again to an endpoint does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Nothing, since it knows the call's key.
    Idempotent,
    /// It may act again.
    Once,
}

struct Pending {
    call: Call,
    kind: Kind,
    /// Whether a gateway has stopped with it.
    retry: bool,
}

/// A tenant's gateway, and the calls it makes.
struct Running {
    child: Child,
    /// Each call out and when it was sent, the oldest first.
    out: VecDeque<(CallId, Instant)>,
    /// When the node last had no room to read its answers.
    unread: Instant,
}

impl Running {
    fn start(program: &Path, endpoints: &[u8]) -> Result<Self> {
        let mut child = Child::start(Command::new(program).arg("gateway"))?;
        child.send(endpoints);
        Ok(Self {
            child,
            out: VecDeque::new(),
            unread: Instant::now(),
        })
    }

    fn send(&mut self, id: CallId, request: &[u8]) {
        let mut frame = id.0.to_le_bytes().to_vec();
        put_bytes(&mut frame, request);
        self.child.send(&frame);
        self.out.push_back((id, Instant::now()));
    }

    /// Adds what it has answered since to `answers`, and what it has of other answers to `parts`. An
    /// error means that it broke.
    fn exchange(
        &mut self,
        answers: &mut Vec<(CallId, Result<Vec<u8>, Failure>)>,
        parts: &mut Vec<(CallId, Preview)>,
    ) -> Result<()> {
        for frame in self.child.exchange(MAX_RESULT)? {
            let (id, said) = decode(&frame)?;
            let at = self.out.iter().position(|(out, _)| *out == id);
            let at = at.ok_or_else(|| Error::Corrupt("gateway: unexpected call id".into()))?;
            match said {
                Said::Part(part) => parts.push((id, part)),
                Said::Result(result) => {
                    self.out.remove(at);
                    answers.push((id, result));
                }
            }
        }
        Ok(())
    }

    /// When to give up on it.
    fn deadline(&self) -> Option<Instant> {
        let (_, sent) = self.out.front()?;
        Some((*sent + CALL_TIME).max(self.unread) + GRACE)
    }
}

impl Gateways {
    /// Gateways run `program`, the `colossal` program, as `colossal gateway`.
    pub fn new(program: &Path) -> Self {
        Self {
            program: program.to_path_buf(),
            endpoints: HashMap::new(),
            kinds: HashMap::new(),
            running: HashMap::new(),
            pending: HashMap::new(),
            pending_bytes: 0,
            queued: HashMap::new(),
            results: Vec::new(),
            parts: Vec::new(),
            retained: 0,
        }
    }

    /// Lets `tenant`'s agents call `name`, which the gateway POSTs to `url` with `credential` as a
    /// bearer token. It must atomically deduplicate `Idempotency-Key` and return the original
    /// result throughout the recovery window. Use HTTPS, or loopback HTTP in tests. Register
    /// all endpoints before starting calls.
    pub fn add_endpoint(&mut self, tenant: TenantId, name: &str, url: &str, credential: &str) {
        self.add(tenant, [name, url, credential], false, Kind::Idempotent);
    }

    fn add(&mut self, tenant: TenantId, fields: [&str; 3], streams: bool, kind: Kind) {
        let endpoints = self.endpoints.entry(tenant).or_default();
        for field in fields {
            put_bytes(endpoints, field.as_bytes());
        }
        endpoints.push(streams.into());
        endpoints.push((kind == Kind::Once).into());
        let kinds = self.kinds.entry(tenant).or_default();
        kinds.insert(fields[0].into(), kind);
    }

    /// Adds the endpoints in `lines`, each a tenant, name, URL and credential separated by tabs,
    /// as [`Gateways::add_endpoint`] does. Clients of a tenant may watch its replies arrive from an
    /// endpoint with a fifth field, `stream` (see [`Client::preview`](crate::Client::preview)). A
    /// line that is malformed, repeats a tenant's name or has a URL no gateway would call is an
    /// error that gives only its number, since it may hold a credential.
    pub fn add_endpoints(&mut self, lines: &str) -> Result<()> {
        self.add_lines(lines, Kind::Idempotent)
    }

    /// Like [`Gateways::add_endpoints`], for endpoints that would act on a repeated call again. A
    /// [`Node`](crate::Node) sends each call to one at most once, after claiming it in the log, and
    /// a failure that it tells an agent means that the provider did not act. If the provider may
    /// have acted without saying so, the call is held until an operator settles it (see
    /// [`Client::settle`](crate::Client::settle)). A caller without a node must claim a call itself
    /// before it starts it (see [`Runtime::claim_call`](crate::Runtime::claim_call)).
    pub fn add_once_endpoints(&mut self, lines: &str) -> Result<()> {
        self.add_lines(lines, Kind::Once)
    }

    fn add_lines(&mut self, lines: &str, kind: Kind) -> Result<()> {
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
            let (tenant, name, url, credential, streams) = match *fields.as_slice() {
                [tenant, name, url, credential] => (tenant, name, url, credential, false),
                [tenant, name, url, credential, "stream"] => (tenant, name, url, credential, true),
                _ => return Err(invalid().into()),
            };
            let tenant = TenantId(tenant.parse().map_err(|_| invalid())?);
            if fields
                .iter()
                .any(|field| field.is_empty() || field.chars().any(char::is_control))
                || self.kind(tenant, name.as_bytes()).is_some()
                || secure_uri(url).is_none()
            {
                return Err(invalid().into());
            }
            self.add(tenant, [name, url, credential], streams, kind);
        }
        Ok(())
    }

    fn kind(&self, tenant: TenantId, name: &[u8]) -> Option<Kind> {
        self.kinds.get(&tenant)?.get(name).copied()
    }

    /// Whether `call` must be claimed before it starts (see [`Gateways::add_once_endpoints`]).
    pub(crate) fn sends_once(&self, call: &Call) -> bool {
        let (name, _) = split_request(&call.request);
        self.kind(call.tenant, name) == Some(Kind::Once)
    }

    /// Remaining call slots, including those that can queue. Even when a slot is available,
    /// a request that would take all pending requests over 64 MiB gets [`Error::Busy`].
    pub fn capacity(&self) -> usize {
        MAX_PENDING - self.pending.len()
    }

    /// Sends or queues a call once until its result is collected. Busy means this call was
    /// not admitted. Calling again after collection can send the request again.
    pub fn start(&mut self, call: Call) -> Result<()> {
        self.start_beside(call, 0)
    }

    /// How many bytes the next call's request may have beside `retained` (see
    /// [`Gateways::start_beside`]).
    pub(crate) fn request_room(&self, retained: usize) -> usize {
        (MAX_PENDING_BYTES - self.pending_bytes).saturating_sub(retained)
    }

    /// How many calls `tenant` has on the way.
    pub(crate) fn calls_out(&self, tenant: TenantId) -> usize {
        self.running
            .get(&tenant)
            .map_or(0, |gateway| gateway.out.len())
    }

    /// Starts `call` beside `retained` bytes of requests whose results wait for partition space.
    pub(crate) fn start_beside(&mut self, call: Call, retained: usize) -> Result<()> {
        if let Some(previous) = self.pending.get(&call.id) {
            if previous.call != call {
                return Err(Error::CallFailed("conflicting call id".into()));
            }
            return Ok(());
        }
        let bytes = call.request.len();
        if bytes > MAX_BODY {
            return Err(Error::CallFailed("request exceeds 8 MiB".into()));
        }
        if self.capacity() == 0 || bytes > self.request_room(retained) {
            return Err(Error::Busy);
        }
        let (id, tenant) = (call.id, call.tenant);
        let (name, _) = split_request(&call.request);
        let kind = self.kind(tenant, name);
        let pending = Pending {
            call,
            kind: kind.unwrap_or(Kind::Idempotent),
            retry: false,
        };
        self.pending_bytes += bytes;
        self.pending.insert(id, pending);
        if kind.is_none() {
            self.results.push((id, Err(Failure::Missing.error())));
            return Ok(());
        }
        self.queued.entry(tenant).or_default().push_back(id);
        if let Err(error) = self.dispatch() {
            // The new call was last in its queue. A startup error leaves it undispatched.
            if let Some(queued) = self.queued.get_mut(&tenant) {
                queued.retain(|queued| *queued != id);
            }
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
            self.dispatch()?;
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
            self.parts.clear();
        }
        Ok(self.take_results())
    }

    /// What calls have received of their replies since the last time.
    pub(crate) fn take_parts(&mut self) -> Vec<(CallId, Preview)> {
        mem::take(&mut self.parts)
    }

    pub(crate) fn take_results(&mut self) -> Vec<(Call, Result<Vec<u8>>)> {
        mem::take(&mut self.results)
            .into_iter()
            .map(|(id, result)| {
                let Pending { call, .. } =
                    self.pending.remove(&id).expect("a result owns its slot");
                self.pending_bytes -= call.request.len();
                (call, result)
            })
            .collect()
    }

    /// Notes how many bytes of the replies collected wait for partition space.
    pub(crate) fn retain(&mut self, replies: usize) {
        self.retained = replies;
    }

    /// The pipes to poll for calls to move along, and for gateways that go away. None while the
    /// node has no room for replies.
    pub(crate) fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        let gateways = (self.retained < MAX_REPLY_BYTES).then_some(&self.running);
        gateways
            .into_iter()
            .flat_map(HashMap::values)
            .flat_map(|gateway| gateway.child.poll_fds())
    }

    /// When the next gateway runs out of time.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.running.values().filter_map(Running::deadline).min()
    }

    /// Moves calls along as far as their pipes allow now, and gives up on gateways that broke or
    /// stopped answering. Collect replies before dispatching more work.
    pub(crate) fn pump(&mut self) {
        let now = Instant::now();
        let mut held = self.retained;
        let mut broken = Vec::new();
        for (tenant, gateway) in &mut self.running {
            if held >= MAX_REPLY_BYTES {
                gateway.unread = now;
                continue;
            }
            let mut answers = Vec::new();
            let exchanged = gateway.exchange(&mut answers, &mut self.parts);
            let replies = answers.iter().flat_map(|(_, result)| result);
            held += replies.map(Vec::len).sum::<usize>();
            self.results.extend(answers.into_iter().map(|(id, result)| {
                let kind = self.pending[&id].kind;
                let result = result.map_err(|failure| match (failure, kind) {
                    (Failure::Unknown, Kind::Once) => Error::OutcomeUnknown,
                    (failure, _) => failure.error(),
                });
                (id, result)
            }));
            let late = gateway.deadline().is_some_and(|deadline| deadline <= now);
            if exchanged.is_err() || late {
                broken.push(*tenant);
            }
        }
        for tenant in broken {
            // It may be compromised, so it makes nothing more.
            let gateway = self.running.remove(&tenant).expect("listed above");
            let queued = self.queued.entry(tenant).or_default();
            for (id, _) in gateway.out.into_iter().rev() {
                let pending = self.pending.get_mut(&id).expect("a call out has its slot");
                if pending.kind == Kind::Once {
                    self.results.push((id, Err(Error::OutcomeUnknown)));
                } else if mem::replace(&mut pending.retry, true) {
                    let stopped = Error::CallFailed("the gateway stopped".into());
                    self.results.push((id, Err(stopped)));
                } else {
                    queued.push_front(id);
                }
            }
        }
    }

    /// Sends each tenant's queued calls as far as it has slots.
    pub(crate) fn dispatch(&mut self) -> Result<()> {
        self.queued.retain(|_, queued| !queued.is_empty());
        for (tenant, queued) in &mut self.queued {
            if self.running.len() >= MAX_IDLE && !self.running.contains_key(tenant) {
                self.running.retain(|_, gateway| !gateway.out.is_empty());
            }
            let gateway = match self.running.entry(*tenant) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    entry.insert(Running::start(&self.program, &self.endpoints[tenant])?)
                }
            };
            while gateway.out.len() < PER_TENANT
                && let Some(id) = queued.pop_front()
            {
                gateway.send(id, &self.pending[&id].call.request);
            }
        }
        Ok(())
    }
}

/// Lets this process open `OPEN_FILES`, or as many as the system allows it.
pub(crate) fn raise_open_files() -> io::Result<()> {
    let mut limit = getrlimit(Resource::Nofile);
    let wanted = limit.maximum.unwrap_or(OPEN_FILES).min(OPEN_FILES);
    if limit.current.is_some_and(|current| current < wanted) {
        limit.current = Some(wanted);
        setrlimit(Resource::Nofile, limit)?;
    }
    Ok(())
}

impl fmt::Debug for Gateways {
    // Counts only: URLs and credentials stay out of logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gateways")
            .field("program", &self.program)
            .field("running", &self.running.len())
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

/// Only these codes may escape into the node's logs. The HTTP library's error and a provider's
/// error page may both contain a URL, credentials, or part of an agent's request.
enum Failure {
    Missing,
    Insecure,
    /// No attempt got as far as sending the request.
    Unreachable,
    /// The provider answered with this status, and trying again wouldn't change it.
    Refused(u16),
    /// An attempt may have reached the provider, and trying again won't tell, or time ran out.
    Unknown,
    Oversized,
    Unavailable,
}

impl Failure {
    fn error(self) -> Error {
        Error::CallFailed(match self {
            Self::Missing => "no configured endpoint".into(),
            Self::Insecure => "invalid or insecure endpoint".into(),
            Self::Unreachable => "provider could not be reached".into(),
            Self::Refused(status) => format!("refused with status {status}"),
            Self::Unknown => "provider outcome unknown".into(),
            Self::Oversized => "provider response exceeds 8 MiB".into(),
            Self::Unavailable => "gateway thread unavailable".into(),
        })
    }
}

/// How a call went, after its id in a gateway's answer: the body follows `OK`, the status follows
/// `REFUSED`, and nothing follows the other [`Failure`]s.
mod code {
    pub(super) const OK: u8 = 0;
    pub(super) const MISSING: u8 = 1;
    pub(super) const INSECURE: u8 = 2;
    pub(super) const UNKNOWN: u8 = 3;
    pub(super) const OVERSIZED: u8 = 4;
    pub(super) const UNAVAILABLE: u8 = 5;
    pub(super) const REFUSED: u8 = 6;
    /// Not how it went, but what it has received since the last part: a [`Preview`](super::Preview).
    pub(super) const PART: u8 = 7;
    pub(super) const UNREACHABLE: u8 = 8;
}

/// What a gateway says of a call.
enum Said {
    Part(Preview),
    Result(Result<Vec<u8>, Failure>),
}

fn decode(frame: &[u8]) -> Result<(CallId, Said)> {
    let mut frame = Reader(frame);
    let id = CallId(frame.u128()?);
    let failed = |failure| Said::Result(Err(failure));
    let said = match frame.byte()? {
        code::OK => Said::Result(Ok(frame.bytes()?.to_vec())),
        code::MISSING => failed(Failure::Missing),
        code::INSECURE => failed(Failure::Insecure),
        code::REFUSED => failed(Failure::Refused(u16::from_le_bytes(frame.array()?))),
        code::UNKNOWN => failed(Failure::Unknown),
        code::OVERSIZED => failed(Failure::Oversized),
        code::UNAVAILABLE => failed(Failure::Unavailable),
        code::UNREACHABLE => failed(Failure::Unreachable),
        code::PART => Said::Part(Preview::decode(&mut frame)?),
        _ => return Err(Error::Corrupt("gateway: unknown result".into())),
    };
    if !frame.0.is_empty() {
        return Err(Error::Corrupt("gateway: trailing result data".into()));
    }
    Ok((id, said))
}

/// The endpoint's name in `request`, and what to POST to it.
fn split_request(request: &[u8]) -> (&[u8], &[u8]) {
    match request.iter().position(|&byte| byte == b'\n') {
        Some(newline) => (&request[..newline], &request[newline + 1..]),
        None => (request, &[]),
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
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::AgentId;

    fn call(id: u128) -> Call {
        Call {
            agent: AgentId(1),
            tenant: TenantId(1),
            id: CallId(id),
            request: vec![1],
        }
    }

    /// Gateways whose program gives `answer`, and then says nothing.
    fn scripted(dir: &Path, answer: &[u8]) -> Gateways {
        let program = dir.join("gateway");
        let mut said = Vec::new();
        put_bytes(&mut said, answer);
        let said: Vec<_> = said.iter().map(|byte| format!("\\{byte:03o}")).collect();
        let script = format!("#!/bin/sh\nprintf '{}'; exec sleep 60\n", said.concat());
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let mut gateways = Gateways::new(&program);
        gateways.add_endpoint(TenantId(1), "lookup", "http://localhost/", "");
        gateways
    }

    #[test]
    fn a_name_belongs_to_one_kind_of_endpoint() {
        let mut gateways = Gateways::new(Path::new("unused"));
        let line = "1\tpay\thttps://example.com/\tkey\n";
        gateways.add_endpoints(line).unwrap();
        assert!(gateways.add_once_endpoints(line).is_err());
        let other = "2\tpay\thttps://example.com/\tkey\n";
        gateways.add_once_endpoints(other).unwrap();
        let pays = |tenant| Call {
            tenant: TenantId(tenant),
            request: b"pay\n100".to_vec(),
            ..call(1)
        };
        assert_eq!(
            [1, 2].map(|id| gateways.sends_once(&pays(id))),
            [false, true]
        );
    }

    #[test]
    fn retained_requests_and_pending_calls_share_one_byte_budget() {
        let mut gateways = Gateways::new(Path::new("unused"));
        let retained = MAX_PENDING_BYTES - 1;
        gateways.start_beside(call(1), retained).unwrap();
        assert!(matches!(
            gateways.start_beside(call(2), retained),
            Err(Error::Busy)
        ));
        assert_eq!(gateways.capacity(), MAX_PENDING - 1);
        gateways.start_beside(call(2), retained - 1).unwrap();
        assert_eq!(gateways.capacity(), MAX_PENDING - 2);
    }

    #[test]
    fn a_node_full_of_replies_leaves_the_next_in_its_pipe_without_blaming_the_gateway() {
        let dir = tempfile::tempdir().unwrap();
        let mut answer = 1_u128.to_le_bytes().to_vec();
        answer.push(code::MISSING);
        let mut gateways = scripted(dir.path(), &answer);
        let lookup = Call {
            request: b"lookup".to_vec(),
            ..call(1)
        };
        gateways.start(lookup).unwrap();
        let gateway = gateways.running.get_mut(&TenantId(1)).unwrap();
        gateway.out[0].1 -= CALL_TIME + GRACE;
        gateway.unread -= GRACE;

        gateways.retain(MAX_REPLY_BYTES);
        gateways.pump();
        assert_eq!(gateways.poll_fds().count(), 0);
        assert!(gateways.take_results().is_empty());
        assert!(gateways.deadline().unwrap() > Instant::now());

        gateways.retain(MAX_REPLY_BYTES - 1);
        let results = gateways.wait().unwrap();
        assert!(
            matches!(
                &results[..],
                [(_, Err(Error::CallFailed(reason)))] if reason == "no configured endpoint"
            ),
            "{results:?}"
        );
    }
}
