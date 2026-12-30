//! Everything that a test needs to ask over HTTP: a machine with a door, and people with keys.

use std::net::SocketAddr;

use colossal_core::Caller;
use colossal_core::testing::scripts::SECRET;
use colossal_door::Key;
use serde_json::json;

use super::providers::Providers;
use super::script;
use crate::client::Client;
use crate::machines::Machines;
use crate::people::People;

pub(crate) struct Town {
    pub(crate) machines: Machines,
    pub(crate) people: People,
    pub(crate) providers: Providers,
    /// Where the first machine's door is.
    pub(crate) address: SocketAddr,
    /// That of the first person, who has every right.
    pub(crate) key: String,
}

impl Town {
    pub(crate) fn new() -> Self {
        Self::on(Machines::start(1))
    }

    /// The first person is there, and nobody else yet.
    pub(crate) fn on(mut machines: Machines) -> Self {
        let people = People::new(&mut machines, 1);
        Self {
            people,
            address: machines.door(1),
            machines,
            providers: Providers::new(),
            key: format!("{}{SECRET}", Key::start(Caller::FIRST)),
        }
    }

    pub(crate) fn client(&self) -> Client {
        Client::new(self.address, &self.key)
    }

    /// Makes a program and the tools that the agents of tests use.
    pub(crate) fn furnish(&self) {
        self.put_program();
        self.put_tool("claude", &self.providers.model(), "repeat");
        self.put_tool("bookings", &self.providers.bookings(), "once");
    }

    pub(crate) fn put_program(&self) {
        let program = script::program(&self.providers);
        let put = self.client().put("/v1/programs/assistant", &program);
        put.expect(200);
    }

    pub(crate) fn put_tool(&self, name: &str, address: &str, sending: &str) {
        let price = json!({"each": "0.0125"});
        let tool = json!({"address": address, "sending": sending, "price": price});
        let path = format!("/v1/tools/{name}");
        self.client().put(&path, &tool.to_string()).expect(200);
    }

    /// Adds someone, and returns their key.
    pub(crate) fn person(&self, place: &str, name: &str, rights: &[&str]) -> String {
        let body = json!({"name": name, "rights": rights});
        let path = format!("/v1/people?in={place}");
        let added = self.client().post(&path, &body.to_string());
        added.expect(200)["key"].as_str().unwrap().to_owned()
    }
}
