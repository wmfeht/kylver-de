// SPDX-License-Identifier: MIT

use crate::host::{HostResult, InMemorySettingsHost, PowerLockSnapshot, trait_def};
pub(in crate::host) fn load_power_lock(host: &InMemorySettingsHost) -> PowerLockSnapshot {
    let g = host.lock();
    let mut snap = g.power_lock.clone();
    snap.stay_awake = g.stay_awake;
    snap
}

pub(in crate::host) fn power_set_profile(host: &InMemorySettingsHost, profile: &str) -> HostResult {
    let trimmed = profile.trim();
    let mut g = host.lock();
    if !g
        .power_lock
        .power
        .power_profiles
        .profiles
        .iter()
        .any(|p| p == trimmed)
    {
        return Err(format!("Unknown power profile `{trimmed}`"));
    }
    g.power_lock.power.power_profiles.active_profile = trimmed.to_owned();
    Ok(())
}

pub(in crate::host) fn power_set_charge_limit(
    host: &InMemorySettingsHost,
    enabled: bool,
    pct: u8,
) -> HostResult {
    let clamped = trait_def::charge_limit(pct);
    let mut g = host.lock();
    if !g.power_lock.charge_limit_supported {
        return Err("Battery charge limit is not supported".to_owned());
    }
    g.power_lock.charge_limit_enabled = enabled;
    g.power_lock.charge_limit_pct = clamped;
    let mut cl = g.power_lock.power.charge_limit.clone();
    cl.enabled = enabled;
    cl.percent = clamped;
    cl.top_up_active = false;
    g.power_lock.power.set_charge_limit_snapshot(cl);
    Ok(())
}

pub(in crate::host) fn power_set_stay_awake(
    host: &InMemorySettingsHost,
    enabled: bool,
) -> HostResult {
    let mut g = host.lock();
    g.stay_awake = enabled;
    g.power_lock.stay_awake = enabled;
    if let Some(mon) = &mut g.power_lock.idle_monitor {
        mon.stay_awake = enabled;
    }
    Ok(())
}
