//! A minimal agent that greets someone whose name it has to look up.
//!
//! When an event arrives, the agent reads `greeting` from its state and asks the outside world for
//! a name. When the result comes back, it writes `message = "<greeting>, <name>"` and finishes.
//!
//! Between those two steps the greeting lives only in this instance's memory. If the runtime evicts
//! the instance while the agent waits, it must replay the first step to get the greeting back.

use std::cell::RefCell;

#[link(wasm_import_module = "rt")]
unsafe extern "C" {
    /// Copies the value of `key` into `out` and returns its length, or -1 if the key is unset.
    fn kv_get(key_ptr: *const u8, key_len: usize, out_ptr: *mut u8, out_cap: usize) -> i32;
    /// Stages a write of `value` to `key`; it is committed when the invocation finishes.
    fn kv_put(key_ptr: *const u8, key_len: usize, value_ptr: *const u8, value_len: usize);
    /// Requests an external call; its result arrives as the next input.
    fn call(request_ptr: *const u8, request_len: usize);
}

/// Input tags, the first byte of every input.
const EVENT: u8 = 0;
const RESULT: u8 = 1;

/// Step statuses returned to the runtime.
const WAITING: i32 = 0;
const DONE: i32 = 1;

thread_local! {
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static GREETING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Returns a buffer of `len` bytes for the runtime to write the next input into.
#[unsafe(no_mangle)]
pub extern "C" fn agent_buffer(len: usize) -> *mut u8 {
    INPUT.with_borrow_mut(|input| {
        input.resize(len, 0);
        input.as_mut_ptr()
    })
}

/// Handles the input in the buffer and reports whether the agent is waiting or done.
#[unsafe(no_mangle)]
pub extern "C" fn agent_step() -> i32 {
    let input = INPUT.take();
    match input.split_first() {
        Some((&EVENT, _)) => {
            GREETING.set(Some(get("greeting")));
            let request = b"name";
            // SAFETY: the pointer and length describe `request`, which outlives the call.
            unsafe { call(request.as_ptr(), request.len()) };
            WAITING
        }
        Some((&RESULT, name)) => {
            let greeting = GREETING
                .take()
                .expect("the greeting is in memory or was replayed");
            let name = String::from_utf8_lossy(name);
            put("message", &format!("{greeting}, {name}"));
            DONE
        }
        _ => panic!("unknown input"),
    }
}

fn get(key: &str) -> String {
    let mut out = [0u8; 256];
    // SAFETY: both pointer and length pairs describe live buffers owned by this function.
    let len = unsafe { kv_get(key.as_ptr(), key.len(), out.as_mut_ptr(), out.len()) };
    let len = usize::try_from(len).unwrap_or_else(|_| panic!("state has no `{key}`"));
    String::from_utf8_lossy(&out[..len]).into_owned()
}

fn put(key: &str, value: &str) {
    // SAFETY: both pointer and length pairs describe live strings borrowed for the call.
    unsafe { kv_put(key.as_ptr(), key.len(), value.as_ptr(), value.len()) };
}
