//! Tools: where calls may go, with whose key, and on what terms.

use serde::{Deserialize, Serialize};

use crate::address::{Address, BadAddress};
use crate::call::{Sending, Terms};
use crate::event::length;
use crate::ids::{Millis, Money, Name, Time};

/// An entry in a boundary, under a name.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Tool {
    /// Its requests go there or below.
    pub address: Address,
    /// None sends them as they are.
    pub key: Option<ToolKey>,
    /// The most often that a call may go out.
    pub sending: Sending,
    pub price: Price,
    /// The longest answer, in bytes.
    pub room: u64,
    /// The longest that a call may take, with all its attempts, and with the time that a person takes to
    /// agree to it.
    pub patience: Millis,
    /// Whether a person has to agree to each request before it goes out.
    pub ask_first: bool,
}

/// Names a key of the boundary that has the tool, which no code ever sees.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolKey {
    pub name: Name,
    pub header: Name,
}

/// What an attempt costs.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Price {
    Fixed(Money),
    /// By a price list, which only the runtime reads, and never more than `worst`.
    List {
        name: Name,
        worst: Money,
    },
}

/// What a call asks for below what its tool allows. None takes all of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Less {
    pub sending: Option<Sending>,
    /// The worst case of this request by the tool's price list.
    pub worst: Option<Money>,
    pub room: Option<u64>,
    pub deadline: Option<Time>,
}

/// Why a call doesn't go out, in words for the author of the code that made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum NoCall {
    #[error(transparent)]
    BadAddress(BadAddress),
    #[error("the agent has no tool for this address")]
    NoTool,
    #[error("the agent has several tools for this address, and the request names none")]
    SeveralTools,
    #[error("the agent has no tool with this name")]
    UnknownTool,
    #[error("the tool with this name is for another address")]
    OtherAddress,
    #[error("the tool changed, or is new, and the people of the boundary haven't accepted it yet")]
    NotAccepted,
    #[error("a boundary around the tool doesn't allow it any more")]
    NotAllowed,
    #[error("the call asks for more than its tool allows: {0}")]
    TooMuch(Term),
    #[error("a person was asked, and said no")]
    SaidNo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum Term {
    #[error("to go out more often")]
    Sending,
    #[error("to cost more")]
    Money,
    #[error("a longer answer")]
    Room,
    #[error("more time")]
    Time,
}

impl ToolKey {
    pub(crate) fn bytes(&self) -> u64 {
        length(self.name.0.as_bytes()) + length(self.header.0.as_bytes())
    }
}

impl Tool {
    pub(crate) fn bytes(&self) -> u64 {
        let list = match &self.price {
            Price::Fixed(_) => 0,
            Price::List { name, .. } => length(name.0.as_bytes()),
        };
        self.address.bytes() + self.key.as_ref().map_or(0, ToolKey::bytes) + list
    }

    fn worst(&self) -> Money {
        match self.price {
            Price::Fixed(price) => price,
            Price::List { worst, .. } => worst,
        }
    }

    /// The terms and the deadline of a call that is made now.
    pub fn terms(&self, less: &Less, now: Time) -> Result<(Terms, Time), NoCall> {
        let latest = now.after(self.patience);
        let deadline = less.deadline.unwrap_or(latest);
        if deadline > latest {
            return Err(NoCall::TooMuch(Term::Time));
        }
        let terms = Terms {
            sending: less.sending.unwrap_or(self.sending),
            worst: less.worst.unwrap_or(self.worst()),
            room: less.room.unwrap_or(self.room),
        };
        self.check(terms)?;
        let worst = match self.price {
            Price::Fixed(price) if terms.worst < price => {
                return Err(NoCall::TooMuch(Term::Money));
            }
            Price::Fixed(price) => price,
            Price::List { .. } => terms.worst,
        };
        Ok((Terms { worst, ..terms }, deadline))
    }

    /// Whether a call may still go out on these terms.
    pub(crate) fn check(&self, terms: Terms) -> Result<(), NoCall> {
        if terms.sending > self.sending {
            return Err(NoCall::TooMuch(Term::Sending));
        }
        if terms.worst > self.worst() {
            return Err(NoCall::TooMuch(Term::Money));
        }
        if terms.room > self.room {
            return Err(NoCall::TooMuch(Term::Room));
        }
        Ok(())
    }
}
