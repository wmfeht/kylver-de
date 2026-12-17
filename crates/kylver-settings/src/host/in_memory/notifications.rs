// SPDX-License-Identifier: MIT

use crate::host::{
    HostResult, InMemorySettingsHost, KylverSettingsHost, NotificationsRuntimeStatus,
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

pub(in crate::host) fn send_test_notification(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.test_notifications_sent = g.test_notifications_sent.saturating_add(1);
    Ok(())
}

pub(in crate::host) fn set_stay_awake(host: &InMemorySettingsHost, enabled: bool) -> HostResult {
    host.power_set_stay_awake(enabled)
}
