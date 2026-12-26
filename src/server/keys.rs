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

#[cfg(test)]
mod tests {
    use super::super::testing::{certify, keys_of};
    use super::*;

    /// The keys of machine `id`, as if these were all machines.
    fn keys(root: &Path, id: u16, machines: impl IntoIterator<Item = u16>) -> Keys {
        let machines = machines.into_iter().map(NodeId).collect();
        Keys::open(&keys_of(root, id), NodeId(id), &machines).unwrap()
    }

    /// Lets both ends say all that they have to say before they trust each other.
    fn meet(client: &mut Connection, server: &mut Connection) -> Result<(), rustls::Error> {
        while client.wants_write() || server.wants_write() {
            pass(client, server)?;
            pass(server, client)?;
        }
        Ok(())
    }

    fn pass(from: &mut Connection, to: &mut Connection) -> Result<(), rustls::Error> {
        let mut bytes = Vec::new();
        while from.wants_write() {
            from.write_tls(&mut bytes).unwrap();
        }
        let mut rest = bytes.as_slice();
        while !rest.is_empty() {
            to.read_tls(&mut rest).unwrap();
            to.process_new_packets()?;
        }
        Ok(())
    }

    #[test]
    fn two_machines_of_a_cluster_know_each_other() {
        let root = tempfile::tempdir().unwrap();
        certify(root.path(), 2);
        let [one, two] = [1, 2].map(|id| keys(root.path(), id, 1..=2));
        let mut client = one.connect(NodeId(2)).unwrap();
        let mut server = two.accept().unwrap();
        meet(&mut client, &mut server).unwrap();
        assert_eq!(one.identify(&client), Some(NodeId(2)));
        assert_eq!(two.identify(&server), Some(NodeId(1)));
    }

    #[test]
    fn whoever_has_only_a_good_signature_is_nobody() {
        let root = tempfile::tempdir().unwrap();
        certify(root.path(), 3);
        let (one, stranger) = (keys(root.path(), 1, 1..=2), keys(root.path(), 3, 1..=3));
        let mut client = stranger.connect(NodeId(1)).unwrap();
        let mut server = one.accept().unwrap();
        meet(&mut client, &mut server).unwrap();
        assert_eq!(one.identify(&server), None);
    }

    #[test]
    fn a_machine_in_the_place_of_another_is_turned_away() {
        let root = tempfile::tempdir().unwrap();
        certify(root.path(), 3);
        let [one, three] = [1, 3].map(|id| keys(root.path(), id, 1..=3));
        let mut client = one.connect(NodeId(2)).unwrap();
        let mut server = three.accept().unwrap();
        let error = meet(&mut client, &mut server).unwrap_err();
        assert!(matches!(error, rustls::Error::InvalidCertificate(_)));
    }

    #[test]
    fn whoever_speaks_only_another_protocol_is_turned_away() {
        let root = tempfile::tempdir().unwrap();
        certify(root.path(), 2);
        let [one, mut two] = [1, 2].map(|id| keys(root.path(), id, 1..=2));
        let speak = |two: &mut Keys, protocols: &[&[u8]]| {
            let client = Arc::get_mut(&mut two.client).unwrap();
            client.alpn_protocols = protocols.iter().map(|it| it.to_vec()).collect();
            let mut client = two.connect(NodeId(1)).unwrap();
            let mut server = one.accept().unwrap();
            meet(&mut client, &mut server).map(|()| one.identify(&server))
        };
        let refused = rustls::Error::NoApplicationProtocol;
        assert_eq!(speak(&mut two, &[b"colossal/2"]), Err(refused));
        let both: &[&[u8]] = &[b"colossal/2", PROTOCOL];
        assert_eq!(speak(&mut two, both), Ok(Some(NodeId(2))));
        assert_eq!(speak(&mut two, &[]), Ok(None));
    }
}
