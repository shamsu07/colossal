//! Keys as bytes that sort like the keys themselves, each behind its partition.
//!
//! Numbers are big-endian, a variant is the number of its place, and a name ends with a mark that
//! sorts before anything a longer name could go on with. The core's scans rely on this order.

use std::cmp::Reverse;

use colossal_core::{
    AgentId, AgentRef, Attempt, BoundaryId, CallName, Caller, CodeVersion, Door, Due, EffectId,
    Key, Name, Part, Place, RecordNumber, RequestId, Section, Sender, StepNumber, Task, Time,
    TurnNumber,
};

use crate::partition::Partition;
use crate::{Error, Result};

pub(crate) fn encode(key: &Key) -> Vec<u8> {
    encode_in(Partition::of_key(key), key)
}

/// The key as it would be in `partition`, to look for the keys behind it there.
pub(crate) fn encode_in(partition: Partition, key: &Key) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(64);
    bytes.push(partition.number());
    key.put(&mut bytes);
    bytes
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Key> {
    let mut rest = bytes;
    let partition = u8::take(&mut rest);
    let key = Key::take(&mut rest).filter(|_| rest.is_empty());
    key.filter(|key| partition == Some(Partition::of_key(key).number()))
        .ok_or(Error::Damaged("key"))
}

pub(crate) trait Ordered: Sized {
    fn put(&self, out: &mut Vec<u8>);

    /// Takes one off the front, or returns None if there is none.
    fn take(bytes: &mut &[u8]) -> Option<Self>;
}

impl<T: Ordered> Ordered for Box<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.as_ref().put(out);
    }

    fn take(bytes: &mut &[u8]) -> Option<Self> {
        T::take(bytes).map(Self::new)
    }
}

macro_rules! numbers {
    ($($number:ty)*) => {
        $(impl Ordered for $number {
            fn put(&self, out: &mut Vec<u8>) {
                out.extend(self.to_be_bytes());
            }

            fn take(bytes: &mut &[u8]) -> Option<Self> {
                let (number, rest) = bytes.split_first_chunk()?;
                *bytes = rest;
                Some(Self::from_be_bytes(*number))
            }
        })*
    };
}

macro_rules! structs {
    ($($name:ident { $($field:tt),* })*) => {
        $(impl Ordered for $name {
            fn put(&self, out: &mut Vec<u8>) {
                $(self.$field.put(out);)*
            }

            fn take(bytes: &mut &[u8]) -> Option<Self> {
                Some(Self { $($field: Ordered::take(bytes)?),* })
            }
        })*
    };
}

/// The numbers are those of the variants' places, and are on disk.
macro_rules! enums {
    ($($name:ident {
        $($number:literal $kind:ident $(($($field:ident),*))? $({ $($part:ident),* })?,)*
    })*) => {
        $(impl Ordered for $name {
            fn put(&self, out: &mut Vec<u8>) {
                match self {
                    $(Self::$kind $(($($field),*))? $({ $($part),* })? => {
                        out.push($number);
                        $($($field.put(out);)*)?
                        $($($part.put(out);)*)?
                    })*
                }
            }

            fn take(bytes: &mut &[u8]) -> Option<Self> {
                match u8::take(bytes)? {
                    $($number => {
                        $($(let $field = Ordered::take(bytes)?;)*)?
                        $($(let $part = Ordered::take(bytes)?;)*)?
                        Some(Self::$kind $(($($field),*))? $({ $($part),* })?)
                    })*
                    _ => None,
                }
            }
        })*
    };
}

numbers! { u8 u16 u32 u64 u128 }

structs! {
    AgentId { 0 }
    RecordNumber { 0 }
    BoundaryId { 0 }
    CodeVersion { 0 }
    TurnNumber { 0 }
    StepNumber { 0 }
    Time { 0 }
    AgentRef { id, birth }
    Caller { home, number }
    EffectId { turn, step, place }
    CallName { agent, effect }
    Attempt { call, number }
    RequestId { made, nonce }
}

/// The later step comes first.
impl Ordered for Reverse<StepNumber> {
    fn put(&self, out: &mut Vec<u8>) {
        (!self.0.0).put(out);
    }

    fn take(bytes: &mut &[u8]) -> Option<Self> {
        let number: u32 = Ordered::take(bytes)?;
        Some(Self(StepNumber(!number)))
    }
}

enums! {
    Key {
        0 Clock,
        1 HashKey,
        2 Boundary(id, section),
        3 Request(caller, id),
        4 Address(id),
        5 Agent(agent, part),
        6 Task(task),
    }
    Section {
        0 Head,
        1 Program(name),
        2 Version(code),
        3 Text(code),
        4 Tool(name),
        5 Handed(name),
        6 Person(number),
        7 Look(caller),
        8 Boundary(name),
        9 Member(member),
        10 Door(member, door),
        11 ToolKey(name),
    }
    Part {
        0 Head,
        1 Call(effect),
        2 Request(effect),
        3 Question(effect),
        4 Wait(effect),
        5 Tag(name),
        6 Inbox(number),
        7 Late(number),
        8 Event(turn, number),
        9 Share(sender),
        10 Outgoing(to, number),
        11 Helper(name),
        12 Boundary(name),
        13 Door(member, door),
        14 Step(turn, step),
        15 Failure(turn),
        16 Reply(turn),
        17 Taken(caller, id),
        18 Value(name),
        19 List(name),
        20 Item(name, number),
        21 ValueDraft(name, step),
        22 ListDraft(name, step),
    }
    Place {
        0 Boundary(id),
        1 Agent(agent),
    }
    Door {
        0 Among,
        1 Between { from, to },
        2 Out(member),
        3 In(member),
        4 InFrom { from, to },
    }
    Sender {
        0 Outside(caller),
        1 Agent(agent),
    }
    Task {
        0 Step(agent),
        1 Claim(attempt),
        2 Send(attempt),
        3 Stop(attempt),
        4 Wake(time, due),
    }
    Due {
        0 Forget(caller, id),
        1 Deadline(agent, wait),
        2 Retry(call),
        3 Step(agent),
        4 Deliver(from, to),
        5 Trim(agent, list),
        6 Discard(agent, turn),
        7 End(agent),
        8 GiveUp(agent),
        9 DropReply(agent, turn),
        10 DropVersion(boundary, code),
        11 Clear(boundary, first),
        12 Erase(agent),
    }
}

/// Behind a zero byte: the name's end, or a zero of its own.
const END: u8 = 1;
const ZERO: u8 = 0xff;

impl Ordered for Name {
    fn put(&self, out: &mut Vec<u8>) {
        for &byte in self.0.as_bytes() {
            out.push(byte);
            if byte == 0 {
                out.push(ZERO);
            }
        }
        out.extend([0, END]);
    }

    fn take(bytes: &mut &[u8]) -> Option<Self> {
        let mut name = Vec::new();
        loop {
            let zero = bytes.iter().position(|&byte| byte == 0)?;
            name.extend_from_slice(&bytes[..zero]);
            let mark = *bytes.get(zero + 1)?;
            *bytes = &bytes[zero + 2..];
            match mark {
                END => return String::from_utf8(name).ok().map(Self),
                ZERO => name.push(0),
                _ => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keys made of few different bytes, so that many are alike up to some place.
    fn keys(count: usize) -> Vec<Key> {
        let mut state = 7_u64;
        let mut byte = || {
            state = state.wrapping_mul(6_364_136_223_846_793_005) + 1;
            let choice = usize::try_from(state >> 60).unwrap();
            [0, 0, 0, 1, 1, 1, 2, 3, 4, 5, 6, 9, 13, 19, 22, 0xff][choice]
        };
        let mut keys = Vec::new();
        while keys.len() < count {
            let bytes: Vec<u8> = (0..80).map(|_| byte()).collect();
            keys.extend(Key::take(&mut &*bytes));
        }
        keys
    }

    #[test]
    fn keys_sort_as_their_bytes_do() {
        let keys = keys(3_000);
        let kinds: std::collections::HashSet<_> = keys.iter().map(std::mem::discriminant).collect();
        assert_eq!(kinds.len(), 7);
        let bytes = |key: &Key| {
            let mut bytes = Vec::new();
            key.put(&mut bytes);
            bytes
        };
        for pair in keys.windows(2) {
            let sorted = bytes(&pair[0]).cmp(&bytes(&pair[1]));
            assert_eq!(pair[0].cmp(&pair[1]), sorted, "{pair:?}");
        }
        let mut sorted = keys.clone();
        sorted.sort();
        let mut by_bytes = keys;
        by_bytes.sort_by_key(bytes);
        assert_eq!(sorted, by_bytes);
    }

    #[test]
    fn a_key_comes_back_and_a_damaged_one_does_not() {
        for key in keys(1_000) {
            let bytes = encode(&key);
            assert_eq!(decode(&bytes).unwrap(), key);
            assert!(decode(&bytes[..bytes.len() - 1]).is_err());
            assert!(decode(&[&bytes[..], &[0]].concat()).is_err());
            let mut elsewhere = bytes;
            elsewhere[0] ^= 1;
            assert!(decode(&elsewhere).is_err(), "a key in another partition");
        }
    }
}
