use super::*;

fn asked(effects: &str) -> Vec<Asked> {
    let text = format!(r#"{{"status":"open","effects":[{effects}]}}"#);
    Outcome::parse(&text).unwrap().asked
}

#[test]
fn an_outcome_says_how_the_turn_stands() {
    let status = |text| Outcome::parse(text).unwrap().status;
    assert_eq!(status(r#"{"status":"open","effects":[]}"#), Status::Open);
    assert_eq!(
        status(r#"{"status":"done","result":{"a": 1},"effects":[],"shown":{"left":{}}}"#),
        Status::Done(r#"{"a": 1}"#.to_owned())
    );
    assert_eq!(
        status(r#"{"status":"failed","reason":"no","effects":[]}"#),
        Status::Failed("no".to_owned())
    );
}

#[test]
fn effects_become_those_of_the_core_in_their_order() {
    let list = Name::from("l");
    let effects = [
        Effect::Set {
            name: "v".into(),
            value: br#"{"x":[1]}"#.to_vec(),
        },
        Effect::Append {
            list: list.clone(),
            item: b"1".to_vec(),
        },
        Effect::Append {
            list: list.clone(),
            item: br#""b""#.to_vec(),
        },
        Effect::Cut { list, items: 3 },
        Effect::Delete { name: "v".into() },
        Effect::Ask {
            tag: r#"{"ask":"may I"}"#.into(),
            deadline: Time(9),
            question: br#"{"cost":840}"#.to_vec(),
            room: 100,
        },
        Effect::Receive {
            tag: r#"{"receive":4}"#.into(),
            deadline: Time(8),
        },
        Effect::Timer {
            tag: r#"{"timer":5}"#.into(),
            at: Time(7),
        },
        Effect::Cancel {
            tag: r#"{"call":"model"}"#.into(),
        },
    ];
    let written = r#"{"set":{"name":"v","value":{"x":[1]}}},
        {"append":{"name":"l","items":[1,"b"]}},{"cut":{"name":"l","count":3}},
        {"delete":{"name":"v"}},
        {"ask":{"tag":"may I","question":{"cost":840},"room":100,"deadline":9}},
        {"receive":{"tag":4,"deadline":8}},{"timer":{"tag":5,"at":7}},
        {"cancel":{"call":"model"}}"#;
    assert_eq!(asked(written), effects.map(Asked::Effect));
}

#[test]
fn what_names_others_is_left_to_whoever_knows_them() {
    let helper = |program: Option<&str>, within: Option<&str>| {
        Asked::Make(Helper {
            name: "h".to_owned(),
            program: program.map(str::to_owned),
            within: within.map(str::to_owned),
            text: b"[1]".to_vec(),
        })
    };
    let written = r#"{"make":{"name":"h","message":[1]}},
        {"make":{"name":"h","program":"p","message":[1],"within":"b"}},
        {"send":{"to":"h","message":"go"}},{"end":{"name":"h"}},{"end":{}}"#;
    let send = Asked::Send {
        to: "h".to_owned(),
        text: br#""go""#.to_vec(),
    };
    let end = |name: Option<&str>| Asked::End {
        name: name.map(str::to_owned),
    };
    let others = [
        helper(None, None),
        helper(Some("p"), Some("b")),
        send,
        end(Some("h")),
        end(None),
    ];
    assert_eq!(asked(written), others);
}

#[test]
fn a_call_keeps_what_its_tool_is_found_by_and_what_it_asks_below_that() {
    let call = |tag: &str, content, less| Asked::Call {
        tag: tag.into(),
        request: Request {
            method: "POST".to_owned(),
            url: "https://a.b/c".to_owned(),
            headers: vec![("x".to_owned(), "y".to_owned())],
            content,
        },
        less,
    };
    let request = r#""method":"POST","url":"https://a.b/c","headers":[["x","y"]]"#;
    let written = format!(
        r#"{{"call":{{"tag":1,{request},"body":"z"}}}},
        {{"call":{{"tag":"m",{request},"bytes":"AA==","sending":"once","room":5,"deadline":6}}}}"#
    );
    let text = Content::Text("z".to_owned());
    let bytes = Content::Base64("AA==".to_owned());
    let less = Less {
        sending: Some(Sending::Once),
        worst: None,
        room: Some(5),
        deadline: Some(Time(6)),
    };
    let calls = [
        call(r#"{"call":1}"#, text, Less::default()),
        call(r#"{"call":"m"}"#, bytes, less),
    ];
    assert_eq!(asked(&written), calls);
}

#[test]
fn the_events_of_a_step_share_the_limit_on_effects() {
    let delete = r#"{"delete":{"name":"a"}}"#;
    let effects = vec![delete; limits::EFFECTS_IN_STEP].join(",");
    let event = format!(r#"{{"status":"open","effects":[{effects}]}}"#);
    let ran = Ran::parse(&[event.clone(), event]).unwrap();
    assert_eq!(ran.outcome.asked.len(), limits::EFFECTS_IN_STEP + 1);
}

#[test]
fn too_many_effects_are_seen_but_not_kept() {
    let most = limits::EFFECTS_IN_STEP;
    let cancels = |count| vec![r#"{"cancel":{"call":1}}"#; count].join(",");
    assert_eq!(asked(&cancels(most)).len(), most);
    assert_eq!(asked(&cancels(most + 5)).len(), most + 1);
    let items = vec!["0"; most + 5].join(",");
    let append = format!(r#"{{"append":{{"name":"l","items":[{items}]}}}}"#);
    assert_eq!(asked(&format!("{append},{append}")).len(), most + 1);
}

#[test]
fn events_behind_the_end_of_a_turn_are_not_part_of_the_step() {
    let open = r#"{"status":"open","effects":[{"cancel":{"call":1}}]}"#.to_owned();
    let done = r#"{"status":"done","effects":[{"cancel":{"call":2}}]}"#.to_owned();
    let ran = Ran::parse(&[open.clone(), done.clone(), done.clone()]).unwrap();
    assert_eq!(ran.events, 2);
    assert_eq!(ran.digest, digest(&[open, done]));
    assert_eq!(ran.outcome.status, Status::Done("null".to_owned()));
    assert_eq!(ran.outcome.asked.len(), 2);
}

#[test]
fn garbage_is_no_outcome() {
    for text in [
        "",
        "null",
        r#"{"status":"open"}"#,
        r#"{"status":"well","effects":[]}"#,
        r#"{"status":"open","effects":[{"format":{"disk":1}}]}"#,
        r#"{"status":"open","effects":[{"cut":{"name":"l","count":-1}}]}"#,
        r#"{"status":"open","effects":[{"cancel":{"tag":1}}]}"#,
        r#"{"status":"open","effects":[]} and more"#,
    ] {
        assert!(Outcome::parse(text).is_err(), "{text}");
    }
}
