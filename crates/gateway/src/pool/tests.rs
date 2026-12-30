use std::fs::{self, Permissions};
use std::io::{ErrorKind, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::thread;

use colossal_core::{Millis, Money};

use super::*;
use crate::testing::{LONG, call_to};
use crate::wire;

const OWNER: BoundaryId = BoundaryId(1);
const NAME: GatewayId = GatewayId(9);

/// A pool with one gateway, which the test plays.
struct Played {
    pool: Pool,
    gateway: UnixStream,
}

impl Played {
    fn new() -> Self {
        let (process, gateway) = Process::played();
        gateway.set_read_timeout(Some(LONG)).unwrap();
        let mut pool = Pool::new(Setup {
            program: "/nowhere".into(),
            answers: 0,
            lock: tempfile::tempfile().unwrap(),
            idle: Duration::from_mins(1),
        });
        let now = Instant::now();
        let started = Gateway::new(NAME, OWNER, process, now);
        pool.gateways.push(started);
        Self { pool, gateway }
    }

    fn ready() -> Self {
        let mut played = Self::new();
        played.say(&Report::Ready);
        assert!(played.pool.pump().is_empty());
        played
    }

    fn say(&mut self, report: &Report) {
        self.gateway.write_all(&wire::encode(report)).unwrap();
    }

    fn send(&mut self, place: u16) -> Attempt {
        let call = call_to("https://a.test", place);
        let attempt = call.attempt;
        self.pool.send(NAME, call);
        attempt
    }

    fn next_order(&mut self) -> Order {
        self.pool.gateways[0].process.exchange();
        wire::read(&mut self.gateway).unwrap().unwrap()
    }

    /// All news until the gateway is gone.
    fn until_ended(&mut self) -> Vec<News> {
        let mut news = Vec::new();
        let end = Instant::now() + LONG;
        while news.last() != Some(&News::Ended(NAME)) {
            assert!(Instant::now() < end, "it doesn't end");
            thread::sleep(LOOK);
            news.extend(self.pool.pump());
        }
        assert!(self.pool.gateways.is_empty());
        news
    }
}

fn answered(answer: &[u8], cost: u64) -> Evidence {
    Evidence::Answered {
        answer: answer.to_vec(),
        cost: Money(cost),
    }
}

#[test]
fn calls_wait_until_the_gateway_is_locked_down() {
    let mut played = Played::new();
    let attempt = played.send(1);
    played.pool.pump();
    assert!(played.pool.gateways[0].out.is_empty());
    played.say(&Report::Ready);
    played.pool.pump();
    assert!(matches!(played.next_order(), Order::Call(call) if call.attempt == attempt));

    played.say(&Report::Ended(attempt, answered(b"x", 3)));
    let settled = News::Settled(attempt, answered(b"x", 3));
    assert_eq!(played.pool.pump(), [settled]);
}

#[test]
fn a_gateway_that_ends_loses_what_it_was_given_and_nothing_else() {
    let mut played = Played::ready();
    let [done, lost] = [1, 2].map(|place| played.send(place));
    played.say(&Report::Ended(done, answered(b"x", 1)));
    let waiting = call_to("https://a.test", 3);
    let waited = waiting.attempt;
    played.pool.gateways[0].waiting.push_back(waiting);
    // What it said before it ended still counts.
    played.gateway.shutdown(std::net::Shutdown::Both).unwrap();
    let expected = [
        News::Settled(done, answered(b"x", 1)),
        News::Settled(lost, Evidence::Lost),
        News::Settled(waited, never_left()),
        News::Ended(NAME),
    ];
    assert_eq!(played.until_ended(), expected);

    // Nobody else may make its calls.
    let late = played.send(4);
    assert_eq!(played.pool.pump(), [News::Settled(late, never_left())]);
}

#[test]
fn a_gateway_is_gone_only_once_all_that_it_said_was_heard() {
    let mut played = Played::ready();
    let attempt = played.send(1);
    let process = &mut played.pool.gateways[0].process;
    process.kill();
    let end = Instant::now() + LONG;
    while !process.has_ended() {
        assert!(Instant::now() < end, "it doesn't end");
        thread::sleep(LOOK);
    }
    assert!(played.pool.pump().is_empty());
    played.say(&Report::Ended(attempt, answered(b"x", 1)));
    played.gateway.shutdown(std::net::Shutdown::Both).unwrap();
    let settled = News::Settled(attempt, answered(b"x", 1));
    assert_eq!(played.until_ended(), [settled, News::Ended(NAME)]);
}

#[test]
fn a_gateway_that_breaks_the_rules_is_ended() {
    let unknown = call_to("https://a.test", 7).attempt;
    let known = call_to("https://a.test", 1).attempt;
    let piece = |attempt| {
        Report::Piece(Piece {
            attempt,
            at: 0,
            bytes: Vec::new(),
        })
    };
    let long = vec![0; (1 << 20) + 1];
    let not_done = Evidence::NotDone { cost: Money::ZERO };
    for report in [
        Report::Ready,
        piece(unknown),
        Report::Ended(unknown, Evidence::Lost),
        Report::Ended(known, answered(&long, 0)),
        Report::Ended(known, not_done),
    ] {
        let mut played = Played::ready();
        assert_eq!(played.send(1), known);
        let mut gateway = played.gateway.try_clone().unwrap();
        // It is too much for the connection to take at once.
        let writing = thread::spawn(move || {
            let _ = gateway.write_all(&wire::encode(&report));
        });
        let news = played.until_ended();
        assert_eq!(
            news,
            [News::Settled(known, Evidence::Lost), News::Ended(NAME)]
        );
        drop(played);
        writing.join().unwrap();
    }

    let mut early = Played::new();
    early.say(&piece(known));
    assert_eq!(early.until_ended(), [News::Ended(NAME)]);
    let mut garbage = Played::ready();
    garbage.gateway.write_all(&[0xff; 9]).unwrap();
    garbage.pool.pump();
    assert_eq!(garbage.until_ended(), [News::Ended(NAME)]);
}

#[test]
fn a_charge_over_the_most_is_told() {
    let mut played = Played::ready();
    let attempt = played.send(1);
    played.say(&Report::Ended(attempt, answered(b"x", 1_007)));
    let by = Money(7);
    assert_eq!(
        played.pool.pump(),
        [
            News::Overcharged { attempt, by },
            News::Settled(attempt, answered(b"x", 1_007)),
        ]
    );
}

#[test]
fn no_provider_can_ask_for_an_endless_pause() {
    let mut played = Played::ready();
    let attempt = played.send(1);
    let failed = |pause| Evidence::Failed {
        cost: Money::ZERO,
        pause,
    };
    played.say(&Report::Ended(attempt, failed(Millis(u64::MAX))));
    let settled = News::Settled(attempt, failed(LONGEST_PAUSE));
    assert_eq!(played.pool.pump(), [settled]);
}

#[test]
fn a_call_beyond_the_most_waits_for_a_place() {
    let mut played = Played::ready();
    let most = u16::try_from(MOST_OUT).unwrap();
    let mut gateway = played.gateway.try_clone().unwrap();
    thread::spawn(move || std::io::copy(&mut gateway, &mut std::io::sink()));
    let attempts = (0..most + 2).map(|place| played.send(place));
    let attempts = attempts.collect::<Vec<_>>();
    let waiting = |played: &Played| played.pool.gateways[0].waiting.len();
    assert_eq!(waiting(&played), 2);
    played.say(&Report::Ended(attempts[0], Evidence::Lost));
    played.pool.pump();
    assert_eq!(waiting(&played), 1);
    let last = attempts[MOST_OUT + 1];
    played.pool.stop(last);
    assert_eq!(played.pool.pump(), [News::Settled(last, never_left())]);
    assert_eq!(waiting(&played), 0);

    let mut played = Played::ready();
    let mut call = call_to("https://a.test", 1);
    call.request = vec![0; MOST_BYTES / 8];
    for place in 0..9 {
        call.attempt.call.effect.place = place;
        played.pool.send(NAME, call.clone());
    }
    assert_eq!(waiting(&played), 1);
}

#[test]
fn a_gateway_ends_if_it_is_never_ready_or_has_nothing_to_do() {
    let mut news = Vec::new();
    let idle = Duration::from_mins(1);
    let mut played = Played::new();
    let gateway = &mut played.pool.gateways[0];
    let now = Instant::now();
    gateway.pump(now + START / 2, idle, &mut news);
    assert!(matches!(gateway.stage, Stage::Starting { .. }));
    gateway.pump(now + START, idle, &mut news);
    assert!(gateway.is_ending());

    let mut played = Played::ready();
    let attempt = played.send(1);
    let gateway = &mut played.pool.gateways[0];
    gateway.pump(now + 2 * idle, idle, &mut news);
    assert_eq!(gateway.stage, Stage::Ready);
    played.say(&Report::Ended(attempt, Evidence::Lost));
    let gateway = &mut played.pool.gateways[0];
    let done = now + 3 * idle;
    gateway.pump(done, idle, &mut news);
    assert_eq!(gateway.stage, Stage::Ready);
    gateway.pump(done + idle, idle, &mut news);
    assert!(gateway.is_ending());
}

#[test]
fn whoever_comes_only_when_the_pool_says_hears_of_the_end() {
    let mut played = Played::ready();
    let attempt = played.send(1);
    played.gateway.shutdown(Shutdown::Both).unwrap();
    let start = Instant::now();
    let mut news = played.pool.pump();
    while !news.contains(&News::Ended(NAME)) {
        assert!(start.elapsed() < LONG);
        if played.pool.due().is_some_and(|due| due <= Instant::now()) {
            news.extend(played.pool.pump());
        }
    }
    let lost = News::Settled(attempt, Evidence::Lost);
    assert_eq!(news, [lost, News::Ended(NAME)]);
}

#[test]
fn a_gateway_has_room_for_as_much_as_it_begins_at_once() {
    let mut played = Played::new();
    assert!(played.pool.has_room(NAME));
    let mut call = call_to("https://a.test", 1);
    call.request = vec![0; MOST_BYTES];
    played.pool.send(NAME, call);
    // Whether it waits or is out.
    assert!(!played.pool.has_room(NAME));
    played.say(&Report::Ready);
    played.pool.pump();
    assert!(!played.pool.has_room(NAME));
    let ended = Report::Ended(call_to("https://a.test", 1).attempt, Evidence::Lost);
    played.say(&ended);
    played.pool.pump();
    assert!(played.pool.has_room(NAME));

    let mut played = Played::new();
    for place in 0..1_000 {
        assert!(played.pool.has_room(NAME));
        played.send(place);
    }
    assert!(!played.pool.has_room(NAME));
    played.say(&Report::Ready);
    played.pool.pump();
    assert!(!played.pool.has_room(NAME));
}

#[test]
fn the_lock_is_free_once_the_system_has_cleaned_a_gateway_up() {
    let folder = tempfile::tempdir().unwrap();
    let [program, path] = ["gateway", "lock"].map(|name| folder.path().join(name));
    fs::write(&program, "#!/bin/sh\nexec /bin/sleep 60").unwrap();
    fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();
    let lock = File::create(&path).unwrap();
    lock.lock().unwrap();
    let idle = Duration::ZERO;
    let setup = Setup {
        program,
        answers: 0,
        lock,
        idle,
    };
    let mut process = loop {
        match Process::start(&setup) {
            // Another test's process may still have it open from when it was written.
            Err(error) if error.kind() == ErrorKind::ExecutableFileBusy => {}
            started => break started.unwrap(),
        }
    };
    // The node is gone, and its gateway isn't.
    drop(setup);
    let next = File::open(&path).unwrap();
    assert!(next.try_lock().is_err());
    process.kill();
    // Another test's process may have it open too, until it runs its own program.
    let start = Instant::now();
    while !process.has_ended() || next.try_lock().is_err() {
        assert!(start.elapsed() < LONG);
        thread::yield_now();
    }
}

#[test]
fn only_a_gateway_that_is_ready_and_has_no_calls_is_idle() {
    let mut played = Played::new();
    assert_eq!(played.pool.idle(), []);
    played.say(&Report::Ready);
    played.pool.pump();
    assert_eq!(played.pool.idle(), [NAME]);
    let attempt = played.send(1);
    assert_eq!(played.pool.idle(), []);
    played.say(&Report::Ended(attempt, answered(b"x", 1)));
    played.pool.pump();
    assert_eq!(played.pool.idle(), [NAME]);

    played.pool.end(NAME);
    assert_eq!(
        (played.pool.gateway(OWNER), played.pool.idle()),
        (None, vec![])
    );
    assert_eq!(played.until_ended(), [News::Ended(NAME)]);
}

#[test]
fn the_longest_unused_gateway_is_the_first_of_the_idle_ones() {
    let mut played = Played::ready();
    let (process, _gateway) = Process::played();
    let other = GatewayId(10);
    let mut started = Gateway::new(other, BoundaryId(2), process, Instant::now());
    started.stage = Stage::Ready;
    played.pool.gateways.push(started);
    assert_eq!(played.pool.idle(), [NAME, other]);
    assert_eq!(played.pool.gateway(OWNER), Some(NAME));
    assert_eq!(played.pool.idle(), [other, NAME]);
}
