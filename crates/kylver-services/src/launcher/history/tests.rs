// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn round_trips_versioned_json_and_recovers_from_invalid_state() {
    let now = 1_798_243_200;
    let mut data = LauncherHistoryData::default();
    assert!(data.record_at("foot", now));
    assert!(data.record_at("foot", now + 60));
    assert!(data.record_at("foot", now + 120));
    let bytes = data.to_json_bytes().expect("serialize");
    let parsed = LauncherHistoryData::from_json_bytes(&bytes, now + 120);
    assert_eq!(parsed.entries().len(), 1);
    assert_eq!(parsed.entries()[0].desktop_id, "foot");
    assert!((parsed.entries()[0].rank - 3.0).abs() < f64::EPSILON);
    assert_eq!(parsed.entries()[0].last_accessed, now + 120);

    assert!(LauncherHistoryData::from_json_bytes(b"not json", now).is_empty());
    assert!(LauncherHistoryData::from_json_bytes(br#"{"version":2,"entries":[]}"#, now).is_empty());
}

#[test]
fn merges_duplicates_skips_invalid_entries_and_clamps_future_timestamps() {
    let now = 1_000_000;
    let payload = br#"{
        "version": 1,
        "entries": [
            {"desktop_id": "foot", "rank": 2.0, "last_accessed": 900000},
            {"desktop_id": "foot", "rank": 3.5, "last_accessed": 950000},
            {"desktop_id": "", "rank": 5.0, "last_accessed": 950000},
            {"desktop_id": "bad\nctrl", "rank": 5.0, "last_accessed": 950000},
            {"desktop_id": "zero", "rank": 0.0, "last_accessed": 950000},
            {"desktop_id": "neg", "rank": -1.0, "last_accessed": 950000}
        ]
    }"#;
    let parsed = LauncherHistoryData::from_json_bytes(payload, now);
    assert_eq!(parsed.entries().len(), 1);
    assert_eq!(parsed.entries()[0].desktop_id, "foot");
    assert!((parsed.entries()[0].rank - 5.5).abs() < f64::EPSILON);
    assert_eq!(parsed.entries()[0].last_accessed, 950_000);

    let future = frecency_boost(1.0, now + 99_999, now);
    let current = frecency_boost(1.0, now, now);
    assert!((future - current).abs() < 1e-12);
}

#[test]
fn ages_above_10000_and_prunes_at_1001_entries() {
    let now = 2_000_000;
    let big = serde_json::json!({
        "version": 1,
        "entries": [
            {"desktop_id": "heavy", "rank": 9_999.0, "last_accessed": now},
            {"desktop_id": "tiny", "rank": 1.0, "last_accessed": now},
            {"desktop_id": "push", "rank": 1.0, "last_accessed": now},
        ]
    });
    let data = LauncherHistoryData::from_json_bytes(
        serde_json::to_string(&big).expect("json").as_bytes(),
        now,
    );
    assert!(data.entry("tiny").is_none());
    assert!(data.entry("push").is_none());
    let heavy_rank = data.entry("heavy").expect("heavy retained").rank;
    assert!((heavy_rank - 8_998.2).abs() < 0.5);

    let mut many = LauncherHistoryData::default();
    for i in 0..1_001 {
        many.record_at(&format!("app-{i:04}"), now + i as u64);
    }
    assert_eq!(many.len(), LAUNCHER_HISTORY_MAX_ENTRIES);
    assert!(many.entry("app-0000").is_none());
    assert!(many.entry("app-1000").is_some());
}

#[test]
fn rapid_activations_flush_and_clear_invalidates_pending_save() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("launcher-history.json");
    let store = LauncherHistoryStore::open(path.clone());

    let held = shared_writer().hold();
    for i in 0..10 {
        assert!(store.record_at("foot", 1_000 + i));
    }
    store.clear();
    drop(held);
    assert!(store.flush(Duration::from_secs(5)));

    let reloaded = LauncherHistoryStore::open(path.clone());
    assert!(reloaded.snapshot().is_empty());

    for i in 0..5 {
        assert!(store.record_at("ghostty", 2_000 + i));
    }
    assert!(store.flush(Duration::from_secs(5)));

    let after_restart = LauncherHistoryStore::open(path);
    let entry = after_restart
        .snapshot()
        .entry("ghostty")
        .cloned()
        .expect("ghostty persisted");
    assert!((entry.rank - 5.0).abs() < f64::EPSILON);
    assert_eq!(entry.last_accessed, 2_004);
}

#[test]
fn frecency_decay_moves_recent_above_stale_then_decays_back() {
    let t0 = 10_000_000;
    let stale_ts = t0 - 30 * 24 * 3600;
    let stale_now = frecency_boost(10.0, stale_ts, t0);
    let fresh_now = frecency_boost(1.0, t0, t0);
    assert!(fresh_now > stale_now);

    let t1 = t0 + 24 * 3600;
    let stale_later = frecency_boost(10.0, stale_ts, t1);
    let fresh_later = frecency_boost(1.0, t0, t1);
    assert!(stale_later > fresh_later);
}

fn assert_serialized_under_data_lock(
    store: &LauncherHistoryStore,
    first: impl FnOnce(LauncherHistoryStore) + Send + 'static,
    second: impl FnOnce(LauncherHistoryStore) + Send + 'static,
    label: &str,
) {
    let held = shared_writer().hold();
    let queue_lock = shared_writer().lock_queue();

    let store_a = store.clone();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let first_thread = std::thread::spawn(move || {
        let _ = started_tx.send(());
        first(store_a);
    });
    started_rx.recv().expect("first started");
    let deadline = Instant::now() + Duration::from_secs(2);
    while store.data.try_read().is_ok() && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(
        store.data.try_write().is_err(),
        "{label}: first operation must hold data write lock while enqueueing"
    );

    let store_b = store.clone();
    let (second_done_tx, second_done_rx) = std::sync::mpsc::channel();
    let second_thread = std::thread::spawn(move || {
        second(store_b);
        let _ = second_done_tx.send(());
    });
    assert!(
        second_done_rx
            .recv_timeout(Duration::from_millis(30))
            .is_err(),
        "{label}: second operation must wait until first finishes enqueueing"
    );

    drop(queue_lock);
    first_thread.join().expect("first thread");
    second_thread.join().expect("second thread");
    drop(held);
    assert!(store.flush(Duration::from_secs(5)));
}

#[test]
fn record_at_and_clear_linearize_under_data_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("launcher-history.json");
    let store = LauncherHistoryStore::open(path.clone());

    assert_serialized_under_data_lock(
        &store,
        |s| {
            assert!(s.record_at("stale-app", 1_000));
        },
        |s| s.clear(),
        "record_then_clear",
    );
    assert!(store.snapshot().is_empty());
    assert!(
        LauncherHistoryStore::open(path.clone())
            .snapshot()
            .is_empty()
    );

    assert!(store.record_at("old-app", 500));
    assert!(store.flush(Duration::from_secs(5)));
    assert_serialized_under_data_lock(
        &store,
        |s| s.clear(),
        |s| {
            assert!(s.record_at("fresh-app", 2_000));
        },
        "clear_then_record",
    );
    let reloaded = LauncherHistoryStore::open(path).snapshot();
    assert!(reloaded.entry("old-app").is_none());
    assert!(reloaded.entry("fresh-app").is_some());
}

#[test]
fn overflowing_duplicate_and_distinct_ranks_age_to_finite_values() {
    let now = 2_000_000;
    let payload = br#"{
        "version": 1,
        "entries": [
            {"desktop_id": "dup", "rank": 1e308, "last_accessed": 1999000},
            {"desktop_id": "dup", "rank": 1e308, "last_accessed": 2000000},
            {"desktop_id": "other", "rank": 1e308, "last_accessed": 2000000},
            {"desktop_id": "tiny", "rank": 1.0, "last_accessed": 2000000}
        ]
    }"#;
    let parsed = LauncherHistoryData::from_json_bytes(payload, now);
    assert!(!parsed.is_empty());
    let total: f64 = parsed.entries().iter().map(|entry| entry.rank).sum();
    assert!(total.is_finite());
    assert!(total <= LAUNCHER_HISTORY_MAX_TOTAL_RANK);
    assert!(parsed.entry("tiny").is_none());
    for entry in parsed.entries() {
        assert!(entry.rank.is_finite() && entry.rank >= 1.0);
        assert!(frecency_boost(entry.rank, entry.last_accessed, now).is_finite());
    }
    let dup = parsed.entry("dup").expect("dup retained");
    let other = parsed.entry("other").expect("other retained");
    assert!(dup.rank > other.rank);
    assert_eq!(dup.last_accessed, 2_000_000);
}

#[test]
fn revision_increments_on_record_and_non_empty_clear() {
    let store = LauncherHistoryStore::in_memory();
    let rev0 = store.revision();
    store.clear();
    assert_eq!(store.revision(), rev0);

    assert!(store.record_at("foot", 1_000));
    let rev1 = store.revision();
    assert!(rev1 > rev0);

    assert!(!store.record_at("", 1_001));
    assert_eq!(store.revision(), rev1);

    let clone = store.clone();
    assert_eq!(clone, store);

    store.clear();
    let rev2 = store.revision();
    assert!(rev2 > rev1);
    assert_eq!(clone.revision(), rev2);
}
