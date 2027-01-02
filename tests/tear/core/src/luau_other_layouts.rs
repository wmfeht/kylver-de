// SPDX-License-Identifier: MIT

mod checks;

use std::collections::BTreeMap;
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
    fn call_plugin<T>(
        &mut self,
        layout_id: &str,
        call: impl FnOnce(&mut LuauLayoutPlugin) -> Result<T, String>,
        context: impl FnOnce() -> String,
    ) -> Result<T, String> {
        call(self.plugin_mut(layout_id)?).inspect_err(|e| {
            self.last_error = Some(format!("{} error: {e}", context()));
        })
    }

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
        self.call_plugin(
            &input.layout_id,
            |p| p.compute(input),
            || format!("compute({})", input.layout_id),
        )
    }

    fn on_event(
        &mut self,
        workspace: u32,
        event: &LayoutEvent,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.call_plugin(
            &input.layout_id,
            |p| p.on_event(workspace, event, input),
            || format!("on_event({}, {event:?})", input.layout_id),
        )
    }

    fn on_command(
        &mut self,
        workspace: u32,
        command: &str,
        args: &BTreeMap<String, LayoutValue>,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.call_plugin(
            &input.layout_id,
            |p| p.on_command(workspace, command, args, input),
            || format!("on_command({}, {command})", input.layout_id),
        )
    }

    fn overview_order(&mut self, workspace: u32, input: &LayoutInput) -> Option<Vec<WindowId>> {
        self.plugins
            .get_mut(&input.layout_id)
            .and_then(|p| p.overview_order(workspace, input))
    }

    fn compute_overview(
        &mut self,
        workspace: u32,
        input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, String> {
        self.call_plugin(
            &input.layout_id,
            |p| p.compute_overview(workspace, input),
            || format!("compute_overview({})", input.layout_id),
        )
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
    SetFloatingRect {
        id: u64,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    ToggleFullscreen,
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
    OverviewFilterAppend(String),
    OverviewFilterClear,
    OutputResized {
        w: i32,
        h: i32,
    },
    SetTopInset(i32),
    HotReloadActive,
}

pub struct OtherLayoutApp {
    pub state: CompositorState,
    pub engine: StrictMultiLayoutEngine,
    pub hot_reload_err: Option<String>,
}

impl OtherLayoutApp {
    fn reduce(&mut self, action: Action) {
        let _ = reduce_with_layout(&mut self.state, action, Some(&mut self.engine));
    }

    fn add_window(&mut self) {
        if self.state.window_order().len() >= 10 {
            return;
        }
        let id = self.state.allocate_window_id();
        let n = self.state.window_order().len() + 1;
        self.reduce(Action::WindowAdded { id });
        self.reduce(Action::WindowMetadataChanged {
            id,
            app_id: format!("app.w{n}"),
            title: format!("Win {n}"),
        });
    }

    fn poses(&self) -> BTreeMap<WindowId, (Rect, i32, bool)> {
        self.state
            .active_workspace_window_order()
            .into_iter()
            .filter_map(|id| {
                let pose = &self.state.window(id)?.desired_pose;
                Some((id, (pose.rect, pose.z_index, pose.hover_focusable)))
            })
            .collect()
    }

    fn hot_reload(&mut self) {
        let active_id = self.state.active_layout_id().to_owned();
        let check_poses = !self.state.is_overview_active()
            && self.state.active_grab().is_none()
            && !self.state.snap_tiled_springs();
        let before_poses = self.poses();
        let snaps = self
            .engine
            .plugins
            .get(&active_id)
            .map(LuauLayoutPlugin::export_workspace_snapshots)
            .unwrap_or_default();
        let dir = match self.engine.dirs.get(&active_id) {
            Some(d) => d.clone(),
            None => {
                self.hot_reload_err = Some(format!("missing dir for {active_id}"));
                return;
            }
        };
        match LuauLayoutPlugin::load_dir_with_budget(&dir, Duration::from_secs(2)) {
            Ok(mut reloaded) => {
                reloaded.import_workspace_snapshots(snaps);
                self.engine.plugins.insert(active_id.clone(), reloaded);
                self.reduce(Action::Relayout);
                if check_poses {
                    let after_poses = self.poses();
                    if before_poses != after_poses {
                        self.hot_reload_err = Some(format!(
                            "hot reload changed poses for {active_id}:\n before={before_poses:?}\n after={after_poses:?}"
                        ));
                    }
                }
            }
            Err(e) => {
                self.hot_reload_err = Some(format!("hot reload failed for {active_id}: {e}"));
            }
        }
    }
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

fn close_overview(confirm: bool) -> Action {
    let mode = if confirm {
        kylver_core::CloseOverviewMode::Confirm
    } else {
        kylver_core::CloseOverviewMode::Cancel
    };
    Action::CloseOverview { mode }
}

impl Host for OtherLayoutHost {
    type App = OtherLayoutApp;
    type Action = OtherLayoutAction;
    type Reply = ();
    type Snap = OtherLayoutSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<OtherLayoutApp, Failure> {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../layouts");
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
                app.add_window();
                return Ok(());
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
            OtherLayoutAction::CloseOverview { confirm } => close_overview(confirm),
            OtherLayoutAction::OverviewSelectDelta(d) => Action::OverviewSelectDelta(d),
            OtherLayoutAction::OverviewFilterAppend(s) => Action::OverviewFilterAppend(s),
            OtherLayoutAction::OverviewFilterClear => Action::OverviewFilterClear,
            OtherLayoutAction::OutputResized { w, h } => Action::OutputResized(Size::new(w, h)),
            OtherLayoutAction::SetTopInset(px) => Action::SetTopInset(px),
            OtherLayoutAction::HotReloadActive => {
                app.hot_reload();
                return Ok(());
            }
        };
        app.reduce(core_action);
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

pub struct LuauOtherLayoutsTest;

fn window_choices(state: &CompositorState, out: &mut Vec<Choice<OtherLayoutAction>>) {
    let ids: Vec<u64> = state.window_order().iter().map(|id| id.0).collect();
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
}

fn navigation_choices(out: &mut Vec<Choice<OtherLayoutAction>>) {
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
}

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

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<OtherLayoutAction>> {
        let app = w.app::<OtherLayoutApp>("lay");
        let mut out = Vec::new();

        out.push(Choice::exact(OtherLayoutAction::AddWindow).weight(5));
        for &id in LAYOUT_IDS.iter() {
            out.push(Choice::exact(OtherLayoutAction::SetLayout(id.to_owned())).weight(2));
        }
        out.push(Choice::exact(OtherLayoutAction::CycleLayout).weight(2));

        window_choices(&app.state, &mut out);
        navigation_choices(&mut out);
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
        checks::check(&app.state)
    }
}
