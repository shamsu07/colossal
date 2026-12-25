//! What programs call others, as the core knows them.
//!
//! The core only knows ids and numbers so far. Once it knows helpers, programs and boundaries by
//! their names, it takes these as they are, and only [`agent`] is left here.

use colossal_core::{AgentId, AgentRef, CodeVersion};
use sha2::{Digest, Sha256};

/// The bits of an id that differ between the agents that one agent from outside brought about. The
/// others are those of the client and the customer.
const OWN: u32 = 40;

/// The agent that a program means: one by its id, or a helper of its own by its name.
pub(crate) fn agent(maker: AgentRef, to: &str) -> AgentId {
    let is_id = to.len() == 32 && to.bytes().all(|byte| byte.is_ascii_hexdigit());
    let id = is_id.then(|| u128::from_str_radix(to, 16).ok()).flatten();
    id.map_or_else(|| helper(maker, to), AgentId)
}

/// The same for the same name, so that no helper has to be looked up. A later agent at the maker's
/// address has other ones.
pub(crate) fn helper(maker: AgentRef, name: &str) -> AgentId {
    let hash = Sha256::new()
        .chain_update(maker.id.0.to_le_bytes())
        .chain_update(maker.birth.0.to_le_bytes())
        .chain_update(name)
        .finalize();
    let own = hash[..size_of::<u64>()]
        .iter()
        .fold(0, |own, byte| own << 8 | u128::from(*byte));
    let family = maker.id.0 >> OWN << OWN;
    AgentId(family | own & ((1 << OWN) - 1))
}

/// Programs have no names yet, but numbers.
pub(crate) fn program(name: &str) -> Option<CodeVersion> {
    name.parse().ok().map(CodeVersion)
}

#[cfg(test)]
mod tests {
    use colossal_core::RecordNumber;

    use super::*;

    const MAKER: AgentRef = AgentRef {
        id: AgentId(0xabcd_0000_0000_0000_0000_0012_3456_789a),
        birth: RecordNumber(3),
    };

    #[test]
    fn an_id_is_told_from_the_name_of_a_helper() {
        let id = "000000000000000000000000000000B1";
        assert_eq!(agent(MAKER, id), AgentId(0xb1));
        for name in ["b1", "", "+00000000000000000000000000000b1"] {
            assert_eq!(agent(MAKER, name), helper(MAKER, name), "{name:?}");
        }
    }

    #[test]
    fn a_helper_has_an_id_of_its_own_in_the_family_of_its_maker() {
        let one = helper(MAKER, "one");
        assert_eq!(one, helper(MAKER, "one"));
        assert_eq!(one.0 >> OWN, MAKER.id.0 >> OWN);
        let later = AgentRef {
            birth: RecordNumber(4),
            ..MAKER
        };
        let others = [helper(MAKER, "two"), helper(later, "one"), MAKER.id];
        assert!(!others.contains(&one));
    }
}
