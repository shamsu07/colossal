//! Asks a cluster over HTTP (`docs/http.md`). Any of its machines will do, so if one doesn't answer
//! the next is asked, and all of them again for a while if they say that they can't tell now.
//!
//! A change has an id, which is the same however often and wherever it is sent. So it is made once.

use std::io::ErrorKind;
use std::net::IpAddr;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use colossal_core::Time;
use colossal_door::RequestName;
use colossal_door::view::{self, Page, RequestState};
use serde::Serialize;
use serde::de::DeserializeOwned;
use ureq::http::{Method, Request, Response, Uri};
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use ureq::{Agent, Body, BodyReader, Error};

use crate::arguments::Arguments;
use crate::clusters::{self, Cluster};
use crate::failure::{Failure, Kind, Result};

mod address;
mod events;
mod refusal;

pub(crate) use address::Address;
use events::{Event, Events};
pub(crate) use events::{Speech, Words};

/// A machine that is off says nothing at all.
const CONNECT: Duration = Duration::from_secs(5);
/// A cluster has a new leader within two seconds of losing one, and a busy one has room again.
const PATIENCE: Duration = Duration::from_secs(6);
const AGAIN: Duration = Duration::from_millis(250);
/// Between two connections for the same reply.
const PAUSE: Duration = Duration::from_millis(100);
/// Longer than any answer of ours takes. In a stream there is a sign of life every 15 seconds.
const SILENCE: Duration = Duration::from_secs(45);

const ENDED: [ErrorKind; 4] = [
    ErrorKind::ConnectionReset,
    ErrorKind::ConnectionAborted,
    ErrorKind::BrokenPipe,
    ErrorKind::UnexpectedEof,
];

pub(crate) struct Client {
    agent: Agent,
    cluster: Cluster,
}

/// Something to change.
#[derive(Clone)]
pub(crate) struct Change {
    pub(crate) method: Method,
    pub(crate) address: Address,
    pub(crate) body: Vec<u8>,
    pub(crate) id: RequestName,
}

/// What one machine made of a request.
enum Said {
    Answer(Response<Body>),
    /// No other machine will say anything else.
    No(Failure),
    /// It can't tell now, but after this time some machine may.
    NotNow {
        why: String,
        after: Duration,
    },
    /// It isn't there, or it is something else.
    Nothing(String),
}

impl Change {
    /// One that is all in its address.
    pub(crate) fn new(method: Method, address: Address) -> Self {
        Self {
            method,
            address,
            body: Vec::new(),
            id: new_id(),
        }
    }

    pub(crate) fn with(method: Method, address: Address, form: &impl Serialize) -> Self {
        let body = serde_json::to_vec(form).expect("what we send has only text as names");
        Self {
            body,
            ..Self::new(method, address)
        }
    }
}

fn new_id() -> RequestName {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |now| now.as_millis());
    let random = getrandom::u64().expect("a system that runs programs has randomness");
    RequestName::new(Time(u64::try_from(now).unwrap_or(u64::MAX)), random)
}

impl Client {
    /// For the cluster that the arguments name, or else the surroundings.
    pub(crate) fn open(arguments: &Arguments) -> Result<Self> {
        Self::new(clusters::find(arguments.get("--cluster"))?)
    }

    pub(crate) fn new(cluster: Cluster) -> Result<Self> {
        cluster.urls.iter().try_for_each(|url| check(url))?;
        let tls = TlsConfig::builder();
        let tls = match &cluster.ca {
            None => tls,
            Some(ca) => {
                let ca = Certificate::from_pem(ca.as_bytes()).map_err(|error| {
                    let what = format!("the certificate that the cluster goes by is none: {error}");
                    Failure::here(what, "Take the `ca.pem` that `colossal init` made.")
                })?;
                tls.root_certs(RootCerts::new_with_certs(&[ca]))
            }
        };
        let config = Agent::config_builder()
            .tls_config(tls.build())
            .http_status_as_error(false)
            // The key is for the cluster and nobody else.
            .max_redirects(0)
            .user_agent(concat!("colossal/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(CONNECT))
            .timeout_per_read(Some(SILENCE));
        let stays_here = cluster.urls.iter().any(|url| !url.starts_with("https:"));
        // A proxy would be another computer, and read what goes in the open.
        let config = if stays_here {
            config.proxy(None)
        } else {
            config
        };
        Ok(Self {
            agent: config.build().new_agent(),
            cluster,
        })
    }

    /// Reads what is at this address, from the first machine that can say.
    pub(crate) fn get<T: DeserializeOwned>(&self, address: &Address) -> Result<T> {
        read(self.ask(|url| self.look(url, address))?)
    }

    /// Reads what is at this address from each machine that can say.
    pub(crate) fn get_from_all<T: DeserializeOwned>(&self, address: &Address) -> Vec<T> {
        let urls = self.cluster.urls.iter();
        let answers = urls.filter_map(|url| match self.look(url, address) {
            Said::Answer(answer) => read(answer).ok(),
            Said::No(_) | Said::NotNow { .. } | Said::Nothing(_) => None,
        });
        answers.collect()
    }

    /// Reads a list from its start, until there are so many items or no more. `next` of what comes
    /// back says whether there are.
    pub(crate) fn list<T: DeserializeOwned>(
        &self,
        address: &Address,
        most: usize,
    ) -> Result<Page<T>> {
        let mut all = self.get::<Page<T>>(address)?;
        while let Some(next) = &all.next
            && all.items.len() < most
        {
            let more = self.get::<Page<T>>(&address.clone().with("after", next))?;
            all.items.extend(more.items);
            all.next = more.next;
        }
        Ok(all)
    }

    /// Makes a change, and says what the cluster said to it.
    pub(crate) fn make<T: DeserializeOwned>(&self, change: &Change) -> Result<T> {
        read(self.ask(|url| self.send(url, change, None))?)
    }

    /// Makes a change, and hears what becomes of it, for so long at most.
    fn hear(
        &self,
        change: &Change,
        within: Option<Duration>,
    ) -> Result<Events<BodyReader<'static>>> {
        let listen = Listen { within };
        let answer = self.ask(|url| self.send(url, change, Some(listen)))?;
        Ok(Events::new(answer.into_body().into_reader()))
    }

    /// Makes a change and tells what models say meanwhile, until nothing more can become of it. If the
    /// connection breaks, the next one goes on from there, for as long as `within` says. `taken` is
    /// called each time the cluster says that it has it.
    pub(crate) fn follow(
        &self,
        change: &Change,
        within: impl Fn() -> Result<Option<Duration>>,
        mut taken: impl FnMut(),
        mut tell: impl FnMut(Speech),
    ) -> Result<view::Request> {
        loop {
            let mut events = self.hear(change, within()?)?;
            while let Ok(Some(event)) = events.next() {
                match event {
                    Event::Request(request) if request.state == RequestState::Waiting => taken(),
                    Event::Request(request) => return Ok(request),
                    Event::Speech(speech) => tell(speech),
                    Event::Error(failure) => return Err(failure),
                }
            }
            // If it ended at once, the next one may, too.
            thread::sleep(PAUSE);
        }
    }

    /// Asks one machine after the other until one can say.
    fn ask(&self, one: impl Fn(&str) -> Said) -> Result<Response<Body>> {
        let start = Instant::now();
        loop {
            let mut troubles = Vec::new();
            let mut pause = None;
            for url in &self.cluster.urls {
                let why = match one(url) {
                    Said::Answer(answer) => return Ok(answer),
                    Said::No(failure) => return Err(failure),
                    Said::NotNow { why, after } => {
                        pause = Some(pause.map_or(after, |pause: Duration| pause.min(after)));
                        why
                    }
                    Said::Nothing(why) => why,
                };
                troubles.push(format!("{url}: {why}"));
            }
            match pause {
                Some(pause) if start.elapsed() < PATIENCE => thread::sleep(pause.min(PATIENCE)),
                pause => {
                    let troubles = troubles.join("\n  ");
                    let what = format!("no machine can answer now\n  {troubles}");
                    let next = match pause {
                        Some(_) => {
                            "More than half of the machines have to run and reach each other."
                        }
                        None => "`colossal serve DIR` starts a machine.",
                    };
                    return Err(Failure::new(Kind::Away, what, next));
                }
            }
        }
    }

    fn look(&self, url: &str, address: &Address) -> Said {
        let request = self.request(Method::GET, url, address).body(());
        sort(
            request
                .map_err(Error::from)
                .and_then(|it| self.agent.run(it)),
        )
    }

    fn send(&self, url: &str, change: &Change, listen: Option<Listen>) -> Said {
        let request = self.request(change.method.clone(), url, &change.address);
        let request = request.header("idempotency-key", change.id.to_string());
        let request = match listen {
            None => request,
            Some(_) => request.header("accept", "text/event-stream"),
        };
        let within = listen.and_then(|listen| listen.within);
        let answer = request.body(&*change.body).map_err(Error::from);
        let answer = answer.and_then(|request| {
            let request = self.agent.configure_request(request);
            self.agent.run(request.timeout_recv_body(within).build())
        });
        sort(answer)
    }

    fn request(
        &self,
        method: Method,
        url: &str,
        address: &Address,
    ) -> ureq::http::request::Builder {
        let request = Request::builder().method(method);
        let key = format!("Bearer {}", self.cluster.key);
        request
            .uri(format!("{url}{address}"))
            .header("authorization", key)
    }
}

/// The key goes along with every request, and nobody on its way may read it.
fn check(url: &str) -> Result<()> {
    let is_here = |host: &str| {
        let address = host.trim_matches(['[', ']']).parse::<IpAddr>();
        host == "localhost" || address.is_ok_and(|address| address.is_loopback())
    };
    let known = url.parse::<Uri>().ok().filter(|url| url.host().is_some());
    let what = match known.as_ref().map(|url| (url.scheme_str(), url.host())) {
        Some((Some("https"), _)) => return Ok(()),
        Some((Some("http"), Some(host))) if is_here(host) => return Ok(()),
        Some((Some("http"), _)) => format!("anyone on the way to {url} could read your key"),
        _ => format!("{url} is no address of a cluster"),
    };
    let next = "It has to begin with `https://`, also on your own network: every door that isn't only for \
                its own computer has a certificate.";
    Err(Failure::here(what, next))
}

/// How to hear what becomes of a change.
#[derive(Clone, Copy)]
struct Listen {
    within: Option<Duration>,
}

fn sort(answer: Result<Response<Body>, Error>) -> Said {
    match answer {
        Ok(answer) if answer.status().is_success() => Said::Answer(answer),
        Ok(answer) => refusal::read(answer),
        // It ended in the middle of it.
        Err(Error::Io(error)) if ENDED.contains(&error.kind()) => {
            let why = "it ended the connection".to_owned();
            Said::NotNow { why, after: AGAIN }
        }
        Err(error) => Said::Nothing(trouble(&error)),
    }
}

fn read<T: DeserializeOwned>(mut answer: Response<Body>) -> Result<T> {
    let text = answer.body_mut().read_to_string();
    let text = text.map_err(|error| trouble(&error));
    text.and_then(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
        .map_err(|why| {
            let what = format!("the answer of the cluster can't be read: {why}");
            Failure::new(Kind::Away, what, "Is this program as new as the cluster's?")
        })
}

fn trouble(error: &Error) -> String {
    match error {
        Error::HostNotFound => "there is no such host".into(),
        Error::Timeout(_) => "it doesn't answer in time".into(),
        Error::Io(error) if error.kind() == ErrorKind::ConnectionRefused => {
            "nothing runs there".into()
        }
        error => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_goes_in_the_open_only_within_a_computer() {
        for (url, is_good) in [
            ("https://colossal.example", true),
            ("https://10.0.0.1:7400", true),
            ("http://127.0.0.1:7400", true),
            ("http://localhost:7400", true),
            ("http://[::1]:7400", true),
            ("http://10.0.0.1:7400", false),
            ("http://127.0.0.1.example:7400", false),
            ("http://localhost@10.0.0.1:7400", false),
            ("10.0.0.1:7400", false),
            ("", false),
        ] {
            assert_eq!(check(url).is_ok(), is_good, "{url}");
        }
    }
}
