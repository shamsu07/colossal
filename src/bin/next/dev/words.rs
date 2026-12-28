//! What happens on the machine while an agent works, in lines for its author.

use std::time::Duration;

use colossal::server::{Call, End, Moment, Step};
use colossal_core::{Micros, Money};
use colossal_door::Dollars;

use crate::agents::dollars;
use crate::screen::line;

/// What a step logged, and that it is over. `trouble` is why it came to nothing.
pub(super) fn step(step: &Step, author: &str, trouble: Option<&str>) -> String {
    let who = who(&step.at, author);
    let logged = step.lines.iter().flat_map(|text| text.lines());
    let mut lines: Vec<_> = logged.map(|text| format!("  {who}| {text}")).collect();
    if let Some(Micros(ran)) = step.ran {
        let took = took(Duration::from_micros(ran));
        lines.push(format!("  {who}step {}, {took}", step.at.step));
    }
    if let Some(trouble) = trouble {
        let step = step.at.step;
        lines.push(format!("  {who}step {step} came to nothing:{trouble}"));
    }
    lines.join("\n")
}

pub(super) fn call(call: &Call, author: &str) -> String {
    let end = match call.end {
        End::Answered(status) => format!("answered {status}"),
        End::TooLong => "the answer was too long".to_owned(),
        End::Refused(refusal) => format!("didn't go out, since {refusal}"),
        End::Failed => "failed, and may go out again".to_owned(),
        End::Lost => "nobody knows whether it happened".to_owned(),
    };
    let Money(cost) = call.cost;
    format!(
        "  {}{} at {}: {end}, {}, {}",
        who(&call.at, author),
        line(&call.tool.0),
        line(&call.address),
        took(call.took),
        dollars(Dollars(cost)),
    )
}

/// Nothing for the agent that its author talks to.
fn who(at: &Moment, author: &str) -> String {
    if at.agent.0 == author && at.boundary.is_home() {
        String::new()
    } else {
        format!("{}: ", line(&at.agent.0))
    }
}

fn took(time: Duration) -> String {
    if time < Duration::from_secs(1) {
        format!("{} ms", time.as_millis())
    } else {
        format!("{:.1} s", time.as_secs_f64())
    }
}
