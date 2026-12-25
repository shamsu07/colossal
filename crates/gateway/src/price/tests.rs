use colossal_core::testing::Dice;
use serde_json::{Value, json};

use super::*;
use crate::request::Headers;

const MILLION: u64 = 1_000_000;

fn dollars(thousandths: u64) -> Money {
    Money(thousandths * MILLION)
}

fn request(path: &str, body: &Value) -> Request {
    Request {
        method: Method::Post,
        address: format!("https://api.example.com{path}").parse().unwrap(),
        headers: Headers::default(),
        body: body.to_string().into_bytes(),
    }
}

fn quote(path: &str, body: &Value) -> Quote {
    Prices::Models(PriceList::shipped()).quote(&request(path, body))
}

fn answer(status: u16, kind: &str, body: impl Into<Vec<u8>>) -> Response {
    Response {
        status,
        headers: vec![("content-type".to_owned(), kind.to_owned())],
        body: body.into(),
    }
}

fn stream(events: &[Value]) -> Response {
    let lines = events
        .iter()
        .map(|event| format!("event: x\ndata: {event}\r\n\r\n"));
    let body = lines.collect::<String>() + "data: [DONE]\n\n";
    answer(200, "text/event-stream; charset=utf-8", body)
}

fn cost(path: &str, model: &str, answer: &Response) -> Option<Money> {
    let quote = quote(path, &json!({ "model": model }));
    quote.meter.unwrap().cost(answer)
}

#[test]
fn the_shipped_list_names_each_model_once_and_writing_to_a_cache_is_the_dearest_input() {
    let list = PriceList::shipped();
    assert!(list.is_clear());
    for model in &list.models {
        let known = |rates: Rates| {
            let request = [
                rates.cache_read,
                rates.input,
                rates.cache_write,
                rates.long_cache_write,
            ];
            assert!(request.is_sorted(), "{:?}", model.names);
            assert!(rates.cache_read > Money::ZERO && rates.output > rates.input);
        };
        known(model.rates);
        if let Some(beyond) = model.beyond {
            known(beyond.rates);
            assert!(beyond.rates.cache_write > model.rates.cache_write);
            assert!(beyond.rates.output > model.rates.output);
        }
    }
    let double = PriceList {
        models: [&*list.models, &*list.models].concat(),
        ..list
    };
    assert!(!double.is_clear());
}

#[test]
fn an_owners_list_with_a_slip_in_a_name_is_refused() {
    let list = serde_json::to_string(&PriceList::shipped()).unwrap();
    assert!(serde_json::from_str::<PriceList>(&list).is_ok());
    let slip = list.replacen("\"beyond\"", "\"beyonds\"", 1);
    assert!(serde_json::from_str::<PriceList>(&slip).is_err());
}

#[test]
fn a_fixed_price_counts_for_every_request_and_answer() {
    let quote = Prices::Each(Money(7)).quote(&request("/search", &json!("anything")));
    assert_eq!(quote.most, Ok(Money(7)));
    let meter = quote.meter.unwrap();
    assert_eq!(meter.cost(&answer(500, "text/plain", "")), Some(Money(7)));
}

/// The bytes of the request and what is added, at the price of writing them to a cache, and the
/// longest answer.
#[test]
fn the_most_is_every_byte_and_the_longest_answer() {
    let most = |path, body: &Value, input: u64, output: u64| {
        let bytes = body.to_string().len() as u64 + 1_000;
        let expected = Money(bytes * input + output);
        assert_eq!(quote(path, body).most, Ok(expected), "{body}");
    };
    let messages = json!([{ "role": "user", "content": "Hello" }]);
    let body = json!({ "model": "claude-opus-5-6", "max_tokens": 500, "messages": messages });
    most("/v1/messages", &body, 5_000, 500 * 20_000);
    let cache = json!({ "type": "ephemeral", "ttl": "1h" });
    let system = json!([{ "type": "text", "text": "Be kind.", "cache_control": cache }]);
    let mut lasting = body;
    lasting["system"] = system;
    most("/v1/messages", &lasting, 8_000, 500 * 20_000);
    let body = json!({ "model": "gpt-4o", "n": 3, "max_tokens": 100, "messages": messages });
    most("/v1/chat/completions", &body, 2_500, 3 * 100 * 10_000);
    let body = json!({ "model": "gpt-6-luna", "input": "Hello", "background": false,
        "previous_response_id": null });
    most("/v1/responses", &body, 125, 128_000 * 500);
}

#[test]
fn images_tools_and_long_requests_add_to_the_most() {
    let ask = |model: &str, content: Value, tools: Value| {
        let messages = json!([{ "role": "user", "content": content }]);
        let body = json!({ "model": model, "max_tokens": 0, "messages": messages, "tools": tools });
        let bytes = body.to_string().len() as u64;
        (quote("/v1/messages", &body).most.unwrap().0, bytes + 1_000)
    };
    let image = json!({ "type": "image", "source": { "type": "base64", "data": "" } });
    let result = json!({ "type": "tool_result", "content": [image, image] });
    let (most, text) = ask("claude-opus-5-6", json!([image, result]), json!([]));
    assert_eq!(most, (text + 3 * 4_784) * 5_000);

    let tools = json!([{ "name": "mine" }, { "type": "bash_20250124", "name": "bash" }]);
    let (most, text) = ask("claude-opus-5-6", json!("Hello"), tools);
    assert_eq!(most, (text + 8_000) * 5_000);

    let (most, text) = ask("claude-haiku-5-5", json!("a".repeat(100_000)), json!([]));
    assert_eq!(most, text * 625);
}

/// Adds fields to a request with a known most, one at a time.
fn check_unknown(path: &str, body: &Value, cases: &[(Value, &str)]) {
    assert!(quote(path, body).most.is_ok(), "{body}");
    for (extra, reason) in cases {
        let mut body = body.clone();
        let extra = extra.as_object().unwrap().clone();
        body.as_object_mut().unwrap().extend(extra);
        let quote = quote(path, &body);
        let unknown = Unknown::Uses((*reason).to_owned());
        assert_eq!(quote.most, Err(unknown), "{body}");
        assert!(quote.meter.is_some());
    }
}

fn said(part: &Value) -> Value {
    json!([{ "role": "user", "content": [part] }])
}

#[test]
fn a_message_to_claude_with_anything_unknown_in_it_has_no_known_most() {
    let image = json!({ "type": "image", "source": { "type": "url" } });
    let document = json!({ "type": "document", "source": { "type": "base64" } });
    let search = json!([{ "type": "web_search_20260318" }]);
    let cases = [
        (json!({ "fallbacks": "default" }), "fallbacks"),
        (json!({ "thread": { "id": "a" } }), "thread"),
        (json!({ "speed": "fast" }), "speed"),
        (json!({ "inference_geo": "us" }), "inference_geo"),
        (json!({ "max_tokens": 1e30 }), "max_tokens"),
        (json!({ "tools": search }), "web_search_20260318"),
        (json!({ "tools": {} }), "tools"),
        (json!({ "messages": said(&image) }), "image"),
        (json!({ "messages": said(&document) }), "document"),
        (json!({ "messages": [{ "content": {} }] }), "content"),
        (
            json!({ "thinking": { "budget_tokens": 2_000 } }),
            "budget_tokens",
        ),
    ];
    let body = json!({ "model": "claude-haiku-4-5", "max_tokens": 1_000 });
    check_unknown("/v1/messages", &body, &cases);
}

#[test]
fn a_request_to_openai_with_anything_unknown_in_it_has_no_known_most() {
    let elsewhere = json!({ "type": "image_url", "image_url": { "url": "https://a.com" } });
    let here = json!({ "type": "image_url", "image_url": { "url": "data:" } });
    let chat = "/v1/chat/completions";
    let cases = [
        (json!({ "service_tier": "priority" }), "service_tier"),
        (json!({ "web_search_options": {} }), "web_search_options"),
        (json!({ "messages": said(&elsewhere) }), "image_url"),
        (json!({ "messages": [{ "audio": { "id": "a" } }] }), "audio"),
    ];
    check_unknown(chat, &json!({ "model": "gpt-4o" }), &cases);
    // Nothing is known of this model's images.
    let cases = [(json!({ "messages": said(&here) }), "image")];
    check_unknown(chat, &json!({ "model": "gpt-6.2-sol" }), &cases);

    let file = json!({ "type": "input_image", "file_id": "a" });
    let cases = [
        (
            json!({ "previous_response_id": "a" }),
            "previous_response_id",
        ),
        (json!({ "background": true }), "background"),
        (json!({ "tools": [{ "type": "mcp" }] }), "mcp"),
        (
            json!({ "input": [{ "type": "item_reference", "id": "a" }] }),
            "item_reference",
        ),
        (json!({ "input": said(&file) }), "input_image"),
    ];
    check_unknown("/v1/responses", &json!({ "model": "gpt-5.4" }), &cases);
}

#[test]
fn a_request_that_is_not_for_a_known_model_has_no_known_most() {
    let known = json!({ "model": "gpt-4.1-mini" });
    let most = |path, body: &Value| quote(path, body).most;
    assert_eq!(most("/v1/chat/completions", &known), Err(Unknown::NoLimit));
    assert_eq!(most("/v1/embeddings", &known), Err(Unknown::Address));
    let other = json!({ "model": "gpt-4o-2024-05-13" });
    let unknown = Unknown::Model("gpt-4o-2024-05-13".to_owned());
    assert_eq!(most("/v1/chat/completions", &other), Err(unknown));
    let nameless = Unknown::Model(String::new());
    assert_eq!(most("/v1/messages", &json!({ "model": 1 })), Err(nameless));

    let prices = Prices::Models(PriceList::shipped());
    let with = |method, body: &str| {
        let mut request = request("/v1/messages", &json!({}));
        request.method = method;
        request.body = body.into();
        prices.quote(&request).most
    };
    let body = r#"{"model":"claude-opus-5-6","max_tokens":1}"#;
    assert!(with(Method::Post, body).is_ok());
    assert_eq!(with(Method::Get, body), Err(Unknown::Address));
    // Another reader might take the first.
    let twice = r#"{"max_tokens":100000,"model":"claude-opus-5-6","max_tokens":1}"#;
    let twice_inside = r#"{"model":"claude-opus-5-6","max_tokens":1,"messages":[{"content":[
        {"type":"document","type":"text","source":{"type":"url","url":"https://a.test"}}]}]}"#;
    for body in [twice, twice_inside, "", "[]", "{", "{} {}"] {
        assert_eq!(with(Method::Post, body), Err(Unknown::Unreadable), "{body}");
    }
}

/// The example on Anthropic's pricing page.
#[test]
fn claudes_answer_says_what_it_cost() {
    let usage = json!({ "input_tokens": 10_000, "cache_read_input_tokens": 40_000, "output_tokens": 15_000 });
    let paid = |usage: &Value| {
        let body = json!({ "type": "message", "usage": usage }).to_string();
        cost(
            "/v1/messages",
            "claude-opus-5-6",
            &answer(200, "application/json", body),
        )
    };
    assert_eq!(paid(&usage), Some(dollars(348)));

    let mut cached = usage.clone();
    cached["cache_creation_input_tokens"] = 3_000.into();
    cached["cache_creation"] =
        json!({ "ephemeral_5m_input_tokens": 1_000, "ephemeral_1h_input_tokens": 2_000 });
    assert_eq!(paid(&cached), Some(dollars(348 + 5 + 16)));

    for (name, value) in [
        ("speed", json!("fast")),
        ("service_tier", json!("priority")),
        ("inference_geo", json!("us")),
        ("server_tool_use", json!({ "web_search_requests": 1 })),
        ("iterations", json!([{}, {}])),
        ("input_tokens", json!(-1)),
        ("cache_creation", json!({ "ephemeral_1h_input_tokens": 1 })),
    ] {
        let mut unusual = usage.clone();
        unusual[name] = value;
        assert_eq!(paid(&unusual), None, "{name}");
    }
}

#[test]
fn a_stream_says_at_its_end_what_it_cost() {
    let start = json!({ "type": "message_start", "message": { "usage": {
        "input_tokens": 100, "cache_read_input_tokens": 1_000, "output_tokens": 1 } } });
    let text = json!({ "type": "content_block_delta", "delta": { "text": "\"usage\"" } });
    let delta =
        json!({ "type": "message_delta", "usage": { "output_tokens": 50, "input_tokens": null } });
    let paid = |events: &[Value]| cost("/v1/messages", "claude-opus-5-6", &stream(events));
    let whole = paid(&[start.clone(), text.clone(), delta]);
    assert_eq!(whole, Some(Money(100 * 4_000 + 1_000 * 200 + 50 * 20_000)));
    // It broke off, for example since the provider is overloaded.
    assert_eq!(paid(&[start, text]), None);

    let usage = json!({ "prompt_tokens": 100, "completion_tokens": 50,
        "prompt_tokens_details": { "cached_tokens": 60, "cache_write_tokens": 30 } });
    let last = json!({ "choices": [], "usage": usage, "service_tier": "default" });
    let chunk = json!({ "choices": [{}], "usage": null });
    let paid = |events: &[Value]| cost("/v1/chat/completions", "gpt-6-luna", &stream(events));
    assert_eq!(
        paid(&[chunk.clone(), last]),
        Some(Money(10 * 100 + 60 * 10 + 30 * 125 + 50 * 500))
    );
    assert_eq!(paid(&[chunk]), None);
    let fast = json!({ "usage": usage, "service_tier": "priority" });
    assert_eq!(paid(&[fast]), None);

    let usage = json!({ "input_tokens": 300_000, "output_tokens": 50, "input_tokens_details": {
        "cached_tokens": 100_000, "cache_write_tokens": 50_000,
        "cache_write_tokens_details": { "ttl_30m_tokens": 20_000, "ttl_12h_tokens": 30_000 } } });
    let created = json!({ "type": "response.created", "response": { "usage": null, "service_tier": "auto" } });
    let completed = json!({ "type": "response.completed", "response": { "usage": usage, "service_tier": "default" } });
    let paid = cost(
        "/v1/responses",
        "gpt-6-luna",
        &stream(&[created, completed]),
    );
    // Over 272,000 tokens, so at the higher rates.
    let request = 150_000 * 200 + 100_000 * 20 + 20_000 * 250 + 30_000 * 500;
    assert_eq!(paid, Some(Money(request + 50 * 750)));
}

#[test]
fn errors_cost_nothing_and_answers_without_a_count_may_have_cost_anything() {
    let paid = |status, body: &str| {
        cost(
            "/v1/messages",
            "claude-opus-5-6",
            &answer(status, "application/json", body),
        )
    };
    assert_eq!(paid(400, "{}"), Some(Money::ZERO));
    assert_eq!(paid(200, "{}"), None);
    assert_eq!(paid(200, "\u{1f}\u{fffd}"), None);
}

#[test]
fn garbage_is_read_without_harm() {
    let body = json!({
        "model": "claude-haiku-5-5", "max_tokens": 18_446_744_073_709_551_615_u64,
        "tools": [{ "type": "bash_1" }], "system": [{ "type": "text" }],
        "messages": [{ "content": [{ "type": "tool_result", "content": [{ "type": "text" }] }] }],
    });
    let request = request("/v1/messages", &body);
    let prices = Prices::Models(PriceList::shipped());
    // Sums stop at the largest amount.
    assert_eq!(prices.quote(&request).most, Ok(Money::MAX));
    let usage = json!({ "usage": { "input_tokens": u64::MAX, "output_tokens": u64::MAX,
        "cache_read_input_tokens": u64::MAX, "service_tier": "standard" }, "type": "message_delta" });
    let responses = [
        answer(200, "application/json", usage.to_string()),
        stream(&[usage]),
    ];
    let mut dice = Dice(3);
    for round in 0..20_000 {
        let mut request = request.clone();
        spoil(&mut request.body, &mut dice);
        let quote = prices.quote(&request);
        let mut response = responses[round % 2].clone();
        spoil(&mut response.body, &mut dice);
        if let Some(meter) = quote.meter {
            meter.cost(&response);
        }
    }
}

fn spoil(bytes: &mut Vec<u8>, dice: &mut Dice) {
    let words: [&[u8]; 6] = [b"null", b"[", b"\"", b"-1", b"{\"type\":1}", b"\xff"];
    for _ in 0..=dice.roll(3) {
        let at = usize::try_from(dice.roll(bytes.len() as u64)).unwrap();
        let end = bytes.len().min(at + usize::try_from(dice.roll(5)).unwrap());
        bytes.splice(at..end, dice.pick(&words).iter().copied());
    }
}
