//! The state that the rules are tried on. The store runs these same tests with its own in the place
//! of this one.

use std::collections::BTreeMap;

use colossal_core::{Key, Row};

pub(crate) use colossal_core::apply;

pub(crate) type State = BTreeMap<Key, Row>;
