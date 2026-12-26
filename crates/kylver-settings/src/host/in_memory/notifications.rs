// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use kylver_services::NotificationUrgency;
use kylver_services::notifications::{
    RuleMatchContext, TEST_NOTIFICATION_APP_NAME, TEST_NOTIFICATION_DESKTOP_ENTRY,
    TEST_NOTIFICATION_SUMMARY, evaluate_rules,
};

use crate::host::{
    HostResult, InMemorySettingsHost, KylverSettingsHost, NotificationsRuntimeStatus,
    TestNotificationOutcome,
};

pub(in crate::host) fn notifications_status(
    host: &InMemorySettingsHost,
) -> NotificationsRuntimeStatus {
    host.lock().notifications_status.clone()
}

pub(in crate::host) fn set_dnd(host: &InMemorySettingsHost, enabled: bool) -> HostResult {
    let mut g = host.lock();
    g.notifications_status.dnd = enabled;
    Ok(())
}

pub(in crate::host) fn send_test_notification(
    host: &InMemorySettingsHost,
) -> Result<TestNotificationOutcome, String> {
    let mut g = host.lock();
    g.test_notifications_sent = g.test_notifications_sent.saturating_add(1);
    if let Some(override_result) = g.test_notification_override.clone() {
        return override_result;
    }
    let id = g.test_notifications_sent;
    let ctx = RuleMatchContext {
        app_name: TEST_NOTIFICATION_APP_NAME,
        desktop_entry: Some(TEST_NOTIFICATION_DESKTOP_ENTRY),
        category: None,
        urgency: NotificationUrgency::Normal,
        summary: TEST_NOTIFICATION_SUMMARY,
    };
    let decision = evaluate_rules(
        &g.shell_config.notifications,
        g.notifications_status.dnd,
        g.notifications_status.fullscreen_quiet_active,
        &BTreeSet::new(),
        &ctx,
    );
    if decision.show_toast {
        Ok(TestNotificationOutcome::Queued { id: Some(id) })
    } else {
        Ok(TestNotificationOutcome::Suppressed {
            id: Some(id),
            reason: decision.suppression,
        })
    }
}

pub(in crate::host) fn set_stay_awake(host: &InMemorySettingsHost, enabled: bool) -> HostResult {
    host.power_set_stay_awake(enabled)
}
