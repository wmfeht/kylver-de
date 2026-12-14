use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use kylver_core::{
    Action, ActiveGrab, CompositorState, Direction, LayoutEffects, LayoutEngine, LayoutEvent,
    LayoutInput, LayoutOutput, LayoutValue, OverviewLayout, OverviewLayoutInput, Rect, ResizeEdges,
    Size, WindowId, reduce_with_layout,
};
use kylver_luau::{
    DEFAULT_DWINDLE_LAYOUT_ID, DEFAULT_FLOATING_LAYOUT_ID, DEFAULT_MASTER_LAYOUT_ID,
    LuauLayoutPlugin,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const LAYOUT_IDS: [&str; 3] = [
    DEFAULT_MASTER_LAYOUT_ID,
    DEFAULT_DWINDLE_LAYOUT_ID,
    DEFAULT_FLOATING_LAYOUT_ID,
];

pub struct StrictMultiLayoutEngine {
    pub plugins: BTreeMap<String, LuauLayoutPlugin>,
    pub dirs: BTreeMap<String, PathBuf>,
    pub last_error: Option<String>,
}

impl StrictMultiLayoutEngine {
    fn plugin_mut(&mut self, layout_id: &str) -> Result<&mut LuauLayoutPlugin, String> {
        self.plugins.get_mut(layout_id).ok_or_else(|| {
            let msg = format!("no Luau plugin loaded for layout_id `{layout_id}`");
            self.last_error = Some(msg.clone());
            msg
        })
    }
}

impl LayoutEngine for StrictMultiLayoutEngine {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let layout_id = input.layout_id.clone();
        let plugin = self.plugin_mut(&layout_id)?;
        match plugin.compute(input) {
            Ok(out) => Ok(out),
            Err(e) => {
                self.last_error = Some(format!("compute({layout_id}) error: {e}"));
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
        let layout_id = input.layout_id.clone();
        let plugin = self.plugin_mut(&layout_id)?;
        match plugin.on_event(workspace, event, input) {
            Ok(fx) => Ok(fx),
            Err(e) => {
                self.last_error = Some(format!("on_event({layout_id}, {event:?}) error: {e}"));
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
        let layout_id = input.layout_id.clone();
        let plugin = self.plugin_mut(&layout_id)?;
        match plugin.on_command(workspace, command, args, input) {
            Ok(fx) => Ok(fx),
            Err(e) => {
                self.last_error = Some(format!("on_command({layout_id}, {command}) error: {e}"));
                Err(e)
            }
        }
    }

    fn overview_order(&mut self, workspace: u32, input: &LayoutInput) -> Option<Vec<WindowId>> {
        let layout_id = input.layout_id.clone();
        self.plugins
            .get_mut(&layout_id)
            .and_then(|p| p.overview_order(workspace, input))
    }

    fn compute_overview(
        &mut self,
        workspace: u32,
        input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, String> {
        let layout_id = input.layout_id.clone();
        let plugin = self.plugin_mut(&layout_id)?;
        match plugin.compute_overview(workspace, input) {
            Ok(ov) => Ok(ov),
            Err(e) => {
                self.last_error = Some(format!("compute_overview({layout_id}) error: {e}"));
                Err(e)
            }
        }
    }

    fn drop_workspace_state(&mut self, workspace: u32) {
        for plugin in self.plugins.values_mut() {
            plugin.drop_workspace_state(workspace);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayoutDir {
    Left,
    Right,
    Up,
    Down,
}

impl From<LayoutDir> for Direction {
    fn from(d: LayoutDir) -> Self {
        match d {
            LayoutDir::Left => Direction::Left,
            LayoutDir::Right => Direction::Right,
            LayoutDir::Up => Direction::Up,
            LayoutDir::Down => Direction::Down,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OtherLayoutAction {
    AddWindow,
    RemoveWindow(u64),
    SetLayout(String),
    CycleLayout,
    SwitchWorkspace(u32),
    MoveFocusedToWorkspace(u32),
    FocusWindow(u64),
    FocusNext,
    FocusPrev,
    FocusDir(LayoutDir),
    MoveDir(LayoutDir),
    SwapMaster,
    ToggleFloating,
    SetFloatingRect { id: u64, x: i32, y: i32, w: i32, h: i32 },
    ToggleFullscreen,
    SwitchFocusFloatingTiling,
    ResizeMaster(i32),
    ResizeFocused { dx: i32, dy: i32 },
    BeginMove { id: u64, x: i32, y: i32 },
    BeginResize { id: u64, x: i32, y: i32 },
    UpdateGrab { x: i32, y: i32 },
    EndGrab,
    OpenOverview,
    CloseOverview { confirm: bool },
    OverviewSelectDelta(i32),
    OverviewFilterAppend(String),
    OverviewFilterClear,
    OutputResized { w: i32, h: i32 },
    SetTopInset(i32),
    HotReloadActive,
}

pub struct OtherLayoutApp {
    pub state: CompositorState,
    pub engine: StrictMultiLayoutEngine,
    pub hot_reload_err: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct OtherLayoutSnap {
    pub active_workspace: u32,
    pub layout_id: String,
    pub window_count: usize,
    pub focused: Option<u64>,
    pub overview_active: bool,
    pub grabbed: Option<u64>,
    pub output_w: i32,
    pub output_h: i32,
}

fn grab_window_id(grab: &ActiveGrab) -> WindowId {
    match grab {
        ActiveGrab::Move { window, .. } | ActiveGrab::Resize { window, .. } => *window,
    }
}

pub struct OtherLayoutHost;

impl Host for OtherLayoutHost {
    type App = OtherLayoutApp;
    type Action = OtherLayoutAction;
    type Reply = ();
    type Snap = OtherLayoutSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<OtherLayoutApp, Failure> {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mapping = [
            (DEFAULT_MASTER_LAYOUT_ID, base.join("master")),
            (DEFAULT_DWINDLE_LAYOUT_ID, base.join("dwindle")),
            (DEFAULT_FLOATING_LAYOUT_ID, base.join("floating")),
        ];
        let mut plugins = BTreeMap::new();
        let mut dirs = BTreeMap::new();
        for (id, dir) in mapping {
            let p = LuauLayoutPlugin::load_dir_with_budget(&dir, Duration::from_secs(2)).map_err(
                |e| {
                    Failure::assert(
                        "load-bundled-layout",
                        format!("failed to load {id} from {}: {e}", dir.display()),
                    )
                },
            )?;
            plugins.insert(id.to_owned(), p);
            dirs.insert(id.to_owned(), dir);
        }

        let mut engine = StrictMultiLayoutEngine {
            plugins,
            dirs,
            last_error: None,
        };
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let _ = reduce_with_layout(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: LAYOUT_IDS.iter().map(|s| (*s).to_owned()).collect(),
                default_layout: DEFAULT_DWINDLE_LAYOUT_ID.to_owned(),
            },
            Some(&mut engine),
        );

        Ok(OtherLayoutApp {
            state,
            engine,
            hot_reload_err: None,
        })
    }

    fn act(
        &self,
        app: &mut OtherLayoutApp,
        action: OtherLayoutAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.hot_reload_err = None;
        let core_action = match action {
            OtherLayoutAction::AddWindow => {
                if app.state.window_order().len() >= 10 {
                    return Ok(());
                }
                let id = app.state.allocate_window_id();
                let n = app.state.window_order().len() + 1;
                let _ = reduce_with_layout(
                    &mut app.state,
                    Action::WindowAdded { id },
                    Some(&mut app.engine),
                );
                Action::WindowMetadataChanged {
                    id,
                    app_id: format!("app.w{n}"),
                    title: format!("Win {n}"),
                }
            }
            OtherLayoutAction::RemoveWindow(id) => Action::WindowRemoved { id: WindowId(id) },
            OtherLayoutAction::SetLayout(layout_id) => Action::SetWorkspaceLayout(layout_id),
            OtherLayoutAction::CycleLayout => Action::CycleWorkspaceLayout,
            OtherLayoutAction::SwitchWorkspace(ws) => Action::SwitchWorkspace(ws),
            OtherLayoutAction::MoveFocusedToWorkspace(ws) => Action::MoveFocusedToWorkspace(ws),
            OtherLayoutAction::FocusWindow(id) => Action::FocusWindow { id: WindowId(id) },
            OtherLayoutAction::FocusNext => Action::FocusNext,
            OtherLayoutAction::FocusPrev => Action::FocusPrev,
            OtherLayoutAction::FocusDir(d) => Action::FocusDirection(d.into()),
            OtherLayoutAction::MoveDir(d) => Action::MoveDirection(d.into()),
            OtherLayoutAction::SwapMaster => Action::SwapMaster,
            OtherLayoutAction::ToggleFloating => Action::ToggleFocusedFloating,
            OtherLayoutAction::SetFloatingRect { id, x, y, w, h } => Action::SetFloatingRect {
                id: WindowId(id),
                rect: Rect::new(x as f32, y as f32, w as f32, h as f32),
            },
            OtherLayoutAction::ToggleFullscreen => Action::ToggleFullscreen,
            OtherLayoutAction::SwitchFocusFloatingTiling => {
                Action::SwitchFocusBetweenFloatingAndTiling
            }
            OtherLayoutAction::ResizeMaster(d) => Action::ResizeMaster {
                delta: d as f32 / 100.0,
            },
            OtherLayoutAction::ResizeFocused { dx, dy } => Action::ResizeFocused {
                dx: dx as f32,
                dy: dy as f32,
            },
            OtherLayoutAction::BeginMove { id, x, y } => Action::BeginMove {
                window: WindowId(id),
                pointer: (x as f32, y as f32),
            },
            OtherLayoutAction::BeginResize { id, x, y } => Action::BeginResize {
                window: WindowId(id),
                pointer: (x as f32, y as f32),
                edges: Some(ResizeEdges::RIGHT),
            },
            OtherLayoutAction::UpdateGrab { x, y } => Action::UpdateGrab {
                pointer: (x as f32, y as f32),
            },
            OtherLayoutAction::EndGrab => Action::EndGrab,
            OtherLayoutAction::OpenOverview => Action::OpenOverview,
            OtherLayoutAction::CloseOverview { confirm } => Action::CloseOverview {
                mode: if confirm {
                    kylver_core::CloseOverviewMode::Confirm
                } else {
                    kylver_core::CloseOverviewMode::Cancel
                },
            },
            OtherLayoutAction::OverviewSelectDelta(d) => Action::OverviewSelectDelta(d),
            OtherLayoutAction::OverviewFilterAppend(s) => Action::OverviewFilterAppend(s),
            OtherLayoutAction::OverviewFilterClear => Action::OverviewFilterClear,
            OtherLayoutAction::OutputResized { w, h } => Action::OutputResized(Size::new(w, h)),
            OtherLayoutAction::SetTopInset(px) => Action::SetTopInset(px),
            OtherLayoutAction::HotReloadActive => {
                let active_id = app.state.active_layout_id().to_owned();
                let check_poses = !app.state.is_overview_active()
                    && app.state.active_grab().is_none()
                    && !app.state.snap_tiled_springs();
                let before_poses: BTreeMap<WindowId, (Rect, i32, bool)> = app
                    .state
                    .active_workspace_window_order()
                    .into_iter()
                    .filter_map(|id| {
                        app.state.window(id).map(|w| {
                            (
                                id,
                                (
                                    w.desired_pose.rect,
                                    w.desired_pose.z_index,
                                    w.desired_pose.hover_focusable,
                                ),
                            )
                        })
                    })
                    .collect();
                let snaps = app
                    .engine
                    .plugins
                    .get(&active_id)
                    .map(LuauLayoutPlugin::export_workspace_snapshots)
                    .unwrap_or_default();
                let dir = match app.engine.dirs.get(&active_id) {
                    Some(d) => d.clone(),
                    None => {
                        app.hot_reload_err = Some(format!("missing dir for {active_id}"));
                        return Ok(());
                    }
                };
                match LuauLayoutPlugin::load_dir_with_budget(&dir, Duration::from_secs(2)) {
                    Ok(mut reloaded) => {
                        reloaded.import_workspace_snapshots(snaps);
                        app.engine.plugins.insert(active_id.clone(), reloaded);
                        let _ = reduce_with_layout(
                            &mut app.state,
                            Action::Relayout,
                            Some(&mut app.engine),
                        );
                        if check_poses {
                            let after_poses: BTreeMap<WindowId, (Rect, i32, bool)> = app
                                .state
                                .active_workspace_window_order()
                                .into_iter()
                                .filter_map(|id| {
                                    app.state.window(id).map(|w| {
                                        (
                                            id,
                                            (
                                                w.desired_pose.rect,
                                                w.desired_pose.z_index,
                                                w.desired_pose.hover_focusable,
                                            ),
                                        )
                                    })
                                })
                                .collect();
                            if before_poses != after_poses {
                                app.hot_reload_err = Some(format!(
                                    "hot reload changed poses for {active_id}:\n before={before_poses:?}\n after={after_poses:?}"
                                ));
                            }
                        }
                    }
                    Err(e) => {
                        app.hot_reload_err =
                            Some(format!("hot reload failed for {active_id}: {e}"));
                    }
                }
                return Ok(());
            }
        };

        let _ = reduce_with_layout(&mut app.state, core_action, Some(&mut app.engine));
        Ok(())
    }

    fn observe(&self, app: &OtherLayoutApp, _ctx: &HostCtx) -> Option<OtherLayoutSnap> {
        Some(OtherLayoutSnap {
            active_workspace: app.state.active_workspace(),
            layout_id: app.state.active_layout_id().to_owned(),
            window_count: app.state.window_order().len(),
            focused: app.state.focused_window().map(|w| w.0),
            overview_active: app.state.overview().active,
            grabbed: app.state.active_grab().map(|g| grab_window_id(g).0),
            output_w: app.state.output_size().width,
            output_h: app.state.output_size().height,
        })
    }
}

fn rects_overlap_strict(a: Rect, b: Rect) -> bool {
    let eps = 0.5_f32;
    let x_overlap = a.x < (b.x + b.width - eps) && b.x < (a.x + a.width - eps);
    let y_overlap = a.y < (b.y + b.height - eps) && b.y < (a.y + a.height - eps);
    x_overlap && y_overlap
}

pub struct LuauOtherLayoutsTest;

impl Test for LuauOtherLayoutsTest {
    type State = ();
    type Action = OtherLayoutAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "luau_other_layouts".to_owned(),
            description: Some("Bundled Luau layouts (dwindle, master, floating) + layout switching, grabs, overview, resize, and hot-reload".to_owned()),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["lay".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("lay", OtherLayoutHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<OtherLayoutAction>> {
        let app = w.app::<OtherLayoutApp>("lay");
        let mut out = Vec::new();

        out.push(Choice::exact(OtherLayoutAction::AddWindow).weight(5));
        for &id in LAYOUT_IDS.iter() {
            out.push(Choice::exact(OtherLayoutAction::SetLayout(id.to_owned())).weight(2));
        }
        out.push(Choice::exact(OtherLayoutAction::CycleLayout).weight(2));

        let ids: Vec<u64> = app.state.window_order().iter().map(|id| id.0).collect();
        for &id in &ids {
            out.push(Choice::exact(OtherLayoutAction::RemoveWindow(id)));
            out.push(Choice::exact(OtherLayoutAction::FocusWindow(id)).weight(2));
            out.push(Choice::exact(OtherLayoutAction::SetFloatingRect {
                id,
                x: 160,
                y: 90,
                w: 480,
                h: 320,
            }));
            out.push(Choice::exact(OtherLayoutAction::BeginMove {
                id,
                x: 400,
                y: 300,
            }));
            out.push(Choice::exact(OtherLayoutAction::BeginResize {
                id,
                x: 600,
                y: 400,
            }));
        }

        for ws in 1..=3 {
            out.push(Choice::exact(OtherLayoutAction::SwitchWorkspace(ws)));
            out.push(Choice::exact(OtherLayoutAction::MoveFocusedToWorkspace(ws)));
        }

        out.push(Choice::exact(OtherLayoutAction::FocusNext));
        out.push(Choice::exact(OtherLayoutAction::FocusPrev));
        for d in [
            LayoutDir::Left,
            LayoutDir::Right,
            LayoutDir::Up,
            LayoutDir::Down,
        ] {
            out.push(Choice::exact(OtherLayoutAction::FocusDir(d)));
            out.push(Choice::exact(OtherLayoutAction::MoveDir(d)));
        }

        out.push(Choice::exact(OtherLayoutAction::SwapMaster));
        out.push(Choice::exact(OtherLayoutAction::ToggleFloating).weight(2));
        out.push(Choice::exact(OtherLayoutAction::ToggleFullscreen));
        out.push(Choice::exact(OtherLayoutAction::SwitchFocusFloatingTiling));

        for d in [-20, -5, 5, 25] {
            out.push(Choice::exact(OtherLayoutAction::ResizeMaster(d)));
        }
        for (dx, dy) in [(-64, 0), (64, 0), (0, -64), (0, 64), (300, -300)] {
            out.push(Choice::exact(OtherLayoutAction::ResizeFocused { dx, dy }));
        }

        if app.state.active_grab().is_some() {
            out.push(Choice::exact(OtherLayoutAction::UpdateGrab { x: 800, y: 500 }).weight(3));
            out.push(Choice::exact(OtherLayoutAction::UpdateGrab { x: 100, y: 120 }).weight(2));
            out.push(Choice::exact(OtherLayoutAction::EndGrab).weight(3));
        }

        if app.state.overview().active {
            out.push(Choice::exact(OtherLayoutAction::OverviewSelectDelta(1)).weight(2));
            out.push(Choice::exact(OtherLayoutAction::OverviewSelectDelta(-1)).weight(2));
            out.push(Choice::exact(OtherLayoutAction::OverviewFilterAppend(
                "w1".to_owned(),
            )));
            out.push(Choice::exact(OtherLayoutAction::OverviewFilterClear));
            out.push(Choice::exact(OtherLayoutAction::CloseOverview { confirm: true }).weight(3));
            out.push(Choice::exact(OtherLayoutAction::CloseOverview { confirm: false }).weight(2));
        } else {
            out.push(Choice::exact(OtherLayoutAction::OpenOverview).weight(2));
        }

        for (ww, hh) in [(1920, 1080), (1280, 720), (800, 600), (320, 240)] {
            out.push(Choice::exact(OtherLayoutAction::OutputResized {
                w: ww,
                h: hh,
            }));
        }
        for top in [0, 30, 64] {
            out.push(Choice::exact(OtherLayoutAction::SetTopInset(top)));
        }
        out.push(Choice::exact(OtherLayoutAction::HotReloadActive).weight(2));

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: OtherLayoutAction) -> Result<(), Failure> {
        w.send("lay", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<OtherLayoutApp>("lay");
        if let Some(ref err) = app.engine.last_error {
            return Err(Failure::assert("luau-layout-no-error", err.clone()));
        }
        if let Some(ref err) = app.hot_reload_err {
            return Err(Failure::assert("hot-reload-consistent", err.clone()));
        }

        let state = &app.state;
        let active_ws = state.active_workspace();
        let active_layout = state.active_layout_id();

        // 1. Focus must belong to active workspace if present
        if let Some(fid) = state.focused_window() {
            let Some(win) = state.window(fid) else {
                return Err(Failure::assert(
                    "focused-window-exists",
                    format!("focused {fid:?} not in windows map"),
                ));
            };
            if win.workspace != active_ws {
                return Err(Failure::assert(
                    "focused-on-active-workspace",
                    format!(
                        "focused {fid:?} is on ws {}, active_ws={active_ws}",
                        win.workspace
                    ),
                ));
            }
        }

        // 2. Active grab must reference an existing window on active workspace & never coexist with overview
        if let Some(grab) = state.active_grab() {
            let gid = grab_window_id(grab);
            if state.overview().active {
                return Err(Failure::assert(
                    "no-grab-during-overview",
                    format!("active grab on {gid:?} while overview is active"),
                ));
            }
            let Some(win) = state.window(gid) else {
                return Err(Failure::assert(
                    "grabbed-window-exists",
                    format!("grabbed {gid:?} missing"),
                ));
            };
            if win.workspace != active_ws {
                return Err(Failure::assert(
                    "grabbed-on-active-workspace",
                    format!(
                        "grabbed {gid:?} on ws {}, active_ws={active_ws}",
                        win.workspace
                    ),
                ));
            }
        }

        // 3. Every active-workspace window has a finite positive pose
        let active_ids = state.active_workspace_window_order();
        let mut active_ws_windows = Vec::new();
        for id in active_ids {
            let Some(win) = state.window(id) else {
                return Err(Failure::assert(
                    "active-order-window-exists",
                    format!("active_workspace_window_order contained missing {id:?}"),
                ));
            };
            active_ws_windows.push((id, win));
            let pose = &win.desired_pose;
            if !pose.rect.x.is_finite()
                || !pose.rect.y.is_finite()
                || !pose.rect.width.is_finite()
                || !pose.rect.height.is_finite()
                || pose.rect.width < 1.0
                || pose.rect.height < 1.0
                || !pose.scale.is_finite()
                || pose.scale <= 0.0
                || !pose.opacity.is_finite()
                || !(0.0..=1.0).contains(&pose.opacity)
            {
                return Err(Failure::assert(
                    "pose-finite-positive",
                    format!("invalid pose for {id:?} in {active_layout}: {pose:?}"),
                ));
            }
        }

        // 4. Layout-specific invariants when in normal mode (no overview, no active grab, no fullscreen)
        let has_fullscreen = active_ws_windows.iter().any(|(_, w)| w.fullscreen);
        if !state.overview().active && state.active_grab().is_none() && !has_fullscreen {
            let tiled: Vec<(WindowId, Rect)> = active_ws_windows
                .iter()
                .filter(|(_, w)| !w.floating && !w.desired_pose.hidden)
                .map(|(id, w)| (*id, w.desired_pose.rect))
                .collect();

            if active_layout == DEFAULT_DWINDLE_LAYOUT_ID
                || active_layout == DEFAULT_MASTER_LAYOUT_ID
            {
                // Pairwise non-overlapping tiled windows, all hover_focusable = true!
                for i in 0..tiled.len() {
                    if let Some(tw) = state.window(tiled[i].0)
                        && !tw.desired_pose.hover_focusable
                    {
                        return Err(Failure::assert(
                            "tiling-hover-focusable",
                            format!("{active_layout}: tiled {:?} must have hover_focusable=true", tiled[i].0),
                        ));
                    }
                    for j in (i + 1)..tiled.len() {
                        if rects_overlap_strict(tiled[i].1, tiled[j].1) {
                            return Err(Failure::assert(
                                "tiled-windows-non-overlapping",
                                format!(
                                    "{active_layout}: tiled {:?} ({:?}) overlaps {:?} ({:?}) on output {:?}",
                                    tiled[i].0,
                                    tiled[i].1,
                                    tiled[j].0,
                                    tiled[j].1,
                                    state.output_size()
                                ),
                            ));
                        }
                    }
                }
                // Pinned floating windows in tiling layouts sit strictly above all tiled windows
                // and remain hover-focusable; if focused, highest among all non-fullscreen windows.
                let max_tiled_z = active_ws_windows
                    .iter()
                    .filter(|(_, w)| !w.floating)
                    .map(|(_, w)| w.desired_pose.z_index)
                    .max();
                for &(id, w) in &active_ws_windows {
                    if w.floating {
                        if !w.desired_pose.hover_focusable {
                            return Err(Failure::assert(
                                "tiling-pinned-floating-hover-focusable",
                                format!("{active_layout}: pinned floating {id:?} must have hover_focusable=true"),
                            ));
                        }
                        if let Some(mtz) = max_tiled_z
                            && w.desired_pose.z_index <= mtz
                        {
                            return Err(Failure::assert(
                                "tiling-pinned-floating-above-tiled",
                                format!(
                                    "{active_layout}: pinned floating {id:?} z={} must exceed max tiled z={mtz}",
                                    w.desired_pose.z_index
                                ),
                            ));
                        }
                        if state.focused_window() == Some(id) {
                            for &(oid, ow) in &active_ws_windows {
                                if oid != id && w.desired_pose.z_index <= ow.desired_pose.z_index {
                                    return Err(Failure::assert(
                                        "tiling-focused-floating-on-top",
                                        format!(
                                            "{active_layout}: focused pinned floating {id:?} z={} <= {oid:?} z={}",
                                            w.desired_pose.z_index, ow.desired_pose.z_index
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                }
            } else if active_layout == DEFAULT_FLOATING_LAYOUT_ID {
                // In floating layout:
                // 1. No window (regular OR pinned floating) is hover-focusable.
                // 2. Z-indices are strictly unique across all active-workspace windows.
                // 3. Focused window (regular OR pinned floating) has strictly highest z_index
                //    among ALL active-workspace windows (pinned floating never overrides z-index).
                let mut seen_z = BTreeSet::new();
                for &(id, w) in &active_ws_windows {
                    if w.desired_pose.hover_focusable {
                        return Err(Failure::assert(
                            "floating-no-hover-focus",
                            format!(
                                "floating layout window {id:?} (pinned={}) must have hover_focusable=false",
                                w.floating
                            ),
                        ));
                    }
                    if !seen_z.insert(w.desired_pose.z_index) {
                        return Err(Failure::assert(
                            "floating-unique-z-index",
                            format!(
                                "floating layout duplicate z_index={} on {id:?}",
                                w.desired_pose.z_index
                            ),
                        ));
                    }
                }
                if let Some(fid) = state.focused_window()
                    && let Some(fwin) = state.window(fid)
                {
                    let fz = fwin.desired_pose.z_index;
                    for &(id, owin) in &active_ws_windows {
                        if id != fid && fz <= owin.desired_pose.z_index {
                            return Err(Failure::assert(
                                "floating-focused-on-top",
                                format!(
                                    "focused {fid:?} (pinned={}) z={fz} <= unfocused {id:?} (pinned={}) z={}",
                                    fwin.floating, owin.floating, owin.desired_pose.z_index
                                ),
                            ));
                        }
                    }
                }
            }
        }

        // 5. Overview invariants
        if state.overview().active {
            let ov = state.overview();
            let ws_ids: BTreeSet<WindowId> = state
                .window_order()
                .iter()
                .copied()
                .filter(|&id| {
                    state
                        .window(id)
                        .is_some_and(|w| w.workspace == ov.workspace)
                })
                .collect();
            for &id in &ov.items {
                if !ws_ids.contains(&id) {
                    return Err(Failure::assert(
                        "overview-items-on-workspace",
                        format!("overview item {id:?} not on workspace {}", ov.workspace),
                    ));
                }
            }
            if let Some(sel) = ov.selected
                && !ov.items.contains(&sel)
            {
                return Err(Failure::assert(
                    "overview-selected-in-items",
                    format!("overview selected {sel:?} not in {:?}", ov.items),
                ));
            }
        }

        Ok(())
    }
}
