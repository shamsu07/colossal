//! Tools that ask a person first, by 3.7 of the design: the yes names the very request, is for one call,
//! and ends.

use colossal_core::{
    Call, CallName, CallState, Command, Decision, Digest, Effect, Evidence, GatewayId, Key, Less,
    Limits, Millis, Money, NewCall, NoCall, Outcome, Part, Record, Refusal, Row, Sending, Tool,
    ToolRequest, Verdict,
};

use crate::by_hand::{answered, attempt, failed, one_agent, outcomes};
use crate::scripts::HOME;
use crate::tools::{at, to};
use crate::world::World;

const YES: Verdict = Verdict::Yes {
    lasts: Millis(60_000),
};

fn asks() -> Tool {
    Tool {
        ask_first: true,
        ..at("https://bank.test/")
    }
}

/// Agent 1 has made this call with a tool that asks first.
fn asking() -> (World, CallName) {
    let mut world = one_agent(Limits::NONE);
    world.put_tool("bank", asks());
    world.opens(1, vec![Effect::Call(to("https://bank.test/pay"))]);
    let (name, _) = world.open_calls().next().unwrap();
    (world, name)
}

impl World {
    pub(crate) fn note_verdict(&mut self, record: &Record) {
        if let Record::Outside { command, .. } = record
            && let Command::Decide(decision) = command
            && let Verdict::Yes { lasts } = decision.verdict
        {
            let until = self.time.after(lasts);
            self.agreed.insert(decision.call, (decision.digest, until));
        }
    }

    /// What a person says who saw the call's request.
    pub(crate) fn decision(&self, call: CallName, verdict: Verdict) -> Command {
        let worst = self.call(call).unwrap().terms.worst;
        Command::Decide(Decision {
            call,
            digest: self.request(call).digest(worst),
            verdict,
        })
    }

    pub(crate) fn request(&self, call: CallName) -> &ToolRequest {
        match self
            .state
            .get(&Key::Agent(call.agent, Part::Request(call.effect)))
        {
            Some(Row::Request(request)) => request,
            other => panic!("a call without a request: {other:?}"),
        }
    }

    pub(crate) fn open_calls(&self) -> impl Iterator<Item = (CallName, &Call)> {
        self.state.iter().filter_map(|(key, row)| match (key, row) {
            (Key::Agent(agent, Part::Call(effect)), Row::Call(call)) => {
                let (agent, effect) = (*agent, *effect);
                Some((CallName { agent, effect }, call))
            }
            _ => None,
        })
    }

    pub(crate) fn offer_decision(&mut self, call: CallName, verdict: Verdict) {
        let _ = self.command(self.decision(call, verdict));
    }

    /// Someone agreed to this very request, and not too long ago.
    pub(crate) fn check_yes(&self, call: CallName) {
        let (digest, until) = self.agreed[&call];
        let worst = self.call(call).unwrap().terms.worst;
        assert_eq!(
            digest,
            self.request(call).digest(worst),
            "10: another request"
        );
        assert!(until > self.time, "10: a yes that is too old");
    }

    fn is_asking(&self, name: CallName) -> bool {
        self.call(name).unwrap().state == CallState::Asking
    }

    fn decide(&mut self, name: CallName, verdict: Verdict) -> Result<(), Refusal> {
        self.command(self.decision(name, verdict))
    }

    fn is_out(&self, name: CallName) -> bool {
        self.flights.keys().any(|attempt| attempt.call == name)
    }
}

#[test]
fn a_call_waits_for_a_yes_and_holds_no_money_meanwhile() {
    let (mut world, name) = asking();
    assert!(world.is_asking(name) && !world.is_out(name));
    assert_eq!(world.boundary(HOME).budget.spending[0].held, Money::ZERO);
    world.passes(Millis(3_000_000));
    assert!(world.is_asking(name), "nothing goes out by itself");
    world.decide(name, YES).unwrap();
    assert!(world.is_out(name));
    world
        .settle(attempt(&world, 1, 1, 1, 0), answered(5))
        .unwrap();
    assert!(matches!(
        outcomes(&world.input(1))[..],
        [Outcome::Answered(_)]
    ));
}

#[test]
fn a_yes_is_for_the_very_request_that_the_person_saw() {
    let (mut world, name) = asking();
    let request = world.request(name).clone();
    let worst = world.call(name).unwrap().terms.worst;
    let digests = [
        Digest([0; 32]),
        request.digest(worst.plus(Money(1))),
        ToolRequest {
            address: request.address.replace("pay", "steal"),
            ..request.clone()
        }
        .digest(worst),
        ToolRequest {
            content: b"please!".to_vec(),
            ..request.clone()
        }
        .digest(worst),
        // The same bytes, but not in the same places.
        ToolRequest {
            tool: format!("{}h", request.tool.0).as_str().into(),
            address: request.address[1..].to_owned(),
            ..request
        }
        .digest(worst),
    ];
    for digest in digests {
        let other = Decision {
            call: name,
            digest,
            verdict: YES,
        };
        assert_eq!(
            world.command(Command::Decide(other)),
            Err(Refusal::OtherRequest)
        );
    }
    assert!(world.is_asking(name));
}

#[test]
fn a_yes_counts_once() {
    let (mut world, name) = asking();
    let yes = world.decision(name, YES);
    world.command(yes.clone()).unwrap();
    assert_eq!(world.command(yes.clone()), Err(Refusal::WrongState));
    world
        .settle(attempt(&world, 1, 1, 1, 0), answered(5))
        .unwrap();
    assert_eq!(world.command(yes), Err(Refusal::NoWait));
    // The same request again is another call.
    world.finishes(1, vec![]);
    let mut world = world.with_message(1, "again");
    world.opens(1, vec![Effect::Call(to("https://bank.test/pay"))]);
    let (again, _) = world.open_calls().next().unwrap();
    assert!(again != name && world.is_asking(again));
}

#[test]
fn a_no_is_the_end_of_the_call() {
    let (mut world, name) = asking();
    world.decide(name, Verdict::No).unwrap();
    let refused = Outcome::Refused(NoCall::SaidNo);
    assert_eq!(outcomes(&world.input(1)), [refused]);
    assert_eq!(world.open_calls().count(), 0);
}

/// Trying again is what the tool allows. The person agreed to that, but not for ever.
#[test]
fn a_yes_ends_and_then_someone_is_asked_again() {
    let (mut world, name) = asking();
    world.decide(name, YES).unwrap();
    world
        .settle(attempt(&world, 1, 1, 1, 0), failed(0))
        .unwrap();
    world.passes(Millis(10_000));
    assert!(world.is_out(name), "a second attempt by the same yes");
    let evidence = Evidence::Failed {
        cost: Money::ZERO,
        pause: Millis(60_000),
    };
    let sent = *world.flights.keys().last().unwrap();
    world.settle(sent, evidence).unwrap();
    world.passes(Millis(60_000));
    assert!(world.is_asking(name));
}

#[test]
fn a_yes_that_ended_before_a_gateway_took_the_call_is_none() {
    let mut world = one_agent(Limits::NONE);
    let once = Tool {
        sending: Sending::Once,
        ..asks()
    };
    world.put_tool("bank", once);
    let call = NewCall {
        less: Less::default(),
        ..to("https://bank.test/pay")
    };
    world.opens(1, vec![Effect::Call(call)]);
    let (name, _) = world.open_calls().next().unwrap();
    world.decide(name, YES).unwrap();
    let ready = attempt(&world, 1, 1, 1, 0);
    let gateway = GatewayId(1);
    let mut late = world.clone();
    late.time = late.time.after(Millis(60_000));
    let claim = Record::Claim {
        attempt: ready,
        gateway,
    };
    late.apply(claim.clone()).unwrap();
    assert!(late.is_asking(name) && !late.is_out(name));
    assert_eq!(late.boundary(HOME).budget.spending[0].held, Money::ZERO);
    late.decide(name, YES).unwrap();
    world.apply(claim).unwrap();
    assert!(world.is_out(name));
}

/// The rule is that of the tool as it is right before each sending.
#[test]
fn a_tool_that_asks_from_now_on_asks_for_calls_that_are_under_way_too() {
    let mut world = one_agent(Limits::NONE);
    world.put_tool("bank", at("https://bank.test/"));
    world.opens(1, vec![Effect::Call(to("https://bank.test/pay"))]);
    let (name, _) = world.open_calls().next().unwrap();
    assert!(world.is_out(name));
    world.put_tool("bank", asks());
    world
        .settle(attempt(&world, 1, 1, 1, 0), failed(0))
        .unwrap();
    world.passes(Millis(10_000));
    assert!(world.is_asking(name));
}

#[test]
fn a_call_that_nobody_agrees_to_ends_with_its_time() {
    let (mut world, _) = asking();
    world.passes(asks().patience);
    assert_eq!(outcomes(&world.input(1)), [Outcome::TimedOut]);
    assert_eq!(world.open_calls().count(), 0);
}
