//! The way in for people and programs: HTTP with JSON (`docs/http.md`; `docs/design/kernel.md`, 3.4
//! and 3.12).
//!
//! What can be asked is an [`Ask`], and what comes back an [`Answer`], whose JSON is that of a
//! [`view`]. The node, the command line and the tests share these.

mod answer;
mod ask;
mod key;
mod name;
mod problem;
mod units;
pub mod view;

pub use answer::{Answer, Json, Live, Speech};
pub use ask::{Ask, Change, Door, Finding, Follow, How, NewKey, Page, Question, ToolSecret, What};
pub use key::{BadKey, Key, Secret, Signature};
pub use name::{BadName, CallId, Part, Path, RequestName};
pub use problem::{About, Code, Level, Problem};
pub use units::{BadDollars, Dollars, Limits};
