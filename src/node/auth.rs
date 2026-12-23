//! Mutual TLS for the TCP boundary. A CA validates certificates and a local allowlist
//! binds each leaf to one role. Only the transport selects the principal of a request.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fs, io};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};
use sha2::{Digest, Sha256};

use super::{Node, Request};
use crate::{AgentId, Error, RequestId, Result, TenantId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Principal {
    Peer(u64),
    Client(u64, TenantId),
    /// Settles the calls of a tenant's agents, and does nothing else.
    Operator(u64, TenantId),
}

impl Principal {
    /// Check both endpoints of a grant. Otherwise a tenant could grant itself a
    /// capability to deliver mail to another tenant.
    pub(super) fn authorize(self, node: &mut Node, request: &mut Request) -> bool {
        match self {
            Self::Peer(id) => {
                id != node.id
                    && match request {
                        Request::Raft(_, message) => message.from == id,
                        Request::Mail(_) | Request::Answered { .. } => true,
                        Request::Grant { .. }
                        | Request::GrantOnce { .. }
                        | Request::Send { .. }
                        | Request::State(_)
                        | Request::Preview { .. }
                        | Request::Calls { .. }
                        | Request::Settle { .. } => false,
                    }
            }
            Self::Client(id, tenant) => {
                let mut owns = |agent: AgentId| node.runtime(agent).tenant(agent) == Some(tenant);
                let allowed = match request {
                    Request::Raft(..)
                    | Request::Mail(_)
                    | Request::Answered { .. }
                    | Request::Calls { .. }
                    | Request::Settle { .. } => false,
                    Request::State(agent)
                    | Request::Send { agent, .. }
                    | Request::Preview { agent, .. } => owns(*agent),
                    Request::Grant { holder, target }
                    | Request::GrantOnce { holder, target, .. } => owns(*holder) && owns(*target),
                };
                if allowed
                    && let Request::Send { request, .. } | Request::GrantOnce { request, .. } =
                        request
                {
                    *request = scoped(id, tenant, *request);
                }
                allowed
            }
            Self::Operator(id, tenant) => match request {
                Request::Calls { tenant: only, .. } => {
                    *only = Some(tenant);
                    true
                }
                Request::Settle { agent, by, .. } => {
                    *by = Some(id);
                    node.runtime(*agent).tenant(*agent) == Some(tenant)
                }
                Request::Raft(..)
                | Request::Mail(_)
                | Request::Answered { .. }
                | Request::Grant { .. }
                | Request::GrantOnce { .. }
                | Request::Send { .. }
                | Request::State(_)
                | Request::Preview { .. } => false,
            },
        }
    }
}

/// Pin retries to a stable principal number so rotating its certificate preserves deduplication.
fn scoped(id: u64, tenant: TenantId, request: RequestId) -> RequestId {
    let mut hash = Sha256::new();
    hash.update(b"colossal.client-request.v1");
    hash.update(id.to_le_bytes());
    hash.update(tenant.0.to_le_bytes());
    hash.update(request.0.to_le_bytes());
    let bytes = hash.finalize();
    RequestId(u128::from_le_bytes(
        *bytes.first_chunk().expect("SHA-256 has 32 bytes"),
    ))
}

pub(super) fn require_loopback(nodes: &BTreeMap<u64, SocketAddr>) -> Result<()> {
    if nodes.values().all(|address| address.ip().is_loopback()) {
        Ok(())
    } else {
        Err(Error::Refused(
            "external addresses require mutual TLS".into(),
        ))
    }
}

#[derive(Debug)]
pub(super) struct Tls {
    identities: BTreeMap<[u8; 32], Principal>,
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
}

impl Tls {
    pub(super) fn open(
        dir: &Path,
        nodes: &BTreeMap<u64, SocketAddr>,
        local_node: Option<u64>,
    ) -> Result<Self> {
        let cert = certificate(&dir.join("cert.pem"))?;
        let key = PrivateKeyDer::from_pem_file(dir.join("key.pem")).map_err(invalid)?;
        let identities = load_identities(dir, nodes)?;
        let local = identities.get(&fingerprint(&cert)).copied();
        match (local_node, local) {
            (Some(id), Some(Principal::Peer(peer))) if id == peer => {}
            (None, Some(Principal::Client(..) | Principal::Operator(..))) => {}
            _ => {
                return Err(Error::Refused(
                    "TLS identity does not match local role".into(),
                ));
            }
        }

        let mut roots = RootCertStore::empty();
        roots
            .add(certificate(&dir.join("ca.pem"))?)
            .map_err(invalid)?;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let versions = &[&rustls::version::TLS13];
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider.clone())
                .build()
                .map_err(invalid)?;
        let mut server = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(versions)
            .map_err(invalid)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![cert.clone()], key.clone_key())
            .map_err(invalid)?;
        server.send_tls13_tickets = 0;
        let mut client = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .map_err(invalid)?
            .with_root_certificates(roots)
            .with_client_auth_cert(vec![cert], key)
            .map_err(invalid)?;
        client.resumption = rustls::client::Resumption::disabled();
        Ok(Self {
            identities,
            client: Arc::new(client),
            server: Arc::new(server),
        })
    }

    pub(super) fn accept(&self) -> io::Result<ServerConnection> {
        ServerConnection::new(self.server.clone()).map_err(invalid)
    }

    pub(super) fn connect(&self, peer: u64) -> io::Result<ClientConnection> {
        let name = ServerName::try_from(format!("node-{peer}.colossal")).map_err(invalid)?;
        ClientConnection::new(self.client.clone(), name).map_err(invalid)
    }

    pub(super) fn identify(&self, chain: Option<&[CertificateDer<'_>]>) -> Option<Principal> {
        self.identities.get(&fingerprint(chain?.first()?)).copied()
    }
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid TLS configuration: {error}"),
    )
}

fn certificate(path: &Path) -> io::Result<CertificateDer<'static>> {
    CertificateDer::from_pem_file(path).map_err(invalid)
}

fn fingerprint(cert: &CertificateDer<'_>) -> [u8; 32] {
    Sha256::digest(cert.as_ref()).into()
}

fn load_identities(
    dir: &Path,
    nodes: &BTreeMap<u64, SocketAddr>,
) -> Result<BTreeMap<[u8; 32], Principal>> {
    let mut identities = BTreeMap::new();
    let mut peers = BTreeSet::new();
    let mut clients = BTreeSet::new();
    for (index, line) in fs::read_to_string(dir.join("identities"))?
        .lines()
        .enumerate()
    {
        let bad = || {
            Error::Refused(format!(
                "invalid or duplicate TLS identity on line {}",
                index + 1
            ))
        };
        let number = |s: &str| s.parse::<u64>().map_err(|_| bad());
        let fields: Vec<_> = line.split_whitespace().collect();
        let (principal, file) = match fields.as_slice() {
            [] => continue,
            ["node", id, file] => {
                let id = number(id)?;
                if !nodes.contains_key(&id) || !peers.insert(id) {
                    return Err(bad());
                }
                (Principal::Peer(id), file)
            }
            [role @ ("client" | "operator"), id, tenant, file] => {
                let id = number(id)?;
                if !clients.insert(id) {
                    return Err(bad());
                }
                let tenant = TenantId(number(tenant)?);
                let principal = match *role {
                    "operator" => Principal::Operator(id, tenant),
                    _ => Principal::Client(id, tenant),
                };
                (principal, file)
            }
            _ => return Err(bad()),
        };
        if Path::new(file).file_name() != Some(std::ffi::OsStr::new(file)) {
            return Err(bad());
        }
        let cert = certificate(&dir.join(file))?;
        if identities.insert(fingerprint(&cert), principal).is_some() {
            return Err(bad());
        }
    }
    if peers.len() != nodes.len() {
        return Err(Error::Refused("missing TLS node identity".into()));
    }
    Ok(identities)
}

/// One side of a nonblocking TLS connection. Keep queued Raft data outside rustls
/// until both the handshake and the exact destination pin have passed.
pub(super) struct Channel {
    tls: Rc<Tls>,
    session: rustls::Connection,
    expected: Option<u64>,
    opened: Instant,
    principal: Option<Principal>,
    /// Whether the last read was short, so that the socket is probably empty. Polling tells when it
    /// isn't.
    drained: bool,
}

impl Channel {
    pub(super) fn new(tls: &Rc<Tls>, expected: Option<u64>) -> io::Result<Self> {
        let session = match expected {
            Some(id) => rustls::Connection::Client(tls.connect(id)?),
            None => rustls::Connection::Server(tls.accept()?),
        };
        Ok(Self {
            tls: tls.clone(),
            session,
            expected,
            opened: Instant::now(),
            principal: None,
            drained: false,
        })
    }

    pub(super) fn principal(&self) -> Option<Principal> {
        self.principal
    }

    pub(super) fn wants_write(&self, pending: bool) -> bool {
        self.session.wants_write() || (pending && self.principal.is_some())
    }

    pub(super) fn read(
        &mut self,
        stream: &mut TcpStream,
        buffer: &mut [u8],
        budget: &mut usize,
    ) -> io::Result<usize> {
        if self.principal.is_none() && self.opened.elapsed() >= Duration::from_secs(5) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        loop {
            if self.principal.is_some() {
                match self.session.reader().read(buffer) {
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                    result => return result,
                }
            }
            if *budget == 0 || std::mem::take(&mut self.drained) {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let bytes = self.session.read_tls(&mut stream.take(*budget as u64))?;
            if bytes == 0 {
                return Ok(0);
            }
            *budget -= bytes;
            // What rustls usually asks for.
            self.drained = bytes < 4 << 10;
            self.session
                .process_new_packets()
                .map_err(io::Error::other)?;
            if !self.session.is_handshaking() && self.principal.is_none() {
                let found = self.tls.identify(self.session.peer_certificates());
                if found.is_none()
                    || self
                        .expected
                        .is_some_and(|id| found != Some(Principal::Peer(id)))
                {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                self.principal = found;
            }
        }
    }

    pub(super) fn write(&mut self, stream: &mut TcpStream, bytes: &[u8]) -> io::Result<usize> {
        while self.session.wants_write() {
            if self.session.write_tls(stream)? == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        if bytes.is_empty() || self.principal.is_none() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.session.writer().write(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cluster, Message, Partition};

    #[test]
    fn only_the_pinned_peer_can_send_its_raft_messages() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster {
            depth: 0,
            nodes: (1..=3)
                .map(|id| (id, "127.0.0.1:0".parse().unwrap()))
                .collect(),
        };
        let mut node = Node::open(dir.path(), 1, cluster).unwrap();
        let message = Message {
            from: 2,
            to: 1,
            ..Message::default()
        };
        let mut raft = Request::Raft(Partition::ALL, Box::new(message));
        assert!(!Request::client_frame(&raft.encode()));
        assert!(Principal::Peer(2).authorize(&mut node, &mut raft));
        assert!(!Principal::Peer(3).authorize(&mut node, &mut raft));
        assert!(!Principal::Client(2, TenantId(1)).authorize(&mut node, &mut raft));
        assert!(!Principal::Peer(2).authorize(&mut node, &mut Request::State(AgentId(1))));
    }
}
