// SPDX-License-Identifier: MIT

mod invariants;

use kylver_core::{
    Action, CloseOverviewMode, CompositorState, Direction, Effect, OverviewState, Rect,
    ResizeEdges, Size, WindowId, WindowPose, WindowState, reduce,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

// Windows created during global overview start with a default pose. Closing it
// restores that pose until their workspace is laid out on a visible output.
pub(super) fn valid_pose_size(state: &CompositorState, win: &WindowState) -> bool {
    let pose = &win.desired_pose;
    if pose.hidden || positive_size(&pose.rect) {
        return true;
    }
    let offscreen = !state.is_overview_active() && !state.is_workspace_visible(win.workspace);
    offscreen && win.desired_pose == WindowPose::default()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CoreAction {
    AddWindow,
    RemoveWindow(u64),
    SwitchWorkspace(u32),
    FocusWorkspaceDelta(i32),
    FocusWorkspacePrevious,
    MoveFocusedToWorkspace(u32),
    MoveWindowsToWorkspace {
        ids: Vec<u64>,
        ws: u32,
    },
    FocusWindow(u64),
    FocusNext,
    FocusPrev,
    FocusDirection(Dir),
    MoveDirection(Dir),
    SwapMaster,
    ToggleFloating(u64),
    ToggleFocusedFloating,
    ToggleFullscreen,
    SetFullscreen {
        id: u64,
        fullscreen: bool,
    },
    SwitchFocusFloatingTiling,
    ResizeMaster(i32),
    ResizeFocused {
        dx: i32,
        dy: i32,
    },
    BeginMove {
        id: u64,
        x: i32,
        y: i32,
    },
    BeginResize {
        id: u64,
        x: i32,
        y: i32,
    },
    UpdateGrab {
        x: i32,
        y: i32,
    },
    EndGrab,
    OpenOverview,
    CloseOverview {
        confirm: bool,
    },
    OverviewSelectDelta(i32),
    OverviewSwitchWorkspaceDelta(i32),
    OverviewFilterAppend(String),
    OverviewFilterClear,
    SetWindowTitle {
        id: u64,
        title: String,
    },
    SetFloatingRect {
        id: u64,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    CycleWorkspaceLayout,
    OutputResized {
        w: i32,
        h: i32,
    },
    SetTopInset(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl From<Dir> for Direction {
    fn from(d: Dir) -> Self {
        match d {
            Dir::Left => Direction::Left,
            Dir::Right => Direction::Right,
            Dir::Up => Direction::Up,
            Dir::Down => Direction::Down,
        }
    }
}

pub struct CoreApp {
    pub state: CompositorState,
    pub last_effects: Vec<Effect>,
    pub post_check_err: Option<(String, String)>,
}

fn positive_size(rect: &Rect) -> bool {
    rect.width > 0.0 && rect.height > 0.0
}

fn close_mode(confirm: bool) -> CloseOverviewMode {
    if confirm {
        CloseOverviewMode::Confirm
    } else {
        CloseOverviewMode::Cancel
    }
}

fn window_metadata(id: u64, title: String) -> Action {
    Action::WindowMetadataChanged {
        id: WindowId(id),
        app_id: format!("app.{title}"),
        title,
    }
}

impl CoreApp {
    fn configured_window(&self) -> bool {
        self.last_effects
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    }
}

fn check_layout_effects(
    app: &mut CoreApp,
    is_same_ws_switch: bool,
    pre_active_ws: u32,
    pre_active_layout: &str,
) {
    // Switching to the already-active workspace via hotkey (Mod+1..5) must never swap layout.
    if is_same_ws_switch && app.state.active_layout_id() != pre_active_layout {
        app.post_check_err = Some((
            "switch-same-workspace-no-layout-cycle".to_owned(),
            format!(
                "SwitchWorkspace({pre_active_ws}) unexpectedly changed layout from {pre_active_layout} to {}",
                app.state.active_layout_id()
            ),
        ));
    }

    // Critical invariant: while overview is active, never emit ConfigureWindow size changes.
    if app.state.is_overview_active() && app.configured_window() {
        app.post_check_err = Some((
            "overview-no-configure".to_owned(),
            format!(
                "emitted ConfigureWindow while overview active: {:?}",
                app.last_effects
            ),
        ));
    }
}

impl CoreAction {
    fn into_action(self, state: &mut CompositorState) -> Action {
        use CoreAction::*;
        match self {
            AddWindow => Action::WindowAdded {
                id: state.allocate_window_id(),
            },
            RemoveWindow(id) => Action::WindowRemoved { id: WindowId(id) },
            SwitchWorkspace(ws) => Action::SwitchWorkspace(ws),
            FocusWorkspaceDelta(d) => Action::FocusWorkspaceDelta(d),
            FocusWorkspacePrevious => Action::FocusWorkspacePrevious,
            MoveFocusedToWorkspace(ws) => Action::MoveFocusedToWorkspace(ws),
            MoveWindowsToWorkspace { ids, ws } => Action::MoveWindowsToWorkspace {
                windows: ids.into_iter().map(WindowId).collect(),
                workspace: ws,
            },
            FocusWindow(id) => Action::FocusWindow { id: WindowId(id) },
            FocusNext => Action::FocusNext,
            FocusPrev => Action::FocusPrev,
            FocusDirection(d) => Action::FocusDirection(d.into()),
            MoveDirection(d) => Action::MoveDirection(d.into()),
            SwapMaster => Action::SwapMaster,
            ToggleFloating(id) => Action::ToggleFloating { id: WindowId(id) },
            ToggleFocusedFloating => Action::ToggleFocusedFloating,
            ToggleFullscreen => Action::ToggleFullscreen,
            SetFullscreen { id, fullscreen } => Action::SetFullscreen {
                id: WindowId(id),
                fullscreen,
            },
            SwitchFocusFloatingTiling => Action::SwitchFocusBetweenFloatingAndTiling,
            ResizeMaster(pct) => Action::ResizeMaster {
                delta: (pct as f32) / 100.0,
            },
            ResizeFocused { dx, dy } => Action::ResizeFocused {
                dx: dx as f32,
                dy: dy as f32,
            },
            BeginMove { id, x, y } => Action::BeginMove {
                window: WindowId(id),
                pointer: (x as f32, y as f32),
            },
            BeginResize { id, x, y } => Action::BeginResize {
                window: WindowId(id),
                pointer: (x as f32, y as f32),
                edges: Some(ResizeEdges::BOTTOM_RIGHT),
            },
            UpdateGrab { x, y } => Action::UpdateGrab {
                pointer: (x as f32, y as f32),
            },
            EndGrab => Action::EndGrab,
            OpenOverview => Action::OpenOverview,
            CloseOverview { confirm } => Action::CloseOverview {
                mode: close_mode(confirm),
            },
            OverviewSelectDelta(d) => Action::OverviewSelectDelta(d),
            OverviewSwitchWorkspaceDelta(d) => Action::OverviewSwitchWorkspaceDelta(d),
            OverviewFilterAppend(s) => Action::OverviewFilterAppend(s),
            OverviewFilterClear => Action::OverviewFilterClear,
            SetWindowTitle { id, title } => window_metadata(id, title),
            SetFloatingRect { id, x, y, w, h } => Action::SetFloatingRect {
                id: WindowId(id),
                rect: Rect::new(x as f32, y as f32, w as f32, h as f32),
            },
            CycleWorkspaceLayout => Action::CycleWorkspaceLayout,
            OutputResized { w, h } => Action::OutputResized(Size::new(w, h)),
            SetTopInset(inset) => Action::SetTopInset(inset),
        }
    }
}

fn check_confirmation(app: &mut CoreApp, pre_overview: &OverviewState) {
    if app.state.is_overview_active() {
        app.post_check_err = Some((
            "overview-close-deactivates".to_owned(),
            "overview still active after CloseOverview(confirm=true)".to_owned(),
        ));
    } else if let Some(sel) = pre_overview.selected
        && missed_focus(&app.state, sel, || app.state.active_workspace())
    {
        app.post_check_err = Some((
            "overview-confirm-focuses-selected".to_owned(),
            format!(
                "confirmed overview with selected={:?} but focused={:?}",
                sel,
                app.state.focused_window()
            ),
        ));
    }
}

fn missed_focus(state: &CompositorState, id: WindowId, workspace: impl FnOnce() -> u32) -> bool {
    state.window(id).is_some_and(|w| w.workspace == workspace())
        && state.focused_window() != Some(id)
}

fn check_cancellation(app: &mut CoreApp, pre_overview: &OverviewState) {
    if app.state.active_workspace() != pre_overview.origin_workspace {
        app.post_check_err = Some((
            "overview-cancel-restores-workspace".to_owned(),
            format!(
                "cancelled overview expected origin_workspace={} but got {}",
                pre_overview.origin_workspace,
                app.state.active_workspace()
            ),
        ));
    } else if let Some(orig) = pre_overview.origin_window
        && missed_focus(&app.state, orig, || pre_overview.origin_workspace)
    {
        app.post_check_err = Some((
            "overview-cancel-restores-focus".to_owned(),
            format!(
                "cancelled overview expected origin_window={:?} but focused={:?}",
                orig,
                app.state.focused_window()
            ),
        ));
    }
}

fn check_previous_workspace(
    app: &mut CoreApp,
    pre_active_ws: u32,
    pre_prev_ws: u32,
    overview_active: bool,
) {
    let can_switch = pre_prev_ws != pre_active_ws && !overview_active;
    if can_switch && app.state.active_workspace() != pre_prev_ws {
        app.post_check_err = Some((
            "focus-workspace-previous".to_owned(),
            format!(
                "FocusWorkspacePrevious from {} (prev={}) went to {}",
                pre_active_ws,
                pre_prev_ws,
                app.state.active_workspace()
            ),
        ));
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CoreSnapshot {
    pub active_workspace: u32,
    pub prev_workspace: u32,
    pub window_count: usize,
    pub focused: Option<u64>,
    pub grabbed: Option<u64>,
    pub overview_active: bool,
    pub layout_id: String,
    pub master_ratio: f32,
}

pub struct CoreHost;

impl Host for CoreHost {
    type App = CoreApp;
    type Action = CoreAction;
    type Reply = ();
    type Snap = CoreSnapshot;

    fn open(&self, _ctx: &HostCtx) -> Result<CoreApp, Failure> {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let _ = reduce(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec!["kylver.master".to_owned(), "kylver.floating".to_owned()],
                default_layout: "kylver.master".to_owned(),
            },
        );
        Ok(CoreApp {
            state,
            last_effects: Vec::new(),
            post_check_err: None,
        })
    }

    fn act(&self, app: &mut CoreApp, action: CoreAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.post_check_err = None;
        let pre_overview = app.state.overview().clone();
        let pre_active_ws = app.state.active_workspace();
        let pre_active_layout = app.state.active_layout_id().to_owned();
        let pre_prev_ws = app.state.prev_workspace();
        let is_close_confirm = matches!(action, CoreAction::CloseOverview { confirm: true });
        let is_close_cancel = matches!(action, CoreAction::CloseOverview { confirm: false });
        let is_ws_prev = matches!(action, CoreAction::FocusWorkspacePrevious);
        let is_same_ws_switch =
            matches!(action, CoreAction::SwitchWorkspace(ws) if ws.max(1) == pre_active_ws);

        let core_action = action.into_action(&mut app.state);
        app.last_effects = reduce(&mut app.state, core_action);

        check_layout_effects(app, is_same_ws_switch, pre_active_ws, &pre_active_layout);
        if pre_overview.active && is_close_confirm {
            check_confirmation(app, &pre_overview);
        }
        if pre_overview.active && is_close_cancel {
            check_cancellation(app, &pre_overview);
        }
        if is_ws_prev {
            check_previous_workspace(app, pre_active_ws, pre_prev_ws, pre_overview.active);
        }

        Ok(())
    }

    fn observe(&self, app: &CoreApp, _ctx: &HostCtx) -> Option<CoreSnapshot> {
        Some(CoreSnapshot {
            active_workspace: app.state.active_workspace(),
            prev_workspace: app.state.prev_workspace(),
            window_count: app.state.window_order().len(),
            focused: app.state.focused_window().map(|w| w.0),
            grabbed: app.state.grabbed_window().map(|w| w.0),
            overview_active: app.state.is_overview_active(),
            layout_id: app.state.active_layout_id().to_owned(),
            master_ratio: app.state.master_ratio(),
        })
    }
}

pub struct CompositorCoreTest;

impl Test for CompositorCoreTest {
    type State = ();
    type Action = CoreAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "compositor-core".to_owned(),
            description: Some("Pure Elm reducer invariants for kylver-core".to_owned()),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["core".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("core", CoreHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<CoreAction>> {
        let s = &w.app::<CoreApp>("core").state;
        let ids: Vec<u64> = s.window_order().iter().map(|id| id.0).collect();

        let active_ids: Vec<u64> = s
            .active_workspace_window_order()
            .into_iter()
            .map(|id| id.0)
            .collect();

        let mut out = Vec::new();
        window_choices(&mut out, &ids, &active_ids);
        for ws in 1..=3 {
            out.push(Choice::exact(CoreAction::SwitchWorkspace(ws)).weight(2));
            out.push(Choice::exact(CoreAction::MoveFocusedToWorkspace(ws)));
        }
        out.push(Choice::exact(CoreAction::FocusWorkspaceDelta(1)));
        out.push(Choice::exact(CoreAction::FocusWorkspaceDelta(-1)));
        out.push(Choice::exact(CoreAction::FocusWorkspacePrevious));
        out.push(Choice::exact(CoreAction::FocusNext));
        out.push(Choice::exact(CoreAction::FocusPrev));
        out.push(Choice::exact(CoreAction::FocusDirection(Dir::Left)));
        out.push(Choice::exact(CoreAction::FocusDirection(Dir::Right)));
        out.push(Choice::exact(CoreAction::MoveDirection(Dir::Right)));
        out.push(Choice::exact(CoreAction::SwapMaster));
        out.push(Choice::exact(CoreAction::ToggleFocusedFloating));
        out.push(Choice::exact(CoreAction::ToggleFullscreen));
        out.push(Choice::exact(CoreAction::SwitchFocusFloatingTiling));
        out.push(Choice::exact(CoreAction::ResizeMaster(10)));
        out.push(Choice::exact(CoreAction::ResizeMaster(-10)));
        out.push(Choice::exact(CoreAction::ResizeFocused { dx: 80, dy: 40 }));
        out.push(Choice::exact(CoreAction::CycleWorkspaceLayout));
        out.push(Choice::exact(CoreAction::OutputResized { w: 1280, h: 720 }));
        out.push(Choice::exact(CoreAction::OutputResized {
            w: 1920,
            h: 1080,
        }));
        out.push(Choice::exact(CoreAction::SetTopInset(32)));
        out.push(Choice::exact(CoreAction::SetTopInset(0)));

        if s.active_grab().is_some() {
            out.push(Choice::exact(CoreAction::UpdateGrab { x: 800, y: 400 }).weight(3));
            out.push(Choice::exact(CoreAction::UpdateGrab { x: 1400, y: 700 }).weight(2));
            out.push(Choice::exact(CoreAction::EndGrab).weight(3));
        }

        if s.is_overview_active() {
            out.push(Choice::exact(CoreAction::CloseOverview { confirm: true }).weight(3));
            out.push(Choice::exact(CoreAction::CloseOverview { confirm: false }).weight(3));
            out.push(Choice::exact(CoreAction::OverviewSelectDelta(1)).weight(2));
            out.push(Choice::exact(CoreAction::OverviewSwitchWorkspaceDelta(1)).weight(2));
            out.push(Choice::exact(CoreAction::OverviewFilterAppend(
                "t".to_owned(),
            )));
            out.push(Choice::exact(CoreAction::OverviewFilterClear));
        } else {
            out.push(Choice::exact(CoreAction::OpenOverview).weight(3));
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: CoreAction) -> Result<(), Failure> {
        w.send("core", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<CoreApp>("core");
        if let Some((ref name, ref msg)) = app.post_check_err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        invariants::check(app)
    }
}

fn window_choices(out: &mut Vec<Choice<CoreAction>>, ids: &[u64], active_ids: &[u64]) {
    if ids.len() < 5 {
        out.push(Choice::exact(CoreAction::AddWindow).weight(4));
    }
    for &id in ids {
        out.push(Choice::exact(CoreAction::RemoveWindow(id)).weight(2));
        out.push(Choice::exact(CoreAction::ToggleFloating(id)));
        out.push(Choice::exact(CoreAction::SetFullscreen {
            id,
            fullscreen: true,
        }));
        out.push(Choice::exact(CoreAction::SetFullscreen {
            id,
            fullscreen: false,
        }));
        out.push(Choice::exact(CoreAction::BeginMove { id, x: 200, y: 200 }));
        out.push(Choice::exact(CoreAction::BeginResize {
            id,
            x: 500,
            y: 500,
        }));
        out.push(Choice::exact(CoreAction::SetWindowTitle {
            id,
            title: if id % 2 == 0 {
                "term".to_owned()
            } else {
                "web".to_owned()
            },
        }));
        out.push(Choice::exact(CoreAction::SetFloatingRect {
            id,
            x: 100,
            y: 100,
            w: 400,
            h: 300,
        }));
    }
    for &id in active_ids {
        out.push(Choice::exact(CoreAction::FocusWindow(id)));
    }

    if ids.len() >= 2 {
        out.push(Choice::exact(CoreAction::MoveWindowsToWorkspace {
            ids: vec![ids[0], ids[1]],
            ws: 2,
        }));
    }
}
