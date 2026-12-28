//! `colossal init DIR` makes everything that the machines of a new cluster need, before any of them
//! runs. What is secret is made here, and nobody else ever sees it.

use std::collections::BTreeSet;
use std::io::{self, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::{fmt, fs};

use colossal_core::Caller;
use colossal_door::{Hash, Key, Secret};
use serde::Serialize;

use crate::arguments::{Arguments, unreadable};
use crate::clusters::{self, Cluster};
use crate::failure::{Failure, Result};
use crate::screen::Screen;
use crate::settings;

mod certificates;
mod template;

use certificates::Certificates;
use template::Together;

/// Where people come in, unless something else of ours is there on the same host.
const DOOR_PORT: u16 = 7400;

/// What someone has after this.
#[derive(Serialize)]
struct Made {
    machines: Vec<Place>,
    /// Under which name commands of this user find the cluster.
    cluster: String,
    #[serde(flatten)]
    way: Cluster,
}

#[derive(Serialize)]
struct Place {
    directory: PathBuf,
    /// None if it is this computer.
    host: Option<String>,
}

/// Where a machine is found, by others and by people.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Address {
    host: String,
    port: u16,
}

struct File {
    path: PathBuf,
    text: Vec<u8>,
}

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let directory = Path::new(arguments.value("DIR"));
    let machines = match arguments.get("--machines") {
        Some(list) => read_machines(list).map_err(|why| unreadable("init", why))?,
        None => Vec::new(),
    };
    if fs::read_dir(directory).is_ok_and(|mut files| files.next().is_some()) {
        let what = format!("there is something in {} already", directory.display());
        let next = "Take another name. This never changes or deletes what is there.";
        return Err(Failure::here(what, next));
    }
    let (mut common, key) = common()?;
    let mut way = Cluster {
        urls: Vec::new(),
        key,
        ca: None,
    };
    let (places, files) = if machines.is_empty() {
        let door = SocketAddr::from((Ipv4Addr::LOCALHOST, DOOR_PORT));
        way.urls.push(format!("http://{door}"));
        common.push(File::new(settings::FILE, alone(door)));
        let place = Place {
            directory: directory.to_owned(),
            host: None,
        };
        (vec![place], vec![common])
    } else {
        together(directory, &machines, &common, &mut way)?
    };
    for (place, files) in places.iter().zip(files) {
        write_all(&place.directory, &files)?;
    }
    let cluster = clusters::add(&name(directory), &way)?;
    let made = Made {
        machines: places,
        cluster,
        way,
    };
    screen.show(&made, ToString::to_string);
    Ok(())
}

/// Makes the directory of a machine that is alone, with these settings, and keeps it out of git. Returns
/// the key of its first person.
pub(crate) fn hide(directory: &Path, settings: &str) -> Result<String> {
    let (mut files, key) = common()?;
    // It is there before anything that is secret.
    files.insert(0, File::new(".gitignore", "*\n"));
    files.push(File::new(settings::FILE, settings));
    write_all(directory, &files)?;
    Ok(key)
}

/// The files that all machines of a new cluster have, and the key of its first person, of which they have
/// only the hash.
fn common() -> Result<(Vec<File>, String)> {
    let secret = Secret::draw().map_err(no_luck)?;
    let files = vec![
        File::new(settings::CLUSTER_KEY, draw()?),
        File::new(settings::FIRST_PERSON, String::from(Hash(secret.hash()))),
    ];
    let caller = Caller::FIRST;
    Ok((files, Key { caller, secret }.reveal()))
}

fn alone(door: SocketAddr) -> String {
    let machine = template::Machine {
        number: 1,
        door,
        together: None,
    };
    machine.settings()
}

/// A directory for each machine, with its files.
fn together(
    directory: &Path,
    machines: &[Address],
    common: &[File],
    way: &mut Cluster,
) -> Result<(Vec<Place>, Vec<Vec<File>>)> {
    let hosts: Vec<_> = machines.iter().map(|machine| &*machine.host).collect();
    let certificates = Certificates::make(&hosts).map_err(|error| {
        let what = format!(
            "no certificates can be made for {}: {error}",
            hosts.join(", ")
        );
        Failure::typing(what, "Give each machine as HOST:PORT.")
    })?;
    let list: Vec<_> = machines.iter().map(ToString::to_string).collect();
    let mut places = Vec::new();
    let mut all = Vec::new();
    for (index, (machine, keys)) in machines.iter().zip(&certificates.machines).enumerate() {
        let number = index + 1;
        let door = door_of(machines, index);
        way.urls.push(format!("https://{door}"));
        let text = template::Machine {
            number,
            door: door.listen(),
            together: Some(Together {
                listen: machine.listen(),
                machines: &list,
            }),
        };
        let peers = Path::new(settings::PEERS);
        let mut files = common.to_vec();
        files.extend([
            File::new(settings::FILE, text.settings()),
            File::new(settings::DOOR_CERTIFICATE, &*keys.door.certificate),
            File::new(settings::DOOR_KEY, &*keys.door.key),
            File::new("ca.pem", &*certificates.authority),
            File::new(peers.join("ca.pem"), &*certificates.authority),
            File::new(peers.join("key.pem"), &*keys.peer.key),
        ]);
        files.extend((1..).zip(&certificates.machines).map(|(other, keys)| {
            let name = format!("node-{other}.pem");
            File::new(peers.join(name), &*keys.peer.certificate)
        }));
        all.push(files);
        places.push(Place {
            directory: directory.join(number.to_string()),
            host: Some(machine.host.clone()),
        });
    }
    way.ca = Some(certificates.authority);
    Ok((places, all))
}

/// Several machines may be on one host, for a try.
fn door_of(machines: &[Address], index: usize) -> Address {
    let host = &machines[index].host;
    let beside = machines.iter().filter(|other| other.host == *host);
    let taken: BTreeSet<_> = beside.map(|other| other.port).collect();
    let earlier = machines[..index].iter().filter(|other| other.host == *host);
    let mut free = (DOOR_PORT..).filter(|port| !taken.contains(port));
    Address {
        host: host.clone(),
        port: free.nth(earlier.count()).unwrap_or(DOOR_PORT),
    }
}

fn read_machines(list: &str) -> Result<Vec<Address>, String> {
    let machines = list.split(',').map(read_machine);
    let machines: Vec<Address> = machines.collect::<Result<_, _>>()?;
    let all: BTreeSet<_> = machines.iter().map(ToString::to_string).collect();
    if all.len() < machines.len() {
        return Err("two machines have the same address".into());
    }
    match machines.len() {
        3 | 5 | 7 => Ok(machines),
        count => Err(format!(
            "a cluster has 3, 5 or 7 machines and goes on while more than half of them run, \
             but these are {count}"
        )),
    }
}

fn read_machine(text: &str) -> Result<Address, String> {
    let wrong = || format!("{text:?} isn't HOST:PORT");
    let (host, port) = text.trim().rsplit_once(':').ok_or_else(wrong)?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '-';
    let is_host = !host.is_empty() && host.chars().all(is_name) || host.parse::<IpAddr>().is_ok();
    match port.parse() {
        Ok(port) if port != 0 && is_host => Ok(Address {
            host: host.to_owned(),
            port,
        }),
        _ => Err(wrong()),
    }
}

impl Address {
    /// Behind a name can be any address of the machine, and some systems give their own name one that
    /// only they reach.
    fn listen(&self) -> SocketAddr {
        let any = || IpAddr::from(Ipv4Addr::UNSPECIFIED);
        (self.host.parse().unwrap_or_else(|_| any()), self.port).into()
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { host, port } = self;
        match host.parse::<Ipv6Addr>() {
            Ok(host) => write!(formatter, "[{host}]:{port}"),
            Err(_) => write!(formatter, "{host}:{port}"),
        }
    }
}

impl File {
    fn new(path: impl Into<PathBuf>, text: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            text: text.into(),
        }
    }
}

impl Clone for File {
    fn clone(&self) -> Self {
        Self::new(&self.path, &*self.text)
    }
}

fn write_all(directory: &Path, files: &[File]) -> Result<()> {
    try_to_write(directory, files).map_err(|error| {
        let what = format!("{} can't be written: {error}", directory.display());
        Failure::here(what, "Remove what is there of it, and try again.")
    })
}

/// Nobody else may read any of it.
fn try_to_write(directory: &Path, files: &[File]) -> io::Result<()> {
    let mut private = fs::DirBuilder::new();
    private.recursive(true).mode(0o700);
    private.create(directory.join(settings::DATA))?;
    for File { path, text } in files {
        let path = directory.join(path);
        private.create(path.parent().unwrap_or(directory))?;
        let mut file = fs::File::options();
        let mut file = file.write(true).create_new(true).mode(0o600).open(path)?;
        file.write_all(text)?;
        file.sync_all()?;
    }
    fs::File::open(directory)?.sync_all()
}

fn draw() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(no_luck)?;
    Ok(bytes)
}

fn no_luck(error: getrandom::Error) -> Failure {
    let what = format!("this computer has no random numbers: {error}");
    Failure::here(what, "Nothing was made. Try another computer.")
}

/// What the directory is called, wherever it is.
fn name(directory: &Path) -> String {
    let whole = fs::canonicalize(directory).unwrap_or_else(|_| directory.to_owned());
    let name = whole.file_name().unwrap_or(whole.as_os_str());
    name.to_string_lossy().into_owned()
}

impl fmt::Display for Made {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = |place: &Place| place.directory.display().to_string();
        match &*self.machines {
            [only] => {
                let directory = place(only);
                writeln!(
                    formatter,
                    "A machine is ready in {directory}. Start it with\n"
                )?;
                writeln!(formatter, "  colossal serve {directory}")?;
            }
            machines => {
                let count = machines.len();
                writeln!(
                    formatter,
                    "{count} machines are ready. Copy each directory to its host, and start it there:\n"
                )?;
                for machine in machines {
                    let (directory, host) = (place(machine), machine.host.as_deref());
                    let host = host.unwrap_or_default();
                    writeln!(formatter, "  on {host}:  colossal serve {directory}")?;
                }
                writeln!(
                    formatter,
                    "\nThe directories hold secrets. Keep one copy of all of them in a safe place, away from \
                     these machines.\nWithout it no machine whose disk died can come back. Delete them here \
                     once that is done."
                )?;
            }
        }
        write!(
            formatter,
            "\nThis is your key. Whoever has it can do everything, and it is shown only now:\n\n  {}\n\n\
             Your own commands know it already, as that of the cluster {:?}: it is in\n{}.",
            self.way.key,
            self.cluster,
            clusters::file().display(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machines_are_told_apart_by_host_and_port() {
        let machines = read_machines("a:7000, 10.0.0.2:7000,[::1]:7001").unwrap();
        let listen: Vec<_> = machines.iter().map(|it| it.listen().to_string()).collect();
        assert_eq!(listen, ["0.0.0.0:7000", "10.0.0.2:7000", "[::1]:7001"]);
        let names: Vec<_> = machines.iter().map(ToString::to_string).collect();
        assert_eq!(names, ["a:7000", "10.0.0.2:7000", "[::1]:7001"]);
        for (list, why) in [
            ("a:7000,b:7000", "but these are 2"),
            ("a:7000,b:7000,a:7000", "the same address"),
            ("a:7000,b,c:7000", "\"b\" isn't HOST:PORT"),
            ("a:7000,b:0,c:7000", "\"b:0\" isn't HOST:PORT"),
            ("a:7000,b c:7000,c:7000", "isn't HOST:PORT"),
        ] {
            let error = read_machines(list).unwrap_err();
            assert!(error.contains(why), "{list}: {error}");
        }
    }

    #[test]
    fn doors_on_one_host_have_ports_of_their_own() {
        let ports = |list: &str| -> Vec<u16> {
            let machines = read_machines(list).unwrap();
            (0..machines.len())
                .map(|index| door_of(&machines, index).port)
                .collect()
        };
        assert_eq!(ports("a:7000,b:7000,c:7000"), [7400, 7400, 7400]);
        assert_eq!(ports("a:7000,a:7401,a:7002"), [7400, 7402, 7403]);
    }
}
