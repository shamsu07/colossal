//! Keys for the machines of a test, made with the `openssl` program. The tests in `tests/server` use
//! this file too.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, iter};

const CONFIG: &str = "[req]
distinguished_name = dn
[dn]
[ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign
";

/// The directory of keys that [`certify`] makes for a machine.
pub(crate) fn keys_of(root: &Path, machine: u16) -> PathBuf {
    root.join(format!("keys-{machine}"))
}

/// Makes the keys of machines 1 to `count`, all signed by one authority.
pub(crate) fn certify(root: &Path, count: u16) {
    fs::write(root.join("ca.cnf"), CONFIG).unwrap();
    let new_key = "ecparam -name prime256v1 -genkey -noout -out";
    let new_request = "req -config ca.cnf -new";
    openssl(root, &format!("{new_key} ca.key"));
    openssl(
        root,
        &format!("{new_request} -x509 -key ca.key -subj /CN=ca -extensions ca -out ca.pem"),
    );
    for machine in 1..=count {
        let name = format!("node-{machine}");
        let extensions = format!(
            "basicConstraints = critical,CA:FALSE\n\
             extendedKeyUsage = serverAuth,clientAuth\n\
             subjectAltName = DNS:{name}.colossal\n"
        );
        fs::write(root.join("node.cnf"), extensions).unwrap();
        openssl(root, &format!("{new_key} {name}.key"));
        openssl(
            root,
            &format!("{new_request} -key {name}.key -subj /CN={name} -out node.csr"),
        );
        openssl(
            root,
            &format!(
                "x509 -req -in node.csr -extfile node.cnf -CA ca.pem -CAkey ca.key \
                 -set_serial {machine} -out {name}.pem"
            ),
        );
    }
    for machine in 1..=count {
        let keys = keys_of(root, machine);
        fs::create_dir(&keys).unwrap();
        let certificates = (1..=count).map(|other| format!("node-{other}.pem"));
        for file in certificates.chain(iter::once("ca.pem".into())) {
            fs::copy(root.join(&file), keys.join(&file)).unwrap();
        }
        fs::copy(
            root.join(format!("node-{machine}.key")),
            keys.join("key.pem"),
        )
        .unwrap();
    }
}

fn openssl(root: &Path, args: &str) {
    let mut command = Command::new("openssl");
    let command = command.current_dir(root).args(args.split_whitespace());
    let output = command.output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "openssl {args}: {error}");
}
