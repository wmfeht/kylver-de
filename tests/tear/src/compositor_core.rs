use std::collections::BTreeSet;

use kylver_core::{
    Action, ActiveGrab, CompositorState, Direction, Effect, MAX_MASTER_RATIO, MIN_MASTER_RATIO,
    Rect, ResizeEdges, Size, WindowId, WindowPose, WindowState, reduce,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

// Windows created during global overview start with a default pose. Closing it
// restores that pose until their workspace is laid out on a visible output.
pub(super) fn valid_pose_size(state: &CompositorState, win: &WindowState) -> bool {
    let pose = &win.desired_pose;
    if pose.hidden || (pose.rect.width > 0.0 && pose.rect.height > 0.0) {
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

fn check_activation(app: &CoreApp) -> Result<(), Failure> {
    let s = &app.state;
    // Move grabs, like overview, defer activation until configure resumes.
    if matches!(s.active_grab(), Some(ActiveGrab::Move { .. })) {
        if app
            .last_effects
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        {
            return Err(Failure::assert(
                "move-no-configure",
                "configured during move",
            ));
        }
        return Ok(());
    }
    if s.is_overview_active() {
        return Ok(());
    }
    for &id in s.window_order() {
        let win = s.window(id).unwrap();
        let expected_activated = s.focused_window() == Some(id);
        if win.activated != expected_activated {
            return Err(Failure::assert(
                "activated-matches-focus",
                format!(
                    "window {:?} (ws {}) activated={} but focused={:?} (active ws {})",
                    id,
                    win.workspace,
                    win.activated,
                    s.focused_window(),
                    s.active_workspace()
                ),
            ));
        }
    }
    Ok(())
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

        let core_action = match action {
            CoreAction::AddWindow => {
                let id = app.state.allocate_window_id();
                Action::WindowAdded { id }
            }
            CoreAction::RemoveWindow(id) => Action::WindowRemoved { id: WindowId(id) },
            CoreAction::SwitchWorkspace(ws) => Action::SwitchWorkspace(ws),
            CoreAction::FocusWorkspaceDelta(d) => Action::FocusWorkspaceDelta(d),
            CoreAction::FocusWorkspacePrevious => Action::FocusWorkspacePrevious,
            CoreAction::MoveFocusedToWorkspace(ws) => Action::MoveFocusedToWorkspace(ws),
            CoreAction::MoveWindowsToWorkspace { ids, ws } => Action::MoveWindowsToWorkspace {
                windows: ids.into_iter().map(WindowId).collect(),
                workspace: ws,
            },
            CoreAction::FocusWindow(id) => Action::FocusWindow { id: WindowId(id) },
            CoreAction::FocusNext => Action::FocusNext,
            CoreAction::FocusPrev => Action::FocusPrev,
            CoreAction::FocusDirection(d) => Action::FocusDirection(d.into()),
            CoreAction::MoveDirection(d) => Action::MoveDirection(d.into()),
            CoreAction::SwapMaster => Action::SwapMaster,
            CoreAction::ToggleFloating(id) => Action::ToggleFloating { id: WindowId(id) },
            CoreAction::ToggleFocusedFloating => Action::ToggleFocusedFloating,
            CoreAction::ToggleFullscreen => Action::ToggleFullscreen,
            CoreAction::SetFullscreen { id, fullscreen } => Action::SetFullscreen {
                id: WindowId(id),
                fullscreen,
            },
            CoreAction::SwitchFocusFloatingTiling => Action::SwitchFocusBetweenFloatingAndTiling,
            CoreAction::ResizeMaster(pct) => Action::ResizeMaster {
                delta: (pct as f32) / 100.0,
            },
            CoreAction::ResizeFocused { dx, dy } => Action::ResizeFocused {
                dx: dx as f32,
                dy: dy as f32,
            },
            CoreAction::BeginMove { id, x, y } => Action::BeginMove {
                window: WindowId(id),
                pointer: (x as f32, y as f32),
            },
            CoreAction::BeginResize { id, x, y } => Action::BeginResize {
                window: WindowId(id),
                pointer: (x as f32, y as f32),
                edges: Some(ResizeEdges::BOTTOM_RIGHT),
            },
            CoreAction::UpdateGrab { x, y } => Action::UpdateGrab {
                pointer: (x as f32, y as f32),
            },
            CoreAction::EndGrab => Action::EndGrab,
            CoreAction::OpenOverview => Action::OpenOverview,
            CoreAction::CloseOverview { confirm } => Action::CloseOverview {
                mode: if confirm {
                    kylver_core::CloseOverviewMode::Confirm
                } else {
                    kylver_core::CloseOverviewMode::Cancel
                },
            },
            CoreAction::OverviewSelectDelta(d) => Action::OverviewSelectDelta(d),
            CoreAction::OverviewSwitchWorkspaceDelta(d) => Action::OverviewSwitchWorkspaceDelta(d),
            CoreAction::OverviewFilterAppend(s) => Action::OverviewFilterAppend(s),
            CoreAction::OverviewFilterClear => Action::OverviewFilterClear,
            CoreAction::SetWindowTitle { id, title } => Action::WindowMetadataChanged {
                id: WindowId(id),
                app_id: format!("app.{title}"),
                title,
            },
            CoreAction::SetFloatingRect { id, x, y, w, h } => Action::SetFloatingRect {
                id: WindowId(id),
                rect: Rect::new(x as f32, y as f32, w as f32, h as f32),
            },
            CoreAction::CycleWorkspaceLayout => Action::CycleWorkspaceLayout,
            CoreAction::OutputResized { w, h } => Action::OutputResized(Size::new(w, h)),
            CoreAction::SetTopInset(inset) => Action::SetTopInset(inset),
        };
        app.last_effects = reduce(&mut app.state, core_action);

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
        if app.state.is_overview_active()
            && app
                .last_effects
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        {
            app.post_check_err = Some((
                "overview-no-configure".to_owned(),
                format!(
                    "emitted ConfigureWindow while overview active: {:?}",
                    app.last_effects
                ),
            ));
        }

        if pre_overview.active && is_close_confirm {
            if app.state.is_overview_active() {
                app.post_check_err = Some((
                    "overview-close-deactivates".to_owned(),
                    "overview still active after CloseOverview(confirm=true)".to_owned(),
                ));
            } else if let Some(sel) = pre_overview.selected
                && app
                    .state
                    .window(sel)
                    .is_some_and(|w| w.workspace == app.state.active_workspace())
                && app.state.focused_window() != Some(sel)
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

        if pre_overview.active && is_close_cancel {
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
                && app
                    .state
                    .window(orig)
                    .is_some_and(|w| w.workspace == pre_overview.origin_workspace)
                && app.state.focused_window() != Some(orig)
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

        if is_ws_prev && pre_prev_ws != pre_active_ws && !pre_overview.active {
            if app.state.active_workspace() != pre_prev_ws {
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

    fn state(&self) -> () {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<CoreAction>> {
        let s = &w.app::<CoreApp>("core").state;
        let ids: Vec<u64> = s.window_order().iter().map(|id| id.0).collect();

        let active_ids: Vec<u64> = s
            .active_workspace_window_order()
            .into_iter()
            .map(|id| id.0)
            .collect();

        let mut out = Vec::new();
        if ids.len() < 5 {
            out.push(Choice::exact(CoreAction::AddWindow).weight(4));
        }
        for &id in &ids {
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
        for &id in &active_ids {
            out.push(Choice::exact(CoreAction::FocusWindow(id)));
        }

        if ids.len() >= 2 {
            out.push(Choice::exact(CoreAction::MoveWindowsToWorkspace {
                ids: vec![ids[0], ids[1]],
                ws: 2,
            }));
        }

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
        let s = &app.state;

        // 1. Workspace IDs are 1-based.
        if s.active_workspace() < 1 || s.prev_workspace() < 1 {
            return Err(Failure::assert(
                "workspace-id-positive",
                format!(
                    "active={} prev={}",
                    s.active_workspace(),
                    s.prev_workspace()
                ),
            ));
        }

        // 2. master_ratio is finite and within bounds.
        let ratio = s.master_ratio();
        if !ratio.is_finite() || ratio < MIN_MASTER_RATIO - 1e-4 || ratio > MAX_MASTER_RATIO + 1e-4
        {
            return Err(Failure::assert(
                "master-ratio-bounds",
                format!("master_ratio={ratio}"),
            ));
        }

        // 3. window_order has no duplicates and every entry exists in windows map.
        let mut seen = BTreeSet::new();
        for &id in s.window_order() {
            if !seen.insert(id) {
                return Err(Failure::assert(
                    "order-unique",
                    format!("duplicate window {:?} in order", id),
                ));
            }
            if s.window(id).is_none() {
                return Err(Failure::assert(
                    "order-exists",
                    format!("window {:?} in order missing from map", id),
                ));
            }
        }

        // 4. Focused window must exist and belong to the active workspace.
        let active_ws_windows = s.active_workspace_window_order();
        if let Some(fid) = s.focused_window() {
            let Some(win) = s.window(fid) else {
                return Err(Failure::assert(
                    "focused-exists",
                    format!("focused window {:?} does not exist", fid),
                ));
            };
            if win.workspace != s.active_workspace() {
                return Err(Failure::assert(
                    "focused-on-active-workspace",
                    format!(
                        "focused window {:?} is on ws {}, active ws is {}",
                        fid,
                        win.workspace,
                        s.active_workspace()
                    ),
                ));
            }
        } else if !active_ws_windows.is_empty() {
            return Err(Failure::assert(
                "non-empty-active-ws-has-focus",
                format!(
                    "active ws {} has {} windows ({:?}) but focused is None",
                    s.active_workspace(),
                    active_ws_windows.len(),
                    active_ws_windows
                ),
            ));
        }

        // 5. Activation follows focus when configure is not deferred.
        check_activation(app)?;

        // 6. Active grab references an existing window on the active workspace, and drop target is valid.
        if let Some(grab) = s.active_grab() {
            let gid = s.grabbed_window().unwrap();
            let Some(gwin) = s.window(gid) else {
                return Err(Failure::assert(
                    "grab-window-exists",
                    format!("active grab references missing window {:?}", gid),
                ));
            };
            if gwin.workspace != s.active_workspace() {
                return Err(Failure::assert(
                    "grab-window-on-active-workspace",
                    format!(
                        "active grab window {:?} is on ws {}, active ws is {}",
                        gid,
                        gwin.workspace,
                        s.active_workspace()
                    ),
                ));
            }
            if let ActiveGrab::Move {
                hovered_target: Some(tid),
                ..
            } = grab
            {
                if *tid == gid {
                    return Err(Failure::assert(
                        "grab-drop-target-not-self",
                        format!("grabbed window {:?} is its own drop target", gid),
                    ));
                }
                if s.window(*tid)
                    .is_none_or(|tw| tw.workspace != s.active_workspace() || tw.floating)
                {
                    return Err(Failure::assert(
                        "grab-drop-target-valid",
                        format!("invalid drop target {:?}", tid),
                    ));
                }
            }
        }

        // 7. Every window pose has finite geometry and positive dimensions when visible.
        for &id in s.window_order() {
            let win = s.window(id).unwrap();
            let p = &win.desired_pose;
            if !p.rect.x.is_finite()
                || !p.rect.y.is_finite()
                || !p.rect.width.is_finite()
                || !p.rect.height.is_finite()
                || !p.scale.is_finite()
                || !p.rotation.is_finite()
                || !p.opacity.is_finite()
            {
                return Err(Failure::assert(
                    "pose-finite",
                    format!("window {:?} has non-finite pose: {:?}", id, p),
                ));
            }
            if !valid_pose_size(s, win) {
                return Err(Failure::assert(
                    "pose-positive-size",
                    format!("visible window {:?} has non-positive rect {:?}", id, p.rect),
                ));
            }
            if !win.weight.is_finite() || win.weight <= 0.0 {
                return Err(Failure::assert(
                    "weight-positive-finite",
                    format!("window {:?} has invalid weight {}", id, win.weight),
                ));
            }
        }

        // 8. Overview state consistency.
        let ov = s.overview();
        if ov.active {
            if ov.workspace != s.active_workspace() {
                return Err(Failure::assert(
                    "overview-workspace-matches-active",
                    format!(
                        "overview.workspace={} != active_workspace={}",
                        ov.workspace,
                        s.active_workspace()
                    ),
                ));
            }
            if ov.filter_query.trim().is_empty() && ov.items != ov.all_items {
                return Err(Failure::assert(
                    "overview-empty-filter-matches-all",
                    format!(
                        "filter_query is empty but items={:?} != all_items={:?}",
                        ov.items, ov.all_items
                    ),
                ));
            }
            // Global overview covers the entire window order across workspaces.
            let all: BTreeSet<_> = ov.all_items.iter().copied().collect();
            if all != seen || all.len() != ov.all_items.len() {
                return Err(Failure::assert(
                    "overview-global-windows",
                    format!("overview {:?} does not cover {seen:?} once", ov.all_items),
                ));
            }
            for &oid in &ov.items {
                if !all.contains(&oid) {
                    return Err(Failure::assert(
                        "overview-item-valid",
                        format!("overview item {oid:?} missing from global window order"),
                    ));
                }
            }
            if let Some(sel) = ov.selected
                && !ov.items.contains(&sel)
            {
                return Err(Failure::assert(
                    "overview-selected-in-items",
                    format!("overview selected {:?} not in items {:?}", sel, ov.items),
                ));
            }
        }

        // 9. SetKeyboardFocus effect (if emitted) must match final focused_window.
        if let Some(Effect::SetKeyboardFocus { id }) = app
            .last_effects
            .iter()
            .rev()
            .find(|e| matches!(e, Effect::SetKeyboardFocus { .. }))
        {
            if *id != s.focused_window() {
                return Err(Failure::assert(
                    "focus-effect-matches-state",
                    format!(
                        "last SetKeyboardFocus effect was {:?} but focused_window is {:?}",
                        id,
                        s.focused_window()
                    ),
                ));
            }
        }

        Ok(())
    }
}
