//! What a request is for, such as `/v1/agents/anna?in=support`.

use std::fmt::{self, Write as _};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Address {
    path: String,
    query: String,
}

impl Address {
    /// The parts after `/v1`. A name can hold anything.
    pub(crate) fn new<const N: usize>(parts: [&str; N]) -> Self {
        let mut path = String::from("/v1");
        for part in parts {
            path.push('/');
            encode(part, &mut path);
        }
        let query = String::new();
        Self { path, query }
    }

    pub(crate) fn with(mut self, name: &str, value: &str) -> Self {
        self.query
            .push(if self.query.is_empty() { '?' } else { '&' });
        self.query.push_str(name);
        self.query.push('=');
        encode(value, &mut self.query);
        self
    }

    /// In this place, or in the boundary in which the key is at home.
    pub(crate) fn inside(self, place: Option<&str>) -> Self {
        match place {
            None => self,
            Some(place) => self.with("in", place),
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { path, query } = self;
        write!(formatter, "{path}{query}")
    }
}

fn encode(text: &str, out: &mut String) {
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte.into());
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_can_hold_what_means_something_in_an_address() {
        let address = Address::new(["agents", "@a/b?c", "why"]);
        assert_eq!(address.to_string(), "/v1/agents/%40a%2Fb%3Fc/why");
        let address = address.inside(Some("a&b/ü")).with("limit", "5");
        let query = "?in=a%26b%2F%C3%BC&limit=5";
        assert_eq!(
            address.to_string(),
            format!("/v1/agents/%40a%2Fb%3Fc/why{query}")
        );
        assert_eq!(Address::new(["me"]).inside(None).to_string(), "/v1/me");
    }
}
