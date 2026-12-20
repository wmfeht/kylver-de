// SPDX-License-Identifier: MIT

//! DRM/KMS HDR subsystem: static metadata packing (`metadata`), connector/CRTC/plane atomic
//! helpers and [`DrmHdrController`] (`props`), synchronous multi-head validator (`validator`),
//! and unified modeset / steady-state atomic commit helpers (`commit`).
//!
//! This module is 100% safe Rust (zero `unsafe`).

pub(super) mod commit;
pub(super) mod metadata;
pub(super) mod props;
pub(super) mod validator;

use std::time::Duration;

#[cfg(test)]
pub(super) use metadata::CIE_XY_MAX_ENCODED;
pub(super) use metadata::{
    HDR_OUTPUT_METADATA_LEN, HdrCapabilityInputs, HdrOutputMetadataInput,
    expected_scanout_wgpu_format, is_hdr_scanout_fourcc, pack_hdr_output_metadata,
    scanout_polarity_matches,
};
pub(super) use props::{
    CrtcAtomicProps, DrmHdrController, PlaneAtomicProps, ProbedHdrProps, ScopedPropertyBlob,
    clear_slot_crtc_atomic, overlay_planes_attached_to_crtc,
};
#[cfg(test)]
pub(super) use props::{drm_transform_rotation_bits, resolve_colorspace_enum_values};

/// Fallback retry delay when a non-`EBUSY` modeset/recovery commit fails on a slot.
pub(super) const HDR_MODESET_RETRY_BACKOFF: Duration = Duration::from_millis(100);

/// Fallback timer protecting against `libseat`/`logind` no-op VT switches that return `Ok(())`
/// without delivering `SessionEvent::PauseSession`.
pub(super) const VT_SWITCH_HDR_RECOVERY_TIMEOUT: Duration = Duration::from_millis(500);

/// Re-export transient kernel `EBUSY` classification for HDR submodules.
pub(super) fn is_io_error_busy(err: &std::io::Error) -> bool {
    super::cursor_plan::is_io_error_busy(err)
}

/// Re-export inactive/permission-denied classification for HDR submodules.
pub(super) fn is_io_error_inactive(err: &std::io::Error) -> bool {
    super::cursor_plan::is_io_error_inactive(err)
}
