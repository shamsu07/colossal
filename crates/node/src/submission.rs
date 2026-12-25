//! What may be asked for from outside.

use colossal_core::{Evidence, HoldCause, Record};
use serde::{Deserialize, Serialize};

/// A record that someone outside may propose. All others say what came of the leader's own work,
/// and only the leader knows that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Record")]
pub struct Submission(Box<Record>);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("nobody outside may say this")]
pub struct NotFromOutside;

impl TryFrom<Record> for Submission {
    type Error = NotFromOutside;

    fn try_from(record: Record) -> Result<Self, NotFromOutside> {
        let may = match &record {
            Record::MakeBoundary { .. }
            | Record::SetLimits { .. }
            | Record::MakeAgent { .. }
            | Record::Message { .. }
            | Record::Upgrade { .. }
            | Record::End { .. }
            | Record::Resume { .. }
            | Record::EndTurn { .. }
            | Record::Answer { .. } => true,
            Record::Hold { cause, .. } => match cause {
                HoldCause::ByPerson => true,
                HoldCause::Crashed { .. } | HoldCause::Diverged { .. } => false,
            },
            // What a person or a look-up found out about a call that is lost.
            Record::Settle { evidence, .. } => match evidence {
                Evidence::Answered { .. } | Evidence::NotDone { .. } => true,
                Evidence::Failed { .. } | Evidence::Lost => false,
            },
            Record::Step(_) | Record::Claim { .. } | Record::Tick => false,
        };
        may.then(|| Self(Box::new(record))).ok_or(NotFromOutside)
    }
}

impl Submission {
    /// Whether it may be refused when there is too much under way. Whatever ends something, or
    /// answers someone who waits, makes room and is always let in.
    pub(crate) fn is_new_work(&self) -> bool {
        matches!(*self.0, Record::MakeAgent { .. } | Record::Message { .. })
    }

    pub(crate) fn into_record(self) -> Record {
        *self.0
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::{
        AgentId, AgentRef, Attempt, CallName, EffectId, GatewayId, Money, RecordNumber, StepNumber,
        TurnNumber,
    };

    use super::*;

    #[test]
    fn only_the_leader_may_say_what_came_of_its_work() {
        let agent = AgentRef {
            id: AgentId(1),
            birth: RecordNumber(1),
        };
        let (turn, step) = (TurnNumber(1), StepNumber(1));
        let effect = EffectId {
            turn,
            step,
            place: 0,
        };
        let attempt = Attempt {
            call: CallName { agent, effect },
            number: 1,
        };
        let settle = |evidence| Record::Settle { attempt, evidence };
        let hold = |cause| Record::Hold { agent, cause };
        let gateway = GatewayId(1);
        for record in [
            Record::Tick,
            Record::Claim { attempt, gateway },
            settle(Evidence::Lost),
            hold(HoldCause::Crashed { turn, step }),
            hold(HoldCause::Diverged { turn, step }),
        ] {
            assert_eq!(Submission::try_from(record), Err(NotFromOutside));
        }
        let cost = Money(0);
        for record in [
            settle(Evidence::NotDone { cost }),
            hold(HoldCause::ByPerson),
        ] {
            assert!(Submission::try_from(record).is_ok());
        }
    }
}
