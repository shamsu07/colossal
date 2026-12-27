//! What a boundary has already, as far as a file can say something about it.

use std::collections::{BTreeMap, BTreeSet};

use colossal_core::Right;
use colossal_door::view::{Boundary, Page, Person, Program, Tools};
use colossal_door::{Limits, Path};
use serde::de::DeserializeOwned;

use crate::client::{Address, Client};
use crate::failure::Result;

pub(super) struct Found {
    pub(super) limits: Limits,
    pub(super) tools: Tools,
    pub(super) programs: BTreeSet<String>,
    pub(super) people: BTreeMap<String, Vec<Right>>,
    pub(super) boundaries: BTreeSet<String>,
}

impl Found {
    pub(super) fn read(client: &Client, place: &Path) -> Result<Self> {
        let place = place.to_string();
        let address = |what| {
            let address = Address::new([what]);
            if place.is_empty() {
                address
            } else {
                address.with("in", &place)
            }
        };
        let boundary: Boundary = client.get(&address("boundary"))?;
        let people = all::<Person>(client, &address("people"))?;
        let programs = all::<Program>(client, &address("programs"))?;
        let boundaries = all::<Boundary>(client, &address("boundaries"))?;
        Ok(Self {
            limits: boundary.limits,
            tools: client.get(&address("tools"))?,
            programs: programs.into_iter().map(|program| program.name).collect(),
            people: people
                .into_iter()
                .map(|person| (person.name, person.rights))
                .collect(),
            boundaries: boundaries.into_iter().map(|inner| inner.name).collect(),
        })
    }

    /// A boundary that is made now.
    pub(super) fn nothing() -> Self {
        let (own, handed) = (BTreeMap::new(), BTreeMap::new());
        Self {
            limits: Limits::default(),
            tools: Tools { tools: own, handed },
            programs: BTreeSet::new(),
            people: BTreeMap::new(),
            boundaries: BTreeSet::new(),
        }
    }
}

fn all<T: DeserializeOwned>(client: &Client, address: &Address) -> Result<Vec<T>> {
    let page: Page<T> = client.list(address, usize::MAX)?;
    Ok(page.items)
}
