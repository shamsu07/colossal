//! Asks a cluster over HTTP (`docs/http.md`). Any of its machines will do, so if one doesn't answer
//! the next is asked, and all of them again for a while if they say that they can't tell now.

use std::io::ErrorKind;
use std::thread;
use std::time::{Duration, Instant};

use colossal_door::Code;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use ureq::http::Response;
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use ureq::{Agent, Body, Error};

use crate::arguments::Arguments;
use crate::clusters::{self, Cluster};
use crate::failure::{Failure, Kind, Result};

/// A machine that is off says nothing at all.
const CONNECT: Duration = Duration::from_secs(5);
/// A cluster has a new leader within two seconds of losing one, and a busy one has room again.
const PATIENCE: Duration = Duration::from_secs(6);
const AGAIN: Duration = Duration::from_millis(250);
/// Longer than any answer of ours takes, and than a stream is silent.
const SILENCE: Duration = Duration::from_secs(90);

pub(crate) struct Client {
    agent: Agent,
    cluster: Cluster,
}

/// The JSON of whatever goes wrong at the cluster.
#[derive(Deserialize)]
struct Wrong {
    error: Problem,
}

#[derive(Deserialize)]
struct Problem {
    code: String,
    message: String,
}

/// What one machine made of a request.
enum Said {
    Answer(Response<Body>),
    /// No other machine will say anything else.
    No(Failure),
    /// It can't tell now, but soon some machine may.
    NotNow(String),
    /// It isn't there, or it is something else.
    Nothing(String),
}

impl Client {
    /// For the cluster that the arguments name, or else the surroundings.
    pub(crate) fn open(arguments: &Arguments) -> Result<Self> {
        let cluster = clusters::find(arguments.get("--cluster"))?;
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
        Ok(Self {
            agent: config.build().new_agent(),
            cluster,
        })
    }

    /// Reads what is at this address, from the first machine that can say.
    pub(crate) fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let start = Instant::now();
        loop {
            let mut troubles = Vec::new();
            let mut may_come = false;
            for url in &self.cluster.urls {
                match self.ask(url, path) {
                    Said::Answer(answer) => return read(answer),
                    Said::No(failure) => return Err(failure),
                    Said::NotNow(why) => {
                        may_come = true;
                        troubles.push(format!("{url}: {why}"));
                    }
                    Said::Nothing(why) => troubles.push(format!("{url}: {why}")),
                }
            }
            if !may_come || start.elapsed() > PATIENCE {
                let what = format!("no machine can answer now\n  {}", troubles.join("\n  "));
                let next = if may_come {
                    "More than half of the machines have to run and reach each other."
                } else {
                    "`colossal serve DIR` starts a machine."
                };
                return Err(Failure::new(Kind::Away, what, next));
            }
            thread::sleep(AGAIN);
        }
    }

    /// Reads what is at this address from each machine that can say.
    pub(crate) fn get_from_all<T: DeserializeOwned>(&self, path: &str) -> Vec<T> {
        let urls = self.cluster.urls.iter();
        let answers = urls.filter_map(|url| match self.ask(url, path) {
            Said::Answer(answer) => read(answer).ok(),
            Said::No(_) | Said::NotNow(_) | Said::Nothing(_) => None,
        });
        answers.collect()
    }

    fn ask(&self, url: &str, path: &str) -> Said {
        let request = self.agent.get(format!("{url}{path}"));
        let key = format!("Bearer {}", self.cluster.key);
        match request.header("authorization", key).call() {
            Ok(answer) if answer.status().is_success() => Said::Answer(answer),
            Ok(answer) => refused(answer),
            Err(error) => Said::Nothing(trouble(&error)),
        }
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

/// Sorts what comes in place of an answer.
fn refused(mut answer: Response<Body>) -> Said {
    let status = answer.status().as_u16();
    let text = answer.body_mut().read_to_string().unwrap_or_default();
    let Ok(Wrong { error }) = serde_json::from_str(&text) else {
        return Said::Nothing(format!("something that isn't Colossal says {status}"));
    };
    let Problem { code, message } = error;
    let code = Code::ALL.iter().find(|known| known.word() == code);
    let kind = match status {
        401 | 403 => Kind::Denied,
        404 => Kind::Missing,
        // What it says is for whoever sends requests by hand.
        503 if code == Some(&Code::AskAgain) => {
            return Said::NotNow("it runs, but doesn't reach enough of the others".into());
        }
        408 | 429 | 500.. => return Said::NotNow(message),
        _ => Kind::Refused,
    };
    let next = match kind {
        Kind::Denied => "`colossal status --help` says where a command takes its key from.",
        Kind::Missing => "Look at how the name is written, and for which boundary your key is.",
        Kind::Here | Kind::Typing | Kind::Away | Kind::Refused => "Nothing was changed.",
    };
    let failure = Failure::new(kind, message, next);
    Said::No(Failure {
        code: code.map_or(failure.code, |code| code.word()),
        ..failure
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
