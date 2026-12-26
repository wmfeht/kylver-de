// SPDX-License-Identifier: MIT

use kylver_services::{
    IncomingNotification, NotificationUrgency, ServiceHub, stash_resume_retry_action_key,
    stash_resume_sync_tag,
};
use serde_json::{Value, json};

pub(super) fn dispatch_notifications(
    hub: &ServiceHub,
    action: &str,
    args: &[String],
) -> Result<Value, String> {
    match action {
        "toggle-dnd" | "toggle_dnd" => {
            let dnd = hub.notifications().toggle_dnd();
            hub.sync_service_snapshots();
            Ok(json!({ "dnd": dnd }))
        }
        "dismiss-latest" | "dismiss_latest" => {
            let dismissed_id = hub.notifications().dismiss_newest();
            hub.sync_service_snapshots();
            Ok(json!({
                "dismissed": dismissed_id.is_some(),
                "id": dismissed_id,
            }))
        }
        "dismiss-all" | "dismiss_all" => {
            let ids = hub.notifications().dismiss_all();
            hub.sync_service_snapshots();
            Ok(json!({
                "dismissed_count": ids.len(),
                "ids": ids,
            }))
        }
        "notify" => dispatch_notification_error(hub, args),
        "stash-resume-failed" => dispatch_stash_resume_failed(hub, args),
        "stash-resume-cleared" => dispatch_stash_resume_cleared(hub, args),
        other => Err(format!(
            "unsupported notifications hardware action `{other}`"
        )),
    }
}

fn dispatch_notification_error(hub: &ServiceHub, args: &[String]) -> Result<Value, String> {
    let summary = args
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "notifications.notify requires a non-empty summary".to_owned())?;
    let body = args.get(1).map(|s| s.trim()).unwrap_or_default();
    let stored = hub.notifications().ingest(IncomingNotification {
        app_name: "Kylver".to_owned(),
        app_icon: "dialog-error-symbolic".to_owned(),
        summary: summary.to_owned(),
        body: body.to_owned(),
        urgency: NotificationUrgency::Critical,
        expire_timeout: 8000,
        transient: true,
        category: Some("system.error".to_owned()),
        ..IncomingNotification::default()
    });
    hub.sync_service_snapshots();
    Ok(json!({ "id": stored.id }))
}

fn parse_window_id_arg(args: &[String]) -> Result<u64, String> {
    let text = args
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing positive window id".to_owned())?;
    text.parse::<u64>()
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(|| format!("invalid positive window id `{text}`"))
}

fn dispatch_stash_resume_failed(hub: &ServiceHub, args: &[String]) -> Result<Value, String> {
    let window_id = parse_window_id_arg(args)?;
    let app_label = args
        .get(1)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("window");
    let body = args
        .get(2)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("The window is still frozen. Retry to resume it.");
    let stored = hub.notifications().ingest(IncomingNotification {
        app_name: "Kylver".to_owned(),
        app_icon: "dialog-error-symbolic".to_owned(),
        summary: format!("Couldn’t resume {app_label}"),
        body: body.to_owned(),
        actions: vec![stash_resume_retry_action_key(window_id), "Retry".to_owned()],
        urgency: NotificationUrgency::Critical,
        expire_timeout: 0,
        transient: true,
        category: Some("system.error".to_owned()),
        sync_tag: Some(stash_resume_sync_tag(window_id)),
        ..IncomingNotification::default()
    });
    hub.sync_service_snapshots();
    Ok(json!({ "id": stored.id, "window_id": window_id }))
}

fn dispatch_stash_resume_cleared(hub: &ServiceHub, args: &[String]) -> Result<Value, String> {
    let window_id = parse_window_id_arg(args)?;
    let ids = hub
        .notifications()
        .dismiss_by_sync_tag(&stash_resume_sync_tag(window_id));
    hub.sync_service_snapshots();
    Ok(json!({
        "dismissed_count": ids.len(),
        "ids": ids,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stash_resume_notifications_show_retry_and_clear_by_sync_tag() {
        let hub = ServiceHub::offline();
        let args = vec![
            "42".to_owned(),
            "firefox".to_owned(),
            "D-Bus ThawUnit failed".to_owned(),
        ];
        let first =
            dispatch_notifications(&hub, "stash-resume-failed", &args).expect("resume failed");
        assert_eq!(first["window_id"], json!(42));

        let toasts = hub.notifications().snapshot().active_toasts;
        assert_eq!(toasts.len(), 1);
        let toast = &toasts[0];
        assert_eq!(
            (
                toast.record.summary.as_str(),
                toast.record.body_plain.as_str(),
                toast.record.urgency,
                toast.timeout_ms,
            ),
            (
                "Couldn’t resume firefox",
                "D-Bus ThawUnit failed",
                NotificationUrgency::Critical,
                None,
            )
        );
        let actions: Vec<(&str, &str)> = toast
            .record
            .actions
            .iter()
            .map(|a| (a.key.as_str(), a.label.as_str()))
            .collect();
        let expected_key = stash_resume_retry_action_key(42);
        assert_eq!(actions, vec![(expected_key.as_str(), "Retry")]);

        // Re-sending for the same window replaces in place via sync_tag.
        let _ = dispatch_notifications(&hub, "stash-resume-failed", &args).expect("replace failed");
        assert_eq!(hub.notifications().snapshot().active_toasts.len(), 1);

        let cleared = dispatch_notifications(&hub, "stash-resume-cleared", &["42".to_owned()])
            .expect("resume cleared");
        assert_eq!(cleared["dismissed_count"], json!(1));
        assert!(hub.notifications().snapshot().active_toasts.is_empty());
    }
}
