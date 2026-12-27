//! TLS and HTTP/2, spoken by `curl`.

use std::path::Path;
use std::process::Command;

use colossal_door::Identity;
use serde_json::Value;

use crate::bench::Bench;

/// A new certificate for this machine, which signs itself. It is also in the file `cert.pem`.
pub(crate) fn identity(folder: &Path) -> Identity {
    let made = Command::new("openssl")
        .current_dir(folder)
        .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
        .args(["ec_paramgen_curve:prime256v1", "-nodes", "-days", "2"])
        .args(["-keyout", "key.pem", "-out", "cert.pem"])
        .args(["-subj", "/CN=localhost"])
        .args(["-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1"])
        .args(["-addext", "basicConstraints=critical,CA:FALSE"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&made.stderr);
    assert!(made.status.success(), "{error}");
    let read = |name| std::fs::read_to_string(folder.join(name)).unwrap();
    Identity {
        certificates: read("cert.pem"),
        key: read("key.pem"),
    }
}

/// A door with a certificate of its own, and the file that `curl` knows it by.
fn bench(folder: &Path) -> (Bench, String) {
    let bench = Bench::new(Some(identity(folder)));
    let certificate = folder.join("cert.pem");
    (bench, certificate.to_str().unwrap().to_owned())
}

/// What `curl` printed, or none if it failed.
fn curl(bench: &Bench, certificate: &str, path: &str, more: &[&str]) -> Option<String> {
    let key = format!("Authorization: Bearer {}", bench.key);
    let output = Command::new("curl")
        .args(["--silent", "--max-time", "20", "--cacert", certificate])
        .args(["--header", &key])
        .args(more)
        .arg(format!("https://{}{path}", bench.address))
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    output.status.success().then_some(text)
}

#[test]
fn both_versions_of_http_go_over_tls() {
    let folder = tempfile::tempdir().unwrap();
    let (bench, certificate) = bench(folder.path());
    let curl = |path: &str, more: &[&str]| curl(&bench, &certificate, path, more);
    for (version, number) in [("--http1.1", "1.1"), ("--http2", "2")] {
        let program = format!("/v1/programs/{number}");
        let put = curl(&program, &[version, "-T", &certificate]).unwrap();
        assert!(put.contains("record"), "{put}");
        let ask = [version, "--write-out", "\n%{http_version}"];
        let answer = curl(&program, &ask).unwrap();
        let (json, spoken) = answer.rsplit_once('\n').unwrap();
        assert_eq!(spoken, number);
        let program: Value = serde_json::from_str(json).unwrap();
        assert_eq!(program["name"], number);
        // An answer that isn't there has the same status in both.
        let status = ["--output", "/dev/null", "--write-out", "%{http_code}"];
        let none = curl("/v1/none", &[&[version], &status[..]].concat());
        assert_eq!(none.unwrap(), "404");
    }
}

#[test]
fn an_old_tls_or_none_gets_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let (bench, certificate) = bench(folder.path());
    let old = ["--tls-max", "1.2"];
    assert_eq!(curl(&bench, &certificate, "/v1/me", &old), None);
    assert!(curl(&bench, &certificate, "/v1/me", &[]).is_some());
    let mut plain = bench.client();
    plain.send("GET", "/v1/me", &[], "");
    // At most an alert of TLS, and no word of HTTP.
    let heard = plain.rest().unwrap_or_default();
    assert!(!heard.contains("HTTP"), "{heard}");
}
