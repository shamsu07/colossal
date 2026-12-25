//! Calls to models and tools, for each owner of keys in a locked process of its own
//! (`docs/design/kernel.md`, 3.5).
//!
//! The node's side is a [`Pool`]. It starts the gateways, which run [`serve`], hands them calls and
//! hears what became of these. What a call asks and is told is in [`Request`] and [`Answer`], and
//! what it costs in [`Prices`].

mod answer;
mod bytes;
mod call;
mod line;
mod network;
mod pool;
mod price;
mod request;
mod room;
mod serve;
#[cfg(feature = "testing")]
pub mod testing;
mod tool;
mod wire;

pub use answer::{Answer, Refusal, Response};
pub use bytes::Unreadable;
pub use call::{Call, Piece};
pub use line::Patience;
pub use network::Network;
pub use pool::{News, Pool, Setup};
pub use price::{Beyond, Meter, Model, PriceList, Prices, Quote, Rates, Unknown};
pub use request::{BadHeaders, Headers, Method, Request, is_for_code};
pub use serve::serve;
pub use tool::{BadKey, Key, Secret, Tool, tool_of_key};
