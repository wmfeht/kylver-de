// SPDX-License-Identifier: MIT

//! Integration tests for the bundled Niri-parity `kylver.scroll` stateful Luau layout plugin
//! driven end-to-end through [`LayoutPluginRegistry`] and [`kylver_core::reduce_with_layout`].

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use kylver_core::{
    Action, CompositorState, DecorationStyle, Direction, DragKind, Effect, GesturePhase,
    KeyModifiers, LayoutEngine, LayoutEvent, LayoutValue, MovedWindow, Rect, ResizeEdges, Size,
    TabPosition, TabStripSpec, WindowId, WindowPose, WindowState, reduce_with_layout,
};
use kylver_luau::{
    DEFAULT_DWINDLE_LAYOUT_ID, DEFAULT_MASTER_LAYOUT_ID, DEFAULT_SCROLL_LAYOUT_ID,
    LayoutPluginRegistry, LuauLayoutPlugin,
};

fn layouts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts")
}

type Args = BTreeMap<String, LayoutValue>;

fn text_arg(key: &str, value: &str) -> Args {
    Args::from([(key.to_owned(), LayoutValue::String(value.to_owned()))])
}

struct Layout {
    state: CompositorState,
    reg: LayoutPluginRegistry,
}

impl Layout {
    fn scroll() -> Self {
        Self::scroll_at(Size::new(1920, 1080))
    }

    fn scroll_at(size: Size) -> Self {
        Self::load(layouts_dir(), DEFAULT_SCROLL_LAYOUT_ID, size)
    }

    fn load(root: PathBuf, id: &str, size: Size) -> Self {
        let reg = LayoutPluginRegistry::discover(vec![root], Some(id));
        assert!(
            reg.is_plugin_loaded(),
            "{id} layout plugin must load cleanly"
        );
        let mut layout = Self {
            state: CompositorState::new(size),
            reg,
        };
        layout.apply(Action::SetAvailableLayouts {
            layouts: vec![id.to_owned()],
            default_layout: id.to_owned(),
        });
        layout
    }

    fn apply(&mut self, action: Action) -> Vec<Effect> {
        reduce_with_layout(&mut self.state, action, Some(&mut self.reg))
    }

    fn add(&mut self, id: u64) -> Vec<Effect> {
        self.apply(Action::WindowAdded { id: WindowId(id) })
    }

    fn add_windows(&mut self, ids: impl IntoIterator<Item = u64>) {
        for id in ids {
            self.add(id);
        }
    }

    fn focus(&mut self, id: u64) -> Vec<Effect> {
        self.apply(Action::FocusWindow { id: WindowId(id) })
    }

    fn resize(&mut self, dx: f32, dy: f32) -> Vec<Effect> {
        self.apply(Action::ResizeFocused { dx, dy })
    }

    fn swipe(&mut self, phase: GesturePhase, dx: f32, vx: f32) {
        self.apply(Action::LayoutGesture {
            phase,
            fingers: 3,
            dx,
            dy: 0.0,
            vx,
            vy: 0.0,
        });
    }

    fn command(&mut self, command: &str) {
        self.command_with(command, Args::new());
    }

    fn command_with(&mut self, command: &str, args: Args) {
        self.apply(Action::LayoutCommand {
            command: command.to_owned(),
            args,
        });
    }

    fn set_width(&mut self, spec: &str) {
        self.command_with("set_column_width", text_arg("spec", spec));
    }

    fn set_height(&mut self, spec: &str) {
        self.command_with("set_window_height", text_arg("spec", spec));
    }

    fn set_center_mode(&mut self, mode: &str) {
        self.command_with("set_center_focused_column", text_arg("mode", mode));
    }

    fn move_column(&mut self, target: LayoutValue) {
        self.command_with(
            "move_column_to_workspace",
            Args::from([("target".to_owned(), target)]),
        );
    }

    fn window(&self, id: WindowId) -> &WindowState {
        self.state.window(id).expect("window must exist")
    }

    fn pose(&self, id: u64) -> &WindowPose {
        &self.window(WindowId(id)).desired_pose
    }

    fn rect(&self, id: u64) -> Rect {
        self.pose(id).rect
    }

    fn order(&mut self, ws: u32) -> Vec<WindowId> {
        self.reg
            .overview_order(ws, &self.state.layout_input_for_workspace(ws))
            .expect("scroll layout must export overview_order")
    }

    fn assert_visible_tab(&self, visible: u64, hidden: &[u64]) {
        assert!(!self.pose(visible).hidden, "tab {visible}");
        for &id in hidden {
            assert!(self.pose(id).hidden, "tab {id}");
        }
    }

    fn assert_widths(&self, ids: &[u64], width: f32) {
        for &id in ids {
            assert_eq!(self.rect(id).width, width, "window {id}");
        }
    }

    fn assert_workspace(&self, ids: &[u64], workspace: u32) {
        for &id in ids {
            assert_eq!(
                self.window(WindowId(id)).workspace,
                workspace,
                "window {id}"
            );
        }
    }

    fn assert_focus_on(&self, workspace: u32, id: WindowId) {
        assert_eq!(self.state.active_workspace(), workspace);
        assert_eq!(self.state.focused_window(), Some(id));
    }

    fn add_right_output(&mut self, insets: kylver_core::OutputInsets) {
        let out2 = kylver_core::OutputCoreState {
            id: kylver_core::OutputId(2),
            name: "DP-2".to_owned(),
            logical_rect: Rect::new(1920.0, 0.0, 1920.0, 1080.0),
            scale_120: 120,
            transform: 0,
            insets,
            active_workspace: 2,
            prev_workspace: 2,
            mirror_of: None,
            enabled: true,
        };
        self.apply(Action::OutputAdded(out2));
    }
}

fn assert_tabs(strip: &TabStripSpec, ids: &[u64], active: WindowId) {
    assert_eq!(strip.tabs.len(), ids.len());
    for (tab, &id) in strip.tabs.iter().zip(ids) {
        assert_eq!(tab.id, WindowId(id));
        assert_eq!(tab.active, WindowId(id) == active, "tab {id}");
    }
}

/// Keep the temporary plugin on disk across discovery and live reloads.
struct ScrollOverride(tempfile::TempDir);

impl ScrollOverride {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("create temp plugin root");
        let plugin_dir = tmp.path().join("scroll");
        std::fs::create_dir_all(&plugin_dir).expect("create scroll override dir");
        std::fs::copy(
            layouts_dir().join("scroll/layout.luau"),
            plugin_dir.join("layout.luau"),
        )
        .expect("copy layout.luau");
        Self(tmp)
    }

    fn write_defaults(&self, defaults: &str) -> std::io::Result<()> {
        let manifest = format!(
            r#"
id = "kylver.scroll"
name = "Scroll"
version = "0.2.0"
kind = "layout"
entry = "layout.luau"

[defaults]
{defaults}
"#
        );
        std::fs::write(self.0.path().join("scroll/manifest.toml"), manifest)
    }

    fn load(&self) -> Layout {
        Layout::load(
            self.0.path().to_owned(),
            DEFAULT_SCROLL_LAYOUT_ID,
            Size::new(1920, 1080),
        )
    }
}

#[path = "scroll_layout/columns.rs"]
mod columns;
#[path = "scroll_layout/configuration.rs"]
mod configuration;
#[path = "scroll_layout/drag_insert.rs"]
mod drag_insert;
#[path = "scroll_layout/floating.rs"]
mod floating;
#[path = "scroll_layout/focus_cycle.rs"]
mod focus_cycle;
#[path = "scroll_layout/gaps.rs"]
mod gaps;
#[path = "scroll_layout/interaction.rs"]
mod interaction;
#[path = "scroll_layout/resize.rs"]
mod resize;
#[path = "scroll_layout/resize_edges.rs"]
mod resize_edges;
#[path = "scroll_layout/viewport.rs"]
mod viewport;
#[path = "scroll_layout/workspaces.rs"]
mod workspaces;
