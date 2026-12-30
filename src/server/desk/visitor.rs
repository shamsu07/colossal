//! Who asks, whether they may, and what the names that they use stand for.
//!
//! What someone may not see looks to them as if it weren't there. So each wall on the way is checked
//! before anything behind it is looked for.

use std::io;

use colossal_core::{
    Agent, AgentRef, Boundary, BoundaryId, Caller, Denied, Key, Name, Part as Row, Person, Place,
    Prefix, Refusal, Right, Rows, Section, Time, find_boundary, find_person, may,
};
use colossal_door::{About, Code, Level, Part, Path, Problem, Signature};

/// Why there is no answer.
#[derive(Debug)]
pub(crate) enum Stop {
    Problem(Problem),
    /// The rows can't be read.
    Rows(io::Error),
}

pub(crate) type Result<T> = std::result::Result<T, Stop>;

/// Someone with a good key, at this time.
pub(crate) struct Visitor {
    pub(crate) caller: Caller,
    pub(crate) person: Person,
    /// The customer in whose boundaries they are at home.
    pub(crate) customer: Prefix,
    pub(crate) now: Time,
}

/// Something inside the boundary in which someone is at home, and their own words for it.
pub(crate) struct Named {
    pub(crate) place: Place,
    pub(crate) path: Path,
}

impl Visitor {
    pub(crate) fn meet(rows: &dyn Rows, signature: Signature, now: Time) -> Result<Self> {
        let person = find_person(rows, signature.caller)?;
        let person = person.filter(|person| person.key == signature.hash);
        let person = person.ok_or_else(|| Problem::denied(Code::NoKey))?;
        let home: Boundary = read(rows, &Key::Boundary(signature.caller.home, Section::Head))?;
        Ok(Self {
            caller: signature.caller,
            person,
            customer: home.prefix,
            now,
        })
    }

    pub(crate) fn signature(&self) -> Signature {
        Signature {
            caller: self.caller,
            hash: self.person.key,
        }
    }

    /// Whether they may do this anywhere at all.
    pub(crate) fn check(&self, right: Right) -> Result<()> {
        if self.person.rights.contains(&right) {
            return Ok(());
        }
        Err(Problem::denied(Code::NoRight).into())
    }

    /// Finds what a path names. Whether they may do something in it, if it is a boundary, is still to
    /// be checked, since they see its wall from outside.
    pub(crate) fn find(&self, rows: &dyn Rows, right: Right, path: &Path) -> Result<Named> {
        let mut place = Place::Boundary(self.caller.home);
        for (index, part) in path.0.iter().enumerate() {
            if index > 0 {
                self.enter(rows, right, place, path)?;
            }
            let missing = match part {
                Part::Boundary(_) => Refusal::NoBoundary,
                Part::Agent(_) => Refusal::NoAgent,
            };
            let next = step(rows, place, part)?;
            place = next.ok_or_else(|| refused(missing, path, &Name::default()))?;
        }
        let path = path.clone();
        Ok(Named { place, path })
    }

    /// Whether they may do this in a boundary that isn't the last of the path.
    fn enter(&self, rows: &dyn Rows, right: Right, place: Place, path: &Path) -> Result<()> {
        match place {
            Place::Agent(_) => Ok(()),
            Place::Boundary(id) => match may(rows, self.caller, right, id, self.now)? {
                Ok(()) => Ok(()),
                Err(_) => Err(refused(Refusal::NoBoundary, path, &Name::default())),
            },
        }
    }

    pub(crate) fn home(&self) -> Named {
        Named {
            place: Place::Boundary(self.caller.home),
            path: Path::default(),
        }
    }

    /// The same as [`Self::find`], and checks that they may do this in it.
    pub(crate) fn find_inside(&self, rows: &dyn Rows, right: Right, path: &Path) -> Result<Named> {
        let named = self.find(rows, right, path)?;
        let boundary = match named.place {
            Place::Boundary(id) => id,
            Place::Agent(agent) => read::<Agent>(rows, &Key::Agent(agent, Row::Head))?.boundary,
        };
        let refusal = match may(rows, self.caller, right, boundary, self.now)? {
            Ok(()) => return Ok(named),
            Err(Denied::Private) => Refusal::Private,
            Err(Denied::Nothing | Denied::NoPerson | Denied::NoRight(_)) => Refusal::NoBoundary,
        };
        Err(refused(refusal, path, &Name::default()))
    }
}

/// A living agent directly inside.
pub(crate) fn find_agent(rows: &dyn Rows, inside: &Named, name: &Name) -> Result<AgentRef> {
    match step(rows, inside.place, &Part::Agent(name.clone()))? {
        Some(Place::Agent(agent)) => Ok(agent),
        Some(Place::Boundary(_)) | None => Err(refused(Refusal::NoAgent, &inside.path, name)),
    }
}
/// A refusal that names no place.
pub(crate) fn refused(refusal: Refusal, place: &Path, name: &Name) -> Stop {
    let about = About {
        place: place.clone(),
        name: name.clone(),
    };
    Problem::refused(refusal, &about, |_| Level::Around).into()
}

/// What someone hears of a command that was refused.
pub(crate) fn refuse(rows: &dyn Rows, caller: Caller, refusal: Refusal, about: &About) -> Stop {
    let level = |place| match path_to(rows, caller.home, place) {
        Ok(Some(path)) => Level::Inside(path),
        // Of what they may not see they hear nothing.
        Ok(None) | Err(_) => Level::Around,
    };
    Problem::refused(refusal, about, level).into()
}

/// What a name stands for in a place.
pub(crate) fn step(rows: &dyn Rows, place: Place, part: &Part) -> io::Result<Option<Place>> {
    Ok(match (place, part) {
        (Place::Boundary(id), Part::Boundary(name)) => {
            match find_boundary(rows, id, name)?.map(Place::Boundary) {
                Some(boundary) => Some(boundary),
                None => made(rows, place, Row::Boundary(name.clone()))?,
            }
        }
        (Place::Boundary(id), Part::Agent(name)) => {
            match colossal_core::find_agent(rows, id, name)? {
                Some(agent) => Some(Place::Agent(agent)),
                None => made(rows, place, Row::Helper(name.clone()))?,
            }
        }
        (Place::Agent(_), Part::Boundary(name)) => made(rows, place, Row::Boundary(name.clone()))?,
        (Place::Agent(_), Part::Agent(name)) => made(rows, place, Row::Helper(name.clone()))?,
    })
}

/// What an agent made under a name, if it is directly inside this place: the agent itself, or a
/// boundary that it made.
fn made(rows: &dyn Rows, place: Place, part: Row) -> io::Result<Option<Place>> {
    let maker = match place {
        Place::Agent(agent) => Some(agent),
        Place::Boundary(id) => read::<Boundary>(rows, &Key::Boundary(id, Section::Head))?.maker,
    };
    let Some(maker) = maker else {
        return Ok(None);
    };
    let found = match rows.get(&Key::Agent(maker, part))? {
        Some(colossal_core::Row::Helper(agent)) => Place::Agent(agent),
        Some(colossal_core::Row::Made(boundary)) => Place::Boundary(boundary),
        Some(_) | None => return Ok(None),
    };
    let is_here = colossal_core::around(rows, found)? == Some(place);
    Ok(is_here.then_some(found))
}

/// The names of a place, from a boundary around it on. None if that isn't around it.
pub(crate) fn path_to(rows: &dyn Rows, home: BoundaryId, place: Place) -> io::Result<Option<Path>> {
    let mut parts = Vec::new();
    let mut next = Some(place);
    while let Some(place) = next {
        if place == Place::Boundary(home) {
            parts.reverse();
            return Ok(Some(Path(parts)));
        }
        parts.push(part(rows, place)?);
        next = colossal_core::around(rows, place)?;
    }
    Ok(None)
}

/// What a place is called in the one around it.
pub(crate) fn part(rows: &dyn Rows, place: Place) -> io::Result<Part> {
    Ok(match place {
        Place::Boundary(id) => {
            Part::Boundary(read::<Boundary>(rows, &Key::Boundary(id, Section::Head))?.name)
        }
        Place::Agent(agent) => {
            Part::Agent(read::<Agent>(rows, &Key::Agent(agent, Row::Head))?.name)
        }
    })
}

/// A row that others say is there.
pub(crate) fn read<T>(rows: &dyn Rows, key: &Key) -> io::Result<T>
where
    T: TryFrom<colossal_core::Row, Error = io::Error>,
{
    let row = rows.get(key)?;
    let row = row.ok_or_else(|| io::Error::other(format!("{key:?} is missing")))?;
    row.try_into()
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Rows(error)
    }
}

impl From<Problem> for Stop {
    fn from(problem: Problem) -> Self {
        Self::Problem(problem)
    }
}

impl From<Stop> for Problem {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Problem(problem) => problem,
            Stop::Rows(error) => {
                let message = format!("the state can't be read: {error}");
                Self::new(Code::Broken, message)
            }
        }
    }
}
