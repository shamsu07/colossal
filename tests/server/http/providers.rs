//! The providers of all of a test's tools. They do what it tells them. Those in `tests/commands` use
//! this file too.

use std::io::Write as _;
use std::net::TcpStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use colossal_gateway::testing::{Provider, Then, response};
use serde_json::json;

/// For a call that is sure to come.
const PATIENCE: Duration = Duration::from_secs(30);

pub(crate) struct Providers {
    provider: Provider,
    calls: Receiver<Call>,
}

/// A request that waits for its answer. If it is dropped before that, the connection ends, and nobody
/// knows what became of it.
pub(crate) struct Call {
    stream: TcpStream,
    /// Whether some of the answer was said.
    is_begun: bool,
    _done: Sender<()>,
}

impl Providers {
    pub(crate) fn new() -> Self {
        let (sender, calls) = channel();
        let provider = Provider::new(move |_, stream| {
            let (done, is_done) = channel();
            let call = Call {
                stream: stream.try_clone().unwrap(),
                is_begun: false,
                _done: done,
            };
            // The test may be over.
            if sender.send(call).is_ok() {
                let _ = is_done.recv();
            }
            Then::Close
        });
        Self { provider, calls }
    }

    /// Where the model is.
    pub(crate) fn model(&self) -> String {
        format!("http://{}/model/messages", self.provider.address)
    }

    /// Where tables are booked, for a tool.
    pub(crate) fn bookings(&self) -> String {
        format!("http://{}/v1/", self.provider.address)
    }

    /// The next call that comes.
    pub(crate) fn next_call(&self) -> Call {
        self.call_within(PATIENCE).expect("a call goes out")
    }

    pub(crate) fn call_within(&self, time: Duration) -> Option<Call> {
        self.calls.recv_timeout(time).ok()
    }
}

/// Whoever called may be gone.
impl Call {
    /// Says a part of the answer, as a model does.
    pub(crate) fn say(&mut self, text: &str) {
        let delta = json!({"type": "content_block_delta", "delta": {"text": text}});
        self.write(&format!("event: content_block_delta\ndata: {delta}\n\n"));
    }

    /// Ends the answer with this, which the agent then replies.
    pub(crate) fn answer(mut self, text: &str) {
        if self.is_begun {
            // A comment, which people who listen don't hear.
            self.write(&format!(": reply {text}"));
            let _ = self.stream.write_all(b"0\r\n\r\n");
        } else {
            let answer = response(200, "", text);
            let _ = self.stream.write_all(answer.as_bytes());
        }
    }

    fn write(&mut self, part: &str) {
        if !self.is_begun {
            let head = b"HTTP/1.1 200 x\r\ntransfer-encoding: chunked\r\n\r\n";
            let _ = self.stream.write_all(head);
            self.is_begun = true;
        }
        let chunk = format!("{:x}\r\n{part}\r\n", part.len());
        let _ = self.stream.write_all(chunk.as_bytes());
    }
}
