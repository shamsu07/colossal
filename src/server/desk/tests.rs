use std::iter;

use colossal_core::{AgentId, AgentRef, Attempt, EffectId, RecordNumber, StepNumber, TurnNumber};

use super::*;

const MB: usize = 1 << 20;

/// A piece of so many bytes of the answer to some call.
fn piece(length: usize) -> colossal_gateway::Piece {
    let agent = AgentRef {
        id: AgentId(1),
        birth: RecordNumber(1),
    };
    let effect = EffectId {
        turn: TurnNumber(1),
        step: StepNumber(1),
        place: 0,
    };
    let call = CallName { agent, effect };
    colossal_gateway::Piece {
        attempt: Attempt { call, number: 1 },
        at: 0,
        bytes: vec![0; length],
    }
}

#[test]
fn a_door_waits_for_the_address_of_an_earlier_one() {
    let old = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = old.local_addr().unwrap();
    let ends = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        drop(old);
    });
    assert_eq!(listen(address).unwrap().local_addr().unwrap(), address);
    ends.join().unwrap();
}

#[test]
fn pieces_that_the_desk_has_not_told_take_no_more_than_their_room() {
    let (post, inbox) = post();
    let desk = Desk {
        post,
        pieces: Room::new(PIECES),
        thread: None,
    };
    let waiting = || {
        let news = iter::from_fn(|| inbox.try_recv().ok());
        news.collect::<Vec<_>>()
    };
    for _ in 0..20 {
        desk.piece(piece(MB));
    }
    // Each takes a little more than its bytes.
    let first = waiting();
    assert_eq!(first.len(), PIECES / MB - 1);
    desk.piece(piece(MB));
    assert!(waiting().is_empty());
    drop(first);
    desk.piece(piece(MB));
    assert_eq!(waiting().len(), 1);

    // Those without bytes aren't free.
    for _ in 0..PIECES / 32 {
        desk.piece(piece(0));
    }
    assert!(waiting().len() < PIECES / 32);
}
