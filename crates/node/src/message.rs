//! What the machines of a cluster say to each other. Any of it may be lost, repeated or late, and a
//! machine that is broken may say anything.

use colossal_core::{Attempt, Evidence, GatewayId, RecordNumber, Refusal};
use prost::Message as _;
use raft::eraftpb;
use serde::{Deserialize, Serialize};

use crate::fitness::Fitness;
use crate::newcomer::{Life, Place, Round};
use crate::submission::Submission;

/// For another machine's [`Node::receive`](crate::Node::receive).
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// The life of the sender's disk that it comes from.
    pub(crate) life: Life,
    pub(crate) word: Word,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Word {
    /// For the leader. The number is the sender's name for its question.
    Submit {
        number: u64,
        submission: Box<Submission>,
    },
    Read {
        number: u64,
    },
    Reply {
        number: u64,
        reply: Reply,
    },
    /// Whether this gateway of the receiver's has ended. Only a yes is answered.
    IsGone(GatewayId),
    Gone(GatewayId),
    /// What became of a `once` call that a gateway of the sender's had.
    Evidence {
        attempt: Attempt,
        evidence: Evidence,
    },
    /// Of a copy of the state through this record, the piece with this place, from 0.
    Piece {
        record: RecordNumber,
        place: u64,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    /// How many pieces of that copy the sender has.
    Has {
        record: RecordNumber,
        pieces: u64,
    },
    /// For the leader: how the sender is. Whoever is fit says nothing.
    Fitness(Fitness),
    /// From a machine that isn't whole.
    HowFar(Round),
    /// How far the sender is, for the life that asked, and for this question.
    Place {
        life: Life,
        round: Round,
        place: Place,
    },
    /// Goes in Raft's own format. Serde numbers the others wrongly if this isn't the last.
    #[serde(skip)]
    Raft(Box<eraftpb::Message>),
}

/// A leader's answer to another machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Reply {
    Done(RecordNumber),
    Refused(Refusal),
    /// Whoever has applied the log through this entry may read.
    ReadAt(u64),
    Busy,
    Full,
    AskAgain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a message that can't be read")]
pub struct Unreadable;

const RAFT: u8 = 0;
const OTHER: u8 = 1;

impl Message {
    pub fn encode(&self) -> Vec<u8> {
        let life = self.life.0.to_le_bytes();
        if let Word::Raft(message) = &self.word {
            let mut bytes = Vec::with_capacity(1 + life.len() + message.encoded_len());
            bytes.push(RAFT);
            bytes.extend(life);
            message.encode(&mut bytes).expect("a Vec grows to fit");
            return bytes;
        }
        let bytes = [&[OTHER], &life[..]].concat();
        postcard::to_extend(&self.word, bytes).expect("a Vec takes everything")
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Unreadable> {
        let (kind, rest) = bytes.split_first().ok_or(Unreadable)?;
        let (life, rest) = rest.split_first_chunk().ok_or(Unreadable)?;
        let life = Life(u128::from_le_bytes(*life));
        let word = match *kind {
            RAFT => {
                let message = eraftpb::Message::decode(rest).map_err(|_| Unreadable)?;
                Word::Raft(Box::new(message))
            }
            OTHER => match postcard::take_from_bytes(rest) {
                Ok((word, [])) => word,
                Ok(_) | Err(_) => return Err(Unreadable),
            },
            _ => return Err(Unreadable),
        };
        Ok(Self { life, word })
    }

    /// Whether it is part of a copy, which must not hold up the others on the way.
    pub fn is_bulk(&self) -> bool {
        matches!(self.word, Word::Piece { .. })
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn a_message_comes_out_as_it_went_in() {
        let mut append = eraftpb::Message::default();
        (append.from, append.to, append.term) = (1, 2, 3);
        let piece = Word::Piece {
            record: RecordNumber(7),
            place: 1,
            bytes: vec![1, 2, 3],
        };
        let reply = Word::Reply {
            number: 9,
            reply: Reply::Refused(Refusal::NoAgent),
        };
        for word in [Word::Raft(Box::new(append)), piece, reply] {
            let life = Life(u128::MAX - 1);
            let message = Message { life, word };
            let mut bytes = message.encode();
            assert_eq!(Message::decode(&bytes), Ok(message));
            bytes.push(0);
            assert_eq!(Message::decode(&bytes), Err(Unreadable));
        }
        assert_eq!(Message::decode(&[]), Err(Unreadable));
        assert_eq!(Message::decode(&[7]), Err(Unreadable));
    }
}
