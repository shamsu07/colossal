//! Messages and their replies, agents, and what agents ask of people.

use colossal_core::{AgentChange, Millis, Setup, TurnNumber, Verdict};

use crate::ask::{CallChange, Change, Finding, Question};
use crate::form;
use crate::problem::{Code, Problem};
use crate::units::{Hash, Limits};

use super::super::form::{Form, Stay};

type Result<T> = std::result::Result<T, Problem>;

pub(super) fn message(form: &mut Form) -> Result<Change> {
    form.read_stay()?;
    let message: form::Message = form.json()?;
    let otherwise_make = match (message.program, message.limits) {
        (Some(program), limits) => Some(Setup {
            program: program.as_str().into(),
            limits: limits.unwrap_or_default().into(),
        }),
        (None, None) => None,
        (None, Some(_)) => {
            let message = "limits are for an agent that is made, so name its program too";
            return Err(Problem::bad_request(message));
        }
    };
    Ok(Change::Message {
        agent: form.name(),
        text: message.text.into(),
        otherwise_make,
    })
}

pub(super) fn make(form: &mut Form) -> Result<Change> {
    form.read_stay()?;
    let new: form::NewAgent = form.json()?;
    Ok(Change::MakeAgent {
        agent: new.name.as_str().into(),
        text: new.text.into(),
        setup: Setup {
            program: new.program.as_str().into(),
            limits: new.limits.into(),
        },
    })
}

pub(super) fn request(form: &mut Form) -> Result<Question> {
    form.read_stay()?;
    let id = form.id(Code::NoRequest)?;
    match form.stay {
        Stay::No => Ok(Question::Request(id)),
        Stay::For(_) => Ok(Question::Reply(id)),
        Stay::Watching => {
            let message = "to hear a reply as it is written, send the message again under its id";
            Err(Problem::bad_request(message))
        }
    }
}

pub(super) fn list(form: &mut Form) -> Result<Question> {
    Ok(Question::Agents(form.page()?))
}

pub(super) fn one(form: &mut Form) -> Result<Question> {
    Ok(Question::Agent(form.name()))
}

pub(super) fn why(form: &mut Form) -> Result<Question> {
    Ok(Question::Why(form.name()))
}

pub(super) fn turns(form: &mut Form) -> Result<Question> {
    Ok(Question::Turns(form.name()))
}

pub(super) fn watch(form: &mut Form) -> Result<Question> {
    form.stay = Stay::Watching;
    Ok(Question::Watch(form.name()))
}

pub(super) fn values(form: &mut Form) -> Result<Question> {
    Ok(Question::Values(form.name(), form.page()?))
}

pub(super) fn value(form: &mut Form) -> Result<Question> {
    Ok(Question::Value {
        agent: form.name(),
        value: form.name(),
    })
}

pub(super) fn lists(form: &mut Form) -> Result<Question> {
    Ok(Question::Lists(form.name(), form.page()?))
}

pub(super) fn items(form: &mut Form) -> Result<Question> {
    Ok(Question::Items {
        agent: form.name(),
        list: form.name(),
        from: form.number("from")?.unwrap_or(0),
        limit: form.limit()?,
    })
}

pub(super) fn end(form: &mut Form) -> Result<Change> {
    Ok(Change::Agent(form.name(), AgentChange::End))
}

pub(super) fn hold(form: &mut Form) -> Result<Change> {
    Ok(Change::Agent(form.name(), AgentChange::Hold))
}

pub(super) fn resume(form: &mut Form) -> Result<Change> {
    Ok(Change::Agent(form.name(), AgentChange::Resume))
}

pub(super) fn end_turn(form: &mut Form) -> Result<Change> {
    let form::Turn { turn } = form.json()?;
    let change = AgentChange::EndTurn(TurnNumber(turn));
    Ok(Change::Agent(form.name(), change))
}

pub(super) fn program(form: &mut Form) -> Result<Change> {
    let form::Program { program } = form.json()?;
    let change = AgentChange::Program(program.as_str().into());
    Ok(Change::Agent(form.name(), change))
}

pub(super) fn limits(form: &mut Form) -> Result<Change> {
    let limits: Limits = form.json()?;
    Ok(Change::Agent(
        form.name(),
        AgentChange::Limit(limits.into()),
    ))
}

pub(super) fn asked(form: &mut Form) -> Result<Question> {
    Ok(Question::Asked(form.id(Code::NoCall)?))
}

pub(super) fn called(form: &mut Form) -> Result<Question> {
    Ok(Question::Called(form.id(Code::NoCall)?))
}

pub(super) fn answer(form: &mut Form) -> Result<Change> {
    let form::Reply { text } = form.json()?;
    let question = form.id(Code::NoCall)?;
    Ok(Change::Call(question, CallChange::Answer(text.into())))
}

pub(super) fn agree(form: &mut Form) -> Result<Change> {
    let form::Yes { request, seconds } = form.json()?;
    let lasts = Millis(seconds.saturating_mul(1_000));
    decide(form, request, Verdict::Yes { lasts })
}

pub(super) fn refuse(form: &mut Form) -> Result<Change> {
    let form::No { request } = form.json()?;
    decide(form, request, Verdict::No)
}

fn decide(form: &mut Form, Hash(request): Hash, verdict: Verdict) -> Result<Change> {
    let call = form.id(Code::NoCall)?;
    Ok(Change::Call(call, CallChange::Decide(request, verdict)))
}

pub(super) fn settle(form: &mut Form) -> Result<Change> {
    let found: form::Finding = form.json()?;
    let cost = found.cost.into();
    let finding = match (found.happened, found.answer) {
        (true, answer) => Finding::Happened {
            answer: answer.unwrap_or_default(),
            cost,
        },
        (false, None) => Finding::DidNotHappen { cost },
        (false, Some(_)) => {
            return Err(Problem::bad_request(
                "a call that didn't happen has no answer",
            ));
        }
    };
    let call = form.id(Code::NoCall)?;
    Ok(Change::Call(call, CallChange::Settle(finding)))
}
