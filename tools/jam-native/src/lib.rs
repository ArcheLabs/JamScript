#![no_std]
extern crate alloc;
use jam_pvm_common::{
    Service,
    accumulate::{accumulate_items, get_storage, set_storage},
};
use jam_types::*;
include!("program.rs");

mod auth;

fn signer(call: &[u8]) -> Option<&[u8; 32]> {
    decode(call)?.1.get(..32)?.try_into().ok()
}

fn refine_call(sid: u32, payload: &[u8]) -> Option<&[u8]> {
    if let Some(domain) = SIGNING_DOMAIN {
        let body = payload.get(64..)?;
        auth::verify(&domain, sid, signer(body.get(8..)?)?, payload)?;
        Some(body)
    } else {
        decode(payload)?;
        Some(payload)
    }
}

struct NativeService;
jam_pvm_common::declare_service!(NativeService);

impl Service for NativeService {
    fn refine(
        _: CoreIndex,
        _: usize,
        sid: ServiceId,
        payload: WorkPayload,
        _: WorkPackageHash,
    ) -> WorkOutput {
        if SIGNING_DOMAIN.is_none() {
            assert!(decode(&payload.0).is_some());
            return payload.0.into();
        }
        // An empty output never decodes as a signed call.
        refine_call(sid, &payload.0)
            .unwrap_or_default()
            .to_vec()
            .into()
    }

    fn accumulate(_: Slot, _: ServiceId, _: usize) -> Option<Hash> {
        for item in accumulate_items() {
            let AccumulateItem::WorkItem(w) = item else {
                continue;
            };
            let Ok(output) = w.result else { continue };
            // Refine authenticates the body. Only accumulation sees ordered nonce updates.
            let (call, update) = if SIGNING_DOMAIN.is_some() {
                let Some((nonce, call)) = output.0.split_at_checked(8) else {
                    continue;
                };
                let Some(from) = signer(call) else { continue };
                let key = auth::nonce_key(from);
                let Some(next) = auth::advance(get_storage(&key).as_deref(), nonce) else {
                    continue;
                };
                (call, Some((key, next)))
            } else {
                (&output.0[..], None)
            };
            if apply_bytes(
                call,
                |key| get_storage(key),
                |key, value| {
                    set_storage(key, value).expect("storage write failed");
                },
            )
            .is_some()
            {
                if let Some((key, next)) = update {
                    set_storage(&key, &next).expect("nonce write failed");
                }
            }
        }
        None
    }
}
