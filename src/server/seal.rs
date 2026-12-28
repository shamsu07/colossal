//! Seals the keys of tools before they enter the log. So no record, row, checkpoint or copy holds one in
//! the open, and what somebody steals of a machine's data opens nothing without the cluster's key, which
//! lies apart from it.

use std::path::Path;
use std::{fmt, fs, io};

use aws_lc_rs::aead::{AES_256_GCM, Aad, Nonce, RandomizedNonceKey};
use aws_lc_rs::hmac::{self, HMAC_SHA256};
use colossal_core::{BoundaryId, Digest, Key as CoreKey, Name, Rows, Section};
use colossal_gateway::Key;

use super::{Error, Result};

/// What the cluster's key is for. Each use has a key of its own, made from it.
pub(super) struct Seal {
    keys: RandomizedNonceKey,
    digests: hmac::Key,
}

impl Seal {
    /// Reads the cluster's key.
    pub(super) fn read(file: &Path) -> Result<Self> {
        let bad = |why: String| Error::Key {
            file: file.into(),
            why,
        };
        let bytes = fs::read(file).map_err(|why| bad(why.to_string()))?;
        if bytes.len() != 32 {
            return Err(bad("it has to hold 32 random bytes".into()));
        }
        let cluster = hmac::Key::new(HMAC_SHA256, &bytes);
        let key_for = |purpose: &str| hmac::sign(&cluster, purpose.as_bytes());
        let keys = RandomizedNonceKey::new(&AES_256_GCM, key_for("tools' keys").as_ref());
        Ok(Self {
            keys: keys.map_err(|why| bad(why.to_string()))?,
            digests: hmac::Key::new(HMAC_SHA256, key_for("digests").as_ref()),
        })
    }

    /// Only for this boundary and name does it open again. The nonce comes first.
    pub(super) fn close(&self, boundary: BoundaryId, name: &Name, key: Key) -> io::Result<Vec<u8>> {
        let mut sealed = String::from(key).into_bytes();
        let place = place(boundary, name);
        let nonce = self.keys.seal_in_place_append_tag(place, &mut sealed);
        let nonce = nonce.map_err(io::Error::other)?;
        sealed.splice(..0, *nonce.as_ref());
        Ok(sealed)
    }

    /// None if it was sealed for another place or by another cluster, or was changed.
    pub(super) fn open(
        &self,
        boundary: BoundaryId,
        name: &Name,
        mut sealed: Vec<u8>,
    ) -> Option<Key> {
        let (nonce, sealed) = sealed.split_first_chunk_mut()?;
        let nonce = Nonce::assume_unique_for_key(*nonce);
        let key = self
            .keys
            .open_in_place(nonce, place(boundary, name), sealed);
        String::from_utf8(key.ok()?.to_vec()).ok()?.try_into().ok()
    }

    /// The hash of a text that only this cluster can make. Whoever knows it can't try out what the
    /// text may have been.
    pub(super) fn digest(&self, text: &[u8]) -> Digest {
        let tag = hmac::sign(&self.digests, text);
        let mut digest = Digest([0; 32]);
        digest.0.copy_from_slice(tag.as_ref());
        digest
    }
}

/// Whether the cluster's key in this file opens all tools' keys that the state has.
pub fn opens_tool_keys(file: &Path, rows: &dyn Rows) -> Result<bool> {
    let seal = Seal::read(file)?;
    let first = CoreKey::Boundary(BoundaryId::OUTERMOST, Section::Head);
    let end = CoreKey::Boundary(BoundaryId(u64::MAX), Section::Head);
    for row in rows.scan(&first..&end) {
        let (key, row) = row?;
        if let CoreKey::Boundary(boundary, Section::ToolKey(name)) = key
            && seal.open(boundary, &name, row.try_into()?).is_none()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

impl fmt::Debug for Seal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Seal")
    }
}

fn place(BoundaryId(boundary): BoundaryId, name: &Name) -> Aad<Vec<u8>> {
    Aad::from([&boundary.to_be_bytes(), name.0.as_bytes()].concat())
}

#[cfg(test)]
mod tests {
    use colossal_core::testing::State;
    use sha2::{Digest as _, Sha256};

    use super::*;

    const HERE: BoundaryId = BoundaryId(7);

    fn seal(bytes: &[u8]) -> Result<Seal> {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("seal");
        fs::write(&file, bytes).unwrap();
        Seal::read(&file)
    }

    fn key() -> Key {
        "a-key-of-a-provider".to_owned().try_into().unwrap()
    }

    #[test]
    fn one_key_that_another_cluster_sealed_is_enough_to_say_so() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("seal");
        fs::write(&file, [1; 32]).unwrap();
        let (own, other) = (seal(&[1; 32]).unwrap(), seal(&[2; 32]).unwrap());
        let name = Name::from("model");
        let mut rows = State::new();
        assert!(opens_tool_keys(&file, &rows).unwrap());
        for (seal, boundary, opens) in [(&own, HERE, true), (&other, BoundaryId(8), false)] {
            let sealed = seal.close(boundary, &name, key()).unwrap();
            let place = CoreKey::Boundary(boundary, Section::ToolKey(name.clone()));
            rows.insert(place, sealed.into());
            assert_eq!(opens_tool_keys(&file, &rows).unwrap(), opens);
        }
    }

    #[test]
    fn a_sealed_key_opens_only_where_it_was_put() {
        let own = seal(&[1; 32]).unwrap();
        let name = Name::from("model");
        let sealed = own.close(HERE, &name, key()).unwrap();
        assert_eq!(own.open(HERE, &name, sealed.clone()), Some(key()));
        assert_eq!(own.open(BoundaryId(8), &name, sealed.clone()), None);
        assert_eq!(own.open(HERE, &"mode".into(), sealed.clone()), None);
        let other = seal(&[2; 32]).unwrap();
        assert_eq!(other.open(HERE, &name, sealed.clone()), None);
        for place in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[place] ^= 1;
            assert_eq!(own.open(HERE, &name, changed), None);
            assert_eq!(own.open(HERE, &name, sealed[..place].to_vec()), None);
        }
    }

    #[test]
    fn a_key_is_sealed_to_something_else_each_time() {
        let own = seal(&[1; 32]).unwrap();
        let close = || own.close(HERE, &"model".into(), key()).unwrap();
        let sealed = close();
        assert_ne!(sealed[..12], close()[..12]);
        let open = String::from(key());
        let mut parts = sealed.windows(open.len());
        assert!(!parts.any(|part| part == open.as_bytes()));
    }

    #[test]
    fn only_the_same_cluster_makes_the_same_digest() {
        let [own, same, other] = [1, 1, 2].map(|byte| seal(&[byte; 32]).unwrap());
        assert_eq!(own.digest(b"text"), same.digest(b"text"));
        assert_ne!(own.digest(b"text"), own.digest(b"texts"));
        assert_ne!(own.digest(b"text"), other.digest(b"text"));
        // Nor does somebody who only has the text.
        let plain: [u8; 32] = Sha256::digest(b"text").into();
        assert_ne!(own.digest(b"text"), Digest(plain));
    }

    #[test]
    fn a_file_that_holds_no_key_is_named() {
        for bytes in [&[][..], &[1; 31], &[1; 33]] {
            let why = seal(bytes).unwrap_err().to_string();
            assert!(
                why.ends_with("seal: it has to hold 32 random bytes"),
                "{why}"
            );
        }
        let why = Seal::read(Path::new("/nowhere/seal")).unwrap_err();
        assert!(why.to_string().starts_with("/nowhere/seal: "), "{why}");
    }
}
