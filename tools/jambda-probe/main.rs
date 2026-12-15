//! Execute JamScript fixtures in Jambda GuestSpec without a consensus node.
#![feature(generic_const_exprs)]
#![allow(incomplete_features)]
use jambda_accumulate::progress_accumulate;
use jambda_mem_db::MemDb;
use jambda_refine::{ImportProofBundle, WorkReportInput};
use jambda_state_backend::StateBackend;
use jp_core_primitives::{
    blake2b,
    crypto::OpaqueHash,
    simple::{ByteSequence, TimeSlot},
    spec::{ChainSpec, TinySpec as Tiny},
    state::{StoreKey, StoreValue},
    types::{PreimagesMapEntry, ServiceInfo},
    work::{PreimagesLookups, RefineContext, WorkExecResult, WorkItem, WorkPackage},
};
use jp_vm_engine::InnerEngine;
use jp_vm_primitives::{ExitKind, RegIndexs, VmBackend};
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
struct GuestSpec;
impl ChainSpec for GuestSpec {
    const NUM_VALIDATORS: usize = Tiny::NUM_VALIDATORS;
    const NUM_CORES: usize = Tiny::NUM_CORES;
    const PREIMAGE_EXPUNGE_PERIOD: u32 = Tiny::PREIMAGE_EXPUNGE_PERIOD;
    const SLOT_DURATION: u32 = Tiny::SLOT_DURATION;
    const EPOCH_DURATION: usize = Tiny::EPOCH_DURATION;
    const CONTEST_DURATION: usize = Tiny::CONTEST_DURATION;
    const TICKETS_PER_VALIDATOR: u8 = Tiny::TICKETS_PER_VALIDATOR;
    const MAX_TICKETS_PER_EXTRINSIC: usize = Tiny::MAX_TICKETS_PER_EXTRINSIC;
    const ROTATION_PERIOD: usize = Tiny::ROTATION_PERIOD;
    const NUM_EC_PIECES_PER_SEGMENT: u32 = Tiny::NUM_EC_PIECES_PER_SEGMENT;
    const MAX_BLOCK_GAS: u64 = Tiny::MAX_BLOCK_GAS;
    const MAX_REFINE_GAS: u64 = Tiny::MAX_REFINE_GAS;
    const MAX_LOOKUP_ANCHORAGE: u32 = Tiny::MAX_LOOKUP_ANCHORAGE;

    // jam-types 0.2.0 omits tickets/validator, validator count and two EC fields.
    // ChainSpec has a fixed-size buffer. The guest decodes only the 122-byte prefix.
    const ENCODE_CONFIG: [u8; 134] = {
        let mut out = [0; 134];
        let mut i = 0;
        let mut j = 0;
        while i < 134 {
            if !((i >= 78 && i < 80)
                || (i >= 92 && i < 94)
                || (i >= 106 && i < 110)
                || (i >= 114 && i < 118))
            {
                out[j] = Tiny::ENCODE_CONFIG[i];
                j += 1;
            }
            i += 1;
        }
        out
    };
}
const GAS: u64 = 10_000_000;
type State = StateBackend<GuestSpec, MemDb>;

fn install(sid: u32, state: &mut State, blob: Vec<u8>) -> OpaqueHash {
    let hash = OpaqueHash(blake2b(&blob));
    let len = blob.len();
    let (af, packed) = jp_vm_predecode::to_af_and_c_blob(&blob).unwrap();
    let parts = jp_vm_predecode::GuestParts::from_c_blob(packed).unwrap();
    // Translate only opcode positions marked by the instruction bitmap.
    // JamV1 unlikely is a branch hint. Lower it to a one-byte fallthrough.
    // The unary instruction range in Jambda starts one index later (sbrk).
    // Cache this translation locally, retaining the original JAM preimage.
    let mut cache = packed.to_vec();
    let start = packed.len() - parts.k.len() - parts.c.len();
    for (pc, &op) in parts.c.iter().enumerate() {
        if parts.k[pc / 8] & (1 << (pc % 8)) == 0 {
            continue;
        }
        if op == 2 {
            cache[start + pc] = 1;
        } else if (101..=110).contains(&op) {
            cache[start + pc] = op + 1;
        }
    }
    let pk = jp_core_primitives::state::PreimageKey {
        service_id: sid,
        hash,
    };
    state.overlay.update(
        StoreKey::VmProgramArtifact(pk.into()),
        StoreValue::VmProgramArtifact(af),
    );
    state
        .overlay
        .update(StoreKey::CBlob(pk.into()), StoreValue::Auxiliary(cache));
    let mut info = ServiceInfo::new(hash, GAS, 0, 0, TimeSlot(0), 0, len as u64);
    info.balance = 1_000_000_000_000;
    state
        .overlay
        .update(StoreKey::ServiceInfo(sid), StoreValue::ServiceInfo(info));
    state.overlay.update(
        StoreKey::new_preimage_key(&sid, &hash),
        StoreValue::Preimage(PreimagesMapEntry {
            hash,
            blob: blob.into(),
        }),
    );
    state.overlay.update(
        StoreKey::new_service_lookups_key(&sid, &hash, len as u32),
        StoreValue::PreimagesLookups(PreimagesLookups(vec![TimeSlot(0)])),
    );
    hash
}

fn work(sid: u32, code_hash: OpaqueHash, slot: u32, payload: Vec<u8>) -> WorkReportInput {
    let zero = OpaqueHash([0; 32]);
    let package = WorkPackage {
        auth_code_host: 0,
        auth_code_hash: zero,
        context: RefineContext {
            anchor: OpaqueHash(blake2b(&slot.to_le_bytes())),
            state_root: zero,
            beefy_root: zero,
            lookup_anchor: zero,
            lookup_anchor_slot: TimeSlot(slot - 1),
            prerequisites: vec![],
        },
        authorization: ByteSequence::from(Vec::new()),
        authorizer_config: ByteSequence::from(Vec::new()),
        items: vec![WorkItem {
            service: sid,
            code_hash,
            refine_gas_limit: 50_000_000,
            accumulate_gas_limit: GAS,
            export_count: 0,
            payload: payload.into(),
            import_segments: vec![],
            extrinsic: vec![],
        }],
    };
    WorkReportInput {
        core_index: 0,
        work_package: Arc::new(package),
        external_data: Arc::new(vec![vec![]]),
        import_segments: Arc::new(vec![vec![]]),
        import_proofs: ImportProofBundle::default(),
    }
}

// Jambda's default refine entry uses fixed-width indices. jam-types 0.2.0
// expects compact integers for all three leading fields. Keep package
// hashing, actual PVM execution and report assembly in Jambda.
fn refine(state: &State, input: WorkReportInput) -> jp_core_primitives::work::WorkReport {
    use jambda_refine::{
        load_refine_program,
        report::{
            assemble_work_report, normalize_item_outputs, AvailabilityBuilder,
            SimpleAvailabilityBuilder,
        },
        run_one_refine_item, validate_work_bundle, AuthorizationOutput, ProgramLoad,
    };
    use jambda_state_backend::{RefineCtx, StateView};
    use jp_core_primitives::traits::JamHash;
    use jp_vm_primitives::encode_fnencode;

    validate_work_bundle::<GuestSpec, MemDb, _>(state, &input).unwrap();
    let package = &input.work_package;
    let [item] = package.items.as_slice() else {
        panic!("single work item only")
    };
    let hash = package.jam_hash();
    let read = state.refine_read();
    let ProgramLoad::Loaded(program) =
        load_refine_program::<GuestSpec, _>(&read, package, 0).unwrap()
    else {
        panic!("cannot load service")
    };
    let mut params = Vec::new();
    for n in [
        input.core_index as u64,
        0,
        item.service as u64,
        item.payload.len() as u64,
    ] {
        encode_fnencode(n, &mut params);
    }
    params.extend_from_slice(item.payload.as_slice());
    params.extend_from_slice(&hash.0);
    let auth = AuthorizationOutput {
        trace: package.authorization.clone(),
        gas_used: 0,
    };
    let ctx = RefineCtx::new(
        input.core_index,
        package.clone(),
        0,
        Arc::new(auth.trace.clone()),
        input.import_segments.clone(),
        0,
        read,
        input.external_data.clone(),
    );
    let raw = run_one_refine_item::<GuestSpec, MemDb, JamV1Backend, InnerEngine<JamV1Backend>>(
        Box::new(ctx),
        program,
        params.into(),
        item.refine_gas_limit,
        JamV1Backend,
    )
    .unwrap();
    assert!(raw.exports.is_empty());
    let results =
        normalize_item_outputs::<GuestSpec>(package, auth.trace.len(), vec![raw]).unwrap();
    let spec = <SimpleAvailabilityBuilder as AvailabilityBuilder<GuestSpec>>::build(
        hash,
        &input.encode_auditable_bundle(),
        &[],
    )
    .unwrap();
    assemble_work_report(input.core_index, package, spec, auth, &results).unwrap()
}

// Each line contains a hex payload followed by storage keys to sample.
fn main() {
    let mut args = std::env::args_os().skip(1);
    let blob = std::fs::read(args.next().expect("service.jam")).unwrap();
    let sid = args.next().unwrap().to_str().unwrap().parse().unwrap();
    let mut state = State::new(MemDb::default());
    let hash = install(sid, &mut state, blob);
    // DevNode launches a fresh VM per item. Restore only the application's
    // storage, never execution caches or state from an aborted invocation.
    let snapshot = args
        .next()
        .map(|v| v.to_str().unwrap().parse::<u32>().unwrap());
    let mut lines = std::io::stdin().lines();
    if snapshot.is_some() {
        for line in lines.by_ref() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            let (key, value) = line.split_once(' ').unwrap();
            state.overlay.update(
                StoreKey::new_service_storage_key(&sid, &hex::decode(key).unwrap().into()),
                StoreValue::ServiceStorage(hex::decode(value).unwrap()),
            );
        }
    }
    for (i, line) in lines.enumerate() {
        let line = line.unwrap();
        let mut fields = line.split_ascii_whitespace();
        let payload = hex::decode(fields.next().unwrap()).unwrap();
        let slot = snapshot.unwrap_or_else(|| u32::try_from(i + 1).unwrap());
        let consensus = Arc::make_mut(&mut state.flash.consensus);
        consensus.new_slot(&TimeSlot(slot));
        consensus.init_core_assignments();
        state.begin_txn();
        let report = refine(&state, work(sid, hash, slot, payload));
        let result = &report.results[0];
        let gas = result.refine_load.gas_used;
        let WorkExecResult::Ok(bytes) = &result.result else {
            panic!("slot {slot} gas {gas}: {:?}", result.result)
        };
        assert!(gas > 0);
        let refined = hex::encode(bytes.as_slice());
        progress_accumulate::<GuestSpec, MemDb, _, _>(&mut state, vec![report], JamV1Backend)
            .expect("accumulate");
        if snapshot.is_some() {
            println!("{slot} {gas} {refined}");
            for (key, entry) in state.overlay.iter_cache() {
                if let StoreKey::ServiceStorage(k) = key {
                    assert_eq!(k.service_id, sid);
                    if let Some(value) = entry.value.as_deref() {
                        let StoreValue::ServiceStorage(bytes) = value else {
                            panic!("invalid storage")
                        };
                        println!("{} {}", hex::encode(k.key.as_slice()), hex::encode(bytes));
                    }
                }
            }
            println!("END");
            return;
        }
        // Keep the overlay across slots. No database or finality claims.
        print!("{slot} {gas} {refined}");
        for field in fields {
            let key = StoreKey::new_service_storage_key(&sid, &hex::decode(field).unwrap().into());
            match state
                .overlay
                .cache_first_get::<false>(&key)
                .unwrap()
                .as_deref()
            {
                Some(StoreValue::ServiceStorage(value)) => print!(" {}", hex::encode(value)),
                None => print!(" -"),
                _ => panic!("wrong storage type"),
            }
        }
        println!();
    }
}
#[derive(Default, Clone)]
struct JamV1Backend;
impl VmBackend for JamV1Backend {
    type R = jp_vm_interp::register::InterpRegister;
    type V = jp_vm_interp::memory::InnerInterpMemory;
    fn step(
        &mut self,
        s: &mut jp_vm_interp::InterpVmState,
        r: &RegIndexs,
        i: &[u8],
        o: &mut usize,
        op: u8,
    ) -> ExitKind {
        let k = jp_vm_interp::exec::step_exec(s, r, i, o, op);
        use jp_vm_primitives::state::{VmMemory, VmRegister};
        let r = &mut s.registers;
        match k {
            // grow_heap specifies an absolute page count. Bound test heaps at 64 MiB.
            ExitKind::Ecalli(1) => {
                let pages = r.get(7);
                assert!(pages <= 16384);
                let target = pages * 4096;
                let cur = s.memory.sbrk(0) as u64;
                if target > cur {
                    assert_ne!(s.memory.sbrk(target - cur), 0);
                }
                r.set_a0((s.memory.sbrk(0) as u64).div_ceil(4096));
                ExitKind::Continue
            }
            // Only translate writes to the calling service. Legacy write omits the service ID.
            ExitKind::Ecalli(5) => {
                assert_eq!(r.get(7), u64::MAX);
                for i in 7..11 {
                    r.set(i, r.get(i + 1));
                }
                ExitKind::Ecalli(4)
            }
            ExitKind::Ecalli(id @ (2 | 4)) => ExitKind::Ecalli(id - 1),
            ExitKind::Ecalli(0) => k,
            ExitKind::Ecalli(id) => panic!("unsupported JamV1 host call {id}"),
            _ => k,
        }
    }
}
