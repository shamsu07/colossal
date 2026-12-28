//! What agents do on this machine, for the authors of their programs. Nobody who listens can hold the
//! server up: what they don't take in time is left out, and they hear how much that was.

use std::io;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::Duration;

use colossal_core::{
    Agent, AgentRef, Attempt, BoundaryId, Evidence, Key, Micros, Money, Name, Part, Place, Rows,
    Section, ToolRequest, Version,
};
use colossal_door::Path;
use colossal_gateway::{Answer, Refusal};
use colossal_node::Ran;
use colossal_steps::Log;

use super::desk::path_to;

/// Someone who wants to know what agents do on a machine.
#[derive(Clone, Debug)]
pub struct Watch {
    pub scope: Scope,
    /// What has no room here is left out. A step can log 64 KB.
    pub seen: SyncSender<Seen>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// What programs log, and why steps came to nothing.
    Logs,
    /// Every step and every call, for someone who has a few agents.
    Everything,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    Step(Step),
    Call(Call),
    /// So much was left out here.
    Missed(u64),
}

/// A step of an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moment {
    /// From the outermost one.
    pub boundary: Path,
    pub agent: Name,
    pub turn: u64,
    pub step: u32,
}

/// What came of a step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub at: Moment,
    pub program: Name,
    pub version: u64,
    /// The processor time that it took. None if it came to nothing.
    pub ran: Option<Micros>,
    pub lines: Vec<String>,
    /// Why it came to nothing.
    pub trouble: Option<String>,
}

/// What came of sending a call once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The step that asked for it.
    pub at: Moment,
    pub tool: Name,
    pub address: String,
    pub end: End,
    pub cost: Money,
    pub took: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// With this status.
    Answered(u16),
    TooLong,
    Refused(Refusal),
    /// It surely didn't happen, and may go out again.
    Failed,
    Lost,
}

/// Tells whoever watches, if someone does.
pub(super) struct Watcher {
    watch: Option<Watch>,
    missed: u64,
}

impl Watcher {
    pub(super) fn new(watch: Option<Watch>) -> Self {
        Self { watch, missed: 0 }
    }

    pub(super) fn step(&mut self, rows: &dyn Rows, log: Log, ran: &Ran) -> io::Result<()> {
        let is_silent = log.lines.is_empty() && log.trouble.is_none();
        match &self.watch {
            Some(watch) if watch.scope == Scope::Everything || !is_silent => {}
            Some(_) | None => return Ok(()),
        }
        let Some(at) = moment(rows, log.agent, (log.turn.0, log.step.0))? else {
            return Ok(());
        };
        let version = Key::Boundary(log.owner, Section::Version(log.code));
        let version: Option<Version> = read(rows, &version)?;
        self.tell(Seen::Step(Step {
            at,
            program: version.map(|version| version.program).unwrap_or_default(),
            version: log.code.0,
            ran: match ran {
                Ran::Step { ran, .. } => Some(*ran),
                Ran::Crashed | Ran::Diverged { .. } | Ran::NotLoaded | Ran::NotRun => None,
            },
            lines: log.lines,
            trouble: log.trouble,
        }));
        Ok(())
    }

    /// What came of an attempt. The node must not know it yet, or the request may be gone.
    pub(super) fn call(
        &mut self,
        rows: &dyn Rows,
        attempt: Attempt,
        evidence: &Evidence,
        took: Duration,
    ) -> io::Result<()> {
        let watch = self.watch.as_ref();
        if watch.is_none_or(|watch| watch.scope != Scope::Everything) {
            return Ok(());
        }
        let (agent, effect) = (attempt.call.agent, attempt.call.effect);
        let request = read::<ToolRequest>(rows, &Key::Agent(agent, Part::Request(effect)))?;
        let at = moment(rows, agent, (effect.turn.0, effect.step.0))?;
        if let (Some(request), Some(at)) = (request, at) {
            let (end, cost) = end(evidence);
            self.tell(Seen::Call(Call {
                at,
                tool: request.tool,
                address: request.address,
                end,
                cost,
                took,
            }));
        }
        Ok(())
    }

    /// Says how much was left out, as soon as there is room to say it.
    pub(super) fn catch_up(&mut self) {
        if let Some(Watch { seen, .. }) = &self.watch
            && self.missed > 0
            && seen.try_send(Seen::Missed(self.missed)).is_ok()
        {
            self.missed = 0;
        }
    }

    fn tell(&mut self, news: Seen) {
        self.catch_up();
        let Some(Watch { seen, .. }) = &self.watch else {
            return;
        };
        // Nothing gets past the word of what is missing before it.
        if self.missed > 0 || matches!(seen.try_send(news), Err(TrySendError::Full(_))) {
            self.missed += 1;
        }
    }
}

/// None if the agent is gone.
pub(super) fn moment(
    rows: &dyn Rows,
    agent: AgentRef,
    (turn, step): (u64, u32),
) -> io::Result<Option<Moment>> {
    let Some(head) = read::<Agent>(rows, &Key::Agent(agent, Part::Head))? else {
        return Ok(None);
    };
    let outermost = BoundaryId::OUTERMOST;
    let around = colossal_core::around(rows, Place::Agent(agent))?;
    let boundary = path_to(
        rows,
        outermost,
        around.unwrap_or(Place::Boundary(outermost)),
    )?;
    Ok(Some(Moment {
        boundary: boundary.unwrap_or_default(),
        agent: head.name,
        turn,
        step,
    }))
}

pub(super) fn read<T: TryFrom<colossal_core::Row, Error = io::Error>>(
    rows: &dyn Rows,
    key: &Key,
) -> io::Result<Option<T>> {
    rows.get(key)?.map(T::try_from).transpose()
}

fn end(evidence: &Evidence) -> (End, Money) {
    match evidence {
        Evidence::Answered { answer, cost } => {
            let end = match Answer::decode(answer) {
                Ok(Answer::Response(response)) => End::Answered(response.status),
                Ok(Answer::TooLong) => End::TooLong,
                Ok(Answer::Refused(refusal)) => End::Refused(refusal),
                Err(_) => End::Lost,
            };
            (end, *cost)
        }
        Evidence::Failed { cost, .. } | Evidence::NotDone { cost } => (End::Failed, *cost),
        Evidence::Lost => (End::Lost, Money::ZERO),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::sync_channel;

    use super::*;

    fn call(turn: u64) -> Seen {
        Seen::Call(Call {
            at: Moment {
                boundary: Path::default(),
                agent: "anna".into(),
                turn,
                step: 1,
            },
            tool: "crm".into(),
            address: String::new(),
            end: End::Lost,
            cost: Money::ZERO,
            took: Duration::ZERO,
        })
    }

    #[test]
    fn whoever_is_too_slow_hears_how_much_was_left_out() {
        let (seen, heard) = sync_channel(2);
        let scope = Scope::Everything;
        let mut watcher = Watcher::new(Some(Watch { scope, seen }));
        for turn in 1..=5 {
            watcher.tell(call(turn));
        }
        assert_eq!(heard.try_iter().collect::<Vec<_>>(), [call(1), call(2)]);
        watcher.tell(call(6));
        assert_eq!(
            heard.try_iter().collect::<Vec<_>>(),
            [Seen::Missed(3), call(6)]
        );
        for turn in 7..=9 {
            watcher.tell(call(turn));
        }
        assert_eq!(heard.try_iter().count(), 2);
        // Also if nothing more happens.
        watcher.catch_up();
        assert_eq!(heard.try_iter().collect::<Vec<_>>(), [Seen::Missed(1)]);
    }
}
