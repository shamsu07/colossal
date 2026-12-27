//! The program of a door. It holds people's connections, turns their requests into asks, and decides
//! nothing.
//!
//! One thread serves everyone, since thousands of people mostly wait. The process has its port, its
//! certificate and its connection to the node from the start, and locks itself down before it lets
//! anyone in. It prints nothing. When the node closes the connection it ends, and with it everything
//! that people wait for: they ask again under the same ids.

use std::io;
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use colossal_lock::{Sandbox, lock_down};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::stdio;
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::runtime::{Builder, LocalOptions};
use tokio::task::spawn_local;

use crate::wire::{self, Identity, Order};

mod connection;
mod exchange;
mod form;
pub(crate) mod limits;
mod node;
mod patient;
mod response;
pub(crate) mod room;
mod routes;
mod speech;
mod stream;
#[cfg(test)]
mod tests;

/// Serves people at the socket at its stdout, for the node at its stdin, until that closes it.
pub fn serve() -> io::Result<()> {
    let most = raise_limits()?;
    lock_down(Sandbox::Door)?;
    let mut node = UnixStream::from(stdio::stdin().try_clone_to_owned()?);
    let listener = TcpListener::from(stdio::stdout().try_clone_to_owned()?);
    let Some(Order::Begin(identity)) = wire::read(&mut node)? else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let tls = identity.as_ref().map(tls).transpose()?;
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build_local(LocalOptions::default())?;
    runtime.block_on(run(node, listener, tls, most))
}

async fn run(
    node: UnixStream,
    listener: TcpListener,
    tls: Option<Arc<ServerConfig>>,
    most: usize,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let (from_node, to_node) = node::split(node)?;
    let (node, unsent) = node::Node::new(room::Room::new(limits::ROOM));
    spawn_local(node::speak(unsent, to_node));
    let connections = connection::Connections::new(most);
    spawn_local(connections.accept(listener, tls, node.clone()));
    node.ready();
    node::listen(node, from_node).await
}

/// As many connections as the system lets this process have, up to our own limit.
fn raise_limits() -> io::Result<usize> {
    let files = getrlimit(Resource::Nofile);
    let wanted = limits::CONNECTIONS as u64 + limits::OTHER_FILES;
    let most = files.maximum.map_or(wanted, |most| most.min(wanted));
    if files.current.is_some_and(|current| current < most) {
        let files = Rlimit {
            current: Some(most),
            ..files
        };
        setrlimit(Resource::Nofile, files)?;
    }
    let none = Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    setrlimit(Resource::Core, none)?;
    // Else others of the same user could read keys from its memory, and a system that hands core
    // dumps to a program does so whatever the limit is.
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    let connections = most.saturating_sub(limits::OTHER_FILES).max(1);
    usize::try_from(connections).map_err(io::Error::other)
}

fn tls(identity: &Identity) -> io::Result<Arc<ServerConfig>> {
    let certificates = CertificateDer::pem_slice_iter(identity.certificates.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let key = PrivateKeyDer::from_pem_slice(identity.key.as_bytes()).map_err(io::Error::other)?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .and_then(|config| {
            config
                .with_no_client_auth()
                .with_single_cert(certificates, key)
        })
        .map_err(io::Error::other)?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}
