//! What is on its way between the machines.

use std::collections::BTreeMap;

use colossal_core::testing::Dice;
use colossal_node::{Message, NodeId};

#[derive(Default)]
pub(crate) struct Network {
    /// By the time of arrival. The second number tells them apart.
    packets: BTreeMap<(u64, u64), Packet>,
    sent: u64,
    /// The ways from one machine to another that let nothing through, and until when.
    cuts: BTreeMap<(NodeId, NodeId), u64>,
    /// Of a hundred packets, so many are lost, and as many come twice.
    pub(crate) faults: u64,
}

struct Packet {
    from: NodeId,
    to: NodeId,
    bytes: Vec<u8>,
}

impl Network {
    pub(crate) fn cut(&mut self, from: NodeId, to: NodeId, until: u64) {
        self.cuts.insert((from, to), until);
    }

    pub(crate) fn heal(&mut self) {
        self.cuts.clear();
        self.faults = 0;
    }

    pub(crate) fn send(
        &mut self,
        (from, to): (NodeId, NodeId),
        message: &Message,
        now: u64,
        dice: &mut Dice,
    ) {
        let is_cut = self.cuts.get(&(from, to)).is_some_and(|end| now < *end);
        let copies = match dice.roll(100) {
            roll if is_cut || roll < self.faults => 0,
            roll if roll < 2 * self.faults => 2,
            _ => 1,
        };
        for _ in 0..copies {
            self.sent += 1;
            let is_late = dice.roll(100) < self.faults;
            let delay = 1 + dice.roll(if is_late { 1_000 } else { 20 });
            let bytes = message.encode();
            let packet = Packet { from, to, bytes };
            self.packets.insert((now + delay, self.sent), packet);
        }
    }

    /// The next message that has arrived by now.
    pub(crate) fn receive(&mut self, now: u64) -> Option<(NodeId, NodeId, Message)> {
        let first = self.packets.first_entry()?;
        if first.key().0 > now {
            return None;
        }
        let Packet { from, to, bytes } = first.remove();
        Some((from, to, Message::decode(&bytes).unwrap()))
    }
}
