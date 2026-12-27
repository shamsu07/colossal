//! What the machines of a new cluster prove to each other, and to the programs of people, that they
//! belong to it.
//!
//! One authority signs all of it and is forgotten right away, since nothing is ever added to a
//! cluster. The certificates have no end that anyone will see: nobody replaces them, and one that ran
//! out would stop the cluster. The machines know each other's anyway and take no others.

use std::collections::BTreeSet;

use rcgen::{
    BasicConstraints, CertificateParams, DnType, Error, ExtendedKeyUsagePurpose as For, IsCa,
    Issuer, KeyPair, KeyUsagePurpose,
};

pub(super) struct Certificates {
    /// That of the authority.
    pub(super) authority: String,
    /// For each machine, in their order.
    pub(super) machines: Vec<Machine>,
}

/// All of it in PEM.
pub(super) struct Machine {
    /// For the other machines.
    pub(super) peer: Pair,
    /// For people's programs.
    pub(super) door: Pair,
}

pub(super) struct Pair {
    pub(super) certificate: String,
    pub(super) key: String,
}

impl Certificates {
    /// For machines at these hosts, which are names or addresses.
    pub(super) fn make(hosts: &[&str]) -> Result<Self, Error> {
        let mut authority = CertificateParams::default();
        authority
            .distinguished_name
            .push(DnType::CommonName, "Colossal");
        authority.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        authority.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let key = KeyPair::generate()?;
        let certificate = authority.self_signed(&key)?;
        let issuer = Issuer::new(authority, key);
        let machines = (1..).zip(hosts).map(|(number, host)| {
            let peer = format!("node-{number}.colossal");
            // A command on the machine itself may say it like this.
            let door = BTreeSet::from([*host, "localhost", "127.0.0.1"]);
            let door = door.into_iter().map(str::to_owned);
            Ok(Machine {
                peer: sign(&issuer, vec![peer], &[For::ServerAuth, For::ClientAuth])?,
                door: sign(&issuer, door.collect(), &[For::ServerAuth])?,
            })
        });
        Ok(Self {
            authority: certificate.pem(),
            machines: machines.collect::<Result<_, Error>>()?,
        })
    }
}

fn sign(issuer: &Issuer<'_, KeyPair>, names: Vec<String>, uses: &[For]) -> Result<Pair, Error> {
    let mut certificate = CertificateParams::new(names)?;
    certificate.is_ca = IsCa::ExplicitNoCa;
    certificate.extended_key_usages = uses.to_vec();
    let key = KeyPair::generate()?;
    Ok(Pair {
        certificate: certificate.signed_by(&key, issuer)?.pem(),
        key: key.serialize_pem(),
    })
}
