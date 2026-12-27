//! Pausing and deleting a boundary, with everything inside.
//!
//! A boundary stops at once, because each step and call looks at every level around it. Deleting what
//! is inside takes several goes: its agents end, their rows go, and the boundary itself goes last,
//! when nothing counts in it any more.

use std::io;
use std::sync::Arc;

use crate::boundary::{Boundary, Life};
use crate::changes::{Changes, Rest};
use crate::error::{Refusal, Result};
use crate::ids::{BoundaryId, Name, Place, Time};
use crate::key::{Key, Part, Section};
use crate::limits;
use crate::rows::{Rows, read};
use crate::state;
use crate::task::{Due, Task};
use crate::tree::{self, members};
use crate::walls::Door;

impl Changes<'_> {
    pub(super) fn pause_boundary(&mut self, id: BoundaryId) -> Result<()> {
        self.change_life(id, Life::Running, Life::Paused)
    }

    pub(super) fn resume_boundary(&mut self, id: BoundaryId) -> Result<()> {
        self.resumed = Some(id);
        self.change_life(id, Life::Paused, Life::Running)
    }

    fn change_life(&mut self, id: BoundaryId, from: Life, to: Life) -> Result<()> {
        if self.boundary(id)?.life != from {
            return Err(Refusal::WrongState.into());
        }
        Ok(self.set_life(id, to)?)
    }

    fn set_life(&mut self, id: BoundaryId, life: Life) -> io::Result<()> {
        let key = Key::Boundary(id, Section::Head);
        self.update(key, |boundary: &mut Boundary| boundary.life = life)
    }

    /// Deletes a boundary. The rows of its agents are kept until `keep`.
    pub(super) fn delete_boundary(&mut self, id: BoundaryId, keep: Time) -> io::Result<()> {
        let head = tree::boundary(self, id)?;
        let keep = match head.life {
            Life::Ending { keep: before } => before.min(keep),
            Life::Running | Life::Paused => keep,
        };
        self.set_life(id, Life::Ending { keep })?;
        self.free_name(id, &head)?;
        self.clear_later(id, Place::FIRST)
    }

    /// The name that a boundary has where it was made can go to another one.
    fn free_name(&mut self, id: BoundaryId, head: &Boundary) -> io::Result<()> {
        let name = head.name.clone();
        let key = match (head.maker, head.parent) {
            (Some(maker), _) => Key::Agent(maker, Part::Boundary(name)),
            (None, Some(parent)) => Key::Boundary(parent, Section::Boundary(name)),
            (None, None) => return Ok(()),
        };
        if read(self, &key)? != Some(id) {
            return Ok(());
        }
        self.delete(&key)?;
        match head.maker {
            Some(maker) => self.update_agent(maker, |maker| maker.inside -= 1),
            None => Ok(()),
        }
    }

    fn clear_later(&mut self, id: BoundaryId, first: Place) -> io::Result<()> {
        self.write(Key::Task(Task::Wake(self.now, Due::Clear(id, first))), ())
    }

    /// Ends the members of a boundary from this one on, or deletes its own rows if it has none.
    pub(super) fn clear(&mut self, id: BoundaryId, first: Place) -> io::Result<()> {
        let head: Option<Arc<Boundary>> = read(self, &Key::Boundary(id, Section::Head))?;
        let Some(head) = head else {
            return Ok(());
        };
        let Life::Ending { keep } = head.life else {
            return Ok(());
        };
        if head.members == 0 && first == Place::FIRST {
            return self.remove_boundary(id, &head);
        }
        let members = members(self, id, first).take(limits::ROWS_AT_ONCE + 1);
        let mut members: Vec<Place> = members.collect::<io::Result<_>>()?;
        if members.len() > limits::ROWS_AT_ONCE
            && let Some(next) = members.pop()
        {
            self.clear_later(id, next)?;
        }
        for member in members {
            match member {
                Place::Boundary(inner) => self.delete_boundary(inner, keep)?,
                Place::Agent(agent) => {
                    let task = match state::find_living(self, agent)? {
                        Some(_) => Task::Wake(self.now, Due::End(agent)),
                        None => Task::Wake(keep, Due::Erase(agent)),
                    };
                    self.write(Key::Task(task), ())?;
                }
            }
        }
        Ok(())
    }

    fn remove_boundary(&mut self, id: BoundaryId, head: &Boundary) -> io::Result<()> {
        if self.take_doors(Place::Boundary(id))? == Rest::Something {
            return self.clear_later(id, Place::FIRST);
        }
        // Before these comes the head, and between them were the members.
        let first = Key::Boundary(id, Section::Program(Name::default()));
        let members = Key::Boundary(id, Section::Member(Place::FIRST));
        let doors = Section::Door(Place::FIRST, Box::new(Door::Among));
        for keys in [first..members, id.rows_from(doors)] {
            if self.delete_some(&keys)? == Rest::Something {
                return self.clear_later(id, Place::FIRST);
            }
        }
        self.count_bytes()?;
        self.delete(&Key::Boundary(id, Section::Head))?;
        if let Some(maker) = head.maker {
            self.update_agent(maker, |maker| maker.made -= 1)?;
        }
        match head.parent {
            Some(parent) => self.leave_boundary(parent, Place::Boundary(id)),
            None => Ok(()),
        }
    }

    /// Takes away a member whose rows are gone. If its boundary only waited for it, that goes too.
    pub(super) fn leave_boundary(&mut self, id: BoundaryId, gone: Place) -> io::Result<()> {
        self.delete(&Key::Boundary(id, Section::Member(gone)))?;
        let key = Key::Boundary(id, Section::Head);
        self.update(key, |boundary: &mut Boundary| boundary.members -= 1)?;
        let boundary = tree::boundary(self, id)?;
        match boundary.life {
            Life::Ending { .. } if boundary.members == 0 => self.clear_later(id, Place::FIRST),
            Life::Ending { .. } | Life::Running | Life::Paused => Ok(()),
        }
    }

    /// Until when the rows of an agent in `boundary` are kept that ends now.
    pub(super) fn keep_until(&self, boundary: BoundaryId) -> io::Result<Time> {
        let mut keep = self.now.after(limits::HISTORY);
        for (_, level) in state::boundaries(self, boundary)? {
            if let Life::Ending { keep: earlier } = level.life {
                keep = keep.min(earlier);
            }
        }
        Ok(keep)
    }
}
