//! Random power cuts, with up to three batches in flight.

use std::collections::VecDeque;

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng as _, SeedableRng as _};

use super::*;

#[test]
fn whatever_a_power_cut_leaves_of_the_last_batches_nothing_acknowledged_is_lost() {
    for seed in 0..40 {
        let mut random = ChaCha20Rng::seed_from_u64(seed);
        let mut below = |end: usize| random.next_u32() as usize % end;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        let mut entries: Vec<Entry> = Vec::new();
        for term in 1..=5 {
            // Few zeros, so that batches also run past them.
            journal.reserved = journal.len.next_multiple_of(PAGE as u64) + 8 * PAGE as u64;
            journal.file.set_len(journal.reserved).unwrap();
            let mut durable = entries.len();
            let mut flight = VecDeque::new();
            for _ in 0..below(12) {
                if flight.len() < 3 && journal.has_room() && below(3) > 0 {
                    let first = entries.len();
                    for _ in 0..=below(3) {
                        let mut entry = entry(entries.len() as u64 + 1, term);
                        let most = [60, 1400, 9000][below(3)];
                        entry.data.resize(below(most), [0, 7][below(2)]);
                        entries.push(entry);
                    }
                    let batch = Write::Entries(entries[first..].to_vec());
                    flight.push_back((journal.stage([(0, vec![batch])]), entries.len()));
                } else if let Some((mut append, end)) = flight.pop_front() {
                    append.write().unwrap();
                    journal.appended(&append);
                    durable = end;
                }
            }
            drop(journal);

            let mut bytes = fs::read(&path).unwrap();
            for (append, _) in flight {
                let at = usize::try_from(append.at).unwrap();
                bytes.resize(bytes.len().max(at + append.bytes.len()), 0);
                let kept = below(9);
                for (sector, new) in bytes[at..].chunks_mut(512).zip(append.bytes.chunks(512)) {
                    if below(8) < kept {
                        sector.copy_from_slice(new);
                    }
                }
            }
            fs::write(&path, bytes).unwrap();
            let (reopened, mut saved) =
                Journal::open(&path).unwrap_or_else(|err| panic!("seed {seed}: {err}"));
            journal = reopened;
            let kept = saved.remove(&0).unwrap_or_default().entries;
            assert!(kept.len() >= durable, "seed {seed} lost an entry");
            assert!(entries.starts_with(&kept), "seed {seed}");
            entries = kept;
        }
    }
}
