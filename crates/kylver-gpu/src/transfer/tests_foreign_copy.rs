// SPDX-License-Identifier: MIT

use super::blit::{handle_unsubmitted_copy_cleanup, should_return_export_fence};
use super::context::next_foreign_copy_gen;
use super::foreign_copy::{
    FOREIGN_COPY_RING_SLOTS, RingSlotChoice, select_foreign_ring_slot_action,
    select_nonblocking_foreign_ring_slot,
};
use super::image_caches::{CachedImageKind, ImportedImageCaches};

#[test]
fn foreign_client_key_does_not_collide_with_staging_or_scanout_key() {
    let mut caches = ImportedImageCaches::new();
    caches.insert(CachedImageKind::Staging, 1, "staging-slot-1");
    caches.insert(CachedImageKind::ForeignClient, 1, "foreign-client-1");
    caches.insert(CachedImageKind::Scanout, 1, "scanout-slot-1");

    let before = [
        caches.get(CachedImageKind::Staging, 1).copied(),
        caches.get(CachedImageKind::ForeignClient, 1).copied(),
        caches.get(CachedImageKind::Scanout, 1).copied(),
    ];
    let removed = caches.remove_keys(CachedImageKind::ForeignClient, &[1]);
    let after = [
        caches.get(CachedImageKind::Staging, 1).copied(),
        caches.get(CachedImageKind::ForeignClient, 1).copied(),
        caches.get(CachedImageKind::Scanout, 1).copied(),
    ];
    assert_eq!(
        before,
        [
            Some("staging-slot-1"),
            Some("foreign-client-1"),
            Some("scanout-slot-1")
        ]
    );
    assert_eq!(removed, vec!["foreign-client-1"]);
    assert_eq!(
        after,
        [Some("staging-slot-1"), None, Some("scanout-slot-1")]
    );
}

#[test]
fn unsubmitted_copy_cleanup_destroys_wait_sem_and_returns_fence() {
    let mut destroyed_semaphores = Vec::new();
    let mut returned_fences = Vec::new();
    handle_unsubmitted_copy_cleanup(
        Some(99_u64),
        7_u64,
        |s| destroyed_semaphores.push(s),
        |f| returned_fences.push(f),
    );
    handle_unsubmitted_copy_cleanup::<u64, u64>(
        None,
        8,
        |s| destroyed_semaphores.push(s),
        |f| returned_fences.push(f),
    );
    assert_eq!(
        (destroyed_semaphores, returned_fences),
        (vec![99], vec![7, 8])
    );
}

#[test]
fn foreign_copy_ring_selects_free_slot_appends_up_to_cap_and_replaces_mismatch() {
    let choices = [
        select_foreign_ring_slot_action(&[], 0, FOREIGN_COPY_RING_SLOTS),
        select_foreign_ring_slot_action(&[(true, false)], 1, FOREIGN_COPY_RING_SLOTS),
        select_foreign_ring_slot_action(&[(true, true), (true, false)], 1, FOREIGN_COPY_RING_SLOTS),
        select_foreign_ring_slot_action(
            &[(true, false), (true, false), (true, false)],
            2,
            FOREIGN_COPY_RING_SLOTS,
        ),
        select_foreign_ring_slot_action(
            &[(false, false), (false, false), (false, false)],
            1,
            FOREIGN_COPY_RING_SLOTS,
        ),
    ];
    assert_eq!(
        (FOREIGN_COPY_RING_SLOTS, choices),
        (
            3,
            [
                RingSlotChoice::AppendNew(0),
                RingSlotChoice::AppendNew(1),
                RingSlotChoice::Reuse(0),
                RingSlotChoice::Reuse(2),
                RingSlotChoice::ReplaceWait(1),
            ]
        )
    );
}

#[test]
fn nonblocking_foreign_copy_ring_returns_none_when_all_slots_busy() {
    assert_eq!(
        select_nonblocking_foreign_ring_slot(&[], 0, FOREIGN_COPY_RING_SLOTS),
        Some(RingSlotChoice::AppendNew(0))
    );
    assert_eq!(
        select_nonblocking_foreign_ring_slot(&[(true, false)], 1, FOREIGN_COPY_RING_SLOTS),
        Some(RingSlotChoice::AppendNew(1))
    );
    assert_eq!(
        select_nonblocking_foreign_ring_slot(
            &[(true, false), (true, true), (false, true)],
            2,
            FOREIGN_COPY_RING_SLOTS,
        ),
        Some(RingSlotChoice::Reuse(1))
    );
    assert_eq!(
        select_nonblocking_foreign_ring_slot(
            &[(false, false), (false, true), (false, false)],
            2,
            FOREIGN_COPY_RING_SLOTS,
        ),
        Some(RingSlotChoice::ReplaceWait(1))
    );
    assert_eq!(
        select_nonblocking_foreign_ring_slot(
            &[(true, false), (true, false), (true, false)],
            0,
            FOREIGN_COPY_RING_SLOTS,
        ),
        None
    );
    assert_eq!(
        select_nonblocking_foreign_ring_slot(
            &[(false, false), (false, false), (false, false)],
            1,
            FOREIGN_COPY_RING_SLOTS,
        ),
        None
    );
}

#[test]
fn foreign_copy_gen_is_globally_unique_and_non_zero() {
    let a = next_foreign_copy_gen();
    let b = next_foreign_copy_gen();
    let c = next_foreign_copy_gen();
    assert!(a > 0 && b > a && c > b);
}

#[test]
fn export_fence_returned_only_when_device_not_lost() {
    assert!(should_return_export_fence(false));
    assert!(!should_return_export_fence(true));
}
