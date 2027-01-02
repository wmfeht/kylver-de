// SPDX-License-Identifier: MIT

mod coordinator;
mod io_region;
mod placement;
mod scene;

use std::collections::BTreeMap;

use kylver_core::Rect;
use kylver_shell_core::desktop_widgets::{
    ConfigAnchor, DesktopWidgetPlacement, DesktopWidgetsConfig, DraftSnapshot, LogicalOutput,
    PlacementEditorState,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

pub(crate) type CheckResult = Result<(), (String, String)>;

pub(crate) fn fail(tag: &str, msg: impl Into<String>) -> CheckResult {
    Err((tag.to_owned(), msg.into()))
}

pub(crate) fn ensure(cond: bool, tag: &str, msg: impl Into<String>) -> CheckResult {
    if cond { Ok(()) } else { fail(tag, msg) }
}

pub(crate) fn make_output(
    identity: &str,
    primary: bool,
    mirror_source: Option<&str>,
    usable_rect: Rect,
) -> LogicalOutput {
    LogicalOutput {
        identity: identity.to_owned(),
        connector: identity.to_owned(),
        is_primary: primary,
        mirror_source: mirror_source.map(str::to_owned),
        usable_rect,
        active_workspace: "1".to_owned(),
    }
}

pub(crate) fn default_outputs() -> Vec<LogicalOutput> {
    vec![
        make_output("DP-1", true, None, Rect::new(0.0, 32.0, 1280.0, 688.0)),
        make_output("HDMI-1", false, None, Rect::new(0.0, 0.0, 1920.0, 1080.0)),
        make_output(
            "MIRROR-1",
            false,
            Some("DP-1"),
            Rect::new(0.0, 0.0, 1280.0, 720.0),
        ),
    ]
}

pub(crate) fn make_widget(id: &str, plugin: &str, output: &str) -> DesktopWidgetPlacement {
    DesktopWidgetPlacement {
        id: id.to_owned(),
        plugin: plugin.to_owned(),
        output: output.to_owned(),
        workspace: "all".to_owned(),
        anchor: ConfigAnchor::TopLeft,
        offset: [40.0, 40.0],
        size: [200.0, 120.0],
        z: 10,
        opacity: 1.0,
        interactive: true,
        enabled: true,
        private: false,
        settings: BTreeMap::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DesktopWidgetsEditorAction {
    PlacementAnchorsAndClamping,
    PlacementOrderAndCaps,
    PlacementAddDuplicateRemoveReset,
    PlacementMoveResizeSnapAlt,
    PlacementNudgeAndZOrder,
    PlacementNonFiniteGuards,
    PlacementUndoRedoNoopDrag,
    PlacementEscapePreservesRedo,
    PlacementCancelPreservesLive,
    PlacementReplaceRevokeOnlyOnSave,
    PlacementReplaceUndoClearsPendingRevoke,
    PlacementOutputDisconnectMirrorWorkspace,
    PlacementStepEnter,
    PlacementStepOffset {
        dx: i32,
        dy: i32,
        shift: bool,
    },
    PlacementStepUndo,
    PlacementStepRedo,
    PlacementStepDragMove {
        delta_x: i32,
        delta_y: i32,
        alt: bool,
    },
    PlacementStepEscape,
    PlacementStepCancel,
    PlacementStepDone,
    InputRegionMatrix,
    InputRegionLetterboxAndDisabled,
    ExportSanitizationMatrix,
    ImportPreviewAndConfirmMatrix,
    CoordinatorZeroCostAndCaps,
    CoordinatorOutputLockSurfaces,
    CoordinatorFaultQuarantineAndRecovery,
    CoordinatorHotReloadDebounce,
    CoordinatorSubmitDraftConflicts,
    CoordinatorCancelPreservesGrantsAndIpc,
    CoordinatorPermissionsMatrix,
    SceneLoweringMatrix,
}

pub struct DesktopWidgetsEditorApp {
    pub(crate) editor: PlacementEditorState,
    pub(crate) pre_gesture_redo_snapshot: Option<Vec<DraftSnapshot>>,
    pub(crate) steps: u64,
    pub(crate) err: Option<(String, String)>,
}

impl DesktopWidgetsEditorApp {
    fn new() -> Self {
        let mut cfg = DesktopWidgetsConfig {
            enabled: true,
            ..DesktopWidgetsConfig::default()
        };
        cfg.widgets
            .push(make_widget("desk-a", "local.tide", "DP-1"));
        let mut editor = PlacementEditorState::new(cfg, "base-1".to_owned());
        editor.outputs = default_outputs();
        Self {
            editor,
            pre_gesture_redo_snapshot: None,
            steps: 0,
            err: None,
        }
    }

    fn apply(&mut self, action: DesktopWidgetsEditorAction) -> CheckResult {
        use DesktopWidgetsEditorAction::*;
        match action {
            PlacementAnchorsAndClamping
            | PlacementOrderAndCaps
            | PlacementAddDuplicateRemoveReset
            | PlacementMoveResizeSnapAlt
            | PlacementNudgeAndZOrder
            | PlacementNonFiniteGuards
            | PlacementUndoRedoNoopDrag
            | PlacementEscapePreservesRedo
            | PlacementCancelPreservesLive
            | PlacementReplaceRevokeOnlyOnSave
            | PlacementReplaceUndoClearsPendingRevoke
            | PlacementOutputDisconnectMirrorWorkspace
            | PlacementStepEnter
            | PlacementStepOffset { .. }
            | PlacementStepUndo
            | PlacementStepRedo
            | PlacementStepDragMove { .. }
            | PlacementStepEscape
            | PlacementStepCancel
            | PlacementStepDone => placement::apply(self, action),
            InputRegionMatrix
            | InputRegionLetterboxAndDisabled
            | ExportSanitizationMatrix
            | ImportPreviewAndConfirmMatrix => io_region::apply(action),
            CoordinatorZeroCostAndCaps
            | CoordinatorOutputLockSurfaces
            | CoordinatorFaultQuarantineAndRecovery
            | CoordinatorHotReloadDebounce
            | CoordinatorSubmitDraftConflicts
            | CoordinatorCancelPreservesGrantsAndIpc
            | CoordinatorPermissionsMatrix => coordinator::apply(action),
            SceneLoweringMatrix => scene::apply(),
        }
    }

    fn check_invariants(&self) -> CheckResult {
        placement::check_editor_invariants(&self.editor)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct DesktopWidgetsEditorSnap {
    pub editing: bool,
    pub widget_count: usize,
    pub undo_len: usize,
    pub redo_len: usize,
    pub active_gesture: bool,
    pub steps: u64,
}

pub struct DesktopWidgetsEditorHost;

impl Host for DesktopWidgetsEditorHost {
    type App = DesktopWidgetsEditorApp;
    type Action = DesktopWidgetsEditorAction;
    type Reply = ();
    type Snap = DesktopWidgetsEditorSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<DesktopWidgetsEditorApp, Failure> {
        Ok(DesktopWidgetsEditorApp::new())
    }

    fn act(
        &self,
        app: &mut DesktopWidgetsEditorApp,
        action: DesktopWidgetsEditorAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        app.steps = app.steps.saturating_add(1);
        if let Err(err) = app.apply(action).and_then(|()| app.check_invariants()) {
            app.err = Some(err);
        }
        Ok(())
    }

    fn observe(
        &self,
        app: &DesktopWidgetsEditorApp,
        _ctx: &HostCtx,
    ) -> Option<DesktopWidgetsEditorSnap> {
        Some(DesktopWidgetsEditorSnap {
            editing: app.editor.editing,
            widget_count: app.editor.draft_config.widgets.len(),
            undo_len: app.editor.undo_stack.len(),
            redo_len: app.editor.redo_stack.len(),
            active_gesture: app.editor.active_gesture.is_some(),
            steps: app.steps,
        })
    }
}

pub struct DesktopWidgetsEditorTest;

impl Test for DesktopWidgetsEditorTest {
    type State = ();
    type Action = DesktopWidgetsEditorAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "desktop-widgets-editor".to_owned(),
            description: Some(
                "Desktop widget placement persistence, pure Elm editor reducer, input regions, export/import sanitization, coordinator lifecycle, and scene lowering".to_owned(),
            ),
            max_steps: Some(28),
            bug: None,
            services: None,
            hosts: vec!["dw_editor".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("dw_editor", DesktopWidgetsEditorHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<DesktopWidgetsEditorAction>> {
        let app = w.app::<DesktopWidgetsEditorApp>("dw_editor");
        let mut out = stateful_step_choices(app);
        out.extend(matrix_choices());
        out
    }

    fn act(
        &self,
        w: &mut World<'_, ()>,
        action: DesktopWidgetsEditorAction,
    ) -> Result<(), Failure> {
        w.send("dw_editor", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<DesktopWidgetsEditorApp>("dw_editor");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}

fn stateful_step_choices(app: &DesktopWidgetsEditorApp) -> Vec<Choice<DesktopWidgetsEditorAction>> {
    use DesktopWidgetsEditorAction::*;
    let s = app.steps as i32;
    let dx = (s % 3) - 1;
    let dy = ((s / 3) % 3) - 1;
    if !app.editor.editing {
        return vec![Choice::exact(PlacementStepEnter)];
    }
    if app.editor.active_gesture.is_some() {
        return vec![
            Choice::exact(PlacementStepDragMove {
                delta_x: 16,
                delta_y: 8,
                alt: s % 2 == 0,
            }),
            Choice::exact(PlacementStepEscape),
            Choice::exact(PlacementStepCancel),
        ];
    }
    let mut choices = vec![
        Choice::exact(PlacementStepOffset {
            dx: if dx == 0 { 1 } else { dx },
            dy,
            shift: s % 2 == 1,
        }),
        Choice::exact(PlacementStepDragMove {
            delta_x: 24,
            delta_y: 12,
            alt: false,
        }),
        Choice::exact(PlacementStepCancel),
        Choice::exact(PlacementStepDone),
    ];
    if !app.editor.undo_stack.is_empty() {
        choices.push(Choice::exact(PlacementStepUndo));
    }
    if !app.editor.redo_stack.is_empty() {
        choices.push(Choice::exact(PlacementStepRedo));
    }
    choices
}

fn matrix_choices() -> Vec<Choice<DesktopWidgetsEditorAction>> {
    use DesktopWidgetsEditorAction::*;
    vec![
        Choice::exact(PlacementAnchorsAndClamping),
        Choice::exact(PlacementOrderAndCaps),
        Choice::exact(PlacementAddDuplicateRemoveReset),
        Choice::exact(PlacementMoveResizeSnapAlt),
        Choice::exact(PlacementNudgeAndZOrder),
        Choice::exact(PlacementNonFiniteGuards),
        Choice::exact(PlacementUndoRedoNoopDrag),
        Choice::exact(PlacementEscapePreservesRedo),
        Choice::exact(PlacementCancelPreservesLive),
        Choice::exact(PlacementReplaceRevokeOnlyOnSave),
        Choice::exact(PlacementReplaceUndoClearsPendingRevoke),
        Choice::exact(PlacementOutputDisconnectMirrorWorkspace),
        Choice::exact(InputRegionMatrix),
        Choice::exact(InputRegionLetterboxAndDisabled),
        Choice::exact(ExportSanitizationMatrix),
        Choice::exact(ImportPreviewAndConfirmMatrix),
        Choice::exact(CoordinatorZeroCostAndCaps),
        Choice::exact(CoordinatorOutputLockSurfaces),
        Choice::exact(CoordinatorFaultQuarantineAndRecovery),
        Choice::exact(CoordinatorHotReloadDebounce),
        Choice::exact(CoordinatorSubmitDraftConflicts),
        Choice::exact(CoordinatorCancelPreservesGrantsAndIpc),
        Choice::exact(CoordinatorPermissionsMatrix),
        Choice::exact(SceneLoweringMatrix),
    ]
}
