use std::collections::BTreeSet;
use std::ops::Range;
use std::{io, iter};

use colossal_core::testing::scripts::{HOME, ROOM, done, put_program};
use colossal_core::{
    AgentId, AgentRef, Attempt, BoundaryChange, BoundaryId, CallName, Command, Effect, EffectId,
    Key, Limits, RecordNumber, Row, Rows, StepNumber, StepResult, Time, TurnNumber, Within,
};
use colossal_door::{Code, Page, Path, Question, view};
use serde_json::{Value, json};

use super::testing::{NOW, World, asks};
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

/// Rows on a disk that takes a millisecond for each.
struct Slow<'a>(&'a dyn Rows);

impl Rows for Slow<'_> {
    fn get(&self, key: &Key) -> io::Result<Option<Row>> {
        thread::sleep(Duration::from_millis(1));
        self.0.get(key)
    }

    fn scan(&self, keys: Range<&Key>) -> Box<dyn Iterator<Item = io::Result<(Key, Row)>> + '_> {
        let rows = self.0.scan(keys);
        Box::new(rows.inspect(|_| thread::sleep(Duration::from_millis(1))))
    }

    fn put(&mut self, _: Key, _: Row) -> io::Result<()> {
        unreachable!("the desk only reads")
    }

    fn delete(&mut self, _: &Key) -> io::Result<()> {
        unreachable!("the desk only reads")
    }
}

fn ask(world: &World, rows: &dyn Rows, place: &str, question: Question) -> serde_json::Value {
    serde_json::from_slice(&shown(world, rows, place, question)).unwrap()
}

fn shown(world: &World, rows: &dyn Rows, place: &str, question: Question) -> Vec<u8> {
    let place: Path = place.parse().unwrap();
    let answer = questions::answer(rows, &world.visitor(), &place, question);
    let Ok(Reaction::Answer(Answer::Found(Json(json)))) = answer else {
        panic!("there is an answer");
    };
    json
}

/// The names of the agents on each page, until there is no next one.
fn pages(world: &World, name: &str, question: fn(Page) -> Question) -> Vec<Vec<String>> {
    let mut after = None;
    let mut pages = Vec::new();
    loop {
        let page = Page { after, limit: 100 };
        let page = ask(world, &Slow(world.rows()), "home", question(page));
        let names = page["items"].as_array().unwrap().iter();
        let names = names.map(|item| item[name].as_str().unwrap().to_owned());
        pages.push(names.collect());
        let Some(next) = page["next"].as_str() else {
            return pages;
        };
        after = Some(next.to_owned());
    }
}

#[test]
fn a_slow_disk_makes_pages_shorter_and_loses_nothing() {
    const AGENTS: usize = 40;
    let directory = tempfile::tempdir().unwrap();
    let mut world = World::new(directory.path());
    for number in 0..AGENTS {
        let agent = world.agent(number as u64, HOME);
        world.step(agent, asks(1, 10));
    }
    for (name, question) in [
        ("name", Question::Agents as fn(Page) -> Question),
        ("agent", Question::Stuck),
    ] {
        let pages = pages(&world, name, question);
        assert!(pages.len() > 1, "a page takes as long as all agents");
        assert!(pages.len() <= AGENTS / 8 + 1, "a page is worth nothing");
        let all: Vec<_> = pages.concat();
        assert_eq!(all.len(), AGENTS);
        assert_eq!(BTreeSet::from_iter(&all).len(), AGENTS);
    }
}

#[test]
fn a_look_at_a_program_among_many_versions_takes_many_turns() {
    const VERSIONS: usize = 200;
    let directory = tempfile::tempdir().unwrap();
    let mut world = World::new(directory.path());
    for number in 0..VERSIONS {
        for name in ["it", "another"] {
            let mut put = put_program(HOME, name);
            if let Command::PutProgram { text, .. } = &mut put {
                *text = number.to_string().into_bytes();
            }
            world.outside(put);
        }
    }
    let rows = Slow(world.rows());
    let question = Question::Program("it".into());
    let place = "home".parse().unwrap();
    let mut reaction = questions::answer(&rows, &world.visitor(), &place, question);
    let mut turns = 1;
    while let Ok(Reaction::GoOn(_, next)) = reaction {
        reaction = next(&rows, &world.visitor());
        turns += 1;
    }
    assert!(turns > 2 * VERSIONS / 32, "{turns} turns");
    let Ok(Reaction::Answer(Answer::Found(Json(json)))) = reaction else {
        panic!("there is an answer");
    };
    let shown: view::Versions = serde_json::from_slice(&json).unwrap();
    let versions: Vec<_> = shown.versions.iter().map(|it| it.version).collect();
    let current = Some(&shown.program.version);
    assert_eq!((versions.len(), versions.last()), (100, current));
    assert!(versions.is_sorted());
}

#[test]
fn a_page_of_long_items_ends_early() {
    let directory = tempfile::tempdir().unwrap();
    let mut world = World::new(directory.path());
    let agent = world.agent(1, HOME);
    let item = Effect::Append {
        list: "list".into(),
        item: format!("{:?}", "x".repeat(MB / 10)).into_bytes(),
    };
    world.step(agent, done(vec![item; 70]));
    let list = Question::Items {
        agent: "1".into(),
        list: "list".into(),
        from: 0,
        limit: 100,
    };
    let shown = ask(&world, world.rows(), "home", list);
    assert_eq!(shown["items"].as_array().unwrap().len(), 10);
}

#[test]
fn an_agent_that_asks_much_is_shown_in_part() {
    let directory = tempfile::tempdir().unwrap();
    let mut world = World::new(directory.path());
    let agent = world.agent(1, HOME);
    world.step(agent, asks(70, MB / 10));
    let shown = ask(&world, world.rows(), "home", Question::Agent("1".into()));
    assert_eq!(shown["waits"].as_array().unwrap().len(), 10);
}

#[test]
fn a_long_question_is_cut_among_others_and_whole_by_its_name() {
    let directory = tempfile::tempdir().unwrap();
    let mut world = World::new(directory.path());
    let agent = world.agent(1, HOME);
    let text = |world: &World, question| {
        String::from_utf8(shown(world, world.rows(), "home", question)).unwrap()
    };
    let ask = |tag: &str, question: &str| Effect::Ask {
        tag: tag.into(),
        deadline: Time(NOW.0 + 60_000),
        question: question.into(),
        room: 1_000,
    };
    let short = format!(r#"{{"b":"{}","a":1}}"#, "ü".repeat(2_000));
    let long = format!(r#"{{"b":"{}","a":1}}"#, "ü".repeat(2_100));
    let step = StepResult::Open(vec![ask("short", &short), ask("long", &long)]);
    world.step(agent, step);
    let agent = text(&world, Question::Agent("1".into()));
    assert!(agent.contains(&format!(r#""text":{short}}}"#)), "{agent}");
    let agent: serde_json::Value = serde_json::from_str(&agent).unwrap();
    let start: String = long.chars().take(1_000).collect();
    assert_eq!(agent["waits"][1]["text"], format!("{start}…"));
    assert_eq!(agent["waits"][1]["cut"], true);

    let name = agent["waits"][1]["question"].as_str().unwrap();
    let whole = text(&world, Question::Asked(name.parse().unwrap()));
    assert!(whole.contains(&format!(r#""text":{long},"#)), "{whole}");
}

#[test]
fn what_an_agent_keeps_that_is_no_json_is_shown_as_a_string() {
    let directory = tempfile::tempdir().unwrap();
    let mut world = World::new(directory.path());
    let agent = world.agent(1, HOME);
    let set = Effect::Set {
        name: "it".into(),
        value: b"no JSON \xff".to_vec(),
    };
    world.step(agent, done(vec![set]));
    let value = Question::Value {
        agent: "1".into(),
        value: "it".into(),
    };
    let shown = ask(&world, world.rows(), "home", value);
    assert_eq!(shown["value"], "no JSON \u{fffd}");
}

#[test]
fn a_boundary_says_which_one_has_to_go_on_first() {
    let directory = tempfile::tempdir().unwrap();
    let mut world = World::new(directory.path());
    let paused = |world: &World, place| {
        let boundary = ask(world, world.rows(), place, Question::Boundary);
        (boundary["state"].clone(), boundary["paused"].clone())
    };
    let change = |id, change| Command::Boundary { id, change };
    assert_eq!(paused(&world, "home/room"), ("running".into(), Value::Null));
    world.outside(change(ROOM, BoundaryChange::Pause));
    let room = json!({"in": "home/room"});
    assert_eq!(paused(&world, "home/room"), ("paused".into(), room));
    assert_eq!(paused(&world, "home"), ("running".into(), Value::Null));
    world.outside(change(BoundaryId::OUTERMOST, BoundaryChange::Pause));
    assert_eq!(paused(&world, "home/room"), ("paused".into(), json!({})));
    assert_eq!(paused(&world, "home"), ("running".into(), json!({})));
    assert_eq!(paused(&world, ""), ("paused".into(), json!({})));
    let page = Page {
        after: None,
        limit: 100,
    };
    let list = ask(&world, world.rows(), "home", Question::Boundaries(page));
    assert_eq!(list["items"][0]["paused"], json!({}));
}

#[test]
fn nobody_changes_from_outside_what_an_agent_made() {
    let directory = tempfile::tempdir().unwrap();
    let mut world = World::new(directory.path());
    let agent = world.agent(1, ROOM);
    world.step(
        agent,
        done(vec![Effect::MakeBoundary {
            name: "yard".into(),
            within: Within::Itself,
            limits: Limits::NONE,
        }]),
    );
    let made = Key::Agent(agent, colossal_core::Part::Boundary("yard".into()));
    let Some(Row::Made(yard)) = world.rows().get(&made).unwrap() else {
        panic!("the boundary is there");
    };
    let command = Command::MakeBoundary {
        parent: yard,
        name: "inside".into(),
        limits: Limits::NONE,
    };
    let submission = Submission {
        request: world.request(),
        command,
    };
    let refusal = dry::refusal(world.rows(), submission, NOW)
        .unwrap()
        .unwrap();
    let about = About {
        place: Path::default(),
        name: "inside".into(),
    };
    let stop = visitor::refuse(world.rows(), Caller::FIRST, refusal, &about);
    let visitor::Stop::Problem(problem) = stop else {
        panic!("the rows can be read");
    };
    assert_eq!(problem.code, Code::MadeByAgent);
}
