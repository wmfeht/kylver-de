// SPDX-License-Identifier: MIT

use super::{DirectScanoutDecision, DirectScanoutFallbackReason, MultiPlaneScanoutDecision};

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
