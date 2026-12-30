//! Why an agent does nothing, or does what it does, in sentences.

use colossal_core::{
    Agent, AgentRef, Event, Held, Key, Outcome, Part, Row, Rows, Stage, StepNumber, Time,
};
use colossal_door::view::{AgentState, CallStage, Detail, On, Refused, Wait, Why};
use colossal_door::{Path, view};

use super::agents;
use super::pages::BYTES;
use super::visitor::{Result, read};

/// The most steps of the open turn that are looked through, from the last one back.
const STEPS: u32 = 20;

pub(crate) fn why(rows: &dyn Rows, agent: AgentRef, place: &Path, now: Time) -> Result<Why> {
    let head: Agent = read(rows, &Key::Agent(agent, Part::Head))?;
    let detail = agents::detail(rows, agent, place, now)?;
    let refused = refused(rows, agent, &head)?;
    let mut because = vec![state(&detail).to_owned()];
    because.extend(detail.waits.iter().map(wait));
    because.extend(refused.iter().map(|refused| {
        format!(
            "Its call {:?} didn't go out: {}.",
            refused.tag, refused.reason
        )
    }));
    let last_failed = agents::last_failed(rows, agent, head.turn)?;
    Ok(Why {
        because,
        detail,
        refused,
        last_failed,
    })
}

fn state(detail: &Detail) -> &'static str {
    let agent = &detail.agent;
    match agent.state {
        AgentState::Ended => "It has ended.",
        AgentState::Stopped => "A boundary around it is paused or is being deleted.",
        AgentState::Running => "It has something to do, and its next step runs or is about to.",
        AgentState::Idle => "It has nothing to do: no message has come since its last turn.",
        AgentState::Waiting => "Its turn is open and waits.",
        AgentState::Held => match agent.held {
            Some(Held::ByPerson) => "A person holds it. It goes on when someone resumes it.",
            Some(Held::FailedTurns) => {
                "It is held, since several turns in a row failed. Someone has to resume it."
            }
            Some(Held::Crashed) => {
                "It is held, since a step ended its worker twice. Someone has to resume it."
            }
            Some(Held::Diverged) => {
                "It is held, since its turn asked for something else when it ran again. Someone has \
                 to resume it."
            }
            Some(Held::NotLoaded) => {
                "It is held, since its program doesn't load on this release of Colossal. Someone has to \
                 give it another program, end its turn if one is open, and resume it."
            }
            None => "It is held.",
        },
    }
}

fn wait(wait: &Wait) -> String {
    let tag = &wait.tag;
    match &wait.on {
        On::Message => "It waits for its next message.".to_owned(),
        On::Timer => format!("It waits for its timer {tag:?}."),
        On::Answer { .. } => format!("It asks a person and waits for the answer to {tag:?}."),
        On::Call { tool, stage, .. } => match stage {
            CallStage::Unknown => format!(
                "Nobody knows whether its call {tag:?} to {tool:?} happened. Someone has to find out \
                 and say so."
            ),
            CallStage::Asking => {
                format!("Its call {tag:?} to {tool:?} goes out once a person agrees to it.")
            }
            CallStage::Paused => format!("Its call {tag:?} to {tool:?} is tried again soon."),
            CallStage::Ready => format!("Its call {tag:?} to {tool:?} is about to go out."),
            CallStage::Sent => format!("It waits for {tool:?} to answer its call {tag:?}."),
        },
    }
}

/// The calls of the open turn that didn't go out, for want of money or because they may not.
fn refused(rows: &dyn Rows, agent: AgentRef, head: &Agent) -> Result<Vec<Refused>> {
    let Stage::Open(open) = head.stage else {
        return Ok(Vec::new());
    };
    let mut refused = Vec::new();
    let mut bytes = 0;
    for step in (open.step.0.saturating_sub(STEPS)..=open.step.0).rev() {
        if bytes > BYTES {
            break;
        }
        let key = Key::Agent(agent, Part::Step(head.turn, StepNumber(step)));
        let Some(row) = rows.get(&key)? else {
            continue;
        };
        bytes += row.bytes();
        if let Row::Step(step) = row {
            refused.extend(step.events.iter().rev().filter_map(refusal));
        }
    }
    refused.reverse();
    Ok(refused)
}

fn refusal(event: &Event) -> Option<view::Refused> {
    let Event::Resolved { tag, outcome, .. } = event else {
        return None;
    };
    let reason = match outcome {
        Outcome::Refused(reason) => reason.to_string(),
        Outcome::NoMoney(_) => "a limit on money is reached".to_owned(),
        Outcome::Answered(_)
        | Outcome::TooLarge
        | Outcome::Failed
        | Outcome::TimedOut
        | Outcome::Unknown
        | Outcome::Fired
        | Outcome::Received(_) => return None,
    };
    Some(view::Refused {
        tag: agents::written(tag),
        reason,
    })
}
