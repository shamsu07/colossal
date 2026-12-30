//! The rules of boundaries, agents, turns, calls and money (`docs/design/kernel.md`, 3.1, 3.5 and 3.6), as one
//! state machine without I/O, threads, clocks or random numbers.
//!
//! Every replica applies the same records in the same order with [`apply`], and so has the same
//! [`Rows`]. The leader does the [`Task`]s that this returns, but only once the record is saved, and
//! proposes what comes of them as new records. It decides nothing by itself: whether a step counts,
//! a call may go out or a limit is passed is checked here, against the rows alone.
//!
//! What always holds, after every record:
//!
//! 1. An address is that of one living agent, and every living agent has its own. An agent has at
//!    most one open turn, with an event for its next step or an open wait that will end.
//! 2. A wait ends once, with one event. An event is used by one step, and by a turn that is done at
//!    most once.
//! 3. Named state changes only when a turn is done. A failed turn leaves its calls, their costs and
//!    its messages as they are, and what it was given is put aside.
//! 4. For each level and period, what is spent and set aside is within the limit, unless the limit
//!    was lowered or a provider charged more than the worst case. What is set aside is the worst case
//!    of every attempt that isn't settled.
//! 5. A `once` call has at most one attempt, and one gateway that may send it.
//! 6. The bytes of an agent are those of its rows, with the room set aside for answers. Those of a
//!    boundary are its own rows', its agents' and those of the boundaries inside. Both are within
//!    their limits, unless a limit was lowered.
//! 7. The tasks follow from the other rows: agents with something to do, calls likewise, and
//!    deadlines.
//! 8. A request from outside waits for as long as its message is in an inbox or an open turn, and is
//!    settled once.
//! 9. Every living agent's program is there, and so is its current version. Any other version goes
//!    after a while, and a turn that is open on it can't go on. What runs in a private boundary is a
//!    program from inside it.
//! 10. A call goes out only through a tool that its agent has at that moment, and within its terms. If
//!     the tool asks first, someone agreed to this very request, and not too long ago.
//! 11. Boundaries and agents are a tree, at most 16 deep. What an agent makes is inside it, and
//!     nothing goes before what is inside. No step is taken and no call goes out in a boundary that
//!     is paused or being deleted.
//! 12. A message arrives only if every wall between its sender and its receiver is open for it at that
//!     moment. The sender can't tell a shut wall from an address where nobody lives. The receiver
//!     hears the sender's name only if it gave it that name.
//! 13. A record takes a bounded time, since all agents of a node wait for it: what a turn holds has
//!     limits, and what goes with an agent or a boundary goes in several records.
//! 14. Whoever is outside does only what they have a right to, where they are at home or inside that,
//!     and never behind a private wall. Someone with every right is always at home in the outermost
//!     boundary and in each private one.
//! 15. A step is taken only at the time that every level with a limit on steps a second gave it, one
//!     level after the other from the inside. A level gives each step a time of its own.
//! 16. As long as the same step of an open turn comes next, the turn's longest request, its saved
//!     steps and the first of its events stay as they are, and new events come after those. So the
//!     record of that step can be packed against these rows, and unpacked when it is applied.

mod address;
mod agent;
mod apply;
mod boundary;
mod budget;
mod call;
mod changes;
mod command;
mod error;
mod event;
mod ids;
mod key;
pub mod limits;
mod names;
mod pace;
mod people;
mod program;
mod receipt;
mod record;
mod rows;
mod run;
mod state;
mod task;
#[cfg(feature = "testing")]
pub mod testing;
mod tool;
mod toolbox;
mod tree;
mod walls;

pub use address::{Address, BadAddress, RequestAddress};
pub use agent::{
    Agent, Deed, Failure, Given, Held, Inbox, Left, Longest, OpenTurn, Reason, SavedStep, Span,
    Stage, Waiting, When,
};
pub use apply::{Applied, apply};
pub use boundary::{Boundary, Life, Prefix, Privacy};
pub use budget::{Budget, Limits, Period, Short, Tally};
pub use call::{
    Call, CallState, Decision, Evidence, Sending, Terms, ToolRequest, Verdict, Wait, WaitOn,
};
pub use command::{AgentChange, BoundaryChange, Command, Request};
pub use error::{Breach, Error, Refusal, Result};
pub use event::{
    Body, Event, Message, Origin, Outcome, Outgoing, Queued, Recipient, Sender, Share,
};
pub use ids::{
    AgentId, AgentRef, Attempt, BoundaryId, CallName, Caller, CodeVersion, Digest, EffectId,
    GatewayId, Micros, Millis, Money, Name, Place, RecordNumber, RequestId, Seed, StepNumber, Time,
    TurnNumber,
};
pub use key::{Key, Part, Section};
pub use names::{HashKey, find_agent, find_boundary, find_helper, path};
pub use people::{Denied, Look, Person, Right, check_right, find_person, may};
pub use program::{
    Build, Program, ProgramRef, Version, find_program, find_version, offered_program, program_text,
};
pub use receipt::{Fate, Receipt, Reply, reply};
pub use record::{
    Effect, Entry, Member, NewAgent, NewCall, OwnDoor, Record, Setup, Step, StepResult, StuckCause,
    Within,
};
pub use rows::{Row, Rows, merge};
pub use run::{Input, Next, Run, Start, next_input, next_run};
pub use state::{Listing, items, list_length, value};
pub use task::{Due, Task, next_wake, tasks, waiting_of};
pub use tool::{Less, NoCall, Price, Term, Tool, ToolKey};
pub use toolbox::{Found, Handed, Line, OwnTool, find_tool, named_tool, offered_tool, sealed_key};
pub use tree::{around, is_inside, is_running, paused};
pub use walls::{Door, Lock, Wall, wall_between};
