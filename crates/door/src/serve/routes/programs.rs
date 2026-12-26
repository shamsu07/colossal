//! Programs, tools and the keys of tools.

use colossal_core::{BoundaryChange, CodeVersion};

use crate::ask::{Change, ProgramChange, Question, ToolChange, ToolSecret};
use crate::form;
use crate::problem::Problem;
use crate::view;

use super::super::form::Form;

type Result<T> = std::result::Result<T, Problem>;

pub(super) fn list(form: &mut Form) -> Result<Question> {
    Ok(Question::Programs(form.page()?))
}

pub(super) fn one(form: &mut Form) -> Result<Question> {
    Ok(Question::Program(form.name()))
}

pub(super) fn put(form: &mut Form) -> Result<Change> {
    let text = form.text();
    Ok(Change::Program(form.name(), ProgramChange::Put(text)))
}

pub(super) fn remove(form: &mut Form) -> Result<Change> {
    Ok(Change::Program(form.name(), ProgramChange::Remove))
}

pub(super) fn use_version(form: &mut Form) -> Result<Change> {
    let form::Version { version } = form.json()?;
    let change = ProgramChange::Use(CodeVersion(version));
    Ok(Change::Program(form.name(), change))
}

pub(super) fn offered(form: &mut Form) -> Result<Question> {
    Ok(Question::OfferedProgram(form.name()))
}

pub(super) fn take(form: &mut Form) -> Result<Change> {
    let form::Version { version } = form.json()?;
    let change = ProgramChange::Take(CodeVersion(version));
    Ok(Change::Program(form.name(), change))
}

pub(super) fn tools(_: &mut Form) -> Result<Question> {
    Ok(Question::Tools)
}

pub(super) fn tool(form: &mut Form) -> Result<Question> {
    Ok(Question::Tool(form.name()))
}

pub(super) fn put_tool(form: &mut Form) -> Result<Change> {
    let tool: view::Tool = form.json()?;
    Ok(Change::Tool(form.name(), ToolChange::Put(tool.into())))
}

pub(super) fn remove_tool(form: &mut Form) -> Result<Change> {
    Ok(Change::Tool(form.name(), ToolChange::Remove))
}

pub(super) fn accept_tool(form: &mut Form) -> Result<Change> {
    let line: view::Line = form.json()?;
    Ok(Change::Boundary(BoundaryChange::Accept {
        tool: form.name(),
        line: line.into(),
    }))
}

pub(super) fn put_key(form: &mut Form) -> Result<Change> {
    let form::ToolKey { key } = form.json()?;
    let change = ToolChange::PutKey(ToolSecret(key));
    Ok(Change::Tool(form.name(), change))
}

pub(super) fn remove_key(form: &mut Form) -> Result<Change> {
    Ok(Change::Tool(form.name(), ToolChange::RemoveKey))
}
