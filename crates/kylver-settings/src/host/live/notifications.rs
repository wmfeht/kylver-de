// SPDX-License-Identifier: MIT

use kylver_services::SuppressionReason;
use serde_json::Value;

use crate::host::{
    HostResult, LiveSettingsHost, NotificationsRuntimeStatus, TestNotificationOutcome,
};

pub(in crate::host) fn notifications_status(host: &LiveSettingsHost) -> NotificationsRuntimeStatus {
    host.shell_snapshot("notifications-status")
        .unwrap_or_default()
}

pub(in crate::host) fn set_dnd(host: &LiveSettingsHost, enabled: bool) -> HostResult {
    host.shell_action("set-dnd", vec![enabled.to_string()])
}

pub(in crate::host) fn send_test_notification(
    host: &LiveSettingsHost,
) -> Result<TestNotificationOutcome, String> {
    let data = host
        .dispatch_shell_settings("send-test-notification", Vec::new())
        .map_err(|err| format!("Notification service unavailable: {err}"))?;
    Ok(parse_test_notification_response(data.as_ref()))
}

pub(in crate::host) fn parse_test_notification_response(
    data: Option<&Value>,
) -> TestNotificationOutcome {
    let Some(obj) = data.and_then(Value::as_object) else {
        return TestNotificationOutcome::SubmittedUnknownVisibility { id: None };
    };
    let id = obj
        .get("id")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let reason = obj
        .get("suppression")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<SuppressionReason>(v.clone()).ok());
    let ignored = obj.get("ignored").and_then(Value::as_bool);
    let shown_toast = obj.get("shown_toast").and_then(Value::as_bool);

    match (ignored, shown_toast) {
        (Some(true), _) | (_, Some(false)) => TestNotificationOutcome::Suppressed { id, reason },
        (Some(false), Some(true)) | (None, Some(true)) => TestNotificationOutcome::Queued { id },
        _ => TestNotificationOutcome::SubmittedUnknownVisibility { id },
    }
}

pub(in crate::host) fn set_stay_awake(host: &LiveSettingsHost, enabled: bool) -> HostResult {
    let _ = host.dispatch_shell_settings("set-stay-awake", vec![enabled.to_string()])?;
    if let Ok(mut guard) = host.cached_stay_awake.lock() {
        *guard = enabled;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::KylverSettingsHost;
    use kylver_services::ServicePaths;
    use serde_json::json;

    #[test]
    fn parse_response_distinguishes_queued_suppressed_and_unknown() {
        assert_eq!(
            parse_test_notification_response(None),
            TestNotificationOutcome::SubmittedUnknownVisibility { id: None }
        );
        assert_eq!(
            parse_test_notification_response(Some(&json!({ "id": 7 }))),
            TestNotificationOutcome::SubmittedUnknownVisibility { id: Some(7) }
        );
        assert_eq!(
            parse_test_notification_response(Some(&json!({
                "id": 9,
                "ignored": false,
                "shown_toast": true,
                "suppression": null,
            }))),
            TestNotificationOutcome::Queued { id: Some(9) }
        );
        for (wire, expected) in [
            ("do_not_disturb", Some(SuppressionReason::DoNotDisturb)),
            ("fullscreen_quiet", Some(SuppressionReason::FullscreenQuiet)),
            ("app_muted", Some(SuppressionReason::AppMuted)),
            ("rule_muted", Some(SuppressionReason::RuleMuted)),
            ("rule_ignored", Some(SuppressionReason::RuleIgnored)),
            ("future_reason", None),
        ] {
            assert_eq!(
                parse_test_notification_response(Some(&json!({
                    "id": 11,
                    "ignored": false,
                    "shown_toast": false,
                    "suppression": wire,
                }))),
                TestNotificationOutcome::Suppressed {
                    id: Some(11),
                    reason: expected,
                }
            );
        }
        assert_eq!(
            parse_test_notification_response(Some(&json!({
                "id": 12,
                "ignored": true,
                "suppression": "rule_ignored",
            }))),
            TestNotificationOutcome::Suppressed {
                id: Some(12),
                reason: Some(SuppressionReason::RuleIgnored),
            }
        );
    }

    #[test]
    fn live_host_reports_unavailable_service_on_ipc_failure() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let host = LiveSettingsHost::with_service_paths(
            ServicePaths::in_dir(tmp.path()),
            None,
            tmp.path().join("missing.sock"),
            None,
        );
        let err = host
            .send_test_notification()
            .expect_err("missing socket must return unavailable error");
        assert!(
            err.starts_with("Notification service unavailable:"),
            "{err}"
        );
    }
}
