// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use crate::{KeyModifiers, Rect, ResizeEdges, WindowId};

#[derive(Debug, Clone, PartialEq)]
pub enum LayoutValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    List(Vec<LayoutValue>),
    Map(BTreeMap<String, LayoutValue>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GesturePhase {
    Begin,
    Update,
    End,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TabPosition {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabEntrySpec {
    pub id: WindowId,
    pub active: bool,
    pub urgent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct TabStripSpec {
    pub position: TabPosition,
    pub place_within_column: bool,
    pub tabs: Vec<TabEntrySpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspaceTarget {
    Id(u32),
    Up,
    Down,
}

impl WorkspaceTarget {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DragKind {
    Move,
    Resize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedWindow {
    pub id: WindowId,
    pub app_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceMoveRequest {
    pub windows: Vec<WindowId>,
    pub target: WorkspaceTarget,
    pub metadata: Option<LayoutValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LayoutEvent {
    WindowAdded {
        id: WindowId,
        app_id: String,
        title: String,
    },
    WindowsMovedIn {
        windows: Vec<MovedWindow>,
        metadata: Option<LayoutValue>,
    },
    WindowRemoved {
        id: WindowId,
    },
    WindowFocused {
        id: Option<WindowId>,
        prev_id: Option<WindowId>,
    },
    WindowFloatingChanged {
        id: WindowId,
        floating: bool,
    },
    FocusDirection {
        dir: Direction,
    },
    MoveDirection {
        dir: Direction,
    },
    ResizeFocused {
        dx: f32,
        dy: f32,
    },
    DragBegin {
        kind: DragKind,
        window: WindowId,
        pointer: (f32, f32),
        edges: Option<ResizeEdges>,
    },
    DragUpdate {
        kind: DragKind,
        window: WindowId,
        pointer: (f32, f32),
    },
    DragEnd {
        kind: DragKind,
        window: WindowId,
        pointer: (f32, f32),
        cancelled: bool,
    },
    GestureSwipe {
        phase: GesturePhase,
        fingers: u32,
        dx: f32,
        dy: f32,
        vx: f32,
        vy: f32,
    },
    ScrollAxis {
        dx: f32,
        dy: f32,
        modifiers: KeyModifiers,
    },
    WorkspaceActivated,
    WorkspaceDeactivated,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LayoutEffects {
    pub handled: bool,
    pub focus: Option<WindowId>,
    pub close: Vec<WindowId>,
    pub toggle_floating: Option<WindowId>,
    pub set_fullscreen: Option<(WindowId, bool)>,
    pub move_to_workspace: Option<WorkspaceMoveRequest>,
    pub switch_workspace: Option<WorkspaceTarget>,
    pub snap_springs: bool,
    pub drop_preview: Option<Rect>,
}
