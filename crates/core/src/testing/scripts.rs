//! Agents' code, as functions of what the turn was given so far.

use crate::{
    AgentId, Body, BoundaryChange, BoundaryId, Build, Command, Digest, Door, Effect, Event,
    HashKey, Input, Less, Limits, Lock, Millis, Money, Name, NewAgent, NewCall, Outcome, Prefix,
    Price, Recipient, Sending, Setup, StepResult, Time, Tool, ToolKey, limits,
};

/// Code, as a function of all inputs of its turn so far. It has no other memory, so what it does
/// when its turn runs again shows whether the inputs were the same.
pub type Script = fn(&[Input]) -> StepResult;

/// What every call in these scripts may cost, and does.
pub const PRICE: Money = Money(5);
/// The outermost boundary, the one in which the agents live, and one inside that.
pub const TOP: BoundaryId = BoundaryId::OUTERMOST;
pub const HOME: BoundaryId = BoundaryId(2 << 10);
pub const ROOM: BoundaryId = BoundaryId(3 << 10);

/// Makes the ids of tests.
pub const KEY: HashKey = HashKey([7; 32]);

/// What agents run in tests, and nothing looks into. The outermost boundary has it.
pub const PROGRAM: &str = "program";

const MINUTE: u64 = 60_000;

/// What the first records of a test do: they make the boundaries, where the limits are those of
/// `HOME`, and add a program that all may run and a tool for each. The agents in `HOME` may write to
/// each other.
pub fn groundwork(limits: Limits) -> Vec<Command> {
    groundwork_in(limits, HOME, ROOM)
}

/// The same in a log with other records too, so that the boundaries get other ids. The second and the
/// third command make them.
pub fn groundwork_in(limits: Limits, home: BoundaryId, room: BoundaryId) -> Vec<Command> {
    let inside = |parent, name: &str, limits| Command::MakeBoundary {
        parent,
        name: name.into(),
        limits,
    };
    let tool = |boundary| Command::PutTool {
        boundary,
        name: PROVIDER.into(),
        tool: provider(),
    };
    vec![
        begin(),
        inside(TOP, "home", limits),
        inside(home, "room", Limits::NONE),
        put_program(TOP, PROGRAM),
        tool(TOP),
        tool(home),
        tool(room),
        Command::Boundary {
            id: home,
            change: BoundaryChange::Lock {
                door: Door::Among,
                lock: Lock::Open,
            },
        },
    ]
}

/// The secret of the first person's key.
pub const SECRET: &str = "5555555555555555555555555555555555555555555555555555555555555555";

pub fn begin() -> Command {
    Command::Begin {
        hash_key: KEY,
        limits: Limits::NONE,
        name: "first".into(),
        key: Digest::of(SECRET.as_bytes()),
    }
}

/// What an engine of this number makes of a program.
pub fn build(engine: u8) -> Build {
    Build {
        engine: Digest([engine; 32]),
        start: Digest([engine + 1; 32]),
    }
}

pub fn put_program(boundary: BoundaryId, name: &str) -> Command {
    Command::PutProgram {
        boundary,
        name: name.into(),
        build: build(0),
        text: b"let it run".to_vec(),
    }
}

/// Makes an agent.
pub fn make(agent: u64, boundary: BoundaryId, text: &str) -> Command {
    let new = new_agent(agent, text);
    Command::MakeAgent { boundary, new }
}

pub fn new_agent(agent: u64, text: &str) -> NewAgent {
    NewAgent {
        name: name(agent),
        setup: setup(PROGRAM),
        text: text.into(),
    }
}

pub fn setup(program: &str) -> Setup {
    Setup {
        program: program.into(),
        limits: Limits::NONE,
    }
}

/// Agents that tests make outside have numbers for names.
pub fn name(agent: u64) -> Name {
    Name(agent.to_string())
}

/// A message to an agent that is there.
pub fn to(boundary: BoundaryId, agent: u64, text: Vec<u8>) -> Command {
    Command::Message {
        boundary,
        name: name(agent),
        text,
        otherwise_make: None,
    }
}

/// The id of an agent that was made from outside in `HOME`.
pub fn id(agent: u64) -> AgentId {
    let prefix = Prefix::NONE.inside(KEY.number(HOME));
    KEY.agent(HOME, prefix, &name(agent))
}

/// The name of the tool that [`call`] uses.
pub const PROVIDER: &str = "provider";

/// It allows whatever a call in a test asks for.
pub fn provider() -> Tool {
    Tool {
        address: "https://provider.test/".parse().unwrap(),
        key: Some(ToolKey {
            name: "secret".into(),
            header: "x-api-key".into(),
        }),
        sending: Sending::Repeat,
        price: Price::List {
            name: "prices".into(),
            worst: Money(1_000),
        },
        room: limits::ANSWER,
        patience: Millis(60 * MINUTE),
        ask_first: false,
    }
}

/// Ends the turn with these effects, and a reply that tells how many there are.
pub fn done(effects: Vec<Effect>) -> StepResult {
    StepResult::Done {
        reply: format!("done with {}", effects.len()).into_bytes(),
        effects,
    }
}

pub fn call(tag: &str, sending: Sending, now: Time) -> Effect {
    Effect::Call(NewCall {
        tag: tag.into(),
        tool: None,
        address: "https://provider.test/v1/act".to_owned(),
        content: format!("please {tag}").into_bytes(),
        less: Less {
            sending: Some(sending),
            worst: Some(PRICE),
            room: Some(100),
            deadline: Some(Time(now.0 + 10 * MINUTE)),
        },
    })
}

/// Adds the messages of a step to the list `seen`, so that named state tells which turns were done.
pub fn seen(input: &Input) -> Vec<Effect> {
    let append = |text: &Vec<u8>| Effect::Append {
        list: "seen".into(),
        item: text.clone(),
    };
    let texts = input.events.iter().filter_map(|event| match event {
        Event::Message(message) => match &message.body {
            Body::Text(text) => Some(text),
            Body::HelperFailed(_) => None,
        },
        Event::Resolved { .. } | Event::Returned { .. } => None,
    });
    texts.map(append).collect()
}

/// Notes how each wait ended, in values that name them.
fn note_ends(input: &Input, effects: &mut Vec<Effect>) {
    for event in &input.events {
        if let Event::Resolved { tag, outcome, .. } = event {
            effects.push(Effect::Set {
                name: Name(format!("end of {}", tag.0)),
                value: format!("{outcome:?}").into_bytes(),
            });
        }
    }
}

/// Whether the turn began with something new, and not with the late end of an old wait.
fn is_asked(input: &Input) -> bool {
    let is_message = |event| matches!(event, &Event::Message(_));
    input.events.iter().any(is_message)
}

/// Books once, remembers how it went, and is done.
pub fn booker(inputs: &[Input]) -> StepResult {
    one_call(inputs, Sending::Once)
}

/// The same with a model, which may be asked again.
pub fn thinker(inputs: &[Input]) -> StepResult {
    one_call(inputs, Sending::Repeat)
}

fn one_call(inputs: &[Input], sending: Sending) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    let mut effects = seen(input);
    note_ends(input, &mut effects);
    if inputs.len() == 1 && is_asked(input) {
        effects.push(call("it", sending, input.given.time));
        return StepResult::Open(effects);
    }
    done(effects)
}

/// Asks two at once, takes the first answer and cancels the other. Then it leaves a timer behind,
/// which begins a turn of its own.
pub fn racer(inputs: &[Input]) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    let mut effects = seen(input);
    note_ends(input, &mut effects);
    if !is_asked(&inputs[0]) {
        return done(effects);
    }
    if inputs.len() == 1 {
        effects.push(call("quick", Sending::Repeat, input.given.time));
        effects.push(call("sure", Sending::Once, input.given.time));
        return StepResult::Open(effects);
    }
    effects.extend(["quick", "sure"].map(|tag| Effect::Cancel { tag: tag.into() }));
    effects.push(Effect::Timer {
        tag: "later".into(),
        at: Time(input.given.time.0 + MINUTE),
    });
    done(effects)
}

/// Agent 1 asks agent 2 and waits for its reply inside the turn. Agent 2 replies.
pub fn talker(inputs: &[Input]) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    let mut effects = seen(input);
    let received = inputs.iter().flat_map(|input| &input.events).any(|event| {
        matches!(event, Event::Resolved { outcome, .. } if matches!(outcome, Outcome::Received(_)))
    });
    let is_first = input.agent.id == id(1);
    if !is_first {
        effects.push(Effect::Send {
            to: Recipient::Agent(id(1)),
            text: format!("reply {}", input.turn.0).into_bytes(),
        });
        return done(effects);
    }
    let from_outside = inputs[0].events.iter().any(|event| {
        matches!(event, Event::Message(message)
            if matches!(message.from, crate::Origin::Outside(..)))
    });
    if inputs.len() == 1 && from_outside {
        effects.push(Effect::Send {
            to: Recipient::Agent(id(2)),
            text: format!("ask {}", input.turn.0).into_bytes(),
        });
        effects.push(Effect::Receive {
            tag: "reply".into(),
            deadline: Time(input.given.time.0 + MINUTE),
        });
        return StepResult::Open(effects);
    }
    effects.push(Effect::Set {
        name: "answered".into(),
        value: received.to_string().into_bytes(),
    });
    done(effects)
}

/// Fails on any message that says so.
pub fn picky(inputs: &[Input]) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    let effects = seen(input);
    let is_bad =
        |effect: &Effect| matches!(effect, Effect::Append { item, .. } if item.starts_with(b"bad"));
    if effects.iter().any(is_bad) {
        return StepResult::Failed("a bad message".to_owned());
    }
    done(effects)
}
