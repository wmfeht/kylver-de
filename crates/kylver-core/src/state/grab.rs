// SPDX-License-Identifier: MIT

//! Interactive pointer grab, resize edge, stash suspension, and overview close mode state types.

use std::collections::BTreeMap;

use crate::geometry::{Rect, WindowId};
use crate::output::OutputId;

/// Adjacent pair of stack windows sharing a horizontal divider during a tiled resize grab.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StackDividerGrab {
    /// Stack window above the moved horizontal divider.
    pub upper: WindowId,
    /// Stack window below the moved horizontal divider.
    pub lower: WindowId,
    /// `upper`'s relative weight at grab start.
    pub start_upper_weight: f32,
    /// `lower`'s relative weight at grab start.
    pub start_lower_weight: f32,
    /// Sum of all stack weights at grab start (preserved constant for exact 1:1 tracking).
    pub total_stack_weight: f32,
    /// Number of windows in the stack column.
    pub stack_count: usize,
}

/// Edges actively pulled during an interactive window resize grab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ResizeEdges {
    /// Pulling the left edge (adjusts `x` and `width`, keeping right edge anchored).
    pub left: bool,
    /// Pulling the right edge (adjusts `width`, keeping left edge anchored).
    pub right: bool,
    /// Pulling the top edge (adjusts `y` and `height`, keeping bottom edge anchored).
    pub top: bool,
    /// Pulling the bottom edge (adjusts `height`, keeping top edge anchored).
    pub bottom: bool,
}

impl ResizeEdges {
    /// Top edge only.
    pub const TOP: Self = Self {
        left: false,
        right: false,
        top: true,
        bottom: false,
    };
    /// Bottom edge only.
    pub const BOTTOM: Self = Self {
        left: false,
        right: false,
        top: false,
        bottom: true,
    };
    /// Left edge only.
    pub const LEFT: Self = Self {
        left: true,
        right: false,
        top: false,
        bottom: false,
    };
    /// Right edge only.
    pub const RIGHT: Self = Self {
        left: false,
        right: true,
        top: false,
        bottom: false,
    };
    /// Top-left corner.
    pub const TOP_LEFT: Self = Self {
        left: true,
        right: false,
        top: true,
        bottom: false,
    };
    /// Top-right corner.
    pub const TOP_RIGHT: Self = Self {
        left: false,
        right: true,
        top: true,
        bottom: false,
    };
    /// Bottom-left corner.
    pub const BOTTOM_LEFT: Self = Self {
        left: true,
        right: false,
        top: false,
        bottom: true,
    };
    /// Bottom-right corner.
    pub const BOTTOM_RIGHT: Self = Self {
        left: false,
        right: true,
        top: false,
        bottom: true,
    };

    /// Returns `true` when no edges are selected.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        let has_horizontal = self.left || self.right;
        let has_vertical = self.top || self.bottom;
        !has_horizontal && !has_vertical
    }

    /// Resolves which edges/corners to pull from a pointer position inside `rect` using a 3×3
    /// edge/corner grid (falling back to the nearest corner quadrant in the center cell).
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

/// Active interactive pointer grab state (`Mod+LeftClick-drag` or `Mod+RightClick-drag`).
#[derive(Debug, Clone, PartialEq)]
pub enum ActiveGrab {
    /// Interactive window reposition (`Mod+LeftClick-drag`).
    Move {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates when the drag began.
        start_pointer: (f32, f32),
        /// Window rect when the drag began.
        start_rect: Rect,
        /// Latest pointer coordinates.
        current_pointer: (f32, f32),
        /// Tiled window currently hovered as a swap target, if any.
        hovered_target: Option<WindowId>,
        /// Whether the window was already floating when the drag started.
        was_floating: bool,
        /// Output owning the window when the drag began.
        origin_output: OutputId,
        /// Output currently hovered by the pointer during the drag, if any.
        hovered_output: Option<OutputId>,
        /// Pre-drag tiled slot rectangles (`WindowId -> Rect`) snapshotted at
        /// [`crate::Action::BeginMove`] so drop-target hit-testing stays frozen and never
        /// oscillates during live layout preview.
        snapshot_tiled_rects: BTreeMap<WindowId, Rect>,
    },
    /// Interactive window resize (`Mod+RightClick-drag`).
    Resize {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates when the resize began.
        start_pointer: (f32, f32),
        /// Latest pointer coordinates.
        current_pointer: (f32, f32),
        /// Window rect when the resize began.
        start_rect: Rect,
        /// `master_ratio` when the resize began.
        start_master_ratio: f32,
        /// Signed factor (`-1`, `0`, or `+1`) mapping horizontal pointer delta `dx` to
        /// `master_ratio` delta based on which side of the horizontal split the grabbed window
        /// occupies and which horizontal edge was grabbed.
        horizontal_ratio_sign: i8,
        /// Adjacent stack divider pair when resizing a stack window vertically, if any.
        stack_divider: Option<StackDividerGrab>,
        /// Edges actively pulled during this resize grab.
        edges: ResizeEdges,
        /// Whether the resize operates in free-floating mode vs tiled layout parameters.
        floating_mode: bool,
    },
}

/// Effective suspension state tracked by the host compositor for a stashed window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StashSuspendState {
    /// Normal visible or off-workspace window (not stashed).
    #[default]
    Active,
    /// Stashed, kept active because an exemption matched (media, stream, inhibitor, allowlist).
    StashedExempt,
    /// Stashed with Wayland `xdg_toplevel::State::Suspended` only (e.g. multi-window scope or
    /// `stash.enable_freeze = false`).
    WaylandSuspended,
    /// Stashed with both Wayland `xdg_toplevel::State::Suspended` and OS process freezing via
    /// `systemd --user` `FreezeUnit` / `ThawUnit`.
    ProcessFrozen,
}

impl StashSuspendState {
    /// Returns the canonical wire string representation for IPC snapshots and CLI output.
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

/// Resolution mode when closing the `Mod+O` overview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOverviewMode {
    /// Cancel overview and restore `origin_output`, `origin_workspace`, and `origin_window`
    /// without rearranging primary slot `0`.
    Cancel,
    /// Confirm the selected item: switch to a normal window's output & workspace and focus it in
    /// place (raising floating windows and scrolling into view on `scroll` without reordering
    /// `dwindle`/`master` slot `0`), or unstash and pull a stashed window into `origin_workspace`
    /// on `origin_output` promoted to primary slot `0`.
    Confirm,
    /// Pull the selected window (normal or stashed) into `origin_workspace` on `origin_output`,
    /// unstashing if needed, and promote/focus it.
    PullToCurrent,
    RestoreToOrigin,
}
