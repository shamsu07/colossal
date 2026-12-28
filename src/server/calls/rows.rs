//! What the log says of a call now.

use std::io;

use colossal_core::{
    Attempt, Boundary, BoundaryId, CallName, CallState, EffectId, Found, Key, Part, Prefix, Row,
    Rows, Section, ToolRequest, find_tool,
};

/// To which client and customer a boundary belongs.
pub(super) fn whose(rows: &dyn Rows, boundary: BoundaryId) -> io::Result<Prefix> {
    let head = rows.get(&Key::Boundary(boundary, Section::Head))?;
    let head = head.map(Boundary::try_from).transpose()?;
    // One that is gone has no calls.
    Ok(head.map_or(Prefix::NONE, |head| head.prefix))
}

/// What a call sends and the tool that it goes through, if its agent still has that.
pub(super) fn find(rows: &dyn Rows, attempt: Attempt) -> io::Result<Option<(ToolRequest, Found)>> {
    let Some(request) = read(rows, attempt, Part::Request)? else {
        return Ok(None);
    };
    let found = tool(rows, attempt, &request)?;
    Ok(found.map(|found| (request, found)))
}

pub(super) fn tool(
    rows: &dyn Rows,
    attempt: Attempt,
    request: &ToolRequest,
) -> io::Result<Option<Found>> {
    let agent = attempt.call.agent;
    let found = find_tool(rows, agent, &request.address, Some(&request.tool))?;
    Ok(found.ok())
}

/// The state of an attempt, if it is the last of its call.
pub(super) fn state(rows: &dyn Rows, attempt: Attempt) -> io::Result<Option<CallState>> {
    let call: Option<colossal_core::Call> = read(rows, attempt, Part::Call)?;
    let call = call.filter(|call| call.attempt == attempt.number);
    Ok(call.map(|call| call.state))
}

fn read<T>(rows: &dyn Rows, attempt: Attempt, part: fn(EffectId) -> Part) -> io::Result<Option<T>>
where
    T: TryFrom<Row, Error = io::Error>,
{
    let CallName { agent, effect } = attempt.call;
    let row = rows.get(&Key::Agent(agent, part(effect)))?;
    row.map(T::try_from).transpose()
}
