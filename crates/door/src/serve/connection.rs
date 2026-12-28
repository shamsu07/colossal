//! The connections of people: letting them in, and ending the idle ones when there are too many.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::convert::Infallible;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use hyper::server::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer, tokio::TokioLocalExecutor};
use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsAcceptor;

use super::exchange;
use super::limits;
use super::node::Node;
use super::patient::Patient;

/// Those that are open, by numbers of their own.
pub(super) struct Connections {
    most: usize,
    last: Cell<u64>,
    open: RefCell<HashMap<u64, Rc<Connection>>>,
}

pub(super) struct Connection {
    /// Requests that the node has.
    requests: Cell<u32>,
    /// Since when there are none.
    idle: Cell<Instant>,
    end: Notify,
}

/// A request that the node has. The connection doesn't end for another one meanwhile.
pub(super) struct Busy(Rc<Connection>);

/// Which version of HTTP a client chose.
#[derive(Clone, Copy)]
enum Version {
    One,
    Two,
}

impl Connections {
    pub(super) fn new(most: usize) -> Rc<Self> {
        Rc::new(Self {
            most,
            last: Cell::new(0),
            open: RefCell::default(),
        })
    }

    /// Lets people in for as long as the process lives.
    pub(super) async fn accept(
        self: Rc<Self>,
        listener: TcpListener,
        tls: Option<Arc<ServerConfig>>,
        node: Rc<Node>,
    ) {
        let tls = tls.map(TlsAcceptor::from);
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                // The system has too little of something, or whoever came is gone again.
                sleep(Duration::from_millis(10)).await;
                continue;
            };
            // Else the last part of an answer waits for the client to have the one before.
            let _ = stream.set_nodelay(true);
            // What waits in buffers below HTTP counts as taken there, so only the system sees that it isn't.
            #[cfg(target_os = "linux")]
            let _ = rustix::net::sockopt::set_tcp_user_timeout(&stream, limits::WRITE_MILLIS);
            let Some(connection) = self.admit() else {
                continue;
            };
            let (here, tls, node) = (self.clone(), tls.clone(), node.clone());
            tokio::task::spawn_local(async move {
                let number = connection.0;
                let served = serve(stream, tls, node, connection.1.clone());
                connection.1.last(served).await;
                here.open.borrow_mut().remove(&number);
            });
        }
    }

    /// Makes room for one more. None if all others have a request under way.
    fn admit(&self) -> Option<(u64, Rc<Connection>)> {
        let mut open = self.open.borrow_mut();
        if open.len() >= self.most {
            let idle = open.iter().filter(|(_, other)| other.requests.get() == 0);
            let (number, _) = idle.min_by_key(|(_, other)| other.idle.get())?;
            let number = *number;
            if let Some(connection) = open.remove(&number) {
                connection.end();
            }
        }
        let number = self.last.get() + 1;
        self.last.set(number);
        let connection = Rc::new(Connection {
            requests: Cell::new(0),
            idle: Cell::new(Instant::now()),
            end: Notify::new(),
        });
        open.insert(number, connection.clone());
        Some((number, connection))
    }
}

impl Connection {
    pub(super) fn begin(self: &Rc<Self>) -> Busy {
        self.requests.set(self.requests.get() + 1);
        Busy(self.clone())
    }

    pub(super) fn end(&self) {
        self.end.notify_one();
    }

    /// Serves until that is done, or until the connection has to end.
    async fn last(&self, served: impl Future<Output = ()>) {
        tokio::select! {
            () = served => {}
            () = self.end.notified() => {}
        }
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.requests.set(self.0.requests.get() - 1);
        self.0.idle.set(Instant::now());
    }
}

async fn serve(
    stream: TcpStream,
    tls: Option<TlsAcceptor>,
    node: Rc<Node>,
    connection: Rc<Connection>,
) {
    let Some(tls) = tls else {
        return speak(stream, Version::One, node, connection).await;
    };
    if let Ok(Ok(stream)) = timeout(limits::HANDSHAKE, tls.accept(stream)).await {
        let version = match stream.get_ref().1.alpn_protocol() {
            Some(b"h2") => Version::Two,
            _ => Version::One,
        };
        speak(stream, version, node, connection).await;
    }
}

async fn speak(
    stream: impl AsyncRead + AsyncWrite + Unpin + 'static,
    version: Version,
    node: Rc<Node>,
    connection: Rc<Connection>,
) {
    let service = service_fn(move |request| {
        let connection = connection.clone();
        let answer = exchange::answer(node.clone(), connection.clone(), request);
        async { Ok::<_, Infallible>(answer.await.map(|body| Patient::new(body, connection))) }
    });
    let stream = TokioIo::new(stream);
    // Whoever breaks a connection knows it, so its error is nobody's business.
    match version {
        Version::One => {
            let served = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(limits::HEAD)
                .max_headers(limits::HEADERS)
                .max_buf_size(limits::HEAD_BYTES as usize)
                .serve_connection(stream, service);
            let _ = served.await;
        }
        Version::Two => {
            let served = http2::Builder::new(TokioLocalExecutor::new())
                .timer(TokioTimer::new())
                .max_concurrent_streams(limits::STREAMS)
                .max_header_list_size(limits::HEAD_BYTES)
                .initial_stream_window_size(limits::WINDOW)
                .initial_connection_window_size(limits::WINDOW)
                .max_send_buf_size(limits::WINDOW as usize)
                .keep_alive_interval(limits::PING)
                .serve_connection(stream, service);
            let _ = served.await;
        }
    }
}

#[cfg(test)]
mod tests;
