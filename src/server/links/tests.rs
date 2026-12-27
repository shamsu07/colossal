use std::path::Path;

use prost::Message as _;
use raft::eraftpb;
use rustix::event::{Timespec, poll};
use rustix::net::sockopt;
use tempfile::TempDir;

use super::super::connection::HANDSHAKE;
use super::super::testing::{certify, keys_of};
use super::*;

const PATIENCE: Duration = Duration::from_secs(20);

/// A message of about this size, which `index` tells from others.
fn message(index: u64, bytes: usize) -> Message {
    let entry = eraftpb::Entry {
        data: vec![7; bytes],
        ..eraftpb::Entry::default()
    };
    let message = eraftpb::Message {
        index,
        entries: vec![entry],
        ..eraftpb::Message::default()
    };
    Message::decode(&[vec![0], message.encode_to_vec()].concat()).unwrap()
}

/// A piece of a copy, as the node writes it.
fn piece(bytes: usize) -> Message {
    let (variant, record, place) = (6_u32, 7_u64, 0_u64);
    let content = (variant, record, place, vec![7_u8; bytes]);
    let message = Message::decode(&postcard::to_extend(&content, vec![1]).unwrap()).unwrap();
    assert!(message.is_bulk());
    message
}

/// The links of so many machines that know each other.
fn cluster(count: u16) -> (Vec<Links>, TempDir) {
    let root = tempfile::tempdir().unwrap();
    certify(root.path(), count);
    let ports: Vec<_> = (0..count)
        .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let addresses = ports.iter().map(|port| port.local_addr().unwrap());
    let addresses: BTreeMap<_, _> = (1..).map(NodeId).zip(addresses).collect();
    drop(ports);
    let open = |id| open(root.path(), id, addresses.clone());
    ((1..=count).map(open).collect(), root)
}

fn open(root: &Path, id: u16, addresses: BTreeMap<NodeId, SocketAddr>) -> Links {
    let listen = addresses[&NodeId(id)];
    Links::open(NodeId(id), listen, addresses, &keys_of(root, id)).unwrap()
}

/// What the loop does with links, once.
fn turn(links: &mut Links) -> Vec<(NodeId, Message)> {
    let mut fds: Vec<_> = links.poll_fds().collect();
    let moment = Timespec::try_from(Duration::from_millis(1)).unwrap();
    poll(&mut fds, Some(&moment)).unwrap();
    let ready: Vec<_> = fds.iter().map(|fd| !fd.revents().is_empty()).collect();
    links.woken(ready);
    let heard = links.receive(Instant::now()).into_iter();
    let heard = heard.map(|(from, word)| match word {
        Word::Node(message) => (from, message),
        Word::Live(live) => panic!("nobody said {live:?}"),
    });
    let heard = heard.collect();
    links.flush();
    heard
}

/// Takes turns until this holds.
fn until(links: &mut [Links], mut holds: impl FnMut(&mut [Links], Vec<(NodeId, Message)>) -> bool) {
    let start = Instant::now();
    loop {
        let heard = links.iter_mut().flat_map(turn).collect();
        if holds(links, heard) {
            return;
        }
        assert!(start.elapsed() < PATIENCE);
    }
}

#[test]
fn messages_arrive_whole_and_in_order_and_none_takes_more_than_its_turn() {
    let (mut links, _root) = cluster(2);
    let messages = [(1, 10), (2, 3 << 20), (3, 0)].map(|(index, bytes)| message(index, bytes));
    for message in &messages {
        links[0].tell(NodeId(2), message);
    }
    let mut heard = Vec::new();
    let mut unsent = usize::MAX;
    let mut received = 0;
    until(&mut links, |links, more| {
        heard.extend(more);
        let own = links[0].to.values().next().unwrap().connection.unsent();
        assert!(unsent == usize::MAX || unsent - own <= 300 << 10);
        unsent = own;
        if let Some(link) = links[1].from.first() {
            let now = link.connection.received();
            assert!(now.saturating_sub(received) <= 300 << 10);
            received = now;
        }
        heard.len() == messages.len()
    });
    let expected: Vec<_> = messages.into_iter().map(|it| (NodeId(1), it)).collect();
    // Nobody wants to read megabytes of difference.
    let is_right = heard == expected;
    assert!(is_right);
}

#[test]
fn a_copy_is_in_nobodys_way() {
    let (mut links, _root) = cluster(2);
    let (copy, other) = (piece(16 << 20), message(1, 0));
    links[0].tell(NodeId(2), &copy);
    links[0].tell(NodeId(2), &other);
    let mut heard = Vec::new();
    until(&mut links, |_, more| {
        heard.extend(more.into_iter().map(|(_, message)| message));
        heard.len() == 2
    });
    let is_first = heard == [other, copy];
    assert!(is_first);
}

#[test]
fn machines_that_have_nothing_for_each_other_know_that_they_are_there() {
    let (mut links, _root) = cluster(3);
    let is_there = |links: &Links, now| -> Vec<_> {
        let machines = links.machines(now);
        machines.map(|(id, _, is_there)| (id.0, is_there)).collect()
    };
    let nobody = [(1, false), (2, false), (3, false)];
    let start = Instant::now();
    assert_eq!(is_there(&links[0], start), nobody);
    until(&mut links, |links, heard| {
        assert!(heard.is_empty(), "a greeting is no message");
        links[1].greet(NodeId(2), start);
        is_there(&links[0], Instant::now()) == [(1, false), (2, true), (3, false)]
    });
    assert_eq!(links[1].next_greeting, start + GREETING);
    assert_eq!(is_there(&links[0], Instant::now() + SILENCE), nobody);
}

#[test]
fn a_machine_that_is_silent_is_given_up_and_reached_again() {
    let (mut links, _root) = cluster(2);
    links[0].tell(NodeId(2), &message(1, 0));
    until(&mut links, |_, heard| !heard.is_empty());

    let later = Instant::now() + SILENCE;
    links[0].heard.insert(NodeId(2), later);
    links[0].watch_own(later);
    assert_eq!(links[0].to.len(), 1);
    links[0].heard.clear();
    links[0].watch_own(later);
    assert!(links[0].to.is_empty());

    links[0].tell(NodeId(2), &message(2, 0));
    assert!(links[0].to.is_empty(), "a moment has to pass");
    links[0].begun.clear();
    links[0].tell(NodeId(2), &message(3, 0));
    until(&mut links, |_, heard| heard == [(NodeId(1), message(3, 0))]);
}

#[test]
fn a_machine_that_isnt_there_holds_up_nobody() {
    let (mut links, _root) = cluster(3);
    links.pop();
    links[0].tell(NodeId(3), &message(1, 0));
    links[0].tell(NodeId(2), &message(2, 0));
    until(&mut links, |_, heard| heard == [(NodeId(1), message(2, 0))]);
    until(&mut links, |links, _| links[0].to.len() == 1);
    assert!(links[0].troubles.contains_key(&NodeId(3)));
}

#[test]
fn trouble_with_a_machine_is_told_in_plain_words() {
    let mut troubles = BTreeMap::new();
    let machine = (NodeId(3), "192.0.2.3:7400".parse().unwrap());
    let refused = io::Error::from(ErrorKind::ConnectionRefused);
    assert!(report(&mut troubles, machine, Err(refused)));
    assert_eq!(troubles[&NodeId(3)], "nobody listens there");
}

#[test]
fn a_machine_listens_where_it_is_told_and_not_where_the_others_find_it() {
    let root = tempfile::tempdir().unwrap();
    certify(root.path(), 2);
    let ports = [(); 2].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
    let [one, two] = ports.map(|port| port.local_addr().unwrap());
    // As behind a router, whose address is none of the machine's own.
    let router: SocketAddr = "192.0.2.1:7000".parse().unwrap();
    let open = |id, listen, first| {
        let addresses = BTreeMap::from([(NodeId(1), first), (NodeId(2), two)]);
        Links::open(NodeId(id), listen, addresses, &keys_of(root.path(), id))
    };
    let mut links = [open(1, one, router).unwrap(), open(2, two, one).unwrap()];
    links[0].tell(NodeId(2), &message(1, 0));
    links[1].tell(NodeId(1), &message(2, 0));
    let mut all = Vec::new();
    until(&mut links, |_, heard| {
        all.extend(heard);
        all.len() == 2
    });

    let taken = open(1, one, router).err().unwrap().to_string();
    assert!(taken.contains(&one.to_string()), "{taken}");
}

#[test]
fn only_the_latest_connections_of_a_machine_are_kept() {
    let (mut links, _root) = cluster(2);
    let mut old = Vec::new();
    for index in 0..7 {
        links[0].tell(NodeId(2), &message(index, 0));
        until(&mut links, |_, heard| {
            heard == [(NodeId(1), message(index, 0))]
        });
        old.push(std::mem::take(&mut links[0].to));
        links[0].begun.clear();
    }
    assert_eq!(links[1].from.len(), MOST_FROM_ONE);
}

#[test]
fn whoever_never_says_who_it_is_has_to_go() {
    let (mut links, _root) = cluster(1);
    let address = links[0].addresses[&NodeId(1)];
    let strangers: Vec<_> = (0..=MOST_STRANGERS)
        .map(|_| TcpStream::connect(address).unwrap())
        .collect();
    until(&mut links, |links, _| links[0].from.len() == MOST_STRANGERS);
    turn(&mut links[0]);
    assert_eq!(links[0].from.len(), MOST_STRANGERS);
    links[0].receive(Instant::now() + HANDSHAKE);
    until(&mut links, |links, _| links[0].from.len() == 1);
    drop(strangers);
}

#[test]
fn someone_who_comes_and_goes_keeps_nobody_out() {
    let (mut links, _root) = cluster(2);
    let address = links[1].addresses[&NodeId(2)];
    for _ in 0..20 {
        let stream = TcpStream::connect(address).unwrap();
        // Closed like this, the other end hears of it at once.
        sockopt::set_socket_linger(&stream, Some(Duration::ZERO)).unwrap();
    }
    links[0].tell(NodeId(2), &message(1, 0));
    let start = Instant::now();
    until(&mut links, |_, heard| heard == [(NodeId(1), message(1, 0))]);
    assert!(links[1].closed_until < start);
}
