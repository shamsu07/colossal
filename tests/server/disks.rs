//! Machines whose disks die while there is work.

use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use colossal_node::is_new;

use super::Test;
use super::machines::{Machines, PATIENCE};
use super::people::People;
use super::provider::{
    AGAIN, ANSWER, ONCE, UNKNOWN, asked, begin, ends, program, put_all, slow_provider,
};

pub(crate) const TESTS: &[Test] = tests![every_disk_dies_once_and_nothing_is_lost_or_done_twice];

/// How long there is work before a disk dies, and while it is away.
const WHILE: Duration = Duration::from_millis(1_500);

/// Puts an empty disk in the place of what a machine had.
fn lose_disk(machines: &mut Machines, id: u16) {
    machines.kill(id);
    fs::remove_dir_all(machines.data(id)).unwrap();
    fs::create_dir(machines.data(id)).unwrap();
}

fn every_disk_dies_once_and_nothing_is_lost_or_done_twice() {
    let provider = slow_provider();
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    let mut work = |machines: &mut Machines, people: &mut People, is_over: &dyn Fn() -> bool| {
        let start = Instant::now();
        while start.elapsed() < WHILE || !is_over() {
            assert!(start.elapsed() < PATIENCE, "it isn't filled");
            begin(machines, people, &mut agents, ONCE);
            begin(machines, people, &mut agents, AGAIN);
            people.go_on(machines, Duration::from_millis(10));
            thread::sleep(Duration::from_millis(10));
        }
    };
    // One of them leads.
    for id in machines.all() {
        work(&mut machines, &mut people, &|| true);
        lose_disk(&mut machines, id);
        work(&mut machines, &mut people, &|| true);
        machines.begin(id);
        let data = machines.data(id);
        work(&mut machines, &mut people, &|| !is_new(&data).unwrap());
    }
    people.wait(&mut machines);
    let ends = ends(&mut machines, &mut people, &agents);
    let asked = asked(&provider);
    for (agents, ends) in agents.chunks(2).zip(ends.chunks(2)) {
        assert!(
            [ANSWER, UNKNOWN].contains(&&*ends[0]),
            "{agents:?}: {ends:?}"
        );
        assert!(asked.get(&agents[0]).is_none_or(|times| *times == 1));
        assert_eq!(ends[1], ANSWER, "{agents:?}");
    }
}
