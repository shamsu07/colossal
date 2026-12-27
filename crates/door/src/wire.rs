//! The frames between a node and its door: the length of the body, and the body. Whoever reads one
//! refuses it if it is over the limit, before making room for it.

use std::io::{self, Read};

use colossal_core::limits;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::answer::{Answer, Live};
use crate::ask::Ask;

/// What a node sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Order {
    /// The first of all. Without an identity the door speaks plain HTTP.
    Begin(Option<Identity>),
    /// To the ask with this number.
    Answer(u64, Answer),
    Live(u64, Live),
}

/// What a door sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Report {
    /// It is locked down, and lets people in.
    Ready,
    /// The numbers count up from 1.
    Ask(u64, Box<Ask>),
    /// Nobody waits any more for what else comes of this ask.
    Leave(u64),
}

/// What a door shows to prove whose it is, both in PEM. The key can't be printed by accident.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub certificates: String,
    pub key: String,
}

/// A kind of frame.
pub(crate) trait Frame: Serialize + DeserializeOwned {
    /// The longest body, in bytes.
    const MOST: usize;
}

impl Frame for Order {
    /// The longest answer of an agent, with every byte of it written in six characters.
    const MOST: usize = 8 << 20;
}

impl Frame for Report {
    /// The longest program.
    const MOST: usize = 17 << 20;
}

const _: () = assert!(6 * limits::VALUE + (1 << 20) < Order::MOST as u64);
const _: () = assert!(limits::PROGRAM + (64 << 10) < Report::MOST as u64);

pub(crate) const HEAD: usize = 4;

/// None if it is over the limit.
pub(crate) fn encode<F: Frame>(frame: &F) -> Option<Vec<u8>> {
    let mut bytes = postcard::to_extend(frame, vec![0; HEAD])
        .expect("our own types can be written, and memory doesn't run out");
    let len = bytes.len() - HEAD;
    if len > F::MOST {
        return None;
    }
    let len = u32::try_from(len).expect("the limit fits 32 bits");
    bytes[..HEAD].copy_from_slice(&len.to_le_bytes());
    Some(bytes)
}

pub(crate) fn body_length<F: Frame>(head: [u8; HEAD]) -> io::Result<usize> {
    let len = usize::try_from(u32::from_le_bytes(head)).map_err(|_| unreadable())?;
    if len > F::MOST {
        return Err(unreadable());
    }
    Ok(len)
}

pub(crate) fn decode<F: Frame>(body: &[u8]) -> io::Result<F> {
    match postcard::take_from_bytes(body) {
        Ok((frame, [])) => Ok(frame),
        Ok(_) | Err(_) => Err(unreadable()),
    }
}

/// Waits for the next frame. None if the other side has closed the connection.
pub(crate) fn read<F: Frame>(stream: &mut impl Read) -> io::Result<Option<F>> {
    let body = read_body::<F>(stream)?;
    body.map(|body| decode(&body)).transpose()
}

/// The same, but not decoded yet.
pub(crate) fn read_body<F: Frame>(stream: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut head = [0; HEAD];
    match stream.read_exact(&mut head) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut body = vec![0; body_length::<F>(head)?];
    stream.read_exact(&mut body)?;
    Ok(Some(body))
}

fn unreadable() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "a frame that can't be read")
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Identity")
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::testing::Dice;
    use colossal_core::{Caller, Digest};

    use super::*;
    use crate::ask::{Change, How, Question, What};
    use crate::key::Signature;
    use crate::name::RequestName;

    fn ask(what: What) -> Report {
        let signature = Signature {
            caller: Caller::FIRST,
            hash: Digest([7; 32]),
        };
        let place = "support/@anna".parse().unwrap();
        Report::Ask(
            1,
            Box::new(Ask {
                signature,
                place,
                what,
            }),
        )
    }

    fn message() -> What {
        What::Change {
            id: RequestName::new(colossal_core::Time(5), 7),
            change: Change::Message {
                agent: "anna".into(),
                text: "hello".to_owned(),
                otherwise_make: None,
            },
            how: How::Make,
        }
    }

    #[test]
    fn a_frame_comes_out_as_it_went_in() {
        let report = ask(message());
        let sent = encode(&report).unwrap();
        let mut stream = &*sent;
        assert_eq!(read(&mut stream).unwrap(), Some(report));
        assert_eq!(read::<Report>(&mut stream).unwrap(), None);
        assert!(read::<Report>(&mut &sent[..9]).is_err());
        let longer = [&sent[HEAD..], b"x"].concat();
        assert!(decode::<Report>(&longer).is_err());
    }

    #[test]
    fn a_frame_over_the_limit_is_refused_by_its_first_bytes() {
        let len = u32::try_from(Report::MOST + 1).unwrap().to_le_bytes();
        let error = read::<Report>(&mut &len[..]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn garbage_in_a_frame_is_refused_or_read_without_harm() {
        let reports = [ask(message()), ask(What::Question(Question::Me))];
        let reports = reports.map(|report| encode(&report).unwrap());
        let mut dice = Dice(7);
        for round in 0..100_000 {
            let mut bytes = reports[round % 2].clone();
            for _ in 0..=dice.roll(2) {
                let at = usize::try_from(dice.roll(bytes.len() as u64)).unwrap();
                bytes[at] = dice.pick(&[0, 1, 0x7f, 0x80, 0xff]);
            }
            if let Ok(Some(report)) = read::<Report>(&mut &*bytes) {
                assert!(encode(&report).unwrap().len() <= bytes.len());
            }
        }
    }
}
