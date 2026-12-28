//! Who answers when an agent calls a model: the provider, if its key is in the environment, or else the
//! [made-up model](super::made_up), which costs nothing. It is decided anew at each start, and a key that
//! isn't there any more is taken away.

use std::env;
use std::net::SocketAddr;

use colossal_core::Sending;
use colossal_door::view::{Boundary, Done, Price, Tool, ToolKey, Tools};
use colossal_door::{Dollars, Limits, form};
use ureq::http::Method;

use crate::agents::dollars;
use crate::client::{Address, Change, Client};
use crate::failure::{Kind, Result};

/// What agents may spend in a day, unless someone has set another limit.
const DAY: Dollars = Dollars(1_000_000_000);
/// What a call may cost at most. The longest answer of a good model comes to a bit more than a dollar.
const CALL: Dollars = Dollars(2_000_000_000);
/// The longest answer, in bytes.
const ANSWER: u64 = 4 << 20;

struct Provider {
    name: &'static str,
    /// Its tool and the key that goes with that, as programs name them.
    tool: &'static str,
    variable: &'static str,
    address: &'static str,
    header: &'static str,
}

const PROVIDERS: [Provider; 2] = [
    Provider {
        name: "Anthropic",
        tool: "anthropic",
        variable: "ANTHROPIC_API_KEY",
        address: "https://api.anthropic.com/",
        header: "x-api-key",
    },
    Provider {
        name: "OpenAI",
        tool: "openai",
        variable: "OPENAI_API_KEY",
        address: "https://api.openai.com/",
        header: "authorization",
    },
];

/// Sets up the tools of models and a limit. Returns who is paid for what, and how to go without.
pub(super) fn settle(client: &Client, made_up: SocketAddr, file: &str) -> Result<String> {
    let day = limit(client)?;
    let mut paid = Vec::new();
    for provider in &PROVIDERS {
        let key = env::var(provider.variable).unwrap_or_default();
        if key.is_empty() {
            provider.leave(client, made_up)?;
        } else {
            provider.join(client, key)?;
            paid.push(provider);
        }
    }
    let variables: Vec<_> = paid.iter().map(|it| it.variable).collect();
    let mut lines: Vec<_> = paid
        .iter()
        .map(|Provider { name, variable, .. }| {
            format!("{name} is paid for what its models do here, with the key in {variable}.")
        })
        .collect();
    if !paid.is_empty() {
        let without = variables.join("= ");
        let day = dollars(day);
        lines.push(format!(
            "All of it together costs {day} a day at most. To go without: {without}= colossal dev {file}"
        ));
    }
    let [Provider { name, variable, .. }, _] = &PROVIDERS;
    if !variables.contains(variable) {
        lines.push(format!(
            "In place of {name}, a made-up model answers, which costs nothing. With {variable} in the \
             environment, a real one does."
        ));
    }
    Ok(lines.join("\n"))
}

/// Sees to it that there is a limit for each day, and returns it.
fn limit(client: &Client) -> Result<Dollars> {
    let Boundary { limits, .. } = client.get(&Address::new(["boundary"]))?;
    if let Some(day) = limits.day {
        return Ok(day);
    }
    let limits = Limits {
        day: Some(DAY),
        ..limits
    };
    let address = Address::new(["boundary", "limits"]);
    client.make::<Done>(&Change::with(Method::PUT, address, &limits))?;
    Ok(DAY)
}

impl Provider {
    fn join(&self, client: &Client, key: String) -> Result<()> {
        let address = Address::new(["tool-keys", self.tool]);
        client.make::<Done>(&Change::with(Method::PUT, address, &form::ToolKey { key }))?;
        let price = Price::List {
            name: "shipped".into(),
            most: CALL,
        };
        let key = ToolKey {
            name: self.tool.into(),
            header: self.header.into(),
        };
        self.put(client, self.address, Some(key), price)
    }

    /// Without a key there is the made-up model, but it speaks only as the first of them.
    fn leave(&self, client: &Client, made_up: SocketAddr) -> Result<()> {
        let tools: Tools = client.get(&Address::new(["tools"]))?;
        let is_ours = |tool: &Tool| tool.address.to_string() == self.address;
        if self.tool == PROVIDERS[0].tool {
            let address = format!("http://{made_up}/");
            self.put(client, &address, None, Price::Each(Dollars::default()))?;
        } else if tools.tools.get(self.tool).is_some_and(is_ours) {
            let tool = Address::new(["tools", self.tool]);
            client.make::<Done>(&Change::new(Method::DELETE, tool))?;
        }
        let key = Address::new(["tool-keys", self.tool]);
        match client.make::<Done>(&Change::new(Method::DELETE, key)) {
            Err(failure) if failure.kind != Kind::Missing => Err(failure),
            Ok(_) | Err(_) => Ok(()),
        }
    }

    fn put(
        &self,
        client: &Client,
        address: &str,
        key: Option<ToolKey>,
        price: Price,
    ) -> Result<()> {
        let tool = Tool {
            address: address.parse().expect("each of these is an address"),
            key,
            sending: Sending::Repeat,
            price,
            answer_bytes: ANSWER,
            seconds: 3_600,
            ask_first: false,
        };
        let address = Address::new(["tools", self.tool]);
        client.make::<Done>(&Change::with(Method::PUT, address, &tool))?;
        Ok(())
    }
}

/// Where the key of a tool comes from, if it is one of these.
pub(super) fn variable(tool: &str) -> Option<&'static str> {
    let provider = PROVIDERS.iter().find(|provider| provider.tool == tool);
    provider.map(|provider| provider.variable)
}
