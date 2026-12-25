//! A line to a server: at most one connection, for one call at a time.
//!
//! - A connection goes to the very addresses that were checked, right after the name resolved to
//!   them. There is no second look that could bring other ones.
//! - It is known whether a call's request has left. It doesn't begin to after its deadline, but what
//!   began before goes on.
//! - A request is written once. Nothing here sends one again.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use colossal_core::Time;
use serde::{Deserialize, Serialize};
use ureq::config::Config;
use ureq::http::{Request, Response, Uri};
use ureq::tls::TlsConfig;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, NextTimeout, RustlsConnector, Transport,
};
use ureq::{Agent, Body, Error};

use crate::network::Network;

mod socket;

use socket::Socket;

/// The longest head of an answer, which has to fit into the buffer. Node.js takes no longer ones
/// either. Each open call holds a buffer of either size, and with TLS two.
const IN: usize = 16 << 10;
/// A request's address and each of its headers have to fit into it.
const OUT: usize = 16 << 10;
/// How long a connection is kept open for the next call. Servers mostly keep them for longer.
const KEPT: Duration = Duration::from_secs(15);
const MOST_KEPT: usize = 32;

/// How long a call may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patience {
    /// To find the name's addresses, and as long again to connect.
    pub connect: Duration,
    /// Until the provider takes or sends the next byte.
    pub silence: Duration,
    pub whole: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            silence: Duration::from_mins(5),
            whole: Duration::from_hours(1),
        }
    }
}

/// Calls with the same one can share a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Route {
    pub(crate) server: String,
    pub(crate) network: Network,
    pub(crate) patience: Patience,
}

pub(crate) struct Line {
    route: Route,
    agent: Agent,
    exit: Arc<Exit>,
}

/// The lines of a gateway, of which the idle ones are kept.
pub(crate) struct Lines {
    names: Arc<dyn Resolver>,
    trust: TlsConfig,
    tls: Arc<RustlsConnector>,
    idle: Mutex<Vec<Line>>,
}

/// Ends a call from another thread.
#[derive(Default)]
pub(crate) struct Stop(Mutex<Using>);

#[derive(Default)]
enum Using {
    #[default]
    Nothing,
    Line(Agent),
    Stopped,
}

/// The way out of a line, which a request takes once.
#[derive(Debug)]
struct Exit(Mutex<Stage>);

#[derive(Clone, Copy, Debug)]
enum Stage {
    OpenUntil(Time),
    Left,
}

/// The name belongs to an address that the tool may not be at.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("a forbidden address")]
struct Forbidden;

impl Lines {
    /// `trust` says whose certificates count.
    pub(crate) fn new(names: Arc<dyn Resolver>, trust: TlsConfig) -> Self {
        Self {
            names,
            trust,
            tls: Arc::default(),
            idle: Mutex::default(),
        }
    }

    /// One whose connection may have been used before.
    pub(crate) fn take(&self, route: Route) -> Line {
        let mut idle = lock(&self.idle);
        let kept = idle.iter().rposition(|line| line.route == route);
        let kept = kept.map(|index| idle.remove(index));
        drop(idle);
        kept.unwrap_or_else(|| self.open(route))
    }

    /// One without a connection yet.
    pub(crate) fn open(&self, route: Route) -> Line {
        let exit = Arc::new(Exit(Mutex::new(Stage::Left)));
        let dial = Dial {
            tls: self.tls.clone(),
            exit: exit.clone(),
        };
        let checked = Checked {
            names: self.names.clone(),
            network: route.network,
        };
        let agent = Agent::with_parts(config(route.patience, self.trust.clone()), dial, checked);
        Line { route, agent, exit }
    }

    pub(crate) fn keep(&self, line: Line) {
        let mut idle = lock(&self.idle);
        if idle.len() == MOST_KEPT {
            idle.remove(0);
        }
        idle.push(line);
    }
}

fn config(patience: Patience, trust: TlsConfig) -> Config {
    Agent::config_builder()
        .tls_config(trust)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .accept("")
        .accept_encoding("")
        .user_agent("")
        .input_buffer_size(IN)
        .output_buffer_size(OUT)
        .max_response_header_size(IN)
        .max_idle_connections(1)
        .max_idle_connections_per_host(1)
        .max_idle_age(KEPT)
        .timeout_resolve(Some(patience.connect))
        .timeout_connect(Some(patience.connect))
        .timeout_per_write(Some(patience.silence))
        .timeout_per_read(Some(patience.silence))
        .timeout_global(Some(patience.whole))
        .build()
}

impl Line {
    /// Sends the request, unless it can't leave before `until`, and waits for the head of the
    /// answer.
    pub(crate) fn send(
        &self,
        head: Request<()>,
        body: Option<&[u8]>,
        until: Time,
    ) -> Result<Response<Body>, Error> {
        *lock(&self.exit.0) = Stage::OpenUntil(until);
        match body {
            Some(body) => self.agent.run(head.map(|()| body)),
            None => self.agent.run(head),
        }
    }

    /// Whether the server may have got anything of the last request.
    pub(crate) fn has_left(&self) -> bool {
        matches!(*lock(&self.exit.0), Stage::Left)
    }
}

pub(crate) fn is_forbidden(error: &Error) -> bool {
    matches!(error, Error::Other(why) if why.is::<Forbidden>())
}

impl Stop {
    pub(crate) fn stop(&self) {
        let using = std::mem::replace(&mut *lock(&self.0), Using::Stopped);
        if let Using::Line(agent) = using {
            agent.shutdown();
        }
    }

    /// From now on this line's connection ends with the call. False if the call is stopped.
    pub(crate) fn watch(&self, line: &Line) -> bool {
        let mut using = lock(&self.0);
        let goes_on = !matches!(*using, Using::Stopped);
        if goes_on {
            *using = Using::Line(line.agent.clone());
        }
        goes_on
    }

    /// Leaves the line to others. False if the call is stopped, and so its line.
    pub(crate) fn let_go(&self) -> bool {
        let mut using = lock(&self.0);
        let goes_on = !matches!(*using, Using::Stopped);
        if goes_on {
            *using = Using::Nothing;
        }
        goes_on
    }

    pub(crate) fn is_stopped(&self) -> bool {
        matches!(*lock(&self.0), Using::Stopped)
    }
}

impl Exit {
    fn leave(&self) -> Result<(), Error> {
        let mut stage = lock(&self.0);
        match *stage {
            Stage::OpenUntil(until) if now() >= until => Err(Error::Timeout(ureq::Timeout::Global)),
            Stage::OpenUntil(_) | Stage::Left => {
                *stage = Stage::Left;
                Ok(())
            }
        }
    }
}

fn now() -> Time {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let since = since.unwrap_or_default().as_millis();
    Time(u64::try_from(since).unwrap_or(u64::MAX))
}

/// Resolves names, and lets none through that belongs to a forbidden address as well.
struct Checked {
    names: Arc<dyn Resolver>,
    network: Network,
}

impl Resolver for Checked {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, Error> {
        let addresses = self.names.resolve(uri, config, timeout)?;
        let mut all = addresses.iter();
        if all.all(|address| self.network.has(address.ip())) {
            Ok(addresses)
        } else {
            Err(Error::Other(Box::new(Forbidden)))
        }
    }
}

/// Connects, with TLS if the address says so. That is over before anything of a request is sent.
struct Dial {
    /// Holds what all TLS connections share.
    tls: Arc<RustlsConnector>,
    exit: Arc<Exit>,
}

impl Connector for Dial {
    type Out = Guarded;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _: Option<()>,
    ) -> Result<Option<Guarded>, Error> {
        let socket = Socket::connect(details)?;
        let transport = self.tls.connect(details, Some(socket))?;
        Ok(transport.map(|transport| Guarded {
            transport: Box::new(transport),
            exit: self.exit.clone(),
        }))
    }
}

/// Lets a request out only through the line's exit.
struct Guarded {
    transport: Box<dyn Transport>,
    exit: Arc<Exit>,
}

impl Transport for Guarded {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.transport.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        self.exit.leave()?;
        self.transport.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        self.transport.await_input(timeout)
    }

    fn is_open(&mut self) -> bool {
        self.transport.is_open()
    }

    fn is_tls(&self) -> bool {
        self.transport.is_tls()
    }
}

/// What is behind these locks is whole after each statement, so a panic leaves nothing half done.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl fmt::Debug for Checked {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Checked").finish_non_exhaustive()
    }
}

impl fmt::Debug for Dial {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Dial").finish_non_exhaustive()
    }
}

impl fmt::Debug for Guarded {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Guarded").finish_non_exhaustive()
    }
}
