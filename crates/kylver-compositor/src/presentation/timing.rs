// SPDX-License-Identifier: MIT

use smithay::{
    backend::drm::{DrmEventMetadata, DrmEventTime as DrmTime},
    reexports::drm::{Device as BasicDrmDevice, DriverCapability},
    utils::{Clock, Monotonic},
    wayland::presentation::Refresh,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CLOCK_REALTIME_ID: u32 = 0;

pub const CLOCK_MONOTONIC_ID: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastVBlankSample {
    pub timestamp: Duration,
    pub sequence: u64,
}

#[must_use]
pub fn probe_drm_presentation_clock_id(drm: &impl BasicDrmDevice) -> u32 {
    match drm.get_driver_capability(DriverCapability::MonotonicTimestamp) {
        Ok(1) => CLOCK_MONOTONIC_ID,
        _ => CLOCK_REALTIME_ID,
    }
}

#[must_use]
pub fn current_clock_duration(clk_id: u32) -> Duration {
    if clk_id == CLOCK_REALTIME_ID {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
    } else {
        Duration::from(Clock::<Monotonic>::new().now())
    }
}

#[must_use]
pub fn drm_event_metadata_to_timestamp(
    meta: Option<DrmEventMetadata>,
    clk_id: u32,
) -> (Duration, u64, bool) {
    match meta {
        Some(m) => match (m.time, clk_id) {
            (DrmTime::Monotonic(dur), CLOCK_MONOTONIC_ID) => (dur, u64::from(m.sequence), true),
            (DrmTime::Realtime(sys), CLOCK_REALTIME_ID) => (
                sys.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO),
                u64::from(m.sequence),
                true,
            ),
            _ => (current_clock_duration(clk_id), 0, false),
        },
        None => (current_clock_duration(clk_id), 0, false),
    }
}

#[must_use]
pub fn mode_frame_interval(refresh_mhz: u32) -> Duration {
    if refresh_mhz == 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos(1_000_000_000_000_u64 / u64::from(refresh_mhz))
}

#[must_use]
pub fn compute_presentation_refresh(frame_interval: Duration, vrr_enabled: bool) -> Refresh {
    if frame_interval.is_zero() {
        Refresh::Unknown
    } else if vrr_enabled {
        Refresh::variable(frame_interval)
    } else {
        Refresh::fixed(frame_interval)
    }
}
