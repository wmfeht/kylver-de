//! Runtime names, configured globs, and ordered mute rules.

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
    svc.ingest(history_item("Chat", "Drop"));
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
    reloaded.flush_persistence().expect("save filtered history");
    let unmuted = NotificationService::offline(NotificationsConfig::default(), dir.path());
    assert_eq!(unmuted.snapshot().history, snap.history);
}
