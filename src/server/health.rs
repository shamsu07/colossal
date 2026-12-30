//! How this machine is: whether it can do a leader's work, and whether it was asked to leave.

mod joining;

use std::time::{Duration, Instant};

use colossal_node::{Fitness, Node};

use self::joining::Joining;
use super::room::Room;
use super::workers::Shift;

/// How long a machine that leaves waits for the calls that it has. A step that is cut off runs again.
/// Whoever runs the machine may end it by force later, as Kubernetes does after 30 seconds.
const LEAVING: Duration = Duration::from_secs(20);

pub(super) struct Health {
    pub(super) room: Room,
    fitness: Fitness,
    /// When the machine ends at the latest, if it was asked to leave.
    leaves_by: Option<Instant>,
    joining: Joining,
}

impl Health {
    pub(super) fn new(room: Room) -> Self {
        Self {
            room,
            fitness: Fitness::Fit,
            leaves_by: None,
            joining: Joining::new(Instant::now()),
        }
    }

    pub(super) fn leave(&mut self) {
        self.leaves_by.get_or_insert(Instant::now() + LEAVING);
    }

    /// Whether the machine was asked to leave, and has nothing left that is worth waiting for.
    pub(super) fn may_end(&self, is_idle: impl FnOnce() -> bool) -> bool {
        let may = |by| Instant::now() >= by || is_idle();
        self.leaves_by.is_some_and(may)
    }

    /// Finds out how the machine is, and tells the node if that has changed.
    pub(super) fn look(&mut self, shift: &Shift, node: &mut Node, now: Instant) {
        if let Some(news) = self.joining.look(node.waits_for(), now) {
            eprintln!("{news}");
        }
        let fitness = if self.leaves_by.is_some() {
            Fitness::Leaving
        } else if self.room.is_full() {
            Fitness::Full
        } else if shift.is_sick() {
            Fitness::Sick
        } else {
            Fitness::Fit
        };
        if fitness == self.fitness {
            return;
        }
        self.fitness = fitness;
        node.set_fitness(fitness);
        let why = match fitness {
            Fitness::Fit => return eprintln!("this machine can lead again"),
            Fitness::Leaving => "this machine is about to end",
            Fitness::Filling => "this machine lacks what the others have",
            Fitness::Full => "the disk is nearly full",
            Fitness::Sick => "workers fail even at a program of ours",
        };
        eprintln!("{why}, so another machine should lead");
    }
}
