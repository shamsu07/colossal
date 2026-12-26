//! The real engine, with programs in JavaScript. `engine/README.md` says how to build it.

use std::fs;
use std::path::Path;

use colossal_core::Micros;
use colossal_worker::{Asked, Compiled, Content, Crash, End, Limits, Start, Status, Task, compile};

use crate::world::{PROGRAM, World, job, ran, start, turn};

/// A program that does what its message says.
const PROGRAM_TEXT: &str = r#"
const { agent } = process.getBuiltinModule("colossal");
agent(async (message, { state }) => {
  switch (message) {
    case "loop": for (;;);
    case "allocate": { const all = []; for (;;) all.push(new Uint8Array(1 << 20).fill(1)); }
    case "recurse": { const dig = () => 1 + dig(); return dig(); }
    case "too much": state.set("big", "x".repeat(20 << 20)); return "asked";
    case "long": return "x".repeat(20 << 20);
    case "wordy": throw new Error("x".repeat(20 << 20));
    case "throw": throw new Error("not today");
    case "call": return (await fetch("https://a.example/b", { method: "POST", body: "c" })).status;
    default: return message;
  }
});
"#;

pub(crate) struct JavaScript {
    pub(crate) world: World,
}

pub(crate) fn built(file: &str) -> Vec<u8> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/target");
    fs::read(folder.join(file)).unwrap()
}

impl JavaScript {
    pub(crate) fn new(processors: usize) -> Self {
        let compiled: Compiled = compile(&built("engine.wasm")).unwrap();
        let world = World::of(&compiled, Path::new(PROGRAM), processors, "{}");
        Self { world }
    }

    pub(crate) fn load(&mut self, program: String) -> Start {
        let adapter = String::from_utf8(built("adapter.js")).unwrap();
        let scripts = vec![adapter, program];
        let mut load = job(1, &self.world.blank, Task::Load(scripts));
        load.limits = Limits {
            memory: 256 << 20,
            time: Micros(10_000_000),
        };
        match self.world.run(load).end {
            End::Loaded(memory) => start(&memory),
            other => panic!("{other:?}"),
        }
    }
}

pub(crate) fn message(body: &str) -> String {
    format!(
        r#"{{"left":{{}},"turn":{{"number":1,"values":{{}},"lists":{{}},"complete":true}},"message":{{"body":"{body}"}}}}"#
    )
}

#[test]
#[ignore = "needs the engine to be built"]
fn javascript_that_does_harm_stops_only_itself() {
    let mut js = JavaScript::new(4);
    let program = js.load(PROGRAM_TEXT.to_owned());
    let mut run = |boundary, message: &str| {
        let task = turn(&[], &[&self::message(message)]);
        js.world.run(job(boundary, &program, task)).end
    };
    for _ in 0..3 {
        assert!(matches!(run(1, "loop"), End::Crashed(Crash::OverTime)));
        // The engine turns these into errors of the program, so they only fail its turn.
        for message in ["allocate", "recurse", "throw", "too much", "long", "wordy"] {
            let end = run(1, message);
            let is_failed =
                matches!(&end, End::Ran(ran) if matches!(ran.outcome.status, Status::Failed(_)));
            assert!(is_failed, "{message}: {end:?}");
        }
        let End::Ran(good) = run(2, "good") else {
            panic!()
        };
        assert_eq!(
            good.outcome.status,
            Status::Done(Some(r#""good""#.to_owned()))
        );
    }
}

#[test]
#[ignore = "needs the engine to be built"]
fn a_turn_in_javascript_goes_on_from_its_saved_answers() {
    let mut js = JavaScript::new(1);
    let program = js.load(PROGRAM_TEXT.to_owned());
    let call = message("call");
    let first = js.world.run(job(1, &program, turn(&[], &[&call])));
    let first = ran(first);
    let [Asked::Call { tag, request, .. }] = &first.outcome.asked[..] else {
        panic!("{first:?}");
    };
    assert_eq!((&tag.0[..], &request.method[..]), (r#"{"call":1}"#, "POST"));
    assert_eq!(request.content, Content::Text("c".to_owned()));

    let Task::Run(mut next) = turn(&[], &[&call]) else {
        unreachable!()
    };
    next.past.push((next.next.clone(), first.digest));
    let answer = r#"{"left":{},"call":{"tag":1,"status":204,"headers":[],"body":""}}"#;
    next.next.events = vec![answer.to_owned()];
    let second = ran(js.world.run(job(1, &program, Task::Run(next))));
    assert_eq!(second.outcome.status, Status::Done(Some("204".to_owned())));
}

#[test]
#[ignore = "needs the engine to be built"]
fn an_agent_that_begins_with_much_memory_fits() {
    let mut js = JavaScript::new(1);
    let text = String::from_utf8(built("deep-research.js")).unwrap();
    let program = js.load(text);
    // The limit is far below that, since it counts what the program adds.
    let step = job(1, &program, turn(&[], &[&message("why?")]));
    let asked = ran(js.world.run(step)).outcome.asked;
    assert!(!asked.is_empty());
}
