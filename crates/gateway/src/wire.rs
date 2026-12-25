//! The frames between a node and a gateway: the length of the body, and the body. Whoever reads one
//! refuses it if it is over the limit, before making room for it.

use std::io::{self, Read};

use colossal_core::{Attempt, Evidence, limits};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::bytes::{Unreadable, decode};
use crate::call::{Call, Piece};

/// What a node sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Order {
    Call(Box<Call>),
    Stop(Attempt),
}

/// What a gateway sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Report {
    /// It is locked down, and has read nothing yet.
    Ready,
    Piece(Piece),
    /// The last of each call. After a loss as well nothing of the call can leave any more.
    Ended(Attempt, Evidence),
}

/// A kind of frame.
pub(crate) trait Frame: Serialize + DeserializeOwned {
    /// The longest body, in bytes.
    const MOST: usize;
}

impl Frame for Order {
    /// All that a step may ask for at once, and the tool.
    const MOST: usize = 9 << 20;
}

impl Frame for Report {
    const MOST: usize = 9 << 20;
}

const _: () = assert!(limits::ANSWER + (64 << 10) < Report::MOST as u64);
const _: () = assert!(limits::EFFECT_BYTES_IN_STEP + (64 << 10) < Order::MOST as u64);

const HEAD: usize = 4;

pub(crate) fn encode(frame: &impl Frame) -> Vec<u8> {
    let mut bytes = postcard::to_extend(frame, vec![0; HEAD])
        .expect("our own types can be written, and memory doesn't run out");
    let len = u32::try_from(bytes.len() - HEAD).expect("the core allows no request that long");
    bytes[..HEAD].copy_from_slice(&len.to_le_bytes());
    bytes
}

/// The first frame and its whole length, or none if it isn't all there yet.
pub(crate) fn first<F: Frame>(bytes: &[u8]) -> Result<Option<(F, usize)>, Unreadable> {
    let Some((head, rest)) = bytes.split_first_chunk() else {
        return Ok(None);
    };
    let len = body_length::<F>(*head)?;
    match rest.get(..len) {
        Some(body) => Ok(Some((decode(body)?, HEAD + len))),
        None => Ok(None),
    }
}

/// Waits for the next frame. None if the other side has closed the connection.
pub(crate) fn read<F: Frame>(stream: &mut impl Read) -> io::Result<Option<F>> {
    let mut head = [0; HEAD];
    match stream.read_exact(&mut head) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let len = body_length::<F>(head).map_err(io::Error::other)?;
    let mut body = vec![0; len];
    stream.read_exact(&mut body)?;
    decode(&body).map(Some).map_err(io::Error::other)
}

fn body_length<F: Frame>(head: [u8; HEAD]) -> Result<usize, Unreadable> {
    let len = usize::try_from(u32::from_le_bytes(head)).map_err(|_| Unreadable)?;
    if len > F::MOST {
        return Err(Unreadable);
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use colossal_core::testing::Dice;

    use super::*;
    use crate::testing::call_to;

    #[test]
    fn a_frame_is_read_once_it_is_all_there() {
        let call = call_to("https://a.test", 1);
        let order = Order::Call(Box::new(call));
        let sent = encode(&order);
        for len in 0..sent.len() {
            assert_eq!(first::<Order>(&sent[..len]), Ok(None));
        }
        let longer = [&*sent, b"x"].concat();
        assert_eq!(first(&longer), Ok(Some((order.clone(), sent.len()))));
        let mut stream = &*sent;
        assert_eq!(read(&mut stream).unwrap(), Some(order));
        assert_eq!(read::<Order>(&mut stream).unwrap(), None);
        assert!(read::<Order>(&mut &sent[..9]).is_err());
    }

    #[test]
    fn a_frame_over_the_limit_is_refused_by_its_first_bytes() {
        let len = u32::try_from(Report::MOST + 1).unwrap().to_le_bytes();
        assert_eq!(first::<Report>(&len), Err(Unreadable));
        assert!(read::<Report>(&mut &len[..]).is_err());
    }

    #[test]
    fn garbage_in_a_frame_is_refused_or_read_without_harm() {
        let attempt = call_to("https://a.test", 1).attempt;
        let piece = Piece {
            attempt,
            at: 5,
            bytes: b"hello".to_vec(),
        };
        let evidence = Evidence::Answered {
            answer: b"hello".to_vec(),
            cost: colossal_core::Money(1),
        };
        let reports = [
            encode(&Report::Piece(piece)),
            encode(&Report::Ended(attempt, evidence)),
        ];
        let mut dice = Dice(7);
        for round in 0..100_000 {
            let mut bytes = reports[round % 2].clone();
            for _ in 0..=dice.roll(2) {
                let at = usize::try_from(dice.roll(bytes.len() as u64)).unwrap();
                bytes[at] = dice.pick(&[0, 1, 0x7f, 0x80, 0xff]);
            }
            if let Ok(Some((report, _))) = first::<Report>(&bytes) {
                assert!(encode(&report).len() <= bytes.len());
            }
        }
    }
}
