#![no_std]
extern crate alloc;
use jam_pvm_common::{
    Service,
    accumulate::{accumulate_items, get_storage, set_storage},
};
use jam_types::*;
include!("program.rs");

struct NativeService;
jam_pvm_common::declare_service!(NativeService);

impl Service for NativeService {
    fn refine(
        _: CoreIndex,
        _: usize,
        _: ServiceId,
        payload: WorkPayload,
        _: WorkPackageHash,
    ) -> WorkOutput {
        assert!(decode(&payload.0).is_some());
        payload.0.into()
    }

    fn accumulate(_: Slot, _: ServiceId, _: usize) -> Option<Hash> {
        for item in accumulate_items() {
            let AccumulateItem::WorkItem(w) = item else {
                continue;
            };
            let Ok(output) = w.result else { continue };
            // Invalid arithmetic rejects this item without dropping other work.
            let _ = apply(
                &output.0,
                |key| {
                    get_storage(key)
                        .map(|v| u64::from_le_bytes(v.try_into().expect("invalid storage")))
                },
                |key, n| {
                    set_storage(key, &n.to_le_bytes()).expect("storage write failed");
                },
            );
        }
        None
    }
}
