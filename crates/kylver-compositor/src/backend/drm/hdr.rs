// SPDX-License-Identifier: MIT

pub(super) mod commit;
pub(super) mod metadata;
pub(super) mod props;
pub(super) mod validator;
pub(super) mod validator_snapshot;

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

pub(super) const HDR_MODESET_RETRY_BACKOFF: Duration = Duration::from_millis(100);

pub(super) const VT_SWITCH_HDR_RECOVERY_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) fn is_io_error_busy(err: &std::io::Error) -> bool {
    super::cursor_plan::is_io_error_busy(err)
}

pub(super) fn is_io_error_inactive(err: &std::io::Error) -> bool {
    super::cursor_plan::is_io_error_inactive(err)
}
