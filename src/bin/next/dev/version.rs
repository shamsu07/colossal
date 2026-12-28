//! The program that the agent runs, of which each save makes a version.

use std::collections::BTreeSet;
use std::sync::Arc;

use colossal_door::view::{Done, Tools, Versions};

use super::models;
use super::project::Script;
use crate::client::{Address, Client};
use crate::failure::Result;
use crate::programs;

pub(super) struct Program {
    client: Arc<Client>,
    pub(super) name: String,
    /// None as long as there is none that loads.
    pub(super) version: Option<u64>,
}

/// What became of a script.
pub(super) enum Put {
    /// It is the first version of this start.
    First(u64),
    Next(u64),
    /// The program has this text already.
    Same,
}

impl Program {
    pub(super) fn new(client: Arc<Client>, name: String) -> Self {
        let version = None;
        Self {
            client,
            name,
            version,
        }
    }

    pub(super) fn put(&mut self, script: &Script) -> Result<Put> {
        let address = Address::new(["programs", &self.name]);
        let change = programs::put(address.clone(), &script.path)?;
        self.client.make::<Done>(&change)?;
        let now: Versions = self.client.get(&address)?;
        let version = now.program.version;
        Ok(match self.version.replace(version) {
            None => Put::First(version),
            Some(before) if before == version => Put::Same,
            Some(_) => Put::Next(version),
        })
    }

    /// The tools that a script names and that aren't there, with what to do about it.
    pub(super) fn missing(&self, script: &Script) -> Result<Option<String>> {
        let there: Tools = self.client.get(&Address::new(["tools"]))?;
        let named: BTreeSet<_> = script.tools.iter().collect();
        let missing = named
            .into_iter()
            .filter(|it| !there.tools.contains_key(*it));
        let missing: Vec<_> = missing.map(String::as_str).collect();
        let (mut words, mut tables) = (Vec::new(), Vec::new());
        for tool in missing {
            match models::variable(tool) {
                Some(variable) => {
                    words.push(format!("Its tool {tool} is there if {variable} is set at the start."));
                }
                None => tables.push(format!(
                    "    [tools.{tool}]\n    address = \"https://…\"\n    price = {{ each = \"0.01\" }}"
                )),
            }
        }
        if !tables.is_empty() {
            let tables = tables.join("\n\n");
            words.push(format!(
                "Tools are missing that it names. Write them into a file, such as tools.toml, and run \
                 `colossal apply tools.toml --cluster dev`:\n\n{tables}"
            ));
        }
        Ok((!words.is_empty()).then(|| words.join("\n")))
    }
}
