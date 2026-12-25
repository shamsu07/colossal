//! What a call can cost at most, and what it did cost by its answer (`docs/design/kernel.md`, 3.6).
//!
//! The most has to be true whatever the request says, since limits on money rest on it. So a request
//! with anything in it that isn't known here has no known most, and the caller may refuse it.

use std::collections::HashSet;

use colossal_core::Money;
use serde::{Deserialize, Serialize};

use crate::answer::Response;
use crate::request::{Method, Request};

mod most;
#[cfg(test)]
mod tests;
mod used;

/// What calls to a tool cost, as its owner set it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Prices {
    /// The same for each call.
    Each(Money),
    /// By tokens, for a provider that speaks like Anthropic or `OpenAI`.
    Models(PriceList),
}

/// The prices of models. [`PriceList::shipped`] is the one that comes with a release. An owner may
/// have another, in the same JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceList {
    /// The day on which the sources said so.
    pub date: String,
    pub sources: Vec<String>,
    pub models: Vec<Model>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    /// A name has to be here in full, since a model of another date may have another price.
    pub names: Vec<String>,
    pub rates: Rates,
    #[serde(default)]
    pub beyond: Option<Beyond>,
    /// The most tokens in an answer, for requests that name no limit.
    #[serde(default)]
    pub longest_output: Option<u64>,
    /// The most tokens that one image can take. Without it, requests with images have no known most.
    #[serde(default)]
    pub image: Option<u64>,
}

/// The price of one token. In billionths of a dollar that is the same number as in thousandths of a
/// dollar for a million tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rates {
    pub input: Money,
    pub cache_read: Money,
    pub cache_write: Money,
    /// For a cache that lasts for hours.
    pub long_cache_write: Money,
    pub output: Money,
}

/// Other rates for the whole of a request that has over so many tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Beyond {
    pub tokens: u64,
    pub rates: Rates,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quote {
    pub most: Result<Money, Unknown>,
    /// Reads the cost from the answer. None if nothing is known of the model.
    pub meter: Option<Meter>,
}

/// Why nobody can say what a request will cost at most, in words for the author of the code.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unknown {
    #[error("no price is known for requests to this address")]
    Address,
    #[error("the request's body isn't JSON as models take it")]
    Unreadable,
    #[error("no price is known for the model {0:?}")]
    Model(String),
    #[error("nobody knows what {0:?} can cost at most")]
    Uses(String),
    #[error("the request sets no limit on the answer's tokens")]
    NoLimit,
}

/// Knows the price of one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Meter {
    Each(Money),
    Tokens {
        format: Format,
        rates: Rates,
        beyond: Option<Beyond>,
    },
}

/// How requests and answers are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    /// Anthropic's Messages.
    Messages,
    /// `OpenAI`'s Chat Completions, which many others speak as well.
    ChatCompletions,
    /// `OpenAI`'s Responses.
    Responses,
}

/// Tokens by what they cost. Each counts once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tokens {
    input: u64,
    cache_read: u64,
    cache_write: u64,
    long_cache_write: u64,
    output: u64,
}

impl Prices {
    pub fn quote(&self, request: &Request) -> Quote {
        let list = match self {
            Self::Each(price) => {
                return Quote {
                    most: Ok(*price),
                    meter: Some(Meter::Each(*price)),
                };
            }
            Self::Models(list) => list,
        };
        let unknown = |why| Quote {
            most: Err(why),
            meter: None,
        };
        let Some(format) = Format::of(request) else {
            return unknown(Unknown::Address);
        };
        let Some(fields) = most::Fields::read(&request.body) else {
            return unknown(Unknown::Unreadable);
        };
        let name = fields.text("model").unwrap_or_default();
        let Some(model) = list.model(name) else {
            return unknown(Unknown::Model(shorten(name)));
        };
        let meter = Meter::Tokens {
            format,
            rates: model.rates,
            beyond: model.beyond,
        };
        let most = most::tokens(format, &fields, model);
        Quote {
            most: most.map(|tokens| cost(tokens, model.rates, model.beyond)),
            meter: Some(meter),
        }
    }
}

impl PriceList {
    /// The providers' own prices for direct use, without discounts, on the list's date.
    pub fn shipped() -> Self {
        serde_json::from_str(include_str!("price/list.json")).expect("a test reads the same file")
    }

    /// Whether no model has two prices.
    pub fn is_clear(&self) -> bool {
        let mut names = HashSet::new();
        let mut all = self.models.iter().flat_map(|model| &model.names);
        all.all(|name| names.insert(name))
    }

    fn model(&self, name: &str) -> Option<&Model> {
        let mut models = self.models.iter();
        models.find(|model| model.names.iter().any(|other| other == name))
    }
}

impl Meter {
    /// What the provider charged for this answer. None if the answer doesn't say, or if it says
    /// that other prices than the usual ones count, and then it may be the most.
    pub fn cost(&self, response: &Response) -> Option<Money> {
        match *self {
            Self::Each(price) => Some(price),
            // Neither provider charges for errors.
            Self::Tokens { .. } if !(200..300).contains(&response.status) => Some(Money::ZERO),
            Self::Tokens {
                format,
                rates,
                beyond,
            } => used::tokens(format, response).map(|tokens| cost(tokens, rates, beyond)),
        }
    }
}

impl Format {
    fn of(request: &Request) -> Option<Self> {
        let path = request.address.path();
        if request.method != Method::Post {
            None
        } else if path.ends_with("/chat/completions") {
            Some(Self::ChatCompletions)
        } else if path.ends_with("/messages") {
            Some(Self::Messages)
        } else if path.ends_with("/responses") {
            Some(Self::Responses)
        } else {
            None
        }
    }
}

fn cost(tokens: Tokens, rates: Rates, beyond: Option<Beyond>) -> Money {
    let Tokens {
        input,
        cache_read,
        cache_write,
        long_cache_write,
        output,
    } = tokens;
    let request = [input, cache_read, cache_write, long_cache_write];
    let request = request.into_iter().fold(0, u64::saturating_add);
    let rates = beyond
        .filter(|beyond| request > beyond.tokens)
        .map_or(rates, |beyond| beyond.rates);
    [
        (input, rates.input),
        (cache_read, rates.cache_read),
        (cache_write, rates.cache_write),
        (long_cache_write, rates.long_cache_write),
        (output, rates.output),
    ]
    .into_iter()
    .map(|(count, rate)| Money(rate.0.saturating_mul(count)))
    .fold(Money::ZERO, Money::plus)
}

/// The request may name anything, at any length.
fn shorten(name: &str) -> String {
    name.chars().take(100).collect()
}
