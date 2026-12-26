//! The price list that tools can go by. There is one so far, which comes with a release.

use colossal_core::{Price, Tool};
use colossal_gateway::{PriceList, Prices};

/// The name of the price list in [`Price::List`].
pub const PRICE_LIST: &str = "shipped";

/// Whether the tool goes by prices that are known here. If not, it must not get into the log.
pub fn has_known_prices(tool: &Tool) -> bool {
    match &tool.price {
        Price::Fixed(_) => true,
        Price::List { name, .. } => name.0 == PRICE_LIST,
    }
}

/// The prices of a tool that goes by [`PRICE_LIST`].
pub(crate) fn listed() -> Prices {
    Prices::Models(PriceList::shipped())
}
