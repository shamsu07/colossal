//! Fills a directory with the files of a machine, so that it has all of them or passes for nothing.
//!
//! They are made in a directory inside, and move out when they are durable, the journal last. Without
//! a journal no machine starts with the rest, and no backup is read. The directory itself may be the
//! root of a disk, so it can't take another one's place.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::path::Path;

use super::backup::NOTE;
use crate::log::JOURNAL;
use crate::{Error, Result};

/// What is there while this goes on, or since it was interrupted.
const UNFINISHED: &str = "unfinished";

/// `make` makes the files in the directory that it is given. It goes on after an interruption by
/// starting again, but never touches what others have put there.
pub(super) fn fill<T>(directory: &Path, make: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    clear(directory)?;
    let inside = directory.join(UNFINISHED);
    fs::create_dir_all(&inside)?;
    let made = make(&inside).inspect_err(|_| {
        // The next try does so too.
        let _ = fs::remove_dir_all(&inside);
    })?;
    for name in names(&inside)? {
        if name != JOURNAL {
            fs::rename(inside.join(&name), directory.join(&name))?;
        }
    }
    sync(directory)?;
    fs::rename(inside.join(JOURNAL), directory.join(JOURNAL))?;
    fs::remove_dir(&inside)?;
    sync(directory)?;
    Ok(made)
}

/// Deletes what an interruption left. Fails if there is anything else.
fn clear(directory: &Path) -> Result<()> {
    if !directory.try_exists()? {
        return Ok(());
    }
    let names = names(directory)?;
    let is_ours =
        |name: &OsStr| name == UNFINISHED || name == NOTE || colossal_store::is_file(name);
    if names.iter().any(|name| !is_ours(name)) || !names.iter().any(|name| name == UNFINISHED) {
        return if names.is_empty() {
            Ok(())
        } else {
            Err(Error::Occupied)
        };
    }
    for name in names.iter().filter(|name| *name != UNFINISHED) {
        fs::remove_file(directory.join(name))?;
    }
    Ok(fs::remove_dir_all(directory.join(UNFINISHED))?)
}

/// Everything in a directory but what a file system puts into its own root.
pub(super) fn names(directory: &Path) -> io::Result<Vec<OsString>> {
    let files = fs::read_dir(directory)?.map(|file| Ok(file?.file_name()));
    let names = files.collect::<io::Result<Vec<_>>>()?;
    Ok(names
        .into_iter()
        .filter(|name| name != "lost+found")
        .collect())
}

fn sync(directory: &Path) -> io::Result<()> {
    File::open(directory)?.sync_all()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    /// Files with the names that a machine's have.
    fn make(inside: &Path) -> Result<()> {
        for name in ["journal", "state.redb"] {
            fs::write(inside.join(name), "new")?;
        }
        Ok(())
    }

    fn found(directory: &Path) -> Vec<(String, String)> {
        let mut names = names(directory).unwrap();
        names.sort();
        let read = |name: OsString| {
            let text = fs::read_to_string(directory.join(&name)).unwrap_or_default();
            (name.into_string().unwrap(), text)
        };
        names.into_iter().map(read).collect()
    }

    #[test]
    fn what_an_interruption_left_is_made_again_and_nothing_else_is_touched() {
        let whole = [("journal", "new"), ("state.redb", "new")]
            .map(|(name, text)| (name.to_owned(), text.to_owned()));
        // What is there, and whether it may be filled.
        let cases: [(&[&str], bool); 9] = [
            (&[], true),
            (&["lost+found"], true),
            (&["unfinished/state.redb"], true),
            (&["unfinished/journal", "state.redb"], true),
            (&["unfinished/journal", "state.redb", "backup.txt"], true),
            (&["state.redb"], false),
            (&["backup.txt"], false),
            (&["unfinished/journal", "journal"], false),
            (&["unfinished/journal", "letter"], false),
        ];
        for (files, is_free) in cases {
            let directory = TempDir::new().unwrap();
            for file in files {
                let path = directory.path().join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "old").unwrap();
            }
            let before = found(directory.path());
            let filled = fill(directory.path(), make);
            assert_eq!(filled.is_ok(), is_free, "{files:?}: {filled:?}");
            let after = found(directory.path());
            assert_eq!(after, if is_free { whole.to_vec() } else { before });
        }
    }

    #[test]
    fn nothing_is_left_of_what_could_not_be_made() {
        let directory = TempDir::new().unwrap();
        let place = directory.path().join("copy");
        let failed = fill(&place, |inside| {
            make(inside)?;
            Err::<(), _>(Error::NotWhole)
        });
        assert!(matches!(failed, Err(Error::NotWhole)));
        assert_eq!(found(&place), []);
        fill(&place, make).unwrap();
    }

    #[test]
    fn without_the_other_files_there_is_no_journal() {
        let directory = TempDir::new().unwrap();
        let failed = fill(directory.path(), |inside| {
            // So the state can't move here.
            fs::create_dir_all(directory.path().join("state.redb/in the way"))?;
            make(inside)
        });
        assert!(matches!(failed, Err(Error::Rows(_))), "{failed:?}");
        assert!(!directory.path().join("journal").exists());
    }
}
