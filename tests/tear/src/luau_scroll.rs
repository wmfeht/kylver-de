use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use kylver_core::{
    Action, CompositorState, Direction, GesturePhase, KeyModifiers, LayoutEffects, LayoutEngine,
    LayoutEvent, LayoutInput, LayoutOutput, LayoutValue, OverviewLayout, OverviewLayoutInput,
    ResizeEdges, Size, WindowId, reduce_with_layout,
};
use kylver_luau::LuauLayoutPlugin;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

pub struct StrictPlugin {
    pub inner: LuauLayoutPlugin,
    pub last_error: Option<String>,
}

impl LayoutEngine for StrictPlugin {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        match self.inner.compute(input) {
            Ok(out) => Ok(out),
            Err(e) => {
                self.last_error = Some(format!("compute error: {e}"));
                Err(e)
            }
        }
    }

    fn on_event(
        &mut self,
        workspace: u32,
        event: &LayoutEvent,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        match self.inner.on_event(workspace, event, input) {
            Ok(fx) => Ok(fx),
            Err(e) => {
                self.last_error = Some(format!("on_event({event:?}) error: {e}"));
                Err(e)
            }
        }
    }

    fn on_command(
        &mut self,
        workspace: u32,
        command: &str,
        args: &BTreeMap<String, LayoutValue>,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        match self.inner.on_command(workspace, command, args, input) {
            Ok(fx) => Ok(fx),
            Err(e) => {
                self.last_error = Some(format!("on_command({command}) error: {e}"));
                Err(e)
            }
        }
    }

    fn overview_order(&mut self, workspace: u32, input: &LayoutInput) -> Option<Vec<WindowId>> {
        self.inner.overview_order(workspace, input)
    }

    fn compute_overview(
        &mut self,
        workspace: u32,
        input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, String> {
        match self.inner.compute_overview(workspace, input) {
            Ok(ov) => Ok(ov),
            Err(e) => {
                self.last_error = Some(format!("compute_overview error: {e}"));
                Err(e)
            }
        }
    }

    fn drop_workspace_state(&mut self, workspace: u32) {
        self.inner.drop_workspace_state(workspace);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LuauLayoutAction {
    AddWindow,
    RemoveWindow(u64),
    SwitchWorkspace(u32),
    MoveFocusedToWorkspace(u32),
    FocusWindow(u64),
    FocusDir(ScrollDir),
    MoveDir(ScrollDir),
    ToggleFloating,
    ToggleFullscreen,
    ScrollCmd(String),
    ScrollCmdWithArg {
        command: String,
        key: String,
        val: String,
    },
    MoveColumnToWorkspace(u32),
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
    GestureSwipe {
        phase: u8,
        dx: i32,
    },
    ScrollAxis {
        dx: i32,
        dy: i32,
    },
    HotReloadPlugin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollDir {
    Left,
    Right,
    Up,
    Down,
}

impl From<ScrollDir> for Direction {
    fn from(d: ScrollDir) -> Self {
        match d {
            ScrollDir::Left => Direction::Left,
            ScrollDir::Right => Direction::Right,
            ScrollDir::Up => Direction::Up,
            ScrollDir::Down => Direction::Down,
        }
    }
}

pub struct LuauLayoutApp {
    pub state: CompositorState,
    pub plugin: StrictPlugin,
    pub scroll_dir: PathBuf,
    pub hot_reload_mismatch: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LuauLayoutSnap {
    pub active_workspace: u32,
    pub layout_id: String,
    pub window_count: usize,
    pub focused: Option<u64>,
    pub overview_active: bool,
    pub grabbed: Option<u64>,
}

pub struct LuauLayoutHost;

impl Host for LuauLayoutHost {
    type App = LuauLayoutApp;
    type Action = LuauLayoutAction;
    type Reply = ();
    type Snap = LuauLayoutSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LuauLayoutApp, Failure> {
        let scroll_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("layouts/scroll");
        let inner = LuauLayoutPlugin::load_dir_with_budget(&scroll_dir, Duration::from_secs(2))
            .map_err(|e| {
                Failure::assert(
                    "scroll-plugin-loaded",
                    format!(
                        "failed to load kylver.scroll from {}: {e}",
                        scroll_dir.display()
                    ),
                )
            })?;
        let mut plugin = StrictPlugin {
            inner,
            last_error: None,
        };

        let mut state = CompositorState::new(Size::new(1920, 1080));
        let _ = reduce_with_layout(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec!["kylver.scroll".to_owned()],
                default_layout: "kylver.scroll".to_owned(),
            },
            Some(&mut plugin),
        );
        Ok(LuauLayoutApp {
            state,
            plugin,
            scroll_dir,
            hot_reload_mismatch: None,
        })
    }

    fn act(
        &self,
        app: &mut LuauLayoutApp,
        action: LuauLayoutAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.plugin.last_error = None;
        app.hot_reload_mismatch = None;
        let pre_reload_poses = if matches!(action, LuauLayoutAction::HotReloadPlugin)
            && !app.state.is_overview_active()
            && app.state.active_grab().is_none()
            && !app.state.snap_tiled_springs()
        {
            Some(
                app.state
                    .active_workspace_window_order()
                    .into_iter()
                    .filter_map(|id| {
                        app.state
                            .window(id)
                            .map(|w| (id, w.desired_pose.rect, w.desired_pose.hidden))
                    })
                    .collect::<Vec<_>>(),
            )
        } else {
            None
        };

        let core_action = match action {
            LuauLayoutAction::AddWindow => {
                let id = app.state.allocate_window_id();
                Action::WindowAdded { id }
            }
            LuauLayoutAction::RemoveWindow(id) => Action::WindowRemoved { id: WindowId(id) },
            LuauLayoutAction::SwitchWorkspace(ws) => Action::SwitchWorkspace(ws),
            LuauLayoutAction::MoveFocusedToWorkspace(ws) => Action::MoveFocusedToWorkspace(ws),
            LuauLayoutAction::FocusWindow(id) => Action::FocusWindow { id: WindowId(id) },
            LuauLayoutAction::FocusDir(d) => Action::FocusDirection(d.into()),
            LuauLayoutAction::MoveDir(d) => Action::MoveDirection(d.into()),
            LuauLayoutAction::ToggleFloating => Action::ToggleFocusedFloating,
            LuauLayoutAction::ToggleFullscreen => Action::ToggleFullscreen,
            LuauLayoutAction::ScrollCmd(command) => Action::LayoutCommand {
                command,
                args: BTreeMap::new(),
            },
            LuauLayoutAction::ScrollCmdWithArg { command, key, val } => {
                let mut args = BTreeMap::new();
                args.insert(key, LayoutValue::String(val));
                Action::LayoutCommand { command, args }
            }
            LuauLayoutAction::MoveColumnToWorkspace(ws) => {
                let mut args = BTreeMap::new();
                args.insert("workspace".to_owned(), LayoutValue::Int(i64::from(ws)));
                Action::LayoutCommand {
                    command: "move_column_to_workspace".to_owned(),
                    args,
                }
            }
            LuauLayoutAction::BeginMove { id, x, y } => Action::BeginMove {
                window: WindowId(id),
                pointer: (x as f32, y as f32),
            },
            LuauLayoutAction::BeginResize { id, x, y } => Action::BeginResize {
                window: WindowId(id),
                pointer: (x as f32, y as f32),
                edges: Some(ResizeEdges::RIGHT),
            },
            LuauLayoutAction::UpdateGrab { x, y } => Action::UpdateGrab {
                pointer: (x as f32, y as f32),
            },
            LuauLayoutAction::EndGrab => Action::EndGrab,
            LuauLayoutAction::OpenOverview => Action::OpenOverview,
            LuauLayoutAction::CloseOverview { confirm } => Action::CloseOverview {
                mode: if confirm {
                    kylver_core::CloseOverviewMode::Confirm
                } else {
                    kylver_core::CloseOverviewMode::Cancel
                },
            },
            LuauLayoutAction::OverviewSelectDelta(d) => Action::OverviewSelectDelta(d),
            LuauLayoutAction::OverviewSwitchWorkspaceDelta(d) => {
                Action::OverviewSwitchWorkspaceDelta(d)
            }
            LuauLayoutAction::OverviewFilterAppend(s) => Action::OverviewFilterAppend(s),
            LuauLayoutAction::OverviewFilterClear => Action::OverviewFilterClear,
            LuauLayoutAction::GestureSwipe { dx, .. } => {
                let _ = reduce_with_layout(
                    &mut app.state,
                    Action::LayoutGesture {
                        phase: GesturePhase::Begin,
                        fingers: 3,
                        dx: 0.0,
                        dy: 0.0,
                        vx: 0.0,
                        vy: 0.0,
                    },
                    Some(&mut app.plugin),
                );
                let _ = reduce_with_layout(
                    &mut app.state,
                    Action::LayoutGesture {
                        phase: GesturePhase::Update,
                        fingers: 3,
                        dx: dx as f32,
                        dy: 0.0,
                        vx: (dx * 4) as f32,
                        vy: 0.0,
                    },
                    Some(&mut app.plugin),
                );
                Action::LayoutGesture {
                    phase: GesturePhase::End,
                    fingers: 3,
                    dx: 0.0,
                    dy: 0.0,
                    vx: (dx * 4) as f32,
                    vy: 0.0,
                }
            }
            LuauLayoutAction::ScrollAxis { dx, dy } => Action::LayoutScrollAxis {
                dx: dx as f32,
                dy: dy as f32,
                modifiers: KeyModifiers {
                    mod_key: true,
                    shift: false,
                    ctrl: false,
                },
            },
            LuauLayoutAction::HotReloadPlugin => {
                let snaps = app.plugin.inner.export_workspace_snapshots();
                let mut reloaded =
                    LuauLayoutPlugin::load_dir_with_budget(&app.scroll_dir, Duration::from_secs(2))
                        .map_err(|e| {
                            Failure::assert("hot-reload-load", format!("reload failed: {e}"))
                        })?;
                reloaded.import_workspace_snapshots(snaps);
                app.plugin.inner = reloaded;
                Action::Relayout
            }
        };
        let _ = reduce_with_layout(&mut app.state, core_action, Some(&mut app.plugin));

        if let Some(before) = pre_reload_poses {
            let after: Vec<_> = app
                .state
                .active_workspace_window_order()
                .into_iter()
                .filter_map(|id| {
                    app.state
                        .window(id)
                        .map(|w| (id, w.desired_pose.rect, w.desired_pose.hidden))
                })
                .collect();
            if before.len() != after.len() {
                app.hot_reload_mismatch = Some(format!(
                    "hot-reload window count changed: {} -> {}",
                    before.len(),
                    after.len()
                ));
            } else {
                for ((id1, r1, h1), (id2, r2, h2)) in before.iter().zip(after.iter()) {
                    if id1 != id2
                        || h1 != h2
                        || (r1.x - r2.x).abs() > 2.0
                        || (r1.y - r2.y).abs() > 2.0
                        || (r1.width - r2.width).abs() > 2.0
                        || (r1.height - r2.height).abs() > 2.0
                    {
                        app.hot_reload_mismatch = Some(format!(
                            "hot-reload changed pose for {:?}: before=({:?}, hidden={}) after=({:?}, hidden={})",
                            id1, r1, h1, r2, h2
                        ));
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &LuauLayoutApp, _ctx: &HostCtx) -> Option<LuauLayoutSnap> {
        Some(LuauLayoutSnap {
            active_workspace: app.state.active_workspace(),
            layout_id: app.state.active_layout_id().to_owned(),
            window_count: app.state.window_order().len(),
            focused: app.state.focused_window().map(|w| w.0),
            overview_active: app.state.is_overview_active(),
            grabbed: app.state.grabbed_window().map(|w| w.0),
        })
    }
}

pub struct LuauScrollTest;

impl Test for LuauScrollTest {
    type State = ();
    type Action = LuauLayoutAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "luau-scroll-layout".to_owned(),
            description: Some(
                "Bundled kylver.scroll Luau layout driven via reduce_with_layout".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["luau".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("luau", LuauLayoutHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<LuauLayoutAction>> {
        let s = &w.app::<LuauLayoutApp>("luau").state;
        let ids: Vec<u64> = s.window_order().iter().map(|id| id.0).collect();
        let active_ids: Vec<u64> = s
            .active_workspace_window_order()
            .into_iter()
            .map(|id| id.0)
            .collect();

        let mut out = Vec::new();
        if ids.len() < 6 {
            out.push(Choice::exact(LuauLayoutAction::AddWindow).weight(4));
        }
        for &id in &ids {
            out.push(Choice::exact(LuauLayoutAction::RemoveWindow(id)).weight(2));
        }
        for &id in &active_ids {
            out.push(Choice::exact(LuauLayoutAction::FocusWindow(id)));
            out.push(Choice::exact(LuauLayoutAction::BeginMove {
                id,
                x: 400,
                y: 300,
            }));
            out.push(Choice::exact(LuauLayoutAction::BeginResize {
                id,
                x: 800,
                y: 300,
            }));
        }

        out.push(Choice::exact(LuauLayoutAction::FocusDir(ScrollDir::Left)).weight(2));
        out.push(Choice::exact(LuauLayoutAction::FocusDir(ScrollDir::Right)).weight(2));
        out.push(Choice::exact(LuauLayoutAction::FocusDir(ScrollDir::Up)));
        out.push(Choice::exact(LuauLayoutAction::FocusDir(ScrollDir::Down)));
        out.push(Choice::exact(LuauLayoutAction::MoveDir(ScrollDir::Left)));
        out.push(Choice::exact(LuauLayoutAction::MoveDir(ScrollDir::Right)));
        out.push(Choice::exact(LuauLayoutAction::MoveDir(ScrollDir::Up)));
        out.push(Choice::exact(LuauLayoutAction::MoveDir(ScrollDir::Down)));
        out.push(Choice::exact(LuauLayoutAction::ToggleFloating));
        out.push(Choice::exact(LuauLayoutAction::ToggleFullscreen));

        for cmd in [
            "consume_or_expel_left",
            "consume_or_expel_right",
            "consume_window_into_column",
            "expel_window_from_column",
            "toggle_column_tabbed_display",
            "switch_preset_column_width",
            "maximize_column",
            "expand_column_to_available_width",
            "toggle_maximize_window_to_edges",
            "switch_preset_window_height",
            "reset_window_height",
            "center_column",
            "focus_column_first",
            "focus_column_last",
            "move_column_to_first",
            "move_column_to_last",
        ] {
            out.push(Choice::exact(LuauLayoutAction::ScrollCmd(cmd.to_owned())));
        }

        for ws in 1..=3 {
            out.push(Choice::exact(LuauLayoutAction::SwitchWorkspace(ws)));
            out.push(Choice::exact(LuauLayoutAction::MoveFocusedToWorkspace(ws)));
            out.push(Choice::exact(LuauLayoutAction::MoveColumnToWorkspace(ws)));
        }

        out.push(Choice::exact(LuauLayoutAction::GestureSwipe {
            phase: 0,
            dx: 0,
        }));
        out.push(Choice::exact(LuauLayoutAction::GestureSwipe {
            phase: 1,
            dx: 200,
        }));
        out.push(Choice::exact(LuauLayoutAction::GestureSwipe {
            phase: 2,
            dx: 0,
        }));
        out.push(Choice::exact(LuauLayoutAction::ScrollAxis {
            dx: 120,
            dy: 0,
        }));
        out.push(Choice::exact(LuauLayoutAction::ScrollCmdWithArg {
            command: "set_column_width".to_owned(),
            key: "width".to_owned(),
            val: "+10%".to_owned(),
        }));
        out.push(Choice::exact(LuauLayoutAction::ScrollCmdWithArg {
            command: "set_column_width".to_owned(),
            key: "width".to_owned(),
            val: "-100".to_owned(),
        }));
        out.push(Choice::exact(LuauLayoutAction::ScrollCmdWithArg {
            command: "set_window_height".to_owned(),
            key: "height".to_owned(),
            val: "50%".to_owned(),
        }));
        out.push(Choice::exact(LuauLayoutAction::ScrollCmdWithArg {
            command: "set_center_focused_column".to_owned(),
            key: "mode".to_owned(),
            val: "always".to_owned(),
        }));
        out.push(Choice::exact(LuauLayoutAction::ScrollCmdWithArg {
            command: "set_center_focused_column".to_owned(),
            key: "mode".to_owned(),
            val: "on_overflow".to_owned(),
        }));
        out.push(Choice::exact(LuauLayoutAction::HotReloadPlugin).weight(2));

        if s.active_grab().is_some() {
            out.push(Choice::exact(LuauLayoutAction::UpdateGrab { x: 1200, y: 400 }).weight(3));
            out.push(Choice::exact(LuauLayoutAction::EndGrab).weight(3));
        }

        if s.is_overview_active() {
            out.push(Choice::exact(LuauLayoutAction::CloseOverview { confirm: true }).weight(3));
            out.push(Choice::exact(LuauLayoutAction::CloseOverview { confirm: false }).weight(2));
            out.push(Choice::exact(LuauLayoutAction::OverviewSelectDelta(1)).weight(2));
            out.push(Choice::exact(
                LuauLayoutAction::OverviewSwitchWorkspaceDelta(1),
            ));
            out.push(Choice::exact(LuauLayoutAction::OverviewFilterAppend(
                "x".to_owned(),
            )));
            out.push(Choice::exact(LuauLayoutAction::OverviewFilterClear));
        } else {
            out.push(Choice::exact(LuauLayoutAction::OpenOverview).weight(2));
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: LuauLayoutAction) -> Result<(), Failure> {
        w.send("luau", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<LuauLayoutApp>("luau");
        if let Some(ref err) = app.plugin.last_error {
            return Err(Failure::assert("luau-no-runtime-error", err.clone()));
        }
        if let Some(ref msg) = app.hot_reload_mismatch {
            return Err(Failure::assert("hot-reload-preserves-poses", msg.clone()));
        }
        let s = &app.state;

        // Visible non-floating non-fullscreen tiled windows on active workspace must not overlap
        // when neither overview nor an interactive drag is active.
        if !s.is_overview_active() && s.active_grab().is_none() {
            let out_w = s.output_size().width as f32;
            let out_h = s.output_size().height as f32;
            let visible_tiled: Vec<_> = s
                .active_workspace_window_order()
                .into_iter()
                .filter_map(|id| s.window(id))
                .filter(|w| {
                    let r = w.desired_pose.rect;
                    let is_max_to_edges =
                        (r.width - out_w).abs() < 1.0 && (r.height - out_h).abs() < 1.0;
                    !w.floating && !w.fullscreen && !w.desired_pose.hidden && !is_max_to_edges
                })
                .collect();
            for i in 0..visible_tiled.len() {
                for j in (i + 1)..visible_tiled.len() {
                    let a = visible_tiled[i].desired_pose.rect;
                    let b = visible_tiled[j].desired_pose.rect;
                    let overlap_x = (a.x + a.width).min(b.x + b.width) - a.x.max(b.x);
                    let overlap_y = (a.y + a.height).min(b.y + b.height) - a.y.max(b.y);
                    if overlap_x > 1.0 && overlap_y > 1.0 {
                        return Err(Failure::assert(
                            "scroll-tiled-non-overlapping",
                            format!(
                                "visible tiled windows {:?} ({:?}) and {:?} ({:?}) overlap by ({overlap_x:.1}x{overlap_y:.1})",
                                visible_tiled[i].id, a, visible_tiled[j].id, b
                            ),
                        ));
                    }
                }
            }

            // Pinned floating windows in `kylver.scroll` sit strictly above all non-fullscreen
            // tiled windows and remain hover-focusable.
            let active_non_fs: Vec<_> = s
                .active_workspace_window_order()
                .into_iter()
                .filter_map(|id| s.window(id))
                .filter(|w| !w.fullscreen)
                .collect();
            let max_tiled_z = active_non_fs
                .iter()
                .filter(|w| !w.floating)
                .map(|w| w.desired_pose.z_index)
                .max();
            for &w in &active_non_fs {
                if w.floating {
                    if !w.desired_pose.hover_focusable {
                        return Err(Failure::assert(
                            "scroll-pinned-floating-hover-focusable",
                            format!(
                                "scroll pinned floating {:?} must have hover_focusable=true",
                                w.id
                            ),
                        ));
                    }
                    if let Some(mtz) = max_tiled_z
                        && w.desired_pose.z_index <= mtz
                    {
                        return Err(Failure::assert(
                            "scroll-pinned-floating-above-tiled",
                            format!(
                                "scroll pinned floating {:?} z={} <= max tiled z={mtz}",
                                w.id, w.desired_pose.z_index
                            ),
                        ));
                    }
                    if s.focused_window() == Some(w.id) {
                        for &ow in &active_non_fs {
                            if ow.id != w.id && w.desired_pose.z_index <= ow.desired_pose.z_index {
                                return Err(Failure::assert(
                                    "scroll-focused-floating-on-top",
                                    format!(
                                        "scroll focused pinned floating {:?} z={} <= {:?} z={}",
                                        w.id,
                                        w.desired_pose.z_index,
                                        ow.id,
                                        ow.desired_pose.z_index
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
        }

        // 1. Focus must exist and belong to the active workspace.
        let active_ws_windows = s.active_workspace_window_order();
        if let Some(fid) = s.focused_window() {
            let Some(win) = s.window(fid) else {
                return Err(Failure::assert(
                    "focused-exists",
                    format!("focused window {:?} missing", fid),
                ));
            };
            if win.workspace != s.active_workspace() {
                return Err(Failure::assert(
                    "focused-on-active-workspace",
                    format!(
                        "focused {:?} on ws {}, active ws {}",
                        fid,
                        win.workspace,
                        s.active_workspace()
                    ),
                ));
            }
            // Focused window should never be hidden (e.g. inactive tab)!
            if !s.is_overview_active() && win.desired_pose.hidden {
                return Err(Failure::assert(
                    "focused-not-hidden",
                    format!(
                        "focused window {:?} has hidden=true on layout {}",
                        fid,
                        s.active_layout_id()
                    ),
                ));
            }
        } else if !active_ws_windows.is_empty() {
            return Err(Failure::assert(
                "active-workspace-has-focus",
                format!(
                    "ws {} has {:?} but focused is None",
                    s.active_workspace(),
                    active_ws_windows
                ),
            ));
        }

        // 2. Active grab window must exist on active workspace.
        if let Some(gid) = s.grabbed_window() {
            if s.window(gid)
                .is_none_or(|w| w.workspace != s.active_workspace())
            {
                return Err(Failure::assert(
                    "grab-window-valid",
                    format!(
                        "grabbed {:?} missing or not on active ws {}",
                        gid,
                        s.active_workspace()
                    ),
                ));
            }
        }

        // 3. All poses finite, positive size when visible, valid tab_strip metadata.
        let mut seen_ids = BTreeSet::new();
        for &id in s.window_order() {
            if !seen_ids.insert(id) {
                return Err(Failure::assert("order-unique", format!("dup {:?}", id)));
            }
            let win = s.window(id).unwrap();
            let p = &win.desired_pose;
            if !p.rect.x.is_finite()
                || !p.rect.y.is_finite()
                || !p.rect.width.is_finite()
                || !p.rect.height.is_finite()
                || !p.scale.is_finite()
                || !p.opacity.is_finite()
            {
                return Err(Failure::assert(
                    "pose-finite",
                    format!("window {:?} non-finite pose: {:?}", id, p),
                ));
            }
            if !crate::compositor_core::valid_pose_size(s, win) {
                return Err(Failure::assert(
                    "pose-positive-size",
                    format!("visible window {:?} non-positive rect {:?}", id, p.rect),
                ));
            }
            if let Some(ref ts) = p.tab_strip {
                if ts.tabs.is_empty() {
                    return Err(Failure::assert(
                        "tab-strip-nonempty",
                        format!("window {:?} has empty tab_strip", id),
                    ));
                }
                let active_tabs = ts.tabs.iter().filter(|t| t.active).count();
                if active_tabs != 1 {
                    return Err(Failure::assert(
                        "tab-strip-single-active",
                        format!(
                            "window {:?} tab_strip has {} active tabs out of {}",
                            id,
                            active_tabs,
                            ts.tabs.len()
                        ),
                    ));
                }
            }
        }

        // 4. Overview consistency (global multi-workspace overview).
        let ov = s.overview();
        if ov.active {
            for &oid in &ov.items {
                if s.window(oid).is_none() {
                    return Err(Failure::assert(
                        "overview-item-valid",
                        format!("overview item {:?} does not exist in state", oid),
                    ));
                }
            }
            if let Some(sel) = ov.selected {
                if !ov.items.contains(&sel) {
                    return Err(Failure::assert(
                        "overview-selected-in-items",
                        format!("overview selected {:?} not in {:?}", sel, ov.items),
                    ));
                }
            }
        }

        Ok(())
    }
}
