//! What a leader has to do, as rows.
//!
//! These rows are the leader's whole memory. [`apply`](crate::apply) returns those that a record
//! wrote, and a new leader reads them all, so it needs to know nothing about the agents that sleep.

use std::io;

use crate::boundary::Prefix;
use crate::ids::{
    AgentId, AgentRef, Attempt, BoundaryId, CallName, Caller, CodeVersion, EffectId, Name, Place,
    RecordNumber, RequestId, Time, TurnNumber,
};
use crate::key::Key;
use crate::rows::{Rows, walk};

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
    tasks_between(rows, FIRST, LAST)
}

/// The steps and the `once` calls that wait in the agents of a client or customer, from this one on. The
/// ids of these agents begin alike, so nothing of others is looked at.
pub fn waiting_of(
    rows: &dyn Rows,
    of: Prefix,
    from: Option<Task>,
) -> impl Iterator<Item = io::Result<Task>> {
    let (first, last) = of.ids();
    // No agent has the last birth.
    let ends = [(first, 0), (last, u64::MAX)].map(|(id, birth)| AgentRef {
        id,
        birth: RecordNumber(birth),
    });
    let first_claim = |agent| Attempt {
        call: CallName {
            agent,
            effect: EffectId::FIRST,
        },
        number: 0,
    };
    let steps = ends.map(Task::Step);
    let claims = ends.map(|agent| Task::Claim(first_claim(agent)));
    let from = from.unwrap_or(FIRST);
    [steps, claims].into_iter().flat_map(move |[first, last]| {
        let first = first.max(from.clone()).min(last.clone());
        tasks_between(rows, first, last)
    })
}

/// When the next [`Tick`](crate::Record::Tick) has something to do.
pub fn next_wake(rows: &dyn Rows) -> io::Result<Option<Time>> {
    let first = dues(rows).next().transpose()?;
    Ok(first.map(|(time, _)| time))
}

/// What happens at a time, in this order.
pub(crate) fn dues(rows: &dyn Rows) -> impl Iterator<Item = io::Result<(Time, Due)>> {
    tasks_between(rows, FIRST_WAKE, LAST).map_while(|task| match task {
        Ok(Task::Wake(time, due)) => Some(Ok((time, due))),
        Ok(_) => None,
        Err(error) => Some(Err(error)),
    })
}

fn tasks_between(
    rows: &dyn Rows,
    first: Task,
    last: Task,
) -> impl Iterator<Item = io::Result<Task>> {
    walk(rows, &Key::Task(first)..&Key::Task(last), |key| {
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
