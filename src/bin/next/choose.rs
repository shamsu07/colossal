//! `colossal use` chooses the cluster that commands talk to, and gets to know another one with a key
//! that someone was given.

use std::{env, fs};

use colossal_door::view::Me;
use serde::Serialize;

use crate::arguments::Arguments;
use crate::ask;
use crate::client::{Address, Client};
use crate::clusters::{Cluster, Clusters};
use crate::failure::{Failure, Result};
use crate::screen::{Cell, Colour, Screen, line, note};

/// One that this computer knows, without its key.
#[derive(Serialize)]
struct Known {
    name: String,
    urls: Vec<String>,
    /// Whether commands talk to it if they name none.
    is_current: bool,
}

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let mut known = Clusters::open()?;
    let name = arguments.get("NAME");
    if let Some(name) = name {
        if let Some(urls) = arguments.get("--url") {
            let cluster = meet(arguments, urls)?;
            if known.clusters.contains_key(name) {
                let question = format!("There is a cluster {name} already. Forget its old key?");
                ask::confirm(arguments, &question)?;
            }
            known.clusters.insert(name.to_owned(), cluster);
        } else if !known.clusters.contains_key(name) {
            return Err(known.lacks(name));
        }
        known.current = Some(name.to_owned());
        known.save()?;
    }
    let Clusters { current, clusters } = known;
    let all = clusters.into_iter().map(|(name, cluster)| Known {
        is_current: current.as_ref() == Some(&name),
        urls: cluster.urls,
        name,
    });
    screen.show(&all.collect::<Vec<_>>(), |all| {
        let rows: Vec<[Cell; 3]> = all.iter().map(row).collect();
        Screen::table(["NAME", "ADDRESSES", ""], &rows)
    });
    Ok(())
}

fn row(known: &Known) -> [Cell; 3] {
    let current = if known.is_current {
        "commands talk to it"
    } else {
        ""
    };
    let urls = known.urls.join(", ");
    [
        known.name.as_str().into(),
        urls.into(),
        Cell::new(current, Colour::Green),
    ]
}

/// Sees that the key is good before anything is kept.
fn meet(arguments: &Arguments, urls: &str) -> Result<Cluster> {
    let ca = arguments.get("--ca").map(|file| {
        fs::read_to_string(file).map_err(|error| {
            let what = format!("{file} can't be read: {error}");
            Failure::here(what, "It is the `ca.pem` that `colossal init` made.")
        })
    });
    let key = match env::var("COLOSSAL_KEY") {
        Ok(key) if !key.is_empty() => key,
        _ if ask::is_someone_there() => ask::secret("Your key, which stays hidden: ")?,
        _ => {
            let what = "nobody is there to ask for the key";
            return Err(Failure::here(what, "Put it into COLOSSAL_KEY."));
        }
    };
    let cluster = Cluster {
        urls: urls.split(',').map(|url| url.trim().to_owned()).collect(),
        key,
        ca: ca.transpose()?,
    };
    let me: Me = Client::new(cluster.clone())?.get(&Address::new(["me"]))?;
    note(format!("It knows you as {}.", line(&me.name)));
    Ok(cluster)
}
