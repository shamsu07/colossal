//! What someone outside can learn about what they asked for.

use colossal_core::{
    AgentChange, Breach, Caller, Command, Effect, Limits, Part, Reason, Recipient, Record, Refusal,
    Reply, Request, Sending, StepResult, Time, TurnNumber, limits, reply,
};

use crate::by_hand::{answered, attempt, one_agent, set};
use crate::mail::from;
use crate::scripts::{call, id, message, request};
use crate::world::World;

/// Agent 1 has done its first turn and got a message under this request.
pub(crate) fn asked() -> (World, Request) {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![]);
    let request = request(&world, 50);
    world.apply(message(request, b"one".to_vec())).unwrap();
    (world, request)
}

fn replies(text: &str) -> StepResult {
    StepResult::Done {
        effects: vec![],
        reply: text.into(),
    }
}

impl World {
    pub(crate) fn reply(&self, request: Request) -> Option<Reply> {
        let found = reply(&self.state, request.caller, request.id).unwrap();
        found.map(|(_, reply)| reply)
    }
}

#[test]
fn everyone_whose_message_a_turn_took_in_finds_its_reply() {
    let (mut world, first) = asked();
    let second = from(world.add_person(), &world, 51);
    world.apply(message(second, b"two".to_vec())).unwrap();
    assert_eq!(world.reply(first), Some(Reply::Waiting));

    let ask = call("model", Sending::Repeat, world.time);
    let receive = Effect::Receive {
        tag: "more".into(),
        deadline: Time(world.time.0 + 60_000),
    };
    world.opens(1, vec![ask, receive]);
    let third = from(world.add_person(), &world, 52);
    world.apply(message(third, b"three".to_vec())).unwrap();
    world.opens(1, vec![]);
    let late = from(world.add_person(), &world, 53);
    world.apply(message(late, b"four".to_vec())).unwrap();
    world
        .settle(attempt(&world, 1, 2, 1, 0), answered(5))
        .unwrap();
    assert_eq!(world.reply(third), Some(Reply::Waiting));

    world.does(1, replies("all of you"));
    let answer = Some(Reply::Answered(b"all of you".to_vec()));
    for request in [first, second, third] {
        assert_eq!(world.reply(request), answer);
    }
    assert_eq!(world.reply(late), Some(Reply::Waiting));
    assert_eq!(world.count(|part| matches!(part, Part::Reply(_))), 2);
}

#[test]
fn a_leader_hears_which_requests_a_record_settled() {
    let (mut world, request) = asked();
    assert_eq!(world.settled, []);
    world.finishes(1, vec![]);
    assert_eq!(world.settled, [(request.caller, request.id)]);
    let agent = world.agent(1);
    world.change(agent, AgentChange::Hold).unwrap();
    assert_eq!(world.settled.len(), 1);
}

#[test]
fn a_message_that_failed_or_was_put_aside_says_so() {
    let (world, request) = asked();
    let mut failed = world.clone();
    failed.does(1, StepResult::Failed("oh no".to_owned()));
    let threw = Reason::Threw("oh no".to_owned());
    assert_eq!(failed.reply(request), Some(Reply::Failed(threw)));

    let mut ended = world.clone();
    let agent = ended.agent(1);
    let end = AgentChange::EndTurn(TurnNumber(2));
    ended.change(agent, end).unwrap();
    assert_eq!(ended.reply(request), Some(Reply::PutAside));

    let mut open = world;
    let ask = call("model", Sending::Repeat, open.time);
    open.opens(1, vec![ask]);
    let queued = from(Caller::FIRST, &open, 51);
    open.apply(message(queued, b"two".to_vec())).unwrap();
    open.change(agent, AgentChange::End).unwrap();
    for request in [request, queued] {
        assert_eq!(open.reply(request), Some(Reply::PutAside));
    }
}

#[test]
fn messages_that_failed_together_wait_for_turns_of_their_own() {
    let (mut world, first) = asked();
    let second = request(&world, 51);
    world.apply(message(second, b"two".to_vec())).unwrap();
    world.does(1, StepResult::Failed("one of them".to_owned()));
    assert_eq!(world.reply(first), Some(Reply::Waiting));
    world.does(1, replies("fine"));
    assert_eq!(world.reply(first), Some(Reply::Answered(b"fine".to_vec())));
    assert_eq!(world.reply(second), Some(Reply::Waiting));
}

#[test]
fn a_reply_is_kept_for_an_hour_after_the_turn_however_long_that_took() {
    let (mut world, request) = asked();
    let ask = Effect::Ask {
        tag: "may I".into(),
        deadline: Time(world.time.0 + 10 * limits::REQUEST.0),
        question: vec![],
        room: 10,
    };
    world.opens(1, vec![ask]);
    world.passes(limits::REQUEST);
    world.passes(limits::REQUEST);
    assert_eq!(world.reply(request), Some(Reply::Waiting));
    let question = attempt(&world, 1, 2, 1, 0).call;
    let text = b"yes".to_vec();
    world.command(Command::Answer { question, text }).unwrap();
    world.does(1, replies("done"));

    world.passes(colossal_core::Millis(limits::REQUEST.0 - 1));
    assert_eq!(
        world.reply(request),
        Some(Reply::Answered(b"done".to_vec()))
    );
    world.passes(colossal_core::Millis(1));
    assert_eq!(world.reply(request), None);
    assert_eq!(world.count(|part| matches!(part, Part::Reply(_))), 0);
}

#[test]
fn a_reply_is_only_so_long_and_takes_room() {
    let (mut world, request) = asked();
    let before = world.by_id(1).bytes;
    let mut long = world.clone();
    long.does(1, replies(&"x".repeat((1 << 20) + 1)));
    let broke = Reason::Broke(Breach::TooLarge);
    assert_eq!(long.reply(request), Some(Reply::Failed(broke)));
    world.does(1, replies(&"x".repeat(1_000)));
    assert!(world.by_id(1).bytes > before + 900);
}

#[test]
fn a_reply_that_nobody_outside_asked_for_is_not_kept() {
    let (mut world, _) = asked();
    world.finishes(1, vec![]);
    let world = world.with_agent(2, "hello");
    let mut world = world.with_message(1, "write to 2");
    world.finishes(2, vec![]);
    let to = Recipient::Agent(id(2));
    let text = b"hi".to_vec();
    world.finishes(1, vec![Effect::Send { to, text }, set("a", "b")]);
    let before = world.count(|part| matches!(part, Part::Reply(_)));
    world.does(2, replies("to nobody"));
    let after = world.count(|part| matches!(part, Part::Reply(_)));
    assert_eq!(before, after);
}

#[test]
fn a_full_inbox_of_an_agent_that_ends_is_given_up_in_several_goes() {
    let mut world = one_agent(Limits::NONE);
    let requests: Vec<_> = (100..450).map(|nonce| request(&world, nonce)).collect();
    for request in &requests {
        let text = request.id.nonce.to_string().into_bytes();
        world.apply_unchecked(message(*request, text));
    }
    let agent = world.agent(1);
    world.change(agent, AgentChange::End).unwrap();
    let last = requests[requests.len() - 1];
    assert_eq!(world.reply(last), Some(Reply::Waiting));
    world.apply(Record::Tick).unwrap();
    for request in requests {
        assert_eq!(world.reply(request), Some(Reply::PutAside));
    }
}

/// The network can bring any submission twice.
#[test]
fn whatever_is_asked_for_twice_is_heard_once() {
    let (mut world, _) = asked();
    let agent = world.agent(1);
    let hold = world.commanded(Command::Agent {
        agent,
        change: AgentChange::Hold,
    });
    world.apply(hold.clone()).unwrap();
    world.change(agent, AgentChange::Resume).unwrap();
    assert!(matches!(world.apply(hold), Err(Refusal::Repeated(_))));
    assert_eq!(world.by_id(1).held, None);
}
