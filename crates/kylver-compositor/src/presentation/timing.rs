// SPDX-License-Identifier: MIT

use smithay::{
    backend::drm::{DrmEventMetadata, DrmEventTime as DrmTime},
    reexports::drm::{Device as BasicDrmDevice, DriverCapability},
    utils::{Clock, Monotonic},
    wayland::presentation::Refresh,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// POSIX `CLOCK_REALTIME` identifier (`0`), used as fallback for legacy DRM drivers lacking
/// `DRM_CAP_TIMESTAMP_MONOTONIC`.
pub const CLOCK_REALTIME_ID: u32 = 0;

/// POSIX `CLOCK_MONOTONIC` identifier (`1`), default presentation clock for DRM, nested, and
/// headless backends.
pub const CLOCK_MONOTONIC_ID: u32 = 1;

/// Latest hardware VBlank timing sample recorded for a display output.
///
/// Retained on each DRM output slot and mirrored on [`crate::state::KylverState`] so screen-capture protocols
/// (such as `ext_image_copy_capture_frame_v1::presentation_time`) can query accurate presentation
/// timestamps without extra kernel ioctls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastVBlankSample {
    /// Presentation timestamp on the active `wp_presentation` clock.
    pub timestamp: Duration,
    /// Hardware MSC / VBlank sequence counter (`0` when unavailable).
    pub sequence: u64,
}

/// Probes `drm` for `DRM_CAP_TIMESTAMP_MONOTONIC` and returns [`CLOCK_MONOTONIC_ID`] (`1`) when
/// the driver reports `1` (matching Smithay's `DrmDevice::new` clock selection), falling back to
/// [`CLOCK_REALTIME_ID`] (`0`) otherwise.
#[must_use]
pub fn probe_drm_presentation_clock_id(drm: &impl BasicDrmDevice) -> u32 {
    match drm.get_driver_capability(DriverCapability::MonotonicTimestamp) {
        Ok(1) => CLOCK_MONOTONIC_ID,
        _ => CLOCK_REALTIME_ID,
    }
}

/// Samples the current time on `clk_id` ([`CLOCK_MONOTONIC_ID`] or [`CLOCK_REALTIME_ID`]).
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

/// Converts optional Smithay DRM VBlank [`DrmEventMetadata`] into a
/// `(timestamp, sequence, has_hw_metadata)` tuple strictly matching `clk_id`.
///
/// Only timestamps whose clock domain matches `clk_id` (`DrmTime::Monotonic` with
/// [`CLOCK_MONOTONIC_ID`], or `DrmTime::Realtime` with [`CLOCK_REALTIME_ID`]) are reported with
/// `has_hw_metadata = true`. When `meta` is `None` or its clock domain differs from `clk_id`,
/// falls back to `(current_clock_duration(clk_id), 0, false)`.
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

/// Computes the exact nominal frame interval for a display refresh rate in millihertz (e.g.
/// `60_000` -> `16_666_666 ns`, `144_000` -> `6_944_444 ns`).
#[must_use]
pub fn mode_frame_interval(refresh_mhz: u32) -> Duration {
    if refresh_mhz == 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos(1_000_000_000_000_u64 / u64::from(refresh_mhz))
}

/// Builds a `wp_presentation_feedback` [`Refresh`] descriptor from `frame_interval` and whether
/// variable refresh rate (VRR) is currently active on the CRTC.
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
