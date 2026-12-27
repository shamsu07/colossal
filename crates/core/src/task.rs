//! What a leader has to do, as rows.
//!
//! These rows are the leader's whole memory. [`apply`](crate::apply) returns those that a record
//! wrote, and a new leader reads them all, so it needs to know nothing about the agents that sleep.

use std::io;

use crate::ids::{
    AgentId, AgentRef, Attempt, BoundaryId, CallName, Caller, CodeVersion, EffectId, Name, Place,
    RecordNumber, RequestId, Time, TurnNumber,
};
use crate::key::Key;
use crate::rows::{Rows, walk};
use crate::state;
use crate::tree;

/// In the order in which [`tasks`] returns them.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Task {
    /// Run the agent's next step, unless one of it is running.
    Step(AgentRef),
    /// Choose a gateway for this `once` call and have it saved.
    Claim(Attempt),
    /// Send it, but only if [`apply`](crate::apply) just returned this. A leader that finds it in
    /// the rows can't know whether an earlier one sent it, and reports the attempt as lost once the
    /// gateway is gone.
    Send(Attempt),
    /// Nobody waits for the answer any more. End the attempt and report what became of it. For a
    /// leader that finds it in the rows, the same holds as for `Send`.
    Stop(Attempt),
    /// Propose a [`Tick`](crate::Record::Tick) at this time.
    Wake(Time, Due),
}

/// What happens at a time.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Due {
    /// A request is too old to be accepted again and was settled long ago, so its receipt can go.
    Forget(Caller, RequestId),
    /// A wait's deadline.
    Deadline(AgentRef, EffectId),
    /// The next attempt of a paused call.
    Retry(CallName),
    /// The next step of an agent, which has waited long enough at one level.
    Step(AgentRef),
    /// Another try for the messages from the first to the second, which had no room.
    Deliver(AgentRef, AgentRef),
    /// The items that were cut off the front of a list.
    Trim(AgentRef, Name),
    /// What a failed turn left behind.
    Discard(AgentRef, TurnNumber),
    /// The end of a helper, by its maker's wish or because its maker ended.
    End(AgentRef),
    /// What is left in the inbox of an ended agent.
    GiveUp(AgentRef),
    /// The reply of a turn, when the last request that it answered is forgotten.
    DropReply(AgentRef, TurnNumber),
    /// A version that isn't current any more.
    DropVersion(BoundaryId, CodeVersion),
    /// The members of a boundary that is being deleted, from this one on, or its own rows.
    Clear(BoundaryId, Place),
    /// The rows of an ended agent.
    Erase(AgentRef),
}

/// Everything there is to do, those with a time last and in their order.
pub fn tasks(rows: &dyn Rows) -> impl Iterator<Item = io::Result<Task>> {
    tasks_from(rows, FIRST)
}

/// The steps and the `once` calls that wait inside a boundary. Ids that begin alike are side by side, so
/// only those of its client or customer are looked through.
pub fn waiting_inside(rows: &dyn Rows, boundary: BoundaryId) -> io::Result<Vec<Task>> {
    let (first, last) = tree::boundary(rows, boundary)?.prefix.ids();
    // No agent has the last birth.
    let ends = [(first, 0), (last, u64::MAX)].map(|(id, birth)| AgentRef {
        id,
        birth: RecordNumber(birth),
    });
    let [first, last] = ends.map(|agent| Key::Task(Task::Step(agent)));
    let steps = walk(rows, &first..&last, |key| {
        if let Key::Task(Task::Step(agent)) = key {
            Some((agent, Task::Step(agent)))
        } else {
            None
        }
    });
    let [first, last] = ends.map(|agent| {
        let call = CallName {
            agent,
            effect: EffectId::FIRST,
        };
        Key::Task(Task::Claim(Attempt { call, number: 0 }))
    });
    let claims = walk(rows, &first..&last, |key| {
        if let Key::Task(Task::Claim(attempt)) = key {
            Some((attempt.call.agent, Task::Claim(attempt)))
        } else {
            None
        }
    });
    let mut waiting = Vec::new();
    for row in steps.chain(claims) {
        let ((agent, task), ()) = row?;
        let around = state::boundaries(rows, state::agent(rows, agent)?.boundary)?;
        if around.iter().any(|(id, _)| *id == boundary) {
            waiting.push(task);
        }
    }
    Ok(waiting)
}

/// When the next [`Tick`](crate::Record::Tick) has something to do.
pub fn next_wake(rows: &dyn Rows) -> io::Result<Option<Time>> {
    let first = dues(rows).next().transpose()?;
    Ok(first.map(|(time, _)| time))
}

/// What happens at a time, in this order.
pub(crate) fn dues(rows: &dyn Rows) -> impl Iterator<Item = io::Result<(Time, Due)>> {
    tasks_from(rows, FIRST_WAKE).map_while(|task| match task {
        Ok(Task::Wake(time, due)) => Some(Ok((time, due))),
        Ok(_) => None,
        Err(error) => Some(Err(error)),
    })
}

fn tasks_from(rows: &dyn Rows, first: Task) -> impl Iterator<Item = io::Result<Task>> {
    walk(rows, &Key::Task(first)..&Key::Task(LAST), |key| {
        if let Key::Task(task) = key {
            Some(task)
        } else {
            None
        }
    })
    .map(|row| row.map(|(task, ())| task))
}

/// Not above any other task.
const FIRST: Task = Task::Step(AgentRef::FIRST);

/// Above any other task, since no agent has this birth.
const LAST: Task = Task::Wake(
    Time(u64::MAX),
    Due::Erase(AgentRef {
        id: AgentId(u128::MAX),
        birth: RecordNumber(u64::MAX),
    }),
);

/// Not above any other task with a time.
const FIRST_WAKE: Task = Task::Wake(
    Time(0),
    Due::Forget(
        Caller::FIRST,
        RequestId {
            made: Time(0),
            nonce: 0,
        },
    ),
);
