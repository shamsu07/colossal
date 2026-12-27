//! Results of workers that somebody has taken over, made up from pieces that could do harm.

use std::collections::BTreeMap;

use colossal_core::testing::{Dice, State};
use colossal_core::{AgentRef, Key, Millis, Money, Part, Price, Row, Sending, Tool};
use colossal_node::Ran;
use colossal_steps::testing::HOME;

use crate::Test;
use crate::site::Site;

pub(crate) const TESTS: &[Test] = &[(
    "whatever_a_worker_says_the_record_is_one_that_the_core_takes",
    whatever_a_worker_says_the_record_is_one_that_the_core_takes,
)];

const RESULTS: u32 = 100;
const STATUSES: [&str; 6] = [
    r#""status":"open""#,
    r#""status":"done""#,
    r#""status":"done","result":{"a":1}"#,
    r#""status":"failed","reason":"why""#,
    r#""status":"other""#,
    r#""status":"open","shown":{"left":0}"#,
];
/// `$` is a text and `#` something that may be no number.
const EFFECTS: [&str; 17] = [
    r#"{"call":{"tag":1,"method":"GET","url":"tool:crm/a","headers":[],"body":""}}"#,
    r#"{"call":{"tag":"t","method":"PUT","url":"https://crm.example/v1","headers":[],"body":$}}"#,
    r#"{"make":{"name":"h","message":$}}"#,
    r#"{"call":{"tag":#,"method":"POST","url":"https://crm.example/v1/a","headers":[["a",$]],"body":$}}"#,
    r#"{"call":{"tag":$,"method":"GET","url":"tool:crm/a","headers":[],"body":"","room":#,"deadline":#}}"#,
    r#"{"call":{"tag":#,"method":$,"url":$,"headers":[["authorization","Bearer tool:crm"]],"body":""}}"#,
    r#"{"call":{"tag":#,"method":"PUT","url":"tool:crm","headers":[],"bytes":$,"sending":"once"}}"#,
    r#"{"ask":{"tag":$,"question":$,"room":#,"deadline":#}}"#,
    r#"{"receive":{"tag":#,"deadline":#}}"#,
    r#"{"timer":{"tag":$,"at":#}}"#,
    r#"{"cancel":{"call":$}}"#,
    r#"{"send":{"to":$,"message":$}}"#,
    r#"{"make":{"name":$,"message":$,"program":$}}"#,
    r#"{"make":{"name":$,"message":0,"within":$}}"#,
    r#"{"end":{"name":$}}"#,
    r#"{"set":{"name":$,"value":$}}"#,
    r#"{"append":{"name":$,"items":[#,$]}}"#,
];
/// Most are fine, so that not all results are garbage.
const NUMBERS: [&str; 12] = [
    "0",
    "1",
    "2",
    "1000",
    "1000000",
    "9007199254740993",
    "18446744073709551615",
    "18446744073709551616",
    "-1",
    "1.5",
    "1e300",
    "null",
];

fn result(dice: &mut Dice, texts: &[&str]) -> String {
    let effects: Vec<String> = (0..dice.roll(4))
        .map(|_| {
            let pieces = dice.pick(&EFFECTS).split_inclusive(['$', '#']);
            let pieces = pieces.map(|piece| {
                if let Some(rest) = piece.strip_suffix('$') {
                    format!("{rest}\"{}\"", dice.pick(texts))
                } else if let Some(rest) = piece.strip_suffix('#') {
                    format!("{rest}{}", dice.pick(&NUMBERS))
                } else {
                    piece.to_owned()
                }
            });
            pieces.collect()
        })
        .collect();
    let status = dice.pick(&STATUSES);
    format!("{{{status},\"effects\":[{}]}}", effects.join(","))
}

/// What is the agent's alone. Others may write to it.
fn own(state: &State, agent: AgentRef) -> BTreeMap<Key, Row> {
    let own = state.iter().filter(|(key, _)| match key {
        Key::Agent(_, Part::Head | Part::Inbox(_) | Part::Share(_)) => false,
        Key::Agent(other, _) => *other == agent,
        _ => false,
    });
    own.map(|(key, row)| (key.clone(), row.clone())).collect()
}

fn whatever_a_worker_says_the_record_is_one_that_the_core_takes() {
    let mut site = Site::new();
    let tool = Tool {
        address: "https://crm.example/v1".parse().unwrap(),
        key: None,
        sending: Sending::Repeat,
        price: Price::Fixed(Money(5)),
        room: 1_000,
        patience: Millis(1_000),
        ask_first: false,
    };
    site.world.put_tool(HOME, "crm", tool);
    let quiet = site.add(r#"{"status":"open","effects":[{"timer":{"tag":"t","at":9000000000000000}},{"set":{"name":"v","value":1}}]}"#);
    let (victim, run) = site.agent(0, &quiet);
    let ran = site.run(&run).ran;
    site.save(&run, ran);
    let before = own(&site.world.state, victim);
    assert!(!before.is_empty());

    let victim_id = format!("{:032x}", victim.id.0);
    let long = "n".repeat(2_000);
    let texts = [
        "",
        "h",
        "1",
        "\\u0000",
        "tool:crm",
        "{\\\"call\\\":1}",
        &victim_id,
        &long,
    ];
    let mut dice = Dice(1);
    let (mut records, mut crashes) = (0, 0);
    for id in 1..=RESULTS {
        let result = result(&mut dice, &texts);
        let program = site.add(&result);
        let (_, run) = site.agent(id, &program);
        match site.run(&run).ran {
            ran @ Ran::Step { .. } => {
                // Fails if the core refuses the record, or if its rows contradict each other.
                site.save(&run, ran);
                records += 1;
            }
            Ran::Crashed => crashes += 1,
            ran @ (Ran::Diverged { .. } | Ran::NotLoaded | Ran::NotRun) => {
                panic!("{ran:?} of {result}")
            }
        }
    }
    assert!(records > 20 && crashes > 20, "{records} and {crashes}");
    assert_eq!(own(&site.world.state, victim), before);
    let calls = site.world.take_calls();
    assert!(calls.len() > 5, "{}", calls.len());
    for (_, request) in calls {
        assert_eq!(request.tool.0, "crm");
        assert!(request.address.starts_with("https://crm.example/v1"));
    }
}
