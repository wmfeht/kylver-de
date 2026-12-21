// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::notifications::NotificationService;
use crate::notifications::images::NotificationImageResolver;

fn running_toast(config: NotificationsConfig, start: Instant) -> (NotificationStore, u32) {
    let mut store = NotificationStore::new(config, NotificationPaths::in_memory());
    let toast = store.ingest(
        IncomingNotification {
            app_name: "Mail".into(),
            summary: "New message".into(),
            expire_timeout: 5_000,
            ..IncomingNotification::default()
        },
        &NotificationImageResolver::new(),
        start,
    );
    assert!(toast.shown_toast);
    assert_eq!(
        store.next_expiry_deadline(),
        Some(start + Duration::from_secs(5))
    );
    (store, toast.id)
}

fn persisted_store(
    entries: &[(&str, &str)],
) -> (
    tempfile::TempDir,
    NotificationPaths,
    NotificationStore,
    Vec<u32>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = NotificationPaths::from_dir(dir.path());
    let resolver = NotificationImageResolver::with_roots_and_cache(
        Vec::new(),
        Some(Vec::new()),
        dir.path().join("ephemeral-images"),
    );
    let mut store = NotificationStore::new(NotificationsConfig::default(), paths.clone());
    let now = Instant::now();
    let mut ids = Vec::with_capacity(entries.len());
    for (idx, (app, summary)) in entries.iter().enumerate() {
        let out = store.ingest(
            IncomingNotification {
                app_name: (*app).to_owned(),
                summary: (*summary).to_owned(),
                expire_timeout: -1,
                ..IncomingNotification::default()
            },
            &resolver,
            now + Duration::from_millis((idx * 10) as u64),
        );
        ids.push(out.id);
    }
    store.flush_persistence().expect("flush initial");
    (dir, paths, store, ids)
}

fn reloaded_read_state(paths: NotificationPaths) -> (usize, Vec<(u32, bool)>) {
    let reloaded = NotificationStore::new(NotificationsConfig::default(), paths);
    let snap = reloaded.snapshot();
    let flags = snap.history.iter().map(|h| (h.id, h.read)).collect();
    (snap.unread_count, flags)
}

#[test]
fn deferring_a_running_toast_preserves_only_its_unspent_lifetime() {
    let start = Instant::now();
    let (mut store, id) = running_toast(NotificationsConfig::default(), start);
    assert!(store.defer_toasts(&[id], start + Duration::from_secs(1)));
    assert!(!store.snapshot().timers_paused);
    assert!(store.next_expiry_deadline().is_none());

    let promoted = start + Duration::from_secs(30);
    assert!(store.expire_due(promoted).is_empty());
    assert!(store.defer_toasts(&[], promoted));
    let deadline = promoted + Duration::from_secs(4);
    assert_eq!(store.next_expiry_deadline(), Some(deadline));
    assert!(
        store
            .expire_due(deadline - Duration::from_millis(1))
            .is_empty()
    );
    assert_eq!(store.expire_due(deadline), vec![id]);
}

#[test]
fn update_config_at_resumes_paused_timers_relative_to_virtual_now() {
    let mut cfg = NotificationsConfig {
        pause_on_hover: true,
        default_timeout_ms: 5_000,
        ..NotificationsConfig::default()
    };
    let t0 = Instant::now();
    let (mut store, id) = running_toast(cfg.clone(), t0);

    assert!(store.pause_timers(t0 + Duration::from_secs(2)));
    assert!(store.snapshot().timers_paused && store.next_expiry_deadline().is_none());

    let t_resume = t0 + Duration::from_secs(60);
    cfg.pause_on_hover = false;
    assert!(store.update_config_at(cfg, t_resume));
    assert!(!store.snapshot().timers_paused);

    let deadline = store
        .next_expiry_deadline()
        .expect("resumed toast should have an expiry deadline");
    assert_eq!(deadline, t_resume + Duration::from_secs(3));
    assert!(
        store
            .expire_due(t_resume + Duration::from_millis(2_999))
            .is_empty()
    );
    assert_eq!(
        store.expire_due(t_resume + Duration::from_secs(3)),
        vec![id]
    );
    assert!(store.snapshot().active_toasts.is_empty());
}

#[test]
fn update_config_at_keeps_timers_paused_when_pause_on_hover_stays_enabled() {
    let mut cfg = NotificationsConfig {
        pause_on_hover: true,
        ..NotificationsConfig::default()
    };
    let mut store = NotificationStore::new(cfg.clone(), NotificationPaths::in_memory());
    let t0 = Instant::now();
    let outcome = store.ingest(
        IncomingNotification {
            app_name: "Chat".to_owned(),
            summary: "Ping".to_owned(),
            expire_timeout: 4_000,
            ..IncomingNotification::default()
        },
        &NotificationImageResolver::new(),
        t0,
    );
    assert!(outcome.shown_toast && store.pause_timers(t0 + Duration::from_secs(1)));

    cfg.history_limit = 50;
    let t_update = t0 + Duration::from_secs(60);
    assert!(store.update_config_at(cfg, t_update));
    assert!(store.snapshot().timers_paused && store.next_expiry_deadline().is_none());
    assert!(
        store
            .expire_due(t_update + Duration::from_secs(10))
            .is_empty()
    );
}

#[test]
fn mark_read_updates_single_entry_decrements_unread_and_persists() {
    let (_dir, paths, mut store, ids) = persisted_store(&[("Mail", "First"), ("Chat", "Second")]);
    assert!(!store.mark_read(999_999) && !store.has_pending_persistence());

    assert!(store.mark_read(ids[0]) && store.has_pending_persistence());
    store.flush_persistence().expect("flush after mark_read");
    assert!(!store.mark_read(ids[0]) && !store.has_pending_persistence());

    assert_eq!(
        reloaded_read_state(paths),
        (1, vec![(ids[1], false), (ids[0], true)])
    );
}

#[test]
fn mark_read_ids_batches_updates_deduplicates_and_persists() {
    let (_dir, paths, mut store, ids) =
        persisted_store(&[("Mail", "First"), ("Chat", "Second"), ("CI", "Third")]);
    assert_eq!(store.mark_read_ids(&[]), 0);
    assert_eq!(store.mark_read_ids(&[999_999]), 0);
    assert!(!store.has_pending_persistence());

    assert_eq!(store.mark_read_ids(&[ids[0], ids[0], ids[1], 999_999]), 2);
    assert!(store.has_pending_persistence());
    store.flush_persistence().expect("flush batch");
    assert_eq!(store.mark_read_ids(&[ids[0], ids[1]]), 0);

    assert_eq!(
        reloaded_read_state(paths),
        (1, vec![(ids[2], false), (ids[1], true), (ids[0], true)])
    );
}

#[test]
fn service_mark_read_ids_emits_single_snapshot_notification() {
    let service = NotificationService::in_memory(NotificationsConfig::default());
    let first = service.ingest(IncomingNotification {
        app_name: "Mail".into(),
        summary: "First".into(),
        expire_timeout: -1,
        ..IncomingNotification::default()
    });
    let second = service.ingest(IncomingNotification {
        app_name: "Chat".into(),
        summary: "Second".into(),
        expire_timeout: -1,
        ..IncomingNotification::default()
    });
    let third = service.ingest(IncomingNotification {
        app_name: "CI".into(),
        summary: "Third".into(),
        expire_timeout: -1,
        ..IncomingNotification::default()
    });

    let events = Arc::new(AtomicUsize::new(0));
    let events_cb = Arc::clone(&events);
    service.subscribe(move |_| {
        events_cb.fetch_add(1, Ordering::SeqCst);
    });

    assert_eq!(service.mark_read_ids(&[first.id, second.id]), 2);
    assert_eq!(
        (
            events.load(Ordering::SeqCst),
            service.snapshot().unread_count
        ),
        (1, 1)
    );

    assert_eq!(service.mark_read_ids(&[first.id, second.id]), 0);
    assert_eq!(events.load(Ordering::SeqCst), 1);

    assert_eq!(service.mark_read_ids(&[third.id]), 1);
    assert_eq!(
        (
            events.load(Ordering::SeqCst),
            service.snapshot().unread_count
        ),
        (2, 0)
    );
}
