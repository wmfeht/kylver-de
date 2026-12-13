//! Pure, Smithay-free Direct Scanout & KMS primary-plane eligibility evaluator.
//!
//! Determines on a per-output basis whether the compositor can bypass GPU compositing and
//! frosted-glass backdrop blur entirely (0 `wgpu` passes) by presenting a fullscreen client's
//! DMA-BUF directly on the DRM CRTC primary plane, or whether it must fall back to GPU
//! compositing with an explicit [`DirectScanoutFallbackReason`] for telemetry and diagnostics.

use std::fmt;

use kylver_core::{Rect, Size, WindowId};
use serde::{Deserialize, Serialize};

use crate::device::DrmFormatModifier;

/// Maximum positional or dimensional deviation (in physical pixels) still considered exact
/// fullscreen output coverage.
const FULLSCREEN_TOLERANCE_PX: f32 = 0.5;

/// Tolerance for identity scale (`1.0`) and zero rotation (`0.0` rad) checks.
const TRANSFORM_EPSILON: f32 = 1e-4;

/// Minimum surface opacity considered fully opaque for Direct Scanout.
const OPACITY_OPAQUE_THRESHOLD: f32 = 0.999;

/// User-configured asynchronous page-flip (tearing) policy for a display output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TearingPolicy {
    /// Always synchronize presentation to VBlank (tearing disabled).
    #[default]
    Off,
    /// Allow asynchronous tearing flips during unobstructed fullscreen Direct Scanout when the
    /// client requests `wp_tearing_control_v1::PresentationHint::Async`.
    Fullscreen,
    /// Always allow asynchronous tearing flips during unobstructed fullscreen Direct Scanout
    /// regardless of the client's `wp_tearing_control_v1` presentation hint.
    Always,
}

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
}

impl ScanoutCandidateSurface {
    /// Returns this candidate's [`ScanoutFormatModifier`].
    #[must_use]
    pub const fn format_modifier(&self) -> ScanoutFormatModifier {
        ScanoutFormatModifier::new(self.fourcc, self.modifier)
    }
}

/// Classification of an overlay or compositor state that can obstruct Direct Scanout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverlayBlockerKind {
    /// Out-of-process shell panel (top bar, dock, quick settings, launcher).
    ShellPanel,
    /// Transient notification toast popup.
    NotificationToast,
    /// Volume, brightness, or system HUD/OSD overlay.
    HudOrOsd,
    /// Interactive screenshot/recording selection overlay or HUD.
    CaptureOverlay,
    /// Modal backdrop dimming scrim.
    BackdropScrim,
    /// Software-composited pointer cursor (ignored when hardware cursor plane is active).
    SoftwareCursor,
    /// Active screenshot, screen recording, or `zwlr_screencopy` capture frame.
    CaptureInProgress,
    /// Active interactive window drag or crossfade transition overlay.
    ActiveDragOrCrossfade,
}

impl fmt::Display for OverlayBlockerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShellPanel => f.write_str("shell panel"),
            Self::NotificationToast => f.write_str("notification toast"),
            Self::HudOrOsd => f.write_str("HUD/OSD"),
            Self::CaptureOverlay => f.write_str("capture overlay"),
            Self::BackdropScrim => f.write_str("backdrop scrim"),
            Self::SoftwareCursor => f.write_str("software cursor"),
            Self::CaptureInProgress => f.write_str("capture in progress"),
            Self::ActiveDragOrCrossfade => f.write_str("active drag or crossfade"),
        }
    }
}

/// An overlay surface or global compositor blocker evaluated against an output's bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayBlocker {
    /// Semantic kind of blocker.
    pub kind: OverlayBlockerKind,
    /// Bounding rectangle in physical output pixels.
    pub rect: Rect,
    /// Whether this overlay or state is currently visible/active.
    pub visible: bool,
    /// Requested frosted-glass backdrop blur radius in pixels (retained for P2 overlay promotion).
    pub blur_px: u32,
    /// Effective alpha opacity in `0..=255` (`0` is non-obstructing unless `blur_px > 0` or the
    /// blocker is [`OverlayBlockerKind::CaptureInProgress`] /
    /// [`OverlayBlockerKind::ActiveDragOrCrossfade`]).
    pub opacity_u8: u8,
}

/// Structured reason why Direct Scanout could not be engaged on the current frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectScanoutFallbackReason {
    /// No client scanout candidate surface exists on this output.
    NoCandidate,
    /// The top-most candidate does not exactly cover the physical output rectangle.
    NotFullscreen,
    /// The top-most candidate is not fully opaque (`!is_opaque` or `opacity` outside
    /// `[0.999, 1.0]`).
    NotOpaque,
    /// Output scale is invalid, or candidate `scale`, `rotation`, or `buffer_transform` does not
    /// match the output.
    TransformMismatch,
    /// Candidate has server-side decorations that must be rendered by the compositor.
    HasSsd,
    /// Candidate has active subsurfaces or popups that must be composited above it.
    HasPopupOrSubsurface,
    /// Candidate has an active spring animation or resize crossfade.
    ActiveAnimationOrCrossfade,
    /// A visible, active overlay (non-zero opacity, backdrop blur, or drag/crossfade) obstructs
    /// the output.
    ObstructedByOverlay(OverlayBlockerKind),
    /// A software cursor is visible on the output and no KMS hardware cursor plane is active.
    SoftwareCursorActive,
    /// A screenshot, recording, or `zwlr_screencopy` capture is in progress.
    CaptureInProgress,
    /// A software color transform (e.g. Night Light without HW CRTC CTM) requires compositing.
    ColorTransformRequiresComposite,
    /// Candidate DRM `(fourcc, modifier)` is not supported by the KMS primary plane.
    UnsupportedFormatOrModifier,
    /// Candidate requires explicit synchronization not supported on this output.
    ExplicitSyncUnavailable,
    /// Session is currently locked (`ext-session-lock-v1`), forcing GPU compositing so pre-lock
    /// client framebuffers can never remain scanned out.
    SessionLocked,
}

impl fmt::Display for DirectScanoutFallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCandidate => f.write_str("no scanout candidate surface"),
            Self::NotFullscreen => f.write_str("candidate surface does not cover full output"),
            Self::NotOpaque => f.write_str("candidate surface is not opaque"),
            Self::TransformMismatch => {
                f.write_str("candidate transform, scale, or rotation does not match output")
            }
            Self::HasSsd => f.write_str("candidate surface has server-side decorations"),
            Self::HasPopupOrSubsurface => {
                f.write_str("candidate surface has active subsurfaces or popups")
            }
            Self::ActiveAnimationOrCrossfade => {
                f.write_str("candidate surface has an active animation or crossfade")
            }
            Self::ObstructedByOverlay(kind) => write!(f, "obstructed by visible {kind}"),
            Self::SoftwareCursorActive => {
                f.write_str("software cursor is active without hardware cursor plane")
            }
            Self::CaptureInProgress => f.write_str("screen or video capture is in progress"),
            Self::ColorTransformRequiresComposite => {
                f.write_str("software color transform requires GPU compositing")
            }
            Self::UnsupportedFormatOrModifier => {
                f.write_str("surface DRM format or modifier is unsupported by primary plane")
            }
            Self::ExplicitSyncUnavailable => {
                f.write_str("candidate requires explicit sync unavailable on this output")
            }
            Self::SessionLocked => f.write_str("session is locked"),
        }
    }
}

/// Output presentation plan returned by [`evaluate_direct_scanout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectScanoutDecision {
    /// Bypass GPU compositing and commit the client's buffer directly to the KMS primary plane.
    DirectScanout {
        /// Fullscreen client window being scanned out.
        window_id: WindowId,
        /// Stable buffer identifier for DRM framebuffer lookup/caching.
        buffer_id: u64,
        /// Matched KMS primary plane `(fourcc, modifier)` format pair.
        format: ScanoutFormatModifier,
        /// Whether this scanout frame is eligible for an asynchronous tearing page flip.
        allow_async_flip: bool,
    },
    /// Fall back to the single-pass `wgpu` compositor pipeline for this frame.
    Composite {
        /// Deterministic reason explaining why Direct Scanout was not engaged.
        reason: DirectScanoutFallbackReason,
    },
}

impl DirectScanoutDecision {
    /// Returns `true` if this decision engages zero-copy Direct Scanout.
    #[must_use]
    pub const fn is_direct_scanout(&self) -> bool {
        matches!(self, Self::DirectScanout { .. })
    }

    /// Returns `true` if this decision allows an asynchronous tearing page flip.
    #[must_use]
    pub const fn allow_async_flip(&self) -> bool {
        matches!(
            self,
            Self::DirectScanout {
                allow_async_flip: true,
                ..
            }
        )
    }

    /// Returns the structured fallback reason if this decision fell back to compositing.
    #[must_use]
    pub const fn fallback_reason(&self) -> Option<DirectScanoutFallbackReason> {
        match self {
            Self::DirectScanout { .. } => None,
            Self::Composite { reason } => Some(*reason),
        }
    }
}

/// Per-output Direct Scanout telemetry tracker useful for diagnostics and `kylverctl status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectScanoutStats {
    /// Total number of evaluated frames recorded.
    pub total_frames: u64,
    /// Number of frames that engaged Direct Scanout (including multi-plane overlay frames).
    pub scanout_frames: u64,
    /// Number of Direct Scanout frames that promoted at least one hardware KMS overlay plane.
    pub multi_plane_overlay_frames: u64,
    /// Number of frames that fell back to GPU compositing.
    pub composite_frames: u64,
    /// Most recently recorded [`DirectScanoutDecision`], if any.
    pub last_decision: Option<DirectScanoutDecision>,
    last_was_multi_plane: bool,
}

impl DirectScanoutStats {
    /// Creates an empty [`DirectScanoutStats`] tracker with zeroed counters.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            total_frames: 0,
            scanout_frames: 0,
            multi_plane_overlay_frames: 0,
            composite_frames: 0,
            last_decision: None,
            last_was_multi_plane: false,
        }
    }

    /// Records a frame's [`DirectScanoutDecision`], advancing counters with saturating arithmetic.
    pub fn record(&mut self, decision: DirectScanoutDecision) {
        self.total_frames = self.total_frames.saturating_add(1);
        if decision.is_direct_scanout() {
            self.scanout_frames = self.scanout_frames.saturating_add(1);
        } else {
            self.composite_frames = self.composite_frames.saturating_add(1);
        }
        self.last_decision = Some(decision);
        self.last_was_multi_plane = false;
    }

    /// Records a frame's [`MultiPlaneScanoutDecision`], advancing counters with saturating
    /// arithmetic and tracking multi-plane overlay frames when at least one hardware overlay plane
    /// was promoted.
    pub fn record_multi_plane(&mut self, decision: &MultiPlaneScanoutDecision) {
        self.total_frames = self.total_frames.saturating_add(1);
        match decision {
            MultiPlaneScanoutDecision::DirectScanout {
                window_id,
                buffer_id,
                format,
                overlays,
                allow_async_flip,
            } => {
                self.scanout_frames = self.scanout_frames.saturating_add(1);
                let is_multi_plane = !overlays.is_empty();
                if is_multi_plane {
                    self.multi_plane_overlay_frames =
                        self.multi_plane_overlay_frames.saturating_add(1);
                }
                self.last_decision = Some(DirectScanoutDecision::DirectScanout {
                    window_id: *window_id,
                    buffer_id: *buffer_id,
                    format: *format,
                    allow_async_flip: *allow_async_flip,
                });
                self.last_was_multi_plane = is_multi_plane;
            }
            MultiPlaneScanoutDecision::Composite { reason } => {
                self.composite_frames = self.composite_frames.saturating_add(1);
                self.last_decision = Some(DirectScanoutDecision::Composite { reason: *reason });
                self.last_was_multi_plane = false;
            }
        }
    }

    /// Records a runtime Direct Scanout fallback (e.g. framebuffer export failure, explicit sync
    /// error, or atomic KMS commit rejection).
    ///
    /// If the most recently recorded frame was a Direct Scanout frame, reclassifies it in-place
    /// without double-counting [`Self::total_frames`] (and decrements
    /// [`Self::multi_plane_overlay_frames`] when that frame had promoted overlay planes);
    /// otherwise appends a new `Composite { reason }` entry.
    pub fn record_fallback(&mut self, reason: DirectScanoutFallbackReason) {
        if self.is_currently_scanning_out() {
            self.scanout_frames = self.scanout_frames.saturating_sub(1);
            if self.last_was_multi_plane {
                self.multi_plane_overlay_frames = self.multi_plane_overlay_frames.saturating_sub(1);
            }
            self.composite_frames = self.composite_frames.saturating_add(1);
            self.last_decision = Some(DirectScanoutDecision::Composite { reason });
            self.last_was_multi_plane = false;
        } else {
            self.record(DirectScanoutDecision::Composite { reason });
        }
    }

    /// Resets all frame counters and clears [`Self::last_decision`].
    pub fn reset(&mut self) {
        self.total_frames = 0;
        self.scanout_frames = 0;
        self.multi_plane_overlay_frames = 0;
        self.composite_frames = 0;
        self.last_decision = None;
        self.last_was_multi_plane = false;
    }

    /// Returns the fraction of evaluated frames that engaged Direct Scanout in `[0.0, 1.0]`.
    ///
    /// Returns `0.0` if no frames have been recorded yet.
    #[must_use]
    pub fn scanout_ratio(&self) -> f64 {
        if self.total_frames == 0 {
            0.0
        } else {
            self.scanout_frames as f64 / self.total_frames as f64
        }
    }

    /// Returns `true` if the most recently recorded frame engaged Direct Scanout.
    #[must_use]
    pub const fn is_currently_scanning_out(&self) -> bool {
        match self.last_decision {
            Some(decision) => decision.is_direct_scanout(),
            None => false,
        }
    }
}

/// Hardware capabilities of a KMS cursor plane (`DRM_PLANE_TYPE_CURSOR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HardwareCursorCaps {
    /// Maximum supported cursor buffer width in pixels (e.g. `64` or `256`).
    pub max_width: u32,
    /// Maximum supported cursor buffer height in pixels (e.g. `64` or `256`).
    pub max_height: u32,
    /// Whether the hardware cursor plane accepts premultiplied `DRM_FORMAT_ARGB8888` buffers.
    pub supports_argb8888: bool,
}

/// Pure description of a pointer cursor candidate evaluated for hardware cursor plane offload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HardwareCursorCandidate {
    /// Cursor sprite width in pixels.
    pub width: u32,
    /// Cursor sprite height in pixels.
    pub height: u32,
    /// Horizontal hotspot offset in cursor-local pixels (`0..width`).
    pub hotspot_x: i32,
    /// Vertical hotspot offset in cursor-local pixels (`0..height`).
    pub hotspot_y: i32,
    /// Pointer X coordinate on the output in pixels.
    pub x: i32,
    /// Pointer Y coordinate on the output in pixels.
    pub y: i32,
    /// Whether the cursor is currently visible.
    pub visible: bool,
    /// Whether the cursor buffer uses premultiplied `DRM_FORMAT_ARGB8888`.
    pub is_argb8888: bool,
}

/// Evaluates whether a pointer cursor candidate can be presented on the KMS hardware cursor plane
/// (`DRM_PLANE_TYPE_CURSOR`) without falling back to software compositing.
///
/// Requires `cursor.visible`, `caps.supports_argb8888 && cursor.is_argb8888`, non-empty dimensions
/// within `1..=caps.max_width` and `1..=caps.max_height`, and a non-negative hotspot strictly
/// inside `(0..cursor.width, 0..cursor.height)`.
#[must_use]
pub fn evaluate_hardware_cursor(
    caps: &HardwareCursorCaps,
    cursor: &HardwareCursorCandidate,
) -> bool {
    if !cursor.visible || !caps.supports_argb8888 || !cursor.is_argb8888 {
        return false;
    }
    if caps.max_width == 0 || caps.max_height == 0 {
        return false;
    }
    if !(1..=caps.max_width).contains(&cursor.width)
        || !(1..=caps.max_height).contains(&cursor.height)
    {
        return false;
    }
    let hotspot_x_valid = u32::try_from(cursor.hotspot_x).is_ok_and(|hx| hx < cursor.width);
    let hotspot_y_valid = u32::try_from(cursor.hotspot_y).is_ok_and(|hy| hy < cursor.height);
    hotspot_x_valid && hotspot_y_valid
}

/// Hardware capabilities of a single KMS overlay plane (`DRM_PLANE_TYPE_OVERLAY`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayPlaneCaps {
    /// Zero-based index identifying this hardware overlay plane within the output's overlay list.
    pub plane_index: usize,
    /// DRM `(fourcc, modifier)` format pairs accepted by this overlay plane.
    pub formats: Vec<ScanoutFormatModifier>,
    /// Whether this overlay plane supports alpha-blended composition over the primary plane.
    pub supports_alpha: bool,
}

impl OverlayPlaneCaps {
    /// Returns `true` if this overlay plane supports `format`.
    #[must_use]
    pub fn supports_format(&self, format: ScanoutFormatModifier) -> bool {
        self.formats.contains(&format)
    }
}

/// Pure description of a visible shell overlay panel eligible for KMS hardware overlay promotion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayPromotionCandidate {
    /// Stable compositor panel identifier (`PanelId::0`).
    pub panel_id: u64,
    /// Semantic overlay classification (only [`OverlayBlockerKind::HudOrOsd`] and
    /// [`OverlayBlockerKind::NotificationToast`] are promotable).
    pub kind: OverlayBlockerKind,
    /// Destination rectangle in physical output pixels.
    pub rect: Rect,
    /// Requested frosted-glass backdrop blur radius in pixels (must be `0` for KMS promotion).
    pub blur_px: u32,
    /// Effective alpha opacity in `0..=255` (must be `> 0` for active promotion).
    pub opacity_u8: u8,
    /// Exported DMA-BUF `(fourcc, modifier)` format pair for this panel.
    pub format: ScanoutFormatModifier,
    /// Whether this panel currently has an exported scanout-capable Linux DMA-BUF backing it.
    pub has_dmabuf: bool,
}

/// Assignment of a promoted shell overlay panel to a specific KMS hardware overlay plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayPlaneAssignment {
    /// Matched [`OverlayPlaneCaps::plane_index`].
    pub plane_index: usize,
    /// Promoted [`OverlayPromotionCandidate::panel_id`].
    pub panel_id: u64,
    /// Destination rectangle on the CRTC in physical output pixels.
    pub dst_rect: Rect,
    /// Matched DRM `(fourcc, modifier)` format pair.
    pub format: ScanoutFormatModifier,
}

/// Multi-plane KMS presentation plan returned by [`evaluate_multi_plane_scanout`].
#[derive(Debug, Clone, PartialEq)]
pub enum MultiPlaneScanoutDecision {
    /// Bypass GPU compositing (0 `wgpu` composite passes) by scanning out the fullscreen client on
    /// the KMS primary plane and promoting any eligible unblurred overlays onto hardware overlay
    /// planes.
    DirectScanout {
        /// Fullscreen client window being scanned out on the primary plane.
        window_id: WindowId,
        /// Stable buffer identifier for primary plane DRM framebuffer lookup/caching.
        buffer_id: u64,
        /// Matched KMS primary plane `(fourcc, modifier)` format pair.
        format: ScanoutFormatModifier,
        /// Distinct hardware overlay plane assignments (empty for primary-only Direct Scanout).
        overlays: Vec<OverlayPlaneAssignment>,
        /// Whether this scanout frame is eligible for an asynchronous tearing page flip (always
        /// `false` when any hardware overlay plane is promoted).
        allow_async_flip: bool,
    },
    /// Fall back to the single-pass `wgpu` compositor pipeline for this frame.
    Composite {
        /// Deterministic reason explaining why multi-plane Direct Scanout was not engaged.
        reason: DirectScanoutFallbackReason,
    },
}

impl MultiPlaneScanoutDecision {
    /// Returns `true` if this decision engages zero-copy Direct Scanout (with or without promoted
    /// overlay planes).
    #[must_use]
    pub const fn is_direct_scanout(&self) -> bool {
        matches!(self, Self::DirectScanout { .. })
    }

    /// Returns `true` if this decision engages Direct Scanout with at least one promoted hardware
    /// overlay plane.
    #[must_use]
    pub fn is_multi_plane(&self) -> bool {
        matches!(self, Self::DirectScanout { overlays, .. } if !overlays.is_empty())
    }

    /// Returns `true` if this decision allows an asynchronous tearing page flip.
    #[must_use]
    pub const fn allow_async_flip(&self) -> bool {
        matches!(
            self,
            Self::DirectScanout {
                allow_async_flip: true,
                ..
            }
        )
    }

    /// Returns the structured fallback reason if this decision fell back to compositing.
    #[must_use]
    pub const fn fallback_reason(&self) -> Option<DirectScanoutFallbackReason> {
        match self {
            Self::DirectScanout { .. } => None,
            Self::Composite { reason } => Some(*reason),
        }
    }
}

/// Evaluates whether an output can bypass GPU compositing via zero-copy KMS Direct Scanout.
///
/// `candidates` are ordered back-to-front (painter's order), matching compositor stacking order so
/// `candidates.last()` is the top-most client surface.
///
/// Evaluation order:
/// 1. Global blockers (`CaptureInProgress`, `ColorTransformRequiresComposite`, and
///    `SoftwareCursorActive` when `!caps.has_hardware_cursor`).
/// 2. Visible overlapping overlay blockers:
///    - [`OverlayBlockerKind::ActiveDragOrCrossfade`] blocks regardless of `opacity_u8` whenever
///      the output has valid positive dimensions and `rect` is zero-sized (`0×0`), non-finite, or
///      intersects the output.
///    - Other visual overlays block when `opacity_u8 > 0 || blur_px > 0` (since a `blur_px > 0`
///      frosted-glass region still blurs the backdrop even at `opacity_u8 == 0`) and `rect`
///      intersects the output or has any non-finite component on a valid output.
/// 3. Top-most candidate eligibility: exact fullscreen coverage (`< 0.5px` tolerance on all four
///    edges), valid positive output `scale`, identity candidate `scale` (`|scale - 1.0| < 1e-4`),
///    zero `rotation` (`|rotation| < 1e-4`), matching `buffer_transform`, full finite opaqueness
///    (`0.999 <= opacity <= 1.0 + 1e-4 && is_opaque`), no SSD, no subsurfaces or popups, no active
///    animation/crossfade, explicit sync availability, and KMS primary plane `(fourcc, modifier)`
///    support.
#[must_use]
pub fn evaluate_direct_scanout(
    caps: &OutputScanoutCaps,
    candidates: &[ScanoutCandidateSurface],
    blockers: &[OverlayBlocker],
) -> DirectScanoutDecision {
    let output_valid = caps.output_size.width > 0 && caps.output_size.height > 0;

    // 1. Global blockers first.
    if let Some(reason) = evaluate_global_blockers(caps, blockers) {
        return DirectScanoutDecision::Composite { reason };
    }

    // 2. Visible overlapping overlay blockers.
    for blocker in blockers {
        if !blocker.visible {
            continue;
        }
        match blocker.kind {
            OverlayBlockerKind::CaptureInProgress | OverlayBlockerKind::SoftwareCursor => {}
            OverlayBlockerKind::ActiveDragOrCrossfade => {
                let is_zero_sized = blocker.rect.width == 0.0 && blocker.rect.height == 0.0;
                if (output_valid && is_zero_sized)
                    || blocker_obstructs_output(blocker.rect, caps.output_size)
                {
                    return DirectScanoutDecision::Composite {
                        reason: DirectScanoutFallbackReason::ObstructedByOverlay(blocker.kind),
                    };
                }
            }
            _ => {
                if (blocker.opacity_u8 > 0 || blocker.blur_px > 0)
                    && blocker_obstructs_output(blocker.rect, caps.output_size)
                {
                    return DirectScanoutDecision::Composite {
                        reason: DirectScanoutFallbackReason::ObstructedByOverlay(blocker.kind),
                    };
                }
            }
        }
    }

    // 3. Evaluate top-most candidate surface.
    match evaluate_primary_candidate(caps, candidates) {
        Ok((window_id, buffer_id, format, wants_async_flip)) => {
            let allow_async_flip = should_allow_async_flip(caps, wants_async_flip, false);
            DirectScanoutDecision::DirectScanout {
                window_id,
                buffer_id,
                format,
                allow_async_flip,
            }
        }
        Err(reason) => DirectScanoutDecision::Composite { reason },
    }
}

/// Evaluates whether an output can engage zero-copy KMS Direct Scanout while promoting eligible
/// unblurred overlays ([`OverlayBlockerKind::HudOrOsd`] and
/// [`OverlayBlockerKind::NotificationToast`]) onto distinct hardware KMS overlay planes.
///
/// An overlay is eligible for KMS hardware plane promotion only when all of the following hold:
/// - Its kind is [`OverlayBlockerKind::HudOrOsd`] or [`OverlayBlockerKind::NotificationToast`].
/// - `blur_px == 0` (frosted-glass blur always requires GPU compositing).
/// - `opacity_u8 == u8::MAX` (per-pixel ARGB8888 alpha blends directly at plane alpha `1.0`,
///   whereas whole-panel global opacity modulation `< 255` fails closed to GPU compositing for
///   portability across KMS drivers without plane-level alpha properties).
/// - `has_dmabuf == true`.
/// - `rect` is finite, non-empty, and strictly within the output bounds `[0..width, 0..height]`.
/// - Each promoted overlay has a distinct `panel_id` (duplicate `panel_id` entries fail closed).
/// - A distinct unused [`OverlayPlaneCaps`] exists with `supports_alpha == true` and
///   `formats.contains(&candidate.format)`.
///
/// If **all** active visible `HudOrOsd` / `NotificationToast` overlays match distinct hardware
/// overlay planes and no non-promotable blocker obstructs the output, returns
/// [`MultiPlaneScanoutDecision::DirectScanout`] with the primary plane surface and overlay plane
/// assignments (keeping GPU composite passes at `0`). Otherwise fails closed to
/// [`MultiPlaneScanoutDecision::Composite`].
#[must_use]
pub fn evaluate_multi_plane_scanout(
    caps: &OutputScanoutCaps,
    overlay_planes: &[OverlayPlaneCaps],
    candidates: &[ScanoutCandidateSurface],
    blockers: &[OverlayBlocker],
    promotable_overlays: &[OverlayPromotionCandidate],
) -> MultiPlaneScanoutDecision {
    let output_valid = caps.output_size.width > 0 && caps.output_size.height > 0;

    // 1. Global blockers first.
    if let Some(reason) = evaluate_global_blockers(caps, blockers) {
        return MultiPlaneScanoutDecision::Composite { reason };
    }

    // 2. Partition visible overlapping blockers into non-promotable blockers (fail closed) and
    //    promotable HudOrOsd / NotificationToast candidates.
    let mut used_candidates = vec![false; promotable_overlays.len()];
    let mut to_promote: Vec<OverlayPromotionCandidate> = Vec::new();

    for blocker in blockers {
        if !blocker.visible {
            continue;
        }
        match blocker.kind {
            OverlayBlockerKind::CaptureInProgress | OverlayBlockerKind::SoftwareCursor => {}
            OverlayBlockerKind::ActiveDragOrCrossfade => {
                let is_zero_sized = blocker.rect.width == 0.0 && blocker.rect.height == 0.0;
                if (output_valid && is_zero_sized)
                    || blocker_obstructs_output(blocker.rect, caps.output_size)
                {
                    return MultiPlaneScanoutDecision::Composite {
                        reason: DirectScanoutFallbackReason::ObstructedByOverlay(blocker.kind),
                    };
                }
            }
            kind if !is_promotable_overlay_kind(kind) => {
                if (blocker.opacity_u8 > 0 || blocker.blur_px > 0)
                    && blocker_obstructs_output(blocker.rect, caps.output_size)
                {
                    return MultiPlaneScanoutDecision::Composite {
                        reason: DirectScanoutFallbackReason::ObstructedByOverlay(kind),
                    };
                }
            }
            kind => {
                if !((blocker.opacity_u8 > 0 || blocker.blur_px > 0)
                    && blocker_obstructs_output(blocker.rect, caps.output_size))
                {
                    continue;
                }
                if blocker.blur_px > 0
                    || blocker.opacity_u8 < u8::MAX
                    || !rect_in_bounds_non_empty(blocker.rect, caps.output_size)
                {
                    return MultiPlaneScanoutDecision::Composite {
                        reason: DirectScanoutFallbackReason::ObstructedByOverlay(kind),
                    };
                }

                let Some(cand_idx) = find_matching_promotion_candidate(
                    blocker,
                    promotable_overlays,
                    &used_candidates,
                ) else {
                    return MultiPlaneScanoutDecision::Composite {
                        reason: DirectScanoutFallbackReason::ObstructedByOverlay(kind),
                    };
                };
                used_candidates[cand_idx] = true;
                let cand = promotable_overlays[cand_idx];
                if !is_candidate_overlay_promotable(&cand, caps.output_size) {
                    return MultiPlaneScanoutDecision::Composite {
                        reason: DirectScanoutFallbackReason::ObstructedByOverlay(kind),
                    };
                }
                to_promote.push(cand);
            }
        }
    }

    // Any remaining active promotion candidates not already represented in `blockers` must also
    // pass promotion eligibility (or fail closed if blurred / missing DMA-BUF / non-promotable).
    for (idx, cand) in promotable_overlays.iter().enumerate() {
        if used_candidates[idx] {
            continue;
        }
        if cand.opacity_u8 == 0 && cand.blur_px == 0 {
            continue;
        }
        if !blocker_obstructs_output(cand.rect, caps.output_size) {
            continue;
        }
        if !is_candidate_overlay_promotable(cand, caps.output_size) {
            return MultiPlaneScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(cand.kind),
            };
        }
        to_promote.push(*cand);
    }

    // Reject duplicate `panel_id` entries so two hardware overlay planes can never alias one panel.
    for (idx, cand) in to_promote.iter().enumerate() {
        if to_promote[..idx]
            .iter()
            .any(|prev| prev.panel_id == cand.panel_id)
        {
            return MultiPlaneScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(cand.kind),
            };
        }
    }

    // Match every promotable overlay to a distinct compatible hardware overlay plane.
    let overlays = match assign_overlay_planes(overlay_planes, &to_promote) {
        Ok(assignments) => assignments,
        Err(kind) => {
            return MultiPlaneScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(kind),
            };
        }
    };

    // 3. Evaluate top-most primary plane candidate surface.
    match evaluate_primary_candidate(caps, candidates) {
        Ok((window_id, buffer_id, format, wants_async_flip)) => {
            let allow_async_flip =
                should_allow_async_flip(caps, wants_async_flip, !overlays.is_empty());
            MultiPlaneScanoutDecision::DirectScanout {
                window_id,
                buffer_id,
                format,
                overlays,
                allow_async_flip,
            }
        }
        Err(reason) => MultiPlaneScanoutDecision::Composite { reason },
    }
}

/// Determines whether a primary-plane Direct Scanout frame may use an asynchronous tearing flip.
///
/// Async flips are only permitted when:
/// - the output driver advertises async page-flip support (`caps.supports_async_flip`),
/// - no hardware overlay planes are promoted on the same commit (which conflict with KMS
///   `DRM_MODE_PAGE_FLIP_ASYNC`), and
/// - `caps.tearing_policy` is [`TearingPolicy::Always`], or [`TearingPolicy::Fullscreen`] while
///   the client surface committed `wp_tearing_control_v1::PresentationHint::Async`.
#[must_use]
const fn should_allow_async_flip(
    caps: &OutputScanoutCaps,
    wants_async_flip: bool,
    has_promoted_overlays: bool,
) -> bool {
    if !caps.supports_async_flip || has_promoted_overlays {
        return false;
    }
    match caps.tearing_policy {
        TearingPolicy::Off => false,
        TearingPolicy::Fullscreen => wants_async_flip,
        TearingPolicy::Always => true,
    }
}

/// Evaluates global Direct Scanout blockers shared by single-plane and multi-plane evaluators.
fn evaluate_global_blockers(
    caps: &OutputScanoutCaps,
    blockers: &[OverlayBlocker],
) -> Option<DirectScanoutFallbackReason> {
    if blockers
        .iter()
        .any(|b| b.visible && b.kind == OverlayBlockerKind::CaptureInProgress)
    {
        return Some(DirectScanoutFallbackReason::CaptureInProgress);
    }

    if caps.has_ctm_color_override {
        return Some(DirectScanoutFallbackReason::ColorTransformRequiresComposite);
    }

    if !caps.has_hardware_cursor
        && blockers.iter().any(|b| {
            b.visible
                && b.kind == OverlayBlockerKind::SoftwareCursor
                && b.opacity_u8 > 0
                && blocker_obstructs_output(b.rect, caps.output_size)
        })
    {
        return Some(DirectScanoutFallbackReason::SoftwareCursorActive);
    }

    None
}

/// Evaluates top-most client surface eligibility for KMS primary-plane Direct Scanout.
fn evaluate_primary_candidate(
    caps: &OutputScanoutCaps,
    candidates: &[ScanoutCandidateSurface],
) -> Result<(WindowId, u64, ScanoutFormatModifier, bool), DirectScanoutFallbackReason> {
    let Some(candidate) = candidates.last() else {
        return Err(DirectScanoutFallbackReason::NoCandidate);
    };

    if !covers_output_exact_for_scale(candidate.rect, caps.output_size, caps.scale, caps.transform)
    {
        return Err(DirectScanoutFallbackReason::NotFullscreen);
    }

    if !(caps.scale.is_finite()
        && caps.scale > 0.0
        && candidate.scale.is_finite()
        && (candidate.scale - 1.0).abs() < TRANSFORM_EPSILON
        && candidate.rotation.is_finite()
        && candidate.rotation.abs() < TRANSFORM_EPSILON
        && candidate.buffer_transform == caps.transform)
    {
        return Err(DirectScanoutFallbackReason::TransformMismatch);
    }

    if !(candidate.opacity.is_finite()
        && candidate.opacity >= OPACITY_OPAQUE_THRESHOLD
        && candidate.opacity <= 1.0 + TRANSFORM_EPSILON
        && candidate.is_opaque)
    {
        return Err(DirectScanoutFallbackReason::NotOpaque);
    }

    if candidate.has_ssd {
        return Err(DirectScanoutFallbackReason::HasSsd);
    }

    if candidate.has_subsurfaces_or_popups {
        return Err(DirectScanoutFallbackReason::HasPopupOrSubsurface);
    }

    if candidate.has_active_animation_or_crossfade {
        return Err(DirectScanoutFallbackReason::ActiveAnimationOrCrossfade);
    }

    if candidate.requires_explicit_sync && !caps.supports_explicit_sync {
        return Err(DirectScanoutFallbackReason::ExplicitSyncUnavailable);
    }

    let format = candidate.format_modifier();
    if !caps.supports_format(format) {
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }

    Ok((
        candidate.window_id,
        candidate.buffer_id,
        format,
        candidate.wants_async_flip,
    ))
}

const fn is_promotable_overlay_kind(kind: OverlayBlockerKind) -> bool {
    matches!(
        kind,
        OverlayBlockerKind::HudOrOsd | OverlayBlockerKind::NotificationToast
    )
}

fn is_candidate_overlay_promotable(
    candidate: &OverlayPromotionCandidate,
    output_size: Size,
) -> bool {
    is_promotable_overlay_kind(candidate.kind)
        && candidate.blur_px == 0
        && candidate.opacity_u8 == u8::MAX
        && candidate.has_dmabuf
        && rect_in_bounds_non_empty(candidate.rect, output_size)
}

fn find_matching_promotion_candidate(
    blocker: &OverlayBlocker,
    candidates: &[OverlayPromotionCandidate],
    used: &[bool],
) -> Option<usize> {
    // Prefer an exact metadata + geometry match first, then fall back to kind + geometry.
    if let Some(idx) = candidates.iter().enumerate().position(|(idx, cand)| {
        !used[idx]
            && cand.kind == blocker.kind
            && cand.blur_px == blocker.blur_px
            && cand.opacity_u8 == blocker.opacity_u8
            && rects_approx_equal(cand.rect, blocker.rect)
    }) {
        return Some(idx);
    }
    candidates.iter().enumerate().position(|(idx, cand)| {
        !used[idx] && cand.kind == blocker.kind && rects_approx_equal(cand.rect, blocker.rect)
    })
}

/// Assigns each promotable overlay candidate to a distinct compatible hardware overlay plane using
/// deterministic augmenting-path bipartite matching.
fn assign_overlay_planes(
    overlay_planes: &[OverlayPlaneCaps],
    to_promote: &[OverlayPromotionCandidate],
) -> Result<Vec<OverlayPlaneAssignment>, OverlayBlockerKind> {
    if to_promote.is_empty() {
        return Ok(Vec::new());
    }

    // Deduplicate overlay planes by `plane_index` while preserving caller order so no two
    // assignments can ever target the same hardware plane index.
    let mut unique_planes: Vec<&OverlayPlaneCaps> = Vec::with_capacity(overlay_planes.len());
    for plane in overlay_planes {
        if !unique_planes
            .iter()
            .any(|existing| existing.plane_index == plane.plane_index)
        {
            unique_planes.push(plane);
        }
    }

    let mut matched_overlay_for_plane: Vec<Option<usize>> = vec![None; unique_planes.len()];
    let mut matched_plane_for_overlay: Vec<Option<usize>> = vec![None; to_promote.len()];

    for (overlay_idx, overlay) in to_promote.iter().enumerate() {
        let mut visited_planes = vec![false; unique_planes.len()];
        if !augment_overlay_match(
            overlay_idx,
            to_promote,
            &unique_planes,
            &mut visited_planes,
            &mut matched_overlay_for_plane,
            &mut matched_plane_for_overlay,
        ) {
            return Err(overlay.kind);
        }
    }

    let mut assignments = Vec::with_capacity(to_promote.len());
    for (overlay_idx, overlay) in to_promote.iter().enumerate() {
        let Some(plane_slot) = matched_plane_for_overlay[overlay_idx] else {
            return Err(overlay.kind);
        };
        assignments.push(OverlayPlaneAssignment {
            plane_index: unique_planes[plane_slot].plane_index,
            panel_id: overlay.panel_id,
            dst_rect: overlay.rect,
            format: overlay.format,
        });
    }
    Ok(assignments)
}

fn augment_overlay_match(
    overlay_idx: usize,
    to_promote: &[OverlayPromotionCandidate],
    planes: &[&OverlayPlaneCaps],
    visited_planes: &mut [bool],
    matched_overlay_for_plane: &mut [Option<usize>],
    matched_plane_for_overlay: &mut [Option<usize>],
) -> bool {
    let overlay = &to_promote[overlay_idx];
    // First pass: claim the earliest free compatible plane directly to preserve deterministic
    // plane ordering across frames.
    for (plane_idx, plane) in planes.iter().enumerate() {
        if visited_planes[plane_idx] || matched_overlay_for_plane[plane_idx].is_some() {
            continue;
        }
        if plane.supports_alpha && plane.supports_format(overlay.format) {
            visited_planes[plane_idx] = true;
            matched_overlay_for_plane[plane_idx] = Some(overlay_idx);
            matched_plane_for_overlay[overlay_idx] = Some(plane_idx);
            return true;
        }
    }
    // Second pass: attempt augmenting-path reassignment when heterogeneous plane formats require
    // moving an earlier overlay to another compatible plane.
    for (plane_idx, plane) in planes.iter().enumerate() {
        if visited_planes[plane_idx] {
            continue;
        }
        if !plane.supports_alpha || !plane.supports_format(overlay.format) {
            continue;
        }
        visited_planes[plane_idx] = true;
        if let Some(prev_overlay) = matched_overlay_for_plane[plane_idx]
            && augment_overlay_match(
                prev_overlay,
                to_promote,
                planes,
                visited_planes,
                matched_overlay_for_plane,
                matched_plane_for_overlay,
            )
        {
            matched_overlay_for_plane[plane_idx] = Some(overlay_idx);
            matched_plane_for_overlay[overlay_idx] = Some(plane_idx);
            return true;
        }
    }
    false
}

/// Returns the maximum positional/dimensional deviation (in physical pixels) tolerated for exact
/// fullscreen output coverage at `output_scale`.
///
/// For integer scales (`1.0`, `2.0`, `3.0`, …) or invalid scales, returns the strict half-pixel
/// tolerance (`0.5 px`). For fractional scales (e.g. `1.25`, `1.5`, `1.75`), integer logical
/// window dimensions (`round(physical / scale)`) mapped back into physical space via
/// `logical * scale` can legitimately differ from the physical mode by up to `0.5 * scale` px
/// while a `wp_viewport` client presents a native physical buffer; expanding the dimension
/// tolerance to `max(0.5, 0.5 * scale + 1e-3)` accepts exact rounded fullscreen geometries while
/// still rejecting surfaces that are at least 1 logical pixel short.
#[must_use]
pub fn fullscreen_tolerance_for_scale(output_scale: f32) -> f32 {
    if !output_scale.is_finite() || output_scale <= 0.0 {
        return FULLSCREEN_TOLERANCE_PX;
    }
    let is_integer_scale = (output_scale - output_scale.round()).abs() < TRANSFORM_EPSILON;
    if is_integer_scale {
        FULLSCREEN_TOLERANCE_PX
    } else {
        (0.5 * output_scale + 1e-3).max(FULLSCREEN_TOLERANCE_PX)
    }
}

/// Returns `true` if `rect` matches `(0, 0, output_size.width, output_size.height)` within
/// [`FULLSCREEN_TOLERANCE_PX`] at origin for [`OutputTransform::Normal`] (or
/// [`fullscreen_tolerance_for_scale`] at origin for rotated/flipped transforms, where `pw - scaled`
/// can shift origin by up to `0.5 * scale` px on rounded fractional modes) and
/// [`fullscreen_tolerance_for_scale`] across dimensions and right/bottom edges. Non-finite
/// coordinates or non-positive outputs always return `false`.
fn covers_output_exact_for_scale(
    rect: Rect,
    output_size: Size,
    output_scale: f32,
    transform: OutputTransform,
) -> bool {
    if output_size.width <= 0 || output_size.height <= 0 {
        return false;
    }
    let out_w = output_size.width as f32;
    let out_h = output_size.height as f32;
    let size_tol = fullscreen_tolerance_for_scale(output_scale);
    let origin_tol = if transform == OutputTransform::Normal {
        FULLSCREEN_TOLERANCE_PX
    } else {
        size_tol
    };
    rect.x.abs() < origin_tol
        && rect.y.abs() < origin_tol
        && (rect.width - out_w).abs() < size_tol
        && (rect.height - out_h).abs() < size_tol
        && (rect.x + rect.width - out_w).abs() < size_tol
        && (rect.y + rect.height - out_h).abs() < size_tol
}

/// Returns `true` if all four components of `rect` are finite.
const fn rect_is_finite(rect: Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.height.is_finite()
}

/// Returns `true` if `rect` is finite, has positive width/height, and lies completely within
/// `[0..output_size.width, 0..output_size.height]`.
fn rect_in_bounds_non_empty(rect: Rect, output_size: Size) -> bool {
    if output_size.width <= 0 || output_size.height <= 0 || !rect_is_finite(rect) {
        return false;
    }
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return false;
    }
    let out_w = output_size.width as f32;
    let out_h = output_size.height as f32;
    rect.x >= 0.0 && rect.y >= 0.0 && rect.x + rect.width <= out_w && rect.y + rect.height <= out_h
}

/// Returns `true` if two finite rectangles match within [`FULLSCREEN_TOLERANCE_PX`] on all edges.
fn rects_approx_equal(a: Rect, b: Rect) -> bool {
    rect_is_finite(a)
        && rect_is_finite(b)
        && (a.x - b.x).abs() < FULLSCREEN_TOLERANCE_PX
        && (a.y - b.y).abs() < FULLSCREEN_TOLERANCE_PX
        && (a.width - b.width).abs() < FULLSCREEN_TOLERANCE_PX
        && (a.height - b.height).abs() < FULLSCREEN_TOLERANCE_PX
}

/// Returns `true` if a blocker rectangle obstructs an output of `output_size`.
///
/// When `output_size` has valid positive dimensions, any non-finite blocker coordinate is treated
/// conservatively as obstructing so invalid bounds fail closed to GPU compositing.
fn blocker_obstructs_output(blocker_rect: Rect, output_size: Size) -> bool {
    if output_size.width <= 0 || output_size.height <= 0 {
        return false;
    }
    if !rect_is_finite(blocker_rect) {
        return true;
    }
    let output_rect = Rect::new(
        0.0,
        0.0,
        output_size.width as f32,
        output_size.height as f32,
    );
    rects_intersect(blocker_rect, output_rect)
}

/// Returns `true` if two finite axis-aligned half-open rectangles have non-empty area overlap.
fn rects_intersect(a: Rect, b: Rect) -> bool {
    if !rect_is_finite(a) || !rect_is_finite(b) {
        return false;
    }
    if a.width <= 0.0 || a.height <= 0.0 || b.width <= 0.0 || b.height <= 0.0 {
        return false;
    }
    let a_right = a.x + a.width;
    let a_bottom = a.y + a.height;
    let b_right = b.x + b.width;
    let b_bottom = b.y + b.height;
    a.x < b_right && a_right > b.x && a.y < b_bottom && a_bottom > b.y
}

#[cfg(test)]
mod tests {
    use kylver_core::{Rect, Size, WindowId};

    use super::{
        DirectScanoutDecision, DirectScanoutFallbackReason, DirectScanoutStats,
        HardwareCursorCandidate, HardwareCursorCaps, MultiPlaneScanoutDecision, OutputScanoutCaps,
        OutputTransform, OverlayBlocker, OverlayBlockerKind, OverlayPlaneAssignment,
        OverlayPlaneCaps, OverlayPromotionCandidate, ScanoutCandidateSurface,
        ScanoutFormatModifier, TearingPolicy, evaluate_direct_scanout, evaluate_hardware_cursor,
        evaluate_multi_plane_scanout,
    };
    use crate::device::DrmFormatModifier;
    use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR};

    const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
    const MOD_AMD_TILED: u64 = 0x0200_0000_0000_0001;

    fn sample_caps() -> OutputScanoutCaps {
        OutputScanoutCaps {
            output_size: Size::new(1920, 1080),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: vec![
                ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
                ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
                ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, MOD_AMD_TILED),
            ],
            supports_explicit_sync: true,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: TearingPolicy::Off,
        }
    }

    fn fullscreen_game_candidate() -> ScanoutCandidateSurface {
        ScanoutCandidateSurface {
            window_id: WindowId(101),
            buffer_id: 777,
            rect: Rect::new(0.0, 0.0, 1920.0, 1080.0),
            scale: 1.0,
            rotation: 0.0,
            opacity: 1.0,
            is_opaque: true,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: MOD_AMD_TILED,
            buffer_transform: OutputTransform::Normal,
            has_ssd: false,
            has_subsurfaces_or_popups: false,
            has_active_animation_or_crossfade: false,
            requires_explicit_sync: true,
            wants_async_flip: false,
        }
    }

    fn overlay(kind: OverlayBlockerKind, rect: Rect) -> OverlayBlocker {
        OverlayBlocker {
            kind,
            rect,
            visible: true,
            blur_px: 0,
            opacity_u8: 255,
        }
    }

    #[test]
    fn direct_scanout_engages_for_valid_fullscreen_opaque_candidate() {
        let caps = sample_caps();
        let candidate = fullscreen_game_candidate();
        let decision = evaluate_direct_scanout(&caps, &[candidate], &[]);

        assert!(decision.is_direct_scanout());
        assert!(!decision.allow_async_flip());
        assert_eq!(decision.fallback_reason(), None);
        assert_eq!(
            decision,
            DirectScanoutDecision::DirectScanout {
                window_id: WindowId(101),
                buffer_id: 777,
                format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, MOD_AMD_TILED),
                allow_async_flip: false,
            }
        );

        let drm_fmt = DrmFormatModifier {
            fourcc: DRM_FORMAT_ABGR8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        };
        assert_eq!(
            ScanoutFormatModifier::from(drm_fmt),
            ScanoutFormatModifier::from((DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR))
        );
    }

    #[test]
    fn direct_scanout_accepts_subpixel_tolerance_under_half_pixel() {
        let caps = sample_caps();
        let mut candidate = fullscreen_game_candidate();
        candidate.rect = Rect::new(0.25, -0.25, 1919.75, 1080.25);

        assert!(evaluate_direct_scanout(&caps, &[candidate], &[]).is_direct_scanout());

        // Exactly 0.5px off must fail with NotFullscreen.
        let mut edge_x = fullscreen_game_candidate();
        edge_x.rect.x = 0.5;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[edge_x], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::NotFullscreen)
        );

        let mut edge_w = fullscreen_game_candidate();
        edge_w.rect.width = 1919.5;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[edge_w], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::NotFullscreen)
        );

        // Opposite-sign drift accumulates past 0.5px on the right/bottom edge and must fail.
        let mut right_edge_drift = fullscreen_game_candidate();
        right_edge_drift.rect = Rect::new(-0.4, 0.0, 1919.6, 1080.0);
        assert_eq!(
            evaluate_direct_scanout(&caps, &[right_edge_drift], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::NotFullscreen)
        );

        let mut bottom_edge_drift = fullscreen_game_candidate();
        bottom_edge_drift.rect = Rect::new(0.0, 0.4, 1920.0, 1080.4);
        assert_eq!(
            evaluate_direct_scanout(&caps, &[bottom_edge_drift], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::NotFullscreen)
        );
    }

    #[test]
    fn direct_scanout_rejects_no_candidate() {
        let caps = sample_caps();
        let decision = evaluate_direct_scanout(&caps, &[], &[]);
        assert!(!decision.is_direct_scanout());
        assert_eq!(
            decision,
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::NoCandidate,
            }
        );
    }

    #[test]
    fn direct_scanout_rejects_not_fullscreen_and_invalid_geometry() {
        let caps = sample_caps();

        let mut windowed = fullscreen_game_candidate();
        windowed.rect = Rect::new(100.0, 50.0, 1280.0, 720.0);
        assert_eq!(
            evaluate_direct_scanout(&caps, &[windowed], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::NotFullscreen)
        );

        let mut nan_rect = fullscreen_game_candidate();
        nan_rect.rect.width = f32::NAN;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[nan_rect], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::NotFullscreen)
        );

        for invalid_size in [
            Size::new(0, 1080),
            Size::new(1920, 0),
            Size::new(-1920, 1080),
            Size::new(1920, -1080),
        ] {
            let mut invalid_out = sample_caps();
            invalid_out.output_size = invalid_size;
            assert_eq!(
                evaluate_direct_scanout(&invalid_out, &[fullscreen_game_candidate()], &[])
                    .fallback_reason(),
                Some(DirectScanoutFallbackReason::NotFullscreen)
            );
        }
    }

    #[test]
    fn direct_scanout_rejects_not_opaque() {
        let caps = sample_caps();

        let mut alpha_surface = fullscreen_game_candidate();
        alpha_surface.is_opaque = false;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[alpha_surface], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::NotOpaque)
        );

        for bad_opacity in [0.998, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.5] {
            let mut bad_candidate = fullscreen_game_candidate();
            bad_candidate.opacity = bad_opacity;
            assert_eq!(
                evaluate_direct_scanout(&caps, &[bad_candidate], &[]).fallback_reason(),
                Some(DirectScanoutFallbackReason::NotOpaque),
                "opacity {bad_opacity} must fail with NotOpaque"
            );
        }

        // Threshold 0.999 with is_opaque == true passes.
        let mut threshold_ok = fullscreen_game_candidate();
        threshold_ok.opacity = 0.999;
        assert!(evaluate_direct_scanout(&caps, &[threshold_ok], &[]).is_direct_scanout());
    }

    #[test]
    fn direct_scanout_rejects_transform_scale_and_rotation_mismatches() {
        let caps = sample_caps();

        for bad_scale in [1.001, 0.999, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut scaled = fullscreen_game_candidate();
            scaled.scale = bad_scale;
            assert_eq!(
                evaluate_direct_scanout(&caps, &[scaled], &[]).fallback_reason(),
                Some(DirectScanoutFallbackReason::TransformMismatch),
                "candidate scale {bad_scale} must fail with TransformMismatch"
            );
        }

        for bad_rotation in [0.001, -0.001, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut rotated = fullscreen_game_candidate();
            rotated.rotation = bad_rotation;
            assert_eq!(
                evaluate_direct_scanout(&caps, &[rotated], &[]).fallback_reason(),
                Some(DirectScanoutFallbackReason::TransformMismatch),
                "candidate rotation {bad_rotation} must fail with TransformMismatch"
            );
        }

        for bad_output_scale in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -1.0] {
            let mut invalid_scale_caps = sample_caps();
            invalid_scale_caps.scale = bad_output_scale;
            assert_eq!(
                evaluate_direct_scanout(&invalid_scale_caps, &[fullscreen_game_candidate()], &[])
                    .fallback_reason(),
                Some(DirectScanoutFallbackReason::TransformMismatch),
                "output scale {bad_output_scale} must fail with TransformMismatch"
            );
        }

        let mut transform_diff = fullscreen_game_candidate();
        transform_diff.buffer_transform = OutputTransform::Rotate90;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[transform_diff], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::TransformMismatch)
        );

        // Non-normal transforms and fractional positive output scale succeed when matched.
        let mut rotated_caps = sample_caps();
        rotated_caps.scale = 1.5;
        rotated_caps.transform = OutputTransform::Rotate270;
        let mut matching_candidate = fullscreen_game_candidate();
        matching_candidate.buffer_transform = OutputTransform::Rotate270;
        assert!(
            evaluate_direct_scanout(&rotated_caps, &[matching_candidate], &[]).is_direct_scanout()
        );
    }

    #[test]
    fn direct_scanout_rejects_ssd_popups_and_animations() {
        let caps = sample_caps();

        let mut ssd = fullscreen_game_candidate();
        ssd.has_ssd = true;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[ssd], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::HasSsd)
        );

        let mut popup = fullscreen_game_candidate();
        popup.has_subsurfaces_or_popups = true;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[popup], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::HasPopupOrSubsurface)
        );

        let mut animating = fullscreen_game_candidate();
        animating.has_active_animation_or_crossfade = true;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[animating], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::ActiveAnimationOrCrossfade)
        );
    }

    #[test]
    fn direct_scanout_checks_explicit_sync_and_primary_plane_formats() {
        let mut no_sync_caps = sample_caps();
        no_sync_caps.supports_explicit_sync = false;

        let req_sync = fullscreen_game_candidate();
        assert_eq!(
            evaluate_direct_scanout(&no_sync_caps, &[req_sync], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::ExplicitSyncUnavailable)
        );

        // Candidate not requiring explicit sync still engages scanout without explicit sync.
        let mut implicit_candidate = fullscreen_game_candidate();
        implicit_candidate.requires_explicit_sync = false;
        assert!(
            evaluate_direct_scanout(&no_sync_caps, &[implicit_candidate], &[]).is_direct_scanout()
        );

        // Unsupported modifier rejects with UnsupportedFormatOrModifier.
        let caps = sample_caps();
        let mut bad_mod = fullscreen_game_candidate();
        bad_mod.modifier = 0xDEAD_BEEF;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[bad_mod], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::UnsupportedFormatOrModifier)
        );

        // Unsupported FourCC rejects with UnsupportedFormatOrModifier.
        let mut bad_fourcc = fullscreen_game_candidate();
        bad_fourcc.fourcc = DRM_FORMAT_ABGR8888;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[bad_fourcc], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::UnsupportedFormatOrModifier)
        );
    }

    #[test]
    fn direct_scanout_checks_global_capture_and_color_transform_blockers_first() {
        let mut caps = sample_caps();
        let candidate = fullscreen_game_candidate();

        // CaptureInProgress blocks even with empty rect and zero opacity, and takes priority even
        // when no candidates exist.
        let capture_blocker = OverlayBlocker {
            kind: OverlayBlockerKind::CaptureInProgress,
            rect: Rect::default(),
            visible: true,
            blur_px: 0,
            opacity_u8: 0,
        };
        assert_eq!(
            evaluate_direct_scanout(&caps, &[], &[capture_blocker]).fallback_reason(),
            Some(DirectScanoutFallbackReason::CaptureInProgress)
        );

        // Inactive CaptureInProgress does not block scanout.
        let inactive_capture = OverlayBlocker {
            visible: false,
            ..capture_blocker
        };
        assert!(
            evaluate_direct_scanout(&caps, std::slice::from_ref(&candidate), &[inactive_capture])
                .is_direct_scanout()
        );

        // Software color transform override blocks scanout.
        caps.has_ctm_color_override = true;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[candidate], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::ColorTransformRequiresComposite)
        );
    }

    #[test]
    fn direct_scanout_gates_hardware_vs_software_cursor() {
        let mut caps = sample_caps();
        let candidate = fullscreen_game_candidate();
        let cursor = overlay(
            OverlayBlockerKind::SoftwareCursor,
            Rect::new(960.0, 540.0, 24.0, 24.0),
        );

        // Hardware cursor plane active -> cursor does NOT break Direct Scanout.
        caps.has_hardware_cursor = true;
        assert!(
            evaluate_direct_scanout(&caps, std::slice::from_ref(&candidate), &[cursor])
                .is_direct_scanout()
        );

        // Hardware cursor unavailable + visible on-screen cursor -> SoftwareCursorActive.
        caps.has_hardware_cursor = false;
        assert_eq!(
            evaluate_direct_scanout(&caps, std::slice::from_ref(&candidate), &[cursor])
                .fallback_reason(),
            Some(DirectScanoutFallbackReason::SoftwareCursorActive)
        );

        // Hardware cursor unavailable, but cursor hidden / zero-opacity / on another output -> OK.
        let hidden_cursor = OverlayBlocker {
            visible: false,
            ..cursor
        };
        let transparent_cursor = OverlayBlocker {
            opacity_u8: 0,
            ..cursor
        };
        let offscreen_cursor = OverlayBlocker {
            rect: Rect::new(1920.0, 540.0, 24.0, 24.0),
            ..cursor
        };
        assert!(
            evaluate_direct_scanout(
                &caps,
                &[candidate],
                &[hidden_cursor, transparent_cursor, offscreen_cursor],
            )
            .is_direct_scanout()
        );
    }

    #[test]
    fn direct_scanout_blocks_on_each_visible_overlapping_overlay_kind() {
        let caps = sample_caps();
        let candidate = fullscreen_game_candidate();
        let kinds = [
            OverlayBlockerKind::ShellPanel,
            OverlayBlockerKind::NotificationToast,
            OverlayBlockerKind::HudOrOsd,
            OverlayBlockerKind::CaptureOverlay,
            OverlayBlockerKind::BackdropScrim,
            OverlayBlockerKind::ActiveDragOrCrossfade,
        ];

        for kind in kinds {
            let blocker = overlay(kind, Rect::new(0.0, 0.0, 1920.0, 36.0));
            let decision =
                evaluate_direct_scanout(&caps, std::slice::from_ref(&candidate), &[blocker]);
            assert_eq!(
                decision,
                DirectScanoutDecision::Composite {
                    reason: DirectScanoutFallbackReason::ObstructedByOverlay(kind),
                }
            );
        }
    }

    #[test]
    fn hidden_zero_opacity_degenerate_and_offscreen_overlays_do_not_block_scanout() {
        let caps = sample_caps();
        let candidate = fullscreen_game_candidate();
        let non_blocking = [
            // Hidden shell panel
            OverlayBlocker {
                kind: OverlayBlockerKind::ShellPanel,
                rect: Rect::new(0.0, 0.0, 1920.0, 36.0),
                visible: false,
                blur_px: 16,
                opacity_u8: 230,
            },
            // Zero-opacity, unblurred HUD
            OverlayBlocker {
                kind: OverlayBlockerKind::HudOrOsd,
                rect: Rect::new(780.0, 900.0, 360.0, 64.0),
                visible: true,
                blur_px: 0,
                opacity_u8: 0,
            },
            // Zero-width / zero-height notification
            OverlayBlocker {
                kind: OverlayBlockerKind::NotificationToast,
                rect: Rect::new(1500.0, 48.0, 0.0, 80.0),
                visible: true,
                blur_px: 8,
                opacity_u8: 255,
            },
            OverlayBlocker {
                kind: OverlayBlockerKind::NotificationToast,
                rect: Rect::new(1500.0, 48.0, 320.0, 0.0),
                visible: true,
                blur_px: 8,
                opacity_u8: 255,
            },
            // Off-screen on adjacent monitors (touching edges only)
            overlay(
                OverlayBlockerKind::ShellPanel,
                Rect::new(1920.0, 0.0, 1920.0, 36.0),
            ),
            overlay(
                OverlayBlockerKind::ShellPanel,
                Rect::new(-400.0, 0.0, 400.0, 1080.0),
            ),
            overlay(
                OverlayBlockerKind::HudOrOsd,
                Rect::new(200.0, -64.0, 300.0, 64.0),
            ),
            overlay(
                OverlayBlockerKind::HudOrOsd,
                Rect::new(200.0, 1080.0, 300.0, 64.0),
            ),
        ];

        assert!(evaluate_direct_scanout(&caps, &[candidate], &non_blocking).is_direct_scanout());
    }

    #[test]
    fn zero_opacity_frosted_glass_overlay_with_blur_blocks_scanout() {
        let caps = sample_caps();
        let candidate = fullscreen_game_candidate();
        let frosted_hud = OverlayBlocker {
            kind: OverlayBlockerKind::HudOrOsd,
            rect: Rect::new(780.0, 900.0, 360.0, 64.0),
            visible: true,
            blur_px: 12,
            opacity_u8: 0,
        };

        assert_eq!(
            evaluate_direct_scanout(&caps, &[candidate], &[frosted_hud]).fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );
    }

    #[test]
    fn active_drag_or_crossfade_blocks_with_zero_rect_or_zero_opacity() {
        let caps = sample_caps();
        let candidate = fullscreen_game_candidate();

        let zero_rect_drag = OverlayBlocker {
            kind: OverlayBlockerKind::ActiveDragOrCrossfade,
            rect: Rect::default(),
            visible: true,
            blur_px: 0,
            opacity_u8: 0,
        };
        assert_eq!(
            evaluate_direct_scanout(&caps, std::slice::from_ref(&candidate), &[zero_rect_drag])
                .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ActiveDragOrCrossfade
            ))
        );

        let zero_opacity_intersecting = OverlayBlocker {
            kind: OverlayBlockerKind::ActiveDragOrCrossfade,
            rect: Rect::new(200.0, 200.0, 400.0, 300.0),
            visible: true,
            blur_px: 0,
            opacity_u8: 0,
        };
        assert_eq!(
            evaluate_direct_scanout(
                &caps,
                std::slice::from_ref(&candidate),
                &[zero_opacity_intersecting],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ActiveDragOrCrossfade
            ))
        );

        // Inactive or strictly off-screen non-zero ActiveDragOrCrossfade does not block.
        let hidden_drag = OverlayBlocker {
            visible: false,
            ..zero_rect_drag
        };
        let other_monitor_drag = OverlayBlocker {
            rect: Rect::new(1920.0, 0.0, 400.0, 300.0),
            ..zero_opacity_intersecting
        };
        assert!(
            evaluate_direct_scanout(&caps, &[candidate], &[hidden_drag, other_monitor_drag])
                .is_direct_scanout()
        );
    }

    #[test]
    fn non_finite_blocker_rects_fail_closed_to_composite() {
        let mut caps = sample_caps();
        let candidate = fullscreen_game_candidate();

        for bad_rect in [
            Rect::new(f32::NAN, 0.0, 100.0, 100.0),
            Rect::new(0.0, f32::INFINITY, 100.0, 100.0),
            Rect::new(0.0, 0.0, f32::NEG_INFINITY, 100.0),
            Rect::new(0.0, 0.0, 100.0, f32::NAN),
        ] {
            let panel = overlay(OverlayBlockerKind::ShellPanel, bad_rect);
            assert_eq!(
                evaluate_direct_scanout(&caps, std::slice::from_ref(&candidate), &[panel])
                    .fallback_reason(),
                Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::ShellPanel
                ))
            );

            let drag = OverlayBlocker {
                kind: OverlayBlockerKind::ActiveDragOrCrossfade,
                rect: bad_rect,
                visible: true,
                blur_px: 0,
                opacity_u8: 0,
            };
            assert_eq!(
                evaluate_direct_scanout(&caps, std::slice::from_ref(&candidate), &[drag])
                    .fallback_reason(),
                Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::ActiveDragOrCrossfade
                ))
            );
        }

        // SoftwareCursor with non-finite rect fails closed to SoftwareCursorActive when no HW
        // cursor plane is available.
        caps.has_hardware_cursor = false;
        let nan_cursor = overlay(
            OverlayBlockerKind::SoftwareCursor,
            Rect::new(f32::NAN, 540.0, 24.0, 24.0),
        );
        let inf_cursor = overlay(
            OverlayBlockerKind::SoftwareCursor,
            Rect::new(960.0, f32::INFINITY, 24.0, 24.0),
        );
        assert_eq!(
            evaluate_direct_scanout(&caps, std::slice::from_ref(&candidate), &[nan_cursor])
                .fallback_reason(),
            Some(DirectScanoutFallbackReason::SoftwareCursorActive)
        );
        assert_eq!(
            evaluate_direct_scanout(&caps, &[candidate], &[inf_cursor]).fallback_reason(),
            Some(DirectScanoutFallbackReason::SoftwareCursorActive)
        );
    }

    #[test]
    fn direct_scanout_evaluates_topmost_candidate_in_back_to_front_order() {
        let caps = sample_caps();

        let mut background_tiled = fullscreen_game_candidate();
        background_tiled.window_id = WindowId(1);
        background_tiled.rect = Rect::new(16.0, 48.0, 940.0, 1016.0);
        background_tiled.has_ssd = true;

        let fullscreen_game = fullscreen_game_candidate();

        // Fullscreen opaque game on top of tiled desktop window -> engages Direct Scanout.
        let decision = evaluate_direct_scanout(&caps, &[background_tiled, fullscreen_game], &[]);
        assert_eq!(
            decision,
            DirectScanoutDecision::DirectScanout {
                window_id: WindowId(101),
                buffer_id: 777,
                format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, MOD_AMD_TILED),
                allow_async_flip: false,
            }
        );

        // Floating dialog on top of fullscreen game -> falls back with NotFullscreen.
        let mut floating_dialog = fullscreen_game_candidate();
        floating_dialog.window_id = WindowId(202);
        floating_dialog.rect = Rect::new(660.0, 340.0, 600.0, 400.0);
        let obstructed =
            evaluate_direct_scanout(&caps, &[fullscreen_game_candidate(), floating_dialog], &[]);
        assert_eq!(
            obstructed.fallback_reason(),
            Some(DirectScanoutFallbackReason::NotFullscreen)
        );
    }

    #[test]
    fn fullscreen_game_osd_appear_and_hide_lifecycle_and_stats() {
        let caps = sample_caps();
        let game = fullscreen_game_candidate();
        let mut stats = DirectScanoutStats::new();
        assert_eq!(stats.scanout_ratio(), 0.0);
        assert!(!stats.is_currently_scanning_out());

        // Frame 1: Fullscreen game unobstructed -> Direct Scanout engaged.
        let frame_1 = evaluate_direct_scanout(&caps, std::slice::from_ref(&game), &[]);
        stats.record(frame_1);
        assert!(frame_1.is_direct_scanout());
        assert!(stats.is_currently_scanning_out());
        assert_eq!(stats.total_frames, 1);
        assert_eq!(stats.scanout_frames, 1);
        assert_eq!(stats.composite_frames, 0);

        // Frame 2: Volume/brightness OSD appears -> instant fallback to Composite(HudOrOsd).
        let osd_visible = OverlayBlocker {
            kind: OverlayBlockerKind::HudOrOsd,
            rect: Rect::new(820.0, 940.0, 280.0, 56.0),
            visible: true,
            blur_px: 16,
            opacity_u8: 225,
        };
        let frame_2 = evaluate_direct_scanout(&caps, std::slice::from_ref(&game), &[osd_visible]);
        stats.record(frame_2);
        assert_eq!(
            frame_2,
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::HudOrOsd
                ),
            }
        );
        assert!(!stats.is_currently_scanning_out());
        assert_eq!(stats.total_frames, 2);
        assert_eq!(stats.scanout_frames, 1);
        assert_eq!(stats.composite_frames, 1);
        assert!((stats.scanout_ratio() - 0.5).abs() < 1e-9);

        // Frame 3: OSD hides -> instant re-engagement of Direct Scanout.
        let osd_hidden = OverlayBlocker {
            visible: false,
            ..osd_visible
        };
        let frame_3 = evaluate_direct_scanout(&caps, &[game], &[osd_hidden]);
        stats.record(frame_3);
        assert!(frame_3.is_direct_scanout());
        assert!(stats.is_currently_scanning_out());
        assert_eq!(stats.total_frames, 3);
        assert_eq!(stats.scanout_frames, 2);
        assert_eq!(stats.composite_frames, 1);
        assert_eq!(stats.last_decision, Some(frame_3));
        assert!((stats.scanout_ratio() - (2.0 / 3.0)).abs() < 1e-9);

        // Reset clears counters and last_decision.
        stats.reset();
        assert_eq!(stats, DirectScanoutStats::default());
        assert_eq!(stats.scanout_ratio(), 0.0);
        assert!(!stats.is_currently_scanning_out());
    }

    #[test]
    fn fallback_reason_display_covers_all_variants() {
        let reasons = [
            DirectScanoutFallbackReason::NoCandidate,
            DirectScanoutFallbackReason::NotFullscreen,
            DirectScanoutFallbackReason::NotOpaque,
            DirectScanoutFallbackReason::TransformMismatch,
            DirectScanoutFallbackReason::HasSsd,
            DirectScanoutFallbackReason::HasPopupOrSubsurface,
            DirectScanoutFallbackReason::ActiveAnimationOrCrossfade,
            DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::ShellPanel),
            DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::NotificationToast),
            DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::HudOrOsd),
            DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::CaptureOverlay),
            DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::BackdropScrim),
            DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::SoftwareCursor),
            DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::CaptureInProgress),
            DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ActiveDragOrCrossfade,
            ),
            DirectScanoutFallbackReason::SoftwareCursorActive,
            DirectScanoutFallbackReason::CaptureInProgress,
            DirectScanoutFallbackReason::ColorTransformRequiresComposite,
            DirectScanoutFallbackReason::UnsupportedFormatOrModifier,
            DirectScanoutFallbackReason::ExplicitSyncUnavailable,
            DirectScanoutFallbackReason::SessionLocked,
        ];

        for reason in reasons {
            let formatted = reason.to_string();
            assert!(
                !formatted.is_empty(),
                "Display output for {reason:?} must be non-empty"
            );
        }
    }

    fn overlay_plane(plane_index: usize) -> OverlayPlaneCaps {
        OverlayPlaneCaps {
            plane_index,
            formats: vec![
                ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
                ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
            ],
            supports_alpha: true,
        }
    }

    fn hud_promotion(panel_id: u64, rect: Rect) -> OverlayPromotionCandidate {
        OverlayPromotionCandidate {
            panel_id,
            kind: OverlayBlockerKind::HudOrOsd,
            rect,
            blur_px: 0,
            opacity_u8: 255,
            format: ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
            has_dmabuf: true,
        }
    }

    #[test]
    fn hardware_cursor_eligibility_validates_visibility_format_size_and_hotspot() {
        let caps = HardwareCursorCaps {
            max_width: 64,
            max_height: 64,
            supports_argb8888: true,
        };
        let valid = HardwareCursorCandidate {
            width: 16,
            height: 22,
            hotspot_x: 0,
            hotspot_y: 0,
            x: 960,
            y: 540,
            visible: true,
            is_argb8888: true,
        };
        assert!(evaluate_hardware_cursor(&caps, &valid));

        // Exact max bounds with max valid hotspot `(width - 1, height - 1)`.
        let max_valid = HardwareCursorCandidate {
            width: 64,
            height: 64,
            hotspot_x: 63,
            hotspot_y: 63,
            ..valid
        };
        assert!(evaluate_hardware_cursor(&caps, &max_valid));

        // Hidden cursor -> not eligible.
        assert!(!evaluate_hardware_cursor(
            &caps,
            &HardwareCursorCandidate {
                visible: false,
                ..valid
            }
        ));

        // Format mismatch on either caps or cursor -> not eligible.
        assert!(!evaluate_hardware_cursor(
            &HardwareCursorCaps {
                supports_argb8888: false,
                ..caps
            },
            &valid
        ));
        assert!(!evaluate_hardware_cursor(
            &caps,
            &HardwareCursorCandidate {
                is_argb8888: false,
                ..valid
            }
        ));

        // Zero or oversized dimensions -> not eligible.
        for (w, h) in [(0, 22), (16, 0), (65, 22), (16, 65), (128, 128)] {
            assert!(
                !evaluate_hardware_cursor(
                    &caps,
                    &HardwareCursorCandidate {
                        width: w,
                        height: h,
                        ..valid
                    }
                ),
                "dimensions ({w}, {h}) must be rejected"
            );
        }

        // Zero hardware caps -> not eligible.
        assert!(!evaluate_hardware_cursor(
            &HardwareCursorCaps {
                max_width: 0,
                max_height: 64,
                supports_argb8888: true,
            },
            &valid
        ));

        // Negative or out-of-bounds hotspot -> not eligible.
        for (hx, hy) in [(-1, 0), (0, -1), (16, 0), (0, 22), (32, 32)] {
            assert!(
                !evaluate_hardware_cursor(
                    &caps,
                    &HardwareCursorCandidate {
                        hotspot_x: hx,
                        hotspot_y: hy,
                        ..valid
                    }
                ),
                "hotspot ({hx}, {hy}) must be rejected for 16x22 cursor"
            );
        }
    }

    #[test]
    fn multi_plane_scanout_promotes_one_and_two_unblurred_huds_onto_distinct_planes() {
        let caps = sample_caps();
        let game = fullscreen_game_candidate();
        let planes = [overlay_plane(0), overlay_plane(1)];

        // Primary-only when no overlays are active.
        let primary_only =
            evaluate_multi_plane_scanout(&caps, &planes, std::slice::from_ref(&game), &[], &[]);
        assert!(primary_only.is_direct_scanout());
        assert!(!primary_only.is_multi_plane());
        assert_eq!(primary_only.fallback_reason(), None);
        assert_eq!(
            primary_only,
            MultiPlaneScanoutDecision::DirectScanout {
                window_id: WindowId(101),
                buffer_id: 777,
                format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, MOD_AMD_TILED),
                overlays: Vec::new(),
                allow_async_flip: false,
            }
        );

        // 1 unblurred FPS HUD promoted onto overlay plane 0.
        let hud1_rect = Rect::new(24.0, 24.0, 180.0, 42.0);
        let hud1_blocker = overlay(OverlayBlockerKind::HudOrOsd, hud1_rect);
        let hud1_cand = hud_promotion(11, hud1_rect);

        let one_hud = evaluate_multi_plane_scanout(
            &caps,
            &planes,
            std::slice::from_ref(&game),
            &[hud1_blocker],
            &[hud1_cand],
        );
        assert!(one_hud.is_direct_scanout());
        assert!(one_hud.is_multi_plane());
        assert_eq!(
            one_hud,
            MultiPlaneScanoutDecision::DirectScanout {
                window_id: WindowId(101),
                buffer_id: 777,
                format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, MOD_AMD_TILED),
                overlays: vec![OverlayPlaneAssignment {
                    plane_index: 0,
                    panel_id: 11,
                    dst_rect: hud1_rect,
                    format: hud1_cand.format,
                }],
                allow_async_flip: false,
            }
        );

        // 2 overlays (FPS HUD + unblurred notification toast) promoted onto distinct planes 0 & 1.
        let toast_rect = Rect::new(1520.0, 32.0, 360.0, 88.0);
        let toast_blocker = overlay(OverlayBlockerKind::NotificationToast, toast_rect);
        let toast_cand = OverlayPromotionCandidate {
            panel_id: 22,
            kind: OverlayBlockerKind::NotificationToast,
            rect: toast_rect,
            blur_px: 0,
            opacity_u8: u8::MAX,
            format: ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
            has_dmabuf: true,
        };

        let two_overlays = evaluate_multi_plane_scanout(
            &caps,
            &planes,
            &[game],
            &[hud1_blocker, toast_blocker],
            &[hud1_cand, toast_cand],
        );
        assert_eq!(
            two_overlays,
            MultiPlaneScanoutDecision::DirectScanout {
                window_id: WindowId(101),
                buffer_id: 777,
                format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, MOD_AMD_TILED),
                overlays: vec![
                    OverlayPlaneAssignment {
                        plane_index: 0,
                        panel_id: 11,
                        dst_rect: hud1_rect,
                        format: hud1_cand.format,
                    },
                    OverlayPlaneAssignment {
                        plane_index: 1,
                        panel_id: 22,
                        dst_rect: toast_rect,
                        format: toast_cand.format,
                    },
                ],
                allow_async_flip: false,
            }
        );
    }

    #[test]
    fn multi_plane_scanout_fails_closed_on_blur_missing_dmabuf_plane_exhaustion_and_format_mismatch()
     {
        let caps = sample_caps();
        let game = fullscreen_game_candidate();
        let single_plane = [overlay_plane(0)];
        let hud1_rect = Rect::new(24.0, 24.0, 180.0, 42.0);
        let hud2_rect = Rect::new(24.0, 80.0, 220.0, 48.0);

        // 1. Blurred HUD (`blur_px > 0`) must fail closed to Composite.
        let blurred_blocker = OverlayBlocker {
            kind: OverlayBlockerKind::HudOrOsd,
            rect: hud1_rect,
            visible: true,
            blur_px: 12,
            opacity_u8: 230,
        };
        let blurred_cand = OverlayPromotionCandidate {
            blur_px: 12,
            ..hud_promotion(11, hud1_rect)
        };
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &single_plane,
                std::slice::from_ref(&game),
                &[blurred_blocker],
                &[blurred_cand],
            ),
            MultiPlaneScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::HudOrOsd
                ),
            }
        );

        // 2. Missing DMA-BUF (`has_dmabuf == false`) fails closed to Composite.
        let hud1_blocker = overlay(OverlayBlockerKind::HudOrOsd, hud1_rect);
        let no_dmabuf_cand = OverlayPromotionCandidate {
            has_dmabuf: false,
            ..hud_promotion(11, hud1_rect)
        };
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &single_plane,
                std::slice::from_ref(&game),
                &[hud1_blocker],
                &[no_dmabuf_cand],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );

        // 3. Plane-count exhaustion (2 active HUDs, only 1 overlay plane) fails closed.
        let hud2_blocker = overlay(OverlayBlockerKind::HudOrOsd, hud2_rect);
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &single_plane,
                std::slice::from_ref(&game),
                &[hud1_blocker, hud2_blocker],
                &[hud_promotion(11, hud1_rect), hud_promotion(12, hud2_rect)],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );

        // 4. Format/modifier mismatch fails closed.
        let bad_fmt_cand = OverlayPromotionCandidate {
            format: ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, MOD_AMD_TILED),
            ..hud_promotion(11, hud1_rect)
        };
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &single_plane,
                std::slice::from_ref(&game),
                &[hud1_blocker],
                &[bad_fmt_cand],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );

        // 5. Overlay plane without alpha blending support fails closed.
        let opaque_only_plane = [OverlayPlaneCaps {
            supports_alpha: false,
            ..overlay_plane(0)
        }];
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &opaque_only_plane,
                std::slice::from_ref(&game),
                &[hud1_blocker],
                &[hud_promotion(11, hud1_rect)],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );

        // 6. Non-promotable blocker (e.g. StartMenu / ShellPanel) alongside valid HUD fails closed.
        let start_menu = overlay(
            OverlayBlockerKind::ShellPanel,
            Rect::new(16.0, 500.0, 420.0, 520.0),
        );
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &[overlay_plane(0), overlay_plane(1)],
                std::slice::from_ref(&game),
                &[hud1_blocker, start_menu],
                &[hud_promotion(11, hud1_rect)],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ShellPanel
            ))
        );

        // 7. Out-of-bounds HUD rect (extending past output edge) fails closed.
        let oob_rect = Rect::new(1800.0, 24.0, 200.0, 48.0);
        let oob_blocker = overlay(OverlayBlockerKind::HudOrOsd, oob_rect);
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &single_plane,
                &[game],
                &[oob_blocker],
                &[hud_promotion(11, oob_rect)],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );
    }

    #[test]
    fn multi_plane_scanout_matches_heterogeneous_plane_formats_and_updates_stats() {
        let caps = sample_caps();
        let game = fullscreen_game_candidate();
        // Plane 0 supports both ARGB8888 and ABGR8888; Plane 1 supports only ARGB8888.
        let planes = [
            OverlayPlaneCaps {
                plane_index: 0,
                formats: vec![
                    ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
                    ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
                ],
                supports_alpha: true,
            },
            OverlayPlaneCaps {
                plane_index: 1,
                formats: vec![ScanoutFormatModifier::new(
                    DRM_FORMAT_ARGB8888,
                    DRM_FORMAT_MOD_LINEAR,
                )],
                supports_alpha: true,
            },
        ];

        let argb_rect = Rect::new(20.0, 20.0, 160.0, 40.0);
        let abgr_rect = Rect::new(1600.0, 20.0, 280.0, 64.0);
        let argb_cand = OverlayPromotionCandidate {
            panel_id: 1,
            kind: OverlayBlockerKind::HudOrOsd,
            rect: argb_rect,
            blur_px: 0,
            opacity_u8: 255,
            format: ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
            has_dmabuf: true,
        };
        let abgr_cand = OverlayPromotionCandidate {
            panel_id: 2,
            kind: OverlayBlockerKind::NotificationToast,
            rect: abgr_rect,
            blur_px: 0,
            opacity_u8: 255,
            format: ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
            has_dmabuf: true,
        };

        let mut stats = DirectScanoutStats::new();

        // Frame 1: Primary-only scanout -> increments scanout_frames, NOT multi_plane_overlay_frames.
        let f1 =
            evaluate_multi_plane_scanout(&caps, &planes, std::slice::from_ref(&game), &[], &[]);
        stats.record_multi_plane(&f1);
        assert_eq!(stats.total_frames, 1);
        assert_eq!(stats.scanout_frames, 1);
        assert_eq!(stats.multi_plane_overlay_frames, 0);
        assert_eq!(stats.composite_frames, 0);

        // Frame 2: Heterogeneous 2-plane match succeeds (argb -> plane 1, abgr -> plane 0).
        let f2 = evaluate_multi_plane_scanout(
            &caps,
            &planes,
            std::slice::from_ref(&game),
            &[
                overlay(OverlayBlockerKind::HudOrOsd, argb_rect),
                overlay(OverlayBlockerKind::NotificationToast, abgr_rect),
            ],
            &[argb_cand, abgr_cand],
        );
        stats.record_multi_plane(&f2);
        assert!(f2.is_multi_plane());
        assert_eq!(
            f2,
            MultiPlaneScanoutDecision::DirectScanout {
                window_id: WindowId(101),
                buffer_id: 777,
                format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, MOD_AMD_TILED),
                overlays: vec![
                    OverlayPlaneAssignment {
                        plane_index: 1,
                        panel_id: 1,
                        dst_rect: argb_rect,
                        format: argb_cand.format,
                    },
                    OverlayPlaneAssignment {
                        plane_index: 0,
                        panel_id: 2,
                        dst_rect: abgr_rect,
                        format: abgr_cand.format,
                    },
                ],
                allow_async_flip: false,
            }
        );
        assert_eq!(stats.total_frames, 2);
        assert_eq!(stats.scanout_frames, 2);
        assert_eq!(stats.multi_plane_overlay_frames, 1);
        assert_eq!(stats.composite_frames, 0);

        // Frame 3: Fallback to composite.
        let f3 = evaluate_multi_plane_scanout(
            &caps,
            &planes,
            &[game],
            &[overlay(
                OverlayBlockerKind::BackdropScrim,
                Rect::new(0.0, 0.0, 1920.0, 1080.0),
            )],
            &[],
        );
        stats.record_multi_plane(&f3);
        assert_eq!(stats.total_frames, 3);
        assert_eq!(stats.scanout_frames, 2);
        assert_eq!(stats.multi_plane_overlay_frames, 1);
        assert_eq!(stats.composite_frames, 1);
        assert!(!stats.is_currently_scanning_out());

        stats.reset();
        assert_eq!(stats.multi_plane_overlay_frames, 0);
        assert_eq!(stats, DirectScanoutStats::default());
    }

    #[test]
    fn multi_plane_scanout_rejects_duplicate_panel_id_unmatched_blockers_translucent_and_invalid_rects()
     {
        let caps = sample_caps();
        let game = fullscreen_game_candidate();
        let planes = [overlay_plane(0), overlay_plane(1)];
        let hud1_rect = Rect::new(24.0, 24.0, 180.0, 42.0);
        let hud2_rect = Rect::new(24.0, 96.0, 200.0, 42.0);

        // 1. Duplicate panel_id across two overlays must fail closed to Composite.
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &planes,
                std::slice::from_ref(&game),
                &[
                    overlay(OverlayBlockerKind::HudOrOsd, hud1_rect),
                    overlay(OverlayBlockerKind::HudOrOsd, hud2_rect),
                ],
                &[hud_promotion(77, hud1_rect), hud_promotion(77, hud2_rect)],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );

        // 2. Unmatched visible HUD blocker (missing candidate) fails closed.
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &planes,
                std::slice::from_ref(&game),
                &[overlay(OverlayBlockerKind::HudOrOsd, hud1_rect)],
                &[],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );

        // 3. Mismatched-rect candidate fails closed.
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &planes,
                std::slice::from_ref(&game),
                &[overlay(OverlayBlockerKind::HudOrOsd, hud1_rect)],
                &[hud_promotion(11, hud2_rect)],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );

        // 4. Whole-panel translucent opacity (`opacity_u8 < 255`) fails closed.
        let translucent_blocker = OverlayBlocker {
            kind: OverlayBlockerKind::HudOrOsd,
            rect: hud1_rect,
            visible: true,
            blur_px: 0,
            opacity_u8: 220,
        };
        let translucent_cand = OverlayPromotionCandidate {
            opacity_u8: 220,
            ..hud_promotion(11, hud1_rect)
        };
        assert_eq!(
            evaluate_multi_plane_scanout(
                &caps,
                &planes,
                std::slice::from_ref(&game),
                &[translucent_blocker],
                &[translucent_cand],
            )
            .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );

        // 5. Negative-origin and non-finite `dst_rect` fail closed.
        for bad_rect in [
            Rect::new(-10.0, 24.0, 180.0, 42.0),
            Rect::new(24.0, -4.0, 180.0, 42.0),
            Rect::new(f32::NAN, 24.0, 180.0, 42.0),
            Rect::new(24.0, f32::INFINITY, 180.0, 42.0),
        ] {
            let bad_blocker = overlay(OverlayBlockerKind::HudOrOsd, bad_rect);
            let bad_cand = hud_promotion(11, bad_rect);
            assert_eq!(
                evaluate_multi_plane_scanout(
                    &caps,
                    &planes,
                    std::slice::from_ref(&game),
                    &[bad_blocker],
                    &[bad_cand],
                )
                .fallback_reason(),
                Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::HudOrOsd
                )),
                "invalid dst_rect {bad_rect:?} must fail closed"
            );
        }
    }

    #[test]
    fn direct_scanout_stats_record_fallback_reclassifies_single_and_multi_plane_frames() {
        let caps = sample_caps();
        let game = fullscreen_game_candidate();
        let planes = [overlay_plane(0)];
        let hud_rect = Rect::new(24.0, 24.0, 180.0, 42.0);
        let mut stats = DirectScanoutStats::new();

        // Multi-plane Direct Scanout frame followed by runtime fallback must decrement both
        // `scanout_frames` and `multi_plane_overlay_frames` without double-counting `total_frames`.
        let multi = evaluate_multi_plane_scanout(
            &caps,
            &planes,
            std::slice::from_ref(&game),
            &[overlay(OverlayBlockerKind::HudOrOsd, hud_rect)],
            &[hud_promotion(11, hud_rect)],
        );
        stats.record_multi_plane(&multi);
        assert_eq!(stats.total_frames, 1);
        assert_eq!(stats.scanout_frames, 1);
        assert_eq!(stats.multi_plane_overlay_frames, 1);
        assert_eq!(stats.composite_frames, 0);

        stats.record_fallback(DirectScanoutFallbackReason::ObstructedByOverlay(
            OverlayBlockerKind::HudOrOsd,
        ));
        assert_eq!(stats.total_frames, 1);
        assert_eq!(stats.scanout_frames, 0);
        assert_eq!(stats.multi_plane_overlay_frames, 0);
        assert_eq!(stats.composite_frames, 1);
        assert!(!stats.is_currently_scanning_out());

        // Single-plane Direct Scanout frame followed by runtime fallback must leave a prior
        // successful multi-plane count untouched.
        stats.record_multi_plane(&multi);
        let single =
            evaluate_multi_plane_scanout(&caps, &planes, std::slice::from_ref(&game), &[], &[]);
        stats.record_multi_plane(&single);
        assert_eq!(stats.total_frames, 3);
        assert_eq!(stats.scanout_frames, 2);
        assert_eq!(stats.multi_plane_overlay_frames, 1);

        stats.record_fallback(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
        assert_eq!(stats.total_frames, 3);
        assert_eq!(stats.scanout_frames, 1);
        assert_eq!(stats.multi_plane_overlay_frames, 1);
        assert_eq!(stats.composite_frames, 2);
    }

    #[test]
    fn direct_scanout_fractional_scale_tolerance_accepts_rounded_wp_viewport_and_rejects_short() {
        // 2560x1440 @ 1.5x -> logical 1707x960 -> scaled back to physical 2560.5x1440.0.
        let mut caps = sample_caps();
        caps.output_size = Size::new(2560, 1440);
        caps.scale = 1.5;

        let mut exact_rounded = fullscreen_game_candidate();
        exact_rounded.rect = Rect::new(0.0, 0.0, 1707.0 * 1.5, 960.0 * 1.5);
        assert!(
            evaluate_direct_scanout(&caps, &[exact_rounded], &[]).is_direct_scanout(),
            "2560x1440 @ 1.5x rounded logical fullscreen (2560.5x1440) must pass Direct Scanout"
        );

        // One logical pixel narrower (1706 * 1.5 = 2559.0, delta = 1.0 > 0.751) must fail.
        let mut one_logical_px_short = fullscreen_game_candidate();
        one_logical_px_short.rect = Rect::new(0.0, 0.0, 1706.0 * 1.5, 960.0 * 1.5);
        assert_eq!(
            evaluate_direct_scanout(&caps, &[one_logical_px_short], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::NotFullscreen)
        );

        // 3840x2160 @ 1.75x -> logical 2194x1234 -> 3839.5x2159.5 (delta = 0.5 < 0.876).
        caps.output_size = Size::new(3840, 2160);
        caps.scale = 1.75;
        let mut uhd_175 = fullscreen_game_candidate();
        uhd_175.rect = Rect::new(0.0, 0.0, 2194.0 * 1.75, 1234.0 * 1.75);
        assert!(
            evaluate_direct_scanout(&caps, &[uhd_175], &[]).is_direct_scanout(),
            "3840x2160 @ 1.75x rounded logical fullscreen must pass Direct Scanout"
        );

        // 1366x768 @ 1.25x -> logical 1093x614 -> 1366.25x767.5 (delta <= 0.5 < 0.626).
        caps.output_size = Size::new(1366, 768);
        caps.scale = 1.25;
        let mut hd_125 = fullscreen_game_candidate();
        hd_125.rect = Rect::new(0.0, 0.0, 1093.0 * 1.25, 614.0 * 1.25);
        assert!(
            evaluate_direct_scanout(&caps, &[hd_125], &[]).is_direct_scanout(),
            "1366x768 @ 1.25x rounded logical fullscreen must pass Direct Scanout"
        );

        // Integer scale 2.0x must still enforce strict 0.5px tolerance (1919.5 fails).
        let mut int_caps = sample_caps();
        int_caps.scale = 2.0;
        let mut half_px_short = fullscreen_game_candidate();
        half_px_short.rect = Rect::new(0.0, 0.0, 1919.5, 1080.0);
        assert_eq!(
            evaluate_direct_scanout(&int_caps, &[half_px_short], &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::NotFullscreen)
        );
    }

    #[test]
    fn direct_scanout_checks_ctm_override_and_all_eight_output_transforms() {
        let all_transforms = [
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
            OutputTransform::Flipped,
            OutputTransform::Flipped90,
            OutputTransform::Flipped180,
            OutputTransform::Flipped270,
        ];

        for transform in all_transforms {
            let mut caps = sample_caps();
            caps.scale = 1.5;
            caps.transform = transform;
            let mut cand = fullscreen_game_candidate();
            cand.buffer_transform = transform;
            assert!(
                evaluate_direct_scanout(&caps, std::slice::from_ref(&cand), &[])
                    .is_direct_scanout(),
                "matching transform {transform:?} at 1.5x scale must allow Direct Scanout"
            );

            // Software CTM override forces compositing even when scale/transform match.
            caps.has_ctm_color_override = true;
            assert_eq!(
                evaluate_direct_scanout(&caps, &[cand], &[]).fallback_reason(),
                Some(DirectScanoutFallbackReason::ColorTransformRequiresComposite),
                "has_ctm_color_override must force Composite for {transform:?}"
            );
        }

        assert!(!OutputTransform::Normal.swaps_axes());
        assert!(OutputTransform::Rotate90.swaps_axes());
        assert!(!OutputTransform::Rotate180.swaps_axes());
        assert!(OutputTransform::Rotate270.swaps_axes());
        assert!(!OutputTransform::Flipped.swaps_axes());
        assert!(OutputTransform::Flipped90.swaps_axes());
        assert!(!OutputTransform::Flipped180.swaps_axes());
        assert!(OutputTransform::Flipped270.swaps_axes());

        assert_eq!(
            OutputTransform::from_quarter_turns(0),
            OutputTransform::Normal
        );
        assert_eq!(
            OutputTransform::from_quarter_turns(1),
            OutputTransform::Rotate90
        );
        assert_eq!(
            OutputTransform::from_quarter_turns(2),
            OutputTransform::Rotate180
        );
        assert_eq!(
            OutputTransform::from_quarter_turns(3),
            OutputTransform::Rotate270
        );
        assert_eq!(
            OutputTransform::from_quarter_turns(5),
            OutputTransform::Rotate90
        );
    }

    #[test]
    fn direct_scanout_rotated_and_flipped_fractional_outputs_promote_exact_and_reject_offset() {
        let modes = [
            // (phys_w, phys_h, scale, logical_w, logical_h)
            (2560_i32, 1440_i32, 1.5_f32),
            (3840_i32, 2160_i32, 1.75_f32),
            (1366_i32, 768_i32, 1.25_f32),
        ];
        let transforms = [
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
            OutputTransform::Flipped,
            OutputTransform::Flipped90,
            OutputTransform::Flipped180,
            OutputTransform::Flipped270,
        ];

        for (pw, ph, scale) in modes {
            for transform in transforms {
                let (lw, lh) = if transform.swaps_axes() {
                    (((ph as f32) / scale).round(), ((pw as f32) / scale).round())
                } else {
                    (((pw as f32) / scale).round(), ((ph as f32) / scale).round())
                };
                let sw = lw * scale;
                let sh = lh * scale;
                let pw_f = pw as f32;
                let ph_f = ph as f32;

                // Map logical fullscreen (0, 0, lw, lh) using Wayland CCW transform.
                let phys_rect = match transform {
                    OutputTransform::Normal => Rect::new(0.0, 0.0, sw, sh),
                    OutputTransform::Rotate90 => Rect::new(0.0, ph_f - sw, sh, sw),
                    OutputTransform::Rotate180 => Rect::new(pw_f - sw, ph_f - sh, sw, sh),
                    OutputTransform::Rotate270 => Rect::new(pw_f - sh, 0.0, sh, sw),
                    OutputTransform::Flipped => Rect::new(pw_f - sw, 0.0, sw, sh),
                    OutputTransform::Flipped90 => Rect::new(0.0, 0.0, sh, sw),
                    OutputTransform::Flipped180 => Rect::new(0.0, ph_f - sh, sw, sh),
                    OutputTransform::Flipped270 => Rect::new(pw_f - sh, ph_f - sw, sh, sw),
                };

                let mut caps = sample_caps();
                caps.output_size = Size::new(pw, ph);
                caps.scale = scale;
                caps.transform = transform;

                let mut cand = fullscreen_game_candidate();
                cand.rect = phys_rect;
                cand.buffer_transform = transform;
                assert!(
                    evaluate_direct_scanout(&caps, std::slice::from_ref(&cand), &[])
                        .is_direct_scanout(),
                    "{pw}x{ph}@{scale}x {transform:?}: rounded fullscreen {phys_rect:?} must promote"
                );

                // Shifting origin by 1 logical pixel (= scale physical pixels) must be rejected.
                let mut shifted_x = cand.clone();
                shifted_x.rect.x += scale;
                assert_eq!(
                    evaluate_direct_scanout(&caps, &[shifted_x], &[]).fallback_reason(),
                    Some(DirectScanoutFallbackReason::NotFullscreen),
                    "{pw}x{ph}@{scale}x {transform:?}: 1-logical-px x offset must fail"
                );

                let mut shifted_y = cand;
                shifted_y.rect.y += scale;
                assert_eq!(
                    evaluate_direct_scanout(&caps, &[shifted_y], &[]).fallback_reason(),
                    Some(DirectScanoutFallbackReason::NotFullscreen),
                    "{pw}x{ph}@{scale}x {transform:?}: 1-logical-px y offset must fail"
                );
            }
        }
    }

    #[test]
    fn allow_async_flip_matrix_covers_policy_capability_hint_and_overlay_conflicts() {
        let policies = [
            TearingPolicy::Off,
            TearingPolicy::Fullscreen,
            TearingPolicy::Always,
        ];
        let planes = [OverlayPlaneCaps {
            plane_index: 0,
            formats: vec![ScanoutFormatModifier::new(
                DRM_FORMAT_ARGB8888,
                DRM_FORMAT_MOD_LINEAR,
            )],
            supports_alpha: true,
        }];
        let hud_rect = Rect::new(24.0, 24.0, 180.0, 42.0);
        let hud_blocker = overlay(OverlayBlockerKind::HudOrOsd, hud_rect);
        let hud_cand = OverlayPromotionCandidate {
            panel_id: 77,
            kind: OverlayBlockerKind::HudOrOsd,
            rect: hud_rect,
            blur_px: 0,
            opacity_u8: u8::MAX,
            format: ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
            has_dmabuf: true,
        };

        for &supports_async_flip in &[false, true] {
            for &policy in &policies {
                for &wants_async_flip in &[false, true] {
                    let mut caps = sample_caps();
                    caps.supports_async_flip = supports_async_flip;
                    caps.tearing_policy = policy;

                    let mut cand = fullscreen_game_candidate();
                    cand.wants_async_flip = wants_async_flip;

                    let expected_primary_only = supports_async_flip
                        && match policy {
                            TearingPolicy::Off => false,
                            TearingPolicy::Fullscreen => wants_async_flip,
                            TearingPolicy::Always => true,
                        };

                    let single = evaluate_direct_scanout(&caps, std::slice::from_ref(&cand), &[]);
                    assert!(single.is_direct_scanout());
                    assert_eq!(
                        single.allow_async_flip(),
                        expected_primary_only,
                        "single-plane mismatch for supports={supports_async_flip}, policy={policy:?}, wants={wants_async_flip}"
                    );

                    let multi_no_overlay = evaluate_multi_plane_scanout(
                        &caps,
                        &planes,
                        std::slice::from_ref(&cand),
                        &[],
                        &[],
                    );
                    assert!(multi_no_overlay.is_direct_scanout());
                    assert_eq!(
                        multi_no_overlay.allow_async_flip(),
                        expected_primary_only,
                        "multi-plane (no overlay) mismatch for supports={supports_async_flip}, policy={policy:?}, wants={wants_async_flip}"
                    );

                    // Promoting any hardware overlay plane must suppress async flip while keeping
                    // zero-copy multi-plane Direct Scanout active.
                    let multi_with_overlay = evaluate_multi_plane_scanout(
                        &caps,
                        &planes,
                        std::slice::from_ref(&cand),
                        &[hud_blocker],
                        &[hud_cand],
                    );
                    assert!(multi_with_overlay.is_direct_scanout());
                    assert!(multi_with_overlay.is_multi_plane());
                    assert!(
                        !multi_with_overlay.allow_async_flip(),
                        "promoted hardware overlay must disable async flip for supports={supports_async_flip}, policy={policy:?}, wants={wants_async_flip}"
                    );

                    let mut stats = DirectScanoutStats::new();
                    stats.record_multi_plane(&multi_no_overlay);
                    assert_eq!(
                        stats.last_decision.is_some_and(|d| d.allow_async_flip()),
                        expected_primary_only
                    );
                }
            }
        }
    }
}
