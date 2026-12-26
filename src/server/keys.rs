//! Proves to the other machines who this one is, and knows them again. All of it is TLS 1.3, and
//! there is no way around it. A certificate counts only if it is one of those in the directory of
//! keys, however well it is signed. [`Cluster`](super::Cluster) says what is in there.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::io;
use std::path::Path;
use std::sync::Arc;

use colossal_node::NodeId;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::WebPkiClientVerifier;
use rustls::{
    ClientConfig, ClientConnection, Connection, RootCertStore, ServerConfig, ServerConnection,
};

use super::{Error, Result};

/// What the machines speak, which TLS settles before anything is said. A release that changes it
/// offers the older one too.
const PROTOCOL: &[u8] = b"colossal/1";

pub(super) struct Keys {
    certificates: BTreeMap<NodeId, CertificateDer<'static>>,
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
}

impl Keys {
    /// Reads the keys of machine `id` and the certificates of all.
    pub(super) fn open(directory: &Path, id: NodeId, machines: &BTreeSet<NodeId>) -> Result<Self> {
        let read = |name: &str| certificate(&directory.join(name));
        let mut certificates = BTreeMap::new();
        for &machine in machines {
            certificates.insert(machine, read(&format!("node-{}.pem", machine.0))?);
        }
        let own = certificates
            .get(&id)
            .ok_or(colossal_node::Error::NotMember(id))?;
        let file = directory.join("key.pem");
        let key = PrivateKeyDer::from_pem_file(&file).map_err(|why| bad(&file, why))?;
        let file = directory.join("ca.pem");
        let mut roots = RootCertStore::empty();
        roots
            .add(certificate(&file)?)
            .map_err(|why| bad(&file, why))?;
        let (client, server) = configure(roots, own, &key).map_err(|why| bad(directory, why))?;
        Ok(Self {
            certificates,
            client: Arc::new(client),
            server: Arc::new(server),
        })
    }

    pub(super) fn connect(&self, machine: NodeId) -> io::Result<Connection> {
        let name = format!("node-{}.colossal", machine.0);
        let name = ServerName::try_from(name).map_err(io::Error::other)?;
        let session = ClientConnection::new(self.client.clone(), name);
        Ok(session.map_err(io::Error::other)?.into())
    }

    pub(super) fn accept(&self) -> io::Result<Connection> {
        let session = ServerConnection::new(self.server.clone());
        Ok(session.map_err(io::Error::other)?.into())
    }

    /// The machine at the other end, once the handshake is done, if it is one of ours and speaks as
    /// we do.
    pub(super) fn identify(&self, session: &Connection) -> Option<NodeId> {
        let shown = session.peer_certificates()?.first()?;
        let mut certificates = self.certificates.iter();
        let (machine, _) = certificates.find(|(_, certificate)| *certificate == shown)?;
        (session.alpn_protocol() == Some(PROTOCOL)).then_some(*machine)
    }
}

fn configure(
    roots: RootCertStore,
    own: &CertificateDer<'static>,
    key: &PrivateKeyDer<'static>,
) -> Result<(ClientConfig, ServerConfig), Box<dyn std::error::Error>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let versions = &[&rustls::version::TLS13];
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider.clone())
            .build()?;
    let mut server = ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![own.clone()], key.clone_key())?;
    let mut client = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)?
        .with_root_certificates(roots)
        .with_client_auth_cert(vec![own.clone()], key.clone_key())?;
    // Every connection shows its certificates anew.
    server.send_tls13_tickets = 0;
    client.resumption = rustls::client::Resumption::disabled();
    server.alpn_protocols = vec![PROTOCOL.to_vec()];
    client.alpn_protocols = vec![PROTOCOL.to_vec()];
    Ok((client, server))
}

fn certificate(file: &Path) -> Result<CertificateDer<'static>> {
    CertificateDer::from_pem_file(file).map_err(|why| bad(file, why))
}

fn bad(file: &Path, why: impl Display) -> Error {
    Error::Key {
        file: file.to_owned(),
        why: why.to_string(),
    }
}
