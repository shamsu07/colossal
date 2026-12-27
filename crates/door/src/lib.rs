//! The way in for people and programs: HTTP with JSON (`docs/http.md`; `docs/design/kernel.md`, 3.4
//! and 3.12).
//!
//! What can be asked is an [`Ask`], and what comes back an [`Answer`], whose JSON is that of a
//! [`view`]. People send [`form`]s. The node, the command line and the tests share these.
//!
//! A door is a [`Process`] that runs [`serve`]. It turns HTTP into asks, holds people's connections
//! and decides nothing. It is locked down, since everyone out there can talk to it, and its node
//! trusts nothing that it says.

mod answer;
mod ask;
pub mod form;
mod key;
mod name;
mod problem;
mod process;
mod serve;
mod units;
pub mod view;
mod wire;

pub use answer::{Answer, Json, Live, Speech};
pub use ask::{
    Ask, CallChange, Change, Door, Finding, Follow, How, NewKey, Page, PersonChange, ProgramChange,
    Question, ToolChange, ToolSecret, What,
};
pub use key::{BadKey, Key, Secret, Signature};
pub use name::{BadName, CallId, Part, Path, RequestName};
pub use problem::{About, Code, Level, Problem};
pub use process::{Door as Process, Heard};
pub use serve::room::{Held, Room};
pub use serve::serve;
pub use units::{BadDollars, BadHash, Dollars, Hash, Limits};
pub use wire::Identity;
