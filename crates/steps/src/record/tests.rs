use colossal_core::{
    AgentId, BoundaryChange, Command, Less, Limits, Millis, Money, Name, NewCall, NoCall, Price,
    Sending, Tool, ToolKey, find_tool, helper_id,
};
use colossal_gateway::{Method, Request};
use colossal_worker::Content;

use super::*;
use crate::prices::{PRICE_LIST, listed};
use crate::testing::{HOME, World};

const WORST: Money = Money(3_000_000_000);

fn tool(address: &str, price: Price) -> Tool {
    Tool {
        address: address.parse().unwrap(),
        key: Some(ToolKey {
            name: "secret".into(),
            header: "x-api-key".into(),
        }),
        sending: Sending::Repeat,
        price,
        room: 1 << 20,
        patience: Millis(60_000),
    }
}

fn by_list(name: &str) -> Price {
    Price::List {
        name: name.into(),
        worst: WORST,
    }
}

/// A world with tools, and an agent in it.
struct Office {
    world: World,
    agent: AgentRef,
    program: Name,
    prices: Prices,
}

impl Office {
    fn new() -> Self {
        let mut world = World::new(1, Limits::NONE);
        let crm = "https://crm.example/v1";
        world.put_tool(HOME, "crm", tool(crm, Price::Fixed(Money(5))));
        let models = "https://api.anthropic.com/";
        world.put_tool(HOME, "claude", tool(models, by_list(PRICE_LIST)));
        world.put_tool(HOME, "spare", tool(models, by_list("another")));
        let program = world.add_program(colossal_core::Digest([0; 32]), "a program");
        let agent = world.make_agent("boss", &program, "1");
        let prices = listed();
        Self {
            world,
            agent,
            program,
            prices,
        }
    }

    fn asking(&self) -> Asking<'_> {
        Asking {
            rows: &self.world.state,
            agent: self.agent,
            boundary: HOME,
            program: &self.program,
            prices: &self.prices,
        }
    }

    fn open(&self, asked: Vec<Asked>) -> StepResult {
        let status = Status::Open;
        self.asking().result(Outcome { status, asked }).unwrap()
    }

    fn effect(&self, asked: Asked) -> Effect {
        match self.open(vec![asked]) {
            StepResult::Open(effects) => effects.into_iter().next().unwrap(),
            other => panic!("{other:?}"),
        }
    }

    fn call(&self, url: &str, headers: &[(&str, &str)], body: &str) -> NewCall {
        let content = Content::Text(body.to_owned());
        match self.effect(call(url, "POST", headers, content)) {
            Effect::Call(call) => call,
            other => panic!("{other:?}"),
        }
    }

    /// Why the core won't let this call out.
    fn refusal(&self, call: &NewCall) -> Option<NoCall> {
        let tool = call.tool.as_ref();
        let found = find_tool(&self.world.state, self.agent, &call.address, tool);
        found.unwrap().err()
    }
}

fn call(url: &str, method: &str, headers: &[(&str, &str)], content: Content) -> Asked {
    let headers = headers.iter();
    Asked::Call {
        tag: "t".into(),
        request: colossal_worker::Request {
            method: method.to_owned(),
            url: url.to_owned(),
            headers: headers
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            content,
        },
        less: Less::default(),
    }
}

fn request(call: &NewCall) -> Request {
    Request::decode(&call.content).unwrap()
}

#[test]
fn a_call_goes_to_the_tool_whose_key_it_asks_for() {
    let office = Office::new();
    let url = "https://api.anthropic.com/v1/messages";
    for (headers, tool) in [
        (&[("x-api-key", "tool:claude")][..], Some("claude")),
        (
            &[("a", "b"), ("authorization", "Bearer tool:spare")],
            Some("spare"),
        ),
        (&[("a", "b")], None),
    ] {
        let call = office.call(url, headers, "{}");
        assert_eq!(call.tool, tool.map(Name::from));
        assert_eq!(call.address, url);
        assert_eq!(request(&call).address.to_string(), url);
        assert_eq!(request(&call).method, Method::Post);
        assert_eq!(request(&call).body, b"{}");
    }
}

#[test]
fn an_address_below_a_tool_is_the_one_that_the_tool_has_now() {
    let mut office = Office::new();
    let address = |office: &Office, url: &str| {
        let call = office.call(url, &[], "");
        assert_eq!(call.tool, Some("crm".into()));
        (call.address.clone(), office.refusal(&call))
    };
    for (url, resolved) in [
        (
            "tool:crm/customers/42?full=1",
            "https://crm.example/v1/customers/42?full=1",
        ),
        ("tool:crm", "https://crm.example/v1"),
        ("tool:crm?full=1", "https://crm.example/v1?full=1"),
    ] {
        assert_eq!(address(&office, url), (resolved.to_owned(), None));
    }
    // There is no way up, or to another server.
    for url in [
        "tool:crm/../admin",
        "tool:crm/a/..",
        "tool:crm//other.example",
    ] {
        let (_, refusal) = address(&office, url);
        assert!(matches!(refusal, Some(NoCall::BadAddress(_))), "{url}");
    }
    let moved = tool("https://new.example/", Price::Fixed(Money(5)));
    office.world.put_tool(HOME, "crm", moved);
    let resolved = "https://new.example/customers".to_owned();
    assert_eq!(address(&office, "tool:crm/customers"), (resolved, None));
}

#[test]
fn an_address_below_a_tool_is_known_where_the_tool_was_handed_down() {
    let mut office = Office::new();
    let mail = tool("https://mail.example/", Price::Fixed(Money(5)));
    office.world.put_tool(BoundaryId::OUTERMOST, "mail", mail);
    let refusal = |office: &Office| {
        let call = office.call("tool:mail/send", &[], "");
        office.refusal(&call)
    };
    assert_eq!(refusal(&office), Some(NoCall::UnknownTool));
    let change = BoundaryChange::Hand("mail".into());
    let hand = Command::Boundary { id: HOME, change };
    office.world.command(hand).unwrap();
    assert_eq!(refusal(&office), None);
}

#[test]
fn a_tool_that_the_agent_does_not_have_is_refused_by_the_core() {
    let office = Office::new();
    let crm = "https://crm.example/v1";
    for (url, headers, refusal) in [
        ("tool:mail/send", &[][..], NoCall::UnknownTool),
        ("tool:", &[], NoCall::UnknownTool),
        (crm, &[("x-api-key", "tool:mail")], NoCall::UnknownTool),
        (crm, &[("x-api-key", "tool:claude")], NoCall::OtherAddress),
        ("https://mail.example/", &[], NoCall::NoTool),
    ] {
        let call = office.call(url, headers, "");
        assert_eq!(office.refusal(&call), Some(refusal), "{url}");
    }
    let call = office.call("ftp://crm.example/v1", &[], "");
    assert!(matches!(office.refusal(&call), Some(NoCall::BadAddress(_))));
}

#[test]
fn the_price_list_says_what_a_call_can_cost_if_the_tool_goes_by_it() {
    let office = Office::new();
    let url = "https://api.anthropic.com/v1/messages";
    let worst = |tool: &str, body: &str| {
        let key = format!("tool:{tool}");
        office.call(url, &[("x-api-key", &key)], body).less.worst
    };
    let body = r#"{"model":"claude-fable-5-2","max_tokens":1000,"messages":[]}"#;
    let quoted = worst("claude", body).unwrap();
    assert!((Money(1)..WORST).contains(&quoted), "{quoted:?}");
    // The tool's own worst case counts for what isn't known.
    assert_eq!(worst("claude", r#"{"model":"unheard of"}"#), None);
    assert_eq!(worst("spare", body), None);
    assert_eq!(office.call("tool:crm/a", &[], body).less.worst, None);
}

#[test]
fn headers_are_those_of_fetch_in_node_without_the_ones_of_the_connection() {
    let office = Office::new();
    let headers = |headers: &[(&str, &str)]| {
        let call = office.call("tool:crm", headers, "");
        Vec::<(String, String)>::from(request(&call).headers)
    };
    let owned = |headers: &[(&str, &str)]| -> Vec<(String, String)> {
        let pairs = headers.iter();
        pairs
            .map(|(name, value)| ((*name).into(), (*value).into()))
            .collect()
    };
    let usual = [("accept", "*/*"), ("user-agent", "node")];
    let of_frameworks = [("connection", "keep-alive"), ("content-length", "9")];
    assert_eq!(headers(&of_frameworks), owned(&usual));
    let own = [
        ("user-agent", "mine"),
        ("accept", "text/html"),
        ("a", "1"),
        ("a", "2"),
    ];
    assert_eq!(headers(&own), owned(&own));
}

#[test]
fn a_request_that_no_call_can_be_fails_the_turn_with_its_reason() {
    let office = Office::new();
    let text = || Content::Text(String::new());
    for (asked, reason) in [
        (
            call("https://a.b/", "TRACE", &[], text()),
            "no call can have the method \"TRACE\", in a call to https://a.b/",
        ),
        (
            call("https://a.b/", "GET", &[("a", "\u{fc}")], text()),
            "the header a has a value over 8 KB, or with other characters than plain ones, in a call to https://a.b/",
        ),
        (
            call("https://a.b/", "PUT", &[], Content::Base64("?".to_owned())),
            "the body isn't base64, in a call to https://a.b/",
        ),
    ] {
        let fine = Asked::Effect(Effect::Delete { name: "v".into() });
        let failed = StepResult::Failed(reason.to_owned());
        assert_eq!(office.open(vec![fine, asked]), failed);
    }
}

#[test]
fn a_helper_is_made_told_and_ended_by_its_name() {
    let office = Office::new();
    let helper = |name: &str, program: Option<&str>, within: Option<&str>| {
        Asked::Make(Helper {
            name: name.to_owned(),
            program: program.map(str::to_owned),
            within: within.map(str::to_owned),
            text: b"go".to_vec(),
        })
    };
    let make = |program: &Name, within| Effect::Make {
        within,
        new: NewAgent {
            name: "h".into(),
            setup: Setup {
                program: program.clone(),
                limits: Limits::NONE,
            },
            text: b"go".to_vec(),
        },
    };
    assert_eq!(
        office.effect(helper("h", None, None)),
        make(&office.program, Within::Itself)
    );
    let within = Within::Boundary("b".into());
    assert_eq!(
        office.effect(helper("h", Some("p"), Some("b"))),
        make(&"p".into(), within)
    );
    let text = b"1".to_vec();
    let send = |to: String, id| {
        let asked = Asked::Send {
            to,
            text: text.clone(),
        };
        let send = Effect::Send {
            to: id,
            text: text.clone(),
        };
        assert_eq!(office.effect(asked), send);
    };
    let id = helper_id(&office.world.state, office.agent, &"h".into()).unwrap();
    send("h".to_owned(), id);
    send("000000000000000000000000000000B1".to_owned(), AgentId(0xb1));
    for name in ["b1", "", "+00000000000000000000000000000b1"] {
        let helper = helper_id(&office.world.state, office.agent, &name.into()).unwrap();
        send(name.to_owned(), helper);
    }
    let end = |name: Option<&str>| {
        let name = name.map(str::to_owned);
        office.effect(Asked::End { name })
    };
    assert_eq!(end(Some("h")), Effect::EndHelper { name: "h".into() });
    assert_eq!(end(None), Effect::End);
}

#[test]
fn the_end_of_a_turn_is_told_as_it_is() {
    let office = Office::new();
    let result = |status| {
        let asked = vec![Asked::Effect(Effect::Delete { name: "v".into() })];
        office.asking().result(Outcome { status, asked }).unwrap()
    };
    let done = |reply: &str| StepResult::Done {
        effects: vec![Effect::Delete { name: "v".into() }],
        reply: reply.into(),
    };
    assert_eq!(result(Status::Done(Some("[1]".to_owned()))), done("[1]"));
    assert_eq!(result(Status::Done(None)), done(""));
    let StepResult::Failed(reason) = result(Status::Failed("\u{e9}".repeat(2_000))) else {
        panic!("not failed");
    };
    assert_eq!(reason, "\u{e9}".repeat(limits::REASON / 2));
}
