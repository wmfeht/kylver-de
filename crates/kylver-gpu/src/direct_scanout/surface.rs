// SPDX-License-Identifier: MIT

use super::{OPACITY_OPAQUE_THRESHOLD, TRANSFORM_EPSILON};
use super::{Rect, Size, TearingPolicy, WindowId};
use crate::device::DrmFormatModifier;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScanoutFormatModifier {
    pub fourcc: u32,
    pub modifier: u64,
}

impl ScanoutFormatModifier {
    #[must_use]
    pub const fn new(fourcc: u32, modifier: u64) -> Self {
        Self { fourcc, modifier }
    }
}

impl From<DrmFormatModifier> for ScanoutFormatModifier {
    fn from(value: DrmFormatModifier) -> Self {
        Self {
            fourcc: value.fourcc,
            modifier: value.modifier,
        }
    }
}

impl From<(u32, u64)> for ScanoutFormatModifier {
    fn from((fourcc, modifier): (u32, u64)) -> Self {
        Self { fourcc, modifier }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OutputTransform {
    #[default]
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl OutputTransform {
    #[must_use]
    pub const fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Rotate90 | Self::Rotate270 | Self::Flipped90 | Self::Flipped270
        )
    }

    #[must_use]
    pub const fn from_quarter_turns(turns: u8) -> Self {
        match turns % 4 {
            1 => Self::Rotate90,
            2 => Self::Rotate180,
            3 => Self::Rotate270,
            _ => Self::Normal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScanoutTransfer {
    #[default]
    Sdr,
    St2084Pq,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScanoutPrimaries {
    #[default]
    Rec709,
    Bt2020,
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputScanoutCaps {
    pub output_size: Size,
    pub scale: f32,
    pub transform: OutputTransform,
    pub primary_plane_formats: Vec<ScanoutFormatModifier>,
    pub supports_explicit_sync: bool,
    pub has_hardware_cursor: bool,
    pub has_ctm_color_override: bool,
    pub supports_async_flip: bool,
    pub tearing_policy: TearingPolicy,
    pub hdr_enabled: bool,
    pub output_transfer: ScanoutTransfer,
    pub output_primaries: ScanoutPrimaries,
    pub has_output_hdr_shader_override: bool,
    pub disallow_overlays_for_capture_tap: bool,
}

impl OutputScanoutCaps {
    #[must_use]
    pub const fn output_rect(&self) -> Rect {
        Rect::new(
            0.0,
            0.0,
            self.output_size.width as f32,
            self.output_size.height as f32,
        )
    }

    #[must_use]
    pub fn supports_format(&self, format: ScanoutFormatModifier) -> bool {
        self.primary_plane_formats.contains(&format)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScanoutCandidateSurface {
    pub window_id: WindowId,
    pub buffer_id: u64,
    pub rect: Rect,
    pub scale: f32,
    pub rotation: f32,
    pub has_non_uniform_or_3d_transform: bool,
    pub opacity: f32,
    pub is_opaque: bool,
    pub fourcc: u32,
    pub modifier: u64,
    pub buffer_transform: OutputTransform,
    pub has_ssd: bool,
    pub has_subsurfaces_or_popups: bool,
    pub has_active_animation_or_crossfade: bool,
    pub requires_explicit_sync: bool,
    pub wants_async_flip: bool,
    pub surface_transfer: ScanoutTransfer,
    pub surface_primaries: ScanoutPrimaries,
    pub surface_range_limited: bool,
    pub has_window_hdr_override: bool,
}

impl ScanoutCandidateSurface {
    #[must_use]
    pub const fn format_modifier(&self) -> ScanoutFormatModifier {
        ScanoutFormatModifier::new(self.fourcc, self.modifier)
    }
}

pub(super) fn transform_matches(
    candidate: &ScanoutCandidateSurface,
    caps: &OutputScanoutCaps,
) -> bool {
    caps.scale.is_finite()
        && caps.scale > 0.0
        && candidate.scale.is_finite()
        && (candidate.scale - 1.0).abs() < TRANSFORM_EPSILON
        && candidate.rotation.is_finite()
        && candidate.rotation.abs() < TRANSFORM_EPSILON
        && !candidate.has_non_uniform_or_3d_transform
        && candidate.buffer_transform == caps.transform
}

pub(super) fn fully_opaque(candidate: &ScanoutCandidateSurface) -> bool {
    candidate.opacity.is_finite()
        && candidate.opacity >= OPACITY_OPAQUE_THRESHOLD
        && candidate.opacity <= 1.0 + TRANSFORM_EPSILON
        && candidate.is_opaque
}
