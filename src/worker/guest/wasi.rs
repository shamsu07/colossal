//! The WASI calls that language runtimes such as Go's make, answered only from what the step has
//! recorded so replay stays exact. There are no arguments, environment or files. Clocks read the
//! step's time plus 1 ns per read, randomness is the step's stream, and sleeping or exiting traps.
//!
//! The design links such a shim into the guest. Go's linker cannot, so the host provides it.

use wasmtime::{Caller, Linker, Result, bail};

use super::{Context, memory, random};

const SUCCESS: i32 = 0;
const BADF: i32 = 8;

pub(super) fn add_to_linker(linker: &mut Linker<Context>) -> Result<()> {
    const WASI: &str = "wasi_snapshot_preview1";
    linker.func_wrap(WASI, "args_sizes_get", nothing)?;
    linker.func_wrap(WASI, "args_get", |_: u32, _: u32| SUCCESS)?;
    linker.func_wrap(WASI, "environ_sizes_get", nothing)?;
    linker.func_wrap(WASI, "environ_get", |_: u32, _: u32| SUCCESS)?;
    linker.func_wrap(WASI, "clock_time_get", clock_time_get)?;
    linker.func_wrap(
        WASI,
        "random_get",
        |caller: Caller<'_, Context>, ptr: u32, len: u32| {
            random(caller, ptr, len).map(|()| SUCCESS)
        },
    )?;
    linker.func_wrap(WASI, "fd_write", |_: u32, _: u32, _: u32, _: u32| BADF)?;
    linker.func_wrap(WASI, "sched_yield", || SUCCESS)?;
    linker.func_wrap(
        WASI,
        "poll_oneoff",
        |_: u32, _: u32, _: u32, _: u32| -> Result<i32> { bail!("the agent tried to sleep") },
    )?;
    linker.func_wrap(WASI, "proc_exit", |code: u32| -> Result<()> {
        bail!("the agent exited with code {code}")
    })?;
    Ok(())
}

/// No arguments or environment variables.
fn nothing(mut caller: Caller<'_, Context>, count: u32, size: u32) -> Result<i32> {
    let memory = memory(&mut caller)?;
    memory.write(&mut caller, usize::try_from(count)?, &0u32.to_le_bytes())?;
    memory.write(&mut caller, usize::try_from(size)?, &0u32.to_le_bytes())?;
    Ok(SUCCESS)
}

fn clock_time_get(
    mut caller: Caller<'_, Context>,
    _clock: u32,
    _precision: u64,
    time: u32,
) -> Result<i32> {
    let context = caller.data_mut();
    let now = context.time + context.clock_reads;
    context.clock_reads += 1;
    memory(&mut caller)?.write(&mut caller, usize::try_from(time)?, &now.to_le_bytes())?;
    Ok(SUCCESS)
}
