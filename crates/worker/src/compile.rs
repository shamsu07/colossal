//! Compiling the engine, which is done once for each release and kind of machine.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use wasm_encoder::{Module, RawSection};
use wasmparser::{DataKind, Operator, Parser, Payload};
use wasmtime_48::{Engine, Result, bail, format_err};

use crate::engine::compiler_config;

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
        blank: parts.memory,
    })
}

/// Names what [`compile`] makes here. Code that was made under another name may not run: it is for
/// another version of wasmtime, other settings or another processor.
pub fn compiler() -> Result<u64> {
    let mut hash = DefaultHasher::new();
    let engine = Engine::new(&compiler_config())?;
    engine.precompile_compatibility_hash().hash(&mut hash);
    Ok(hash.finish())
}

struct Parts {
    code: Vec<u8>,
    memory: Vec<u8>,
}

/// Takes the data that the linker put into the engine out of it, and makes the memory which that
/// data makes. An engine that still had its data, or the start function that clears the rest, would
/// do so over the memory of a start.
fn split(engine: &[u8]) -> Result<Parts> {
    let mut code = Module::new();
    let mut memory = Vec::new();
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
                    if let wasmparser::TypeRef::Memory(ty) = import?.ty {
                        memory = vec![0; usize::try_from(ty.initial)? * 65536];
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
    if memory.is_empty() {
        bail!("the engine imports no memory");
    }
    Ok(Parts {
        code: code.finish(),
        memory,
    })
}

fn put(memory: &mut [u8], kind: &DataKind<'_>, data: &[u8]) -> Result<()> {
    let DataKind::Active { offset_expr, .. } = kind else {
        bail!("the engine has data that isn't loaded at the start");
    };
    let Operator::I32Const { value } = offset_expr.get_operators_reader().read()? else {
        bail!("the engine has data without a fixed place");
    };
    let start = usize::try_from(value)?;
    memory
        .get_mut(start..start + data.len())
        .ok_or_else(|| format_err!("the engine has data outside of its memory"))?
        .copy_from_slice(data);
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
    fn a_blank_start_is_the_whole_memory_of_the_engine() {
        let blank = |engine: &str| {
            let compiled = compile(&wat::parse_str(engine).unwrap());
            compiled.ok().map(|compiled| compiled.blank)
        };
        let mut memory = vec![0; 2 * 65536];
        memory[65536..65538].copy_from_slice(b"ab");
        let begins = r#"(module (import "env" "memory" (memory 2)) (data (i32.const"#;
        assert_eq!(blank(&format!(r#"{begins} 65536) "ab"))"#)), Some(memory));
        assert_eq!(blank(&format!(r#"{begins} 131071) "ab"))"#)), None);
        assert_eq!(blank("(module (memory 2))"), None);
    }

    #[test]
    fn an_engine_whose_sums_depend_on_the_processor_is_refused() {
        assert!(is_compiled("f32x4.add"));
        assert!(!is_compiled("local.get 2 f32x4.relaxed_madd"));
    }
}
