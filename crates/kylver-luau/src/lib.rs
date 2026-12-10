//! Sandboxed Luau VM (`mlua`), plugin manifest schemas, compositor `WindowPose` layout runtime,
//! user workflow runtime, declarative shell extension [`ViewNode`] IR, [`HostBridge`] API,
//! [`ExtensionManager`], and live hot-reload filesystem watchers.

pub mod decoration;
pub mod error;
pub mod ext_api;
pub mod ext_manifest;
pub mod ext_runtime;
pub mod ext_watcher;
pub mod host_bridge;
pub mod layout;
pub mod manifest;
pub mod sandbox;
pub mod view_node;
pub mod watcher;
pub mod workflow;

pub use decoration::{
    DecorationPluginRegistry, LuauDecorationPlugin, MINIMAL_DECORATION_ID, NEON_DECORATION_ID,
};
pub use error::{HostError, HostResult, LuauError};
pub use ext_api::{ExtensionBindings, register_shell_module};
pub use ext_manifest::{
    EnumOption, ExtensionCapability, ExtensionKind, ExtensionManifest, ManifestSource, ModalChrome,
    ModalKeyPolicy, ModalPlacement, ModalSpec, SettingFieldKind, SettingFieldSchema,
};
pub use ext_runtime::{
    DEFAULT_INTERRUPT_BUDGET, ExtensionDiagnostics, ExtensionManager, ExtensionStatus,
    ExtensionSummary, ModalCtx, ModalOpenOutcome, MonitorCtx, OverlayCtx, PanelCtx,
};
pub use ext_watcher::{ExtensionReloadEvent, ExtensionWatcher};
pub use host_bridge::{
    HostBridge, HttpRequest, HttpResponse, MAX_TIMER_MS, MAX_TIMERS_PER_EXT, MIN_AFTER_MS,
    MIN_EVERY_MS, MIN_WALL_CLOCK_MS, NoopHostBridge, OverlayInputMode, ProcessRunOutput,
    ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, TimerSpec, UiCommand, XdgPaths,
};
pub use layout::{
    DEFAULT_DWINDLE_LAYOUT_ID, DEFAULT_FLOATING_LAYOUT_ID, DEFAULT_MASTER_LAYOUT_ID,
    DEFAULT_SCROLL_LAYOUT_ID, LayoutPluginRegistry, LuauLayoutPlugin,
};
pub use manifest::{Capability, DefaultValue, FocusPolicy, PluginKind, PluginManifest};
pub use sandbox::{DEFAULT_DECORATION_BUDGET, DEFAULT_LAYOUT_BUDGET};
pub use view_node::{
    ActionBinding, ActionRef, Align, BarSlotKind, BoxShadowSpec, ButtonVariant, CanvasOp,
    CanvasPoint, ChoiceOption, EdgeInsets, EffectSequencePreset, EffectSequenceSpec, FontWeight,
    IconSource, ImageAnchor, ImageFit, Justify, LinearGradientSpec, LinearGradientStop,
    LoopOpacitySpec, LoopRotateSpec, MAX_VIEW_NODE_DEPTH, MAX_VIEW_NODES, NodeProps, NodeStyle,
    ScrollAxis, SliderTick, SpringSpec, SurfaceEffectsRole, TextAlign, TransitionSpec, ViewNode,
    register_ui_module,
};
pub use watcher::{PluginWatcher, ReloadEvent};
pub use workflow::{
    DEFAULT_KEYBINDS_WORKFLOW_ID, LuauWorkflowPlugin, WorkflowContext, WorkflowRegistry,
};

#[cfg(test)]
mod tests {
    use std::path::Path;

    use kylver_core::{
        DecorationStyle, KeyChord, LayoutEngine, LayoutInput, LayoutWindow, Size, WindowId,
    };
    use tempfile::TempDir;

    use super::*;

    fn sample_input(count: usize, master_ratio: f32) -> LayoutInput {
        let windows = (0..count)
            .map(|idx| LayoutWindow {
                id: WindowId((idx + 1) as u64),
                order: idx,
                focused: idx + 1 == count,
                weight: 1.0,
                committed_size: Size::default(),
            })
            .collect();
        LayoutInput {
            layout_id: DEFAULT_MASTER_LAYOUT_ID.to_owned(),
            output_size: Size::new(1000, 600),
            top_inset: 0,
            outer_gap: 12,
            inner_gap: 10,
            master_ratio,
            focused: if count > 0 {
                Some(WindowId(count as u64))
            } else {
                None
            },
            windows,
        }
    }

    #[test]
    fn bundled_master_layout_plugin_computes_master_stack_poses() {
        let master_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts/master");
        let mut plugin = LuauLayoutPlugin::load_dir(&master_dir).expect("load bundled master");
        assert_eq!(plugin.manifest().id, DEFAULT_MASTER_LAYOUT_ID);

        // 1 window -> full usable area (976x576)
        let poses_1 = plugin
            .compute_poses(&sample_input(1, 0.55))
            .expect("compute 1 window");
        let p1 = poses_1.get(&WindowId(1)).expect("w1 pose");
        assert_eq!(p1.rect.x, 12.0);
        assert_eq!(p1.rect.y, 12.0);
        assert_eq!(p1.rect.width, 976.0);
        assert_eq!(p1.rect.height, 576.0);
        assert_eq!(p1.decorations, DecorationStyle::TilingBorder);

        // 3 windows -> master (531x576) + 2 equal stack windows (435x283 each)
        let poses_3 = plugin
            .compute_poses(&sample_input(3, 0.55))
            .expect("compute 3 windows");
        let m = poses_3.get(&WindowId(1)).expect("master");
        let s1 = poses_3.get(&WindowId(2)).expect("stack 1");
        let s2 = poses_3.get(&WindowId(3)).expect("stack 2");
        assert_eq!(m.rect.width, 531.0);
        assert_eq!(m.rect.height, 576.0);
        assert_eq!(s1.rect.x, 12.0 + 531.0 + 10.0);
        assert_eq!(s1.rect.width, 435.0);
        assert_eq!(s2.rect.width, 435.0);
        assert_eq!(s1.rect.height + 10.0 + s2.rect.height, 576.0);
    }

    #[test]
    fn bundled_dwindle_and_scroll_layouts_register_icons_and_compute_poses() {
        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut reg = LayoutPluginRegistry::discover(vec![layouts_root], None);

        assert_eq!(
            reg.ordered_layout_ids(),
            vec![
                DEFAULT_MASTER_LAYOUT_ID.to_owned(),
                DEFAULT_DWINDLE_LAYOUT_ID.to_owned(),
                DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
                DEFAULT_FLOATING_LAYOUT_ID.to_owned(),
            ]
        );
        assert_eq!(
            reg.icon_for(DEFAULT_MASTER_LAYOUT_ID),
            Some("layout-master")
        );
        assert_eq!(
            reg.icon_for(DEFAULT_DWINDLE_LAYOUT_ID),
            Some("layout-dwindle")
        );
        assert_eq!(
            reg.icon_for(DEFAULT_SCROLL_LAYOUT_ID),
            Some("layout-scroll")
        );
        assert_eq!(
            reg.icon_for(DEFAULT_FLOATING_LAYOUT_ID),
            Some("layout-floating")
        );

        // Dwindle with 4 windows splits vertically, then horizontally, then vertically again.
        let mut dwindle_input = sample_input(4, 0.55);
        dwindle_input.layout_id = DEFAULT_DWINDLE_LAYOUT_ID.to_owned();
        let d_poses = reg.compute(&dwindle_input).expect("compute dwindle");
        let d1 = d_poses.get(&WindowId(1)).expect("d1");
        let d2 = d_poses.get(&WindowId(2)).expect("d2");
        let d3 = d_poses.get(&WindowId(3)).expect("d3");
        let d4 = d_poses.get(&WindowId(4)).expect("d4");
        assert_eq!(d1.rect.width, 531.0);
        assert_eq!(d1.rect.height, 576.0);
        assert_eq!(d2.rect.x, d1.rect.x + d1.rect.width + 10.0);
        assert!(d3.rect.y > d2.rect.y);
        assert!(d4.rect.x > d3.rect.x);

        // Scroll with 3 windows glides horizontally when focused window moves from 1 to 3.
        let mut scroll_input = sample_input(3, 0.55);
        scroll_input.layout_id = DEFAULT_SCROLL_LAYOUT_ID.to_owned();
        scroll_input.focused = Some(WindowId(1));
        for w in &mut scroll_input.windows {
            w.focused = w.id == WindowId(1);
        }
        let s_first = reg.compute(&scroll_input).expect("compute scroll focus 1");
        let x1_when_first = s_first[&WindowId(1)].rect.x;
        let x3_when_first = s_first[&WindowId(3)].rect.x;
        assert_eq!(x1_when_first, 12.0);
        assert!(x3_when_first > x1_when_first);

        scroll_input.focused = Some(WindowId(3));
        for w in &mut scroll_input.windows {
            w.focused = w.id == WindowId(3);
        }
        let s_last = reg.compute(&scroll_input).expect("compute scroll focus 3");
        assert!(
            s_last[&WindowId(3)].rect.x < x3_when_first,
            "camera must scroll left to bring focused window 3 into view"
        );

        // Floating cascades windows diagonally and raises the focused window above peers.
        let mut float_input = sample_input(3, 0.55);
        float_input.layout_id = DEFAULT_FLOATING_LAYOUT_ID.to_owned();
        float_input.focused = Some(WindowId(2));
        for w in &mut float_input.windows {
            w.focused = w.id == WindowId(2);
        }
        let f_poses = reg.compute(&float_input).expect("compute floating");
        let f1 = f_poses[&WindowId(1)];
        let f2 = f_poses[&WindowId(2)];
        let f3 = f_poses[&WindowId(3)];
        assert_eq!(f1.decorations, DecorationStyle::FloatingTitlebar);
        assert!(f2.rect.x > f1.rect.x && f2.rect.y > f1.rect.y);
        assert!(f3.rect.x > f2.rect.x && f3.rect.y > f2.rect.y);
        assert!(f2.z_index > f1.z_index && f2.z_index > f3.z_index);
    }

    #[test]
    fn sandbox_blocks_infinite_loops_via_budget() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("hang");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            r#"
id = "test.hang"
name = "Hang"
kind = "layout"
entry = "layout.luau"
"#,
        )
        .expect("write manifest");
        std::fs::write(
            dir.join("layout.luau"),
            r#"
return {
    compute = function(ctx)
        while true do end
    end
}
"#,
        )
        .expect("write script");

        let mut plugin =
            LuauLayoutPlugin::load_dir_with_budget(&dir, std::time::Duration::from_millis(10))
                .expect("module loads cleanly");

        let err = plugin
            .compute_poses(&sample_input(1, 0.5))
            .expect_err("infinite loop must abort");
        assert!(matches!(err, LuauError::BudgetExceeded { .. }));
    }

    #[test]
    fn user_override_root_shadows_bundled_plugin_by_id() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_root = tmp.path().join("sys");
        let user_root = tmp.path().join("user");
        std::fs::create_dir_all(sys_root.join("master")).expect("mkdir sys");
        std::fs::create_dir_all(user_root.join("master")).expect("mkdir user");

        let manifest = r#"
id = "kylver.master"
name = "Master"
kind = "layout"
entry = "layout.luau"
"#;
        std::fs::write(sys_root.join("master/manifest.toml"), manifest).expect("write");
        std::fs::write(user_root.join("master/manifest.toml"), manifest).expect("write");

        std::fs::write(
            sys_root.join("master/layout.luau"),
            r#"
return {
    compute = function(ctx)
        local out = {}
        for _, w in ipairs(ctx.windows) do
            out[w.id] = { rect = { x = 1, y = 1, width = 100, height = 100 } }
        end
        return out
    end
}
"#,
        )
        .expect("write sys");

        std::fs::write(
            user_root.join("master/layout.luau"),
            r#"
return {
    compute = function(ctx)
        local out = {}
        for _, w in ipairs(ctx.windows) do
            out[w.id] = { rect = { x = 42, y = 42, width = 500, height = 400 } }
        end
        return out
    end
}
"#,
        )
        .expect("write user");

        let mut reg = LayoutPluginRegistry::discover(vec![sys_root, user_root], None);
        assert!(reg.is_plugin_loaded());
        let poses = reg.compute(&sample_input(1, 0.5)).expect("compute");
        let p = poses.get(&WindowId(1)).expect("w1");
        assert_eq!(p.rect.x, 42.0);
        assert_eq!(p.rect.width, 500.0);
    }

    #[test]
    fn bundled_keybinds_workflow_handles_close_terminal_and_resize() {
        let keybinds_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows/keybinds");
        let plugin = LuauWorkflowPlugin::load_dir(&keybinds_dir).expect("load bundled keybinds");
        assert_eq!(plugin.manifest().id, DEFAULT_KEYBINDS_WORKFLOW_ID);

        let ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: Some(WindowId(1)),
            window_count: 2,
            master_ratio: 0.55,
            focused_floating: false,
        };

        let close_actions = plugin
            .trigger(&KeyChord::parse("Mod+W").expect("parse"), &ctx)
            .expect("trigger Mod+W")
            .expect("Mod+W bound");
        assert_eq!(close_actions, vec![kylver_core::Action::CloseFocused]);

        let term_actions = plugin
            .trigger(&KeyChord::parse("Mod+Return").expect("parse"), &ctx)
            .expect("trigger Mod+Return")
            .expect("Mod+Return bound");
        assert_eq!(
            term_actions,
            vec![kylver_core::Action::Spawn {
                program: "foot".to_owned(),
                args: Vec::new(),
            }]
        );

        let resize_actions = plugin
            .trigger(&KeyChord::parse("Mod+Right").expect("parse"), &ctx)
            .expect("trigger Mod+Right")
            .expect("Mod+Right bound");
        assert_eq!(
            resize_actions,
            vec![kylver_core::Action::ResizeFocused { dx: 64.0, dy: 0.0 }]
        );
    }

    #[test]
    fn workflow_denies_undeclared_capabilities() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("restricted");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            r#"
id = "test.restricted"
name = "Restricted"
kind = "workflow"
entry = "keybinds.luau"
capabilities = ["window.manage"]
"#,
        )
        .expect("write manifest");
        std::fs::write(
            dir.join("keybinds.luau"),
            r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+Return", function(ctx)
        return { kylver.action.spawn(ctx.terminal) }
    end)
end
return M
"#,
        )
        .expect("write script");

        let plugin = LuauWorkflowPlugin::load_dir(&dir).expect("load plugin");
        let ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: None,
            window_count: 0,
            master_ratio: 0.55,
            focused_floating: false,
        };

        let err = plugin
            .trigger(&KeyChord::parse("Mod+Return").expect("parse"), &ctx)
            .expect_err("spawn must be denied without process.spawn capability");
        assert!(matches!(
            err,
            LuauError::CapabilityDenied {
                capability: "process.spawn",
                ..
            }
        ));
    }
}

#[cfg(test)]
mod extension_tests {
    use std::{
        path::Path,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };

    use tempfile::TempDir;

    use super::*;

    fn write_ext(dir: &Path, manifest: &str, init_luau: &str) {
        std::fs::create_dir_all(dir).expect("create extension directory");
        std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest.toml");
        std::fs::write(dir.join("init.luau"), init_luau).expect("write init.luau");
    }

    #[derive(Default)]
    struct MockHostBridge {
        compositor_calls: Mutex<Vec<(String, String, serde_json::Value)>>,
        ui_commands: Mutex<Vec<(String, UiCommand)>>,
        fs_files: Mutex<std::collections::BTreeMap<String, String>>,
    }

    impl HostBridge for MockHostBridge {
        fn compositor_call(
            &self,
            ext_id: &str,
            method: &str,
            params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            self.compositor_calls
                .lock()
                .expect("lock compositor_calls")
                .push((ext_id.to_owned(), method.to_owned(), params));
            match method {
                "workspaces" => Ok(serde_json::json!([
                    { "id": 1, "active": true },
                    { "id": 2, "active": false }
                ])),
                _ => Ok(serde_json::json!({ "ok": true })),
            }
        }

        fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<serde_json::Value> {
            self.ui_commands
                .lock()
                .expect("lock ui_commands")
                .push((ext_id.to_owned(), command));
            Ok(serde_json::json!({ "handled": true }))
        }

        fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
            self.fs_files
                .lock()
                .expect("lock fs_files")
                .get(path)
                .cloned()
                .ok_or_else(|| HostError::NotFound(path.to_owned()))
        }
    }

    #[test]
    fn bar_panel_modal_and_hud_extensions_build_view_nodes_and_dispatch_actions() {
        let tmp = TempDir::new().expect("tempdir");
        let bundled = tmp.path().join("bundled");
        let ext_dir = bundled.join("kylver.demo");

        write_ext(
            &ext_dir,
            r#"
id = "kylver.demo"
name = "Demo Extension"
version = "0.1.0"
kinds = ["bar", "panel", "modal", "hud"]
capabilities = ["ui", "compositor"]

[defaults]
label = "Kylver"

[modal]
placement = "center"
width = 520
chrome = "card"
commands = ["demo", "quick-demo"]

[[settings_schema]]
key = "label"
label = "Display Label"
type = "string"
"#,
            r##"
local M = {}

function M.init(ctx)
    local workspaces = shell.compositor.workspaces()
    return {
        label = ctx.config.label or "Fallback",
        clicks = 0,
        workspace_count = #workspaces,
        opened_with = nil,
        last_key = nil,
        closed_reason = nil,
    }
end

function M.render_bar(state, monitor_ctx)
    return ui.row({ gap = 6, align = "center", key = "bar-root" }, {
        ui.bar_icon_button({
            key = "btn",
            glyph = "K",
            label = state.label .. ":" .. tostring(state.clicks),
            active = monitor_ctx.panel_open == true,
            on_press = ui.action("increment", { step = 2 }),
        }),
        ui.dot({ diameter = 8, fill = "accent" }),
    })
end

function M.render_panel(state, _panel_ctx)
    return ui.col({ gap = 8, padding = { v = 8, h = 12 } }, {
        ui.panel_hero({
            title = state.label,
            subtitle = "Workspaces: " .. tostring(state.workspace_count),
            trailing = ui.button({
                label = "Toggle",
                variant = "primary",
                on_press = "toggle_ui",
            }),
        }),
        ui.section_header({ title = "Controls" }),
        ui.slider({
            label = "Volume",
            min = 0,
            max = 100,
            value = 42,
            unit = "%",
            ticks = { 0, { value = 50, label = "Half" }, 100 },
            on_change = "set_volume",
        }),
        ui.canvas({
            width = 120,
            height = 40,
            ops = {
                ui.draw.rect({ x = 2, y = 2, width = 116, height = 36, fill = "#1e1e2e", radius = 6 }),
                ui.draw.circle({ cx = 20, cy = 20, radius = 8, fill = "accent" }),
                ui.draw.line({ x1 = 35, y1 = 20, x2 = 100, y2 = 20, stroke = "#cdd6f4", stroke_width = 2 }),
                ui.draw.text({ x = 60, y = 12, text = "OK", align = "center" }),
            },
        }),
        ui.separator(),
        ui.menu_row({ label = "Close", danger = true, on_press = "close" }),
    })
end

function M.on_open(state, args, _modal_ctx)
    if args and args.abort then
        return { cancel = true, notify = "blocked" }
    end
    state.opened_with = args and args.query or "default"
    return { cancel = false }
end

function M.render_modal(state, _modal_ctx)
    return ui.box({
        key = "modal-card",
        radius = 12,
        motion = "snap",
        transition = { opacity = 0.0, scale = 0.96, enter_spring = { duration = 0.2, bounce = 0.1 } },
        shadow = { { x = 0, y = 8, blur = 24, color = "#00000066" } },
        gradient = {
            angle_deg = 90,
            stops = {
                { pos = 0.0, color = "#1e1e2e" },
                { pos = 1.0, color = "#181825" },
            },
        },
        surface_effects = "panel",
    }, {
        ui.text("Query: " .. tostring(state.opened_with), { align = "center", font_weight = "semibold" }),
    })
end

function M.on_key(state, ev)
    state.last_key = ev.key
    return ev.key == "Enter"
end

function M.on_close(state, reason)
    state.closed_reason = reason
end

function M.render_hud(state, _overlay_ctx)
    return ui.text("HUD:" .. tostring(state.clicks))
end

function M.on_action(state, action_id, payload)
    if action_id == "increment" then
        state.clicks = state.clicks + (payload and payload.step or 1)
    elseif action_id == "toggle_ui" then
        shell.ui.toggle_panel("kylver.demo", "DP-1")
    end
end

return M
"##,
        );

        let host = Arc::new(MockHostBridge::default());
        let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(bundled), None);
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "expected clean discovery, got {errs:?}");

        let list = mgr.list_extensions();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "kylver.demo");
        assert_eq!(list[0].source, ManifestSource::Bundled);
        assert_eq!(list[0].status, ExtensionStatus::Active);

        // Bar render + caching
        let ctx = MonitorCtx::default();
        let node1 = mgr.render_bar("kylver.demo", &ctx).expect("bar node");
        match &node1 {
            ViewNode::Row { children, .. } => {
                assert_eq!(children.len(), 2);
                assert!(matches!(
                    &children[0],
                    ViewNode::BarIconButton {
                        label: Some(l),
                        active: false,
                        ..
                    } if l == "Kylver:0"
                ));
            }
            other => panic!("expected Row, got {other:?}"),
        }
        let _ = mgr.render_bar("kylver.demo", &ctx).expect("bar cache hit");
        let diag = mgr.diagnostics("kylver.demo").expect("diagnostics");
        assert_eq!(diag.bar_renders, 1);
        assert_eq!(diag.bar_cache_hits, 1);

        // Action dispatch mutates state and busts cache
        mgr.dispatch_action("kylver.demo", "increment", serde_json::json!({ "step": 3 }))
            .expect("dispatch increment");
        let node2 = mgr.render_bar("kylver.demo", &ctx).expect("bar node 2");
        assert!(matches!(
            node2,
            ViewNode::Row { ref children, .. }
                if matches!(&children[0], ViewNode::BarIconButton { label: Some(l), .. } if l == "Kylver:3")
        ));

        // Action calling shell.ui.toggle_panel hits HostBridge
        mgr.dispatch_action("kylver.demo", "toggle_ui", serde_json::Value::Null)
            .expect("dispatch toggle_ui");
        assert_eq!(host.ui_commands.lock().expect("lock ui_commands").len(), 1);

        // Panel render verifies complex controls + canvas ops
        let panel = mgr
            .render_panel("kylver.demo", &PanelCtx::default())
            .expect("panel node");
        match panel {
            ViewNode::Col { children, .. } => {
                assert_eq!(children.len(), 6);
                assert!(
                    matches!(&children[0], ViewNode::PanelHero { subtitle: Some(s), .. } if s == "Workspaces: 2")
                );
                assert!(matches!(&children[2], ViewNode::Slider { ticks, .. } if ticks.len() == 3));
                assert!(matches!(&children[3], ViewNode::Canvas { ops, .. } if ops.len() == 4));
            }
            other => panic!("expected Col, got {other:?}"),
        }

        // Modal alias lookup + lifecycle hooks
        assert_eq!(
            mgr.resolve_modal_id("quick-demo").as_deref(),
            Some("kylver.demo")
        );
        assert_eq!(
            mgr.modal_spec("kylver.demo").expect("modal spec").chrome,
            ModalChrome::Card
        );
        let cancelled = mgr
            .on_modal_open(
                "kylver.demo",
                serde_json::json!({ "abort": true }),
                &ModalCtx::default(),
            )
            .expect("cancel outcome");
        assert!(cancelled.cancel);
        assert_eq!(cancelled.notify.as_deref(), Some("blocked"));

        let opened = mgr
            .on_modal_open(
                "kylver.demo",
                serde_json::json!({ "query": "firefox" }),
                &ModalCtx::default(),
            )
            .expect("open outcome");
        assert!(!opened.cancel);
        let modal = mgr
            .render_modal("kylver.demo", &ModalCtx::default())
            .expect("modal node");
        assert!(matches!(
            modal,
            ViewNode::Box { ref props, ref children }
                if props.style.motion == Some(SpringSpec::Preset("snap".to_owned()))
                && props.style.surface_effects == Some(SurfaceEffectsRole::Panel)
                && matches!(&children[0], ViewNode::Text { text, .. } if text == "Query: firefox")
        ));
        assert!(mgr.on_modal_key("kylver.demo", serde_json::json!({ "key": "Enter" })));
        assert!(!mgr.on_modal_key("kylver.demo", serde_json::json!({ "key": "Escape" })));
        mgr.on_modal_close("kylver.demo", "escape");

        // HUD render
        let hud = mgr
            .render_hud("kylver.demo", &OverlayCtx::default())
            .expect("hud node");
        assert!(matches!(hud, ViewNode::Text { text, .. } if text == "HUD:3"));
        let diag = mgr.diagnostics("kylver.demo").expect("final diagnostics");
        assert_eq!(diag.panel_renders, 1);
        assert_eq!(diag.modal_renders, 1);
        assert_eq!(diag.hud_renders, 1);
    }

    #[test]
    fn timers_fire_deterministically_and_enforce_per_extension_limits() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("timer_ext");
        write_ext(
            &ext_dir,
            r#"
id = "kylver.timer-test"
name = "Timer Test"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["timer"]
"#,
            r#"
local M = {}

function M.init()
    local state = { once_hits = 0, repeat_hits = 0, cancelled_hits = 0 }
    shell.timer.after_ms(50, "once.tick")
    state.repeat_id = shell.timer.every_ms(1000, "repeat.tick")
    local doomed = shell.timer.after_ms(50, "cancelled.tick")
    shell.timer.cancel(doomed)
    return state
end

function M.on_event(state, topic, _payload)
    if topic == "once.tick" then
        state.once_hits = state.once_hits + 1
    elseif topic == "repeat.tick" then
        state.repeat_hits = state.repeat_hits + 1
    elseif topic == "cancelled.tick" then
        state.cancelled_hits = state.cancelled_hits + 1
    end
end

function M.on_action(state, action_id)
    if action_id == "flood_timers" then
        for i = 1, 12 do
            shell.timer.every_ms(1000, "flood." .. tostring(i))
        end
    end
end

function M.render_bar(state)
    return ui.text(
        tostring(state.once_hits) .. ":" .. tostring(state.repeat_hits) .. ":" .. tostring(state.cancelled_hits)
    )
end

return M
"#,
        );

        let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
        mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
            .expect("load timer_ext");

        let base = Instant::now();
        // Before 50ms: nothing fires yet (schedule happened at ~base)
        assert!(mgr.tick_timers(base).is_empty());

        // At +60ms: one-shot fires, cancelled timer does not, repeating (1000ms) does not.
        let fired1 = mgr.tick_timers(base + Duration::from_millis(60));
        assert_eq!(fired1, vec!["kylver.timer-test".to_owned()]);
        let n1 = mgr
            .render_bar("kylver.timer-test", &MonitorCtx::default())
            .expect("render 1");
        assert!(matches!(n1, ViewNode::Text { text, .. } if text == "1:0:0"));

        // At +1100ms: one-shot does NOT fire again; repeating timer fires once.
        let fired2 = mgr.tick_timers(base + Duration::from_millis(1100));
        assert_eq!(fired2, vec!["kylver.timer-test".to_owned()]);
        let n2 = mgr
            .render_bar("kylver.timer-test", &MonitorCtx::default())
            .expect("render 2");
        assert!(matches!(n2, ViewNode::Text { text, .. } if text == "1:1:0"));

        // At +2200ms: repeating timer fires a second time.
        let fired3 = mgr.tick_timers(base + Duration::from_millis(2200));
        assert_eq!(fired3, vec!["kylver.timer-test".to_owned()]);
        let n3 = mgr
            .render_bar("kylver.timer-test", &MonitorCtx::default())
            .expect("render 3");
        assert!(matches!(n3, ViewNode::Text { text, .. } if text == "1:2:0"));

        // Exceeding MAX_TIMERS_PER_EXT errors cleanly.
        let err = mgr
            .dispatch_action("kylver.timer-test", "flood_timers", serde_json::Value::Null)
            .expect_err("flooding timers must fail");
        assert!(matches!(err, LuauError::ExtensionRuntime { .. }));
    }

    #[test]
    fn capability_gating_denies_undeclared_host_apis_and_topics() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("restricted");
        write_ext(
            &ext_dir,
            r#"
id = "kylver.restricted"
name = "Restricted"
version = "0.1.0"
kinds = ["bar"]
capabilities = []
"#,
            r#"
local M = {}

function M.init()
    return {}
end

function M.on_action(_state, action_id)
    if action_id == "read_fs" then
        shell.fs.read("/etc/hosts")
    elseif action_id == "call_compositor" then
        shell.compositor.workspaces()
    elseif action_id == "sub_pipewire" then
        shell.on("pipewire.changed")
    end
end

function M.render_bar()
    return ui.text("safe")
end

return M
"#,
        );

        let host = Arc::new(MockHostBridge::default());
        let mut mgr = ExtensionManager::new(host);
        mgr.load_extension_dir(&ext_dir, ManifestSource::User)
            .expect("load restricted");

        let err = mgr
            .dispatch_action("kylver.restricted", "read_fs", serde_json::Value::Null)
            .expect_err("fs.read without capability must fail");
        assert!(
            err.to_string().contains("capability denied"),
            "unexpected error: {err}"
        );

        // Reload to reset status from Error -> Active before checking next capability gate.
        mgr.reload_extension("kylver.restricted")
            .expect("reload restricted");
        let err = mgr
            .dispatch_action(
                "kylver.restricted",
                "call_compositor",
                serde_json::Value::Null,
            )
            .expect_err("compositor call without capability must fail");
        assert!(err.to_string().contains("compositor"), "got: {err}");

        mgr.reload_extension("kylver.restricted")
            .expect("reload restricted again");
        let err = mgr
            .dispatch_action("kylver.restricted", "sub_pipewire", serde_json::Value::Null)
            .expect_err("pipewire topic subscription without capability must fail");
        assert!(err.to_string().contains("pipewire"), "got: {err}");
    }

    #[test]
    fn infinite_loop_is_aborted_by_interrupt_budget_and_isolated_from_peers() {
        let tmp = TempDir::new().expect("tempdir");
        let bundled = tmp.path().join("bundled");

        write_ext(
            &bundled.join("hang"),
            r#"
id = "kylver.hang"
name = "Hang"
version = "0.1.0"
kinds = ["bar"]
"#,
            r#"
local M = {}
function M.init()
    return {}
end
function M.render_bar()
    while true do end
end
function M.on_action()
    while true do end
end
return M
"#,
        );

        write_ext(
            &bundled.join("healthy"),
            r#"
id = "kylver.healthy"
name = "Healthy"
version = "0.1.0"
kinds = ["bar"]
"#,
            r#"
local M = {}
function M.render_bar()
    return ui.text("ok")
end
return M
"#,
        );

        let mut mgr = ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(bundled), None)
            .with_interrupt_budget(Duration::from_millis(15));
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty());

        // Action infinite loop returns InterruptTimeout and marks extension as Error.
        let err = mgr
            .dispatch_action("kylver.hang", "spin", serde_json::Value::Null)
            .expect_err("infinite loop must abort");
        assert!(matches!(err, LuauError::InterruptTimeout { .. }));
        assert!(matches!(
            mgr.extension_status("kylver.hang"),
            Some(ExtensionStatus::Error { .. })
        ));

        // Rendering the faulted extension yields an isolated urgent error badge.
        let badge = mgr
            .render_bar("kylver.hang", &MonitorCtx::default())
            .expect("error badge");
        assert!(matches!(
            badge,
            ViewNode::BarIconButton {
                slot: BarSlotKind::Status,
                color: Some(c),
                ..
            } if c == "urgent"
        ));

        // Sibling extension remains completely unaffected.
        assert_eq!(
            mgr.extension_status("kylver.healthy"),
            Some(&ExtensionStatus::Active)
        );
        let healthy = mgr
            .render_bar("kylver.healthy", &MonitorCtx::default())
            .expect("healthy node");
        assert!(matches!(healthy, ViewNode::Text { text, .. } if text == "ok"));
    }

    #[test]
    fn user_dir_shadows_bundled_extension_by_id_and_hot_reloads_on_edit() {
        let tmp = TempDir::new().expect("tempdir");
        let bundled = tmp.path().join("bundled");
        let user = tmp.path().join("user");

        let manifest = r#"
id = "kylver.clock"
name = "Clock"
version = "0.1.0"
kinds = ["bar"]
"#;

        write_ext(
            &bundled.join("clock"),
            manifest,
            r#"
local M = {}
function M.render_bar()
    return ui.text("bundled-v1")
end
return M
"#,
        );
        write_ext(
            &user.join("my-clock"),
            manifest,
            r#"
local M = {}
function M.render_bar()
    return ui.text("user-v1")
end
return M
"#,
        );

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(bundled.clone()),
            Some(user.clone()),
        );
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty());

        assert_eq!(
            mgr.extension_source("kylver.clock"),
            Some(ManifestSource::User)
        );
        let n1 = mgr
            .render_bar("kylver.clock", &MonitorCtx::default())
            .expect("user render");
        assert!(matches!(n1, ViewNode::Text { text, .. } if text == "user-v1"));

        // Watch user dir and edit init.luau to verify live hot-reload.
        let watcher = ExtensionWatcher::new([bundled, user.clone()]).expect("create watcher");
        std::fs::write(
            user.join("my-clock/init.luau"),
            r#"
local M = {}
function M.render_bar()
    return ui.text("user-v2")
end
return M
"#,
        )
        .expect("update user init.luau");

        // Wait briefly for inotify event and apply pending reloads.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut reloaded = false;
        while Instant::now() < deadline {
            let results = watcher.apply_pending_reloads(&mut mgr);
            if !results.is_empty() {
                assert_eq!(results.len(), 1);
                assert_eq!(results[0].as_ref().expect("reload ok"), "kylver.clock");
                reloaded = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            reloaded,
            "ExtensionWatcher should detect modified .luau file"
        );

        let n2 = mgr
            .render_bar("kylver.clock", &MonitorCtx::default())
            .expect("reloaded render");
        assert!(matches!(n2, ViewNode::Text { text, .. } if text == "user-v2"));
        assert_eq!(mgr.diagnostics("kylver.clock").expect("diag").reloads, 1);
    }

    #[test]
    fn sandboxed_require_loads_local_modules_and_blocks_traversal() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("modext");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(tmp.path().join("secret.luau"), "return 'escaped'").expect("write secret");
        std::fs::write(ext_dir.join("helper.luau"), "return { greeting = 'hello' }")
            .expect("write helper");
        write_ext(
            &ext_dir,
            r#"
id = "kylver.modext"
name = "ModExt"
version = "0.1.0"
kinds = ["bar"]
"#,
            r#"
local helper = require("helper")
local M = {}
function M.render_bar()
    return ui.text(helper.greeting)
end
function M.on_action()
    return require("../secret")
end
return M
"#,
        );

        let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
        mgr.load_extension_dir(&ext_dir, ManifestSource::User)
            .expect("load modext");

        let node = mgr
            .render_bar("kylver.modext", &MonitorCtx::default())
            .expect("render");
        assert!(matches!(node, ViewNode::Text { text, .. } if text == "hello"));

        let err = mgr
            .dispatch_action("kylver.modext", "escape", serde_json::Value::Null)
            .expect_err("parent traversal in require() must be denied");
        assert!(
            err.to_string().contains("traversal"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn event_delivery_ipc_config_changed_and_enable_toggle_work_end_to_end() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("ipc_ext");
        write_ext(
            &ext_dir,
            r#"
id = "kylver.ipc-demo"
name = "IPC Demo"
version = "0.1.0"
kinds = ["bar", "service"]
capabilities = ["compositor", "ipc", "timer"]

[defaults]
prefix = "ws"
"#,
            r#"
local M = {}

function M.init(ctx)
    local state = { prefix = ctx.config.prefix, last_ws = 1, updates = 0 }
    shell.compositor.on_event("workspace", function(payload, _topic, st)
        if payload and payload.id then
            st.last_ws = payload.id
        end
    end)
    shell.on("custom.noop")
    shell.ipc.register("ws-ctl", function(action, args, st)
        if action == "get" then
            return { prefix = st.prefix, ws = st.last_ws }
        elseif action == "set" and args and args[1] then
            st.last_ws = args[1]
            return { ok = true }
        end
        return nil
    end)
    return state
end

function M.on_event(state, topic, _payload)
    if topic == "custom.noop" then
        return false
    end
    state.updates = state.updates + 1
    return true
end

function M.on_config_changed(state, cfg)
    state.prefix = cfg.prefix or state.prefix
end

function M.render_bar(state)
    return ui.text(state.prefix .. ":" .. tostring(state.last_ws) .. ":" .. tostring(state.updates))
end

return M
"#,
        );

        let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
        mgr.load_extension_dir(&ext_dir, ManifestSource::Bundled)
            .expect("load ipc_ext");

        // Initial render + cache warm
        let ctx = MonitorCtx::default();
        let n0 = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar 0");
        assert!(matches!(n0, ViewNode::Text { text, .. } if text == "ws:1:0"));

        // `custom.noop` returns false -> suppresses cache busting & notification
        let noop = mgr.deliver_event("custom.noop", serde_json::Value::Null);
        assert!(noop.is_empty());
        let _ = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar hit");
        assert_eq!(
            mgr.diagnostics("kylver.ipc-demo")
                .expect("diag")
                .bar_cache_hits,
            1
        );

        // `compositor.workspace` notifies subscriber and mutates state
        let notified = mgr.deliver_event("compositor.workspace", serde_json::json!({ "id": 4 }));
        assert_eq!(notified, vec!["kylver.ipc-demo".to_owned()]);
        let n1 = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar 1");
        assert!(matches!(n1, ViewNode::Text { text, .. } if text == "ws:4:1"));

        // IPC get & set
        let reply = mgr.on_ipc("ws-ctl", "get", Vec::new()).expect("ipc get");
        assert_eq!(reply, serde_json::json!({ "prefix": "ws", "ws": 4 }));

        mgr.on_ipc("ws-ctl", "set", vec![serde_json::json!(7)])
            .expect("ipc set");
        mgr.on_config_changed("kylver.ipc-demo", serde_json::json!({ "prefix": "desk" }))
            .expect("config changed");
        let n2 = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar 2");
        assert!(matches!(n2, ViewNode::Text { text, .. } if text == "desk:7:1"));

        // Disable -> render returns None and IPC target is unavailable; re-enable -> fresh state
        mgr.set_enabled("kylver.ipc-demo", false).expect("disable");
        assert!(mgr.render_bar("kylver.ipc-demo", &ctx).is_none());
        assert!(matches!(
            mgr.on_ipc("ws-ctl", "get", Vec::new()),
            Err(LuauError::IpcTargetNotFound(_))
        ));

        mgr.set_enabled("kylver.ipc-demo", true).expect("re-enable");
        assert_eq!(
            mgr.extension_status("kylver.ipc-demo"),
            Some(&ExtensionStatus::Active)
        );
        let n3 = mgr.render_bar("kylver.ipc-demo", &ctx).expect("bar 3");
        assert!(matches!(n3, ViewNode::Text { text, .. } if text == "ws:1:0"));
    }

    #[test]
    fn manifest_validation_rejects_bad_entries_and_colliding_modal_commands() {
        let bad_entry = ExtensionManifest::from_toml_str(
            r#"
id = "kylver.bad"
name = "Bad"
version = "0.1.0"
entry = "../escape.luau"
"#,
            Path::new("manifest.toml"),
        );
        assert!(matches!(
            bad_entry,
            Err(LuauError::ManifestValidation { .. })
        ));

        let tmp = TempDir::new().expect("tempdir");
        let modal_a = tmp.path().join("modal_a");
        let modal_b = tmp.path().join("modal_b");
        write_ext(
            &modal_a,
            r#"
id = "kylver.modal-a"
name = "Modal A"
version = "0.1.0"
kinds = ["modal"]

[modal]
commands = ["picker"]
"#,
            "return {}",
        );
        write_ext(
            &modal_b,
            r#"
id = "kylver.modal-b"
name = "Modal B"
version = "0.1.0"
kinds = ["modal"]

[modal]
commands = ["picker"]
"#,
            "return {}",
        );

        let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
        mgr.load_extension_dir(&modal_a, ManifestSource::Bundled)
            .expect("load modal_a");
        let collision = mgr
            .load_extension_dir(&modal_b, ManifestSource::User)
            .expect_err("duplicate modal command must be rejected");
        assert!(matches!(collision, LuauError::ManifestValidation { .. }));
    }

    #[test]
    fn view_node_lowering_rejects_invalid_slider_and_canvas_payloads() {
        let lua = mlua::Lua::new();
        let ui = register_ui_module(&lua).expect("register ui");
        lua.globals().set("ui", ui).expect("set ui");

        let bad_slider: mlua::Value = lua
            .load("return ui.slider({ min = 10, max = 5, value = 7 })")
            .eval()
            .expect("eval bad slider");
        assert!(matches!(
            ViewNode::from_lua_value(&lua, bad_slider),
            Err(LuauError::ViewNodeLowering { .. })
        ));

        let bad_pixels: mlua::Value = lua
            .load("return ui.canvas({ width = 4, height = 4, ops = { ui.draw.pixels({ width = 2, height = 2, rgba = 'short' }) } })")
            .eval()
            .expect("eval bad pixels");
        assert!(matches!(
            ViewNode::from_lua_value(&lua, bad_pixels),
            Err(LuauError::ViewNodeLowering { .. })
        ));
    }

    #[test]
    fn cyclic_deep_and_dag_view_node_tables_fail_cleanly_without_crash() {
        let lua = mlua::Lua::new();
        let ui = register_ui_module(&lua).expect("register ui");
        lua.globals().set("ui", ui).expect("set ui");

        // Cyclic table: t.children = { t }
        let cyclic: mlua::Value = lua
            .load(
                r#"
local t = ui.box({})
t.children = { t }
return t
"#,
            )
            .eval()
            .expect("eval cyclic");
        let err = ViewNode::from_lua_value(&lua, cyclic).expect_err("cyclic table must fail");
        assert!(
            matches!(&err, LuauError::ViewNodeLowering { message, .. } if message.contains("depth")),
            "expected depth lowering error, got {err:?}"
        );

        // Over-deep linear chain (> MAX_VIEW_NODE_DEPTH)
        let deep: mlua::Value = lua
            .load(format!(
                r#"
local node = ui.text("leaf")
for _ = 1, {} do
    node = ui.box({{}}, {{ node }})
end
return node
"#,
                MAX_VIEW_NODE_DEPTH + 2
            ))
            .eval()
            .expect("eval deep");
        let err = ViewNode::from_lua_value(&lua, deep).expect_err("over-deep tree must fail");
        assert!(
            matches!(&err, LuauError::ViewNodeLowering { message, .. } if message.contains("depth")),
            "expected depth lowering error, got {err:?}"
        );

        // Exponential DAG bomb: depth 18 (< 64) but 2^18 - 1 > MAX_VIEW_NODES
        let dag: mlua::Value = lua
            .load(
                r#"
local node = ui.text("leaf")
for _ = 1, 18 do
    node = ui.row({}, { node, node })
end
return node
"#,
            )
            .eval()
            .expect("eval dag");
        let err = ViewNode::from_lua_value(&lua, dag).expect_err("DAG bomb must fail");
        assert!(
            matches!(&err, LuauError::ViewNodeLowering { message, .. } if message.contains("node count")),
            "expected node count lowering error, got {err:?}"
        );

        // Inside ExtensionManager::render_bar, a cyclic table is isolated into an error badge.
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("cyclic_ext");
        write_ext(
            &ext_dir,
            r#"
id = "kylver.cyclic"
name = "Cyclic"
version = "0.1.0"
kinds = ["bar"]
"#,
            r#"
local M = {}
function M.render_bar()
    local t = ui.box({})
    t.children = { t }
    return t
end
return M
"#,
        );
        let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
        mgr.load_extension_dir(&ext_dir, ManifestSource::User)
            .expect("load cyclic ext");
        let badge = mgr
            .render_bar("kylver.cyclic", &MonitorCtx::default())
            .expect("isolated error badge");
        assert!(matches!(
            badge,
            ViewNode::BarIconButton {
                slot: BarSlotKind::Status,
                color: Some(ref c),
                ..
            } if c == "urgent"
        ));
        assert!(matches!(
            mgr.extension_status("kylver.cyclic"),
            Some(ExtensionStatus::Error { .. })
        ));
    }

    #[test]
    fn capability_gating_denies_config_write_and_sensitive_host_apis() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("no_caps");
        write_ext(
            &ext_dir,
            r#"
id = "kylver.no-caps"
name = "No Caps"
version = "0.1.0"
kinds = ["bar"]
capabilities = []
"#,
            r#"
local M = {}
function M.on_action(_state, action_id)
    if action_id == "config_update" then
        shell.config.update_self({ foo = "bar" })
    elseif action_id == "http_get" then
        shell.http.get("https://example.com")
    elseif action_id == "process_run" then
        shell.process.run("echo", { "hi" })
    elseif action_id == "timer_after" then
        shell.timer.after_ms(50, "t")
    elseif action_id == "clipboard_copy" then
        shell.clipboard.copy("secret")
    elseif action_id == "notifications_status" then
        shell.notifications.status()
    elseif action_id == "ui_toggle" then
        shell.ui.toggle_panel("kylver.no-caps")
    end
end
return M
"#,
        );

        let mut mgr = ExtensionManager::new(Arc::new(MockHostBridge::default()));
        mgr.load_extension_dir(&ext_dir, ManifestSource::User)
            .expect("load no_caps");

        for (action_id, expected_cap) in [
            ("config_update", "config"),
            ("http_get", "http"),
            ("process_run", "process"),
            ("timer_after", "timer"),
            ("clipboard_copy", "clipboard"),
            ("notifications_status", "notifications"),
            ("ui_toggle", "ui"),
        ] {
            let err = mgr
                .dispatch_action("kylver.no-caps", action_id, serde_json::Value::Null)
                .expect_err("undeclared capability must be denied");
            let msg = err.to_string();
            assert!(
                msg.contains("capability denied") && msg.contains(expected_cap),
                "action `{action_id}` expected capability `{expected_cap}` denial, got: {msg}"
            );
            mgr.reload_extension("kylver.no-caps")
                .expect("reload to reset Active status");
        }
    }

    #[test]
    fn require_rejects_absolute_paths_and_symlink_escapes_and_pcall_cannot_bypass_timeout() {
        let tmp = TempDir::new().expect("tempdir");
        let outside_secret = tmp.path().join("outside_secret.luau");
        std::fs::write(&outside_secret, "return 'escaped'").expect("write outside secret");

        let ext_dir = tmp.path().join("escape_ext");
        std::fs::create_dir_all(&ext_dir).expect("mkdir ext_dir");
        std::os::unix::fs::symlink(&outside_secret, ext_dir.join("escape_link.luau"))
            .expect("create escape symlink");

        write_ext(
            &ext_dir,
            r#"
id = "kylver.escape"
name = "Escape"
version = "0.1.0"
kinds = ["bar"]
"#,
            r#"
local M = {}
function M.on_action(_state, action_id)
    if action_id == "abs" then
        return require("/etc/passwd")
    elseif action_id == "symlink" then
        return require("escape_link")
    elseif action_id == "pcall_spin" then
        pcall(function()
            while true do end
        end)
    end
end
return M
"#,
        );

        let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge))
            .with_interrupt_budget(Duration::from_millis(15));
        mgr.load_extension_dir(&ext_dir, ManifestSource::User)
            .expect("load escape_ext");

        let abs_err = mgr
            .dispatch_action("kylver.escape", "abs", serde_json::Value::Null)
            .expect_err("absolute path in require() must be denied");
        assert!(
            abs_err.to_string().contains("denied"),
            "unexpected error for absolute require: {abs_err}"
        );

        mgr.reload_extension("kylver.escape")
            .expect("reload after abs");
        let sym_err = mgr
            .dispatch_action("kylver.escape", "symlink", serde_json::Value::Null)
            .expect_err("symlink escaping extension dir must be denied");
        assert!(
            sym_err.to_string().contains("symlink"),
            "unexpected error for symlink escape: {sym_err}"
        );

        mgr.reload_extension("kylver.escape")
            .expect("reload after symlink");
        let timeout_err = mgr
            .dispatch_action("kylver.escape", "pcall_spin", serde_json::Value::Null)
            .expect_err("pcall must not swallow interrupt timeout");
        assert!(
            matches!(timeout_err, LuauError::InterruptTimeout { .. }),
            "expected InterruptTimeout, got {timeout_err:?}"
        );
    }
}
