//! Runs agents' steps: what the core gives a step becomes what the engine reads, and what the
//! program asked for becomes the core's record.

mod text;

pub use text::turn;
