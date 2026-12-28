//! Says why a machine that began with an empty disk waits for others, so that whoever runs it knows
//! what to do.

use std::time::{Duration, Instant};

use colossal_node::{NodeId, Waiting};

/// Machines that start together are waited for in silence.
const SILENCE: Duration = Duration::from_secs(3);

pub(super) struct Joining {
    waits: Option<Waiting>,
    since: Instant,
    /// The last that was said.
    said: Option<Waiting>,
}

impl Joining {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            waits: None,
            since: now,
            said: None,
        }
    }

    /// What there is to say now, if there is anything new.
    pub(super) fn look(&mut self, waits: Option<Waiting>, now: Instant) -> Option<String> {
        if waits != self.waits {
            self.waits = waits;
            self.since = now;
        }
        let is_over = self.waits.is_none() || now.duration_since(self.since) >= SILENCE;
        if self.waits == self.said || !is_over {
            return None;
        }
        self.said.clone_from(&self.waits);
        Some(describe(self.waits.as_ref()))
    }
}

fn describe(waits: Option<&Waiting>) -> String {
    match waits {
        None => "this machine has all that the others have".into(),
        Some(Waiting::Filling) => {
            "this machine began with an empty disk, and gets everything from the others".into()
        }
        Some(Waiting::Silent(machines)) => format!(
            "nothing of the cluster is on this disk yet, so this machine waits until each of the others \
             has said how much it has. Not heard of yet: {}",
            names(machines)
        ),
        Some(Waiting::Behind(machines)) => {
            let are = if machines.len() == 1 { "is" } else { "are" };
            format!(
                "nothing of the cluster is on this disk yet, and {} {are} being filled, too. This \
                 machine goes on once that is done",
                names(machines)
            )
        }
        Some(Waiting::Lost(machines)) => format!(
            "nothing of the cluster is on this disk, and {} lacks records too. Nobody can tell whether \
             the others have all that was saved, so someone has to go on from a backup, which can be \
             one of a machine that is left",
            names(machines)
        ),
    }
}

fn names(machines: &[NodeId]) -> String {
    let names = machines.iter().map(|NodeId(id)| format!("machine {id}"));
    names.collect::<Vec<_>>().join(" and ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_says_once_whom_it_waits_for() {
        let start = Instant::now();
        let mut joining = Joining::new(start);
        let mut look = |waits: Option<Waiting>, second| {
            joining.look(waits, start + Duration::from_secs(second))
        };
        let silent = |ids: &[u16]| {
            let machines = ids.iter().copied().map(NodeId);
            Some(Waiting::Silent(machines.collect()))
        };
        assert_eq!(look(silent(&[2, 3]), 0), None);
        assert_eq!(look(silent(&[2]), 2), None, "one has just answered");
        let said = look(silent(&[2]), 5).unwrap();
        assert!(said.ends_with("Not heard of yet: machine 2"), "{said}");
        assert_eq!(look(silent(&[2]), 60), None);
        let behind = || Some(Waiting::Behind(vec![NodeId(3)]));
        assert_eq!(look(behind(), 61), None);
        let said = look(behind(), 65).unwrap();
        assert!(said.contains("machine 3 is being filled, too"), "{said}");
        assert!(!said.contains("backup"), "{said}");
        assert_eq!(look(Some(Waiting::Filling), 66), None);
        let said = look(None, 67).unwrap();
        assert_eq!(said, "this machine has all that the others have");
        assert_eq!(look(None, 68), None);
    }

    #[test]
    fn machines_that_start_together_say_nothing() {
        let start = Instant::now();
        let mut joining = Joining::new(start);
        let silent = Waiting::Silent(vec![NodeId(2)]);
        assert_eq!(joining.look(Some(silent), start), None);
        assert_eq!(joining.look(None, start + SILENCE), None);
    }
}
