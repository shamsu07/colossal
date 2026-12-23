//! `colossal calls DEPTH NODES [--tls DIR]` followed by:
//!
//! - `list`: the calls to once endpoints that have no answer yet.
//! - `show AGENT`: the call that `AGENT` waits on, with its request.
//! - `settle AGENT CALL --happened REPLY_FILE`: the provider acted, and answered what the file holds.
//! - `settle AGENT CALL --did-not-happen REASON`: the provider did not act.
//!
//! Only a call that is held can be settled. Look for it at the provider first, by its id, which went
//! out as `Idempotency-Key`. `DIR` is an operator's (see `docs/transport.md`).

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use colossal::{
    AgentId, CallId, ClaimedCall, Client, Cluster, Error, Response, Result, Settlement,
};

use super::{parse, take_option, usage};

pub(super) fn run(cluster: Cluster, mut args: &[String]) -> Result<()> {
    let mut client = match take_option(&mut args, "--tls") {
        Some(dir) => Client::with_tls(cluster, Path::new(dir))?,
        None => Client::new(cluster),
    };
    match args {
        [action] if action == "list" => {
            let calls = client.calls()?;
            println!("AGENT\tTENANT\tCALL\tMADE\tSTATUS\tENDPOINT");
            for claimed in calls {
                println!("{}", row(&claimed));
            }
            Ok(())
        }
        [action, agent] if action == "show" => {
            let agent = AgentId(parse(agent));
            let calls = client.calls()?;
            let claimed = calls.iter().find(|claimed| claimed.call.agent == agent);
            let claimed = claimed.ok_or_else(|| {
                Error::Refused(format!("agent {agent} waits on no call to a once endpoint"))
            })?;
            println!("{}", details(claimed));
            Ok(())
        }
        [action, agent, call, outcome, value] if action == "settle" => {
            let response = match outcome.as_str() {
                "--happened" => Response::Answer(fs::read(value)?),
                "--did-not-happen" => Response::Failed(value.clone()),
                _ => usage(),
            };
            let Ok(call) = u128::from_str_radix(call, 16) else {
                usage()
            };
            client.settle(AgentId(parse(agent)), CallId(call), response)
        }
        _ => usage(),
    }
}

/// A line of `colossal replay`.
pub(super) fn describe(settlement: &Settlement) -> String {
    let Settlement {
        agent, index, call, ..
    } = settlement;
    let by = match settlement.by {
        Some(id) => format!("operator {id}"),
        None => "an operator".into(),
    };
    let found = match &settlement.response {
        Response::Answer(reply) => format!("happened, with a {}-byte reply", reply.len()),
        Response::Failed(reason) => format!("did not happen: {}", printable(reason.as_bytes())),
    };
    let time = settlement.time / 1_000_000_000;
    format!("agent {agent} in entry {index}: {by} settled call {call} at Unix time {time}: {found}")
}

fn row(claimed: &ClaimedCall) -> String {
    let ClaimedCall { call, .. } = claimed;
    let (endpoint, _) = split(&call.request);
    let (made, status) = (age(claimed.made), status(claimed));
    format!(
        "{}\t{}\t{}\t{made}\t{status}\t{endpoint}",
        call.agent, call.tenant.0, call.id
    )
}

fn details(claimed: &ClaimedCall) -> String {
    let ClaimedCall { call, .. } = claimed;
    let (endpoint, body) = split(&call.request);
    let (made, status) = (age(claimed.made), status(claimed));
    format!(
        "agent     {}\ntenant    {}\ncall      {}\nmade      {made}\nstatus    {status}\n\
         endpoint  {endpoint}\nrequest   {body}",
        call.agent, call.tenant.0, call.id
    )
}

fn status(claimed: &ClaimedCall) -> &'static str {
    if claimed.held { "held" } else { "sending" }
}

/// The endpoint and the body of a request, fit to print.
fn split(request: &[u8]) -> (String, String) {
    let mut parts = request.splitn(2, |&byte| byte == b'\n').map(printable);
    let mut next = || parts.next().unwrap_or_default();
    (next(), next())
}

/// How long ago `time` was, in nanoseconds since the Unix epoch.
fn age(time: i64) -> String {
    let made = SystemTime::UNIX_EPOCH + Duration::from_nanos(u64::try_from(time).unwrap_or(0));
    let seconds = made.elapsed().unwrap_or_default().as_secs();
    match (seconds / 86_400, seconds / 3_600, seconds / 60) {
        (0, 0, 0) => format!("{seconds}s ago"),
        (0, 0, minutes) => format!("{minutes}m ago"),
        (0, hours, _) => format!("{hours}h ago"),
        (days, ..) => format!("{days}d ago"),
    }
}

/// Agents write requests, and an agent isn't trusted: what would steer a terminal is escaped.
fn printable(bytes: &[u8]) -> String {
    let mut text = String::new();
    for part in String::from_utf8_lossy(bytes).chars() {
        if part.is_control() {
            text.extend(part.escape_default());
        } else {
            text.push(part);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_cannot_steer_the_operators_terminal() {
        let request = "pay\u{1b}[2J\nto: Zoë\u{9b}1A\r\n";
        let (endpoint, body) = split(request.as_bytes());
        assert_eq!(endpoint, "pay\\u{1b}[2J");
        assert_eq!(body, "to: Zoë\\u{9b}1A\\r\\n");
    }
}
