//! Stand-ins for the kinds of agents people run. `examples/workload` drives them and fakes the
//! model and tools that they call.
//!
//! An event is `SEQUENCE KIND [ARGUMENT]`. Whatever its kind, an agent keeps the sequence of the
//! last event it finished in `count`, and sets `gap` for good if it ever misses one.

use std::cell::RefCell;

#[link(wasm_import_module = "rt")]
unsafe extern "C" {
    /// Copies the value of `key` into `out` and returns its length, or -1 if the key is unset.
    fn kv_get(key_ptr: *const u8, key_len: usize, out_ptr: *mut u8, out_cap: usize) -> i32;
    /// Stages a write of `value` to `key`; it is committed when the invocation finishes.
    fn kv_put(key_ptr: *const u8, key_len: usize, value_ptr: *const u8, value_len: usize);
    /// Requests an external call; its result arrives as the next input.
    fn call(request_ptr: *const u8, request_len: usize);
    /// Sends a message to the agent that `handle` names.
    fn send(handle: u64, message_ptr: *const u8, message_len: usize);
    /// The time at which this step started, in nanoseconds since 1970.
    fn now() -> i64;
}

const EVENT: u8 = 0;
const RESULT: u8 = 1;
const FAILED: u8 = 3;

const WAITING: i32 = 0;
const DONE: i32 = 1;

/// What a chat keeps of its conversation, and sends to the model again with each message.
const CONTEXT: usize = 32 << 10;
/// Rounds of a model call and a tool call. The model gets everything so far each time.
const TOOL_ROUNDS: u32 = 12;
/// Pieces in which a streamed answer arrives, each from a call of its own.
const PIECES: u32 = 24;
const SUMMARY: usize = 64 << 10;

/// What an invocation has in memory while it waits.
struct Task {
    kind: String,
    sequence: String,
    started: i64,
    /// Milliseconds that the services say they took.
    waited: u64,
    results: u32,
    /// How many of the results say only that the call failed.
    failed: u32,
    text: Vec<u8>,
}

thread_local! {
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static TASK: RefCell<Option<Task>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
pub extern "C" fn agent_buffer(len: usize) -> *mut u8 {
    INPUT.with_borrow_mut(|input| {
        input.resize(len, 0);
        input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn agent_step() -> i32 {
    let input = INPUT.take();
    match input.split_first() {
        Some((&EVENT, b"mail")) => {
            let mail = get("mail").map_or(0, |mail| number(&mail));
            put("mail", &(mail + 1).to_string());
            DONE
        }
        Some((&EVENT, event)) => start(str::from_utf8(event).expect("events are text")),
        Some((&RESULT, result)) => {
            let mut task = take_task();
            let split = result.iter().position(|&byte| byte == b'\n');
            let (took, body) = result.split_at(split.expect("a service says how long it took"));
            task.waited += number(str::from_utf8(took).expect("a number"));
            resume(task, &body[1..])
        }
        Some((&FAILED, reason)) => {
            let mut task = take_task();
            task.failed += 1;
            resume(task, &[b"the call failed: ", reason].concat())
        }
        _ => panic!("unknown input"),
    }
}

fn take_task() -> Task {
    TASK.take().expect("the task is in memory or was replayed")
}

fn start(event: &str) -> i32 {
    let mut words = event.split(' ');
    let sequence = words.next().expect("a sequence").to_owned();
    let kind = words.next().expect("a kind").to_owned();
    let argument = words.next().map_or(0, number);
    let mut task = Task {
        kind,
        sequence,
        // SAFETY: it takes nothing and returns a number.
        started: unsafe { now() },
        waited: 0,
        results: 0,
        failed: 0,
        text: Vec::new(),
    };
    match &*task.kind {
        "chat" => {
            task.text = get("history").unwrap_or_default().into_bytes();
            task.text.extend_from_slice(event.as_bytes());
            request("llm", &task.text);
        }
        "tools" => {
            task.text.extend_from_slice(event.as_bytes());
            request("llm", &task.text);
        }
        "stream" => request("stream", b"0"),
        "document" => {
            task.text.extend_from_slice(event.as_bytes());
            request("document", &task.text);
        }
        "crunch" => {
            let digest = (0..argument).fold(1, mix);
            put("digest", &digest.to_string());
            return finish(&task);
        }
        "team" => {
            // SAFETY: the pointer and length describe a message that outlives the call.
            unsafe { send(argument, b"mail".as_ptr(), 4) };
            return finish(&task);
        }
        "rogue" => {
            // After a failure its user asks again, and then it behaves.
            let failed = get("rt.failed");
            if failed == get("seen") {
                misbehave(argument);
            }
            put("seen", &failed.unwrap_or_default());
            return finish(&task);
        }
        kind => panic!("unknown kind {kind}"),
    }
    TASK.set(Some(task));
    WAITING
}

/// Goes on with what a call brought back. If the call failed, `body` says so, and its user reads
/// that in the answer.
fn resume(mut task: Task, body: &[u8]) -> i32 {
    task.results += 1;
    match &*task.kind {
        "chat" => {
            task.text.extend_from_slice(body);
            let from = task.text.len().saturating_sub(CONTEXT);
            put_bytes("history", &task.text[from..]);
            return finish(&task);
        }
        "tools" => {
            task.text.extend_from_slice(body);
            if task.results == 2 * TOOL_ROUNDS {
                put_bytes("answer", body);
                return finish(&task);
            }
            if task.results % 2 == 1 {
                request("tool", body);
            } else {
                request("llm", &task.text);
            }
        }
        "stream" => {
            task.text.extend_from_slice(body);
            if task.results == PIECES || task.failed > 0 {
                put_bytes("answer", &task.text);
                return finish(&task);
            }
            request("stream", task.results.to_string().as_bytes());
        }
        "document" if task.results == 1 && task.failed == 1 => request("document", &task.text),
        "document" => {
            let digest = body.iter().fold(1, |sum, &byte| mix(sum, u64::from(byte)));
            put("digest", &digest.to_string());
            put_bytes("summary", &body[..body.len().min(SUMMARY)]);
            return finish(&task);
        }
        kind => panic!("no call out for {kind}"),
    }
    TASK.set(Some(task));
    WAITING
}

/// Fails the invocation in one of the ways the runtime must contain.
fn misbehave(way: u64) {
    match way {
        1 => panic!("a bug"),
        2 => {
            let mut digest = 1;
            loop {
                digest = mix(digest, std::hint::black_box(digest));
            }
        }
        3 => {
            let mut hoard = Vec::new();
            loop {
                hoard.push(std::hint::black_box(vec![1_u8; 1 << 20]));
            }
        }
        _ => {
            let value = vec![b'x'; 1 << 20];
            for key in 0..64 {
                put_bytes(&key.to_string(), &value);
            }
        }
    }
}

fn finish(task: &Task) -> i32 {
    let count = get("count").map_or(0, |count| number(&count));
    if number(&task.sequence) != count + 1 {
        put("gap", &format!("{} after {count}", task.sequence));
    }
    // SAFETY: it takes nothing and returns a number.
    let took = (unsafe { now() } - task.started) / 1_000_000;
    put("took", &took.to_string());
    put("waited", &task.waited.to_string());
    put("failed_calls", &task.failed.to_string());
    put("count", &task.sequence);
    DONE
}

fn mix(sum: u64, value: u64) -> u64 {
    (sum ^ value)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .rotate_left(29)
}

fn number(text: &str) -> u64 {
    text.parse().expect("a decimal number")
}

fn request(endpoint: &str, body: &[u8]) {
    let request = [endpoint.as_bytes(), b"\n", body].concat();
    // SAFETY: the pointer and length describe `request`, which outlives the call.
    unsafe { call(request.as_ptr(), request.len()) };
}

fn get(key: &str) -> Option<String> {
    let mut out = vec![0; SUMMARY];
    // SAFETY: both pointer and length pairs describe live buffers owned by this function.
    let len = unsafe { kv_get(key.as_ptr(), key.len(), out.as_mut_ptr(), out.len()) };
    out.truncate(usize::try_from(len).ok()?);
    Some(String::from_utf8(out).expect("state is text"))
}

fn put(key: &str, value: &str) {
    put_bytes(key, value.as_bytes());
}

fn put_bytes(key: &str, value: &[u8]) {
    // SAFETY: both pointer and length pairs describe live strings borrowed for the call.
    unsafe { kv_put(key.as_ptr(), key.len(), value.as_ptr(), value.len()) };
}
