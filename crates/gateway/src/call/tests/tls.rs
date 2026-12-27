//! Calls to a provider with a certificate.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Command;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use ureq::tls::{Certificate, RootCerts};

use super::*;

fn openssl(root: &Path, args: &str) {
    let mut command = Command::new("openssl");
    let command = command
        .current_dir(root)
        .args(args.split_ascii_whitespace());
    let output = command.output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "openssl {args}: {error}");
}

/// Makes `ca.pem`, and by it `cert.pem` for `a.test` with its `key.pem`.
fn certify(root: &Path) {
    let authority = "[req]\ndistinguished_name = dn\n[dn]\n[ca]\nbasicConstraints = CA:TRUE\n";
    fs::write(root.join("ca.cnf"), authority).unwrap();
    fs::write(root.join("leaf.cnf"), "subjectAltName = DNS:a.test\n").unwrap();
    for args in [
        "ecparam -name prime256v1 -genkey -noout -out ca.key",
        "req -config ca.cnf -new -x509 -key ca.key -subj /CN=ca -extensions ca -out ca.pem",
        "ecparam -name prime256v1 -genkey -noout -out key.pem",
        "req -config ca.cnf -new -key key.pem -subj /CN=a -out leaf.csr",
        "x509 -req -in leaf.csr -extfile leaf.cnf -CA ca.pem -CAkey ca.key -set_serial 1 -out cert.pem",
    ] {
        openssl(root, args);
    }
}

/// Answers each request with nothing, and tells how many it got.
fn serve(root: &Path) -> (SocketAddr, mpsc::Receiver<()>) {
    let cert = CertificateDer::from_pem_file(root.join("cert.pem")).unwrap();
    let key = PrivateKeyDer::from_pem_file(root.join("key.pem")).unwrap();
    let config = ServerConfig::builder().with_no_client_auth();
    let config = Arc::new(config.with_single_cert(vec![cert], key).unwrap());
    let (heard, requests) = mpsc::channel();
    let address = Provider::raw(move |_, stream| {
        let connection = ServerConnection::new(config.clone()).unwrap();
        let mut stream = BufReader::new(StreamOwned::new(connection, stream));
        let mut line = String::new();
        while stream.read_line(&mut line).is_ok_and(|read| read > 0) {
            // The body, whose end is that of the request.
            if line.ends_with("\r\n\r\n") {
                stream.read_exact(&mut [0; 2]).unwrap();
                heard.send(()).unwrap();
                let answer = response(200, "", "");
                stream.get_mut().write_all(answer.as_bytes()).unwrap();
                line.clear();
            }
        }
    });
    (address, requests)
}

#[test]
fn a_request_goes_only_to_a_server_that_proves_its_name() {
    let root = tempfile::tempdir().unwrap();
    certify(root.path());
    let (address, requests) = serve(root.path());
    let authority = fs::read(root.path().join("ca.pem")).unwrap();
    let authority = Certificate::from_pem(&authority).unwrap();
    let trust = RootCerts::new_with_certs(&[authority]);
    let trust = TlsConfig::builder().root_certs(trust).build();
    let make = |trust: &TlsConfig, name: &str| {
        let names = names(&[&["127.0.0.1"], &["127.0.0.1"]]);
        let caller = Caller::new(names, trust.clone(), ANSWERS);
        let call = call_to(&format!("https://{name}:{}", address.port()), 3);
        [1, 2].map(|_| caller.make(&call, &Stop::default(), |_| ()).0)
    };
    for evidence in make(&trust, "a.test") {
        read_response(evidence);
        requests.try_recv().unwrap();
    }
    assert_eq!(make(&trust, "b.test"), [never_left(), never_left()]);
    let usual = TlsConfig::default();
    assert_eq!(make(&usual, "a.test"), [never_left(), never_left()]);
    assert!(requests.try_recv().is_err());
}
