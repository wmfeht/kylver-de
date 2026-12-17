// SPDX-License-Identifier: MIT

use crate::host::{HostResult, LiveSettingsHost, NotificationsRuntimeStatus};
pub(in crate::host) fn notifications_status(host: &LiveSettingsHost) -> NotificationsRuntimeStatus {
    host.shell_snapshot("notifications-status")
        .unwrap_or_default()
}

pub(in crate::host) fn set_dnd(host: &LiveSettingsHost, enabled: bool) -> HostResult {
    host.shell_action("set-dnd", vec![enabled.to_string()])
}

pub(in crate::host) fn send_test_notification(host: &LiveSettingsHost) -> HostResult {
    host.shell_action("send-test-notification", Vec::new())
}

pub(in crate::host) fn set_stay_awake(host: &LiveSettingsHost, enabled: bool) -> HostResult {
    let _ = host.dispatch_shell_settings("set-stay-awake", vec![enabled.to_string()])?;
    if let Ok(mut guard) = host.cached_stay_awake.lock() {
        *guard = enabled;
    }
    Ok(())
}
