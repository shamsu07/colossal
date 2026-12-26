//! Everything that a test needs to ask over HTTP: a world, a desk, a door, and people with keys.

use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;

use colossal_core::testing::scripts::begin;
use colossal_core::{Caller, Command, Digest, HashKey, Limits, Request, Sending};
use colossal_door::{Identity, Key, RequestName, view};
use colossal_node::{Answer, Submission};

use crate::client::{Client, Reply};
use crate::desk::{self, Desk, Machines, Setup, clock};
use crate::script;
use crate::world::{PATIENCE, World};

pub(crate) struct Town {
    pub(crate) world: World,
    pub(crate) desk: Desk,
    pub(crate) post: desk::Post,
    pub(crate) address: SocketAddr,
    /// That of the first person, who has every right.
    pub(crate) key: String,
}

/// The first person's secret.
const SECRET: [u8; 64] = [b'5'; 64];

impl Town {
    pub(crate) fn new() -> Self {
        Self::with_identity(None)
    }

    pub(crate) fn with_identity(identity: Option<Identity>) -> Self {
        let (post, inbox) = desk::post();
        let world = World::start(post.clone());
        start(&world);
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        let setup = Setup {
            program: Path::new(env!("CARGO_BIN_EXE_door")).to_owned(),
            socket,
            identity,
        };
        let desk = Desk::start((post.clone(), inbox), world.handle(), machines(), setup);
        let secret = std::str::from_utf8(&SECRET).unwrap();
        Self {
            world,
            desk,
            post,
            address,
            key: format!("{}{secret}", Key::start(Caller::FIRST)),
        }
    }

    pub(crate) fn client(&self) -> Client {
        Client::new(self.address, &self.key)
    }

    /// Makes a program and the tools that the agents of tests use.
    pub(crate) fn furnish(&self) {
        let mut client = self.client();
        client
            .put("/v1/programs/assistant", "let it run")
            .expect(200);
        for (name, address, sending) in [
            ("claude", script::MODEL, Sending::Repeat),
            ("bookings", script::BOOKING, Sending::Once),
        ] {
            let tool = view::Tool::from(script::tool(address, sending));
            let tool = serde_json::to_string(&tool).unwrap();
            client.put(&format!("/v1/tools/{name}"), &tool).expect(200);
        }
    }

    /// Adds someone, and returns their key.
    pub(crate) fn person(&self, place: &str, name: &str, rights: &[&str]) -> String {
        let body = serde_json::json!({"name": name, "rights": rights});
        let path = format!("/v1/people?in={place}");
        let added: Reply = self.client().post(&path, &body.to_string());
        added.expect(200)["key"].as_str().unwrap().to_owned()
    }
}

/// Makes the outermost boundary and its first person.
fn start(world: &World) {
    let Command::Begin { name, .. } = begin() else {
        unreachable!("it begins");
    };
    let command = Command::Begin {
        hash_key: HashKey([7; 32]),
        limits: Limits::NONE,
        name,
        key: Digest::of(&SECRET),
    };
    let request = Request {
        caller: Caller::FIRST,
        id: RequestName::new(clock(), 0).id(),
        digest: Digest([0; 32]),
    };
    let (done, is_done) = std::sync::mpsc::channel();
    let submission = Submission { request, command };
    world.handle().submit(submission, move |answer| {
        done.send(answer).unwrap();
    });
    let answer = is_done.recv_timeout(PATIENCE).unwrap();
    assert!(matches!(answer, Answer::Done(_)), "{answer:?}");
}

fn machines() -> Machines {
    let machine = |machine, role| view::Machine {
        machine,
        address: format!("10.0.0.{machine}:7400"),
        role,
        here: machine == 1,
    };
    let cluster = move || view::Cluster {
        machines: vec![
            machine(1, view::Role::Leads),
            machine(2, view::Role::Follows),
            machine(3, view::Role::Away),
        ],
    };
    let metrics = || view::Metrics {
        partitions_answering: Some(1.0),
        save_seconds: Some(0.0021),
        ..view::Metrics::default()
    };
    // Programs of tests are any text but this.
    let compile = |text: &[u8]| {
        if text.starts_with(b"syntax error") {
            return Err("SyntaxError: line 1".to_owned());
        }
        Ok(Digest::of(text))
    };
    Machines {
        cluster: Arc::new(cluster),
        metrics: Arc::new(metrics),
        compile: Arc::new(compile),
    }
}
