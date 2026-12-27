//! What one agent may take at most. The limits of a boundary are its own rows.

use crate::ids::{Micros, Millis};

const MB: u64 = 1 << 20;

/// Boundaries and agents inside each other, the outermost boundary and the innermost agent included.
pub const DEPTH: usize = 16;

pub const EVENTS_IN_STEP: usize = 256;
/// A single larger event makes a step of its own.
pub const EVENT_BYTES_IN_STEP: u64 = MB;
pub const EFFECTS_IN_STEP: usize = 1_000;
pub const EFFECT_BYTES_IN_STEP: u64 = 8 * MB;

/// The processor time it may take to run a turn again.
pub const TURN: Micros = Micros(1_000_000);
/// What the steps of an open turn hold. A worker gets all of them to run them again.
pub const STEPS_IN_TURN: u64 = 48 * MB;
/// What a turn may set and append, and once more, what the values that it replaces or deletes may
/// hold. All of that is read when it ends, and every other agent waits meanwhile.
pub const WRITES_IN_TURN: u64 = 16 * MB;
/// The requests from outside that a turn may take in, since all are settled when it ends.
pub const REQUESTS_IN_TURN: u32 = 10_000;
/// So many failed turns in a row hold an agent.
pub const FAILED_TURNS: u8 = 3;

pub const STATE: u64 = 1 << 30;
/// A named value, a list's item or a message.
pub const VALUE: u64 = MB;
/// The tools of one boundary.
pub const TOOLS: usize = 100;
/// The keys of one boundary for its tools, and the sealed bytes of one.
pub const TOOL_KEYS: usize = 100;
pub const TOOL_KEY: u64 = 4 << 10;
/// A program's text.
pub const PROGRAM: u64 = 16 * MB;
pub const NAME: usize = 256;
/// The error text that is kept of a failed turn.
pub const REASON: usize = 1_000;
/// The named values that come along with a turn's first step.
pub const VALUES_AT_START: u64 = 64 << 10;
/// The lists whose lengths come along with it.
pub const LISTS_AT_START: usize = 1_000;

/// Open calls, timers and questions. Calls that nobody waits for any more are counted apart, up to
/// the same number.
pub const WAITS: u32 = 1_000;
/// Live helpers of an agent, and boundaries that it made.
pub const INSIDE: u32 = 1_000;
pub const ANSWER: u64 = 8 * MB;
/// Answers still owed to an agent.
pub const OWED: u64 = 64 * MB;

pub const INBOX: u32 = 10_000;
pub const INBOX_BYTES: u64 = 16 * MB;
/// One sender may take up one part in this many of an inbox.
pub const SHARES: u32 = 4;
/// Messages in a row, each set off by the one before.
pub const CHAIN: u16 = 1_000;

/// How long someone above may look into a boundary before they have to say so again.
pub const LOOK: Millis = Millis(3_600_000);
/// How long a request's id is remembered.
pub const REQUEST: Millis = Millis(3_600_000);
/// How long a failed turn and an ended agent are kept.
pub const HISTORY: Millis = Millis(7 * 86_400_000);
/// How long a version of a program stays that isn't current any more.
pub const VERSION: Millis = Millis(14 * 86_400_000);
/// Until something that had no room is tried again.
pub const NO_ROOM: Millis = Millis(1_000);
/// The same for a message that has waited for longer than this.
pub const NO_ROOM_LONG: Millis = Millis(60_000);
/// Until a call in a boundary that is paused is tried again.
pub const PAUSED: Millis = Millis(60_000);

/// What one [`Tick`](crate::Record::Tick) does at most, so that no agent's end keeps the others
/// waiting.
pub const DUE_IN_TICK: usize = 100;
/// The messages, doors or members that one thing that is due may handle.
pub const ROWS_AT_ONCE: usize = 100;
/// What a record may delete in passing. The rest is due next.
pub const BYTES_AT_ONCE: u64 = 8 * MB;
/// What a row counts on top of its bytes where bytes stand for time.
pub const ROW: u64 = 2 << 10;
