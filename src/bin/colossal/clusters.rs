//! Which cluster a command talks to, and with which key.
//!
//! For scripts the environment says it: `COLOSSAL_URL`, with a comma between the addresses of several
//! machines, `COLOSSAL_KEY`, and `COLOSSAL_CA` with the file of a certificate if no public authority
//! signs those of the cluster. For people there is a file that only they may read, with a name for
//! each cluster. A key is never an argument, where others on the computer could see it.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::{env, process};

use serde::{Deserialize, Serialize};

use crate::failure::{Failure, Kind, Result};
use crate::settings::may_others_read;

/// The cluster of `colossal dev` is only known in the directory where that runs, and only by its name.
pub(crate) const DEV: &str = "dev";
pub(crate) const DEV_FOLDER: &str = ".colossal";
/// In that folder.
pub(crate) const DEV_FILE: &str = "clusters.toml";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cluster {
    /// Those of its machines, of which any will do.
    pub(crate) urls: Vec<String>,
    pub(crate) key: String,
    /// The certificate of whoever signed those of the machines. None if it is a public authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ca: Option<String>,
}

/// All that this computer knows.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Clusters {
    /// The one that commands talk to if they name none.
    pub(crate) current: Option<String>,
    #[serde(default)]
    pub(crate) clusters: BTreeMap<String, Cluster>,
}

/// Finds the one with this name, or else the one of the environment, or else the current one.
pub(crate) fn find(name: Option<&str>) -> Result<Cluster> {
    if name.is_none()
        && let Some(cluster) = of_environment()?
    {
        return Ok(cluster);
    }
    if name == Some(DEV) {
        return of_dev();
    }
    let mut known = Clusters::open()?;
    let Some(name) = name.map(str::to_owned).or_else(|| known.current.clone()) else {
        let next = "Make one with `colossal init DIR`, or set COLOSSAL_URL and COLOSSAL_KEY.";
        return Err(Failure::here("no cluster is known here", next));
    };
    let found = known.clusters.remove(&name);
    found.ok_or_else(|| known.lacks(&name))
}

/// That of `colossal dev` in this directory.
pub(crate) fn of_dev() -> Result<Cluster> {
    let mut known = Clusters::read(&Path::new(DEV_FOLDER).join(DEV_FILE))?;
    known.clusters.remove(DEV).ok_or_else(|| {
        let next =
            "`colossal dev agent.ts` makes one. Its commands have to run in the same directory.";
        Failure::new(Kind::Missing, "there is no cluster dev here", next)
    })
}

pub(crate) fn keep_dev(cluster: &Cluster) -> Result<()> {
    let clusters = Clusters {
        current: None,
        clusters: BTreeMap::from([(DEV.to_owned(), cluster.clone())]),
    };
    let path = Path::new(DEV_FOLDER).join(DEV_FILE);
    clusters.write(&path).map_err(|error| {
        let what = format!("{} can't be written: {error}", path.display());
        Failure::here(what, "This directory has to belong to you.")
    })
}

/// Adds one that commands talk to from now on. If there is another one of this name, it keeps it, and
/// the new one gets a number. Returns the name.
pub(crate) fn add(name: &str, cluster: &Cluster) -> Result<String> {
    let mut known = Clusters::open()?;
    let numbered = (2_u32..).map(|number| format!("{name}-{number}"));
    let mut names = [name.to_owned()].into_iter().chain(numbered);
    let name = names.find(|name| name != DEV && !known.clusters.contains_key(name));
    let name = name.expect("there are more numbers than clusters");
    known.clusters.insert(name.clone(), cluster.clone());
    known.current = Some(name.clone());
    known.save()?;
    Ok(name)
}

/// The file with the clusters of this user.
pub(crate) fn file() -> PathBuf {
    let set = |name: &str| env::var_os(name).filter(|value| !value.is_empty());
    let folder = match (set("XDG_CONFIG_HOME"), set("HOME")) {
        (Some(folder), _) => PathBuf::from(folder),
        (None, Some(home)) => PathBuf::from(home).join(".config"),
        (None, None) => PathBuf::from("."),
    };
    folder.join("colossal").join("clusters.toml")
}

fn of_environment() -> Result<Option<Cluster>> {
    let set = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
    let half = |there: &str, missing: &str| {
        let what = format!("{there} is set, but {missing} isn't");
        Failure::here(
            what,
            "Set both of them, or neither to talk to a cluster by its name.",
        )
    };
    let (urls, key) = match (set("COLOSSAL_URL"), set("COLOSSAL_KEY")) {
        (None, None) => return Ok(None),
        (Some(_), None) => return Err(half("COLOSSAL_URL", "COLOSSAL_KEY")),
        (None, Some(_)) => return Err(half("COLOSSAL_KEY", "COLOSSAL_URL")),
        (Some(urls), Some(key)) => (urls, key),
    };
    let ca = set("COLOSSAL_CA").map(|path| {
        fs::read_to_string(&path).map_err(|error| {
            let what = format!("{path} can't be read: {error}");
            Failure::here(
                what,
                "COLOSSAL_CA is the `ca.pem` that `colossal init` made.",
            )
        })
    });
    Ok(Some(Cluster {
        urls: urls.split(',').map(|url| url.trim().to_owned()).collect(),
        key,
        ca: ca.transpose()?,
    }))
}

impl Clusters {
    pub(crate) fn open() -> Result<Self> {
        Self::read(&file())
    }

    pub(crate) fn save(&self) -> Result<()> {
        let path = file();
        self.write(&path).map_err(|error| {
            let what = format!("{} can't be written: {error}", path.display());
            Failure::here(what, "Say where it may be with XDG_CONFIG_HOME.")
        })
    }

    pub(crate) fn lacks(&self, name: &str) -> Failure {
        let names: Vec<_> = self.clusters.keys().map(String::as_str).collect();
        let next = format!("{} has these: {}.", file().display(), names.join(", "));
        let what = format!("no cluster {name:?} is known here");
        Failure::new(Kind::Missing, what, next)
    }

    fn read(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                let what = format!("{} can't be read: {error}", path.display());
                return Err(Failure::here(what, "It has to belong to you."));
            }
        };
        let is_open = may_others_read(path).unwrap_or(true);
        let path = path.display();
        if is_open {
            let what = format!("others on this computer may read {path}, which has your keys");
            return Err(Failure::here(what, format!("Run `chmod 600 {path}`.")));
        }
        toml::from_str(&text).map_err(|error| {
            let what = format!("{path} can't be used: {error}");
            Failure::here(what.trim_end(), "Correct that line.")
        })
    }

    /// All or nothing, since it may hold the only copy of a key.
    fn write(&self, path: &Path) -> io::Result<()> {
        let folder = path.parent().unwrap_or(Path::new("."));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let new = path.with_extension(process::id().to_string());
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        let text = toml::to_string(self).map_err(io::Error::other)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(new, path)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn clusters_are_kept_with_all_that_they_have() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("colossal/clusters.toml");
        assert!(Clusters::read(&path).unwrap().clusters.is_empty());
        let shop = Cluster {
            urls: vec!["https://a:7400".into(), "https://b:7400".into()],
            key: "colossal_0_0_5".into(),
            ca: Some("-----BEGIN\nabc\n".into()),
        };
        let clusters = Clusters {
            current: Some("the shop".into()),
            clusters: [("the shop".into(), shop.clone())].into(),
        };
        clusters.write(&path).unwrap();
        let mut found = Clusters::read(&path).unwrap();
        assert_eq!(found.current.as_deref(), Some("the shop"));
        let found = found.clusters.remove("the shop").unwrap();
        assert_eq!(
            (found.urls, found.key, found.ca),
            (shop.urls, shop.key, shop.ca)
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let failure = Clusters::read(&path).err().unwrap();
        assert!(failure.next.contains("chmod 600"), "{failure}");
    }
}
