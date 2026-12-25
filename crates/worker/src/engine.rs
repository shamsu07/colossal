//! How wasmtime is set up, which has to be the same where the engine is compiled and where it runs.

use wasmtime_48::Config;

/// JavaScript's own limit has to end a deep recursion first, since that one is the same everywhere.
const WASM_STACK: usize = 8 << 20;
/// The stack for a thread that runs programs. WebAssembly runs on it, so it has room for more: a
/// program could otherwise end its process by recursing.
pub const THREAD_STACK: usize = 4 * WASM_STACK;

/// For running what was compiled.
pub(crate) fn config() -> Config {
    let mut config = Config::new();
    config
        .async_stack_size(WASM_STACK)
        .max_wasm_stack(WASM_STACK)
        // Without this, programs could tell processors apart.
        .wasm_relaxed_simd(false)
        // Nobody reads the engine's own stack traces, and they take a fifth of the compiled code.
        .wasm_backtrace_max_frames(None)
        .native_unwind_info(false)
        .generate_address_map(false)
        // The other way takes a thread, which a worker doesn't have.
        .macos_use_mach_ports(false);
    #[cfg(feature = "compiler")]
    config.enable_compiler(false);
    config
}

#[cfg(feature = "compiler")]
pub(crate) fn compiler_config() -> Config {
    let mut config = config();
    config
        .enable_compiler(true)
        // Programs could tell processors apart by these as well.
        .cranelift_nan_canonicalization(true);
    config
}
