//! How wasmtime is set up, which has to be the same where the engine is compiled and where it runs.

use wasmtime_48::Config;

/// JavaScript's own limit has to end a deep recursion first, since that one is the same everywhere.
const WASM_STACK: usize = 8 << 20;
/// WebAssembly runs on its thread's stack, so that has to have room for more. If it hadn't, a
/// program could end its process by recursing.
pub(crate) const THREAD_STACK: u64 = 4 * WASM_STACK as u64;

pub(crate) fn config() -> Config {
    let mut config = Config::new();
    config
        // Without these two, programs could tell processors apart.
        .cranelift_nan_canonicalization(true)
        .wasm_relaxed_simd(false)
        .async_stack_size(WASM_STACK)
        .max_wasm_stack(WASM_STACK)
        // Nobody reads the engine's own stack traces, and they take a fifth of the compiled code.
        .wasm_backtrace_max_frames(None)
        .native_unwind_info(false)
        .generate_address_map(false)
        // The other way takes a thread, which a worker doesn't have.
        .macos_use_mach_ports(false);
    config
}
