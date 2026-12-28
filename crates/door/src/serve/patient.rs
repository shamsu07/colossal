//! An answer that is written for as long as someone takes it. Each part of it that goes out is noticed,
//! since over HTTP/2 people say themselves how much of an answer may come, and none may come while
//! everything else on the connection does.

use std::convert::Infallible;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, ready};

use hyper::body::{self, Buf, Bytes, Frame, SizeHint};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::connection::Connection;
use super::limits;
use super::response::Body;

pub(super) struct Patient {
    body: Body,
    taken: mpsc::Sender<()>,
}

/// Bytes on their way out.
pub(super) struct Part {
    bytes: Bytes,
    /// Hears when some of them have gone. It has room for one word, which says as much as many.
    taken: mpsc::Sender<()>,
}

impl Patient {
    /// Ends the connection if nothing of this body is taken for too long. One that never ends has to say
    /// something more often than that.
    pub(super) fn new(body: Body, connection: Rc<Connection>) -> Self {
        let (taken, mut hears) = mpsc::channel(1);
        tokio::task::spawn_local(async move {
            loop {
                match timeout(limits::WRITE, hears.recv()).await {
                    Ok(Some(())) => {}
                    Ok(None) => return,
                    Err(_) => return connection.end(),
                }
            }
        });
        Self { body, taken }
    }
}

impl body::Body for Patient {
    type Data = Part;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Part>, Infallible>>> {
        let next = ready!(Pin::new(&mut self.body).poll_frame(context));
        let part = |bytes| Part {
            bytes,
            taken: self.taken.clone(),
        };
        Poll::Ready(next.map(|frame| frame.map(|frame| frame.map_data(part))))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Buf for Part {
    fn remaining(&self) -> usize {
        self.bytes.remaining()
    }

    fn chunk(&self) -> &[u8] {
        self.bytes.chunk()
    }

    fn advance(&mut self, count: usize) {
        self.bytes.advance(count);
        let _ = self.taken.try_send(());
    }
}
