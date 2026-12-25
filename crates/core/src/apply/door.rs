//! Opening and shutting doors.

use std::io;

use crate::boundary::Boundary;
use crate::changes::{Changes, Rest};
use crate::error::Breach;
use crate::ids::{AgentRef, Place, RecordNumber};
use crate::key::{Key, Part, Section};
use crate::limits;
use crate::record::{Member, OwnDoor, Within};
use crate::rows::{Rows, read, walk};
use crate::tree;
use crate::walls::{Door, Lock};

use super::step::Halt;

/// A door is for those that are directly inside its place, and this one isn't.
pub(super) struct NotInside;

impl Changes<'_> {
    pub(super) fn turn_lock(
        &mut self,
        at: Place,
        door: Door,
        lock: Lock,
    ) -> io::Result<Result<(), NotInside>> {
        match (door, at) {
            (Door::Among, Place::Boundary(id)) => {
                let key = Key::Boundary(id, Section::Head);
                self.update(key, |boundary: &mut Boundary| boundary.among = lock)?;
            }
            (Door::Among, Place::Agent(agent)) => {
                self.update_agent(agent, |agent| agent.among = lock)?;
            }
            (Door::Between { .. } | Door::Out(_) | Door::In(_) | Door::InFrom { .. }, _) => {
                match lock {
                    Lock::Shut => {
                        for key in door.keys(at) {
                            self.delete(&key)?;
                        }
                    }
                    Lock::Open => {
                        for member in door.members() {
                            if !self.is_directly_in(member, at)? {
                                return Ok(Err(NotInside));
                            }
                        }
                        for key in door.keys(at) {
                            self.write(key, ())?;
                        }
                    }
                }
            }
        }
        Ok(Ok(()))
    }

    /// A lock in what an agent runs.
    pub(super) fn turn_own_lock(
        &mut self,
        agent: AgentRef,
        within: &Within,
        door: &OwnDoor,
        lock: Lock,
    ) -> Result<(), Halt> {
        let (_, at) = self.within(agent, within)?;
        let door = match door {
            OwnDoor::Among => Door::Among,
            OwnDoor::Between { from, to } => Door::Between {
                from: self.own_member(agent, from)?,
                to: self.own_member(agent, to)?,
            },
            OwnDoor::Out(member) => Door::Out(self.own_member(agent, member)?),
            OwnDoor::In(member) => Door::In(self.own_member(agent, member)?),
        };
        let turned = self.turn_lock(at, door, lock)?;
        turned.map_err(|NotInside| Breach::NotInside.into())
    }

    fn own_member(&self, agent: AgentRef, member: &Member) -> Result<Place, Halt> {
        match member {
            Member::Boundary(name) => Ok(Place::Boundary(self.own_boundary(agent, name)?)),
            Member::Agent(id) => {
                let birth: Option<RecordNumber> = read(self, &Key::Address(*id))?;
                let birth = birth.ok_or(Breach::NotInside)?;
                Ok(Place::Agent(AgentRef { id: *id, birth }))
            }
        }
    }

    fn is_directly_in(&self, member: Place, at: Place) -> io::Result<bool> {
        let head = match member {
            Place::Boundary(id) => Key::Boundary(id, Section::Head),
            Place::Agent(agent) => Key::Agent(agent, Part::Head),
        };
        Ok(self.get(&head)?.is_some() && tree::around(self, member)? == Some(at))
    }

    /// Deletes the first doors that a member which is going has in the place around it.
    pub(super) fn take_doors(&mut self, member: Place) -> io::Result<Rest> {
        let Some(at) = tree::around(self, member)? else {
            return Ok(Rest::Nothing);
        };
        let keys = match at {
            Place::Boundary(id) => id.rows_from(Section::Door(member, Door::Among)),
            Place::Agent(agent) => agent.rows_from(Part::Door(member, Door::Among)),
        };
        let doors = walk(self, &keys.start..&keys.end, |key| match key {
            Key::Boundary(_, Section::Door(of, door)) | Key::Agent(_, Part::Door(of, door))
                if of == member =>
            {
                Some(door)
            }
            _ => None,
        });
        let doors: Vec<(Door, ())> = doors
            .take(limits::ROWS_AT_ONCE)
            .collect::<io::Result<_>>()?;
        for (door, ()) in &doors {
            self.turn_lock(at, *door, Lock::Shut)?.unwrap_or(());
        }
        Ok(if doors.len() == limits::ROWS_AT_ONCE {
            Rest::Something
        } else {
            Rest::Nothing
        })
    }
}
