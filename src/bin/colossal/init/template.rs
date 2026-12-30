//! The text of a new `colossal.toml`. Only what an operator may change is in it.

use std::fmt::Write as _;
use std::net::SocketAddr;

use crate::settings::{DOOR_CERTIFICATE, DOOR_KEY};

/// What differs from machine to machine.
pub(super) struct Machine<'a> {
    pub(super) number: usize,
    pub(super) door: SocketAddr,
    /// None if this machine is alone.
    pub(super) together: Option<Together<'a>>,
}

pub(super) struct Together<'a> {
    pub(super) listen: SocketAddr,
    pub(super) machines: &'a [String],
}

impl Machine<'_> {
    pub(super) fn settings(&self) -> String {
        let Self {
            number,
            door,
            together,
        } = self;
        let mut text = format!(
            "# One machine of a Colossal cluster. `colossal serve` reads this when it starts, so start it\n\
             # again after a change.\n\nmachine = {number}\n"
        );
        if let Some(Together { listen, machines }) = together {
            let _ = write!(
                text,
                "\n# Where this machine hears the others. 0.0.0.0 stands for all of its addresses.\n\
                 listen = \"{listen}\"\n\
                 # Where the machines find each other. It is the same on all of them, and can't change yet.\n\
                 machines = {machines:?}\n"
            );
        }
        let _ = write!(
            text,
            "\n# Where people and programs come in, with HTTP.\n[door]\naddress = \"{door}\"\n"
        );
        let identity = match together {
            Some(_) => format!(
                "# What proves to them that this is your cluster. These are signed by `ca.pem`, which your own\n\
                 # commands know. Put others here if programs come in that know only public authorities.\n\
                 certificate = \"{DOOR_CERTIFICATE}\"\nkey = \"{DOOR_KEY}\"\n"
            ),
            None => "# Only this computer reaches 127.0.0.1. For any other address, a certificate and its key have\n\
                 # to be here too, or others could read along.\n\
                 # certificate = \"door.pem\"\n# key = \"door-key.pem\"\n"
                .to_owned(),
        };
        text + &identity + REST
    }
}

const REST: &str = "
# What Colossal may take of this computer. All of it, if nothing is here.
[computer]
# memory = \"8 GB\"
# processors = 4
# disk = \"100 GB\"
# So many hundredths of the disk stay free. Below that, nothing new begins.
# spare = 10

# Where agents' tools may be: \"public\", or \"private\" for your own network and this computer, too. Every
# agent with such a tool then reaches what is there.
[tools]
# network = \"private\"
";
