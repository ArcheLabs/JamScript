use jamscript_ir::{
    action_selector, ActionBodyIr, ActionIr, AuthKind, ExecutionOpIr, ServiceIr, StateEffectIr,
    TypeIr,
};
use service_runtime_core::GuestMemoryBudgetV1;

mod descriptor;
pub use descriptor::generate_service_descriptor_c;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ManagementPolicyConfig {
    #[default]
    Immutable,
    Key {
        account: [u8; 32],
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ArtifactBuildContext {
    pub service_key: [u8; 32],
    /// Stable project/application identity, distinct from the numeric chain id.
    pub service_instance_id: [u8; 32],
    pub management_policy: ManagementPolicyConfig,
    pub diagnostic: bool,
    pub memory_budget: GuestMemoryBudgetV1,
}

pub fn generate_no_std_rust(ir: &ServiceIr) -> Result<String, String> {
    generate_no_std_rust_with_context(ir, ArtifactBuildContext::default())
}

pub fn generate_no_std_rust_with_context(
    ir: &ServiceIr,
    context: ArtifactBuildContext,
) -> Result<String, String> {
    generate_no_std_rust_with_backend(ir, context, false)
}

pub fn generate_no_std_rust_with_scriptc_context(
    ir: &ServiceIr,
    context: ArtifactBuildContext,
) -> Result<String, String> {
    if ir.actions.is_empty()
        || ir
            .actions
            .iter()
            .any(|action| !matches!(action.body, ActionBodyIr::ScriptC { .. }))
    {
        return Err("language 0.2 requires every action to use ScriptC".to_string());
    }
    generate_no_std_rust_with_backend(ir, context, true)
}

fn generate_no_std_rust_with_backend(
    ir: &ServiceIr,
    context: ArtifactBuildContext,
    scriptc: bool,
) -> Result<String, String> {
    let application_source = if scriptc {
        generate_scriptc_application_rust(ir, context)?
    } else {
        generate_application_rust_with_context(ir, context, None)?
    };
    let stage_entry = if context.diagnostic {
        "service_runtime_guest::guest_support::diagnostic_stage(b\"jamscript:entry\");"
    } else {
        ""
    };
    let stage_payload = if context.diagnostic {
        "service_runtime_guest::guest_support::diagnostic_stage(b\"jamscript:payload\");"
    } else {
        ""
    };
    let stage_input_decode = if context.diagnostic {
        "service_runtime_guest::guest_support::diagnostic_stage(b\"jamscript:input-decode\");"
    } else {
        ""
    };
    let stage_refine_return = if context.diagnostic {
        "service_runtime_guest::guest_support::diagnostic_stage(b\"jamscript:refine-return\");"
    } else {
        ""
    };
    let stage_output_encode = if context.diagnostic {
        "service_runtime_guest::guest_support::diagnostic_stage(b\"jamscript:output-encode\");"
    } else {
        ""
    };
    let stage_output_return = if context.diagnostic {
        "service_runtime_guest::guest_support::diagnostic_stage(b\"jamscript:output-return\");"
    } else {
        ""
    };
    let refine_call = if scriptc {
        "service_runtime_guest::refine_owned(&GeneratedApplication, runtime_input)"
    } else if context.diagnostic {
        "{ let mut diagnostic_observer = service_runtime_guest::guest_support::DiagnosticObserver; service_runtime_guest::refine_owned_with_observer(&GeneratedApplication, runtime_input, &mut diagnostic_observer) }"
    } else {
        "service_runtime_guest::refine_owned(&GeneratedApplication, runtime_input)"
    };
    let runtime_input_type = "RuntimeRefineInputV1";
    let runtime_input_version = 1;
    let backend_metadata = backend_metadata_literal(context.service_key);
    let heap_initial_bytes = context.memory_budget.heap_initial_bytes;
    let heap_max_bytes = context.memory_budget.heap_max_bytes;
    Ok(format!(
        r##"#![no_std]
#![allow(static_mut_refs)]
extern crate alloc;
#[cfg(not(target_env = "polkavm"))]
compile_error!("generated service must be built with the official PolkaVM target");

pub const JAMSCRIPT_RUNTIME_REFINE_INPUT_VERSION: u8 = {runtime_input_version};

use service_runtime_core::{{
    BackendMetadataV1, GuestFaultStageV1, GuestMemoryBudgetV1, ManagedStateCommitmentV1, {runtime_input_type}, RuntimeRefineOutputV1, StateRoot,
    MANAGED_STATE_COMMITMENT_KEY_V1,
}};
#[repr(C)]
pub struct RefineOutput {{ pub data: *const u8, pub size: usize }}

extern "C" {{
    fn minijam_payload(output: *mut u8, capacity: usize, output_size: *mut usize) -> u32;
    fn minijam_result_count() -> usize;
    fn minijam_result(index: usize, output: *mut u8, capacity: usize, output_size: *mut usize) -> u32;
    fn minijam_storage_read(key: *const u8, key_size: usize, output: *mut u8, capacity: usize, output_size: *mut usize) -> u32;
    fn minijam_service_storage_read(service_id: u32, key: *const u8, key_size: usize, output: *mut u8, capacity: usize, output_size: *mut usize) -> u32;
    fn minijam_storage_write(key: *const u8, key_size: usize, value: *const u8, value_size: usize) -> u32;
}}

static mut INPUT: [u8; 1048576] = [0; 1048576];
static mut RESULT: [u8; 2097152] = [0; 2097152];
static mut OUTPUT: [u8; 2097152] = [0; 2097152];

{application_source}

fn run_refine() -> Result<RuntimeRefineOutputV1, service_runtime_guest::GuestError> {{
    if !service_runtime_guest::guest_support::reset_runtime(
        GuestMemoryBudgetV1 {{ heap_initial_bytes: {heap_initial_bytes}, heap_max_bytes: {heap_max_bytes} }},
        GuestFaultStageV1::Refine,
    ) {{ return Err(service_runtime_guest::GuestError::Environment); }}
    {stage_entry}
    let mut input_size = 0usize;
    let status = unsafe {{ minijam_payload(INPUT.as_mut_ptr(), 1048576, &mut input_size) }};
    if status != 0 {{ return Err(service_runtime_guest::GuestError::InvalidInput); }}
    {stage_payload}
    let input = unsafe {{ core::slice::from_raw_parts(INPUT.as_ptr(), input_size) }};
    let runtime_input = match {runtime_input_type}::decode(input) {{
        Ok(value) => value,
        Err(_) => return Err(service_runtime_guest::GuestError::InvalidInput),
    }};
    {stage_input_decode}
    let output = match {refine_call} {{
        Ok(value) => value,
        Err(error) => return Err(error),
    }};
    {stage_refine_return}
    Ok(output)
}}

fn run_plan() -> Result<(), service_runtime_guest::GuestError> {{
    if !service_runtime_guest::guest_support::reset_runtime(
        GuestMemoryBudgetV1 {{ heap_initial_bytes: {heap_initial_bytes}, heap_max_bytes: {heap_max_bytes} }},
        GuestFaultStageV1::Plan,
    ) {{ return Err(service_runtime_guest::GuestError::Environment); }}
    let mut input_size = 0usize;
    let status = unsafe {{ minijam_payload(INPUT.as_mut_ptr(), 1048576, &mut input_size) }};
    if status != 0 {{ return Err(service_runtime_guest::GuestError::InvalidInput); }}
    let input = unsafe {{ core::slice::from_raw_parts(INPUT.as_ptr(), input_size) }};
    let runtime_input = match {runtime_input_type}::decode(input) {{
        Ok(value) => value,
        Err(_) => return Err(service_runtime_guest::GuestError::InvalidInput),
    }};
    service_runtime_guest::plan_owned_with_external(&GeneratedApplication, runtime_input)
}}

fn output_for(planning: bool) -> RefineOutput {{
    if planning {{
        let result = run_plan();
        if service_runtime_guest::guest_support::has_fault() {{
            service_runtime_guest::guest_support::trap_with_fault_record();
        }}
        return match result {{
            Ok(()) => planner_done_output(),
            Err(service_runtime_guest::GuestError::NeedState(key)) => {{
                let encoded = match service_runtime_core::encode_planner_need_state(&key) {{
                    Ok(value) => value,
                    Err(_) => return error_output(2),
                }};
                if encoded.len() > 2097152 {{ return error_output(14); }}
                unsafe {{ OUTPUT[..encoded.len()].copy_from_slice(&encoded); }}
                RefineOutput {{ data: unsafe {{ OUTPUT.as_ptr() }}, size: encoded.len() }}
            }}
            Err(service_runtime_guest::GuestError::NeedExternalState {{ service_id, key }}) => {{
                let encoded = match service_runtime_core::encode_planner_need_external_state(service_id, &key) {{
                    Ok(value) => value,
                    Err(_) => return error_output(2),
                }};
                if encoded.len() > 2097152 {{ return error_output(14); }}
                unsafe {{ OUTPUT[..encoded.len()].copy_from_slice(&encoded); }}
                RefineOutput {{ data: unsafe {{ OUTPUT.as_ptr() }}, size: encoded.len() }}
            }}
            Err(service_runtime_guest::GuestError::InvalidInput) => error_output(1),
            Err(service_runtime_guest::GuestError::Environment) => error_output(2),
            Err(service_runtime_guest::GuestError::State) => error_output(2),
            Err(service_runtime_guest::GuestError::Application) => error_output(3),
        }};
    }}
    let result = run_refine();
    if service_runtime_guest::guest_support::has_fault() {{
        service_runtime_guest::guest_support::trap_with_fault_record();
    }}
    let output = match result {{
        Ok(output) => output,
        Err(service_runtime_guest::GuestError::NeedState(key)) if planning => {{
            let encoded = match service_runtime_core::encode_planner_need_state(&key) {{
                Ok(value) => value,
                Err(_) => return error_output(2),
            }};
            if encoded.len() > 2097152 {{ return error_output(14); }}
            unsafe {{ OUTPUT[..encoded.len()].copy_from_slice(&encoded); }}
            return RefineOutput {{ data: unsafe {{ OUTPUT.as_ptr() }}, size: encoded.len() }};
        }}
        Err(service_runtime_guest::GuestError::InvalidInput) => return error_output(1),
        Err(service_runtime_guest::GuestError::Environment) => return error_output(2),
        Err(service_runtime_guest::GuestError::State) => return error_output(2),
        Err(service_runtime_guest::GuestError::Application) => return error_output(3),
        Err(service_runtime_guest::GuestError::NeedState(_)) => return error_output(2),
        Err(service_runtime_guest::GuestError::NeedExternalState {{ .. }}) => return error_output(2),
    }};
    if output.receipts.len() == 1 {{
        if let Some(error_code) = output.receipts[0]
            .error_code
            .filter(|code| code & 0x8000_0000 != 0)
        {{
            service_runtime_guest::guest_support::diagnostic_stage(b"jamscript:native-error-output");
            return error_output(error_code);
        }}
    }}
    {stage_output_encode}
    let encoded = match output.encode() {{
        Ok(value) => value,
        Err(_) => return error_output(2),
    }};
    if encoded.len() > 2097152 {{ return error_output(14); }}
    unsafe {{ OUTPUT[..encoded.len()].copy_from_slice(&encoded); }}
    {stage_output_return}
    RefineOutput {{ data: unsafe {{ OUTPUT.as_ptr() }}, size: encoded.len() }}
}}

#[no_mangle]
pub extern "C" fn minijam_refine() -> RefineOutput {{ output_for(false) }}

#[no_mangle]
pub extern "C" fn jamscript_plan_v1() -> RefineOutput {{ output_for(true) }}

#[no_mangle]
pub extern "C" fn jamscript_backend_metadata_v1() -> RefineOutput {{
    let metadata = BackendMetadataV1 {{
        service_key: service_runtime_core::ServiceKeyV1::new({backend_metadata}),
        abi_version: 1,
        planner_version: service_runtime_core::BACKEND_PLANNER_VERSION,
        managed_state_version: service_runtime_core::BACKEND_MANAGED_STATE_VERSION,
    }};
    let encoded = metadata.encode();
    unsafe {{ OUTPUT[..encoded.len()].copy_from_slice(&encoded); }}
    RefineOutput {{ data: unsafe {{ OUTPUT.as_ptr() }}, size: encoded.len() }}
}}

#[no_mangle]
pub extern "C" fn minijam_accumulate() {{
    // The host runtime places the accumulation init input in A memory and initializes
    // a0/a1 to its pointer and length, while the SDK export still uses
    // input_regs=0 because this is invocation-context transport.
    let init_pointer: usize;
    let init_size: usize;
    unsafe {{
        core::arch::asm!(
            "mv t0, a0",
            "mv t1, a1",
            // Keep the two invocation-context registers distinct. `out(reg)`
            // permits LLVM to assign both outputs to the same register, which
            // loses the input length in optimized non-diagnostic guests.
            lateout("t0") init_pointer,
            lateout("t1") init_size,
            options(nomem, nostack, preserves_flags),
        );
    }}
    let init_input = unsafe {{ core::slice::from_raw_parts(init_pointer as *const u8, init_size) }};
    let (authoritative_tick, _sid, _items_count) =
        match decode_accumulate_init_input(init_input) {{ Ok(value) => value, Err(_) => return }};
    // Accumulation runs in a fresh guest, and decoding a transition can allocate.
    if !service_runtime_guest::guest_support::reset_runtime(
        GuestMemoryBudgetV1 {{ heap_initial_bytes: {heap_initial_bytes}, heap_max_bytes: {heap_max_bytes} }},
        GuestFaultStageV1::Invocation,
    ) {{ return; }}
    let mut current = read_current_commitment().unwrap_or(service_runtime_core::EMPTY_STATE_ROOT_V1);
    let mut advanced = false;
    let count = unsafe {{ minijam_result_count() }};
    for index in 0..count {{
        let mut size = 0usize;
        if unsafe {{ minijam_result(index, RESULT.as_mut_ptr(), 2097152, &mut size) }} != 0 {{ continue; }}
        let refined = unsafe {{ core::slice::from_raw_parts(RESULT.as_ptr(), size) }};
        let Ok(header) = RuntimeRefineOutputV1::decode_transition_header(refined) else {{ continue; }};
        if header.parent_root != current {{ continue; }}
        if header.transition_valid_until.is_some_and(|valid_until| authoritative_tick > valid_until) {{ continue; }}
        let mut dependencies_valid = true;
        for dependency in &header.external_dependencies {{
            let Ok(canonical) = read_service_commitment(dependency.service_id) else {{ dependencies_valid = false; break; }};
            if canonical != dependency.state_root {{ dependencies_valid = false; break; }}
        }}
        if !dependencies_valid {{ continue; }}
        current = header.new_root;
        advanced = true;
    }}
    if advanced {{
        let commitment = ManagedStateCommitmentV1::new(current).encode();
        let key = MANAGED_STATE_COMMITMENT_KEY_V1;
        let _ = unsafe {{
            minijam_storage_write(key.as_ptr(), key.len(), commitment.as_ptr(), commitment.len())
        }};
    }}
}}

fn read_current_commitment() -> Result<StateRoot, ()> {{
    let key = MANAGED_STATE_COMMITMENT_KEY_V1;
    let mut bytes = [0u8; 34];
    let mut size = 0usize;
    let status = unsafe {{
        minijam_storage_read(key.as_ptr(), key.len(), bytes.as_mut_ptr(), bytes.len(), &mut size)
    }};
    match status {{
        1 => Ok(service_runtime_core::EMPTY_STATE_ROOT_V1),
        0 if size == bytes.len() => ManagedStateCommitmentV1::decode(&bytes)
            .map(|commitment| commitment.root)
            .map_err(|_| ()),
        _ => Err(()),
    }}
}}

fn read_service_commitment(service_id: u32) -> Result<StateRoot, ()> {{
    let key = MANAGED_STATE_COMMITMENT_KEY_V1;
    let mut bytes = [0u8; 34];
    let mut size = 0usize;
    let status = unsafe {{
        minijam_service_storage_read(service_id, key.as_ptr(), key.len(), bytes.as_mut_ptr(), bytes.len(), &mut size)
    }};
    match status {{
        0 if size == bytes.len() => ManagedStateCommitmentV1::decode(&bytes)
            .map(|commitment| commitment.root)
            .map_err(|_| ()),
        _ => Err(()),
    }}
}}

fn error_output(code: u32) -> RefineOutput {{ unsafe {{ OUTPUT[..4].copy_from_slice(&code.to_le_bytes()); RefineOutput {{ data: OUTPUT.as_ptr(), size: 4 }} }} }}
fn planner_done_output() -> RefineOutput {{ unsafe {{ OUTPUT[0] = 0; RefineOutput {{ data: OUTPUT.as_ptr(), size: 1 }} }} }}
fn read_fnencode(input: &[u8], offset: &mut usize) -> Result<u64, ()> {{
    let first = *input.get(*offset).ok_or(())?;
    *offset += 1;
    if first < 0x80 {{ return Ok(first as u64); }}
    let mut length = 0usize;
    while length < 8 && (first & (0x80u8 >> length)) != 0 {{ length += 1; }}
    if length == 0 || length > 7 || input.len().saturating_sub(*offset) < length {{ return Err(()); }}
    let mut low = 0u64;
    for index in 0..length {{ low |= (*input.get(*offset + index).ok_or(())? as u64) << (8 * index); }}
    *offset += length;
    Ok(((first as u64 & (0x7fu64 >> length)) << (8 * length)) | low)
}}

fn decode_accumulate_init_input(input: &[u8]) -> Result<(u64, u64, u64), ()> {{
    let mut offset = 0usize;
    let tick = read_fnencode(input, &mut offset)?;
    let sid = read_fnencode(input, &mut offset)?;
    let items_count = read_fnencode(input, &mut offset)?;
    if offset != input.len() {{ return Err(()); }}
    Ok((tick, sid, items_count))
}}

"##,
    ))
}

pub fn generate_builder_application_rust(
    ir: &ServiceIr,
    mut context: ArtifactBuildContext,
) -> Result<String, String> {
    context.diagnostic = false;
    let scriptc = !ir.actions.is_empty()
        && ir
            .actions
            .iter()
            .all(|action| matches!(action.body, ActionBodyIr::ScriptC { .. }));
    let source = if scriptc {
        generate_scriptc_application_rust(ir, context)?
    } else {
        generate_application_rust_with_context(ir, context, None)?
    };
    Ok(format!(
        "pub const JAMSCRIPT_RUNTIME_REFINE_INPUT_VERSION: u8 = {};\n{}",
        1, source
    ))
}

fn generate_scriptc_application_rust(
    ir: &ServiceIr,
    context: ArtifactBuildContext,
) -> Result<String, String> {
    if ir.actions.is_empty() {
        return Err("IR contains no action".to_string());
    }
    let wallet_only = ir
        .actions
        .iter()
        .all(|action| action.auth == AuthKind::Wallet);
    let ownership_only = ir
        .actions
        .iter()
        .all(|action| action.auth == AuthKind::Ownership);
    let single_public = ir.actions.len() == 1 && ir.actions[0].auth == AuthKind::Public;
    if !wallet_only && !ownership_only && !single_public {
        return Err(
            "ScriptC currently requires wallet-only actions, ownership-only actions, or one public action"
                .to_string(),
        );
    }

    let declarations = ir
        .actions
        .iter()
        .map(|action| {
            format!(
                "    fn {}(payload: *const u8, payload_len: usize, sender: *const u8, sender_len: usize, state: *const u8, state_len: usize, output: *mut *const u8, output_len: *mut usize);",
                scriptc_entry_symbol(&action.name)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let known_selectors = ir
        .actions
        .iter()
        .map(|action| {
            format!(
                "{} => (),",
                byte_array_literal(&action_selector(&action.name))
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let invoke_arms = ir
        .actions
        .iter()
        .map(|action| {
            format!(
                "{} => unsafe {{ {}(payload.as_ptr(), payload.len(), auth_context.as_ptr(), auth_context.len(), state_view.as_ptr(), state_view.len(), &mut output, &mut output_len) }},",
                byte_array_literal(&action_selector(&action.name)),
                scriptc_entry_symbol(&action.name)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let allowed_namespaces = ir
        .states
        .iter()
        .map(|state| {
            format!(
                "namespace == &{}",
                byte_array_literal(state.schema.as_bytes())
            )
        })
        .collect::<Vec<_>>();
    let allowed_namespaces = if allowed_namespaces.is_empty() {
        "false".to_string()
    } else {
        allowed_namespaces.join(" || ")
    };
    let wallet_auth = if wallet_only {
        format!(
            r##"
        let signed = jamscript_runtime_core::decode_signed_action_v1(raw_action)
            .map_err(|error| StateAccessError::Rejected(error.code()))?;
        match signed.action_selector {{ {known_selectors} _ => return Err(StateAccessError::Rejected(jamscript_runtime_core::RuntimeError::UnknownAction.code())), }}
        let selected_selector = signed.action_selector;
        let verified = jamscript_runtime_core::verify_signed_action_v1(
            signed, context.network_domain(), SERVICE_KEY, selected_selector,
        ).map_err(|error| StateAccessError::Rejected(error.code()))?;
        let sender = verified.sender;
        let nonce_key = jamscript_runtime_core::nonce_key(&sender);
        let nonce_bytes = context.state().get(&nonce_key)?.unwrap_or_default();
        let expected_nonce = match nonce_bytes.as_slice() {{
            [] => 0u64,
            bytes if bytes.len() == 8 => u64::from_le_bytes(bytes.try_into().map_err(|_| StateAccessError::Backend)?),
            _ => return Err(StateAccessError::Backend),
        }};
        if verified.nonce != expected_nonce {{
            return Err(StateAccessError::Rejected(jamscript_runtime_core::RuntimeError::NonceMismatch.code()));
        }}
        context.constrain_valid_until(verified.valid_until);
        let next_nonce = expected_nonce.checked_add(1).ok_or(StateAccessError::Backend)?;
        context.state().set(&nonce_key, &next_nonce.to_le_bytes())?;
        execute_scriptc(context, selected_selector, verified.payload, &sender)
"##
        )
    } else if ownership_only {
        format!(
            r##"
        let signed = jamscript_runtime_core::decode_signed_action_v2(raw_action)
            .map_err(|error| StateAccessError::Rejected(error.code()))?;
        match signed.action_selector {{ {known_selectors} _ => return Err(StateAccessError::Rejected(jamscript_runtime_core::RuntimeError::UnknownAction.code())), }}
        let selected_selector = signed.action_selector;
        if signed.act_as.is_some() {{
            return Err(StateAccessError::Rejected(
                jamscript_runtime_core::RuntimeError::ActAsUnsupported.code(),
            ));
        }}
        let nonce_key = jamscript_runtime_core::ownership_nonce_key(&signed.controller)
            .map_err(|_| StateAccessError::Backend)?;
        let nonce_bytes = context.state().get(&nonce_key)?.unwrap_or_default();
        let expected_nonce = match nonce_bytes.as_slice() {{
            [] => 0u64,
            bytes if bytes.len() == 8 => u64::from_le_bytes(bytes.try_into().map_err(|_| StateAccessError::Backend)?),
            _ => return Err(StateAccessError::Backend),
        }};
        let verified = jamscript_runtime_core::verify_signed_action_v2(
            signed, context.network_domain(), SERVICE_KEY, selected_selector,
            Some(expected_nonce),
        ).map_err(|error| StateAccessError::Rejected(error.code()))?;
        context.set_ownership(verified.owner.clone(), verified.controller.clone());
        context.constrain_valid_until(verified.valid_until);
        let next_nonce = expected_nonce.checked_add(1).ok_or(StateAccessError::Backend)?;
        context.state().set(&nonce_key, &next_nonce.to_le_bytes())?;
        let auth_context = encode_scriptc_ownership_context(&verified.owner, &verified.controller)?;
        execute_scriptc(context, selected_selector, verified.payload, &auth_context)
"##
        )
    } else {
        let selector = byte_array_literal(&action_selector(&ir.actions[0].name));
        format!("execute_scriptc(context, {selector}, raw_action, &[])")
    };

    Ok(format!(
        r##"mod generated_application_impl {{
use service_runtime_core::{{ScriptActionResultV1, ServiceApplication, ServiceKeyV1, StateAccessError}};

const SERVICE_KEY: ServiceKeyV1 = ServiceKeyV1::new({service_key});
unsafe extern "C" {{
    fn jamscript_scriptc_service_init();
{declarations}
}}

fn application_key_allowed(key: &[u8]) -> bool {{
    if key.len() < 3 || key[0] != service_runtime_core::APPLICATION_KEY_CLASS_V1 {{ return false; }}
    let namespace_len = u16::from_le_bytes([key[1], key[2]]) as usize;
    let Some(namespace) = key.get(3..3usize.saturating_add(namespace_len)) else {{ return false; }};
    {allowed_namespaces}
}}

fn apply_script_result(
    context: &mut service_runtime_core::ExecutionContext<'_>,
    result: ScriptActionResultV1,
) -> Result<(), StateAccessError> {{
    match result {{
        ScriptActionResultV1::Applied(diff) => {{
            for change in diff.changes {{
                if !application_key_allowed(&change.key) {{ return Err(StateAccessError::ReservedKey); }}
                match change.value {{
                    Some(value) => context.state().set(&change.key, &value)?,
                    None => context.state().delete(&change.key)?,
                }}
            }}
            Ok(())
        }}
        ScriptActionResultV1::Abort(code) => Err(StateAccessError::ApplicationFailed(code)),
        ScriptActionResultV1::NeedState(key) => Err(StateAccessError::NeedState(key)),
        ScriptActionResultV1::Fatal(code) => Err(StateAccessError::ApplicationFailed(code)),
    }}
}}

fn encode_scriptc_ownership_context(
    owner: &jamscript_runtime_core::Ownership,
    controller: &jamscript_runtime_core::Ownership,
) -> Result<alloc::vec::Vec<u8>, StateAccessError> {{
    let owner = owner.encode().map_err(|_| StateAccessError::Backend)?;
    let controller = controller.encode().map_err(|_| StateAccessError::Backend)?;
    if owner.len() > u16::MAX as usize || controller.len() > u16::MAX as usize {{
        return Err(StateAccessError::Backend);
    }}
    let total = 1usize
        .checked_add(2 + owner.len())
        .and_then(|value| value.checked_add(2 + controller.len()))
        .ok_or(StateAccessError::Backend)?;
    let mut encoded = alloc::vec::Vec::with_capacity(total);
    encoded.push(1);
    encoded.extend_from_slice(&(owner.len() as u16).to_le_bytes());
    encoded.extend_from_slice(&owner);
    encoded.extend_from_slice(&(controller.len() as u16).to_le_bytes());
    encoded.extend_from_slice(&controller);
    Ok(encoded)
}}

fn execute_scriptc(
    context: &mut service_runtime_core::ExecutionContext<'_>,
    selector: [u8; 8],
    payload: &[u8],
    auth_context: &[u8],
) -> Result<(), StateAccessError> {{
        context.begin_transaction()?;
    let business = (|| -> Result<(), StateAccessError> {{
        let state_view = context.state_view()?.encode().map_err(|_| StateAccessError::Backend)?;
        let mut output = core::ptr::null();
        let mut output_len = 0usize;
        unsafe {{ jamscript_scriptc_service_init(); }}
        match selector {{ {invoke_arms} _ => return Err(StateAccessError::Rejected(jamscript_runtime_core::RuntimeError::UnknownAction.code())), }}
        if output.is_null() && output_len != 0 {{ return Err(StateAccessError::ApplicationFailed(0x8000_0002)); }}
        if output_len > service_runtime_core::MAX_SCRIPT_ACTION_RESULT_BYTES {{ return Err(StateAccessError::ApplicationFailed(0x8000_0002)); }}
        let bytes = if output_len == 0 {{ &[] }} else {{ unsafe {{ core::slice::from_raw_parts(output, output_len) }} }};
        let result = ScriptActionResultV1::decode(bytes)
            .map_err(|_| StateAccessError::ApplicationFailed(0x8000_0002))?;
        apply_script_result(context, result)
    }})();
    match business {{
        Ok(()) => context.commit_transaction(),
        Err(error) => {{ context.rollback_transaction()?; Err(error) }}
    }}
}}

pub struct GeneratedApplication;
impl ServiceApplication for GeneratedApplication {{
    type Error = StateAccessError;
    fn execute(
        &self,
        context: &mut service_runtime_core::ExecutionContext<'_>,
        raw_action: &[u8],
    ) -> Result<(), Self::Error> {{
        {wallet_auth}
    }}
}}
}}
pub use generated_application_impl::GeneratedApplication;
"##,
        service_key = byte_array_literal(&context.service_key),
    ))
}

fn generate_application_rust_with_context(
    ir: &ServiceIr,
    context: ArtifactBuildContext,
    scriptc_symbol: Option<&str>,
) -> Result<String, String> {
    let action = ir
        .actions
        .first()
        .ok_or_else(|| "IR contains no action".to_string())?;
    let selector = action_selector(&action.name);
    let decoder = payload_decoder(action)?;
    let (setup, application_effect, decode_input) = match &action.body {
        ActionBodyIr::Execute(execute) => (
            application_setup(
                &execute.operation,
                action,
                "decoded",
                &ir.native_imports,
                context.diagnostic,
            )?,
            application_state_effect(execute.state_effect.as_ref(), ir)?,
            true,
        ),
        ActionBodyIr::ScriptC {
            symbol,
            state_effect,
            ..
        } => {
            let expected = scriptc_symbol.ok_or_else(|| "ScriptC symbol is missing".to_string())?;
            if expected != symbol {
                return Err("ScriptC symbol does not match action metadata".into());
            }
            let stable_symbol = scriptc_native_symbol(symbol);
            let marker = if context.diagnostic {
                "service_runtime_guest::guest_support::diagnostic_stage(b\"jamscript:scriptc-compute\");"
            } else {
                ""
            };
            (
                format!("let mut value = 0u64; let status = unsafe {{ {stable_symbol}(input.as_ptr(), input.len() as u32, &mut value) }}; if status != 0 {{ return Err(StateAccessError::ApplicationFailed(status)); }} {marker}"),
                application_state_effect(state_effect.as_ref(), ir)?,
                false,
            )
        }
    };
    let native_declarations = native_declarations(ir);
    let scriptc_declaration = scriptc_symbol
        .map(|symbol| {
            format!(
                "    fn {}(input: *const u8, input_len: u32, output: *mut u64) -> u32;\n",
                scriptc_native_symbol(symbol)
            )
        })
        .unwrap_or_default();
    let application_body = application_body(
        action,
        &setup,
        &application_effect,
        context.diagnostic,
        decode_input,
    );
    Ok(format!(
        r##"mod generated_application_impl {{
use service_runtime_core::{{ServiceApplication, ServiceKeyV1, StateAccessError}};

const SERVICE_KEY: ServiceKeyV1 = ServiceKeyV1::new({service_key});
const SERVICE_INSTANCE_ID: [u8; 32] = {service_instance_id};
const GENESIS_MANAGEMENT_POLICY: jamscript_runtime_core::ManagementPolicyV1 = {management_policy};
const ACTION_SELECTOR: [u8; 8] = {selector};

unsafe extern "C" {{
{native_declarations}{scriptc_declaration}}}

struct PayloadReader<'a> {{ input: &'a [u8], offset: usize }}
#[allow(dead_code)]
impl<'a> PayloadReader<'a> {{
    fn take(&mut self, length: usize) -> Result<&'a [u8], ()> {{
        let end = self.offset.checked_add(length).ok_or(())?;
        let value = self.input.get(self.offset..end).ok_or(())?;
        self.offset = end; Ok(value)
    }}
    fn u32(&mut self) -> Result<u32, ()> {{ Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| ())?)) }}
    fn u8(&mut self) -> Result<u8, ()> {{ Ok(self.take(1)?[0]) }}
    fn u16(&mut self) -> Result<u16, ()> {{ Ok(u16::from_le_bytes(self.take(2)?.try_into().map_err(|_| ())?)) }}
    #[allow(dead_code)]
    fn u64(&mut self) -> Result<u64, ()> {{ Ok(u64::from_le_bytes(self.take(8)?.try_into().map_err(|_| ())?)) }}
    fn natural(&mut self) -> Result<u64, ()> {{ let first = *self.input.get(self.offset).ok_or(())?; self.offset += 1; if first < 0x80 {{ return Ok(first as u64); }} let length = first.leading_ones() as usize; if length == 0 || length > 8 {{ return Err(()); }} let mut low = 0u64; for index in 0..length {{ low |= (*self.input.get(self.offset + index).ok_or(())? as u64) << (8 * index); }} self.offset += length; if length == 8 {{ return Ok(low); }} Ok(low | (((first as u64) & (0x7f >> length)) << (8 * length))) }}
    fn bounded_bytes(&mut self, max: usize) -> Result<&'a [u8], ()> {{ let length = self.natural()? as usize; if length > max {{ return Err(()); }} self.take(length) }}
    fn fixed_bytes(&mut self, length: usize) -> Result<&'a [u8], ()> {{ self.take(length) }}
    fn ownership(&mut self) -> Result<jamscript_runtime_core::Ownership, ()> {{
        let start = self.offset;
        let _version = self.u8()?;
        let _kind = self.u8()?;
        let length = self.u16()? as usize;
        if length > 4092usize {{ return Err(()); }}
        self.take(length)?;
        jamscript_runtime_core::decode_ownership(&self.input[start..self.offset]).map_err(|_| ())
    }}
}}

{decoder}

pub struct GeneratedApplication;
impl ServiceApplication for GeneratedApplication {{
    type Error = StateAccessError;
    #[allow(unused_variables)]
    fn execute(
        &self,
        context: &mut service_runtime_core::ExecutionContext<'_>,
        raw_action: &[u8],
    ) -> Result<(), Self::Error> {{ {application_body} }}
}}
}}
pub use generated_application_impl::GeneratedApplication;
"##,
        service_key = byte_array_literal(&context.service_key),
        service_instance_id = byte_array_literal(&context.service_instance_id),
        management_policy = management_policy_literal(context.management_policy),
        selector = byte_array_literal(&selector),
        decoder = decoder,
        application_body = application_body,
        scriptc_declaration = scriptc_declaration,
    ))
}

fn payload_decoder(action: &ActionIr) -> Result<String, String> {
    let mut fields = Vec::new();
    let mut reads = Vec::new();
    for (index, field) in action.input.iter().enumerate() {
        let variable = format!("field_{index}");
        fields.push(variable.clone());
        match &field.ty {
            TypeIr::Unit => reads.push(String::new()),
            TypeIr::U8 | TypeIr::Bool => reads.push(format!("let {variable} = reader.u8()?;")),
            TypeIr::U16 => reads.push(format!("let {variable} = reader.u16()?;")),
            TypeIr::U32 => reads.push(format!("let {variable} = reader.u32()?;")),
            TypeIr::U64 => reads.push(format!("let {variable} = reader.u64()?;")),
            TypeIr::Bytes { max } | TypeIr::String { max } => reads.push(format!(
                "let {variable} = reader.bounded_bytes({max}usize)?;"
            )),
            TypeIr::FixedBytes { len } => {
                reads.push(format!("let {variable} = reader.fixed_bytes({len}usize)?;"))
            }
            TypeIr::Address => {
                reads.push(format!("let {variable} = reader.fixed_bytes(32usize)?;"))
            }
            TypeIr::Ownership => reads.push(format!("let {variable} = reader.ownership()?;")),
            _ => {
                return Err(format!(
                    "unsupported action input type for `{}`",
                    field.name
                ))
            }
        }
    }
    let tuple_types = action
        .input
        .iter()
        .map(|field| match &field.ty {
            TypeIr::Unit => "()",
            TypeIr::U8 | TypeIr::Bool => "u8",
            TypeIr::U16 => "u16",
            TypeIr::U32 => "u32",
            TypeIr::U64 => "u64",
            TypeIr::Bytes { .. }
            | TypeIr::String { .. }
            | TypeIr::FixedBytes { .. }
            | TypeIr::Address => "&[u8]",
            TypeIr::Ownership => "jamscript_runtime_core::Ownership",
            _ => "()",
        })
        .collect::<Vec<_>>()
        .join(", ");
    let tuple_values = fields.join(", ");
    let tuple_types = if action.input.len() == 1 {
        format!("{tuple_types},")
    } else {
        tuple_types
    };
    let tuple_values = if action.input.len() == 1 {
        format!("{tuple_values},")
    } else {
        tuple_values
    };
    Ok(format!("fn decode_input(input: &[u8]) -> Result<({tuple_types}), ()> {{ let mut reader = PayloadReader {{ input, offset: 0 }}; {reads} if reader.offset != input.len() {{ return Err(()); }} Ok(({tuple_values})) }}", reads = reads.join(" ")))
}

fn application_setup(
    operation: &ExecutionOpIr,
    action: &ActionIr,
    decoded: &str,
    native_imports: &[jamscript_ir::NativeImportIr],
    diagnostic: bool,
) -> Result<String, String> {
    let field_index = |name: &str| {
        action
            .input
            .iter()
            .position(|field| field.name == name)
            .ok_or_else(|| format!("execute references unknown input field `{name}`"))
    };
    match operation {
        ExecutionOpIr::ReturnInputField { field } => {
            Ok(format!("let value = {decoded}.{};", field_index(field)?))
        }
        ExecutionOpIr::AddInputField { field, value } => Ok(format!(
            "let value = {decoded}.{}.checked_add({value}u128 as u64).ok_or(StateAccessError::Backend)?;",
            field_index(field)?
        )),
        ExecutionOpIr::ReturnInteger { value } => {
            Ok(format!("let value: u64 = {value}u128 as u64;"))
        }
        ExecutionOpIr::NativeBytesToU64 {
            module,
            function,
            field,
        } => {
            let index = field_index(field)?;
            let import = native_imports
                .iter()
                .find(|item| item.module == *module && item.function == *function)
                .ok_or_else(|| "native import is missing from IR".to_string())?;
            let symbol = native_symbol(&import.module, &import.function);
            let marker = if diagnostic {
                "service_runtime_guest::guest_support::diagnostic_stage(b\"jamscript:application-native-error\");"
            } else {
                ""
            };
            Ok(format!("let mut value = 0u64; let native_status = unsafe {{ {symbol}({decoded}.{index}.as_ptr(), {decoded}.{index}.len() as u32, &mut value) }}; if native_status != 0 {{ {marker} return Err(StateAccessError::ApplicationFailed(0x8000_0000u32 | native_status)); }}"))
        }
    }
}

fn application_body(
    action: &ActionIr,
    setup: &str,
    effect: &str,
    diagnostic: bool,
    decode_input: bool,
) -> String {
    let marker = |name: &str| {
        if diagnostic {
            format!(
                "service_runtime_guest::guest_support::diagnostic_stage(b\"jamscript:{name}\");"
            )
        } else {
            String::new()
        }
    };
    let auth = match action.auth {
        AuthKind::Public => "let sender = [0u8; 32]; let input = raw_action;".to_string(),
        AuthKind::Wallet => [
            "let signed = jamscript_runtime_core::decode_signed_action_v1(raw_action).map_err(|_| StateAccessError::Backend)?;",
            &marker("application-auth-decoded"),
            &marker("application-auth-verifying"),
            "let verified = jamscript_runtime_core::verify_signed_action_v1(signed, context.network_domain(), SERVICE_KEY, ACTION_SELECTOR).map_err(|_| StateAccessError::Backend)?;",
            &marker("application-auth-verified"),
            "let sender = verified.sender;",
            "let nonce_key = jamscript_runtime_core::nonce_key(&sender);",
            &marker("application-nonce-reading"),
            "let nonce_bytes = context.state().get(&nonce_key)?.unwrap_or_default();",
            "let expected_nonce = match nonce_bytes.as_slice() { [] => 0u64, bytes if bytes.len() == 8 => u64::from_le_bytes(bytes.try_into().map_err(|_| StateAccessError::Backend)?), _ => return Err(StateAccessError::Backend) };",
            "if verified.nonce != expected_nonce { return Err(StateAccessError::Backend); }",
            "context.constrain_valid_until(verified.valid_until);",
            "let next_nonce = expected_nonce.checked_add(1).ok_or(StateAccessError::Backend)?;",
            &marker("application-nonce-writing"),
            "context.state().set(&nonce_key, &next_nonce.to_le_bytes())?;",
            &marker("application-nonce-written"),
            "let input = verified.payload;",
        ].join(" "),
        AuthKind::Ownership => [
            "let signed = jamscript_runtime_core::decode_signed_action_v2(raw_action).map_err(|_| StateAccessError::Backend)?;",
            &marker("application-auth-decoded"),
            "if signed.act_as.is_some() { return Err(StateAccessError::Rejected(jamscript_runtime_core::RuntimeError::ActAsUnsupported.code())); };",
            "let nonce_key = jamscript_runtime_core::ownership_nonce_key(&signed.controller).map_err(|_| StateAccessError::Backend)?;",
            "let nonce_bytes = context.state().get(&nonce_key)?.unwrap_or_default();",
            "let expected_nonce = match nonce_bytes.as_slice() { [] => 0u64, bytes if bytes.len() == 8 => u64::from_le_bytes(bytes.try_into().map_err(|_| StateAccessError::Backend)?), _ => return Err(StateAccessError::Backend) };",
            "let verified = jamscript_runtime_core::verify_signed_action_v2(signed, context.network_domain(), SERVICE_KEY, ACTION_SELECTOR, Some(expected_nonce)).map_err(|_| StateAccessError::Rejected(jamscript_runtime_core::RuntimeError::InvalidOwnershipAuthorization.code()))?;",
            "context.set_ownership(verified.owner.clone(), verified.controller.clone());",
            "context.constrain_valid_until(verified.valid_until);",
            "let next_nonce = expected_nonce.checked_add(1).ok_or(StateAccessError::Backend)?;",
            "context.state().set(&nonce_key, &next_nonce.to_le_bytes())?;",
            "let sender = verified.owner.public.as_slice();",
            "let input = verified.payload;",
        ].join(" ")
    };
    let decode = if decode_input {
        "let decoded = decode_input(input).map_err(|_| StateAccessError::Backend)?;"
    } else {
        ""
    };
    let value = if decode_input {
        format!(
            "let value: u64 = (|| -> Result<u64, StateAccessError> {{ {setup} Ok(value) }})()?;"
        )
    } else {
        setup.to_string()
    };
    format!(
        "{auth} {begin} context.begin_transaction()?; let business = (|| -> Result<(), StateAccessError> {{ {decode} {value} {effect} Ok(()) }})(); {business_done} match business {{ Ok(()) => {{ {commit} context.commit_transaction() }}, Err(StateAccessError::MissingWitness) => {{ context.rollback_transaction()?; Err(StateAccessError::MissingWitness) }}, Err(StateAccessError::InvalidProof) => {{ context.rollback_transaction()?; Err(StateAccessError::InvalidProof) }}, Err(StateAccessError::ApplicationFailed(code)) => {{ let _ = context.rollback_transaction(); Err(StateAccessError::ApplicationFailed(code)) }}, Err(_) => {{ context.rollback_transaction()?; Err(StateAccessError::ApplicationFailed(1)) }} }}",
        begin = marker("application-business"),
        business_done = marker("application-business-done"),
        commit = marker("application-commit"),
    )
}

fn application_state_effect(
    effect: Option<&StateEffectIr>,
    ir: &ServiceIr,
) -> Result<String, String> {
    let Some(effect) = effect else {
        return Ok(String::new());
    };
    let state_name = match effect {
        StateEffectIr::Set { state } | StateEffectIr::Max { state } => state,
    };
    let state = ir
        .states
        .iter()
        .find(|state| state.name == *state_name)
        .ok_or_else(|| format!("execute references unknown state {state_name}"))?;
    let schema = byte_array_literal(state.schema.as_bytes());
    match effect {
        StateEffectIr::Set { .. } => Ok(format!(
            "let state_key = service_runtime_core::application_key_v1(&{schema}, &sender).map_err(|_| StateAccessError::Backend)?; context.state().set(&state_key, &value.to_le_bytes())?;"
        )),
        StateEffectIr::Max { .. } => Ok(format!(
            "let state_key = service_runtime_core::application_key_v1(&{schema}, &sender).map_err(|_| StateAccessError::Backend)?; let should_write = match context.state().get(&state_key)? {{ None => true, Some(bytes) => {{ if bytes.len() != 8 {{ return Err(StateAccessError::Backend); }} let old = u64::from_le_bytes(bytes.try_into().map_err(|_| StateAccessError::Backend)?); value > old }} }}; if should_write {{ context.state().set(&state_key, &value.to_le_bytes())?; }}"
        )),
    }
}

fn native_declarations(ir: &ServiceIr) -> String {
    ir.native_imports
        .iter()
        .map(|item| {
            format!(
                "    fn {}(input: *const u8, input_len: u32, output: *mut u64) -> u32;\n",
                native_symbol(&item.module, &item.function)
            )
        })
        .collect()
}
fn native_symbol(module: &str, function: &str) -> String {
    format!("jamscript_native_{module}_{function}_v1")
}
fn scriptc_native_symbol(action: &str) -> String {
    format!("jamscript_scriptc_{action}_v1")
}
fn scriptc_entry_symbol(action: &str) -> String {
    format!("jamscript_scriptc_{action}_entry_v1")
}
fn byte_array_literal(bytes: &[u8]) -> String {
    format!(
        "[{}]",
        bytes
            .iter()
            .map(|byte| byte.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn backend_metadata_literal(service_key: [u8; 32]) -> String {
    byte_array_literal(&service_key)
}

fn management_policy_literal(policy: ManagementPolicyConfig) -> String {
    match policy {
        ManagementPolicyConfig::Immutable => {
            "jamscript_runtime_core::ManagementPolicyV1::Immutable".into()
        }
        ManagementPolicyConfig::Key { account } => format!(
            "jamscript_runtime_core::ManagementPolicyV1::Key {{ account: {} }}",
            byte_array_literal(&account)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jamscript_ir::{ActionIr, FieldIr, NativeImportIr, TypeIr};

    #[test]
    fn scriptc_codegen_dispatches_every_action_through_formal_runtime_input() {
        let script_body = |name: &str| ActionIr {
            name: name.into(),
            auth: AuthKind::Wallet,
            input: vec![FieldIr {
                name: "value".into(),
                ty: TypeIr::U32,
            }],
            body: ActionBodyIr::ScriptC {
                symbol: name.into(),
                source_unit: "service.ts".into(),
                state_effect: None,
            },
        };
        let ir = ServiceIr {
            package_name: "multi".into(),
            package_version: "0.2.0".into(),
            language_version: "0.2".into(),
            source: String::new(),
            states: vec![jamscript_ir::StateIr {
                name: "values".into(),
                schema: "test.values/v1".into(),
                kind: jamscript_ir::StateKind::Map,
                key_type: TypeIr::Address,
                value_type: TypeIr::U32,
            }],
            actions: vec![script_body("create"), script_body("update")],
            queries: Vec::new(),
            native_imports: Vec::new(),
        };
        let source =
            generate_no_std_rust_with_scriptc_context(&ir, ArtifactBuildContext::default())
                .unwrap();
        assert!(source.contains("RuntimeRefineInputV1::decode"));
        assert!(source.contains("refine_owned"));
        assert!(source.contains("jamscript_scriptc_create_entry_v1"));
        assert!(source.contains("jamscript_scriptc_update_entry_v1"));
        assert!(source.contains("ScriptActionResultV1::NeedState"));
        assert!(source.contains("context.network_domain()"));
        assert!(!source.contains("NETWORK_DOMAIN"));
        assert!(!source.contains("ACTION_SELECTOR"));
    }

    #[test]
    fn descriptor_codegen_keeps_service_data_out_of_generated_rust() {
        let ir = ServiceIr {
            package_name: "descriptor".into(),
            package_version: "0.1.0".into(),
            language_version: "0.3".into(),
            source: String::new(),
            states: vec![jamscript_ir::StateIr {
                name: "balances".into(),
                schema: "ledger.balances/v1".into(),
                kind: jamscript_ir::StateKind::Map,
                key_type: TypeIr::Address,
                value_type: TypeIr::U64,
            }],
            actions: vec![ActionIr {
                name: "transfer".into(),
                auth: AuthKind::Ownership,
                input: Vec::new(),
                body: ActionBodyIr::ScriptC {
                    symbol: "transfer".into(),
                    source_unit: "service.ts".into(),
                    state_effect: None,
                },
            }],
            queries: Vec::new(),
            native_imports: Vec::new(),
        };
        let descriptor = generate_service_descriptor_c(
            &ir,
            ArtifactBuildContext {
                service_key: [7; 32],
                service_instance_id: [8; 32],
                management_policy: ManagementPolicyConfig::Immutable,
                diagnostic: false,
                ..ArtifactBuildContext::default()
            },
        )
        .unwrap();
        assert!(descriptor.contains("jamscript_service_descriptor_v2"));
        assert!(descriptor.contains("JAMSCRIPT_SERVICE_DESCRIPTOR_V2"));
        assert!(descriptor.contains("1048576"));
        assert!(descriptor.contains("16777216"));
        assert!(descriptor.contains("JAMSCRIPT_AUTH_OWNERSHIP_V1"));
        assert!(descriptor.contains("jamscript_namespace_0"));
        assert!(descriptor.contains("jamscript_scriptc_transfer_entry_v1"));
    }

    #[test]
    fn emits_canonical_bounded_bytes_and_native_abi() {
        let source = generate_no_std_rust(&ServiceIr {
            package_name: "x".into(),
            package_version: "0.1.0".into(),
            language_version: "0.2".into(),
            source: String::new(),
            states: Vec::new(),
            queries: Vec::new(),
            native_imports: vec![NativeImportIr {
                module: "game".into(),
                function: "replay".into(),
            }],
            actions: vec![ActionIr {
                name: "run".into(),
                auth: AuthKind::Wallet,
                input: vec![FieldIr {
                    name: "payload".into(),
                    ty: TypeIr::Bytes { max: 64 },
                }],
                body: ActionBodyIr::Execute(jamscript_ir::ExecuteIr {
                    operation: ExecutionOpIr::NativeBytesToU64 {
                        module: "game".into(),
                        function: "replay".into(),
                        field: "payload".into(),
                    },
                    state_effect: None,
                }),
            }],
        })
        .unwrap();
        assert!(source.contains("bounded_bytes(64usize)"));
        assert!(source.contains("jamscript_native_game_replay_v1"));
        assert!(source.contains("reader.offset != input.len()"));
        assert!(source.contains("0x8000_0000u32 | native_status"));
        assert!(source.contains("output.receipts.len() == 1"));
        assert!(source.contains("context.network_domain()"));
        assert!(!source.contains("NETWORK_DOMAIN"));
        assert!(source.contains("return error_output(error_code)"));
    }

    #[test]
    fn ownership_scriptc_codegen_uses_canonical_payload_and_auth_context() {
        let ir = ServiceIr {
            package_name: "ownership".into(),
            package_version: "1.0.0".into(),
            language_version: "0.3".into(),
            source: String::new(),
            states: Vec::new(),
            queries: Vec::new(),
            native_imports: Vec::new(),
            actions: vec![ActionIr {
                name: "transfer".into(),
                auth: AuthKind::Ownership,
                input: vec![FieldIr {
                    name: "to".into(),
                    ty: TypeIr::Ownership,
                }],
                body: ActionBodyIr::ScriptC {
                    symbol: "transfer".into(),
                    source_unit: "service.ts".into(),
                    state_effect: None,
                },
            }],
        };
        let source =
            generate_no_std_rust_with_scriptc_context(&ir, ArtifactBuildContext::default())
                .unwrap();
        assert!(source.contains("decode_signed_action_v2"));
        assert!(source.contains("encode_scriptc_ownership_context"));
        assert!(source.contains("auth_context.as_ptr()"));
        let decoder = payload_decoder(&ir.actions[0]).unwrap();
        assert!(decoder.contains("let field_0 = reader.ownership()?;"));
        assert!(!decoder.contains("reader.bounded_bytes(4096usize)"));
    }

    #[test]
    fn guest_and_builder_embed_the_same_generated_application() {
        let services = [
            ServiceIr {
                package_name: "counter".into(),
                package_version: "0.1.0".into(),
                language_version: "0.2".into(),
                source: String::new(),
                states: vec![jamscript_ir::StateIr {
                    name: "counter".into(),
                    schema: "counter/v1".into(),
                    kind: jamscript_ir::StateKind::Map,
                    key_type: TypeIr::Address,
                    value_type: TypeIr::U64,
                }],
                queries: Vec::new(),
                native_imports: Vec::new(),
                actions: vec![ActionIr {
                    name: "increment".into(),
                    auth: AuthKind::Wallet,
                    input: vec![FieldIr {
                        name: "value".into(),
                        ty: TypeIr::U64,
                    }],
                    body: ActionBodyIr::Execute(jamscript_ir::ExecuteIr {
                        operation: ExecutionOpIr::ReturnInputField {
                            field: "value".into(),
                        },
                        state_effect: Some(StateEffectIr::Set {
                            state: "counter".into(),
                        }),
                    }),
                }],
            },
            ServiceIr {
                package_name: "game".into(),
                package_version: "0.1.0".into(),
                language_version: "0.2".into(),
                source: String::new(),
                states: Vec::new(),
                queries: Vec::new(),
                native_imports: vec![NativeImportIr {
                    module: "game".into(),
                    function: "replay".into(),
                }],
                actions: vec![ActionIr {
                    name: "submitRun".into(),
                    auth: AuthKind::Wallet,
                    input: vec![FieldIr {
                        name: "run".into(),
                        ty: TypeIr::Bytes { max: 262_144 },
                    }],
                    body: ActionBodyIr::Execute(jamscript_ir::ExecuteIr {
                        operation: ExecutionOpIr::NativeBytesToU64 {
                            module: "game".into(),
                            function: "replay".into(),
                            field: "run".into(),
                        },
                        state_effect: None,
                    }),
                }],
            },
        ];
        let context = ArtifactBuildContext {
            service_key: [7; 32],
            service_instance_id: [6; 32],
            management_policy: ManagementPolicyConfig::Key { account: [4; 32] },
            diagnostic: false,
            ..ArtifactBuildContext::default()
        };
        for ir in services {
            let builder = generate_builder_application_rust(&ir, context).unwrap();
            let guest = generate_no_std_rust_with_context(&ir, context).unwrap();
            let builder_application = builder
                .strip_prefix("pub const JAMSCRIPT_RUNTIME_REFINE_INPUT_VERSION: u8 = 1;\n")
                .unwrap();
            assert!(guest.contains("pub const JAMSCRIPT_RUNTIME_REFINE_INPUT_VERSION: u8 = 1;"));
            assert!(guest.contains(builder_application));
            assert!(!builder.contains("minijam_payload"));
            assert!(!builder.contains("minijam_storage_write"));
            assert!(!builder.contains("read_fnencode"));
            assert!(!builder.contains("service_runtime_guest"));
        }
    }

    #[test]
    fn keeps_application_state_in_refine_and_accumulate_only_cas_commitment() {
        let source = generate_no_std_rust(&ServiceIr {
            package_name: "x".into(),
            package_version: "0.1.0".into(),
            language_version: "0.2".into(),
            source: String::new(),
            states: vec![jamscript_ir::StateIr {
                name: "score".into(),
                schema: "score/v1".into(),
                kind: jamscript_ir::StateKind::Map,
                key_type: TypeIr::Address,
                value_type: TypeIr::U64,
            }],
            queries: Vec::new(),
            native_imports: Vec::new(),
            actions: vec![ActionIr {
                name: "set".into(),
                auth: AuthKind::Wallet,
                input: vec![FieldIr {
                    name: "score".into(),
                    ty: TypeIr::U64,
                }],
                body: ActionBodyIr::Execute(jamscript_ir::ExecuteIr {
                    operation: ExecutionOpIr::ReturnInputField {
                        field: "score".into(),
                    },
                    state_effect: Some(StateEffectIr::Max {
                        state: "score".into(),
                    }),
                }),
            }],
        })
        .unwrap();
        assert!(source.contains("context.state().get"));
        assert!(source.contains("RuntimeRefineOutputV1::decode_transition_header"));
        assert!(source.contains("MANAGED_STATE_COMMITMENT_KEY_V1"));
        assert!(source.contains("SERVICE_KEY"));
        assert!(source.contains("minijam_service_storage_read"));
        assert!(source.contains("read_service_commitment"));
        assert!(!source.contains("minijam_storage_write(state_key"));
        assert!(!source.contains("decode_refined_action"));

        let accumulate = source
            .split("pub extern \"C\" fn minijam_accumulate")
            .nth(1)
            .and_then(|tail| tail.split("struct GeneratedApplication").next())
            .expect("generated accumulate entrypoint");
        assert!(source.contains("pub extern \"C\" fn minijam_accumulate()"));
        assert!(!source.contains("minijam_accumulate(init_input"));
        assert!(accumulate.contains("core::arch::asm!"));
        assert!(accumulate.contains("decode_accumulate_init_input"));
        let heap_init = accumulate.find("guest_support::reset_runtime").unwrap();
        let decode_result = accumulate.find("decode_transition_header").unwrap();
        assert!(heap_init < decode_result);
        assert_eq!(accumulate.matches("minijam_storage_write").count(), 1);
        assert!(!accumulate.contains("nonce_key"));
        assert!(!accumulate.contains("application_key_v1"));
        assert!(!accumulate.contains("StateMax"));
        assert!(!accumulate.contains("StateSet"));
        assert!(accumulate.contains("authoritative_tick > valid_until"));
        assert!(accumulate.contains("header.parent_root != current"));
        assert!(accumulate.contains("MANAGED_STATE_COMMITMENT_KEY_V1"));
    }

    #[test]
    fn accumulate_init_input_fixture_decodes_jambda_transport_and_rejects_malformed() {
        fn encode_fnencode(value: u64, output: &mut Vec<u8>) {
            if value < 0x80 {
                output.push(value as u8);
                return;
            }
            let bytes = value.to_le_bytes();
            let length = bytes
                .iter()
                .rposition(|byte| *byte != 0)
                .map_or(1, |index| index + 1);
            output.push((0xffu8 << (8 - length)) | ((value >> (8 * length)) as u8));
            output.extend_from_slice(&bytes[..length]);
        }

        fn decode_init_input(input: &[u8]) -> Result<(u64, u64, u64), ()> {
            fn read(input: &[u8], offset: &mut usize) -> Result<u64, ()> {
                let first = *input.get(*offset).ok_or(())?;
                *offset += 1;
                if first < 0x80 {
                    return Ok(first as u64);
                }
                let mut length = 0usize;
                while length < 8 && (first & (0x80u8 >> length)) != 0 {
                    length += 1;
                }
                if length == 0 || length > 7 || input.len().saturating_sub(*offset) < length {
                    return Err(());
                }
                let mut low = 0u64;
                for index in 0..length {
                    low |= (*input.get(*offset + index).ok_or(())? as u64) << (8 * index);
                }
                *offset += length;
                Ok(((first as u64 & (0x7fu64 >> length)) << (8 * length)) | low)
            }

            let mut offset = 0;
            let tick = read(input, &mut offset)?;
            let service_id = read(input, &mut offset)?;
            let items_count = read(input, &mut offset)?;
            if offset != input.len() {
                return Err(());
            }
            Ok((tick, service_id, items_count))
        }

        let mut init_input = Vec::new();
        encode_fnencode(42, &mut init_input);
        encode_fnencode(1000, &mut init_input);
        encode_fnencode(3, &mut init_input);
        assert_eq!(decode_init_input(&init_input), Ok((42, 1000, 3)));
        assert_eq!(
            decode_init_input(&init_input[..init_input.len() - 1]),
            Err(())
        );
        let mut trailing = init_input.clone();
        trailing.push(0);
        assert_eq!(decode_init_input(&trailing), Err(()));
        assert_eq!(decode_init_input(&[0x80]), Err(()));
    }

    #[test]
    fn diagnostic_guest_has_fail_fast_traps_and_stage_markers() {
        let ir = ServiceIr {
            package_name: "x".into(),
            package_version: "0.1.0".into(),
            language_version: "0.2".into(),
            source: String::new(),
            states: Vec::new(),
            queries: Vec::new(),
            native_imports: Vec::new(),
            actions: vec![ActionIr {
                name: "run".into(),
                auth: AuthKind::Wallet,
                input: vec![FieldIr {
                    name: "value".into(),
                    ty: TypeIr::U64,
                }],
                body: ActionBodyIr::Execute(jamscript_ir::ExecuteIr {
                    operation: ExecutionOpIr::AddInputField {
                        field: "value".into(),
                        value: 1,
                    },
                    state_effect: None,
                }),
            }],
        };
        let source = generate_no_std_rust_with_context(
            &ir,
            ArtifactBuildContext {
                service_key: [1; 32],
                service_instance_id: [3; 32],
                management_policy: ManagementPolicyConfig::Immutable,
                diagnostic: true,
                ..ArtifactBuildContext::default()
            },
        )
        .unwrap();
        assert!(source.contains("guest_support::diagnostic_stage"));
        assert!(source.contains("jamscript:entry"));
        assert!(source.contains("guest_support::DiagnosticObserver"));
        assert!(source.contains("jamscript:application-auth-verifying"));
        assert!(source.contains("DiagnosticObserver"));
        assert!(!source.contains("global_allocator"));
        assert!(!source.contains("fn panic(_info: &core::panic::PanicInfo<'_>) -> ! { loop {} }"));
    }
}
