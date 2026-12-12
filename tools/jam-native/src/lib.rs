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
            let _ = apply_bytes(
                &output.0,
                |key| get_storage(key),
                |key, value| {
                    set_storage(key, value).expect("storage write failed");
                },
            );
        }
        None
    }
}
