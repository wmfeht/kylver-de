// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use kylver_core::Rect;
use kylver_core::desktop_widgets::placement::{SnapGuide, WidgetAnchor};

use super::config::{
    ConfigAnchor, DesktopWidgetPlacement, DesktopWidgetsConfig, MAX_WIDGETS_PER_OUTPUT,
    MAX_WIDGETS_SESSION_WIDE,
};

#[derive(Debug, Clone, PartialEq)]
pub struct LogicalOutput {
    pub identity: String,
    pub connector: String,
    pub is_primary: bool,
    pub mirror_source: Option<String>,
    pub usable_rect: Rect,
    pub active_workspace: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParkReason {
    OutputDisconnected { saved_output: String },
    MirroredDisplay { source_output: String },
    InactiveWorkspace { pinned_workspace: String },
    PerOutputCapExceeded { limit: usize },
    SessionCapExceeded { limit: usize },
    Disabled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPlacement {
    pub id: String,
    pub output_identity: String,
    pub rect: Rect,
    pub z: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParkedPlacement {
    pub id: String,
    pub reason: ParkReason,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlacementLayoutSummary {
    pub active: Vec<ResolvedPlacement>,
    pub parked: Vec<ParkedPlacement>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DragGestureKind {
    Move {
        start_offset: [f32; 2],
    },
    Resize {
        start_size: [f32; 2],
        min_size: [f32; 2],
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DraftSnapshot {
    pub config: DesktopWidgetsConfig,
    pub replaced_ids: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActiveGesture {
    pub widget_id: String,
    pub kind: DragGestureKind,
    pub start_pointer: [f32; 2],
    pub pre_drag_config: DesktopWidgetsConfig,
    pub pre_drag_replaced_ids: BTreeSet<String>,
    pub undo_pushed: bool,
    pub saved_redo_stack: Vec<DraftSnapshot>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExternalConflictPrompt {
    pub disk_digest: String,
    pub conflicting_ids: Vec<String>,
    pub external_config: DesktopWidgetsConfig,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacementEditorState {
    pub editing: bool,
    pub live_config: DesktopWidgetsConfig,
    pub draft_config: DesktopWidgetsConfig,
    pub selected_id: Option<String>,
    pub active_gesture: Option<ActiveGesture>,
    pub snap_guides: Vec<SnapGuide>,
    pub undo_stack: Vec<DraftSnapshot>,
    pub redo_stack: Vec<DraftSnapshot>,
    pub outputs: Vec<LogicalOutput>,
    pub conflict_prompt: Option<ExternalConflictPrompt>,
    pub last_error: Option<String>,
    pub last_base_digest: String,
    pub replaced_ids: BTreeSet<String>,
    pub next_duplicate_seq: u64,
    pub per_output_cap: usize,
    pub session_cap: usize,
}

impl Default for PlacementEditorState {
    fn default() -> Self {
        Self::new(DesktopWidgetsConfig::default(), String::new())
    }
}

impl PlacementEditorState {
    #[must_use]
    pub fn new(live_config: DesktopWidgetsConfig, base_digest: String) -> Self {
        Self {
            editing: false,
            draft_config: live_config.clone(),
            live_config,
            selected_id: None,
            active_gesture: None,
            snap_guides: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            outputs: Vec::new(),
            conflict_prompt: None,
            last_error: None,
            last_base_digest: base_digest,
            replaced_ids: BTreeSet::new(),
            next_duplicate_seq: 1,
            per_output_cap: MAX_WIDGETS_PER_OUTPUT,
            session_cap: MAX_WIDGETS_SESSION_WIDE,
        }
    }

    #[must_use]
    pub fn current_config(&self) -> &DesktopWidgetsConfig {
        if self.editing {
            &self.draft_config
        } else {
            &self.live_config
        }
    }

    #[must_use]
    pub fn primary_output_identity(&self) -> Option<&str> {
        self.outputs
            .iter()
            .find(|o| o.is_primary && o.mirror_source.is_none())
            .or_else(|| self.outputs.iter().find(|o| o.mirror_source.is_none()))
            .map(|o| o.identity.as_str())
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.editing && self.draft_config != self.live_config
    }

    #[must_use]
    pub fn existing_ids(&self) -> BTreeSet<String> {
        self.current_config()
            .widgets
            .iter()
            .map(|w| w.id.clone())
            .collect()
    }

    pub(crate) fn draft_snapshot(&self) -> DraftSnapshot {
        DraftSnapshot {
            config: self.draft_config.clone(),
            replaced_ids: self.replaced_ids.clone(),
        }
    }

    pub(crate) fn restore_snapshot(&mut self, snapshot: DraftSnapshot) -> DraftSnapshot {
        DraftSnapshot {
            config: std::mem::replace(&mut self.draft_config, snapshot.config),
            replaced_ids: std::mem::replace(&mut self.replaced_ids, snapshot.replaced_ids),
        }
    }

    pub(crate) fn push_undo(&mut self) {
        self.undo_stack.push(self.draft_snapshot());
        self.redo_stack.clear();
    }

    pub(crate) fn validate_selection(&mut self) {
        if let Some(sel) = &self.selected_id
            && !self.draft_config.widgets.iter().any(|w| &w.id == sel)
        {
            self.selected_id = None;
        }
    }

    pub(crate) fn draft_widget_mut(&mut self, id: &str) -> Option<&mut DesktopWidgetPlacement> {
        self.draft_config.widgets.iter_mut().find(|w| w.id == id)
    }

    pub(crate) fn neighbor_rects(&self, exclude_id: &str, output_id: &str) -> Vec<Rect> {
        let Some(output) = self.outputs.iter().find(|o| o.identity == output_id) else {
            return Vec::new();
        };
        let primary = self.primary_output_identity();
        self.draft_config
            .widgets
            .iter()
            .filter(|w| w.id != exclude_id && w.enabled)
            .filter(|w| w.workspace == "all" || w.workspace == output.active_workspace)
            .filter(|w| {
                let target = if w.output == "primary" {
                    primary
                } else {
                    Some(w.output.as_str())
                };
                target == Some(output_id)
            })
            .map(|w| {
                kylver_core::desktop_widgets::placement::resolve_widget_rect(
                    output.usable_rect,
                    (w.size[0], w.size[1]),
                    WidgetAnchor::from(w.anchor),
                    (w.offset[0], w.offset[1]),
                )
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlacementEditorAction {
    UpdateOutputs(Vec<LogicalOutput>),
    EnterEditor,
    Select(Option<String>),
    AddWidget(DesktopWidgetPlacement),
    ReplaceWidget(DesktopWidgetPlacement),
    RemoveWidget {
        id: String,
    },
    DuplicateWidget {
        source_id: String,
    },
    ResetPlacement {
        id: String,
        preferred_size: [f32; 2],
    },
    MoveToCurrentOutput {
        id: String,
        output_identity: String,
    },
    SetAnchor {
        id: String,
        anchor: ConfigAnchor,
    },
    SetOffset {
        id: String,
        offset: [f32; 2],
    },
    SetSize {
        id: String,
        size: [f32; 2],
    },
    SetOpacity {
        id: String,
        opacity: f32,
    },
    SetInteractive {
        id: String,
        interactive: bool,
    },
    SetPrivate {
        id: String,
        private: bool,
    },
    SetEnabled {
        id: String,
        enabled: bool,
    },
    SetWorkspace {
        id: String,
        workspace: String,
    },
    SetPluginSettings {
        id: String,
        settings: BTreeMap<String, toml::Value>,
    },
    MoveForward {
        id: String,
    },
    MoveBack {
        id: String,
    },
    Nudge {
        id: String,
        dx: i32,
        dy: i32,
        shift: bool,
    },
    BeginDrag {
        id: String,
        kind: DragGestureKind,
        pointer: [f32; 2],
    },
    UpdateDrag {
        pointer: [f32; 2],
        alt_held: bool,
    },
    EndDrag,
    Undo,
    Redo,
    Escape,
    Done,
    SaveSucceeded {
        saved_digest: String,
    },
    SaveFailed {
        error: String,
    },
    Cancel,
    ExternalConfigChanged {
        disk_digest: String,
        external_config: DesktopWidgetsConfig,
    },
    ResolveConflictReload,
    ResolveConflictKeepDraft,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlacementEditorEffect {
    SaveConfig(DesktopWidgetsConfig),
    ZeroGrantsForPlacement { placement_id: String },
    RemoveGrantsForPlacement { placement_id: String },
    RestoreLiveArrangement,
    RecomputeLayout,
    EditorClosed { committed: bool },
}
