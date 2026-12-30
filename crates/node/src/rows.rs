//! What a node reads of the core's rows.

use std::io;
use std::sync::Arc;

use colossal_core::{
    Agent, AgentRef, Attempt, Boundary, BoundaryId, Call, CallName, CallState, GatewayId, Key,
    Part, Row, Rows, Section, Wait,
};

use crate::action::Errand;

pub(crate) fn head(rows: &dyn Rows, agent: AgentRef) -> io::Result<Option<Arc<Agent>>> {
    read(rows, agent, Part::Head)
}

/// One that is there.
pub(crate) fn boundary(rows: &dyn Rows, id: BoundaryId) -> io::Result<Arc<Boundary>> {
    let row = rows.get(&Key::Boundary(id, Section::Head))?;
    row.ok_or_else(missing)?.try_into()
}

fn call(rows: &dyn Rows, name: CallName) -> io::Result<Option<Call>> {
    read(rows, name.agent, Part::Call(name.effect))
}

/// The gateway that may have sent this attempt, as long as the log lacks what became of it.
pub(crate) fn claimed_by(rows: &dyn Rows, attempt: Attempt) -> io::Result<Option<GatewayId>> {
    let last = call(rows, attempt.call)?.filter(|call| call.attempt == attempt.number);
    Ok(last.and_then(|call| match call.state {
        CallState::Claimed { gateway, .. } => Some(gateway),
        CallState::Paused { .. }
        | CallState::Asking
        | CallState::Ready { .. }
        | CallState::Sent { .. }
        | CallState::Unknown { .. } => None,
    }))
}

/// Whether this attempt still waits for a gateway.
pub(crate) fn is_ready(rows: &dyn Rows, attempt: Attempt) -> io::Result<bool> {
    let last = call(rows, attempt.call)?.filter(|call| call.attempt == attempt.number);
    Ok(last.is_some_and(|call| matches!(call.state, CallState::Ready { .. })))
}

/// What it takes to send an attempt that someone waits for.
pub(crate) fn errand(
    rows: &dyn Rows,
    attempt: Attempt,
    gateway: Option<GatewayId>,
) -> io::Result<Errand> {
    let CallName { agent, effect } = attempt.call;
    let call = call(rows, attempt.call)?.ok_or_else(missing)?;
    let wait: Wait = read(rows, agent, Part::Wait(effect))?.ok_or_else(missing)?;
    let request = read(rows, agent, Part::Request(effect))?.ok_or_else(missing)?;
    Ok(Errand {
        attempt,
        gateway,
        terms: call.terms,
        deadline: wait.deadline,
        request,
    })
}

fn read<T>(rows: &dyn Rows, agent: AgentRef, part: Part) -> io::Result<Option<T>>
where
    T: TryFrom<Row, Error = io::Error>,
{
    let row = rows.get(&Key::Agent(agent, part))?;
    row.map(T::try_from).transpose()
}

fn missing() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "a row that others speak of isn't there",
    )
}
