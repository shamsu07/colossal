//! The two modules that a running program is made of: the engine's code, which is the same for
//! everyone, and a memory to start from, which is all there is to a saved start.

use std::ops::Range;

use wasm_encoder::{
    ConstExpr, DataSection, ExportKind, ExportSection, MemorySection, MemoryType, Module,
    RawSection,
};
use wasmparser::{DataKind, Operator, Parser, Payload};

use crate::Result;

const PAGE: usize = 65536;
/// Runs of zeros are left out in pieces of this size, the system's page.
const CHUNK: usize = 4096;

/// The engine without the data that the linker put into it, and the memory which that data makes. An
/// engine that still had its data, or the start function that clears the rest, would do so over the
/// memory of a saved start.
pub(crate) fn split(engine: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut code = Module::new();
    let mut memory = Vec::new();
    for payload in Parser::new(0).parse_all(engine) {
        let payload = payload?;
        if let Payload::DataSection(segments) = &payload {
            for segment in segments.clone() {
                let segment = segment?;
                let DataKind::Active { offset_expr, .. } = segment.kind else {
                    return Err("the engine has data that isn't loaded at the start".into());
                };
                let Operator::I32Const { value } = offset_expr.get_operators_reader().read()?
                else {
                    return Err("the engine has data without a fixed place".into());
                };
                let start = usize::try_from(value)?;
                let end = start + segment.data.len();
                if memory.len() < end {
                    memory.resize(end, 0);
                }
                memory[start..end].copy_from_slice(segment.data);
            }
        } else if let Some((id, range)) = payload.as_section()
            && !matches!(
                payload,
                Payload::DataCountSection { .. } | Payload::StartSection { .. }
            )
        {
            let data = &engine[usize::try_from(range.start)?..usize::try_from(range.end)?];
            code.section(&RawSection { id, data });
        }
    }
    Ok((code.finish(), memory))
}

/// A module that has nothing but this memory, at least `pages` long, and exports it.
pub(crate) fn wrap(memory: &[u8], pages: u64) -> Result<Vec<u8>> {
    let used = u64::try_from(memory.len().div_ceil(PAGE))?;
    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: pages.max(used),
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    let mut data = DataSection::new();
    for run in used_runs(memory) {
        let offset = ConstExpr::i32_const(u32::try_from(run.start)?.cast_signed());
        data.active(0, &offset, memory[run].iter().copied());
    }
    let mut module = Module::new();
    module.section(&memories).section(&exports).section(&data);
    Ok(module.finish())
}

/// The parts of the memory that aren't zero, in whole chunks.
fn used_runs(memory: &[u8]) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (index, chunk) in memory.chunks(CHUNK).enumerate() {
        if chunk.iter().all(|byte| *byte == 0) {
            continue;
        }
        let start = index * CHUNK;
        let end = start + chunk.len();
        match runs.last_mut() {
            Some(run) if run.end == start => run.end = end,
            _ => runs.push(start..end),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapped_memory_leaves_out_only_zeros() {
        let mut memory = vec![0; 5 * CHUNK + 10];
        memory[CHUNK + 7] = 1;
        memory[2 * CHUNK] = 2;
        memory[5 * CHUNK + 9] = 3;
        assert_eq!(
            used_runs(&memory),
            [CHUNK..3 * CHUNK, 5 * CHUNK..5 * CHUNK + 10]
        );

        let module = wrap(&memory, 3).unwrap();
        let (_, unwrapped) = split(&module).unwrap();
        assert_eq!(unwrapped, memory);
    }
}
