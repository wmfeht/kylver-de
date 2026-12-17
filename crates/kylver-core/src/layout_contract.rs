// SPDX-License-Identifier: MIT

//! Generic per-workspace stateful layout plugin contract types.
//!
//! These types allow pluggable [`crate::LayoutEngine`] implementations (such as sandboxed Luau
//! layouts) to maintain their own per-workspace state, react to compositor lifecycle/input events,
//! handle named layout commands, and return rich [`LayoutEffects`] and [`TabStripSpec`] metadata
//! while keeping `kylver-core` completely layout-agnostic and free of extra dependencies.

use std::collections::BTreeMap;

use crate::{KeyModifiers, Rect, ResizeEdges, WindowId};

/// Dynamic value passed between keybinds, CLI commands, and layout plugins without adding
/// serialization crate dependencies to `kylver-core`.
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutValue {
    /// Null / absent value.
    Null,
    /// Boolean value.
    Bool(bool),
    /// Signed 64-bit integer value.
    Int(i64),
    /// 64-bit floating-point value.
    Float(f64),
    /// UTF-8 string value.
    String(String),
    /// Ordered list of nested layout values.
    List(Vec<LayoutValue>),
    /// String-keyed map of nested layout values.
    Map(BTreeMap<String, LayoutValue>),
}

/// Cardinal direction for spatial focus and movement actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Left (`-X`).
    Left,
    /// Right (`+X`).
    Right,
    /// Up (`-Y`).
    Up,
    /// Down (`+Y`).
    Down,
}

/// Lifecycle phase of a continuous touchpad or touchscreen gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GesturePhase {
    /// Gesture started.
    Begin,
    /// Incremental gesture delta update.
    Update,
    /// Gesture ended normally.
    End,
    /// Gesture was cancelled before completion.
    Cancel,
}

/// Edge where a container's tab indicator strip is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TabPosition {
    /// Vertical strip along the left edge.
    #[default]
    Left,
    /// Vertical strip along the right edge.
    Right,
    /// Horizontal strip along the top edge.
    Top,
    /// Horizontal strip along the bottom edge.
    Bottom,
}

/// Metadata for a single tab entry inside a [`TabStripSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabEntrySpec {
    /// Managed window ID represented by this tab.
    pub id: WindowId,
    /// Whether this tab is currently active/visible in its container.
    pub active: bool,
    /// Whether this tab currently has an urgency/attention flag.
    pub urgent: bool,
}

/// Generic tab indicator strip specification emitted alongside a [`crate::WindowPose`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct TabStripSpec {
    /// Edge along which the tab strip is positioned.
    pub position: TabPosition,
    /// When `true`, renders inside the column/window rect rather than in the outer gap.
    pub place_within_column: bool,
    /// Ordered list of tabs belonging to this tabbed container.
    pub tabs: Vec<TabEntrySpec>,
}

/// Target workspace specifier returned in [`LayoutEffects`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspaceTarget {
    /// Explicit 1-based workspace ID.
    Id(u32),
    /// One workspace up (`active_workspace.saturating_sub(1).max(1)`).
    Up,
    /// One workspace down (`active_workspace.saturating_add(1)`).
    Down,
}

impl WorkspaceTarget {
    /// Resolves this target relative to `current_workspace` (1-based).
    #[must_use]
    pub const fn resolve(self, current_workspace: u32) -> u32 {
        match self {
            Self::Id(id) => {
                if id == 0 {
                    1
                } else {
                    id
                }
            }
            Self::Up => {
                if current_workspace <= 1 {
                    1
                } else {
                    current_workspace - 1
                }
            }
            Self::Down => current_workspace.saturating_add(1),
        }
    }
}

/// Kind of interactive pointer drag forwarded to a [`crate::LayoutEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DragKind {
    /// Interactive window reposition drag.
    Move,
    /// Interactive window resize drag.
    Resize,
}

/// Metadata for a single window arriving on a workspace via [`LayoutEvent::WindowsMovedIn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedWindow {
    /// Moved window ID.
    pub id: WindowId,
    /// Wayland `app_id` or X11 class (empty if unset).
    pub app_id: String,
    /// Current window title (empty if unset).
    pub title: String,
}

/// Request returned in [`LayoutEffects::move_to_workspace`] to transfer one or more windows
/// (e.g. a full scrolling column) to another workspace, optionally carrying opaque layout
/// metadata for the destination workspace's layout plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceMoveRequest {
    /// Ordered list of window IDs to move to [`Self::target`].
    pub windows: Vec<WindowId>,
    /// Target workspace specifier.
    pub target: WorkspaceTarget,
    /// Optional opaque plugin-defined metadata (e.g. column width, display mode, per-window
    /// heights) forwarded to the destination workspace when it uses the same layout plugin.
    pub metadata: Option<LayoutValue>,
}

/// Compositor lifecycle, directional, drag, scroll, and gesture event forwarded to a stateful
/// [`crate::LayoutEngine`].
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutEvent {
    /// A new window was added to this workspace.
    WindowAdded {
        /// Newly added window ID.
        id: WindowId,
        /// Wayland `app_id` or X11 class (empty if unset).
        app_id: String,
        /// Initial window title (empty if unset).
        title: String,
    },
    /// One or more windows arrived together from another workspace, optionally carrying opaque
    /// layout metadata emitted by the source workspace's layout plugin.
    ///
    /// Plugins that handle this event atomically return `LayoutEffects { handled: true, .. }`.
    /// When unhandled (`handled == false`), `kylver-core` falls back to emitting individual
    /// [`LayoutEvent::WindowAdded`] events for each window.
    WindowsMovedIn {
        /// Ordered list of tiled windows arriving on this workspace.
        windows: Vec<MovedWindow>,
        /// Optional opaque plugin-defined metadata carried from the source workspace (only
        /// forwarded when the source and destination workspaces share the same layout plugin).
        metadata: Option<LayoutValue>,
    },
    /// A window was removed from this workspace (closed or moved to another workspace).
    WindowRemoved {
        /// Removed window ID.
        id: WindowId,
    },
    /// Keyboard focus changed on this workspace.
    WindowFocused {
        /// Newly focused window ID, if any.
        id: Option<WindowId>,
        /// Previously focused window ID, if any.
        prev_id: Option<WindowId>,
    },
    /// A window toggled between floating and tiled placement.
    WindowFloatingChanged {
        /// Affected window ID.
        id: WindowId,
        /// New floating state (`true` = floating, `false` = tiled).
        floating: bool,
    },
    /// Spatial directional focus request.
    FocusDirection {
        /// Requested focus direction.
        dir: Direction,
    },
    /// Spatial directional window/container move request.
    MoveDirection {
        /// Requested move direction.
        dir: Direction,
    },
    /// Incremental keyboard resize request on the focused window.
    ResizeFocused {
        /// Horizontal delta in logical pixels.
        dx: f32,
        /// Vertical delta in logical pixels.
        dy: f32,
    },
    /// Interactive pointer move/resize drag started.
    DragBegin {
        /// Whether this is a move or resize drag.
        kind: DragKind,
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates at drag start in logical output space.
        pointer: (f32, f32),
        /// Optional explicit resize edges (for resize drags).
        edges: Option<ResizeEdges>,
    },
    /// Interactive pointer move/resize drag updated with new pointer coordinates.
    DragUpdate {
        /// Whether this is a move or resize drag.
        kind: DragKind,
        /// Grabbed window ID.
        window: WindowId,
        /// Current pointer coordinates in logical output space.
        pointer: (f32, f32),
    },
    /// Interactive pointer move/resize drag ended.
    DragEnd {
        /// Whether this is a move or resize drag.
        kind: DragKind,
        /// Grabbed window ID.
        window: WindowId,
        /// Final pointer coordinates in logical output space.
        pointer: (f32, f32),
        /// `true` if the drag was cancelled rather than committed.
        cancelled: bool,
    },
    /// Multi-finger touchpad swipe gesture event.
    GestureSwipe {
        /// Current gesture lifecycle phase.
        phase: GesturePhase,
        /// Number of fingers involved in the swipe.
        fingers: u32,
        /// Incremental horizontal delta.
        dx: f32,
        /// Incremental vertical delta.
        dy: f32,
        /// Estimated horizontal velocity in logical pixels/sec.
        vx: f32,
        /// Estimated vertical velocity in logical pixels/sec.
        vy: f32,
    },
    /// Modifier-qualified pointer scroll axis event.
    ScrollAxis {
        /// Horizontal scroll delta.
        dx: f32,
        /// Vertical scroll delta.
        dy: f32,
        /// Active logical keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// This workspace became the active visible workspace.
    WorkspaceActivated,
    /// This workspace ceased to be the active visible workspace.
    WorkspaceDeactivated,
}

/// Declarative side-effect request returned by [`crate::LayoutEngine::on_event`] or
/// [`crate::LayoutEngine::on_command`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LayoutEffects {
    /// `true` when the plugin handled/consumed the event (suppressing built-in fallback behavior).
    pub handled: bool,
    /// Optional request to move keyboard focus to this window ID.
    pub focus: Option<WindowId>,
    /// Optional list of window IDs to request graceful close for.
    pub close: Vec<WindowId>,
    /// Optional request to toggle floating state on a window ID.
    pub toggle_floating: Option<WindowId>,
    /// Optional request to set fullscreen state on `(window_id, fullscreen)`.
    pub set_fullscreen: Option<(WindowId, bool)>,
    /// Optional request to move a group of windows (e.g. a full column) to another workspace.
    pub move_to_workspace: Option<WorkspaceMoveRequest>,
    /// Optional request to switch the active workspace.
    pub switch_workspace: Option<WorkspaceTarget>,
    /// When `true`, snaps tiled window springs 1:1 on this update (for live swipes or resizes).
    pub snap_springs: bool,
    /// Optional accented drop-zone preview rectangle during an interactive move drag.
    pub drop_preview: Option<Rect>,
}
