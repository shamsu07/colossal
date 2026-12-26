//! A request, as its route reads it. What nobody has read in the end is an error, so that a typing
//! mistake never changes nothing in silence.

use std::fmt::Display;
use std::str::FromStr;
use std::time::Duration;

use colossal_core::{Name, Time};
use hyper::HeaderMap;
use hyper::header::ACCEPT;
use serde::de::DeserializeOwned;

use crate::ask::{Follow, Page};
use crate::key::Secret;
use crate::name::{Path, RequestName, decode};
use crate::problem::{Code, Problem};

use super::limits;

type Result<T> = std::result::Result<T, Problem>;

pub(super) struct Form {
    /// Those in the path, in their order.
    names: std::vec::IntoIter<Name>,
    parameters: Vec<(String, String)>,
    headers: HeaderMap,
    body: Vec<u8>,
    pub(super) stay: Stay,
    /// If the route draws one for a new person.
    pub(super) secret: Option<Secret>,
}

/// How long someone stays for a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stay {
    /// Only until their request is accepted.
    No,
    For(Duration),
    /// Until it is there, and hears what comes meanwhile.
    Watching,
}

impl Form {
    pub(super) fn new(
        names: Vec<Name>,
        query: Option<&str>,
        headers: HeaderMap,
        body: Vec<u8>,
    ) -> Result<Self> {
        Ok(Self {
            names: names.into_iter(),
            parameters: parameters(query.unwrap_or_default())?,
            headers,
            body,
            stay: Stay::No,
            secret: None,
        })
    }

    /// The next name in the path.
    pub(super) fn name(&mut self) -> Name {
        self.names
            .next()
            .expect("a route has as many names as it reads")
    }

    /// The same, for what has a form of its own.
    pub(super) fn id<T: FromStr>(&mut self, code: Code) -> Result<T> {
        let Name(text) = self.name();
        text.parse()
            .map_err(|_| Problem::new(code, format!("there is no {text}")))
    }

    pub(super) fn json<T: DeserializeOwned>(&mut self) -> Result<T> {
        let read = serde_json::from_slice(&self.body);
        read.map_err(|error| Problem::bad_request(format!("the body can't be read: {error}")))
    }

    pub(super) fn text(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.body)
    }

    fn parameter(&mut self, name: &str) -> Option<String> {
        let index = self
            .parameters
            .iter()
            .position(|(other, _)| other == name)?;
        Some(self.parameters.swap_remove(index).1)
    }

    pub(super) fn number<T>(&mut self, name: &str) -> Result<Option<T>>
    where
        T: FromStr<Err: Display>,
    {
        let number = self.parameter(name).map(|text| text.parse());
        let number = number.transpose();
        number.map_err(|error| Problem::bad_request(format!("?{name}= is no number: {error}")))
    }

    /// `?in=`, by default the boundary in which someone is at home.
    pub(super) fn place(&mut self) -> Result<Path> {
        let path = self.parameter("in").unwrap_or_default().parse();
        path.map_err(|error| Problem::bad_request(format!("?in= can't be read: {error}")))
    }

    pub(super) fn limit(&mut self) -> Result<u32> {
        match self.number("limit")? {
            None => Ok(limits::PAGE),
            Some(limit) if (1..=limits::PAGE).contains(&limit) => Ok(limit),
            Some(_) => Err(Problem::bad_request("?limit= is from 1 to 100")),
        }
    }

    pub(super) fn page(&mut self) -> Result<Page> {
        Ok(Page {
            after: self.parameter("after"),
            limit: self.limit()?,
        })
    }

    /// Whether someone only wants to know what would come of a change.
    pub(super) fn is_dry_run(&mut self) -> Result<bool> {
        match self.parameter("dry-run").as_deref() {
            None | Some("false") => Ok(false),
            Some("" | "true") => Ok(true),
            Some(_) => Err(Problem::bad_request("?dry-run is true or false")),
        }
    }

    /// Reads how long someone stays for the reply to a message.
    pub(super) fn read_stay(&mut self) -> Result<()> {
        let wait: Option<u64> = self.number("wait")?;
        self.stay = match wait {
            Some(_) if self.wants_events() => {
                return Err(Problem::bad_request("?wait= is not for an event stream"));
            }
            _ if self.wants_events() => Stay::Watching,
            None | Some(0) => Stay::No,
            Some(wait) if wait <= limits::WAIT => Stay::For(Duration::from_secs(wait)),
            Some(_) => return Err(Problem::bad_request("?wait= is at most 60 seconds")),
        };
        Ok(())
    }

    fn wants_events(&self) -> bool {
        let accept = self.headers.get_all(ACCEPT).into_iter();
        let mut kinds = accept.filter_map(|value| value.to_str().ok());
        kinds.any(|kinds| kinds.contains("text/event-stream"))
    }

    /// The id under which a change is made once: someone's own, or a new one.
    pub(super) fn id_of_change(&self, now: Time, random: u64) -> Result<RequestName> {
        let mut ids = self.headers.get_all("idempotency-key").into_iter();
        match (ids.next(), ids.next()) {
            (None, _) => Ok(RequestName::new(now, random)),
            (Some(id), None) => {
                let id = id.to_str().ok().and_then(|id| id.parse().ok());
                id.ok_or_else(|| Problem::bad_request("Idempotency-Key is no UUID of version 7"))
            }
            (Some(_), Some(_)) => Err(Problem::bad_request("there are several Idempotency-Keys")),
        }
    }

    /// Whether everything in the query was read. Whoever sends more hears what it is.
    pub(super) fn finish(&self) -> Result<()> {
        match self.parameters.first() {
            None => Ok(()),
            Some((name, _)) => Err(Problem::bad_request(format!("?{name} means nothing here"))),
        }
    }
}

impl Stay {
    pub(super) fn follow(self) -> Option<Follow> {
        match self {
            Self::No => None,
            Self::For(_) => Some(Follow::Reply),
            Self::Watching => Some(Follow::Live),
        }
    }
}

fn parameters(query: &str) -> Result<Vec<(String, String)>> {
    let mut parameters: Vec<(String, String)> = Vec::new();
    for parameter in query.split('&').filter(|parameter| !parameter.is_empty()) {
        let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
        let read = |text: &str| decode(&text.replace('+', " "));
        let (Some(name), Some(value)) = (read(name), read(value)) else {
            return Err(Problem::bad_request(
                "the query has a % without two digits after it",
            ));
        };
        if parameters.iter().any(|(other, _)| *other == name) {
            return Err(Problem::bad_request(format!("?{name}= is there twice")));
        }
        parameters.push((name, value));
    }
    Ok(parameters)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(query: &str) -> Form {
        Form::new(Vec::new(), Some(query), HeaderMap::new(), Vec::new()).unwrap()
    }

    #[test]
    fn a_place_is_the_same_however_its_slash_is_written() {
        let right: Path = "support/a%2Fb/@anna".parse().unwrap();
        for query in ["in=support/a%252Fb/@anna", "in=support%2Fa%252Fb%2F%40anna"] {
            assert_eq!(form(query).place(), Ok(right.clone()), "{query}");
        }
        assert_eq!(form("").place(), Ok(Path::default()));
        assert!(form("in=a//b").place().is_err());
    }

    #[test]
    fn a_parameter_that_nobody_reads_is_an_error() {
        let mut form = form("limit=5&dry-run&lmit=7");
        assert_eq!(form.limit(), Ok(5));
        assert_eq!(form.is_dry_run(), Ok(true));
        assert!(form.finish().unwrap_err().message.contains("lmit"));
        for query in ["a=1&a=2", "a=%2"] {
            assert!(parameters(query).is_err(), "{query}");
        }
    }

    #[test]
    fn numbers_have_bounds() {
        for query in ["limit=0", "limit=101", "limit=x", "limit=-1", "limit="] {
            assert!(form(query).limit().is_err(), "{query}");
        }
        assert!(form("wait=61").read_stay().is_err());
        let mut waits = form("wait=60");
        waits.read_stay().unwrap();
        assert_eq!(waits.stay, Stay::For(Duration::from_secs(60)));
    }
}
