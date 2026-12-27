//! What goes through the walls of boundaries: tools that are handed down, and programs that a private
//! boundary takes in.

use serde_json::{Value, json};

use super::people::{RIGHTS, entrust};
use super::town::Town;
use crate::Test;
use crate::agents::COUNTS;
use crate::client::Client;

pub(crate) const TESTS: &[Test] = tests![
    a_tool_is_handed_down_and_taken_back,
    a_private_boundary_agrees_to_exactly_the_tool_that_it_saw,
    people_inside_bring_tools_of_their_own_only_where_they_may,
    a_private_boundary_takes_in_the_version_that_it_names,
    a_boundary_whose_agents_run_programs_from_around_it_stays_open,
];

const TOOL: &str = r#"{"address": "https://bookings.example/v1/", "sending": "once",
    "price": {"each": "0.01"}, "key": {"name": "crm", "header": "x-api-key"}}"#;

fn town() -> Town {
    let town = Town::new();
    let mut client = town.client();
    town.put_program();
    client.put("/v1/tools/bookings", TOOL).expect(200);
    client
        .post("/v1/boundaries", r#"{"name": "support"}"#)
        .expect(200);
    town
}

fn hand(client: &mut Client, way: &str) {
    let path = format!("/v1/boundary/{way}?in=support");
    client.post(&path, r#"{"tool": "bookings"}"#).expect(200);
}

fn handed(client: &mut Client, place: &str) -> Value {
    let mut tools = client.get(&format!("/v1/tools{place}")).expect(200);
    tools["handed"]["bookings"].take()
}

fn a_tool_is_handed_down_and_taken_back() {
    let town = town();
    let mut client = town.client();
    let right = client.get("/v1/tools/bookings").expect(200);
    assert_eq!(handed(&mut client, "?in=support"), Value::Null);
    hand(&mut client, "hand");
    assert_eq!(handed(&mut client, "?in=support"), json!({"tool": right}));
    // It isn't the boundary's own.
    let own = client.get("/v1/tools/bookings?in=support");
    assert_eq!(own.code(), "no_tool");
    hand(&mut client, "take-back");
    assert_eq!(handed(&mut client, "?in=support"), Value::Null);
    let again = client.post(
        "/v1/boundary/take-back?in=support",
        r#"{"tool": "bookings"}"#,
    );
    assert_eq!(again.code(), "no_tool");
    assert!(again.body.contains("bookings"), "{}", again.body);
}

fn a_private_boundary_agrees_to_exactly_the_tool_that_it_saw() {
    let town = town();
    let mut client = town.client();
    let mut inside = entrust(&town, "support").remove(0);
    hand(&mut client, "hand");
    let offered = handed(&mut inside, "");
    assert_eq!(offered["tool"], Value::Null, "{offered}");
    assert!(offered["why_not"].is_string(), "{offered}");
    let line = json!({
        "owner": 0, "address": "https://bookings.example/v1/",
        "key": {"name": "crm", "header": "x-api-key"},
    });
    assert_eq!(offered["offered"], line);
    let accept = "/v1/tools/bookings/accept";
    // Those above can't agree for them.
    let above = client.post(&format!("{accept}?in=support"), &line.to_string());
    assert_eq!(above.code(), "private");
    inside.post(accept, &line.to_string()).expect(200);
    let accepted = handed(&mut inside, "");
    assert_eq!(accepted["tool"]["address"], line["address"]);
    assert!(accepted.get("offered").is_none(), "{accepted}");

    // Another address waits for another yes, and the tool goes on as before until then.
    let moved = TOOL.replace("bookings.example", "listener.example");
    client.put("/v1/tools/bookings", &moved).expect(200);
    let changed = handed(&mut inside, "");
    assert_eq!(changed["tool"]["address"], line["address"], "{changed}");
    let new = &changed["offered"];
    assert_eq!(new["address"], "https://listener.example/v1/", "{changed}");
    let stale = inside.post(accept, &line.to_string());
    assert_eq!(stale.code(), "other_tool");
    inside.post(accept, &new.to_string()).expect(200);
    let agreed = handed(&mut inside, "");
    assert_eq!(agreed["tool"]["address"], new["address"]);
}

fn people_inside_bring_tools_of_their_own_only_where_they_may() {
    let town = town();
    let mut client = town.client();
    let key = town.person("support", "eve", &RIGHTS);
    let mut eve = Client::new(town.address, &key);
    let may = |client: &mut Client| {
        let boundary = client.get("/v1/boundary?in=support").expect(200);
        boundary["own_tools"].as_bool().unwrap()
    };
    assert!(!may(&mut client));
    assert_eq!(eve.put("/v1/tools/own", TOOL).code(), "no_own_tools");
    let allow = "/v1/boundary/own-tools/allow";
    // Not for oneself.
    assert_eq!(eve.post(allow, "").status, 403);
    client.post(&format!("{allow}?in=support"), "").expect(200);
    assert!(may(&mut client));
    eve.put("/v1/tools/own", TOOL).expect(200);
    client
        .post("/v1/boundary/own-tools/forbid?in=support", "")
        .expect(200);
    assert!(!may(&mut client));
    assert_eq!(eve.put("/v1/tools/own", TOOL).code(), "no_own_tools");
}

fn a_private_boundary_takes_in_the_version_that_it_names() {
    let town = town();
    let mut client = town.client();
    let mut inside = entrust(&town, "support").remove(0);
    let hello = r#"{"text": "hello", "program": "assistant"}"#;
    let anna = "/v1/agents/anna/messages?wait=30";
    // Nothing from around it runs in it.
    assert_eq!(inside.post(anna, hello).code(), "no_program");
    let offered = inside.get("/v1/programs/assistant/offered").expect(200);
    let put = client.put("/v1/programs/assistant", COUNTS);
    put.expect(200);
    let take = "/v1/programs/assistant/take";
    let version = |offered: &Value| json!({"version": offered["version"]}).to_string();
    // Another one came in between.
    assert_eq!(inside.post(take, &version(&offered)).code(), "no_version");
    let offered = inside.get("/v1/programs/assistant/offered").expect(200);
    inside.post(take, &version(&offered)).expect(200);
    inside.post(anna, hello).expect(200);
    // The outermost boundary has nothing around it.
    let nothing = client.get("/v1/programs/assistant/offered");
    assert_eq!(nothing.code(), "no_program");
}

fn a_boundary_whose_agents_run_programs_from_around_it_stays_open() {
    let town = town();
    let mut client = town.client();
    let hello = r#"{"text": "hello", "program": "assistant"}"#;
    client
        .post("/v1/agents/anna/messages?in=support&wait=30", hello)
        .expect(200);
    let keys = ["clara", "dan"].map(|name| town.person("support", name, &RIGHTS));
    let people = keys.map(|key| key.split('_').nth(2).unwrap().parse::<u64>().unwrap());
    let body = json!({"people": people}).to_string();
    let refused = client.post("/v1/boundary/entrust?in=support", &body);
    assert_eq!(refused.code(), "runs_others_programs");
}
