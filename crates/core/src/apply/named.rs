//! Named values and lists. An open turn writes drafts beside them, which count for everyone else
//! when the turn is done, and go when it fails.

use std::io;

use crate::agent::Span;
use crate::changes::Changes;
use crate::ids::{AgentRef, Name, StepNumber};
use crate::limits;
use crate::rows::{Key, Part, Rows, read};
use crate::state;
use crate::task::{Due, Task};

impl Changes<'_> {
    /// Sets a value, or deletes it with None.
    pub(super) fn draft_value(
        &mut self,
        agent: AgentRef,
        name: Name,
        step: StepNumber,
        value: Option<Vec<u8>>,
    ) -> io::Result<()> {
        self.write(Key::Agent(agent, Part::ValueDraft(name, step)), value)
    }

    pub(super) fn append(
        &mut self,
        agent: AgentRef,
        list: Name,
        step: StepNumber,
        item: Vec<u8>,
    ) -> io::Result<()> {
        let mut span = state::span(self, agent, &list, step.next())?;
        self.write(Key::Agent(agent, Part::Item(list.clone(), span.end)), item)?;
        span.end += 1;
        self.write(Key::Agent(agent, Part::ListDraft(list, step)), span)
    }

    pub(super) fn cut(
        &mut self,
        agent: AgentRef,
        list: Name,
        step: StepNumber,
        items: u64,
    ) -> io::Result<()> {
        let mut span = state::span(self, agent, &list, step.next())?;
        span.start += items.min(span.len());
        self.write(Key::Agent(agent, Part::ListDraft(list, step)), span)
    }

    /// Makes the open turn's writes count.
    pub(super) fn publish(&mut self, agent: AgentRef) -> io::Result<()> {
        for (name, value) in state::value_drafts(self, agent, StepNumber::LAST)? {
            let key = Key::Agent(agent, Part::Value(name));
            match value {
                Some(value) => self.write(key, value)?,
                None => self.delete(&key)?,
            }
        }
        for (list, span) in state::list_drafts(self, agent, StepNumber::LAST)? {
            self.write(Key::Agent(agent, Part::List(list.clone())), span)?;
            self.trim(agent, list)?;
        }
        self.delete_drafts(agent)
    }

    /// Forgets the open turn's writes.
    pub(super) fn unwrite(&mut self, agent: AgentRef) -> io::Result<()> {
        for (list, _) in state::list_drafts(self, agent, StepNumber::LAST)? {
            let saved: Option<Span> = read(self, &Key::Agent(agent, Part::List(list.clone())))?;
            let first = Part::Item(list.clone(), saved.unwrap_or_default().end);
            self.delete_parts(
                agent,
                first,
                usize::MAX,
                |part| matches!(part, Part::Item(name, _) if *name == list),
            )?;
        }
        self.delete_drafts(agent)
    }

    fn delete_drafts(&mut self, agent: AgentRef) -> io::Result<()> {
        let first = Part::ValueDraft(Name::default(), StepNumber(0));
        self.delete_parts(agent, first, usize::MAX, |part| {
            matches!(part, Part::ValueDraft(..) | Part::ListDraft(..))
        })?;
        Ok(())
    }

    /// Deletes the items that were cut off a list, and the list if it is empty then. A long list
    /// takes several goes.
    pub(super) fn trim(&mut self, agent: AgentRef, list: Name) -> io::Result<()> {
        let key = Key::Agent(agent, Part::List(list.clone()));
        let span: Option<Span> = read(self, &key)?;
        let Some(span) = span else { return Ok(()) };
        let first = Part::Item(list.clone(), 0);
        let deleted = self.delete_parts(agent, first, limits::ROWS_AT_ONCE, |part| {
            matches!(part, Part::Item(name, number) if *name == list && *number < span.start)
        })?;
        if deleted == limits::ROWS_AT_ONCE {
            return self.write(Key::Task(Task::Wake(self.now, Due::Trim(agent, list))), ());
        }
        if span.is_empty() {
            self.delete(&key)?;
        }
        Ok(())
    }
}
