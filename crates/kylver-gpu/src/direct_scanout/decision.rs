// SPDX-License-Identifier: MIT

use super::{OverlayBlockerKind, OverlayPlaneAssignment, ScanoutFormatModifier, WindowId};

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectScanoutFallbackReason {
    NoCandidate,
    NotFullscreen,
    NotOpaque,
    TransformMismatch,
    HasSsd,
    HasPopupOrSubsurface,
    ActiveAnimationOrCrossfade,
    ObstructedByOverlay(OverlayBlockerKind),
    SoftwareCursorActive,
    CaptureInProgress,
    ColorTransformRequiresComposite,
    UnsupportedFormatOrModifier,
    ExplicitSyncUnavailable,
    SessionLocked,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectScanoutDecision {
    DirectScanout {
        window_id: WindowId,
        buffer_id: u64,
        format: ScanoutFormatModifier,
        allow_async_flip: bool,
    },
    Composite {
        reason: DirectScanoutFallbackReason,
    },
}

impl DirectScanoutDecision {
    #[must_use]
    pub const fn is_direct_scanout(&self) -> bool {
        matches!(self, Self::DirectScanout { .. })
    }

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

    #[must_use]
    pub const fn fallback_reason(&self) -> Option<DirectScanoutFallbackReason> {
        match self {
            Self::DirectScanout { .. } => None,
            Self::Composite { reason } => Some(*reason),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MultiPlaneScanoutDecision {
    DirectScanout {
        window_id: WindowId,
        buffer_id: u64,
        format: ScanoutFormatModifier,
        overlays: Vec<OverlayPlaneAssignment>,
        allow_async_flip: bool,
    },
    Composite {
        reason: DirectScanoutFallbackReason,
    },
}

impl MultiPlaneScanoutDecision {
    #[must_use]
    pub const fn is_direct_scanout(&self) -> bool {
        matches!(self, Self::DirectScanout { .. })
    }

    #[must_use]
    pub fn is_multi_plane(&self) -> bool {
        matches!(self, Self::DirectScanout { overlays, .. } if !overlays.is_empty())
    }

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

    #[must_use]
    pub const fn fallback_reason(&self) -> Option<DirectScanoutFallbackReason> {
        match self {
            Self::DirectScanout { .. } => None,
            Self::Composite { reason } => Some(*reason),
        }
    }
}
