//! A pool with its real, locked gateways, and a provider on this machine.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{self, Command};
use std::sync::{Barrier, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use colossal_core::{Attempt, BoundaryId, Evidence, GatewayId};
use colossal_gateway::testing::{KEY, LONG, Provider, Then, call_to, response};
use colossal_gateway::{Answer, News, Patience, Pool, Setup};
use rustix::event::{Timespec, poll};
use rustix::io::Errno;
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

mod cost;

const OWNER: BoundaryId = BoundaryId(1);
const NAME: GatewayId = GatewayId(9);

fn pool(idle: Duration) -> Pool {
    let mut pool = Pool::new(Setup {
        program: env!("CARGO_BIN_EXE_gateway").into(),
        answers: 64 << 20,
        lock: tempfile::tempfile().unwrap(),
        idle,
    });
    assert_eq!(pool.start(OWNER, || NAME).unwrap(), NAME);
    pool
}

/// Lets this process have a connection for each call as well.
fn open_more_files() {
    let files = getrlimit(Resource::Nofile);
    let more = Rlimit {
        current: Some(files.maximum.map_or(4_096, |most| most.min(4_096))),
        ..files
    };
    setrlimit(Resource::Nofile, more).unwrap();
}

/// A pool whose gateway is there, so that what comes next for it is its end after a minute.
fn ready_pool() -> Pool {
    let mut pool = pool(Duration::from_mins(1));
    while pool.due() < Some(Instant::now() + Duration::from_secs(30)) {
        // One that doesn't get ready in time is ended.
        assert!(pool.pump().is_empty(), "it isn't there");
        thread::sleep(Duration::from_millis(5));
    }
    pool
}

fn ps(args: &[&str]) -> String {
    let output = Command::new("ps").args(args).output().unwrap();
    String::from_utf8(output.stdout).unwrap()
}

/// The numbers of the processes that the tests have started.
fn gateways() -> Vec<String> {
    let own = process::id().to_string();
    let processes = ps(&["-axo", "pid=,ppid=,comm="]);
    let lines = processes.lines().map(|line| line.split_whitespace());
    let ids = lines.filter_map(|mut line| {
        let (id, parent) = (line.next()?, line.next()?);
        let is_ours = parent == own && line.next()?.ends_with("gateway");
        is_ours.then(|| id.to_owned())
    });
    ids.collect()
}

/// Waits as a node does, for the next news.
fn wait(pool: &mut Pool) -> Vec<News> {
    let end = Instant::now() + LONG;
    loop {
        let news = pool.pump();
        if !news.is_empty() {
            return news;
        }
        let now = Instant::now();
        assert!(now < end, "nothing came");
        let due = pool.due().unwrap_or(end).min(end);
        let time = due.saturating_duration_since(now);
        let time = Timespec::try_from(time).unwrap();
        let mut fds = pool.poll_fds().collect::<Vec<_>>();
        poll(&mut fds, Some(&time)).unwrap();
    }
}

fn settled(news: &[News], attempt: Attempt) -> Option<&Evidence> {
    news.iter().find_map(|news| match news {
        News::Settled(other, evidence) if *other == attempt => Some(evidence),
        News::Settled(..) | News::Piece(_) | News::Overcharged { .. } | News::Ended(_) => None,
    })
}

fn holds_key(bytes: &[u8]) -> bool {
    bytes.windows(KEY.len()).any(|part| part == KEY.as_bytes())
}

#[test]
fn a_gateway_makes_its_owners_calls_and_never_tells_the_key() {
    // It says all that it heard.
    let provider = Provider::new(|request, stream| {
        let answer = response(200, "x-a: sk-12345678\r\n", request);
        stream.write_all(answer.as_bytes()).unwrap();
        Then::Keep
    });
    let mut pool = pool(Duration::from_mins(1));
    let call = call_to(&format!("http://{}", provider.address), 1);
    let attempt = call.attempt;
    pool.send(NAME, call);
    let mut news = Vec::new();
    while settled(&news, attempt).is_none() {
        news.extend(wait(&mut pool));
    }
    let mut pieces = Vec::new();
    for news in &news {
        match news {
            News::Piece(piece) => pieces.extend(&piece.bytes),
            News::Settled(_, Evidence::Answered { answer, .. }) => {
                assert!(!holds_key(answer));
                let Ok(Answer::Response(response)) = Answer::decode(answer) else {
                    panic!("no response");
                };
                assert_eq!(response.header("x-a"), Some("tool:a"));
                assert_eq!(response.body, pieces);
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(!holds_key(&pieces));
    let (_, heard) = provider.heard().remove(0);
    assert!(holds_key(heard.as_bytes()));
}

/// What the lock keeps a gateway from is tested with the lock.
#[test]
fn a_gateway_is_locked_down_when_it_is_ready() {
    let _pool = ready_pool();
    let is_locked = |id: &String| {
        if cfg!(target_os = "linux") {
            let status = fs::read_to_string(format!("/proc/{id}/status"));
            status.is_ok_and(|status| status.contains("Seccomp:\t2"))
        } else {
            ps(&["eww", "-o", "command=", "-p", id]).contains("COLOSSAL_LOCKED=1")
        }
    };
    assert!(gateways().iter().any(is_locked));
}

#[test]
fn an_owner_has_one_gateway_and_shares_it_with_nobody() {
    let mut pool = pool(Duration::from_mins(1));
    assert_eq!(pool.gateway(OWNER), Some(NAME));
    let owner = BoundaryId(2);
    assert_eq!(pool.gateway(owner), None);
    let other = GatewayId(10);
    pool.start(owner, || other).unwrap();
    assert_eq!(pool.gateway(owner), Some(other));
    assert_eq!(pool.gateway(OWNER), Some(NAME));
}

#[test]
fn an_idle_gateway_ends_and_the_next_has_another_name() {
    let mut pool = pool(Duration::from_millis(50));
    assert_eq!(wait(&mut pool), [News::Ended(NAME)]);
    assert_eq!(pool.due(), None);
    let next = GatewayId(10);
    assert_eq!(pool.gateway(OWNER), None);
    assert_eq!(pool.start(OWNER, || next).unwrap(), next);
}

#[test]
fn a_stopped_call_ends_its_connection() {
    let (closed, ended) = mpsc::channel();
    let closed = Mutex::new(closed);
    let provider = Provider::new(move |_, stream| {
        let head = "HTTP/1.1 200 x\r\ncontent-length: 9\r\n\r\nhello";
        stream.write_all(head.as_bytes()).unwrap();
        let _ = stream.read(&mut [0]);
        closed.lock().unwrap().send(()).unwrap();
        Then::Close
    });
    let mut pool = pool(Duration::from_mins(1));
    let mut call = call_to(&format!("http://{}", provider.address), 1);
    call.patience.silence = Duration::from_mins(1);
    let attempt = call.attempt;
    pool.send(NAME, call);
    assert!(matches!(&*wait(&mut pool), [News::Piece(_)]));
    pool.stop(attempt);
    // It would go on for longer than this waits.
    assert_eq!(wait(&mut pool), [News::Settled(attempt, Evidence::Lost)]);
    ended.recv_timeout(LONG).unwrap();
}

#[test]
fn a_locked_gateway_resolves_names() {
    let provider = Provider::saying(response(200, "", "hello"));
    let mut pool = pool(Duration::from_mins(1));
    let port = provider.address.port();
    let call = call_to(&format!("http://localhost:{port}"), 1);
    let attempt = call.attempt;
    pool.send(NAME, call);
    let mut news = Vec::new();
    while settled(&news, attempt).is_none() {
        news.extend(wait(&mut pool));
    }
    let evidence = settled(&news, attempt);
    assert!(
        matches!(evidence, Some(Evidence::Answered { .. })),
        "{evidence:?}"
    );
}

/// Writes all of it, also on a small Mac, which hasn't room for so many answers at once and says so.
fn write_with_patience(stream: &mut TcpStream, mut rest: &[u8]) {
    while !rest.is_empty() {
        match stream.write(rest) {
            Ok(0) => panic!("the connection takes no more"),
            Ok(count) => rest = &rest[count..],
            Err(error) if error.raw_os_error() == Some(Errno::NOBUFS.raw_os_error()) => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("{error}"),
        }
    }
}

/// Together they need more than twice the memory that the gateway has for long answers.
#[test]
fn many_long_answers_at_once_all_arrive() {
    const CALLS: u16 = 200;
    open_more_files();
    let body = "x".repeat(1_000_000);
    let answer = response(200, "", &body);
    let all_open = Barrier::new(usize::from(CALLS));
    let provider = Provider::new(move |_, stream| {
        all_open.wait();
        write_with_patience(stream, answer.as_bytes());
        Then::Close
    });
    let mut pool = pool(Duration::from_mins(1));
    let end = Instant::now() + LONG;
    for place in 0..CALLS {
        let mut call = call_to(&format!("http://{}", provider.address), place);
        call.patience = Patience::default();
        pool.send(NAME, call);
        // macOS resets connections when more than 128 wait for the provider to accept them.
        while provider.heard().len() + 100 < usize::from(place) {
            assert!(pool.pump().is_empty(), "a call has ended");
            assert!(Instant::now() < end, "the calls don't arrive");
            thread::sleep(Duration::from_millis(1));
        }
    }
    let mut answers = 0;
    while answers < CALLS {
        for news in wait(&mut pool) {
            match news {
                News::Piece(_) => {}
                News::Settled(_, Evidence::Answered { answer, .. }) => {
                    assert!(answer.len() > body.len());
                    answers += 1;
                }
                other => panic!("{other:?}"),
            }
        }
    }
}
