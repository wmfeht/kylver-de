// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use crate::geometry::{Rect, WindowId};
use crate::output::OutputId;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StackDividerGrab {
    pub upper: WindowId,
    pub lower: WindowId,
    pub start_upper_weight: f32,
    pub start_lower_weight: f32,
    pub total_stack_weight: f32,
    pub stack_count: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ResizeEdges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

impl ResizeEdges {
    pub const TOP: Self = Self {
        left: false,
        right: false,
        top: true,
        bottom: false,
    };
    pub const BOTTOM: Self = Self {
        left: false,
        right: false,
        top: false,
        bottom: true,
    };
    pub const LEFT: Self = Self {
        left: true,
        right: false,
        top: false,
        bottom: false,
    };
    pub const RIGHT: Self = Self {
        left: false,
        right: true,
        top: false,
        bottom: false,
    };
    pub const TOP_LEFT: Self = Self {
        left: true,
        right: false,
        top: true,
        bottom: false,
    };
    pub const TOP_RIGHT: Self = Self {
        left: false,
        right: true,
        top: true,
        bottom: false,
    };
    pub const BOTTOM_LEFT: Self = Self {
        left: true,
        right: false,
        top: false,
        bottom: true,
    };
    pub const BOTTOM_RIGHT: Self = Self {
        left: false,
        right: true,
        top: false,
        bottom: true,
    };

    #[must_use]
    pub const fn is_empty(self) -> bool {
        let has_horizontal = self.left || self.right;
        let has_vertical = self.top || self.bottom;
        !has_horizontal && !has_vertical
    }

    #[must_use]
    pub fn from_pointer(rect: Rect, pointer: (f32, f32)) -> Self {
        let rx = ((pointer.0 - rect.x) / rect.width.max(1.0)).clamp(0.0, 1.0);
        let ry = ((pointer.1 - rect.y) / rect.height.max(1.0)).clamp(0.0, 1.0);

        let edges = Self {
            left: rx < (1.0 / 3.0),
            right: rx > (2.0 / 3.0),
            top: ry < (1.0 / 3.0),
            bottom: ry > (2.0 / 3.0),
        };
        if !edges.is_empty() {
            return edges;
        }
        Self {
            left: rx < 0.5,
            right: rx >= 0.5,
            top: ry < 0.5,
            bottom: ry >= 0.5,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ActiveGrab {
    Move {
        window: WindowId,
        start_pointer: (f32, f32),
        start_rect: Rect,
        current_pointer: (f32, f32),
        hovered_target: Option<WindowId>,
        was_floating: bool,
        origin_output: OutputId,
        hovered_output: Option<OutputId>,
        snapshot_tiled_rects: BTreeMap<WindowId, Rect>,
    },
    Resize {
        window: WindowId,
        start_pointer: (f32, f32),
        current_pointer: (f32, f32),
        start_rect: Rect,
        start_master_ratio: f32,
        horizontal_ratio_sign: i8,
        stack_divider: Option<StackDividerGrab>,
        edges: ResizeEdges,
        floating_mode: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StashSuspendState {
    #[default]
    Active,
    StashedExempt,
    WaylandSuspended,
    ProcessFrozen,
}

impl StashSuspendState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::StashedExempt => "stashed_exempt",
            Self::WaylandSuspended => "wayland_suspended",
            Self::ProcessFrozen => "process_frozen",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOverviewMode {
    Cancel,
    Confirm,
    PullToCurrent,
    RestoreToOrigin,
}
