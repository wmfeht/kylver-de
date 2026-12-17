// SPDX-License-Identifier: MIT

use super::{AcquireOutcome, GpuError, SemaphorePoolTracker, SlotToken};

pub(super) fn assert_tracker_counts(
    tracker: &SemaphorePoolTracker<u64>,
    idle: usize,
    in_flight: usize,
    allocated: usize,
) {
    assert_eq!(tracker.idle_count(), idle);
    assert_eq!(tracker.in_flight_count(), in_flight);
    assert_eq!(tracker.total_allocated(), allocated);
}

fn assert_acquired_slots(tracker: &SemaphorePoolTracker<u64>, tokens: [SlotToken; 3]) {
    let [t0, t1, t2] = tokens;
    assert!(tracker.is_acquired(t0));
    assert!(tracker.is_acquired(t1));
    assert!(tracker.is_acquired(t2));
}

pub(super) fn fill_tracker_to_capacity(tracker: &mut SemaphorePoolTracker<u64>) -> [SlotToken; 3] {
    // Allocate up to capacity (3 slots).
    let t0 = match tracker.acquire().expect("acquire slot 0") {
        AcquireOutcome::AllocateNew {
            token,
            reused_vacant_index,
        } => {
            assert!(!reused_vacant_index);
            assert_eq!(token.index, 0);
            token
        }
        AcquireOutcome::Reused(_) => panic!("expected fresh allocation for slot 0"),
    };
    let t1 = match tracker.acquire().expect("acquire slot 1") {
        AcquireOutcome::AllocateNew { token, .. } => {
            assert_eq!(token.index, 1);
            token
        }
        AcquireOutcome::Reused(_) => panic!("expected fresh allocation for slot 1"),
    };
    let t2 = match tracker.acquire().expect("acquire slot 2") {
        AcquireOutcome::AllocateNew { token, .. } => {
            assert_eq!(token.index, 2);
            token
        }
        AcquireOutcome::Reused(_) => panic!("expected fresh allocation for slot 2"),
    };

    assert_eq!(tracker.total_allocated(), 3);
    assert_eq!(tracker.idle_count(), 0);
    assert_eq!(tracker.in_flight_count(), 0);
    assert_acquired_slots(tracker, [t0, t1, t2]);

    // 4th acquisition must fail cleanly without exceeding max_pool_size.
    assert!(matches!(tracker.acquire(), Err(GpuError::SyncObj(_))));
    assert_eq!(tracker.total_allocated(), 3);
    [t0, t1, t2]
}

pub(super) fn submit_tracker_batches(
    tracker: &mut SemaphorePoolTracker<u64>,
    tokens: [SlotToken; 3],
) {
    let [t0, t1, t2] = tokens;
    // Mark batch 1 (t0, t1) and batch 2 (t2) as in-flight.
    assert_eq!(tracker.mark_in_flight(&[t0, t1], 10), 2);
    // Double-marking already-in-flight tokens must be a safe no-op and enqueue nothing.
    assert_eq!(tracker.mark_in_flight(&[t0, t1], 99), 0);
    assert_eq!(tracker.mark_in_flight(&[t2], 20), 1);
}

pub(super) fn assert_no_completed_batches(tracker: &mut SemaphorePoolTracker<u64>) {
    // Non-blocking reclaim where nothing is complete yet reclaims 0.
    let outcome = tracker.reclaim_where(|id| *id < 10);
    assert_eq!(outcome.reclaimed_to_idle, 0);
    assert!(outcome.vacated_slot_indices.is_empty());
    assert!(outcome.completions.is_empty());
}

pub(super) fn assert_new_generation(
    tracker: &SemaphorePoolTracker<u64>,
    t0: SlotToken,
    t0_reused: SlotToken,
) {
    assert_eq!(t0_reused.index, 0);
    assert_ne!(t0_reused.generation, t0.generation);
    assert!(!tracker.is_acquired(t0));
    assert!(tracker.is_acquired(t0_reused));
}

pub(super) fn submit_poisoned_signal(
    tracker: &mut SemaphorePoolTracker<u64>,
    wait_tok: SlotToken,
    sig_tok: SlotToken,
) {
    assert_eq!(tracker.mark_in_flight(&[wait_tok, sig_tok], 77), 2);
    assert!(tracker.mark_in_flight_slot_for_destruction(sig_tok));
}

pub(super) fn assert_foreign_transitions_rejected(
    tracker_a: &mut SemaphorePoolTracker<()>,
    b0: SlotToken,
) {
    assert!(!tracker_a.return_to_idle(b0));
    assert!(!tracker_a.vacate_acquired(b0));
    assert_eq!(tracker_a.mark_in_flight(&[b0], ()), 0);
}
