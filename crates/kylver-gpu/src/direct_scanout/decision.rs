// SPDX-License-Identifier: MIT

use super::{OverlayBlockerKind, OverlayPlaneAssignment, ScanoutFormatModifier, WindowId};

use std::fmt;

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
    /// Surface transfer function, primaries, limited range, or HDR profile transform requires GPU
    /// compositing.
    ColorSpaceOrHdrTransformRequiresComposite,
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
            Self::ColorSpaceOrHdrTransformRequiresComposite => {
                f.write_str("surface color space or HDR transform requires GPU compositing")
            }
        }
    }
}

/// Output presentation plan returned by [`super::evaluate_direct_scanout`].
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

/// Multi-plane KMS presentation plan returned by [`super::evaluate_multi_plane_scanout`].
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
