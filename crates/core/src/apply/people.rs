//! Adding and removing people, and who may see into a boundary from above.

use crate::boundary::{Boundary, Privacy};
use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::event::length;
use crate::ids::{BoundaryId, Caller, Digest, Name, Place, RecordNumber};
use crate::key::{Key, Section};
use crate::limits;
use crate::people::{Look, Person, Right, find_person};
use crate::rows::{ROW, Rows};

impl Changes<'_> {
    /// Whoever has this key has every right everywhere.
    pub(super) fn put_first_person(&mut self, name: Name, key: Digest) -> Result<()> {
        if !name.is_proper() {
            return Err(Refusal::BadName.into());
        }
        let Caller { home, number } = Caller::FIRST;
        let rights = Right::ALL.into();
        let person = Person { name, key, rights };
        Ok(self.write(Key::Boundary(home, Section::Person(number)), person)?)
    }

    pub(super) fn add_person(
        &mut self,
        giver: Caller,
        boundary: BoundaryId,
        person: Person,
    ) -> Result<()> {
        self.check_rights(giver, &person)?;
        self.boundary_for_people(boundary)?;
        if !person.name.is_proper() {
            return Err(Refusal::BadName.into());
        }
        let more = ROW + length(person.name.0.as_bytes());
        if let Some(level) = self.crowded(Place::Boundary(boundary), more)? {
            return Err(Refusal::NoRoom(level).into());
        }
        let key = Key::Boundary(boundary, Section::Person(self.number));
        Ok(self.write(key, person)?)
    }

    /// Takes a key back. Nobody can take back their own, so whoever has every right in a boundary
    /// stays, or another who has them too.
    pub(super) fn remove_person(&mut self, remover: Caller, caller: Caller) -> Result<()> {
        if remover == caller {
            return Err(Refusal::OwnKey.into());
        }
        let person = find_person(self, caller)?.ok_or(Refusal::NoPerson)?;
        self.check_rights(remover, &person)?;
        let key = Key::Boundary(caller.home, Section::Person(caller.number));
        Ok(self.delete(&key)?)
    }

    /// Nobody can give or take a right that they don't have.
    fn check_rights(&self, caller: Caller, other: &Person) -> Result<()> {
        let person = find_person(self, caller)?.ok_or(Refusal::NoPerson)?;
        match other.rights.difference(&person.rights).next() {
            Some(right) => Err(Refusal::NoRight(*right).into()),
            None => Ok(()),
        }
    }

    /// Those around a boundary put two people in charge of it who are at home there and have every
    /// right. From then on it is private, and only those inside can show it. There are two because a
    /// key can be lost, and nobody else could ever open the boundary.
    pub(super) fn entrust(&mut self, id: BoundaryId, people: [RecordNumber; 2]) -> Result<()> {
        let borrowers = self.boundary_for_people(id)?.borrowers;
        self.turn_privacy(id, Privacy::Shared, Privacy::Private)?;
        if borrowers > 0 {
            return Err(Refusal::RunsOthersPrograms.into());
        }
        if people[0] == people[1] {
            return Err(Refusal::NotInCharge.into());
        }
        for number in people {
            let person = find_person(self, Caller { home: id, number })?;
            if person.is_none_or(|person| person.rights.len() < Right::ALL.len()) {
                return Err(Refusal::NotInCharge.into());
            }
        }
        Ok(())
    }

    pub(super) fn turn_privacy(
        &mut self,
        id: BoundaryId,
        from: Privacy,
        to: Privacy,
    ) -> Result<()> {
        if self.boundary(id)?.privacy != from {
            return Err(Refusal::WrongState.into());
        }
        let key = Key::Boundary(id, Section::Head);
        Ok(self.update(key, |boundary: &mut Boundary| boundary.privacy = to)?)
    }

    /// Someone above looks into a boundary that is shown to them. Those inside find out from the
    /// record, and who looked last from the row.
    pub(super) fn look(&mut self, caller: Caller, id: BoundaryId) -> Result<()> {
        if self.boundary(id)?.privacy != Privacy::Shown {
            return Err(Refusal::WrongState.into());
        }
        if let Some(level) = self.crowded(Place::Boundary(id), ROW)? {
            return Err(Refusal::NoRoom(level).into());
        }
        let until = self.now.after(limits::LOOK);
        let key = Key::Boundary(id, Section::Look(caller));
        Ok(self.write(key, Look { until })?)
    }
}
