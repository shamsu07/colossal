//! Runs agents' steps: what the core gives a step becomes what the engine reads, and what the
//! program asked for becomes the core's record.

mod names;
mod prices;
mod record;
#[cfg(feature = "testing")]
pub mod testing;
mod text;

pub use prices::{PRICE_LIST, has_known_prices, listed};
pub use record::Asking;
pub use text::turn;
