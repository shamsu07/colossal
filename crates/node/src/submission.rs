//! What may be asked for from outside.

use colossal_core::{Command, Record, Request};
use serde::{Deserialize, Serialize};

/// What someone outside wants done. All other records say what came of the leader's own work, and
/// only the leader knows that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub request: Request,
    pub command: Command,
}

impl Submission {
    /// Whether it may be refused when there is too much under way, or no room on the disks. Whatever ends something, or
    /// answers someone who waits, makes room and is always let in.
    pub(crate) fn is_new_work(&self) -> bool {
        match self.command {
            Command::Begin { .. }
            | Command::MakeBoundary { .. }
            | Command::PutProgram { .. }
            | Command::TakeProgram { .. }
            | Command::PutTool { .. }
            | Command::AddPerson { .. }
            | Command::Look { .. }
            | Command::MakeAgent { .. }
            | Command::Message { .. } => true,
            Command::Boundary { .. }
            | Command::UseVersion { .. }
            | Command::RemoveProgram { .. }
            | Command::RemoveTool { .. }
            | Command::RemovePerson { .. }
            | Command::Agent { .. }
            | Command::Answer { .. }
            | Command::Decide(_)
            | Command::Settle { .. } => false,
        }
    }

    pub(crate) fn into_record(self) -> Record {
        let Self { request, command } = self;
        Record::Outside { request, command }
    }
}
