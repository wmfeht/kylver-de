// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_protocol::ipc::WindowSummary;

use super::*;

mod muting;

#[test]
fn dnd_silences_normal_toasts_but_allows_critical_and_persists_history() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = NotificationService::offline(NotificationsConfig::default(), dir.path());

    assert!(svc.set_dnd(true));
    let normal = svc.ingest(IncomingNotification {
        app_name: "Mail".to_owned(),
        summary: "New message".to_owned(),
        body: "Hello from <b>Kylver</b>!".to_owned(),
        expire_timeout: -1,
        urgency: NotificationUrgency::Normal,
        ..IncomingNotification::default()
    });
    assert!(!normal.ignored);
    assert!(!normal.shown_toast, "DND must suppress normal toast");
    assert_eq!(svc.snapshot().active_toasts.len(), 0);
    let snap = svc.snapshot();
    assert_eq!(snap.history.len(), 1);
    assert_eq!(snap.unread_count, 1);
    assert!(snap.history[0].silenced);

    let critical = svc.ingest(IncomingNotification {
        app_name: "Battery".to_owned(),
        summary: "Battery Critical".to_owned(),
        body: "Plug in charger".to_owned(),
        expire_timeout: -1,
        urgency: NotificationUrgency::Critical,
        ..IncomingNotification::default()
    });
    assert!(critical.shown_toast, "critical bypasses DND by default");
    assert_eq!(svc.snapshot().active_toasts.len(), 1);
    assert_eq!(svc.snapshot().history.len(), 2);

    // Flush and reload from disk: DND and history persist cleanly.
    svc.flush_persistence().expect("flush");
    let reloaded = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert!(reloaded.is_dnd());
    assert_eq!(reloaded.snapshot().history.len(), 2);
    assert_eq!(reloaded.snapshot().unread_count, 2);
}

#[test]
fn rules_mute_ignore_sync_tag_replacement_and_hover_pause_expiry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = NotificationsConfig::default();
    cfg.rules.push(NotificationRule {
        app_name: Some("noisy-*".to_owned()),
        ignore: true,
        ..NotificationRule::default()
    });
    cfg.rules.push(NotificationRule {
        app_name: Some("Pager".to_owned()),
        bypass_dnd: true,
        timeout_ms: Some(3_000),
        ..NotificationRule::default()
    });

    let svc = NotificationService::offline(cfg, dir.path());
    svc.set_dnd(true);

    let dropped = svc.ingest(IncomingNotification {
        app_name: "Noisy-Daemon".to_owned(),
        summary: "spam".to_owned(),
        ..IncomingNotification::default()
    });
    assert!(dropped.ignored);
    assert!(svc.snapshot().history.is_empty());

    let t0 = Instant::now();
    let first = svc.ingest_at(
        IncomingNotification {
            app_name: "Pager".to_owned(),
            summary: "Volume 40%".to_owned(),
            sync_tag: Some("volume".to_owned()),
            expire_timeout: -1,
            transient: true,
            ..IncomingNotification::default()
        },
        t0,
    );
    assert!(first.shown_toast);
    assert_eq!(svc.snapshot().history.len(), 0, "transient skips history");

    // Second notification with identical sync_tag replaces in place.
    let second = svc.ingest_at(
        IncomingNotification {
            app_name: "Pager".to_owned(),
            summary: "Volume 60%".to_owned(),
            sync_tag: Some("volume".to_owned()),
            expire_timeout: -1,
            transient: true,
            ..IncomingNotification::default()
        },
        t0 + Duration::from_millis(500),
    );
    assert_eq!(second.id, first.id);
    assert_eq!(svc.snapshot().active_toasts.len(), 1);
    assert_eq!(svc.snapshot().active_toasts[0].summary(), "Volume 60%");

    // Pause at t0 + 1.5s, verify expiry does not fire while paused, then resume and expire.
    svc.pause_timers_at(t0 + Duration::from_millis(1_500));
    assert!(svc.next_expiry_deadline().is_none());
    assert!(svc.expire_due_at(t0 + Duration::from_secs(60)).is_empty());

    svc.resume_timers_at(t0 + Duration::from_secs(60));
    assert!(svc.next_expiry_deadline().is_some());
    let expired = svc.expire_due_at(t0 + Duration::from_secs(65));
    assert_eq!(expired, vec![first.id]);
    assert!(svc.snapshot().active_toasts.is_empty());
}

#[test]
fn markup_parser_sanitizes_urls_and_lifts_browser_origin() {
    let parsed = parse_body(
        "<a href=\"https://github.com/kylver/kylver-de\">github.com</a>\nBuild <b>passed</b> at https://example.com/ok.",
        "Firefox",
        Some("org.mozilla.firefox.desktop"),
    );
    assert_eq!(parsed.source_origin.as_deref(), Some("github.com"));
    assert!(parsed.spans.iter().any(|s| s.bold && s.text == "passed"));
    assert!(
        parsed
            .spans
            .iter()
            .any(|s| s.link.as_deref() == Some("https://example.com/ok"))
    );
}

#[test]
fn rejects_dangerous_urls() {
    for url in [
        "javascript:alert(1)",
        "https://user:pass@evil.example/",
        "http://0x7f000001/",
        "https://example.com/../../etc/passwd",
    ] {
        assert!(validate_url(url).is_none(), "accepted {url}");
    }
}

#[test]
fn image_data_validator_enforces_bounds_and_downsamples() {
    // Oversized dimensions rejected before allocation.
    let bad = RawImageData {
        width: 4096,
        height: 4096,
        rowstride: 4096 * 4,
        has_alpha: true,
        bits_per_sample: 8,
        channels: 4,
        data: Vec::new(),
    };
    assert!(validate_and_downsample_image_data(&bad).is_none());

    // Valid 256x128 RGB buffer downsamples to 128x64 RGBA8888.
    let raw = RawImageData {
        width: 256,
        height: 128,
        rowstride: 256 * 3,
        has_alpha: false,
        bits_per_sample: 8,
        channels: 3,
        data: vec![120u8; 256 * 128 * 3],
    };
    let thumb = validate_and_downsample_image_data(&raw).expect("downsampled");
    assert_eq!(thumb.width, 128);
    assert_eq!(thumb.height, 64);
    let pixels = &thumb.rgba;
    assert_eq!(pixels.len(), 128 * 64 * 4);
    assert_eq!(&pixels[0..4], &[120, 120, 120, 255]);
}

#[test]
fn matches_notification_windows_by_desktop_entry_and_app_name() {
    let windows = vec![WindowSummary {
        id: 77,
        app_id: "firefox".to_owned(),
        title: "Docs".to_owned(),
        workspace_id: 1,
        focused: false,
        floating: false,
        fullscreen: false,
        maximized: false,
        urgent: false,
        geometry: [0, 0, 800, 600],
        ..WindowSummary::default()
    }];
    assert_eq!(
        match_notification_window_id(&windows, Some("org.mozilla.firefox.desktop"), "Browser"),
        Some(77)
    );
    assert_eq!(
        match_notification_window_id(&windows, None, "Firefox"),
        Some(77)
    );
    assert_eq!(match_notification_window_id(&windows, None, "Slack"), None);
}

fn history_store(dir: &tempfile::TempDir) -> (NotificationStore, NotificationImageResolver) {
    let resolver = NotificationImageResolver::with_roots_and_cache(
        Vec::new(),
        Some(Vec::new()),
        dir.path().join("ephemeral-images"),
    );
    let store = NotificationStore::new(
        NotificationsConfig::default(),
        NotificationPaths::from_dir(dir.path()),
    );
    (store, resolver)
}

fn assert_download_progress(snap: &NotificationSnapshot, id: u32) {
    assert_eq!(snap.active_toasts.len(), 1);
    let toast = &snap.active_toasts[0];
    assert_eq!(toast.id(), id);
    assert_eq!(toast.summary(), "Downloading 50%");
    assert!(toast.record.overlay.transient);
}

fn history_item(app_name: &str, summary: &str) -> IncomingNotification {
    IncomingNotification {
        app_name: app_name.to_owned(),
        summary: summary.to_owned(),
        expire_timeout: -1,
        transient: false,
        ..IncomingNotification::default()
    }
}

#[test]
fn app_mute_hides_history_and_toasts_without_deleting_until_unmuted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = NotificationService::offline(NotificationsConfig::default(), dir.path());
    svc.ingest(history_item("Chat", "Read"));
    svc.mark_all_read();
    let unread = svc.ingest(history_item("Chat", "Unread"));
    svc.pause_timers();
    svc.flush_persistence().expect("save before mute");

    assert!(svc.set_app_muted("chat.desktop", true));
    let muted = svc.snapshot();
    assert_eq!(muted.unread_count, 0);
    assert!(muted.history.is_empty());
    assert!(muted.active_toasts.is_empty());
    assert!(!muted.timers_paused);
    assert!(svc.ingest(history_item("Chat", "Muted")).ignored);
    assert_eq!(svc.snapshot(), muted);

    svc.set_dnd(true);
    svc.set_dnd(false);
    assert_eq!(svc.snapshot().muted_apps.len(), 1);
    assert!(svc.snapshot().history.is_empty());

    svc.flush_persistence().expect("save after mute");
    let reloaded = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert_eq!(reloaded.snapshot().muted_apps, vec!["chat.desktop"]);
    assert_eq!(reloaded.snapshot().unread_count, 0);
    assert!(reloaded.set_app_muted("Chat", false));
    assert_eq!(reloaded.snapshot().history.len(), 2);
    assert_eq!(reloaded.snapshot().unread_count, 1);

    assert!(svc.set_app_muted("Chat", false));
    let restored = svc.snapshot();
    assert_eq!(restored.unread_count, 1);
    assert_eq!(restored.history.len(), 2);
    assert_eq!(restored.history[0].id, unread.id);

    let allowed = svc.ingest(history_item("Chat", "Allowed"));
    assert!(allowed.shown_toast);
    let snap = svc.snapshot();
    assert_eq!(snap.unread_count, 2);
    assert_eq!(snap.history.len(), 3);
    assert_eq!(snap.history[0].id, allowed.id);
}

#[test]
fn app_mute_survives_unrelated_config_changes_and_blocks_replacements() {
    let svc = NotificationService::in_memory(NotificationsConfig::default());
    assert!(svc.set_app_muted("Chat", true));
    svc.update_config(NotificationsConfig {
        muted_apps: vec!["Games".to_owned()],
        rules: vec![NotificationRule {
            app_name: Some("Noisy-*".to_owned()),
            mute: true,
            ..NotificationRule::default()
        }],
        ..NotificationsConfig::default()
    });
    let mail = svc.ingest(history_item("Mail", "Keep"));
    svc.mark_all_read();
    let before = svc.snapshot();
    for app in ["Chat", "Games", "Noisy-App"] {
        let outcome = svc.ingest(IncomingNotification {
            replaces_id: mail.id,
            ..history_item(app, "Muted replacement")
        });
        assert!(outcome.ignored);
        assert_eq!(svc.snapshot(), before);
    }
}

#[test]
fn app_mute_takes_precedence_over_dnd_bypass_and_preserves_quiet_history() {
    let svc = NotificationService::in_memory(NotificationsConfig::default());
    svc.set_dnd(true);
    let mail = svc.ingest(history_item("Mail", "Quiet"));
    let urgent = IncomingNotification {
        desktop_entry: Some("org.example.Chat.desktop".to_owned()),
        urgency: NotificationUrgency::Critical,
        ..history_item("Messenger", "Critical")
    };
    assert!(svc.ingest(urgent.clone()).shown_toast);
    svc.update_config(NotificationsConfig {
        muted_apps: vec!["org.example.*".to_owned()],
        ..NotificationsConfig::default()
    });

    let dropped = svc.ingest(urgent);
    assert!(dropped.ignored);
    assert!(!dropped.shown_toast);
    assert!(!dropped.should_play_sound);
    let snap = svc.snapshot();
    assert!(snap.active_toasts.is_empty());
    assert_eq!(snap.unread_count, 1);
    assert_eq!(snap.history.len(), 1);
    assert_eq!(snap.history[0].id, mail.id);
    assert!(snap.history[0].silenced);
}

#[test]
fn app_mute_filters_persisted_history_before_counting_unread() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = NotificationService::offline(NotificationsConfig::default(), dir.path());
    let mail = svc.ingest(history_item("Mail", "Keep"));
    svc.mark_all_read();
    let chat = svc.ingest(history_item("Chat", "Hidden while muted"));
    svc.flush_persistence().expect("save history");

    let cfg = NotificationsConfig {
        muted_apps: vec!["chat".to_owned()],
        ..NotificationsConfig::default()
    };
    let reloaded = NotificationService::offline(cfg, dir.path());
    let snap = reloaded.snapshot();
    assert_eq!(snap.unread_count, 0);
    assert_eq!(snap.history.len(), 1);
    assert_eq!(snap.history[0].id, mail.id);
    reloaded.flush_persistence().expect("save while muted");
    let unmuted = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert_eq!(unmuted.snapshot().history.len(), 2);
    assert_eq!(unmuted.snapshot().unread_count, 1);
    assert_eq!(unmuted.snapshot().history[0].id, chat.id);
}

fn download(summary: &str) -> IncomingNotification {
    IncomingNotification {
        body: "file.iso".to_owned(),
        ..history_item("Downloader", summary)
    }
}

fn sync_job(summary: &str, transient: bool) -> IncomingNotification {
    IncomingNotification {
        sync_tag: Some("sync-job".to_owned()),
        transient,
        ..history_item("SyncApp", summary)
    }
}

#[test]
fn replacing_unread_non_transient_with_transient_removes_history_and_marks_dirty() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut store, resolver) = history_store(&dir);
    let now = Instant::now();

    let first = store.ingest(download("Starting download"), &resolver, now);
    assert_eq!(store.snapshot().active_toasts.len(), 1);
    let initial = store.snapshot();
    assert_eq!(initial.history.len(), 1);
    assert_eq!(initial.unread_count, 1);
    assert!(store.has_pending_persistence());

    store.flush_persistence().expect("flush initial history");
    assert!(!store.has_pending_persistence());

    // Replace the unread non-transient notification via `replaces_id` with `transient = true`.
    let replaced = store.ingest(
        IncomingNotification {
            replaces_id: first.id,
            transient: true,
            ..download("Downloading 50%")
        },
        &resolver,
        now + Duration::from_millis(250),
    );
    assert_eq!(replaced.id, first.id);

    let snap = store.snapshot();
    assert_download_progress(&snap, first.id);
    assert!(
        snap.history.is_empty(),
        "stale non-transient history entry must be removed"
    );
    assert_eq!(snap.unread_count, 0);
    assert!(
        store.has_pending_persistence(),
        "removing stale history record must mark history_dirty"
    );

    // Persisting and reloading from disk must not resurrect the stale record.
    store.flush_persistence().expect("flush updated history");
    assert!(!store.has_pending_persistence());
    let reloaded = NotificationStore::new(
        NotificationsConfig::default(),
        NotificationPaths::from_dir(dir.path()),
    );
    assert!(reloaded.snapshot().history.is_empty());
    assert_eq!(reloaded.snapshot().unread_count, 0);

    // Brand-new transient notification must not spuriously mark history_dirty.
    let _ = store.ingest(
        IncomingNotification {
            app_name: "OSD".to_owned(),
            summary: "Brightness 80%".to_owned(),
            expire_timeout: -1,
            transient: true,
            ..IncomingNotification::default()
        },
        &resolver,
        now + Duration::from_millis(500),
    );
    assert!(!store.has_pending_persistence());
}

#[test]
fn replacing_read_non_transient_with_transient_preserves_other_unread_and_persists() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut store, resolver) = history_store(&dir);
    let now = Instant::now();

    let first = store.ingest(sync_job("Sync queued", false), &resolver, now);
    assert!(store.mark_all_read());
    assert_eq!(store.snapshot().unread_count, 0);

    let other = store.ingest(
        history_item("Mail", "Unread message"),
        &resolver,
        now + Duration::from_millis(100),
    );
    assert_eq!(store.snapshot().history.len(), 2);
    assert_eq!(store.snapshot().unread_count, 1);

    store.flush_persistence().expect("flush initial history");
    assert!(!store.has_pending_persistence());

    // Replace the already-read notification via `sync_tag` with `transient = true`.
    let replaced = store.ingest(
        sync_job("Syncing live", true),
        &resolver,
        now + Duration::from_millis(200),
    );
    assert_eq!(replaced.id, first.id);

    let snap = store.snapshot();
    assert_eq!(snap.history.len(), 1);
    assert_eq!(snap.history[0].id, other.id);
    assert_eq!(
        snap.unread_count, 1,
        "removing an already-read entry must not decrement unread_count"
    );
    let dirty = store.has_pending_persistence();
    assert!(
        dirty,
        "removing stale read history entry must mark history_dirty"
    );

    store.flush_persistence().expect("flush updated history");
    let reloaded = NotificationStore::new(
        NotificationsConfig::default(),
        NotificationPaths::from_dir(dir.path()),
    );
    let reloaded_snap = reloaded.snapshot();
    assert_eq!(reloaded_snap.history.len(), 1);
    assert_eq!(reloaded_snap.history[0].id, other.id);
    assert_eq!(reloaded_snap.unread_count, 1);
}

#[test]
fn service_update_config_at_resumes_paused_timers_relative_to_virtual_now() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = NotificationsConfig {
        pause_on_hover: true,
        default_timeout_ms: 5_000,
        ..NotificationsConfig::default()
    };
    let svc = NotificationService::offline(cfg.clone(), dir.path());

    let t0 = Instant::now();
    let outcome = svc.ingest_at(
        IncomingNotification {
            app_name: "Mail".to_owned(),
            summary: "Virtual clock check".to_owned(),
            expire_timeout: 5_000,
            ..IncomingNotification::default()
        },
        t0,
    );
    assert!(outcome.shown_toast);

    svc.pause_timers_at(t0 + Duration::from_secs(2));
    assert!(svc.next_expiry_deadline().is_none());

    let t_resume = t0 + Duration::from_secs(60);
    cfg.pause_on_hover = false;
    svc.update_config_at(cfg, t_resume);

    let deadline = svc
        .next_expiry_deadline()
        .expect("disabling pause_on_hover should resume paused timers");
    assert!(deadline > t_resume);
    assert_eq!(deadline, t_resume + Duration::from_secs(3));
    assert!(svc.expire_due_at(t_resume).is_empty());
    let expired = svc.expire_due_at(t_resume + Duration::from_secs(3));
    assert_eq!(expired, vec![outcome.id]);
}

#[test]
fn load_persisted_strips_annotate_action_and_marks_dirty() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = NotificationsConfig {
        persist_history: true,
        ..NotificationsConfig::default()
    };
    let paths = NotificationPaths::from_dir(dir.path());
    let mut store = NotificationStore::new(cfg.clone(), paths.clone());
    let resolver = NotificationImageResolver::with_roots_and_cache(
        Vec::new(),
        Some(Vec::new()),
        dir.path().join("cache"),
    );
    store.ingest(
        IncomingNotification {
            app_name: "Kylver Capture".to_owned(),
            summary: "Screenshot Saved".to_owned(),
            body: "shot.png".to_owned(),
            actions: vec![
                "default".to_owned(),
                "Open".to_owned(),
                crate::SCREENSHOT_ANNOTATE_ACTION_KEY.to_owned(),
                "Annotate".to_owned(),
            ],
            ..IncomingNotification::default()
        },
        &resolver,
        Instant::now(),
    );
    store.flush_persistence().expect("flush history");

    let mut reloaded = NotificationStore::new(cfg, paths.clone());
    assert!(reloaded.has_pending_persistence());
    let snap = reloaded.snapshot();
    assert_eq!(snap.history.len(), 1);
    let keys: Vec<&str> = snap.history[0]
        .actions
        .iter()
        .map(|a| a.key.as_str())
        .collect();
    assert_eq!(keys, vec!["default"]);

    reloaded
        .flush_persistence()
        .expect("rewrite stripped history");
    let raw = std::fs::read_to_string(paths.history_path.expect("history path")).expect("read");
    assert!(!raw.contains(crate::SCREENSHOT_ANNOTATE_ACTION_KEY));
}
