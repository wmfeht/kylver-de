// SPDX-License-Identifier: MIT

use crate::host::{HostResult, LiveSettingsHost, PowerLockSnapshot, trait_def};
pub(in crate::host) fn load_power_lock(host: &LiveSettingsHost) -> PowerLockSnapshot {
    host.shell_snapshot("power-status")
        .unwrap_or_else(|| PowerLockSnapshot {
            stay_awake: host.cached_stay_awake.lock().map(|g| *g).unwrap_or(false),
            ..PowerLockSnapshot::default()
        })
}

pub(in crate::host) fn power_set_profile(host: &LiveSettingsHost, profile: &str) -> HostResult {
    let trimmed = profile.trim();
    if trimmed.is_empty() {
        return Err("Power profile must not be empty".to_owned());
    }
    host.shell_action("power-set-profile", vec![trimmed.to_owned()])
}

pub(in crate::host) fn power_set_charge_limit(
    host: &LiveSettingsHost,
    enabled: bool,
    pct: u8,
) -> HostResult {
    let clamped = trait_def::charge_limit(pct);
    host.shell_action(
        "power-set-charge-limit",
        vec![enabled.to_string(), clamped.to_string()],
    )
}

pub(in crate::host) fn power_set_stay_awake(host: &LiveSettingsHost, enabled: bool) -> HostResult {
    let _ = host.dispatch_shell_settings("power-set-stay-awake", vec![enabled.to_string()])?;
    if let Ok(mut guard) = host.cached_stay_awake.lock() {
        *guard = enabled;
    }
    Ok(())
}
