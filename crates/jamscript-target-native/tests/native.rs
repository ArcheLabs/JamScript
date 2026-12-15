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
        format!(
            "#![allow(dead_code)]\n{}\nfn main(){{{checks}}}",
            compile(source).unwrap().rust
        ),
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

const ACCOUNTS: &str = include_str!("../../../examples/jam-native-accounts/service.ts");

#[test]
fn account_layout_and_atomic_transfer() {
    let abi = compile(ACCOUNTS).unwrap().abi;
    assert_eq!(abi["queries"]["getAccount"], "accounts");
    assert_eq!(
        abi["storageTypes"]["accounts"]["prefix"],
        serde_json::json!(service_runtime_core::application_key_v1(b"accounts/v1", &[]).unwrap())
    );
    run(
        ACCOUNTS,
        r#"
    let a=[1u8;32];
    let b=[2u8;32];
    let transfer=|to:&[u8],n:u64|[&[248,94,61,230,178,87,60,158][..],&a[..],to,&n.to_le_bytes()].concat();
    let key=|id:&[u8]|[b"\x01\x0b\x00accounts/v1".as_slice(),id].concat();
    let record=|n:u64,c:u64|[n.to_le_bytes(),c.to_le_bytes()].concat();
    let load=|k:&[u8]|if k==key(&a){Some(record(100,1))}else{None};
    let mut writes=std::collections::BTreeMap::new();
    apply_bytes(&transfer(&b,30),load,|k,v|{writes.insert(k.to_vec(),v.to_vec());}).unwrap();
    assert_eq!(writes[&key(&a)],record(70,2));
    assert_eq!(writes[&key(&b)],record(30,1));
    assert_eq!(writes.len(),2);
    for p in [transfer(&a,10),transfer(&b,101),transfer(&b,0)]{
        apply_bytes(&p,load,|_,_|panic!()).unwrap();
    }
    assert!(decode(&transfer(&b[..31],1)).is_none());
    assert!(apply_bytes(&transfer(&b,1),|_|Some(vec![0;15]),|_,_|panic!()).is_none());
    // Credit overflows after the debit was staged. Nothing reaches storage.
    assert!(apply_bytes(&transfer(&b,1),|_|Some(record(u64::MAX,0)),|_,_|panic!()).is_none());
    "#,
    );
}

#[test]
fn repeated_map_keys_read_staged_values_and_preserve_namespaces() {
    run(
        r#"
    import { action, publicAction, stateMap, u64, address, query } from "jam";
    const first=stateMap({schema:"a",key:address,value:u64});
    const second=stateMap({schema:"ab",key:address,value:u64});
    export const write=action({auth:publicAction(),input:{x:address,y:address},execute(ctx,input){
        first.set(input.x,10n);
        const n=first.get(input.y) ?? 0n;
        second.set(input.x,n);
        first.set(input.y,n+1n);
    }});
    export const read=query(first);
    "#,
        r#"
    let mut results=vec![];
    apply_bytes(&[9;64],|_|panic!(),|k,v|results.push((k.to_vec(),v.to_vec()))).unwrap();
    assert_eq!(results.len(),2);
    assert_eq!(&results[0].0[..4],b"\x01\x01\x00a");
    assert_eq!(&results[1].0[..5],b"\x01\x02\x00ab");
    assert_eq!(results[0].1,11u64.to_le_bytes());
    assert_eq!(results[1].1,10u64.to_le_bytes());
    "#,
    )
}

#[test]
fn invalid_map_programs_fail_compilation() {
    for (from, to) in [
        ("key: address", "key: u64"),
        ("accounts.get(input.owner)", "accounts.get(input.amount)"),
        ("accounts.set(input.from,", "accounts.set(input.amount,"),
        ("sender.balance", "sender.missing"),
        ("changes: old.changes + 1n", "changes: false"),
        ("balance: 0n, changes: 0n", "balance: 0n"),
        ("query(accounts)", "query(missing)"),
        ("input.from !== input.to", "input.from !== input.amount"),
        ("balance: u64, changes: u64", "balance: u64, balance: u64"),
    ] {
        assert!(compile(&ACCOUNTS.replace(from, to)).is_err(), "{to}");
    }
}

#[test]
fn mixed_storage_and_fixed_record_fields() {
    run(
        r#"
    import { action, publicAction, state, stateMap, record, address, bool, u64, query } from "jam";
    const Profile=record({owner:address, active:bool});
    const entries=stateMap({schema:"profiles",key:address,value:Profile});
    const total=state({schema:"total",value:u64});
    export const register=action({auth:publicAction(),input:{who:address},execute(ctx,input){
        const p=entries.get(input.who) ?? {active:false,owner:input.who};
        if (!p.active) {
            entries.set(input.who,{active:true, owner:p.owner});
            total.set((total.get() ?? 0n)+1n);
        }
    }});
    export const count=query(total);
    "#,
        r#"
    let mut writes=std::collections::BTreeMap::new();
    apply_bytes(&[7;32],|_|None,|k,v|{writes.insert(k.to_vec(),v.to_vec());}).unwrap();
    assert_eq!(writes[b"total".as_slice()],1u64.to_le_bytes());
    let key=[b"\x01\x08\x00profiles".as_slice(),&[7;32]].concat();
    assert_eq!(writes[&key],[&[7;32][..],&[1][..]].concat());
    apply_bytes(&[7;32],|k|writes.get(k).cloned(),|_,_|panic!()).unwrap();
    let load=|k:&[u8]|if k==b"total"{Some(u64::MAX.to_le_bytes().to_vec())}else{None};
    assert!(apply_bytes(&[7;32],load,|_,_|panic!()).is_none());
    assert!(apply_bytes(&[7;32],|_|Some(vec![2;33]),|_,_|panic!()).is_none());
    "#,
    )
}

#[test]
fn wallet_requires_explicit_domain_and_unambiguous_sender() {
    use jamscript_target_native::compile_with_domain;
    let src = include_str!("../../../examples/jam-native-wallet/service.ts");
    let build = |source: &str| compile_with_domain(source, Some([9; 32]));
    assert!(compile(src).is_err());
    assert!(build(COUNTER).is_err());
    assert!(build(&src.replace("from", "owner")).is_err());
    assert!(
        build(&src.replace("from: address, to: address", "to: address, from: address")).is_err()
    );
    assert!(build(
        &src.replace("action, wallet", "action, publicAction, wallet")
            .replacen("wallet()", "publicAction()", 1)
    )
    .is_err());
    let program = build(src).unwrap();
    assert_eq!(program.abi["actions"][0]["auth"], "ed25519-v1");
    assert_eq!(program.abi["domain"][0], 9);
}

#[test]
fn dual_profile_is_explicit_and_signed_only() {
    use jamscript_target_native::compile_wallet;
    let wallet = include_str!("../../../examples/jam-native-wallet/service.ts");
    assert!(compile_wallet(wallet, None, true).is_err());
    assert!(compile_wallet(COUNTER, Some([1; 32]), true).is_err());
    let p = compile_wallet(wallet, Some([1; 32]), true).unwrap();
    assert!(p.abi["actions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["auth"] == "dual-v1"));
}

#[test]
fn address_literals_are_exactly_32_bytes() {
    let source = include_str!("../../../examples/jam-native-accounts/service.ts");
    let with = |hex: &str| {
        source.replace(
            "input.from !== input.to",
            &format!("input.from !== \"{hex}\""),
        )
    };
    assert!(compile(&with(&format!("0x{}", "ab".repeat(32)))).is_ok());
    for invalid in ["0x01", "not an address", &format!("0x{}", "zz".repeat(32))] {
        assert!(compile(&with(invalid)).is_err());
    }
}
