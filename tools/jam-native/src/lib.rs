#![no_std]
extern crate alloc;
use jam_pvm_common::{
    Service,
    accumulate::{accumulate_items, get_storage, set_storage},
};
use jam_types::*;
include!("key.rs");

struct ScalarAdd;
jam_pvm_common::declare_service!(ScalarAdd);

impl Service for ScalarAdd {
    fn refine(
        _: CoreIndex,
        _: usize,
        _: ServiceId,
        payload: WorkPayload,
        _: WorkPackageHash,
    ) -> WorkOutput {
        assert_eq!(payload.0.len(), 8);
        payload.0.into()
    }

    fn accumulate(_: Slot, _: ServiceId, _: usize) -> Option<Hash> {
        for item in accumulate_items() {
            let AccumulateItem::WorkItem(w) = item else {
                continue;
            };
            let Ok(output) = w.result else { continue };
            let delta = u64::from_le_bytes(output.0.try_into().expect("invalid result"));
            let total = get_storage(KEY).map_or(0, |v| {
                u64::from_le_bytes(v.try_into().expect("invalid storage"))
            });
            let next = total.checked_add(delta).expect("u64 overflow");
            set_storage(KEY, &next.to_le_bytes()).expect("storage write failed");
        }
        None
    }
}
