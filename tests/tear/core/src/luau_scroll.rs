// SPDX-License-Identifier: MIT

mod checks;

use std::collections::BTreeMap;
use std::path::PathBuf;

use kylver_core::{
    Action, CompositorState, Direction, GesturePhase, KeyModifiers, LayoutEffects, LayoutEngine,
    LayoutEvent, LayoutInput, LayoutOutput, LayoutValue, OverviewLayout, OverviewLayoutInput, Rect,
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
        self.inner.compute(input).inspect_err(|e| {
            self.last_error = Some(format!("compute error: {e}"));
        })
    }

    fn on_event(
        &mut self,
        workspace: u32,
        event: &LayoutEvent,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.inner
            .on_event(workspace, event, input)
            .inspect_err(|e| {
                self.last_error = Some(format!("on_event({event:?}) error: {e}"));
            })
    }

    fn on_command(
        &mut self,
        workspace: u32,
        command: &str,
        args: &BTreeMap<String, LayoutValue>,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.inner
            .on_command(workspace, command, args, input)
            .inspect_err(|e| {
                self.last_error = Some(format!("on_command({command}) error: {e}"));
            })
    }

    fn overview_order(&mut self, workspace: u32, input: &LayoutInput) -> Option<Vec<WindowId>> {
        self.inner.overview_order(workspace, input)
    }

    fn compute_overview(
        &mut self,
        workspace: u32,
        input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, String> {
        self.inner
            .compute_overview(workspace, input)
            .inspect_err(|e| {
                self.last_error = Some(format!("compute_overview error: {e}"));
            })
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

fn changed_rect(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() > 2.0
        || (a.y - b.y).abs() > 2.0
        || (a.width - b.width).abs() > 2.0
        || (a.height - b.height).abs() > 2.0
}

impl LuauLayoutApp {
    fn poses(&self) -> Vec<(WindowId, Rect, bool)> {
        self.state
            .active_workspace_window_order()
            .into_iter()
            .filter_map(|id| {
                self.state
                    .window(id)
                    .map(|w| (id, w.desired_pose.rect, w.desired_pose.hidden))
            })
            .collect()
    }

    fn hot_reload(&mut self) -> Result<(), Failure> {
        let compare = !self.state.is_overview_active()
            && self.state.active_grab().is_none()
            && !self.state.snap_tiled_springs();
        let before = compare.then(|| self.poses());
        let snaps = self.plugin.inner.export_workspace_snapshots();
        let mut reloaded =
            LuauLayoutPlugin::load_dir_with_budget(&self.scroll_dir, Duration::from_secs(2))
                .map_err(|e| Failure::assert("hot-reload-load", format!("reload failed: {e}")))?;
        reloaded.import_workspace_snapshots(snaps);
        self.plugin.inner = reloaded;
        self.reduce(Action::Relayout);
        if let Some(before) = before {
            self.compare_poses(&before);
        }
        Ok(())
    }

    fn compare_poses(&mut self, before: &[(WindowId, Rect, bool)]) {
        let after = self.poses();
        if before.len() != after.len() {
            self.hot_reload_mismatch = Some(format!(
                "hot-reload window count changed: {} -> {}",
                before.len(),
                after.len()
            ));
            return;
        }
        for ((id1, r1, h1), (id2, r2, h2)) in before.iter().zip(after.iter()) {
            let changed = id1 != id2 || h1 != h2 || changed_rect(*r1, *r2);
            if changed {
                self.hot_reload_mismatch = Some(format!(
                    "hot-reload changed pose for {:?}: before=({:?}, hidden={}) after=({:?}, hidden={})",
                    id1, r1, h1, r2, h2
                ));
                break;
            }
        }
    }

    fn reduce(&mut self, action: Action) {
        let _ = reduce_with_layout(&mut self.state, action, Some(&mut self.plugin));
    }

    fn swipe(&mut self, dx: i32) {
        self.reduce(Action::LayoutGesture {
            phase: GesturePhase::Begin,
            fingers: 3,
            dx: 0.0,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        });
        self.reduce(Action::LayoutGesture {
            phase: GesturePhase::Update,
            fingers: 3,
            dx: dx as f32,
            dy: 0.0,
            vx: (dx * 4) as f32,
            vy: 0.0,
        });
        self.reduce(Action::LayoutGesture {
            phase: GesturePhase::End,
            fingers: 3,
            dx: 0.0,
            dy: 0.0,
            vx: (dx * 4) as f32,
            vy: 0.0,
        });
    }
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

fn move_column(ws: u32) -> Action {
    Action::LayoutCommand {
        command: "move_column_to_workspace".to_owned(),
        args: BTreeMap::from([("workspace".to_owned(), LayoutValue::Int(i64::from(ws)))]),
    }
}

fn scroll_axis(dx: i32, dy: i32) -> Action {
    Action::LayoutScrollAxis {
        dx: dx as f32,
        dy: dy as f32,
        modifiers: KeyModifiers {
            mod_key: true,
            shift: false,
            ctrl: false,
        },
    }
}

impl Host for LuauLayoutHost {
    type App = LuauLayoutApp;
    type Action = LuauLayoutAction;
    type Reply = ();
    type Snap = LuauLayoutSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LuauLayoutApp, Failure> {
        let scroll_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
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
            LuauLayoutAction::ScrollCmdWithArg { command, key, val } => Action::LayoutCommand {
                command,
                args: BTreeMap::from([(key, LayoutValue::String(val))]),
            },
            LuauLayoutAction::MoveColumnToWorkspace(ws) => move_column(ws),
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
                app.swipe(dx);
                return Ok(());
            }
            LuauLayoutAction::ScrollAxis { dx, dy } => scroll_axis(dx, dy),
            LuauLayoutAction::HotReloadPlugin => return app.hot_reload(),
        };
        app.reduce(core_action);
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

fn column_choices(out: &mut Vec<Choice<LuauLayoutAction>>) {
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
}

fn scroll_choices(out: &mut Vec<Choice<LuauLayoutAction>>) {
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
}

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

    fn state(&self) {}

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

        column_choices(&mut out);
        scroll_choices(&mut out);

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
        checks::check(&app.state)
    }
}
