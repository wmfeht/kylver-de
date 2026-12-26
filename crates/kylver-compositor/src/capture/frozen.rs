// SPDX-License-Identifier: MIT

use super::CaptureManager;
use std::time::{Duration, Instant};

const FROZEN_OVERLAY_ACK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrozenCapturePhase {
    #[default]
    Inactive,
    PendingFreeze {
        open_overlay_after_freeze: bool,
    },
    Frozen,
}

impl CaptureManager {
    #[must_use]
    pub const fn frozen_phase(&self) -> FrozenCapturePhase {
        self.frozen_phase
    }

    #[must_use]
    pub const fn is_frozen(&self) -> bool {
        matches!(self.frozen_phase, FrozenCapturePhase::Frozen)
    }

    #[must_use]
    pub const fn has_pending_freeze(&self) -> bool {
        matches!(self.frozen_phase, FrozenCapturePhase::PendingFreeze { .. })
    }

    pub fn request_frozen_overlay(&mut self) {
        self.frozen_phase = FrozenCapturePhase::PendingFreeze {
            open_overlay_after_freeze: true,
        };
        self.frozen_started_at = None;
        self.frozen_overlay_seen_visible = false;
        self.frozen_release_requested = false;
    }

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

    pub fn on_capture_overlay_shown(&mut self) {
        if self.is_frozen() {
            self.frozen_overlay_seen_visible = true;
            self.frozen_release_requested = false;
        }
    }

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

    pub fn clear_freeze_immediately(&mut self) {
        self.frozen_phase = FrozenCapturePhase::Inactive;
        self.frozen_started_at = None;
        self.frozen_overlay_seen_visible = false;
        self.frozen_release_requested = false;
    }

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
