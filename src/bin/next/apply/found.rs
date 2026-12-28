//! What a boundary has already, as far as a file can say something about it.

use std::collections::{BTreeMap, BTreeSet};

use colossal_core::Right;
use colossal_door::view::{Boundary, Door, Doors, Page, Person, Program, Tools, Versions};
use colossal_door::{Hash, Limits, Path};
use serde::de::DeserializeOwned;

use crate::client::{Address, Client};
use crate::failure::Result;

pub(super) struct Found {
    pub(super) limits: Limits,
    pub(super) tools: Tools,
    /// With the hash of the text that each has now, unless it was changed that moment.
    pub(super) programs: BTreeMap<String, Option<Hash>>,
    pub(super) people: BTreeMap<String, Vec<Right>>,
    pub(super) boundaries: BTreeSet<String>,
    pub(super) doors: Vec<Door>,
}

impl Found {
    pub(super) fn read(client: &Client, place: &Path) -> Result<Self> {
        let place = place.to_string();
        let inside = (!place.is_empty()).then_some(&*place);
        let address = |what| Address::new([what]).inside(inside);
        let boundary: Boundary = client.get(&address("boundary"))?;
        let people = all::<Person>(client, &address("people"))?;
        let programs = all::<Program>(client, &address("programs"))?;
        let programs = programs.into_iter().map(|program| {
            let address = Address::new(["programs", &program.name]).inside(inside);
            let Versions { program, versions } = client.get(&address)?;
            let now = versions.iter().find(|it| it.version == program.version);
            let now = now.map(|now| now.sha256);
            Ok((program.name, now))
        });
        let boundaries = all::<Boundary>(client, &address("boundaries"))?;
        let Doors { open } = client.get(&Address::new(["boundary", "doors"]).inside(inside))?;
        Ok(Self {
            limits: boundary.limits,
            tools: client.get(&address("tools"))?,
            programs: programs.collect::<Result<_>>()?,
            people: people
                .into_iter()
                .map(|person| (person.name, person.rights))
                .collect(),
            boundaries: boundaries.into_iter().map(|inner| inner.name).collect(),
            doors: open,
        })
    }

    /// A boundary that is made now.
    pub(super) fn nothing() -> Self {
        let (own, handed) = (BTreeMap::new(), BTreeMap::new());
        Self {
            limits: Limits::default(),
            tools: Tools { tools: own, handed },
            programs: BTreeMap::new(),
            people: BTreeMap::new(),
            boundaries: BTreeSet::new(),
            doors: Vec::new(),
        }
    }
}

fn all<T: DeserializeOwned>(client: &Client, address: &Address) -> Result<Vec<T>> {
    let page: Page<T> = client.list(address, usize::MAX)?;
    Ok(page.items)
}
