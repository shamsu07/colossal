//! The code of the stand-in's agents. The first word of a message says what they do.

use colossal_core::{
    Body, Effect, Event, Input, Less, Limits, Message, Millis, Money, Name, NewAgent, NewCall,
    Outcome, Price, Sending, Setup, StepResult, Time, Tool, Within, limits,
};
use colossal_gateway::{Answer, Method, Request, Response};

/// What each call costs.
pub(crate) const PRICE: Money = Money(12_500_000);
/// The error of a step that ends its worker.
pub(crate) const CRASH: &str = "crash";

pub(crate) const MODEL: &str = "https://api.anthropic.com/v1/messages";
pub(crate) const BOOKING: &str = "https://bookings.example/v1/book";

/// What agents do with a message:
///
/// - `ask QUESTION` asks a person and replies with their answer
/// - `think` calls a model, and `book` a tool that may be called only once
/// - `sleep` waits for an hour
/// - `keep NAME VALUE` keeps a value, and adds it to the list `kept`
/// - `make NAME` makes a helper, `wall NAME` a boundary, and `inside NAME HELPER` a helper in that
/// - `throw` fails, `break` breaks a rule, and `crash` ends its worker
///
/// They repeat anything else.
pub(crate) fn run(inputs: &[Input]) -> StepResult {
    let input = &inputs[inputs.len() - 1];
    if let Some(said) = input.events.iter().find_map(outcome) {
        return done(Vec::new(), &said);
    }
    let texts = input.events.iter().filter_map(text);
    let text = texts.collect::<Vec<_>>().join(" and ");
    if let Some(result) = documented(&text, input) {
        return result;
    }
    let (word, rest) = text.split_once(' ').unwrap_or((&text, ""));
    let hour = Time(input.given.time.0 + 3_600_000);
    match word {
        "ask" => ask(rest, hour),
        "think" => call(MODEL),
        "book" => call(BOOKING),
        "sleep" => StepResult::Open(vec![Effect::Timer {
            tag: "nap".into(),
            at: hour,
        }]),
        "keep" => {
            let (name, value) = rest.split_once(' ').unwrap_or((rest, ""));
            keep(name, value)
        }
        "make" => done(vec![make(Within::Itself, rest)], "made"),
        "wall" => {
            let boundary = Effect::MakeBoundary {
                name: rest.into(),
                within: Within::Itself,
                limits: Limits::NONE,
            };
            done(vec![boundary], "made")
        }
        "inside" => {
            let (boundary, name) = rest.split_once(' ').unwrap_or((rest, ""));
            done(vec![make(Within::Boundary(boundary.into()), name)], "made")
        }
        "throw" => StepResult::Failed("TypeError: x is undefined".to_owned()),
        "break" => {
            let name = Name("n".repeat(limits::NAME + 1));
            done(vec![Effect::Delete { name }], "")
        }
        "crash" => StepResult::Failed(CRASH.to_owned()),
        _ => done(Vec::new(), &format!("you said: {text}")),
    }
}

/// What agents do in `docs/http.md`.
fn documented(text: &str, input: &Input) -> Option<StepResult> {
    let hour = Time(input.given.time.0 + 3_600_000);
    Some(match text {
        "Where is order 1077?" => done(Vec::new(), "It left on Monday."),
        "Order more paper." => ask("How many boxes?", hour),
        "Remember that the color is green." => keep("color", "green"),
        "Summarize the week." => call(MODEL),
        "Book the usual table." => call(BOOKING),
        _ => return None,
    })
}

fn done(effects: Vec<Effect>, reply: &str) -> StepResult {
    StepResult::Done {
        effects,
        reply: reply.into(),
    }
}

fn ask(question: &str, deadline: Time) -> StepResult {
    StepResult::Open(vec![Effect::Ask {
        tag: "it".into(),
        deadline,
        question: question.into(),
        room: 1_000,
    }])
}

fn keep(name: &str, value: &str) -> StepResult {
    let set = Effect::Set {
        name: name.into(),
        value: value.into(),
    };
    let append = Effect::Append {
        list: "kept".into(),
        item: value.into(),
    };
    done(vec![set, append], "I will.")
}

fn make(within: Within, name: &str) -> Effect {
    Effect::Make {
        within,
        new: NewAgent {
            name: name.into(),
            setup: Setup {
                program: "assistant".into(),
                limits: Limits::NONE,
            },
            text: b"hello".to_vec(),
        },
    }
}

fn call(address: &str) -> StepResult {
    let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    let request = Request {
        method: Method::Post,
        address: address.parse().expect("the addresses of tests are good"),
        headers: headers.try_into().expect("so are the headers"),
        body: br#"{"table": 4}"#.to_vec(),
    };
    StepResult::Open(vec![Effect::Call(NewCall {
        tag: "it".into(),
        tool: None,
        address: address.to_owned(),
        content: request.encode(),
        less: Less::default(),
    })])
}

fn text(event: &Event) -> Option<String> {
    match event {
        Event::Message(Message {
            body: Body::Text(text),
            ..
        }) => Some(String::from_utf8_lossy(text).into_owned()),
        Event::Message(_) | Event::Resolved { .. } | Event::Returned { .. } => None,
    }
}

fn outcome(event: &Event) -> Option<String> {
    let Event::Resolved { outcome, .. } = event else {
        return None;
    };
    Some(match outcome {
        Outcome::Answered(answer) => match Answer::decode(answer) {
            Ok(Answer::Response(response)) => view(&response.body),
            Ok(Answer::TooLong | Answer::Refused(_)) => "no answer".to_owned(),
            Err(_) => view(answer),
        },
        other => format!("it ended: {other:?}"),
    })
}

fn view(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// An answer of a provider, as its gateway passes it on.
pub(crate) fn response(body: &str) -> Vec<u8> {
    let response = Response {
        status: 200,
        headers: Vec::new(),
        body: body.into(),
    };
    Answer::Response(response).encode()
}

pub(crate) fn tool(address: &str, sending: Sending) -> Tool {
    Tool {
        address: address.parse().expect("the addresses of tests are good"),
        key: None,
        sending,
        price: Price::Fixed(PRICE),
        room: 1 << 20,
        patience: Millis(600_000),
        ask_first: false,
    }
}
