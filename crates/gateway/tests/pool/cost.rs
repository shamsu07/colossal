//! What many open calls take.

use std::process::{self, Command};
use std::sync::{Arc, Barrier};
use std::thread;

use colossal_gateway::Patience;
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

use super::*;

const CALLS: u16 = 1_000;

/// The gateway's memory in KiB and its threads.
fn gateway() -> (u64, usize) {
    let list = |args: &[&str]| {
        let output = Command::new("ps").args(args).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let own = process::id().to_string();
    let processes = list(&["-axo", "pid=,ppid=,rss=,comm="]);
    let mut lines = processes.lines().map(|line| line.split_whitespace());
    let (id, memory) = lines
        .find_map(|mut line| {
            let (id, parent, memory) = (line.next()?, line.next()?, line.next()?);
            let is_ours = parent == own && line.next()?.ends_with("gateway");
            is_ours.then(|| (id.to_owned(), memory.parse().unwrap()))
        })
        .unwrap();
    // A line for each thread, and on macOS one with titles.
    let threads = if cfg!(target_os = "linux") {
        list(&["-Lo", "lwp=", "-p", &id]).lines().count()
    } else {
        list(&["-M", "-p", &id]).lines().count() - 1
    };
    (memory, threads)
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
        pool.pump();
        thread::sleep(Duration::from_millis(5));
    }
    pool
}

#[test]
#[ignore = "a measurement"]
fn a_thousand_open_calls() {
    open_more_files();
    let [open, answer] = [1, 2].map(|_| Arc::new(Barrier::new(usize::from(CALLS) + 1)));
    let (all_open, may_answer) = (open.clone(), answer.clone());
    let provider = Provider::new(move |_, stream| {
        all_open.wait();
        may_answer.wait();
        let answer = response(200, "", "hello");
        stream.write_all(answer.as_bytes()).unwrap();
        Then::Close
    });
    let mut pool = ready_pool();
    let (before, _) = gateway();
    let began = Instant::now();
    for place in 0..CALLS {
        let mut call = call_to(&format!("http://{}", provider.address), place);
        call.patience = Patience::default();
        pool.send(NAME, call);
    }
    let waiting = thread::spawn(move || open.wait());
    while !waiting.is_finished() {
        assert!(pool.pump().is_empty());
        thread::sleep(Duration::from_millis(1));
    }
    let opened = began.elapsed();
    let (during, threads) = gateway();
    let began = Instant::now();
    answer.wait();
    let mut answers = 0;
    while answers < CALLS {
        let news = wait(&mut pool);
        let is_answer = |news: &&News| matches!(news, News::Settled(_, Evidence::Answered { .. }));
        answers += u16::try_from(news.iter().filter(is_answer).count()).unwrap();
    }
    println!(
        "{CALLS} calls: open after {opened:.0?}, answered after {:.0?}, {threads} threads, \
         {} KiB each on top of {} MiB",
        began.elapsed(),
        (during - before) / u64::from(CALLS),
        before >> 10,
    );
}
