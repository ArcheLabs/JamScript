use jamscript_target_native::compile;
use std::{fs, process::Command};

const COUNTER: &str = include_str!("../../../examples/jam-native-counter/service.ts");
const INVENTORY: &str = include_str!("../../../examples/jam-native-inventory/service.ts");

// Run the exact emitted Rust against a host store, independently of the guest linker.
fn run(source: &str, checks: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("program.rs");
    let bin = dir.path().join("run");
    fs::write(
        &path,
        format!("{}\nfn main(){{{checks}}}", compile(source).unwrap().rust),
    )
    .unwrap();
    assert!(Command::new("rustc")
        .arg("--edition=2024")
        .arg(&path)
        .arg("-o")
        .arg(&bin)
        .status()
        .unwrap()
        .success());
    assert!(Command::new(bin).status().unwrap().success());
}

#[test]
fn counter_legacy_and_overflow() {
    run(
        COUNTER,
        r#"
    assert!(decode(&[0;7]).is_none() && decode(&[0;9]).is_none());
    let mut total=None;
    for delta in [3u64,5,u64::MAX]{
        let old=total;
        let accepted=apply(&delta.to_le_bytes(),|_|old,|k,v|{assert_eq!(k,b"counter/v1");total=Some(v)});
        assert_eq!(accepted.is_some(),delta!=u64::MAX);
    }
    assert_eq!(total,Some(8));"#,
    )
}

#[test]
fn inventory_atomic_and_exact_selector() {
    run(
        INVENTORY,
        r#"
    let mut state=std::collections::BTreeMap::<Vec<u8>,u64>::new();
    let receive=[82,239,104,121,201,153,54,97];
    let sell=[161,19,138,67,198,157,64,183];
    assert!(decode(&[0;16]).is_none());
    assert!(decode(&[receive, [0;8]].concat()).is_none());
    for (op,args,ok) in [(receive,vec![3u64,4],true),(sell,vec![5],true),(sell,vec![8],false),(receive,vec![u64::MAX,2],false)]{
        let mut p=op.to_vec();
        for arg in args { p.extend(arg.to_le_bytes()); }
        let old=state.clone();
        let accepted=apply(&p, |k|old.get(k).copied(),|k,v|{assert!(ok);state.insert(k.to_vec(),v);});
        assert_eq!(accepted.is_some(),ok);
    }
    assert_eq!(state[b"stock/v1".as_slice()],7);
    assert_eq!(state[b"sales/v1".as_slice()],5);
    "#,
    )
}

#[test]
fn sequential_writes_and_lazy_defaults() {
    run(
        &COUNTER.replace(
            "count.set((count.get() ?? 0n) + input.delta);",
            "count.set(21n / input.delta); count.set((count.get() ?? (1n / 0n)) % 5n);",
        ),
        r#"
    assert_eq!(apply(&[0;8], |_|panic!(),|_,_|panic!()),None);
    let mut value=None;
    assert_eq!(apply(&3u64.to_le_bytes(), |_|panic!(),|_,v|value=Some(v)),Some(()));
    assert_eq!(value,Some(2));
    "#,
    )
}

#[test]
fn rejects_unimplemented_or_ambiguous_programs() {
    for (a, b) in [
        ("publicAction()", "wallet()"),
        ("publicAction()", "publicAction(foo())"),
        ("delta: u64", "delta: u32"),
        ("increment", "count"),
        ("input.delta", "input.missing"),
        ("0n", "18446744073709551616n"),
        ("count.set", "return; count.set"),
        ("count.set", "other.set"),
        ("count.get()", "count.get(1n)"),
        ("execute(", "async execute("),
        ("+ input", "** input"),
        ("count.set", "log(); count.set"),
    ] {
        assert!(compile(&COUNTER.replace(a, b)).is_err(), "{b}");
    }
    assert!(compile(&INVENTORY.replace("sales/v1", "stock/v1")).is_err());
}

#[test]
fn wire_metadata_matches_dispatch() {
    let abi = compile(INVENTORY).unwrap().abi;
    assert_eq!(abi["actions"][0]["selector"], "0x52ef6879c9993661");
    assert_eq!(
        abi["actions"][0]["fields"],
        serde_json::json!(["boxes", "units"])
    );
    assert_eq!(abi["storage"]["stock"], "stock/v1");
    assert!(compile(COUNTER).unwrap().abi["actions"][0]["selector"].is_null());
}

const LIMIT: &str = include_str!("../../../examples/jam-native-limit/service.ts");

#[test]
fn typed_inputs_and_conditional_writes() {
    let abi = compile(LIMIT).unwrap().abi;
    assert_eq!(
        abi["actions"][0]["types"],
        serde_json::json!(["bool", "u64"])
    );
    assert_eq!(abi["storageTypes"]["denied"], "bool");
    assert_eq!(
        compile(COUNTER).unwrap().abi["format"],
        "jamscript-native-scalar-v1"
    );
    run(
        LIMIT,
        r#"
    assert!(decode(&[0;8]).is_none());
    assert!(decode(&[0;10]).is_none());
    for bad in 2..=255u8{
        let mut input=[0;9];
        input[0]=bad;
        assert!(apply(&input, |_|panic!(), |_,_|panic!()).is_none());
    }
    let mut used=0u64;
    for (enabled,amount,next,denied) in [(1,6u64,6,0),(0,1,6,1),(1,5,6,1),(1,4,10,0),(1,0,10,1)]{
        let mut payload=vec![enabled];
        payload.extend(amount.to_le_bytes());
        let mut writes=std::collections::BTreeMap::new();
        apply(&payload, |k| {assert_eq!(k,b"used/v1"); Some(used)},|k,v|{writes.insert(k.to_vec(),v);}).unwrap();
        assert_eq!(writes[b"denied/v1".as_slice()],denied);
        assert_eq!(writes.get(b"used/v1".as_slice()).copied(),(denied==0).then_some(next));
        used=next;
    }
    "#,
    );
}

#[test]
fn short_circuit_and_branch_scope() {
    let source = COUNTER.replace(
        "count.set((count.get() ?? 0n) + input.delta);",
        "const zero = input.delta === 0n;
     if (zero || 10n / input.delta >= 2n) {
       const n = 5n; count.set(n);
     } else {
       const n = 7n; count.set(n);
     }
     if (!zero && input.delta !== 1n) {
        count.set((count.get() ?? 0n) + 1n);
     }",
    );
    run(
        &source,
        r#"
    for (input,expected) in [(0u64,5),(1,5),(2,6),(10,8)]{
        let mut writes=vec![];
        apply(&input.to_le_bytes(),|_|panic!(),|_,v|writes.push(v)).unwrap();
        assert_eq!(writes,vec![expected]);
    }
    "#,
    );
    assert!(compile(&source.replace(
        "count.set(n);\n     }\n     if",
        "count.set(n);\n     } count.set(n);\n     if"
    ))
    .is_err());
}

#[test]
fn rejects_type_errors_and_shadowing() {
    for (from, to) in [
        ("if (allowed)", "if (input.amount)"),
        ("input.amount > 0n", "input.amount > false"),
        ("denied.set(true)", "denied.set(1n)"),
        ("const allowed", "const current"),
        ("const current", "const used"),
        ("current + input.amount", "current + true"),
        ("used.get() ?? 0n", "used.get() ?? false"),
        ("input.enabled &&", "input.amount &&"),
        ("const allowed", "let allowed"),
        ("const current", "const input"),
        ("u64, bool", "u64"),
    ] {
        let changed = LIMIT.replace(from, to);
        assert_ne!(changed, LIMIT);
        assert!(compile(&changed).is_err(), "{to}");
    }
}

#[test]
fn mixed_action_offsets_and_boolean_storage() {
    let service = INVENTORY
        .replace("state, u64", "state, u64, bool")
        .replace(
            "boxes: u64, units: u64",
            "boxes: u64, enabled: bool, units: u64",
        )
        .replace(
            "const stock =",
            "const active = state({schema: \"active/v1\", value: bool}); const stock =",
        )
        .replace(
            "stock.set((stock.get() ?? 0n) + input.boxes * input.units);",
            "if ((active.get() ?? false) === input.enabled) {
            stock.set(input.boxes * input.units);
            active.set(!input.enabled);
        }",
        );
    run(
        &service,
        r#"
    let mut p = vec![82,239,104,121,201,153,54,97];
    p.extend(258u64.to_le_bytes());
    p.push(0);
    p.extend(3u64.to_le_bytes());
    let mut writes=std::collections::BTreeMap::new();
    apply(&p, |_|None, |k,v| {writes.insert(k.to_vec(),v);}).unwrap();
    assert_eq!(writes[b"stock/v1".as_slice()],774);
    assert_eq!(writes[b"active/v1".as_slice()],1);
    assert_eq!(apply(&p, |_| Some(1), |_,_|panic!()),Some(()));
    assert_eq!(apply(&p, |_| Some(2), |_,_|panic!()),None);
    p[16]=2;
    assert!(decode(&p).is_none());
    "#,
    );
}
