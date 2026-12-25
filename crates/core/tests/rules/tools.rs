//! Tools: which one a call goes through, and what it may ask for.

use colossal_core::{
    AgentId, Command, Effect, GatewayId, Less, Level, Limits, Millis, Money, Name, NewAgent,
    NewCall, NoCall, Outcome, Part, Price, Record, Refusal, Sending, Task, Term, Time, Tool,
    ToolKey, find_tool, limits,
};

use crate::by_hand::{again, answered, attempt, failed, one_agent, outcomes};
use crate::scripts::{CODE, HOME, PROVIDER, ROOM, TOP, provider};
use crate::world::World;

fn at(address: &str) -> Tool {
    Tool {
        address: address.parse().unwrap(),
        ..provider()
    }
}

fn to(address: &str) -> NewCall {
    NewCall {
        tag: "it".into(),
        tool: None,
        address: address.to_owned(),
        content: b"please".to_vec(),
        less: Less {
            worst: Some(Money(5)),
            room: Some(100),
            ..Less::default()
        },
    }
}

impl World {
    fn put_tool(&mut self, name: &str, tool: Tool) {
        let (boundary, name) = (HOME, name.into());
        self.command(Command::PutTool {
            boundary,
            name,
            tool,
        })
        .unwrap();
    }

    fn remove_tool(&mut self, name: &str) {
        let (boundary, name) = (HOME, name.into());
        self.command(Command::RemoveTool { boundary, name })
            .unwrap();
    }

    /// How a call of agent 1 ends at once.
    fn refused(&self, call: NewCall) -> Outcome {
        let mut world = self.clone();
        world.opens(1, vec![Effect::Call(call)]);
        assert_eq!(world.count(|part| matches!(part, Part::Call(_))), 0);
        outcomes(&world.input(1)).remove(0)
    }
}

#[test]
fn the_address_decides_the_tool_and_a_name_where_several_fit() {
    let mut world = one_agent(Limits::NONE);
    world.put_tool("model", at("https://model.test/v1"));
    world.put_tool("cheap model", at("https://model.test/v1/small"));
    let find = |address: &str, name: Option<&str>| {
        let name = name.map(Name::from);
        let found = find_tool(&world.state, world.agent(1), address, name.as_ref());
        found.unwrap().map(|found| (found.name.0, found.owner))
    };
    let provided = Ok((PROVIDER.to_owned(), HOME));
    assert_eq!(find("https://provider.test/a?b=c", None), provided);
    let model = Ok(("model".to_owned(), HOME));
    assert_eq!(find("https://model.test/v1/large", None), model);
    let both = "https://model.test/v1/small/one";
    assert_eq!(find(both, None), Err(NoCall::SeveralTools));
    assert_eq!(find(both, Some("model")), model);
    let elsewhere = find("https://model.test/v1/large", Some("cheap model"));
    assert_eq!(elsewhere, Err(NoCall::OtherAddress));
    assert_eq!(find(both, Some("no")), Err(NoCall::UnknownTool));
    let above = find("https://model.test/v2", None);
    assert_eq!(above, Err(NoCall::NoTool));
    let bad = find("https://model.test/v1/../v2", None);
    assert!(matches!(bad, Err(NoCall::BadAddress(_))));
}

#[test]
fn a_call_without_a_tool_ends_at_once_and_its_turn_runs_again_the_same() {
    let mut world = one_agent(Limits::NONE);
    let call = to("https://elsewhere.test/");
    world.opens(1, vec![Effect::Call(call.clone())]);
    let refused = Outcome::Refused(NoCall::NoTool);
    assert_eq!(outcomes(&world.input(1))[0], refused);
    // A tool that comes later doesn't change what the turn has seen.
    world.put_tool("elsewhere", at("https://elsewhere.test/"));
    assert_eq!(outcomes(&world.input(1)), [refused]);
    world.opens(1, vec![Effect::Call(call)]);
    assert!(!world.by_id(1).is_ready());
    assert_eq!(world.boundary(HOME).spending[2].held, Money(5));
}

#[test]
fn a_call_asks_only_for_less_than_its_tool_allows() {
    let mut world = one_agent(Limits::NONE);
    let narrow = Tool {
        sending: Sending::Keyed,
        price: Price::List {
            name: "prices".into(),
            worst: Money(5),
        },
        room: 100,
        patience: Millis(1_000),
        ..at("https://narrow.test/")
    };
    world.put_tool("narrow", narrow);
    let latest = Time(world.time.0 + 1_000);
    let ask = |less| NewCall {
        less,
        ..to("https://narrow.test/")
    };
    let all = Less::default();
    let sending = Some(Sending::Repeat);
    let deadline = Some(Time(latest.0 + 1));
    for (less, term) in [
        (Less { sending, ..all }, Term::Sending),
        (
            Less {
                worst: Some(Money(6)),
                ..all
            },
            Term::Money,
        ),
        (
            Less {
                room: Some(101),
                ..all
            },
            Term::Room,
        ),
        (Less { deadline, ..all }, Term::Time),
    ] {
        let refused = Outcome::Refused(NoCall::TooMuch(term));
        assert_eq!(world.refused(ask(less)), refused);
    }

    let mut same = world.clone();
    same.opens(1, vec![Effect::Call(ask(all))]);
    let terms = same.call(attempt(&same, 1, 1, 1, 0).call).unwrap().terms;
    let found = (terms.sending, terms.worst, terms.room);
    assert_eq!(found, (Sending::Keyed, Money(5), 100));
    same.time = latest;
    same.apply(Record::Tick).unwrap();
    assert_eq!(outcomes(&same.input(1)), [Outcome::TimedOut]);
    let less = Less {
        sending: Some(Sending::Once),
        ..all
    };
    world.opens(1, vec![Effect::Call(ask(less))]);
    let once = attempt(&world, 1, 1, 1, 0);
    assert!(world.has_task(&Task::Claim(once)));
}

#[test]
fn a_fixed_price_is_what_a_call_sets_aside() {
    let mut world = one_agent(Limits::NONE);
    let price = Price::Fixed(Money(7));
    let fixed = Tool {
        price,
        ..at("https://fixed.test/")
    };
    world.put_tool("fixed", fixed);
    let refused = Outcome::Refused(NoCall::TooMuch(Term::Money));
    assert_eq!(world.refused(to("https://fixed.test/")), refused);
    let less = Less::default();
    let call = NewCall {
        less,
        ..to("https://fixed.test/")
    };
    world.opens(1, vec![Effect::Call(call)]);
    assert_eq!(world.boundary(HOME).spending[2].held, Money(7));
}

#[test]
fn a_tool_that_is_gone_or_narrower_stops_the_next_attempt() {
    let mut world = one_agent(Limits::NONE);
    world.opens(1, vec![Effect::Call(to("https://provider.test/v1"))]);
    let first = attempt(&world, 1, 1, 1, 0);
    let mut removed = world.clone();
    removed.remove_tool(PROVIDER);
    removed.settle(first, failed(0)).unwrap();
    assert!(
        !removed.by_id(1).is_ready(),
        "it is tried again in a second"
    );
    removed.passes(Millis(1_000));
    let gone = Outcome::Refused(NoCall::UnknownTool);
    assert_eq!(outcomes(&removed.input(1)), [gone]);
    assert_eq!(removed.boundary(HOME).spending[2].held, Money(0));

    let mut moved = world.clone();
    moved.put_tool(PROVIDER, at("https://other.test/"));
    moved.settle(first, colossal_core::Evidence::Lost).unwrap();
    let elsewhere = Outcome::Refused(NoCall::OtherAddress);
    assert_eq!(outcomes(&moved.input(1)), [elsewhere]);

    let once = Tool {
        sending: Sending::Once,
        ..provider()
    };
    let mut never_again = world.clone();
    never_again.put_tool(PROVIDER, once);
    never_again
        .settle(first, colossal_core::Evidence::Lost)
        .unwrap();
    let too_often = Outcome::Refused(NoCall::TooMuch(Term::Sending));
    assert_eq!(outcomes(&never_again.input(1)), [too_often]);

    // What has gone out can't be taken back, and its answer still counts.
    world.remove_tool(PROVIDER);
    world.settle(first, answered(5)).unwrap();
    let answer = Outcome::Answered(b"yes".to_vec());
    assert_eq!(outcomes(&world.input(1)), [answer]);
    assert_eq!(
        world.settle(again(first), answered(5)),
        Err(Refusal::NoAttempt)
    );
}

#[test]
fn a_once_call_is_not_claimed_when_its_tool_is_gone() {
    let mut world = one_agent(Limits::NONE);
    let mut call = to("https://provider.test/v1");
    call.less.sending = Some(Sending::Once);
    world.opens(1, vec![Effect::Call(call)]);
    let attempt = attempt(&world, 1, 1, 1, 0);
    world.remove_tool(PROVIDER);
    let gateway = GatewayId(1);
    world.apply(Record::Claim { attempt, gateway }).unwrap();
    assert!(!world.has_task(&Task::Send(attempt)));
    let gone = Outcome::Refused(NoCall::UnknownTool);
    assert_eq!(outcomes(&world.input(1)), [gone]);
    assert_eq!(world.boundary(HOME).spending[2].held, Money(0));
}

#[test]
fn an_agent_has_no_tool_of_another_boundary() {
    let mut world = one_agent(Limits::NONE);
    let address = "https://inner.test/";
    for boundary in [ROOM, TOP] {
        let (name, tool) = ("inner".into(), at(address));
        world
            .command(Command::PutTool {
                boundary,
                name,
                tool,
            })
            .unwrap();
        let refused = Outcome::Refused(NoCall::NoTool);
        assert_eq!(world.refused(to(address)), refused);
        let mut named = to(address);
        named.tool = Some("inner".into());
        let refused = Outcome::Refused(NoCall::UnknownTool);
        assert_eq!(world.refused(named), refused);
    }
    let new = NewAgent {
        id: AgentId(2),
        boundary: ROOM,
        code: CODE,
        text: vec![],
    };
    world.command(Command::MakeAgent(new)).unwrap();
    world.opens(2, vec![Effect::Call(to(address))]);
    assert!(!world.by_id(2).is_ready());
}

#[test]
fn a_boundary_takes_only_so_many_tools_that_can_be_ones() {
    let mut world = one_agent(Limits::NONE);
    let put = |name: &str, tool| Command::PutTool {
        boundary: HOME,
        name: name.into(),
        tool,
    };
    let header = |header: &str| Tool {
        key: Some(ToolKey {
            name: "secret".into(),
            header: header.into(),
        }),
        ..provider()
    };
    let long = Tool {
        room: limits::ANSWER + 1,
        ..provider()
    };
    let split = header("x-key: a\r\nhost");
    let cases = [
        put("", provider()),
        put(&"n".repeat(257), provider()),
        put("a", header("")),
        put("a", split),
        put("a", long),
    ];
    for bad in cases {
        assert_eq!(world.command(bad), Err(Refusal::BadTool));
    }
    // One is there from the start.
    for number in 1..limits::TOOLS {
        world.command(put(&number.to_string(), provider())).unwrap();
    }
    let one_more = put("one more", provider());
    assert_eq!(world.command(one_more), Err(Refusal::TooManyTools));
    world.command(put("1", provider())).unwrap();

    let bytes = world.boundary(HOME).bytes;
    let tight = Limits {
        bytes,
        ..Limits::NONE
    };
    world
        .command(Command::SetLimits {
            id: HOME,
            limits: tight,
        })
        .unwrap();
    world.remove_tool("2");
    world.command(put("2", provider())).unwrap();
    world.remove_tool("2");
    let refused = Refusal::NoRoom(Level::Boundary(HOME));
    assert_eq!(world.command(put("22", provider())), Err(refused));
}
