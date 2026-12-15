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
        if DUAL {
            #[cfg(not(feature = "dual"))]
            return None;
            #[cfg(feature = "dual")]
            return auth::verify_dual(&domain, sid, payload, signer);
        }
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
        if DUAL {
            let before = jam_pvm_common::refine::gas();
            let Some(body) = refine_call(sid, &payload.0) else {
                return alloc::vec::Vec::new().into();
            };
            let used = before - jam_pvm_common::refine::gas();
            let mut result = used.to_le_bytes().to_vec();
            #[cfg(feature = "receipts")]
            result.extend_from_slice(&jamscript_crypto::blake2_256(&payload.0));
            result.extend_from_slice(body);
            return result.into();
        }
        // An empty output never decodes as a signed call.
        refine_call(sid, &payload.0)
            .unwrap_or_default()
            .to_vec()
            .into()
    }

    fn accumulate(_slot: Slot, _: ServiceId, _: usize) -> Option<Hash> {
        for item in accumulate_items() {
            let AccumulateItem::WorkItem(w) = item else {
                continue;
            };
            let Ok(output) = w.result else { continue };
            #[cfg(feature = "receipts")]
            let Some((meter, tail)) = output.0.split_at_checked(8) else {
                continue;
            };
            #[cfg(feature = "receipts")]
            let Some((packet_id, body)) = tail.split_at_checked(32) else {
                continue;
            };
            // Refine authenticates the body. Only accumulation sees ordered nonce updates.
            let (call, update) = if SIGNING_DOMAIN.is_some() {
                #[cfg(not(feature = "receipts"))]
                let (meter, body) = if DUAL {
                    let Some(pair) = output.0.split_at_checked(8) else {
                        continue;
                    };
                    pair
                } else {
                    (&[][..], &output.0[..])
                };
                let Some((nonce, call)) = body.split_at_checked(8) else {
                    continue;
                };
                let Some(from) = signer(call) else { continue };
                let key = auth::nonce_key(from);
                let Some(next) = auth::advance(get_storage(&key).as_deref(), nonce) else {
                    continue;
                };
                (call, Some((key, next, meter)))
            } else {
                (&output.0[..], None)
            };
            #[cfg(feature = "receipts")]
            let mut wrote = false;
            if apply_bytes(
                call,
                |key| get_storage(key),
                |key, value| {
                    #[cfg(feature = "receipts")]
                    {
                        wrote = true;
                    }
                    set_storage(key, value).expect("storage write failed");
                },
            )
            .is_some()
            {
                if let Some((key, next, meter)) = update {
                    set_storage(&key, &next).expect("nonce write failed");
                    #[cfg(feature = "receipts")]
                    {
                        let mut receipt_key = b"\0receipt/v1".to_vec();
                        receipt_key.extend_from_slice(packet_id);
                        let mut value = signer(call).expect("validated signer").to_vec();
                        value.extend_from_slice(&body[..8]);
                        value.extend_from_slice(&_slot.to_le_bytes());
                        value.push(u8::from(wrote));
                        set_storage(&receipt_key, &value).expect("receipt write failed");
                    }
                    if DUAL {
                        set_storage(b"\0last-auth-gas/v1", meter).expect("meter write failed");
                    }
                }
            }
        }
        None
    }
}
