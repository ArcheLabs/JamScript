//! Experimental single-action JAM target. Only lower a fully matched AST.
use jamscript_ir::{AuthKind, StateKind, TypeIr};
use swc_common::{EqIgnoreSpan, FileName, SourceMap};
use swc_ecma_ast::Module;
use swc_ecma_parser::{parse_file_as_module, Syntax};

fn module(source: &str) -> Result<Module, String> {
    let file = SourceMap::default().new_source_file(FileName::Anon.into(), source.to_owned());
    let mut errors = vec![];
    let module = parse_file_as_module(
        &file,
        Syntax::Typescript(Default::default()),
        Default::default(),
        None,
        &mut errors,
    )
    .map_err(|e| format!("{e:?}"))?;
    if !errors.is_empty() {
        return Err(format!("{errors:?}"));
    }
    Ok(module)
}

fn lower(source: &str) -> Result<String, String> {
    let ir = jamscript_parser::parse_service_v03(source, "native", "0.1.0", &[])
        .map_err(|e| e.to_string())?;
    let ([s], [a]) = (ir.states.as_slice(), ir.actions.as_slice()) else {
        return Err("expected one state and one action".into());
    };
    let [f] = a.input.as_slice() else {
        return Err("expected a single argument".into());
    };
    if a.auth != AuthKind::Public
        || f.ty != TypeIr::U64
        || s.kind != StateKind::Scalar
        || s.value_type != TypeIr::U64
        || !s
            .schema
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
    {
        return Err(
            "only public u64 scalar additions with simple schema keys are supported".into(),
        );
    }
    // ScriptC IR retains the body as source. Check every statement, including
    // imports and binding names, before choosing the checked-add implementation.
    let expected = format!(
        r#"import {{action,publicAction,state,u64}} from "jam";
       const {state}=state({{schema:"{key}",value:u64}});
       export const {action}=action({{
         auth:publicAction(),input:{{{field}:u64}},
         execute(ctx,input){{ {state}.set(({state}.get() ?? 0n) + input.{field}); }}
       }});"#,
        state = s.name,
        key = s.schema,
        action = a.name,
        field = f.name
    );
    let reserved = ["ctx", "input", "state", "action", "publicAction", "u64"];
    if reserved.contains(&s.name.as_str())
        || reserved.contains(&a.name.as_str())
        || a.name == s.name
        || !f
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || !module(source)?.eq_ignore_span(&module(&expected)?)
    {
        return Err("unsupported program: expected a public scalar checked addition".into());
    }
    Ok(format!("const KEY: &[u8] = b{:?};", s.schema))
}

fn main() -> Result<(), String> {
    let path = std::env::args_os().nth(1).ok_or("expected service.ts")?;
    println!(
        "{}",
        lower(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const EXAMPLE: &str = include_str!("../../../examples/jam-native-counter/service.ts");
    #[test]
    fn compiles_schema() {
        assert_eq!(
            lower(&EXAMPLE.replace("counter/v1", "votes/v2")).unwrap(),
            "const KEY: &[u8] = b\"votes/v2\";"
        );
    }
    #[test]
    fn rejects_other_semantics() {
        for (from, to) in [
            ("publicAction()", "wallet()"),
            ("+ input", "- input"),
            ("0n", "1n"),
            ("delta: u64", "delta: u32"),
            ("count.set", "return; count.set"),
            ("increment", "count"),
            ("counter/v1", "key with spaces"),
        ] {
            assert!(lower(&EXAMPLE.replace(from, to)).is_err());
        }
    }
}
