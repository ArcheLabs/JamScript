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
