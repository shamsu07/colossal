//! What a machine doesn't take, so that its messages stay within bounds.

use colossal_core::testing::scripts::to;
use colossal_core::{Command, Refusal};

use super::{HOME, Machines};
use crate::action::Answer;

const MIB: usize = 1 << 20;

/// There is no such boundary, so all that comes of it is an entry of the log.
fn large(bytes: usize) -> Command {
    to(HOME, 1, vec![0; bytes])
}

#[test]
fn what_would_fit_no_message_never_gets_into_the_log() {
    let mut machines = Machines::new(1);
    let refusal = Answer::Refused(Refusal::NoBoundary);
    assert_eq!(machines.ask(1, large(MIB)), refusal);
    let applied = machines.node(1).applied();
    let refusal = Answer::Refused(Refusal::TooLarge);
    assert_eq!(machines.ask(1, large(32 * MIB)), refusal);
    assert_eq!(machines.node(1).applied(), applied);
}
