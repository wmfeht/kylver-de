// SPDX-License-Identifier: MIT

use super::{OPACITY_OPAQUE_THRESHOLD, TRANSFORM_EPSILON};
use super::{Rect, Size, TearingPolicy, WindowId};
use crate::device::DrmFormatModifier;

/// Linux DRM `(fourcc, modifier)` format pair supported by a KMS primary plane or client buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScanoutFormatModifier {
    /// Linux DRM FourCC pixel format code (e.g. `XR24`, `AR24`, `XB24`, `AB24`).
    pub fourcc: u32,
    /// Linux DRM format modifier (e.g. `0` for `DRM_FORMAT_MOD_LINEAR`).
    pub modifier: u64,
}

impl ScanoutFormatModifier {
    /// Creates a new [`ScanoutFormatModifier`] from a DRM FourCC code and format modifier.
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

/// Output or client buffer orientation transform (matching Wayland `wl_output::Transform`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OutputTransform {
    /// No rotation or flip.
    #[default]
    Normal,
    /// 90-degree counter-clockwise rotation.
    Rotate90,
    /// 180-degree rotation.
    Rotate180,
    /// 270-degree counter-clockwise rotation.
    Rotate270,
    /// Horizontal flip without rotation.
    Flipped,
    /// Horizontal flip followed by 90-degree counter-clockwise rotation.
    Flipped90,
    /// Horizontal flip followed by 180-degree rotation.
    Flipped180,
    /// Horizontal flip followed by 270-degree counter-clockwise rotation.
    Flipped270,
}

impl OutputTransform {
    /// Returns `true` when this transform swaps horizontal and vertical axes (`90°` or `270°`
    /// rotations, with or without horizontal flip).
    #[must_use]
    pub const fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Rotate90 | Self::Rotate270 | Self::Flipped90 | Self::Flipped270
        )
    }

    /// Converts a quarter-turn integer (`0` = 0°, `1` = 90°, `2` = 180°, `3` = 270°; reduced
    /// modulo 4) into the corresponding unflipped [`OutputTransform`].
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

/// Surface or output transfer function classification for Direct Scanout matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScanoutTransfer {
    /// Standard SDR (sRGB / Rec.709).
    #[default]
    Sdr,
    /// Native SMPTE ST 2084 PQ.
    St2084Pq,
    /// Any transfer function requiring shader conversion (`HLG`, `ExtendedLinear` scRGB, `gamma22`,
    /// `bt1886`, `set_tf_power`, etc.).
    Other,
}

/// Surface or output color primaries classification for Direct Scanout matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScanoutPrimaries {
    /// ITU-R BT.709 / sRGB primaries.
    #[default]
    Rec709,
    /// ITU-R BT.2020 primaries.
    Bt2020,
    /// Any other primaries (`DisplayP3`, custom CIE xy, etc.) requiring shader conversion.
    Other,
}

/// Per-output KMS primary plane and hardware scanout capabilities.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputScanoutCaps {
    /// Active physical output dimensions in pixels.
    pub output_size: Size,
    /// Fractional or integer output scale factor.
    pub scale: f32,
    /// Active physical output transform.
    pub transform: OutputTransform,
    /// DRM `(fourcc, modifier)` pairs accepted by the output's KMS primary plane.
    pub primary_plane_formats: Vec<ScanoutFormatModifier>,
    /// Whether explicit synchronization (`linux-drm-syncobj-v1` / KMS `IN_FENCE_FD`) is available.
    pub supports_explicit_sync: bool,
    /// Whether the pointer cursor is presented on a dedicated KMS hardware cursor plane.
    pub has_hardware_cursor: bool,
    /// Whether a software color transform (e.g. Night Light without HW CRTC CTM) is active.
    pub has_ctm_color_override: bool,
    /// Whether the active DRM driver/surface supports asynchronous page flips
    /// (`DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` or legacy `DRM_CAP_ASYNC_PAGE_FLIP`).
    pub supports_async_flip: bool,
    /// Per-output user tearing policy (`Off`, `Fullscreen`, or `Always`).
    pub tearing_policy: TearingPolicy,
    /// Whether strict binary HDR mode is enabled on this output.
    pub hdr_enabled: bool,
    /// Active output transfer function (`Sdr` when `!hdr_enabled`, `St2084Pq` when `hdr_enabled`).
    pub output_transfer: ScanoutTransfer,
    /// Active output primaries (`Rec709` when `!hdr_enabled`, `Bt2020` when `hdr_enabled`).
    pub output_primaries: ScanoutPrimaries,
    /// Whether output-level HDR shader processing is active (`hdr_enabled && (dimmer != 1.0 ||
    /// output_max_nits_clamp.is_some() || night_light_active)`).
    pub has_output_hdr_shader_override: bool,
}

impl OutputScanoutCaps {
    /// Returns the output's physical pixel bounding rectangle anchored at `(0, 0)`.
    #[must_use]
    pub const fn output_rect(&self) -> Rect {
        Rect::new(
            0.0,
            0.0,
            self.output_size.width as f32,
            self.output_size.height as f32,
        )
    }

    /// Returns `true` if `format` is supported by this output's KMS primary plane.
    #[must_use]
    pub fn supports_format(&self, format: ScanoutFormatModifier) -> bool {
        self.primary_plane_formats.contains(&format)
    }
}

/// Pure description of a client surface being considered for zero-copy Direct Scanout.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanoutCandidateSurface {
    /// Compositor-assigned window identifier.
    pub window_id: WindowId,
    /// Stable compositor buffer identifier (`ClientBufferId` / `wl_buffer` key).
    pub buffer_id: u64,
    /// Visual destination rectangle in physical output pixels.
    pub rect: Rect,
    /// Uniform visual scale factor applied by the compositor (`1.0` for identity).
    pub scale: f32,
    /// Clockwise rotation in radians (`0.0` for unrotated).
    pub rotation: f32,
    /// Whether non-uniform scale or 3D tilt (`scale_x`, `scale_y`, `rotate_x`, `rotate_y`) is active.
    pub has_non_uniform_or_3d_transform: bool,
    /// Effective surface opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Whether the surface's opaque region covers the full output or uses an opaque `XRGB*`/`XBGR*`
    /// pixel format.
    pub is_opaque: bool,
    /// Client DMA-BUF Linux DRM FourCC code.
    pub fourcc: u32,
    /// Client DMA-BUF Linux DRM format modifier.
    pub modifier: u64,
    /// Buffer orientation transform reported by the Wayland surface.
    pub buffer_transform: OutputTransform,
    /// Whether the compositor is drawing server-side decorations around this window.
    pub has_ssd: bool,
    /// Whether the surface currently has attached subsurfaces or active popups.
    pub has_subsurfaces_or_popups: bool,
    /// Whether the surface is undergoing a spring animation, move/resize, or resize crossfade.
    pub has_active_animation_or_crossfade: bool,
    /// Whether the surface committed an explicit acquire sync point that must be honored.
    pub requires_explicit_sync: bool,
    /// Whether the surface committed `wp_tearing_control_v1::PresentationHint::Async`.
    pub wants_async_flip: bool,
    /// Surface transfer function classification.
    pub surface_transfer: ScanoutTransfer,
    /// Surface color primaries classification.
    pub surface_primaries: ScanoutPrimaries,
    /// Whether the surface uses ITU narrow (limited) color range.
    pub surface_range_limited: bool,
    /// Whether per-window HDR trims, color override, or active tone mapping require GPU compositing.
    pub has_window_hdr_override: bool,
}

impl ScanoutCandidateSurface {
    /// Returns this candidate's [`ScanoutFormatModifier`].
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
