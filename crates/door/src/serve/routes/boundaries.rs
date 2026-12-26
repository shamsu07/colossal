//! Boundaries, people, what needs a person, and the machines.

use colossal_core::{BoundaryChange, Digest, Lock, RecordNumber};

use crate::ask::{Change, Door, NewKey, PersonChange, Question};
use crate::form;
use crate::key::Secret;
use crate::problem::{Code, Problem};
use crate::units::Limits;
use crate::view;

use super::super::form::Form;

type Result<T> = std::result::Result<T, Problem>;

pub(super) fn list(form: &mut Form) -> Result<Question> {
    Ok(Question::Boundaries(form.page()?))
}

pub(super) fn make(form: &mut Form) -> Result<Change> {
    let form::NewBoundary { name, limits } = form.json()?;
    Ok(Change::MakeBoundary(name.as_str().into(), limits.into()))
}

pub(super) fn one(_: &mut Form) -> Result<Question> {
    Ok(Question::Boundary)
}

pub(super) fn delete(_: &mut Form) -> Result<Change> {
    Ok(Change::Boundary(BoundaryChange::Delete))
}

pub(super) fn limits(form: &mut Form) -> Result<Change> {
    let limits: Limits = form.json()?;
    Ok(Change::Boundary(BoundaryChange::Limit(limits.into())))
}

pub(super) fn pause(_: &mut Form) -> Result<Change> {
    Ok(Change::Boundary(BoundaryChange::Pause))
}

pub(super) fn resume(_: &mut Form) -> Result<Change> {
    Ok(Change::Boundary(BoundaryChange::Resume))
}

pub(super) fn hand(form: &mut Form) -> Result<Change> {
    let form::Tool { tool } = form.json()?;
    Ok(Change::Boundary(BoundaryChange::Hand(tool.as_str().into())))
}

pub(super) fn take_back(form: &mut Form) -> Result<Change> {
    let form::Tool { tool } = form.json()?;
    let change = BoundaryChange::TakeBack(tool.as_str().into());
    Ok(Change::Boundary(change))
}

pub(super) fn allow_own_tools(_: &mut Form) -> Result<Change> {
    Ok(Change::Boundary(BoundaryChange::OwnTools(Lock::Open)))
}

pub(super) fn forbid_own_tools(_: &mut Form) -> Result<Change> {
    Ok(Change::Boundary(BoundaryChange::OwnTools(Lock::Shut)))
}

pub(super) fn entrust(form: &mut Form) -> Result<Change> {
    let form::People { people } = form.json()?;
    let people = people.map(RecordNumber);
    Ok(Change::Boundary(BoundaryChange::Entrust(people)))
}

pub(super) fn show(_: &mut Form) -> Result<Change> {
    Ok(Change::Boundary(BoundaryChange::Show))
}

pub(super) fn hide(_: &mut Form) -> Result<Change> {
    Ok(Change::Boundary(BoundaryChange::Hide))
}

pub(super) fn look(_: &mut Form) -> Result<Change> {
    Ok(Change::Look)
}

pub(super) fn doors(_: &mut Form) -> Result<Question> {
    Ok(Question::Doors)
}

pub(super) fn open_door(form: &mut Form) -> Result<Change> {
    Ok(Change::Door(door(form)?, Lock::Open))
}

pub(super) fn shut_door(form: &mut Form) -> Result<Change> {
    Ok(Change::Door(door(form)?, Lock::Shut))
}

fn door(form: &mut Form) -> Result<Door> {
    Ok(match form.json()? {
        view::Door::Among => Door::Among,
        view::Door::Between { from, to } => Door::Between {
            from: from.0,
            to: to.0,
        },
        view::Door::Out { from } => Door::Out(from.0),
        view::Door::In { to, from } => {
            let from = from.map(|path| path.parse()).transpose();
            let from = from.map_err(|error: crate::name::BadName| {
                Problem::bad_request(format!("\"from\" can't be read: {error}"))
            })?;
            Door::In { to: to.0, from }
        }
    })
}

pub(super) fn me(_: &mut Form) -> Result<Question> {
    Ok(Question::Me)
}

pub(super) fn people(form: &mut Form) -> Result<Question> {
    Ok(Question::People(form.page()?))
}

pub(super) fn add_person(form: &mut Form) -> Result<Change> {
    let new: form::NewPerson = form.json()?;
    let key = if let Some(hash) = new.secret_hash {
        let hash = read_hash(&hash);
        NewKey::Theirs(hash.ok_or_else(|| {
            Problem::bad_request("\"secret_hash\" is a SHA-256 in 64 hexadecimal digits")
        })?)
    } else {
        let secret = Secret::draw()
            .map_err(|_| Problem::new(Code::Broken, "the machine has no random numbers"))?;
        let hash = secret.hash();
        form.secret = Some(secret);
        NewKey::Drawn(hash)
    };
    Ok(Change::Person(PersonChange::Add {
        name: new.name.as_str().into(),
        rights: new.rights,
        key,
    }))
}

fn read_hash(text: &str) -> Option<Digest> {
    let mut hash = [0; 32];
    if text.len() != 64 || !text.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    for (index, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * index..2 * index + 2], 16).ok()?;
    }
    Some(Digest(hash))
}

pub(super) fn remove_person(form: &mut Form) -> Result<Change> {
    let number = RecordNumber(form.id(Code::NoPerson)?);
    Ok(Change::Person(PersonChange::Remove(number)))
}

pub(super) fn stuck(form: &mut Form) -> Result<Question> {
    Ok(Question::Stuck(form.page()?))
}

pub(super) fn cluster(_: &mut Form) -> Result<Question> {
    Ok(Question::Cluster)
}

pub(super) fn metrics(_: &mut Form) -> Result<Question> {
    Ok(Question::Metrics)
}
