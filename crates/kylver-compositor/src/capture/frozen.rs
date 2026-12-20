// SPDX-License-Identifier: MIT

//! Frozen screenshot overlay lifecycle.

use super::CaptureManager;
use std::time::{Duration, Instant};

/// Maximum time a frozen screenshot backdrop may remain armed while waiting for `kylver-shell`
/// to acknowledge `capture_command("overlay")` with `set_visible(true)`. Guards against ever
/// leaving the desktop stuck frozen if `kylver-shell` drops the command or stalls.
const FROZEN_OVERLAY_ACK_TIMEOUT: Duration = Duration::from_secs(3);

/// Lifecycle state of compositor-owned frozen-frame screenshot capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrozenCapturePhase {
    /// Live compositing; no frozen screenshot snapshot is pending or active.
    #[default]
    Inactive,
    /// Waiting for the Stage B GPU capture pass to snapshot all enabled outputs BEFORE
    /// `capture-overlay` steals keyboard/pointer focus (so client popovers, menus, tooltips, and
    /// overview remain intact in the frozen frame).
    PendingFreeze {
        /// Whether the compositor should emit `capture_command("overlay", {"mode":"screenshot"})`
        /// to `kylver-shell` as soon as the frozen snapshot finishes rendering.
        open_overlay_after_freeze: bool,
    },
    /// Frozen output snapshot(s) are held in [`crate::backend::scene::StageBSceneHost`] and composited beneath
    /// `capture-overlay`; screenshots crop directly from the frozen texture(s).
    Frozen,
}

impl CaptureManager {
    /// Returns the current frozen-frame screenshot lifecycle phase.
    #[must_use]
    pub const fn frozen_phase(&self) -> FrozenCapturePhase {
        self.frozen_phase
    }

    /// Returns `true` when frozen screenshot textures are actively displayed beneath the capture
    /// overlay.
    #[must_use]
    pub const fn is_frozen(&self) -> bool {
        matches!(self.frozen_phase, FrozenCapturePhase::Frozen)
    }

    /// Returns `true` when a frozen-frame snapshot is queued to run on the next GPU capture pass.
    #[must_use]
    pub const fn has_pending_freeze(&self) -> bool {
        matches!(self.frozen_phase, FrozenCapturePhase::PendingFreeze { .. })
    }

    /// Queues a frozen-frame snapshot that will open `capture-overlay` in screenshot mode as soon
    /// as the GPU snapshot completes (before stealing seat focus from any open client popover).
    pub fn request_frozen_overlay(&mut self) {
        self.frozen_phase = FrozenCapturePhase::PendingFreeze {
            open_overlay_after_freeze: true,
        };
        self.frozen_started_at = None;
        self.frozen_overlay_seen_visible = false;
        self.frozen_release_requested = false;
    }

    /// Queues a frozen-frame snapshot for an already-visible `capture-overlay` (e.g. opened via
    /// the status bar button or switched from Video back to Screenshot mode).
    pub fn request_freeze_for_visible_overlay(&mut self) {
        if matches!(self.frozen_phase, FrozenCapturePhase::Inactive) {
            self.frozen_phase = FrozenCapturePhase::PendingFreeze {
                open_overlay_after_freeze: false,
            };
            self.frozen_started_at = None;
            self.frozen_overlay_seen_visible = true;
            self.frozen_release_requested = false;
        }
    }

    /// Transitions `PendingFreeze` -> `Frozen` after GPU snapshot capture succeeds, returning
    /// whether the caller should now emit `capture_command("overlay", {"mode":"screenshot"})`.
    pub fn mark_frozen(&mut self, overlay_currently_visible: bool, now: Instant) -> bool {
        let open_overlay = match self.frozen_phase {
            FrozenCapturePhase::PendingFreeze {
                open_overlay_after_freeze,
            } => open_overlay_after_freeze,
            FrozenCapturePhase::Inactive | FrozenCapturePhase::Frozen => false,
        };
        self.frozen_phase = FrozenCapturePhase::Frozen;
        self.frozen_started_at = Some(now);
        self.frozen_overlay_seen_visible = overlay_currently_visible;
        self.frozen_release_requested = false;
        open_overlay
    }

    /// Records that `capture-overlay` became visible while frozen (arming clean release on hide).
    pub fn on_capture_overlay_shown(&mut self) {
        if self.is_frozen() {
            self.frozen_overlay_seen_visible = true;
            self.frozen_release_requested = false;
        }
    }

    /// Marks the frozen backdrop for release once any queued screenshot in the same dispatch
    /// batch finishes reading from it. If a freeze was still pending (never captured yet), cancels
    /// it immediately.
    pub fn request_unfreeze(&mut self) {
        match self.frozen_phase {
            FrozenCapturePhase::Inactive => {
                self.frozen_release_requested = false;
            }
            FrozenCapturePhase::PendingFreeze { .. } => {
                self.clear_freeze_immediately();
            }
            FrozenCapturePhase::Frozen => {
                self.frozen_release_requested = true;
            }
        }
    }

    /// Immediately resets all frozen-frame tracking back to [`FrozenCapturePhase::Inactive`].
    pub fn clear_freeze_immediately(&mut self) {
        self.frozen_phase = FrozenCapturePhase::Inactive;
        self.frozen_started_at = None;
        self.frozen_overlay_seen_visible = false;
        self.frozen_release_requested = false;
    }

    /// Returns `true` when frozen GPU textures should be released right now (never while a
    /// screenshot queued against the frozen frame is still pending).
    #[must_use]
    pub fn should_release_frozen_textures(
        &self,
        overlay_visible: bool,
        shell_connected: bool,
        now: Instant,
    ) -> bool {
        if !self.is_frozen() {
            return false;
        }
        if !self.pending_screenshots.is_empty() {
            return false;
        }
        if self.frozen_release_requested || !shell_connected {
            return true;
        }

        !overlay_visible && (self.frozen_overlay_seen_visible || self.overlay_ack_timed_out(now))
    }

    fn overlay_ack_timed_out(&self, now: Instant) -> bool {
        self.frozen_started_at.is_some_and(|started| {
            now.saturating_duration_since(started) >= FROZEN_OVERLAY_ACK_TIMEOUT
        })
    }
}
