// SPDX-License-Identifier: MIT

use kylver_services::{MediaSnapshot, PlaybackStatus, PowerSnapshot, SystemCpuSample};
use serde_json::{Value, json};

use super::grants::GrantDecision;

pub const SERVICE_SCOPE_SYSTEM_CPU: &str = "system.cpu";
pub const SERVICE_SCOPE_POWER_BATTERY: &str = "power.battery";
pub const SERVICE_SCOPE_MEDIA_NOW_PLAYING: &str = "media.now_playing";

#[derive(Debug, Clone, PartialEq)]
pub enum ServiceProjection {
    Available {
        scope: &'static str,
        sample_ms: u64,
        value: Value,
    },
    Stale {
        scope: &'static str,
        sample_ms: u64,
        value: Value,
    },
    Denied {
        scope: &'static str,
    },
    Unavailable {
        scope: &'static str,
    },
}

#[derive(Debug, Clone, Default)]
pub struct ServiceSources<'a> {
    pub system_cpu: Option<SystemCpuSample>,
    pub power: Option<&'a PowerSnapshot>,
    pub media: Option<&'a MediaSnapshot>,
    pub sample_ms: u64,
    pub stale: bool,
}

#[must_use]
pub const fn service_grants_playback_control(_scope: &str) -> bool {
    false
}

#[must_use]
pub fn project_system_cpu(
    sample: SystemCpuSample,
    decision: GrantDecision,
    stale: bool,
) -> ServiceProjection {
    if decision != GrantDecision::Granted {
        return ServiceProjection::Denied {
            scope: SERVICE_SCOPE_SYSTEM_CPU,
        };
    }
    match sample {
        SystemCpuSample::Available { sample_ms, percent } if percent.is_finite() => {
            let value = json!({ "percent": percent.clamp(0.0, 100.0) });
            wrap_freshness(SERVICE_SCOPE_SYSTEM_CPU, sample_ms, value, stale)
        }
        _ => ServiceProjection::Unavailable {
            scope: SERVICE_SCOPE_SYSTEM_CPU,
        },
    }
}

#[must_use]
pub fn project_power_battery(
    snapshot: &PowerSnapshot,
    sample_ms: u64,
    decision: GrantDecision,
    stale: bool,
) -> ServiceProjection {
    if decision != GrantDecision::Granted {
        return ServiceProjection::Denied {
            scope: SERVICE_SCOPE_POWER_BATTERY,
        };
    }
    if !is_battery_available(snapshot) {
        return ServiceProjection::Unavailable {
            scope: SERVICE_SCOPE_POWER_BATTERY,
        };
    }
    let value = json!({
        "present": true,
        "percentage": snapshot.battery.percentage.clamp(0.0, 100.0),
        "state": snapshot.battery.state,
        "on_battery": snapshot.on_battery,
        "time_to_empty": snapshot.battery.time_to_empty,
        "time_to_full": snapshot.battery.time_to_full,
    });
    wrap_freshness(SERVICE_SCOPE_POWER_BATTERY, sample_ms, value, stale)
}

#[must_use]
pub fn project_media_now_playing(
    snapshot: &MediaSnapshot,
    sample_ms: u64,
    decision: GrantDecision,
    stale: bool,
) -> ServiceProjection {
    if decision != GrantDecision::Granted {
        return ServiceProjection::Denied {
            scope: SERVICE_SCOPE_MEDIA_NOW_PLAYING,
        };
    }
    if !snapshot.available {
        return ServiceProjection::Unavailable {
            scope: SERVICE_SCOPE_MEDIA_NOW_PLAYING,
        };
    }
    let value = match &snapshot.active {
        Some(player) => json!({
            "active": true,
            "playback_status": playback_status_str(player.playback_status),
            "title": player.title,
            "artist": player.artist,
            "album": player.album,
            "length_us": player.length_us,
            "position_us": player.position_us,
        }),
        None => json!({
            "active": false,
            "playback_status": "stopped",
        }),
    };
    wrap_freshness(SERVICE_SCOPE_MEDIA_NOW_PLAYING, sample_ms, value, stale)
}

#[must_use]
pub fn project_service(
    scope: &str,
    sources: &ServiceSources<'_>,
    decision: GrantDecision,
) -> ServiceProjection {
    match scope {
        SERVICE_SCOPE_SYSTEM_CPU => project_system_cpu(
            sources.system_cpu.unwrap_or(SystemCpuSample::Unavailable),
            decision,
            sources.stale,
        ),
        SERVICE_SCOPE_POWER_BATTERY => match sources.power {
            Some(power) => project_power_battery(power, sources.sample_ms, decision, sources.stale),
            None if decision != GrantDecision::Granted => ServiceProjection::Denied {
                scope: SERVICE_SCOPE_POWER_BATTERY,
            },
            None => ServiceProjection::Unavailable {
                scope: SERVICE_SCOPE_POWER_BATTERY,
            },
        },
        SERVICE_SCOPE_MEDIA_NOW_PLAYING => match sources.media {
            Some(media) => {
                project_media_now_playing(media, sources.sample_ms, decision, sources.stale)
            }
            None if decision != GrantDecision::Granted => ServiceProjection::Denied {
                scope: SERVICE_SCOPE_MEDIA_NOW_PLAYING,
            },
            None => ServiceProjection::Unavailable {
                scope: SERVICE_SCOPE_MEDIA_NOW_PLAYING,
            },
        },
        _ => ServiceProjection::Denied { scope: "unknown" },
    }
}

fn is_battery_available(snapshot: &PowerSnapshot) -> bool {
    snapshot.available && snapshot.battery.is_present && snapshot.battery.percentage.is_finite()
}

fn wrap_freshness(
    scope: &'static str,
    sample_ms: u64,
    value: Value,
    stale: bool,
) -> ServiceProjection {
    if stale {
        ServiceProjection::Stale {
            scope,
            sample_ms,
            value,
        }
    } else {
        ServiceProjection::Available {
            scope,
            sample_ms,
            value,
        }
    }
}

const fn playback_status_str(status: PlaybackStatus) -> &'static str {
    match status {
        PlaybackStatus::Playing => "playing",
        PlaybackStatus::Paused => "paused",
        PlaybackStatus::Stopped => "stopped",
    }
}
