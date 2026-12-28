//! The directory of `colossal dev`: an ordinary machine, as `colossal init` makes one, but small and with
//! settings of its own. It lies hidden beside the agent. The keys of models are in it, sealed, and what
//! opens them. So nobody else may read it, and git leaves it out from the first moment.

use std::net::{SocketAddr, TcpListener};
use std::path::Path;

use crate::clusters::{self, Cluster, DEV_FILE, DEV_FOLDER};
use crate::failure::{Failure, Result};
use crate::init;
use crate::serve;
use crate::settings::Machine;

const SETTINGS: &str = "\
# The machine of `colossal dev`. Everything begins anew if you delete this directory.

machine = 1

# If another program listens here, the next free port is taken.
[door]
address = \"127.0.0.1:7400\"

[computer]
memory = \"1 GB\"
disk = \"1 GB\"

# Tools of agents may be on this computer.
[tools]
network = \"private\"
";

/// The machine of this directory, and the key of its person.
pub(super) struct Folder {
    pub(super) machine: Machine,
    key: String,
}

impl Folder {
    /// Opens it, or makes it if there is none.
    pub(super) fn open() -> Result<Self> {
        let folder = Path::new(DEV_FOLDER);
        if !folder.exists() {
            let key = init::hide(folder, SETTINGS)?;
            let machine = Machine::open(folder)?;
            let made = Self { machine, key };
            made.tell()?;
            return Ok(made);
        }
        if !folder.join(DEV_FILE).exists() {
            let what = format!("{DEV_FOLDER} is only half there");
            return Err(Failure::here(what, "Delete it, and start again."));
        }
        let machine = Machine::open(folder)?;
        drop(serve::lock(&machine).map_err(|failure| Failure {
            next: "`colossal dev` runs in another window. End it first.".into(),
            ..failure
        })?);
        let key = clusters::of_dev()?.key;
        Ok(Self { machine, key })
    }

    /// Moves the door to the first address, from the one in the settings on, where nobody listens.
    pub(super) fn find_door(&mut self) {
        let door = &mut self.machine.settings.door.address;
        let ports = door.port()..=u16::MAX;
        let mut all = ports.map(|port| SocketAddr::new(door.ip(), port));
        // If there is none, the server says why.
        if let Some(free) = all.find(|address| TcpListener::bind(address).is_ok()) {
            *door = free;
        }
    }

    /// Has commands find it as the cluster `dev`, with its door where it is now.
    pub(super) fn tell(&self) -> Result<Cluster> {
        let cluster = Cluster {
            urls: vec![format!("http://{}", self.machine.settings.door.address)],
            key: self.key.clone(),
            ca: None,
        };
        clusters::keep_dev(&cluster)?;
        Ok(cluster)
    }
}
