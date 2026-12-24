// SPDX-License-Identifier: MIT

//! Pure, Smithay-free Direct Scanout & KMS primary-plane eligibility evaluator.
//!
//! Determines on a per-output basis whether the compositor can bypass GPU compositing and
//! frosted-glass backdrop blur entirely (0 `wgpu` passes) by presenting a fullscreen client's
//! DMA-BUF directly on the DRM CRTC primary plane, or whether it must fall back to GPU
//! compositing with an explicit [`DirectScanoutFallbackReason`] for telemetry and diagnostics.

mod cursor;
mod decision;
mod planes;
mod stats;
mod surface;

use kylver_core::{Rect, Size, WindowId};
pub use kylver_protocol::ipc::TearingPolicy;
use std::fmt;

pub use cursor::{HardwareCursorCandidate, HardwareCursorCaps, evaluate_hardware_cursor};
pub use decision::{DirectScanoutDecision, DirectScanoutFallbackReason, MultiPlaneScanoutDecision};
pub use stats::DirectScanoutStats;
pub use surface::{
    OutputScanoutCaps, OutputTransform, ScanoutCandidateSurface, ScanoutFormatModifier,
    ScanoutPrimaries, ScanoutTransfer,
};
use surface::{fully_opaque, transform_matches};

/// Maximum positional or dimensional deviation (in physical pixels) still considered exact
/// fullscreen output coverage.
const FULLSCREEN_TOLERANCE_PX: f32 = 0.5;

/// Tolerance for identity scale (`1.0`) and zero rotation (`0.0` rad) checks.
const TRANSFORM_EPSILON: f32 = 1e-4;

/// Minimum surface opacity considered fully opaque for Direct Scanout.
const OPACITY_OPAQUE_THRESHOLD: f32 = 0.999;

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
    // 1. Global blockers first.
    if let Some(reason) = evaluate_global_blockers(caps, blockers) {
        return DirectScanoutDecision::Composite { reason };
    }

    // 2. Visible overlapping overlay blockers.
    if let Some(blocker) = blockers
        .iter()
        .find(|b| obstructs_scanout(b, caps.output_size))
    {
        return DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(blocker.kind),
        };
    }

    // 3. Evaluate top-most candidate surface.
    match evaluate_primary_candidate(caps, candidates) {
        Ok(primary) => primary.single_plane(caps),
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
    // 1. Global blockers first.
    if let Some(reason) = evaluate_global_blockers(caps, blockers) {
        return MultiPlaneScanoutDecision::Composite { reason };
    }

    // 2. Resolve all visible overlays before evaluating the primary surface.
    let overlays = match promote_overlays(
        caps.output_size,
        caps.hdr_enabled,
        overlay_planes,
        blockers,
        promotable_overlays,
    ) {
        Ok(assignments) => assignments,
        Err(kind) => {
            return MultiPlaneScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(kind),
            };
        }
    };

    // 3. Evaluate top-most primary plane candidate surface.
    match evaluate_primary_candidate(caps, candidates) {
        Ok(primary) => primary.with_overlays(caps, overlays),
        Err(reason) => MultiPlaneScanoutDecision::Composite { reason },
    }
}

fn obstructs_scanout(blocker: &OverlayBlocker, size: Size) -> bool {
    if !blocker.visible {
        return false;
    }
    match blocker.kind {
        OverlayBlockerKind::CaptureInProgress | OverlayBlockerKind::SoftwareCursor => false,
        OverlayBlockerKind::ActiveDragOrCrossfade => {
            let zero_sized = blocker.rect.width == 0.0 && blocker.rect.height == 0.0;
            (valid_output(size) && zero_sized) || blocker_obstructs_output(blocker.rect, size)
        }
        _ => {
            (blocker.opacity_u8 > 0 || blocker.blur_px > 0)
                && blocker_obstructs_output(blocker.rect, size)
        }
    }
}

fn promote_overlays(
    size: Size,
    hdr_enabled: bool,
    planes: &[OverlayPlaneCaps],
    blockers: &[OverlayBlocker],
    candidates: &[OverlayPromotionCandidate],
) -> Result<Vec<OverlayPlaneAssignment>, OverlayBlockerKind> {
    let mut used = vec![false; candidates.len()];
    let mut to_promote = Vec::new();
    for blocker in blockers.iter().filter(|b| obstructs_scanout(b, size)) {
        let candidate = match_blocker(blocker, candidates, &mut used, size)?;
        to_promote.push(candidate);
    }
    append_unmatched(candidates, &used, size, &mut to_promote)?;
    // On HDR outputs, 8-bit sRGB overlay planes cannot be color-managed accurately without
    // mainline PLANE_COLOR_PIPELINE; fail closed to GPU compositing whenever any overlay is visible.
    if hdr_enabled && let Some(first) = to_promote.first() {
        return Err(first.kind);
    }
    // Reject duplicate `panel_id` entries so two hardware overlay planes can never alias one panel.
    for (idx, cand) in to_promote.iter().enumerate() {
        if to_promote[..idx]
            .iter()
            .any(|prev| prev.panel_id == cand.panel_id)
        {
            return Err(cand.kind);
        }
    }
    planes::assign_overlay_planes(planes, &to_promote)
}

fn match_blocker(
    blocker: &OverlayBlocker,
    candidates: &[OverlayPromotionCandidate],
    used: &mut [bool],
    size: Size,
) -> Result<OverlayPromotionCandidate, OverlayBlockerKind> {
    if !can_promote_panel(blocker.kind, blocker.blur_px, blocker.opacity_u8) {
        return Err(blocker.kind);
    }
    if !rect_in_bounds_non_empty(blocker.rect, size) {
        return Err(blocker.kind);
    }
    let idx = find_matching_promotion_candidate(blocker, candidates, used).ok_or(blocker.kind)?;
    used[idx] = true;
    let candidate = candidates[idx];
    if !is_candidate_overlay_promotable(&candidate, size) {
        return Err(blocker.kind);
    }
    Ok(candidate)
}

fn append_unmatched(
    promotable_overlays: &[OverlayPromotionCandidate],
    used_candidates: &[bool],
    size: Size,
    to_promote: &mut Vec<OverlayPromotionCandidate>,
) -> Result<(), OverlayBlockerKind> {
    // Any remaining active promotion candidates not already represented in `blockers` must also
    // pass promotion eligibility (or fail closed if blurred / missing DMA-BUF / non-promotable).
    for (idx, cand) in promotable_overlays.iter().enumerate() {
        if used_candidates[idx] {
            continue;
        }
        if cand.opacity_u8 == 0 && cand.blur_px == 0 {
            continue;
        }
        if !blocker_obstructs_output(cand.rect, size) {
            continue;
        }
        if !is_candidate_overlay_promotable(cand, size) {
            return Err(cand.kind);
        }
        to_promote.push(*cand);
    }
    Ok(())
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

    if caps.has_ctm_color_override || caps.has_output_hdr_shader_override {
        return Some(DirectScanoutFallbackReason::ColorTransformRequiresComposite);
    }

    if !caps.has_hardware_cursor
        && blockers
            .iter()
            .any(|b| software_cursor_obstructs(b, caps.output_size))
    {
        return Some(DirectScanoutFallbackReason::SoftwareCursorActive);
    }

    None
}

fn software_cursor_obstructs(b: &OverlayBlocker, size: Size) -> bool {
    b.visible
        && b.kind == OverlayBlockerKind::SoftwareCursor
        && b.opacity_u8 > 0
        && blocker_obstructs_output(b.rect, size)
}

struct PrimaryScanout {
    window_id: WindowId,
    buffer_id: u64,
    format: ScanoutFormatModifier,
    wants_async_flip: bool,
}

impl PrimaryScanout {
    fn single_plane(self, caps: &OutputScanoutCaps) -> DirectScanoutDecision {
        DirectScanoutDecision::DirectScanout {
            window_id: self.window_id,
            buffer_id: self.buffer_id,
            format: self.format,
            allow_async_flip: should_allow_async_flip(caps, self.wants_async_flip, false),
        }
    }

    fn with_overlays(
        self,
        caps: &OutputScanoutCaps,
        overlays: Vec<OverlayPlaneAssignment>,
    ) -> MultiPlaneScanoutDecision {
        let allow_async_flip =
            should_allow_async_flip(caps, self.wants_async_flip, !overlays.is_empty());
        MultiPlaneScanoutDecision::DirectScanout {
            window_id: self.window_id,
            buffer_id: self.buffer_id,
            format: self.format,
            overlays,
            allow_async_flip,
        }
    }
}

/// Evaluates top-most client surface eligibility for KMS primary-plane Direct Scanout.
fn evaluate_primary_candidate(
    caps: &OutputScanoutCaps,
    candidates: &[ScanoutCandidateSurface],
) -> Result<PrimaryScanout, DirectScanoutFallbackReason> {
    let Some(candidate) = candidates.last() else {
        return Err(DirectScanoutFallbackReason::NoCandidate);
    };

    if !covers_output_exact_for_scale(candidate.rect, caps.output_size, caps.scale, caps.transform)
    {
        return Err(DirectScanoutFallbackReason::NotFullscreen);
    }

    if !transform_matches(candidate, caps) {
        return Err(DirectScanoutFallbackReason::TransformMismatch);
    }

    if !fully_opaque(candidate) {
        return Err(DirectScanoutFallbackReason::NotOpaque);
    }

    if candidate.surface_transfer != caps.output_transfer
        || candidate.surface_primaries != caps.output_primaries
        || candidate.surface_range_limited
        || candidate.has_window_hdr_override
    {
        return Err(DirectScanoutFallbackReason::ColorSpaceOrHdrTransformRequiresComposite);
    }

    check_surface_content(candidate)?;
    if candidate.requires_explicit_sync && !caps.supports_explicit_sync {
        return Err(DirectScanoutFallbackReason::ExplicitSyncUnavailable);
    }

    let format = candidate.format_modifier();
    if !caps.supports_format(format) {
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }

    Ok(PrimaryScanout {
        window_id: candidate.window_id,
        buffer_id: candidate.buffer_id,
        format,
        wants_async_flip: candidate.wants_async_flip,
    })
}

fn check_surface_content(
    candidate: &ScanoutCandidateSurface,
) -> Result<(), DirectScanoutFallbackReason> {
    if candidate.has_ssd {
        return Err(DirectScanoutFallbackReason::HasSsd);
    }

    if candidate.has_subsurfaces_or_popups {
        return Err(DirectScanoutFallbackReason::HasPopupOrSubsurface);
    }

    if candidate.has_active_animation_or_crossfade {
        return Err(DirectScanoutFallbackReason::ActiveAnimationOrCrossfade);
    }

    Ok(())
}

const fn is_promotable_overlay_kind(kind: OverlayBlockerKind) -> bool {
    matches!(
        kind,
        OverlayBlockerKind::HudOrOsd | OverlayBlockerKind::NotificationToast
    )
}

fn can_promote_panel(kind: OverlayBlockerKind, blur_px: u32, opacity_u8: u8) -> bool {
    is_promotable_overlay_kind(kind) && blur_px == 0 && opacity_u8 == u8::MAX
}

fn is_candidate_overlay_promotable(
    candidate: &OverlayPromotionCandidate,
    output_size: Size,
) -> bool {
    can_promote_panel(candidate.kind, candidate.blur_px, candidate.opacity_u8)
        && candidate.has_dmabuf
        && rect_in_bounds_non_empty(candidate.rect, output_size)
}

fn find_matching_promotion_candidate(
    blocker: &OverlayBlocker,
    candidates: &[OverlayPromotionCandidate],
    used: &[bool],
) -> Option<usize> {
    // Prefer an exact metadata + geometry match first, then fall back to kind + geometry.
    let exact = candidates.iter().enumerate().position(|(idx, cand)| {
        !used[idx]
            && cand.kind == blocker.kind
            && cand.blur_px == blocker.blur_px
            && cand.opacity_u8 == blocker.opacity_u8
            && rects_approx_equal(cand.rect, blocker.rect)
    });
    exact.or_else(|| {
        candidates.iter().enumerate().position(|(idx, cand)| {
            !used[idx] && cand.kind == blocker.kind && rects_approx_equal(cand.rect, blocker.rect)
        })
    })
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

fn valid_output(size: Size) -> bool {
    size.width > 0 && size.height > 0
}

fn empty_rect(rect: Rect) -> bool {
    rect.width <= 0.0 || rect.height <= 0.0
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
    if !valid_output(output_size) {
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
    origin_within(rect, origin_tol)
        && dimensions_match(rect, out_w, out_h, size_tol)
        && far_edges_match(rect, out_w, out_h, size_tol)
}

fn dimensions_match(rect: Rect, width: f32, height: f32, tolerance: f32) -> bool {
    (rect.width - width).abs() < tolerance && (rect.height - height).abs() < tolerance
}

fn far_edges_match(rect: Rect, width: f32, height: f32, tolerance: f32) -> bool {
    (rect.x + rect.width - width).abs() < tolerance
        && (rect.y + rect.height - height).abs() < tolerance
}

fn origin_within(rect: Rect, tolerance: f32) -> bool {
    rect.x.abs() < tolerance && rect.y.abs() < tolerance
}

/// Returns `true` if all four components of `rect` are finite.
const fn rect_is_finite(rect: Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.height.is_finite()
}

/// Returns `true` if `rect` is finite, has positive width/height, and lies completely within
/// `[0..output_size.width, 0..output_size.height]`.
fn rect_in_bounds_non_empty(rect: Rect, output_size: Size) -> bool {
    if !valid_output(output_size) || !rect_is_finite(rect) {
        return false;
    }
    if empty_rect(rect) {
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
        && dimensions_match(a, b.width, b.height, FULLSCREEN_TOLERANCE_PX)
}

/// Returns `true` if a blocker rectangle obstructs an output of `output_size`.
///
/// When `output_size` has valid positive dimensions, any non-finite blocker coordinate is treated
/// conservatively as obstructing so invalid bounds fail closed to GPU compositing.
fn blocker_obstructs_output(blocker_rect: Rect, output_size: Size) -> bool {
    if !valid_output(output_size) {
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
    if empty_rect(a) || empty_rect(b) {
        return false;
    }
    let a_right = a.x + a.width;
    let a_bottom = a.y + a.height;
    let b_right = b.x + b.width;
    let b_bottom = b.y + b.height;
    intervals_overlap(a.x, a_right, b.x, b_right) && intervals_overlap(a.y, a_bottom, b.y, b_bottom)
}

fn intervals_overlap(start_a: f32, end_a: f32, start_b: f32, end_b: f32) -> bool {
    start_a < end_b && end_a > start_b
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
            hdr_enabled: false,
            output_transfer: super::ScanoutTransfer::Sdr,
            output_primaries: super::ScanoutPrimaries::Rec709,
            has_output_hdr_shader_override: false,
        }
    }

    fn fullscreen_game_candidate() -> ScanoutCandidateSurface {
        ScanoutCandidateSurface {
            window_id: WindowId(101),
            buffer_id: 777,
            rect: Rect::new(0.0, 0.0, 1920.0, 1080.0),
            scale: 1.0,
            rotation: 0.0,
            has_non_uniform_or_3d_transform: false,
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
            surface_transfer: super::ScanoutTransfer::Sdr,
            surface_primaries: super::ScanoutPrimaries::Rec709,
            surface_range_limited: false,
            has_window_hdr_override: false,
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

        assert_synchronous_scanout(decision);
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

        let mut non_uniform_or_3d = fullscreen_game_candidate();
        non_uniform_or_3d.has_non_uniform_or_3d_transform = true;
        assert_eq!(
            evaluate_direct_scanout(&caps, &[non_uniform_or_3d], &[]).fallback_reason(),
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
        assert_scanout_counts(&stats, 1, 1);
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
        assert_scanout_counts(&stats, 2, 1);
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
        assert_scanout_counts(&stats, 3, 2);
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

        assert_cursor_visibility_and_format(caps, valid);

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
        assert_primary_only(primary_only);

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
            game_with_overlays(vec![expected_assignment(
                0,
                11,
                hud1_rect,
                hud1_cand.format
            )])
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
            game_with_overlays(vec![
                expected_assignment(0, 11, hud1_rect, hud1_cand.format),
                expected_assignment(1, 22, toast_rect, toast_cand.format)
            ])
        );
    }

    #[test]
    fn multi_plane_scanout_fails_closed_on_blur_missing_dmabuf_plane_exhaustion_and_format_mismatch()
     {
        let scene = GameScene::new();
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
            scene.evaluate(&single_plane, &[blurred_blocker], &[blurred_cand]),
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
        assert_obstruction(
            scene.evaluate(&single_plane, &[hud1_blocker], &[no_dmabuf_cand]),
            OverlayBlockerKind::HudOrOsd,
        );

        // 3. Plane-count exhaustion (2 active HUDs, only 1 overlay plane) fails closed.
        let hud2_blocker = overlay(OverlayBlockerKind::HudOrOsd, hud2_rect);
        assert_obstruction(
            scene.evaluate(
                &single_plane,
                &[hud1_blocker, hud2_blocker],
                &[hud_promotion(11, hud1_rect), hud_promotion(12, hud2_rect)],
            ),
            OverlayBlockerKind::HudOrOsd,
        );

        // 4. Format/modifier mismatch fails closed.
        let bad_fmt_cand = OverlayPromotionCandidate {
            format: ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, MOD_AMD_TILED),
            ..hud_promotion(11, hud1_rect)
        };
        assert_obstruction(
            scene.evaluate(&single_plane, &[hud1_blocker], &[bad_fmt_cand]),
            OverlayBlockerKind::HudOrOsd,
        );

        assert_other_overlay_blockers(&scene, &single_plane, hud1_blocker, hud1_rect);
    }

    fn assert_other_overlay_blockers(
        scene: &GameScene,
        single_plane: &[OverlayPlaneCaps],
        hud1_blocker: OverlayBlocker,
        hud1_rect: Rect,
    ) {
        // 5. Overlay plane without alpha blending support fails closed.
        let opaque_only_plane = [OverlayPlaneCaps {
            supports_alpha: false,
            ..overlay_plane(0)
        }];
        assert_obstruction(
            scene.evaluate(
                &opaque_only_plane,
                &[hud1_blocker],
                &[hud_promotion(11, hud1_rect)],
            ),
            OverlayBlockerKind::HudOrOsd,
        );

        // 6. Non-promotable blocker (e.g. StartMenu / ShellPanel) alongside valid HUD fails closed.
        let start_menu = overlay(
            OverlayBlockerKind::ShellPanel,
            Rect::new(16.0, 500.0, 420.0, 520.0),
        );
        assert_obstruction(
            scene.evaluate(
                &[overlay_plane(0), overlay_plane(1)],
                &[hud1_blocker, start_menu],
                &[hud_promotion(11, hud1_rect)],
            ),
            OverlayBlockerKind::ShellPanel,
        );

        // 7. Out-of-bounds HUD rect (extending past output edge) fails closed.
        let oob_rect = Rect::new(1800.0, 24.0, 200.0, 48.0);
        let oob_blocker = overlay(OverlayBlockerKind::HudOrOsd, oob_rect);
        assert_obstruction(
            scene.evaluate(single_plane, &[oob_blocker], &[hud_promotion(11, oob_rect)]),
            OverlayBlockerKind::HudOrOsd,
        );
    }

    #[test]
    fn multi_plane_scanout_matches_heterogeneous_plane_formats_and_updates_stats() {
        let caps = sample_caps();
        let game = fullscreen_game_candidate();
        let planes = [overlay_plane(0), argb_plane(1)];

        let argb_rect = Rect::new(20.0, 20.0, 160.0, 40.0);
        let abgr_rect = Rect::new(1600.0, 20.0, 280.0, 64.0);
        let argb_cand = OverlayPromotionCandidate {
            format: ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
            ..hud_promotion(1, argb_rect)
        };
        let abgr_cand = OverlayPromotionCandidate {
            kind: OverlayBlockerKind::NotificationToast,
            ..hud_promotion(2, abgr_rect)
        };

        let mut stats = DirectScanoutStats::new();

        // Frame 1: Primary-only scanout -> increments scanout_frames, NOT multi_plane_overlay_frames.
        let f1 =
            evaluate_multi_plane_scanout(&caps, &planes, std::slice::from_ref(&game), &[], &[]);
        stats.record_multi_plane(&f1);
        assert_scanout_counts(&stats, 1, 1);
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
            game_with_overlays(vec![
                expected_assignment(1, 1, argb_rect, argb_cand.format),
                expected_assignment(0, 2, abgr_rect, abgr_cand.format)
            ])
        );
        assert_scanout_counts(&stats, 2, 2);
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
        assert_scanout_counts(&stats, 3, 2);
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
        let scene = GameScene::new();
        let planes = [overlay_plane(0), overlay_plane(1)];
        let hud1_rect = Rect::new(24.0, 24.0, 180.0, 42.0);
        let hud2_rect = Rect::new(24.0, 96.0, 200.0, 42.0);
        // 1. Duplicate panel_id across two overlays must fail closed to Composite.
        assert_obstruction(
            scene.evaluate(
                &planes,
                &[
                    overlay(OverlayBlockerKind::HudOrOsd, hud1_rect),
                    overlay(OverlayBlockerKind::HudOrOsd, hud2_rect),
                ],
                &[hud_promotion(77, hud1_rect), hud_promotion(77, hud2_rect)],
            ),
            OverlayBlockerKind::HudOrOsd,
        );

        // 2. Unmatched visible HUD blocker (missing candidate) fails closed.
        assert_obstruction(
            scene.evaluate(
                &planes,
                &[overlay(OverlayBlockerKind::HudOrOsd, hud1_rect)],
                &[],
            ),
            OverlayBlockerKind::HudOrOsd,
        );

        // 3. Mismatched-rect candidate fails closed.
        assert_obstruction(
            scene.evaluate(
                &planes,
                &[overlay(OverlayBlockerKind::HudOrOsd, hud1_rect)],
                &[hud_promotion(11, hud2_rect)],
            ),
            OverlayBlockerKind::HudOrOsd,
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
        assert_obstruction(
            scene.evaluate(&planes, &[translucent_blocker], &[translucent_cand]),
            OverlayBlockerKind::HudOrOsd,
        );

        assert_invalid_destinations(&scene, &planes);
    }

    fn assert_invalid_destinations(scene: &GameScene, planes: &[OverlayPlaneCaps]) {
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
                scene
                    .evaluate(planes, &[bad_blocker], &[bad_cand])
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
        assert_scanout_counts(&stats, 1, 1);
        assert_eq!(stats.multi_plane_overlay_frames, 1);
        assert_eq!(stats.composite_frames, 0);

        stats.record_fallback(DirectScanoutFallbackReason::ObstructedByOverlay(
            OverlayBlockerKind::HudOrOsd,
        ));
        assert_scanout_counts(&stats, 1, 0);
        assert_eq!(stats.multi_plane_overlay_frames, 0);
        assert_eq!(stats.composite_frames, 1);
        assert!(!stats.is_currently_scanning_out());

        // Single-plane Direct Scanout frame followed by runtime fallback must leave a prior
        // successful multi-plane count untouched.
        stats.record_multi_plane(&multi);
        let single =
            evaluate_multi_plane_scanout(&caps, &planes, std::slice::from_ref(&game), &[], &[]);
        stats.record_multi_plane(&single);
        assert_scanout_counts(&stats, 3, 2);
        assert_eq!(stats.multi_plane_overlay_frames, 1);

        stats.record_fallback(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
        assert_scanout_counts(&stats, 3, 1);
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

        for (transform, swaps) in all_transforms
            .into_iter()
            .zip([false, true, false, true, false, true, false, true])
        {
            assert_eq!(transform.swaps_axes(), swaps);
        }
        for (turns, expected) in [
            (0, OutputTransform::Normal),
            (1, OutputTransform::Rotate90),
            (2, OutputTransform::Rotate180),
            (3, OutputTransform::Rotate270),
            (5, OutputTransform::Rotate90),
        ] {
            assert_eq!(OutputTransform::from_quarter_turns(turns), expected);
        }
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
        let planes = [argb_plane(0)];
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

        let fixture = FlipFixture {
            planes,
            hud_blocker,
            hud_cand,
        };
        for &supports_async_flip in &[false, true] {
            for &policy in &policies {
                for &wants_async_flip in &[false, true] {
                    fixture.assert_case(supports_async_flip, policy, wants_async_flip);
                }
            }
        }
    }

    fn assert_scanout_counts(stats: &DirectScanoutStats, total: u64, scanout: u64) {
        assert_eq!(stats.total_frames, total);
        assert_eq!(stats.scanout_frames, scanout);
    }

    fn assert_synchronous_scanout(decision: DirectScanoutDecision) {
        assert!(decision.is_direct_scanout());
        assert!(!decision.allow_async_flip());
        assert_eq!(decision.fallback_reason(), None);
    }

    fn assert_cursor_visibility_and_format(
        caps: HardwareCursorCaps,
        valid: HardwareCursorCandidate,
    ) {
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
    }

    fn assert_primary_only(primary_only: MultiPlaneScanoutDecision) {
        assert!(primary_only.is_direct_scanout());
        assert!(!primary_only.is_multi_plane());
        assert_eq!(primary_only.fallback_reason(), None);
        assert_eq!(primary_only, game_with_overlays(Vec::new()));
    }

    fn game_with_overlays(overlays: Vec<OverlayPlaneAssignment>) -> MultiPlaneScanoutDecision {
        MultiPlaneScanoutDecision::DirectScanout {
            window_id: WindowId(101),
            buffer_id: 777,
            format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, MOD_AMD_TILED),
            overlays,
            allow_async_flip: false,
        }
    }

    fn expected_assignment(
        plane_index: usize,
        panel_id: u64,
        dst_rect: Rect,
        format: ScanoutFormatModifier,
    ) -> OverlayPlaneAssignment {
        OverlayPlaneAssignment {
            plane_index,
            panel_id,
            dst_rect,
            format,
        }
    }

    fn argb_plane(plane_index: usize) -> OverlayPlaneCaps {
        OverlayPlaneCaps {
            plane_index,
            formats: vec![ScanoutFormatModifier::new(
                DRM_FORMAT_ARGB8888,
                DRM_FORMAT_MOD_LINEAR,
            )],
            supports_alpha: true,
        }
    }

    fn assert_obstruction(decision: MultiPlaneScanoutDecision, kind: OverlayBlockerKind) {
        assert_eq!(
            decision.fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(kind))
        );
    }

    struct GameScene {
        caps: OutputScanoutCaps,
        game: ScanoutCandidateSurface,
    }
    impl GameScene {
        fn new() -> Self {
            Self {
                caps: sample_caps(),
                game: fullscreen_game_candidate(),
            }
        }
        fn evaluate(
            &self,
            planes: &[OverlayPlaneCaps],
            blockers: &[OverlayBlocker],
            candidates: &[OverlayPromotionCandidate],
        ) -> MultiPlaneScanoutDecision {
            evaluate_multi_plane_scanout(
                &self.caps,
                planes,
                std::slice::from_ref(&self.game),
                blockers,
                candidates,
            )
        }
    }

    struct FlipFixture {
        planes: [OverlayPlaneCaps; 1],
        hud_blocker: OverlayBlocker,
        hud_cand: OverlayPromotionCandidate,
    }
    impl FlipFixture {
        fn assert_case(
            &self,
            supports_async_flip: bool,
            policy: TearingPolicy,
            wants_async_flip: bool,
        ) {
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
                &self.planes,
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
                &self.planes,
                std::slice::from_ref(&cand),
                &[self.hud_blocker],
                &[self.hud_cand],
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

    #[test]
    fn hdr_direct_scanout_color_matching_and_overlay_promotion_rules() {
        let mut caps = sample_caps();
        caps.hdr_enabled = true;
        caps.output_transfer = super::ScanoutTransfer::St2084Pq;
        caps.output_primaries = super::ScanoutPrimaries::Bt2020;

        let mut cand = fullscreen_game_candidate();
        cand.surface_transfer = super::ScanoutTransfer::St2084Pq;
        cand.surface_primaries = super::ScanoutPrimaries::Bt2020;
        assert!(
            evaluate_direct_scanout(&caps, std::slice::from_ref(&cand), &[]).is_direct_scanout()
        );

        // Reject mismatched transfer, primaries, limited range, or active window HDR override.
        for mutate in [
            |c: &mut ScanoutCandidateSurface| c.surface_transfer = super::ScanoutTransfer::Other,
            |c: &mut ScanoutCandidateSurface| c.surface_primaries = super::ScanoutPrimaries::Rec709,
            |c: &mut ScanoutCandidateSurface| c.surface_range_limited = true,
            |c: &mut ScanoutCandidateSurface| c.has_window_hdr_override = true,
        ] {
            let mut bad = cand.clone();
            mutate(&mut bad);
            assert_eq!(
                evaluate_direct_scanout(&caps, &[bad], &[]).fallback_reason(),
                Some(DirectScanoutFallbackReason::ColorSpaceOrHdrTransformRequiresComposite)
            );
        }

        // Output shader override blocks scanout on HDR outputs.
        caps.has_output_hdr_shader_override = true;
        assert_eq!(
            evaluate_direct_scanout(&caps, std::slice::from_ref(&cand), &[]).fallback_reason(),
            Some(DirectScanoutFallbackReason::ColorTransformRequiresComposite)
        );
        caps.has_output_hdr_shader_override = false;

        // HDR outputs must forbid promoting 8-bit sRGB overlay planes.
        let planes = [OverlayPlaneCaps {
            plane_index: 1,
            formats: vec![ScanoutFormatModifier::new(
                DRM_FORMAT_ARGB8888,
                DRM_FORMAT_MOD_LINEAR,
            )],
            supports_alpha: true,
        }];
        let hud_blocker = overlay(
            OverlayBlockerKind::HudOrOsd,
            Rect::new(20.0, 20.0, 120.0, 40.0),
        );
        let hud_cand = OverlayPromotionCandidate {
            panel_id: 7,
            kind: OverlayBlockerKind::HudOrOsd,
            rect: Rect::new(20.0, 20.0, 120.0, 40.0),
            blur_px: 0,
            opacity_u8: 255,
            format: ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
            has_dmabuf: true,
        };
        assert_eq!(
            evaluate_multi_plane_scanout(&caps, &planes, &[cand], &[hud_blocker], &[hud_cand])
                .fallback_reason(),
            Some(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd
            ))
        );
    }

    #[test]
    fn sdr_direct_scanout_blocks_on_output_shader_override_and_non_sdr_color() {
        let mut sdr_caps = sample_caps();
        sdr_caps.has_output_hdr_shader_override = true;
        let sdr_cand = fullscreen_game_candidate();
        assert_eq!(
            evaluate_direct_scanout(&sdr_caps, std::slice::from_ref(&sdr_cand), &[])
                .fallback_reason(),
            Some(DirectScanoutFallbackReason::ColorTransformRequiresComposite)
        );
        sdr_caps.has_output_hdr_shader_override = false;
        assert!(
            evaluate_direct_scanout(&sdr_caps, std::slice::from_ref(&sdr_cand), &[])
                .is_direct_scanout()
        );
        for mutate in [
            |c: &mut ScanoutCandidateSurface| c.surface_transfer = super::ScanoutTransfer::Other,
            |c: &mut ScanoutCandidateSurface| c.surface_primaries = super::ScanoutPrimaries::Other,
        ] {
            let mut bad = sdr_cand.clone();
            mutate(&mut bad);
            assert_eq!(
                evaluate_direct_scanout(&sdr_caps, &[bad], &[]).fallback_reason(),
                Some(DirectScanoutFallbackReason::ColorSpaceOrHdrTransformRequiresComposite)
            );
        }
    }
}
