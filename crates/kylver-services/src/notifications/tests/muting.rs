// SPDX-License-Identifier: MIT

use super::*;

fn assert_only_unread_toast(snap: &NotificationSnapshot, id: u32) {
    assert_eq!(snap.unread_count, 1);
    assert_eq!(snap.history.len(), 1);
    assert_eq!(snap.history[0].id, id);
    let [toast] = snap.active_toasts.as_slice() else {
        panic!("expected one toast");
    };
    assert_eq!(toast.id(), id);
}

#[test]
fn runtime_mute_strips_one_suffix_and_round_trips_the_displayed_key() {
    let svc = NotificationService::in_memory(NotificationsConfig::default());
    let mail = svc.ingest(history_item("Mail", "Keep"));
    let name = "Mail.desktop.desktop";
    svc.ingest(history_item(name, "Drop"));
    assert!(svc.set_app_muted(name, true));
    assert_only_unread_toast(&svc.snapshot(), mail.id);
    assert!(svc.ingest(history_item(name, "Blocked")).ignored);
    assert!(!svc.set_app_muted("Mail.desktop", false));

    let keys = svc.snapshot().muted_apps;
    assert_eq!(keys.len(), 1);
    assert!(svc.set_app_muted(&keys[0], false));
    assert!(svc.snapshot().muted_apps.is_empty());
    assert!(svc.ingest(history_item(name, "Allowed")).shown_toast);
}

#[test]
fn runtime_and_configured_mutes_keep_distinct_desktop_stems() {
    let svc = NotificationService::in_memory(NotificationsConfig::default());
    assert!(svc.set_app_muted("Mail.desktop.desktop", true));
    svc.update_config(NotificationsConfig {
        muted_apps: vec!["Mail.desktop".to_owned()],
        ..NotificationsConfig::default()
    });
    assert_eq!(svc.snapshot().muted_apps.len(), 2);
    assert!(svc.set_app_muted("Mail", false));
    assert!(svc.ingest(history_item("Mail", "Allowed")).shown_toast);
    let blocked = svc.ingest(history_item("Mail.desktop.desktop", "Blocked"));
    assert!(blocked.ignored);
}

#[test]
fn clear_and_mark_all_read_preserve_hidden_muted_history() {
    let svc = NotificationService::in_memory(NotificationsConfig::default());
    let hidden = svc.ingest(history_item("Element", "Hidden"));
    assert!(svc.set_app_muted("Element", true));
    let visible = svc.ingest(history_item("GitHub", "Visible"));
    assert_eq!(svc.snapshot().unread_count, 1);
    assert_eq!(svc.snapshot().history.len(), 1);
    assert_eq!(svc.snapshot().history[0].id, visible.id);

    svc.mark_all_read();
    assert_eq!(svc.snapshot().unread_count, 0);
    svc.clear_history();
    assert!(svc.snapshot().history.is_empty());

    assert!(svc.set_app_muted("Element", false));
    let restored = svc.snapshot();
    assert_eq!(restored.unread_count, 1);
    assert_eq!(restored.history.len(), 1);
    assert_eq!(restored.history[0].id, hidden.id);
    assert!(!restored.history[0].read);
}

#[test]
fn restoring_a_shorter_history_keeps_muted_records_within_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = NotificationService::offline(NotificationsConfig::default(), dir.path());
    svc.ingest(history_item("Chat", "Old muted record"));
    for i in 0..MIN_NOTIFICATION_HISTORY_LIMIT {
        svc.ingest(history_item("Mail", &format!("Keep {i}")));
    }
    svc.flush_persistence().expect("save full history");

    let cfg = NotificationsConfig {
        history_limit: MIN_NOTIFICATION_HISTORY_LIMIT,
        muted_apps: vec!["Chat".to_owned()],
        ..NotificationsConfig::default()
    };
    let limited = NotificationService::offline(cfg, dir.path());
    assert_eq!(
        limited.snapshot().history.len(),
        MIN_NOTIFICATION_HISTORY_LIMIT
    );
    limited
        .flush_persistence()
        .expect("persist truncated history");

    let restored = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert_eq!(
        restored.snapshot().unread_count,
        MIN_NOTIFICATION_HISTORY_LIMIT
    );
    assert_eq!(restored.snapshot().history, limited.snapshot().history);
}

#[test]
fn runtime_mute_treats_wildcards_as_literal_app_names() {
    let svc = NotificationService::in_memory(NotificationsConfig::default());
    let mail = svc.ingest(history_item("Mail", "Keep"));
    for name in ["*", "Ma?l"] {
        svc.ingest(history_item(name, "Drop"));
        assert!(svc.set_app_muted(name, true));
        assert!(svc.ingest(history_item(name, "Blocked")).ignored);
        let desktop = IncomingNotification {
            desktop_entry: Some(format!("{name}.desktop")),
            ..history_item("Other", "Blocked by desktop entry")
        };
        assert!(svc.ingest(desktop).ignored);
        assert_only_unread_toast(&svc.snapshot(), mail.id);
    }
    assert!(
        svc.ingest(history_item("Mail", "Still allowed"))
            .shown_toast
    );
    svc.update_config(NotificationsConfig {
        muted_apps: vec!["Ma?l".to_owned()],
        ..NotificationsConfig::default()
    });
    assert!(svc.snapshot().history.is_empty());
    assert!(svc.ingest(history_item("Mail", "Configured glob")).ignored);
}

fn ordered_mutes() -> NotificationsConfig {
    NotificationsConfig {
        rules: vec![
            NotificationRule {
                summary_contains: Some("Keep".to_owned()),
                urgency: Some(NotificationUrgency::Normal),
                urgency_override: Some(NotificationUrgency::Low),
                ..NotificationRule::default()
            },
            NotificationRule {
                app_name: Some("Cha*".to_owned()),
                mute: true,
                ..NotificationRule::default()
            },
        ],
        ..NotificationsConfig::default()
    }
}

#[test]
fn ordered_mute_rules_prune_live_and_saved_notifications_on_config_change() {
    let svc = NotificationService::in_memory(NotificationsConfig::default());
    let keep = svc.ingest(history_item("Chat", "Keep"));
    svc.ingest(history_item("Chat", "Drop"));
    svc.update_config(ordered_mutes());
    assert_only_unread_toast(&svc.snapshot(), keep.id);
}

#[test]
fn ordered_mute_rules_filter_restored_history_using_original_urgency() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = ordered_mutes();
    cfg.rules.pop();
    let svc = NotificationService::offline(cfg, dir.path());
    svc.set_dnd(true);
    let keep = svc.ingest(history_item("Chat", "Keep"));
    let hidden = svc.ingest(history_item("Chat", "Hidden"));
    svc.flush_persistence().expect("save history");

    let reloaded = NotificationService::offline(ordered_mutes(), dir.path());
    let snap = reloaded.snapshot();
    assert_eq!(snap.unread_count, 1);
    let [record] = snap.history.as_slice() else {
        panic!("expected only the first rule's match");
    };
    assert_eq!(record.id, keep.id);
    assert!(record.silenced);
    assert_eq!(record.urgency, NotificationUrgency::Low);
    reloaded.flush_persistence().expect("save while muted");
    let unmuted = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert_eq!(unmuted.snapshot().history.len(), 2);
    assert_eq!(unmuted.snapshot().history[0].id, hidden.id);
    assert_eq!(unmuted.snapshot().history[1].id, keep.id);
}

#[test]
fn runtime_muted_apps_persist_across_restart_and_reconcile_with_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert!(svc.set_app_muted("Slack", true));
    assert!(svc.set_app_muted("Mail*", true));
    drop(svc);

    let reloaded = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert_eq!(
        reloaded.snapshot().muted_apps,
        vec!["Mail*".to_owned(), "Slack".to_owned()]
    );
    assert!(reloaded.ingest(history_item("Slack", "Blocked")).ignored);
    assert!(reloaded.ingest(history_item("Mail*", "Blocked")).ignored);
    assert!(
        reloaded
            .ingest(history_item("Mail2", "Allowed"))
            .shown_toast
    );

    assert!(reloaded.set_app_muted("Mail*", false));
    drop(reloaded);

    let after_unmute = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert_eq!(after_unmute.snapshot().muted_apps, vec!["Slack".to_owned()]);
    assert!(
        after_unmute
            .ingest(history_item("Mail*", "Allowed"))
            .shown_toast
    );

    after_unmute.update_config(NotificationsConfig {
        muted_apps: vec!["Slack".to_owned()],
        ..NotificationsConfig::default()
    });
    after_unmute.flush_persistence().expect("flush reconciled");
    let state_json = std::fs::read_to_string(dir.path().join("notifications-state.json"))
        .expect("read notifications-state.json");
    assert!(
        !state_json.contains("Slack"),
        "expected config-owned Slack to be cleared from runtime state:\n{state_json}"
    );
}

#[test]
fn corrupt_notifications_state_json_is_preserved_on_load() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_path = dir.path().join("notifications-state.json");
    let corrupt = "{not valid json";
    std::fs::write(&state_path, corrupt).expect("write corrupt state");

    let svc = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert!(!svc.is_dnd());
    assert!(svc.snapshot().muted_apps.is_empty());
    svc.flush_persistence().expect("flush no-op");
    assert_eq!(std::fs::read_to_string(&state_path).expect("read"), corrupt);
}

#[test]
fn config_owned_app_mute_is_not_duplicated_in_runtime_state_and_reconcile_flushes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_path = dir.path().join("notifications-state.json");
    let cfg = NotificationsConfig {
        muted_apps: vec!["Slack".to_owned()],
        ..NotificationsConfig::default()
    };
    let svc = NotificationService::offline(cfg.clone(), dir.path());
    assert!(!svc.set_app_muted("slack.desktop", true));
    assert!(!state_path.exists());

    assert!(svc.set_app_muted("Mail", true));
    let before = std::fs::read_to_string(&state_path).expect("read state before reconcile");
    assert!(before.contains("Mail"), "{before}");

    // Migrating Mail into config.muted_apps must immediately flush removal from state file.
    svc.update_config(NotificationsConfig {
        muted_apps: vec!["Slack".to_owned(), "Mail".to_owned()],
        ..cfg
    });
    let after = std::fs::read_to_string(&state_path).expect("read state after reconcile");
    assert!(!after.contains("Mail"), "{after}");
    assert!(!after.contains("Slack"), "{after}");
}
