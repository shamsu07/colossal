//! Generate a private test CA and short-lived certificates under the test directory.
//! The three nodes run as real processes on loopback and require mutual TLS.

use std::fs;
use std::path::Path;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use colossal::{AgentId, CallId, Client, Cluster, Error, Gateways, Node, RequestId, Response};

use super::processes::{localhost_cluster, node_list};
use super::{COLOSSAL, WORKER, tally};

const IDENTITIES: &str = "node 1 node-1.pem
node 2 node-2.pem
node 3 node-3.pem
client 10 1 first.pem
client 11 1 second.pem
client 13 2 other.pem
operator 20 1 operator.pem
";

fn openssl(root: &Path, args: &str) {
    let output = Command::new("openssl")
        .current_dir(root)
        .env("OPENSSL_CONF", root.join("test.cnf"))
        .env("HOME", root)
        .env("RANDFILE", root.join("rand"))
        .args(args.split_ascii_whitespace())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "openssl {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
pub(super) fn certificates(root: &Path) {
    fs::write(
        root.join("test.cnf"),
        "[req]
distinguished_name = dn
[dn]
[ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign
",
    )
    .unwrap();
    openssl(root, "ecparam -name prime256v1 -genkey -noout -out ca.key");
    openssl(
        root,
        "req -new -x509 -key ca.key -subj /CN=Test -extensions ca -days 1 -out ca.pem",
    );
    let names = [
        "node-1", "node-2", "node-3", "first", "second", "other", "operator", "unlisted",
    ];
    for (serial, name) in (1..).zip(names) {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("identities"), IDENTITIES).unwrap();
        fs::write(
            root.join("leaf.cnf"),
            format!(
                "basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = serverAuth,clientAuth
subjectAltName = DNS:{name}.colossal
"
            ),
        )
        .unwrap();
        openssl(
            root,
            &format!("ecparam -name prime256v1 -genkey -noout -out {name}/key.pem"),
        );
        openssl(
            root,
            &format!("req -new -key {name}/key.pem -subj /CN={name} -out test.csr"),
        );
        openssl(
            root,
            &format!(
                "x509 -req -in test.csr -extfile leaf.cnf -CA ca.pem -CAkey ca.key \
            -set_serial {serial} -days 1 -sha256 -out {name}/cert.pem"
            ),
        );
    }
    for name in names {
        let dir = root.join(name);
        fs::copy(root.join("ca.pem"), dir.join("ca.pem")).unwrap();
        for peer in names {
            fs::copy(
                root.join(peer).join("cert.pem"),
                dir.join(format!("{peer}.pem")),
            )
            .unwrap();
        }
    }
}

struct Processes(Vec<Child>);

impl Drop for Processes {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start(root: &Path) -> (Cluster, Processes) {
    let (cluster, sockets) = localhost_cluster(0);
    let addresses = node_list(&cluster);
    let wasm = root.join("tally.wasm");
    fs::write(&wasm, tally()).unwrap();
    let mut children = Processes(Vec::new());
    for (id, socket) in (1..).zip(sockets) {
        drop(socket);
        let node = Command::new(COLOSSAL)
            .arg("node")
            .arg(root.join(format!("data-{id}")))
            .args([&id.to_string(), "0", &addresses, "--tls"])
            .arg(root.join(format!("node-{id}")))
            .arg(format!("1:1:{}", wasm.display()))
            .arg(format!("2:2:{}", wasm.display()))
            .spawn()
            .unwrap();
        children.0.push(node);
    }
    (cluster, children)
}

#[test]
fn only_loopback_can_use_the_unauthenticated_transport() {
    let dir = tempfile::tempdir().unwrap();
    let cluster = Cluster {
        depth: 0,
        nodes: [
            (1, "127.0.0.1:0".parse().unwrap()),
            (2, "192.0.2.1:1".parse().unwrap()),
        ]
        .into(),
    };
    let mut node = Node::open(dir.path(), 1, cluster.clone()).unwrap();
    assert!(matches!(
        node.serve(Path::new(WORKER), Gateways::new(Path::new(COLOSSAL))),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        Client::new(cluster).state(AgentId(1)),
        Err(Error::Refused(_))
    ));
}

#[test]
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn authenticated_nodes_restrict_tenants_and_scope_retries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    certificates(root);
    let (cluster, _children) = start(root);
    let client = |name| Client::with_tls(cluster.clone(), &root.join(name));
    assert!(client("node-1").is_err());
    let mut first = client("first").unwrap();
    let mut second = client("second").unwrap();
    let mut operator = client("operator").unwrap();
    assert_eq!(operator.calls().unwrap(), []);
    let own = AgentId(1);
    let other = AgentId(2);
    let request = RequestId(17);
    first.send_once(request, own, b"one").unwrap();
    drop(first);
    let mut first = client("first").unwrap();
    first.send_once(request, own, b"one").unwrap();
    second.send_once(request, own, b"two").unwrap();
    let handle = first.grant_once(RequestId(18), own, own).unwrap();
    assert_eq!(first.grant_once(RequestId(18), own, own).unwrap(), handle);
    for result in [
        first.state(other).map(drop),
        first.send(other, b"no"),
        first.grant(own, other).map(drop),
        first.grant(other, own).map(drop),
        first.state(AgentId(99)).map(drop),
        first.preview(other, 0, 0).map(drop),
        first.calls().map(drop),
        first.settle(own, CallId(1), Response::Answer(Vec::new())),
        operator.settle(other, CallId(1), Response::Answer(Vec::new())),
        operator.state(own).map(drop),
        operator.send(own, b"no"),
        operator.grant(own, own).map(drop),
        operator.preview(own, 0, 0).map(drop),
    ] {
        assert!(matches!(result, Err(Error::Refused(reason)) if reason == "access denied"));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state = first.state(own).unwrap();
        if state.get("tally").is_some_and(|value| value.len() >= 2) {
            assert_eq!(state["tally"], "xx");
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }

    // A client cannot authorize its own CA-issued certificate.
    fs::write(
        root.join("unlisted/identities"),
        format!("{IDENTITIES}client 12 1 unlisted.pem\n"),
    )
    .unwrap();
    assert!(client("unlisted").unwrap().state(own).is_err());

    // The issuing CA is still trusted, but the expected destination pin changed.
    let identities = root.join("first/identities");
    fs::write(
        &identities,
        IDENTITIES
            .replace("node 1 node-1.pem", "node 1 node-2.pem")
            .replace("node 2 node-2.pem", "node 2 node-1.pem"),
    )
    .unwrap();
    let mut wrong_pin = client("first").unwrap();
    assert!(
        matches!(wrong_pin.state(own), Err(Error::Refused(reason)) if reason == "unexpected TLS node identity")
    );
    fs::write(&identities, format!("{IDENTITIES}client 12 2 first.pem\n")).unwrap();
    assert!(client("first").is_err());
}
