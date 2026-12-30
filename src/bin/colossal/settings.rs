//! The directory of a machine: what `colossal init` puts there, and `colossal serve` reads.
//!
//! | File | Holds |
//! |---|---|
//! | `colossal.toml` | What an operator may change |
//! | `cluster.key` | The key of the cluster, the same on all machines. It opens the keys of tools |
//! | `first-person` | The hash of the first person's key, for the first start of all |
//! | `peers` | This machine's key for the others, and everyone's certificates |
//! | `door.pem`, `door-key.pem` | What people's programs see as proof that this is the cluster |
//! | `data` | Everything that the cluster keeps |

use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::{fs, iter};

use colossal::server::Identity;
use serde::{Deserialize, Deserializer, de};

use crate::failure::{Failure, Result};

pub(crate) const FILE: &str = "colossal.toml";
pub(crate) const CLUSTER_KEY: &str = "cluster.key";
pub(crate) const FIRST_PERSON: &str = "first-person";
pub(crate) const PEERS: &str = "peers";
pub(crate) const DOOR_CERTIFICATE: &str = "door.pem";
pub(crate) const DOOR_KEY: &str = "door-key.pem";
pub(crate) const DATA: &str = "data";
/// Every machine of 0.1.0 has this file, and no later one.
const STORE_OF_0_1_0: &str = "partition-0.store";

/// `colossal.toml`
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    /// Which one of [`Self::machines`] this is, from 1 on.
    pub(crate) machine: u16,
    /// Where it hears the other machines. It isn't there if there are none.
    pub(crate) listen: Option<SocketAddr>,
    /// Where they find each other. Empty if this one is alone.
    #[serde(default)]
    pub(crate) machines: Vec<String>,
    pub(crate) door: Door,
    #[serde(default)]
    pub(crate) computer: Share,
    #[serde(default)]
    pub(crate) tools: Tools,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Door {
    pub(crate) address: SocketAddr,
    pub(crate) certificate: Option<PathBuf>,
    pub(crate) key: Option<PathBuf>,
}

/// What Colossal may take of the computer. Without a number it is all that there is.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Share {
    pub(crate) memory: Option<Bytes>,
    pub(crate) processors: Option<usize>,
    /// For all files of the machine.
    pub(crate) disk: Option<Bytes>,
    /// So many hundredths of that stay free.
    pub(crate) spare: u8,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Tools {
    pub(crate) network: Network,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Network {
    #[default]
    Public,
    Private,
}

/// Written as `"8 GB"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bytes(pub(crate) u64);

/// A machine's directory, with its settings.
#[derive(Debug)]
pub(crate) struct Machine {
    pub(crate) directory: PathBuf,
    pub(crate) settings: Settings,
}

impl Default for Share {
    fn default() -> Self {
        Self {
            memory: None,
            processors: None,
            disk: None,
            spare: 10,
        }
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let read = || {
            let (count, unit) = text.split_once(' ')?;
            let unit = match unit {
                "MB" => 1_000_000,
                "GB" => 1_000_000_000,
                _ => return None,
            };
            count.parse::<u64>().ok()?.checked_mul(unit)
        };
        let bytes = read().map(Self);
        bytes.ok_or_else(|| de::Error::custom("write it as \"8 GB\" or \"500 MB\""))
    }
}

impl Machine {
    pub(crate) fn open(directory: &Path) -> Result<Self> {
        for place in [directory, &directory.join(DATA)] {
            if place.join(STORE_OF_0_1_0).exists() {
                return Err(Failure::here(
                    format!("{} was written by Colossal 0.1.0", place.display()),
                    "No later version can open it. Go on with 0.1.0 there, or make a new cluster with \
                     `colossal init`.",
                ));
            }
        }
        let file = directory.join(FILE);
        let text = fs::read_to_string(&file).map_err(|error| missing(directory, &file, &error))?;
        let wrong = |why: &str, next: &str| {
            Failure::here(format!("{} can't be used: {why}", file.display()), next)
        };
        let settings: Settings = toml::from_str(&text).map_err(|error| {
            let next = "Correct that line. The comments in the file say what each one is for.";
            wrong(error.to_string().trim_end(), next)
        })?;
        if let Some((why, next)) = settings.fault() {
            return Err(wrong(why, next));
        }
        Ok(Self {
            directory: directory.to_owned(),
            settings,
        })
    }

    pub(crate) fn path(&self, name: impl AsRef<Path>) -> PathBuf {
        self.directory.join(name)
    }

    /// The files that nobody else on this computer may read.
    pub(crate) fn secrets(&self) -> impl Iterator<Item = PathBuf> {
        let peers = self
            .settings
            .listen
            .map(|_| self.path(PEERS).join("key.pem"));
        let door = self.settings.door.key.as_ref().map(|key| self.path(key));
        iter::once(self.path(CLUSTER_KEY)).chain(peers).chain(door)
    }

    /// Fails at the first of them that is missing or that others may read.
    pub(crate) fn check_secrets(&self) -> Result<()> {
        self.secrets().try_for_each(|file| check_secret(&file))
    }

    pub(crate) fn identity(&self) -> Result<Option<Identity>> {
        let Door {
            certificate: Some(certificate),
            key: Some(key),
            ..
        } = &self.settings.door
        else {
            return Ok(None);
        };
        let read = |path: &Path| {
            let path = self.path(path);
            fs::read_to_string(&path).map_err(|error| unreadable(&path, &error))
        };
        Ok(Some(Identity {
            certificates: read(certificate)?,
            key: read(key)?,
        }))
    }
}

impl Settings {
    /// What is wrong, and what to do about it.
    fn fault(&self) -> Option<(&'static str, &'static str)> {
        let count = self.machines.len();
        let is_one_of_them = (1..=count.max(1)).contains(&self.machine.into());
        let has_identity = self.door.certificate.is_some() && self.door.key.is_some();
        if !is_one_of_them {
            let next = "`machine` is a place in the list `machines`, and the first has 1.";
            Some(("there is no such machine", next))
        } else if self.listen.is_some() != (count > 0) {
            let next = "Give both `listen` and `machines`, or neither if this machine is alone.";
            Some(("`listen` and `machines` belong together", next))
        } else if self.door.certificate.is_some() != self.door.key.is_some() {
            let next = "Give both of them, or neither for a door that only this computer reaches.";
            Some(("the door's `certificate` and `key` belong together", next))
        } else if !has_identity && !self.door.address.ip().is_loopback() {
            let next = "Give the door a `certificate` and a `key`, or let it listen at 127.0.0.1.";
            Some(("others could read what people send to this door", next))
        } else if self.computer.spare > 90 {
            Some((
                "`spare` is too large",
                "It is in hundredths, so 10 is a tenth.",
            ))
        } else {
            None
        }
    }
}

fn check_secret(file: &Path) -> Result<()> {
    if !may_others_read(file).map_err(|error| unreadable(file, &error))? {
        return Ok(());
    }
    let file = file.display();
    Err(Failure::here(
        format!("others on this computer may read {file}, which is secret"),
        format!("Run `chmod 600 {file}`."),
    ))
}

/// Whether anyone but its owner may read or change a file.
pub(crate) fn may_others_read(file: &Path) -> io::Result<bool> {
    Ok(fs::metadata(file)?.permissions().mode() & 0o077 != 0)
}

pub(crate) fn unreadable(file: &Path, error: &io::Error) -> Failure {
    let next = match error.kind() {
        ErrorKind::NotFound => "`colossal init` made it, so copy the machine's whole directory.",
        ErrorKind::PermissionDenied => "Run this as the user that the directory belongs to.",
        _ => "`colossal doctor` looks at the disk.",
    };
    Failure::here(format!("{} can't be read: {error}", file.display()), next)
}

/// Someone may have named the directory in which those of all machines are.
fn missing(directory: &Path, file: &Path, error: &io::Error) -> Failure {
    if error.kind() != ErrorKind::NotFound {
        return unreadable(file, error);
    }
    let first = directory.join("1");
    let (directory, first_name) = (directory.display(), first.display());
    if first.join(FILE).exists() {
        let what = format!("{directory} holds the directories of several machines");
        return Failure::here(what, format!("Take one of them, such as {first_name}."));
    }
    Failure::here(
        format!("{directory} isn't the directory of a machine"),
        format!("`colossal init {directory}` makes it one, if nothing is there yet."),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOOR: &str = "[door]\naddress = \"127.0.0.1:7400\"\n";

    fn open(text: &str) -> Result<Machine> {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join(FILE), text).unwrap();
        Machine::open(directory.path())
    }

    #[test]
    fn a_machine_takes_all_of_its_computer_if_nobody_says_less() {
        let machine = open(&format!("machine = 1\n{DOOR}")).unwrap();
        let Share {
            memory,
            processors,
            disk,
            spare,
        } = machine.settings.computer;
        assert_eq!((memory, processors, disk, spare), (None, None, None, 10));
        assert_eq!(machine.settings.tools.network, Network::Public);
        let less = "[computer]\nmemory = \"500 MB\"\ndisk = \"20 GB\"\n";
        let machine = open(&format!("machine = 1\n{DOOR}{less}")).unwrap();
        let Share { memory, disk, .. } = machine.settings.computer;
        assert_eq!(memory, Some(Bytes(500_000_000)));
        assert_eq!(disk, Some(Bytes(20_000_000_000)));
    }

    #[test]
    fn settings_that_make_no_sense_say_what_is_wrong() {
        let three = "listen = \"127.0.0.1:7000\"\nmachines = [\"a:7000\", \"b:7000\"]\n";
        for (text, why) in [
            (format!("machine = 2\n{DOOR}"), "there is no such machine"),
            (
                format!("machine = 3\n{three}{DOOR}"),
                "there is no such machine",
            ),
            (
                format!("machine = 1\nmachines = [\"a:7000\"]\n{DOOR}"),
                "belong together",
            ),
            (
                format!("machine = 1\n{DOOR}certificate = \"door.pem\"\n"),
                "belong together",
            ),
            (
                "machine = 1\n[door]\naddress = \"0.0.0.0:7400\"\n".into(),
                "others could read",
            ),
            (format!("machine = 1\nport = 7\n{DOOR}"), "unknown field"),
            (
                format!("machine = 1\n{DOOR}[computer]\nmemory = \"much\"\n"),
                "write it as \"8 GB\"",
            ),
        ] {
            let failure = open(&text).unwrap_err();
            assert!(failure.what.contains(why), "{text}\n{failure}");
        }
    }

    #[test]
    fn a_secret_that_others_may_read_is_none() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let allow = |mode| fs::set_permissions(file.path(), fs::Permissions::from_mode(mode));
        for (mode, is_secret) in [(0o600, true), (0o400, true), (0o640, false), (0o604, false)] {
            allow(mode).unwrap();
            assert_eq!(check_secret(file.path()).is_ok(), is_secret, "{mode:o}");
        }
    }
}
