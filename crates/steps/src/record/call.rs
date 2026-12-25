//! Calls: which tool one goes to, and what it can cost at most.

use std::io;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use colossal_core::{
    Key, Less, Money, Name, NewCall, Price, RequestAddress, Section, Tool, find_tool,
};
use colossal_gateway::{Headers, Method, Request, is_for_code, tool_of_key};
use colossal_worker::Content;

use super::{Asking, Halt};
use crate::prices::PRICE_LIST;

/// How an address begins that is below that of a tool.
const TOOL: &str = "tool:";

/// The core looks for a tool by its name before it looks at where a call goes, and refuses this
/// one. No name on the internet ends in `invalid` (RFC 2606).
const NOWHERE: &str = "https://tool.invalid/";

/// What Node.js sends with a `fetch` that says nothing else. Some servers refuse requests without.
const USUAL: [(&str, &str); 2] = [("accept", "*/*"), ("user-agent", "node")];

impl Asking<'_> {
    pub(super) fn call(
        &self,
        tag: Name,
        request: colossal_worker::Request,
        mut less: Less,
    ) -> Result<NewCall, Halt> {
        let url = request.url;
        let halt = |why: String| Halt::Turn(format!("{why}, in a call to {url}"));
        let method = method(&request.method).map_err(halt)?;
        let headers = headers(request.headers);
        let (tool, address) = if let Some(below) = url.strip_prefix(TOOL) {
            let (name, address) = self.below_tool(below)?;
            (Some(name), address)
        } else {
            let mut values = headers.iter().map(|(_, value)| value);
            let name = values.find_map(|value| tool_of_key(value));
            (name.map(Name::from), url.clone())
        };
        let headers = Headers::try_from(headers).map_err(|bad| halt(bad.to_string()))?;
        let body = match request.content {
            Content::Text(text) => text.into_bytes(),
            Content::Base64(text) => BASE64_STANDARD
                .decode(text)
                .map_err(|_| halt("the body isn't base64".to_owned()))?,
        };
        // The core says what is wrong with an address.
        let content = match address.parse::<RequestAddress>() {
            Err(_) => Vec::new(),
            Ok(parsed) => {
                let request = Request {
                    method,
                    address: parsed,
                    headers,
                    body,
                };
                less.worst = self.worst(&address, tool.as_ref(), &request)?;
                request.encode()
            }
        };
        Ok(NewCall {
            tag,
            tool,
            address,
            content,
            less,
        })
    }

    /// The tool that `NAME/rest?query` names, and its own address with the rest below it.
    fn below_tool(&self, below: &str) -> Result<(Name, String), Halt> {
        let end = below.find(['/', '?']).unwrap_or(below.len());
        let (name, rest) = below.split_at(end);
        let name = Name::from(name);
        let address = match self.tool(&name)? {
            None => NOWHERE.to_owned(),
            Some(tool) => {
                let address = tool.address.to_string();
                match rest.strip_prefix('/') {
                    Some(rest) => format!("{}/{rest}", address.trim_end_matches('/')),
                    None => address + rest,
                }
            }
        };
        Ok((name, address))
    }

    fn tool(&self, name: &Name) -> io::Result<Option<Tool>> {
        let key = Key::Boundary(self.boundary, Section::Tool(name.clone()));
        self.rows.get(&key)?.map(Tool::try_from).transpose()
    }

    /// The most that this request can cost, if its tool goes by the price list and that knows.
    /// Otherwise the tool's own worst case counts.
    fn worst(
        &self,
        address: &str,
        tool: Option<&Name>,
        request: &Request,
    ) -> Result<Option<Money>, Halt> {
        // The core looks again, and says why if there is none.
        let Ok(found) = find_tool(self.rows, self.agent, address, tool)? else {
            return Ok(None);
        };
        Ok(match found.tool.price {
            Price::List { name, .. } if name.0 == PRICE_LIST => {
                self.prices.quote(request).most.ok()
            }
            Price::List { .. } | Price::Fixed(_) => None,
        })
    }
}

fn method(name: &str) -> Result<Method, String> {
    Ok(match name {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        "OPTIONS" => Method::Options,
        "DELETE" => Method::Delete,
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "PATCH" => Method::Patch,
        other => return Err(format!("no call can have the method {other:?}")),
    })
}

fn headers(mut headers: Vec<(String, String)>) -> Vec<(String, String)> {
    headers.retain(|(name, _)| is_for_code(name));
    for (name, value) in USUAL {
        if !headers.iter().any(|(other, _)| other == name) {
            headers.push((name.to_owned(), value.to_owned()));
        }
    }
    headers
}
