//! Compiling the engine, which is done once for each release and kind of machine.

use wasm_encoder::{Module, RawSection};
use wasmparser::{DataKind, Operator, Parser, Payload};
use wasmtime_48::{Engine, Result, bail, format_err};

use crate::engine::compiler_config;
use crate::image;

/// What workers need of the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compiled {
    /// Its machine code, for `colossal_loader`.
    pub code: Vec<u8>,
    /// The start of a program that has loaded nothing yet. With it, a worker makes the starts of
    /// customers' programs from their scripts.
    pub blank: Vec<u8>,
}

/// Compiles `engine.wasm`. Takes about a second.
pub fn compile(engine: &[u8]) -> Result<Compiled> {
    let parts = split(engine)?;
    Ok(Compiled {
        code: Engine::new(&compiler_config())?.precompile_module(&parts.code)?,
        blank: image::save(&parts.memory, parts.pages),
    })
}

struct Parts {
    code: Vec<u8>,
    memory: Vec<u8>,
    pages: u32,
}

/// Takes the data that the linker put into the engine out of it, and makes the memory which that
/// data makes. An engine that still had its data, or the start function that clears the rest, would
/// do so over the memory of a start.
fn split(engine: &[u8]) -> Result<Parts> {
    let mut code = Module::new();
    let mut memory = Vec::new();
    let mut pages = None;
    for payload in Parser::new(0).parse_all(engine) {
        let payload = payload?;
        match &payload {
            Payload::DataSection(segments) => {
                for segment in segments.clone() {
                    let segment = segment?;
                    put(&mut memory, &segment.kind, segment.data)?;
                }
                continue;
            }
            Payload::DataCountSection { .. } | Payload::StartSection { .. } => continue,
            Payload::ImportSection(imports) => {
                for import in imports.clone().into_imports() {
                    if let wasmparser::TypeRef::Memory(memory) = import?.ty {
                        pages = Some(u32::try_from(memory.initial)?);
                    }
                }
            }
            _ => {}
        }
        if let Some((id, range)) = payload.as_section() {
            let data = &engine[range];
            code.section(&RawSection { id, data });
        }
    }
    Ok(Parts {
        code: code.finish(),
        memory,
        pages: pages.ok_or_else(|| format_err!("the engine imports no memory"))?,
    })
}

fn put(memory: &mut Vec<u8>, kind: &DataKind<'_>, data: &[u8]) -> Result<()> {
    let DataKind::Active { offset_expr, .. } = kind else {
        bail!("the engine has data that isn't loaded at the start");
    };
    let Operator::I32Const { value } = offset_expr.get_operators_reader().read()? else {
        bail!("the engine has data without a fixed place");
    };
    let start = usize::try_from(value)?;
    let end = start + data.len();
    if memory.len() < end {
        memory.resize(end, 0);
    }
    memory[start..end].copy_from_slice(data);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_compiled(sum: &str) -> bool {
        let engine = format!(
            r#"(module (import "env" "memory" (memory 1))
                (func (param v128 v128 v128) (result v128)
                    local.get 0 local.get 1 {sum}))"#
        );
        compile(&wat::parse_str(engine).unwrap()).is_ok()
    }

    #[test]
    fn an_engine_whose_sums_depend_on_the_processor_is_refused() {
        assert!(is_compiled("f32x4.add"));
        assert!(!is_compiled("local.get 2 f32x4.relaxed_madd"));
    }
}
