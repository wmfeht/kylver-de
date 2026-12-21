// SPDX-License-Identifier: MIT

//! Pure multi-output geometry, identifier, and per-output workspace state models.

use kylver_tokens::{MonitorKey, NormalizedRect};
use serde::{Deserialize, Serialize};

use crate::{Rect, Size};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WorkspaceKey {
    pub output: OutputId,
    pub index: u32,
}

impl WorkspaceKey {
    pub const MAX_INDEX: u32 = u16::MAX as u32;

    #[must_use]
    pub const fn new(output: OutputId, index: u32) -> Self {
        Self {
            output,
            index: clamp_workspace_index(index),
        }
    }

    #[must_use]
    pub const fn engine_id(self) -> u32 {
        let out = self.output.0.saturating_sub(1);
        let idx = clamp_workspace_index(self.index);
        (out << 16) | idx
    }
}

const fn clamp_workspace_index(index: u32) -> u32 {
    if index < 1 {
        1
    } else if index > WorkspaceKey::MAX_INDEX {
        WorkspaceKey::MAX_INDEX
    } else {
        index
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReturnHomeBookmark {
    pub monitor: MonitorKey,
    pub workspace_index: u32,
    pub rel_floating_rect: Option<NormalizedRect>,
}

/// Stable monotonic compositor-assigned identifier for a display output (`1..`, never reused
/// within a session).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OutputId(pub u32);

impl OutputId {
    /// Default primary output identifier used by single-output [`crate::CompositorState::new`].
    pub const DEFAULT: Self = Self(1);
}

/// Per-edge exclusive insets reserved by docked shell panels (status bars, docks) on an output,
/// in logical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OutputInsets {
    /// Reserved inset along the top edge in logical pixels.
    pub top: i32,
    /// Reserved inset along the bottom edge in logical pixels.
    pub bottom: i32,
    /// Reserved inset along the left edge in logical pixels.
    pub left: i32,
    /// Reserved inset along the right edge in logical pixels.
    pub right: i32,
}

impl OutputInsets {
    /// Creates a new [`OutputInsets`] with all edges clamped to `>= 0`.
    #[must_use]
    pub const fn new(top: i32, bottom: i32, left: i32, right: i32) -> Self {
        Self {
            top: if top < 0 { 0 } else { top },
            bottom: if bottom < 0 { 0 } else { bottom },
            left: if left < 0 { 0 } else { left },
            right: if right < 0 { 0 } else { right },
        }
    }

    /// Returns a copy of these insets with every edge clamped to `>= 0`.
    #[must_use]
    pub const fn clamped(self) -> Self {
        Self::new(self.top, self.bottom, self.left, self.right)
    }
}

/// Pure compositor state tracked for a single logical display output.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputCoreState {
    /// Monotonic compositor-assigned output identifier.
    pub id: OutputId,
    /// Wayland connector name (e.g. `"DP-1"`, `"eDP-1"`).
    pub name: String,
    /// Global logical bounding rectangle `(x, y, logical_w, logical_h)` in compositor space.
    pub logical_rect: Rect,
    /// Fractional scale numerator in 1/120th units (`120` = 1.0x, `150` = 1.25x, `240` = 2.0x).
    pub scale_120: u32,
    /// Quarter-turn rotation / transform code (`0` = 0°, `1` = 90°, `2` = 180°, `3` = 270°).
    pub transform: u8,
    /// Per-edge exclusive zone insets reserved away from tiled windows.
    pub insets: OutputInsets,
    /// 1-based workspace currently displayed on this output.
    pub active_workspace: u32,
    /// Previously active 1-based workspace on this output.
    pub prev_workspace: u32,
    /// Target output identifier being mirrored when mirror mode is active.
    pub mirror_of: Option<OutputId>,
    /// Whether this output is enabled and participating in the desktop layout.
    pub enabled: bool,
}

impl OutputCoreState {
    /// Creates the default primary output [`OutputId::DEFAULT`] placed at `(0, 0)` with
    /// dimensions `output_size` and active workspace `1`.
    #[must_use]
    pub fn default_primary(output_size: Size) -> Self {
        Self {
            id: OutputId::DEFAULT,
            name: "output-1".to_owned(),
            logical_rect: Rect::new(
                0.0,
                0.0,
                output_size.width.max(1) as f32,
                output_size.height.max(1) as f32,
            ),
            scale_120: 120,
            transform: 0,
            insets: OutputInsets::default(),
            active_workspace: 1,
            prev_workspace: 1,
            mirror_of: None,
            enabled: true,
        }
    }

    /// Returns `true` when this output is enabled and not mirroring another output, meaning it
    /// owns an independent active workspace and participates in layout/focus navigation.
    #[must_use]
    pub const fn is_independent(&self) -> bool {
        self.enabled && self.mirror_of.is_none()
    }

    /// Returns the integer logical dimensions of this output (each axis clamped to `>= 1`).
    #[must_use]
    pub fn logical_size(&self) -> Size {
        Size::new(
            (self.logical_rect.width.round() as i32).max(1),
            (self.logical_rect.height.round() as i32).max(1),
        )
    }

    /// Returns the output-local usable rectangle after subtracting all four [`OutputInsets`].
    #[must_use]
    pub fn usable_local_rect(&self) -> Rect {
        let insets = self.insets.clamped();
        let size = self.logical_size();
        let w = (size.width - insets.left - insets.right).max(1);
        let h = (size.height - insets.top - insets.bottom).max(1);
        Rect::new(insets.left as f32, insets.top as f32, w as f32, h as f32)
    }

    /// Returns the global logical usable rectangle after subtracting all four [`OutputInsets`].
    #[must_use]
    pub fn usable_global_rect(&self) -> Rect {
        let local = self.usable_local_rect();
        Rect::new(
            self.logical_rect.x + local.x,
            self.logical_rect.y + local.y,
            local.width,
            local.height,
        )
    }

    /// Returns the global logical center point `(cx, cy)` of this output.
    #[must_use]
    pub fn center(&self) -> (f32, f32) {
        (
            self.logical_rect.x + self.logical_rect.width * 0.5,
            self.logical_rect.y + self.logical_rect.height * 0.5,
        )
    }
}
