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
pub mod keybinds;
pub mod layout;
pub mod layout_config;
pub mod manifest;
pub mod sandbox;
pub mod sync;
pub mod sync_helpers;
pub mod sync_manifest;
pub mod sync_plan;
pub mod view_node;
pub mod watcher;
pub mod workflow;

pub use decoration::{
    DecorationPluginRegistry, LuauDecorationPlugin, MINIMAL_DECORATION_ID, NEON_DECORATION_ID,
};
pub use error::{HostError, HostResult, LuauError};
pub use ext_api::{ExtensionBindings, register_shell_module};
pub use ext_manifest::{
    EnumOption, ExtensionCapability, ExtensionKind, ExtensionManifest, MAX_SCHEMA_DEPTH,
    ManifestSource, ModalChrome, ModalKeyPolicy, ModalPlacement, ModalSpec, SettingFieldKind,
    SettingFieldSchema, resolve_and_validate_settings, validate_settings_schema,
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
pub use keybinds::{
    BUILTIN_KEYBINDS, DEFAULT_RESIZE_STEP_PX, KeybindCategory, KeybindOverrides, KeybindSpec,
    LockscreenKeybindPolicy, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX, builtin_keybind_by_id,
    default_keybinds_path, detect_conflicts, format_key_chord, validate_chord,
};
pub use layout::{
    DEFAULT_DWINDLE_LAYOUT_ID, DEFAULT_FLOATING_LAYOUT_ID, DEFAULT_MASTER_LAYOUT_ID,
    DEFAULT_SCROLL_LAYOUT_ID, LayoutPluginRegistry, LuauLayoutPlugin,
};
pub use layout_config::{WorkspaceLayoutConfig, default_layouts_config_path};
pub use manifest::{Capability, DefaultValue, FocusPolicy, PluginKind, PluginManifest};
pub use sandbox::{DEFAULT_DECORATION_BUDGET, DEFAULT_LAYOUT_BUDGET};
pub use sync::{
    DEFAULT_SYNC_BUDGET, MAX_MANIFEST_BYTES, MAX_SCRIPT_BYTES, MAX_TEMPLATE_BYTES,
    MAX_TEMPLATES_PER_PLUGIN, SYNC_VM_MEMORY_LIMIT_BYTES, SyncPlugin, classify_sync_dir_source,
    discover_sync_plugins, discover_sync_plugins_with_sources,
};
pub use sync_helpers::{
    MAX_TEMPLATE_FILTERS, MAX_TEMPLATE_OUTPUT_BYTES, MAX_TEMPLATE_PATH_SEGMENTS,
    MAX_TEMPLATE_PLACEHOLDERS, register_sync_helpers,
};
pub use sync_manifest::{
    MAX_COMMAND_ARGS, SyncCategory, SyncCommandRule, SyncDbusRule, SyncDefaultMode, SyncDetectSpec,
    SyncManifest, SyncPermissions, SyncSignalKind, SyncSignalRule, is_forbidden_dbus_destination,
    is_forbidden_shell_program, is_forbidden_sync_path, normalize_sync_logical_path,
};
pub use sync_plan::{
    ColorSchemePreference, MAX_APPEND_ARRAYS, MAX_CONTENT_BYTES, MAX_INI_ENTRIES, MAX_JSON_NODES,
    MAX_RELOAD_ACTIONS, MAX_SYNC_OPS, MAX_TOTAL_PLAN_BYTES, ManagedBlockPlacement, ReloadAction,
    SyncAppearanceInput, SyncContextInput, SyncInputSettings, SyncOp, SyncPathsInput, SyncPlan,
    SyncScalar, SyncWallpaperInput, derive_palette_summary,
};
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
    action_allowed_when_locked, action_allowed_when_locked_with_policy, action_is_repeatable,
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
                app_id: String::new(),
                title: String::new(),
                floating: false,
                fullscreen: false,
                floating_rect: None,
                min_width: 0,
                min_height: 0,
                max_width: 0,
                max_height: 0,
            })
            .collect();
        LayoutInput {
            workspace: 1,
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
        let f1 = &f_poses[&WindowId(1)];
        let f2 = &f_poses[&WindowId(2)];
        let f3 = &f_poses[&WindowId(3)];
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
            active_layout: DEFAULT_MASTER_LAYOUT_ID.to_owned(),
            overview_active: false,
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

        let settings_actions = plugin
            .trigger(&KeyChord::parse("Mod+Comma").expect("parse"), &ctx)
            .expect("trigger Mod+Comma")
            .expect("Mod+Comma bound");
        assert_eq!(
            settings_actions,
            vec![kylver_core::Action::OpenSettings { page: None }]
        );

        let prev_ws_actions = plugin
            .trigger(&KeyChord::parse("Mod+Grave").expect("parse"), &ctx)
            .expect("trigger Mod+Grave")
            .expect("Mod+Grave bound");
        assert_eq!(
            prev_ws_actions,
            vec![kylver_core::Action::FocusWorkspacePrevious]
        );
    }

    #[test]
    fn workflow_registry_rebinds_chords_and_resize_step_via_keybind_overrides() {
        use std::collections::BTreeMap;

        let workflows_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let tmp = TempDir::new().expect("tempdir");
        let keybinds_path = tmp.path().join("keybinds.toml");

        let overrides = KeybindOverrides {
            resize_step_px: Some(96),
            bindings: BTreeMap::from([
                ("launcher_toggle".to_owned(), "Mod+D".to_owned()),
                // Invalid chord override is ignored gracefully and keeps default Mod+W.
                ("window_close".to_owned(), "Mod+".to_owned()),
            ]),
            ..KeybindOverrides::default()
        };
        overrides
            .save_atomic(&keybinds_path)
            .expect("save keybinds.toml");

        let mut registry = WorkflowRegistry::discover_with_keybinds_path(
            vec![workflows_root],
            Some(keybinds_path.clone()),
        );
        let ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: Some(WindowId(1)),
            window_count: 2,
            master_ratio: 0.55,
            focused_floating: false,
            active_layout: DEFAULT_MASTER_LAYOUT_ID.to_owned(),
            overview_active: false,
        };

        // Mod+D now toggles the launcher while Mod+Space is no longer bound.
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+D").expect("parse Mod+D"), &ctx),
            Some(vec![kylver_core::Action::ToggleLauncher])
        );
        assert_eq!(
            registry.dispatch_key(
                &KeyChord::parse("Mod+Space").expect("parse Mod+Space"),
                &ctx
            ),
            None
        );

        // Invalid override for window_close fell back cleanly to Mod+W.
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+W").expect("parse Mod+W"), &ctx),
            Some(vec![kylver_core::Action::CloseFocused])
        );

        // resize_step_px override flows into kylver.defaults.resize_step_px.
        assert_eq!(
            registry.dispatch_key(
                &KeyChord::parse("Mod+Right").expect("parse Mod+Right"),
                &ctx
            ),
            Some(vec![kylver_core::Action::ResizeFocused {
                dx: 96.0,
                dy: 0.0,
            }])
        );

        // Updating keybinds.toml on disk and calling rescan_and_reload picks up changes live.
        KeybindOverrides::default()
            .save_atomic(&keybinds_path)
            .expect("reset keybinds.toml");
        registry.rescan_and_reload();
        assert_eq!(
            registry.dispatch_key(
                &KeyChord::parse("Mod+Space").expect("parse Mod+Space"),
                &ctx
            ),
            Some(vec![kylver_core::Action::ToggleLauncher])
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+D").expect("parse Mod+D"), &ctx),
            None
        );
    }

    #[test]
    fn bundled_keybinds_aliases_do_not_clobber_user_rebinds() {
        use std::collections::BTreeMap;

        let workflows_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let master_ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: Some(WindowId(1)),
            window_count: 2,
            master_ratio: 0.55,
            focused_floating: false,
            active_layout: DEFAULT_MASTER_LAYOUT_ID.to_owned(),
            overview_active: false,
        };
        let scroll_ctx = WorkflowContext {
            active_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
            ..master_ctx.clone()
        };

        // 1. Default configuration (no overrides): all hardcoded aliases work as expected.
        let default_registry = WorkflowRegistry::discover(vec![workflows_root.clone()]);
        for chord in ["Mod+Prior", "Mod+Page_Up", "Mod+U"] {
            assert_eq!(
                default_registry.dispatch_key(&KeyChord::parse(chord).expect("parse"), &master_ctx),
                Some(vec![kylver_core::Action::FocusWorkspaceDelta(-1)]),
                "default alias {chord} should focus previous workspace"
            );
        }
        for chord in ["Mod+Next", "Mod+Page_Down", "Mod+I"] {
            assert_eq!(
                default_registry.dispatch_key(&KeyChord::parse(chord).expect("parse"), &master_ctx),
                Some(vec![kylver_core::Action::FocusWorkspaceDelta(1)]),
                "default alias {chord} should focus next workspace"
            );
        }
        assert_eq!(
            default_registry.dispatch_key(&KeyChord::parse("Mod+V").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::ToggleFocusedFloating])
        );
        assert_eq!(
            default_registry.dispatch_key(&KeyChord::parse("Mod+1").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::SwitchWorkspace(1)])
        );

        // 2. Rebinding workspace_up/down away and claiming hardcoded alias chords (including
        // non-canonical casing/modifier spelling) must NEVER be clobbered by keybinds.luau aliases.
        let overrides = KeybindOverrides {
            resize_step_px: None,
            bindings: BTreeMap::from([
                ("workspace_up".to_owned(), "Mod+F1".to_owned()),
                ("workspace_down".to_owned(), "Mod+F2".to_owned()),
                // Normalized alias spelling `super+page_up` matches `Mod+Page_Up`.
                ("launcher_toggle".to_owned(), "super+page_up".to_owned()),
                ("window_close".to_owned(), "Mod+Page_Down".to_owned()),
                ("overview_toggle".to_owned(), "Mod+U".to_owned()),
                ("settings_open".to_owned(), "Mod+I".to_owned()),
                ("terminal_open".to_owned(), "Mod+V".to_owned()),
                ("wallpaper_picker".to_owned(), "Mod+H".to_owned()),
                ("wallpaper_next".to_owned(), "Mod+R".to_owned()),
                ("capture_record_toggle".to_owned(), "Mod+1".to_owned()),
                ("session_quit".to_owned(), "Mod+Ctrl+Page_Up".to_owned()),
            ]),
            ..KeybindOverrides::default()
        };
        let registry =
            WorkflowRegistry::discover_with_overrides(vec![workflows_root.clone()], overrides);

        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+F1").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::FocusWorkspaceDelta(-1)])
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+F2").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::FocusWorkspaceDelta(1)])
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+Prior").expect("parse"), &master_ctx),
            None
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+Next").expect("parse"), &master_ctx),
            None
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+Page_Up").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::ToggleLauncher])
        );
        assert_eq!(
            registry.dispatch_key(
                &KeyChord::parse("Mod+Page_Down").expect("parse"),
                &master_ctx
            ),
            Some(vec![kylver_core::Action::CloseFocused])
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+U").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::ToggleOverview])
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+I").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::OpenSettings { page: None }])
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+V").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::Spawn {
                program: "foot".to_owned(),
                args: Vec::new(),
            }])
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+H").expect("parse"), &scroll_ctx),
            Some(vec![kylver_core::Action::OpenWallpaperPicker])
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+R").expect("parse"), &scroll_ctx),
            Some(vec![kylver_core::Action::NextWallpaper])
        );
        assert_eq!(
            registry.dispatch_key(&KeyChord::parse("Mod+1").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::ToggleScreenRecording])
        );
        assert_eq!(
            registry.dispatch_key(
                &KeyChord::parse("Mod+Ctrl+Page_Up").expect("parse"),
                &scroll_ctx
            ),
            Some(vec![kylver_core::Action::OpenShellModal {
                modal_id: "menu.confirm".to_owned(),
                args_json: Some("{\"action\":\"logout\"}".to_owned()),
            }])
        );

        // 3. Partial rebind: claiming Mod+Page_Up leaves unclaimed aliases (Mod+U, Mod+Page_Down,
        // Mod+I, Mod+2) intact.
        let partial_overrides = KeybindOverrides {
            resize_step_px: None,
            bindings: BTreeMap::from([("launcher_toggle".to_owned(), "Mod+Page_Up".to_owned())]),
            ..KeybindOverrides::default()
        };
        let partial_registry =
            WorkflowRegistry::discover_with_overrides(vec![workflows_root], partial_overrides);
        assert_eq!(
            partial_registry
                .dispatch_key(&KeyChord::parse("Mod+Page_Up").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::ToggleLauncher])
        );
        assert_eq!(
            partial_registry
                .dispatch_key(&KeyChord::parse("Mod+Prior").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::FocusWorkspaceDelta(-1)])
        );
        assert_eq!(
            partial_registry.dispatch_key(&KeyChord::parse("Mod+U").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::FocusWorkspaceDelta(-1)])
        );
        assert_eq!(
            partial_registry.dispatch_key(
                &KeyChord::parse("Mod+Page_Down").expect("parse"),
                &master_ctx
            ),
            Some(vec![kylver_core::Action::FocusWorkspaceDelta(1)])
        );
        assert_eq!(
            partial_registry.dispatch_key(&KeyChord::parse("Mod+2").expect("parse"), &master_ctx),
            Some(vec![kylver_core::Action::SwitchWorkspace(2)])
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
            active_layout: DEFAULT_MASTER_LAYOUT_ID.to_owned(),
            overview_active: false,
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

    #[test]
    fn stateful_layout_hooks_per_workspace_isolation_and_hot_reload_preservation() {
        use std::collections::BTreeMap;

        use kylver_core::{
            Direction, LayoutEvent, LayoutValue, Rect, TabPosition, WorkspaceTarget,
        };

        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("layouts");
        let plugin_dir = root.join("stateful");
        std::fs::create_dir_all(&plugin_dir).expect("mkdir");
        std::fs::write(
            plugin_dir.join("manifest.toml"),
            r#"
id = "test.stateful"
name = "Stateful"
kind = "layout"
entry = "layout.luau"
"#,
        )
        .expect("write manifest");

        let v1_script = r#"
local M = {}

function M.init_workspace(ctx)
    return {
        version = 1,
        workspace = ctx.workspace,
        offset_x = 0,
        tabbed = false,
        events_seen = 0,
    }
end

function M.on_event(state, event, ctx)
    state.events_seen = state.events_seen + 1
    if event.type == "focus_direction" and event.dir == "right" then
        state.offset_x = state.offset_x + 50
        return state, {
            handled = true,
            snap_springs = true,
            drop_preview = { x = 10, y = 20, width = 300, height = 400 },
        }
    end
    return state, { handled = false }
end

function M.on_command(state, command, args, ctx)
    if command == "shift" then
        state.offset_x = state.offset_x + (args.px or 0)
        return state, {
            handled = true,
            switch_workspace = args.switch_ws,
        }
    elseif command == "toggle_tabs" then
        state.tabbed = not state.tabbed
        return state, { handled = true }
    end
    return state, { handled = false }
end

function M.overview_order(state, ctx)
    local ids = {}
    for i = #ctx.windows, 1, -1 do
        table.insert(ids, ctx.windows[i].id)
    end
    return ids
end

function M.compute(ctx, state)
    local out = {}
    for idx, w in ipairs(ctx.windows) do
        local is_hidden = state.tabbed and idx > 1
        local strip = nil
        if state.tabbed and idx == 1 then
            strip = {
                position = "left",
                place_within_column = true,
                tabs = {
                    { id = ctx.windows[1].id, active = true, urgent = false },
                    { id = ctx.windows[#ctx.windows].id, active = false, urgent = true },
                },
            }
        end
        out[w.id] = {
            rect = { x = state.offset_x + (idx - 1) * 400, y = 0, width = 400, height = 600 },
            hidden = is_hidden,
            hover_focusable = idx == 1,
            decorations = if strip then "tab_strip" else "tiling_border",
            tab_strip = strip,
        }
    end
    return out
end

return M
"#;
        std::fs::write(plugin_dir.join("layout.luau"), v1_script).expect("write v1");

        let mut reg = LayoutPluginRegistry::discover(vec![root], Some("test.stateful"));
        assert!(reg.is_plugin_loaded());

        let mut ws1_in = sample_input(2, 0.5);
        ws1_in.workspace = 1;
        ws1_in.layout_id = "test.stateful".to_owned();
        ws1_in.windows[0].app_id = "foot".to_owned();
        ws1_in.windows[0].title = "shell".to_owned();

        let mut ws2_in = sample_input(2, 0.5);
        ws2_in.workspace = 2;
        ws2_in.layout_id = "test.stateful".to_owned();

        // Dispatch on_event on workspace 1 only.
        let fx = reg
            .on_event(
                1,
                &LayoutEvent::FocusDirection {
                    dir: Direction::Right,
                },
                &ws1_in,
            )
            .expect("on_event");
        assert!(fx.handled);
        assert!(fx.snap_springs);
        assert_eq!(fx.drop_preview, Some(Rect::new(10.0, 20.0, 300.0, 400.0)));

        // Dispatch on_command on workspace 1 (shift +75) and workspace 2 (shift +200).
        let mut args1 = BTreeMap::new();
        args1.insert("px".to_owned(), LayoutValue::Int(75));
        args1.insert(
            "switch_ws".to_owned(),
            LayoutValue::String("down".to_owned()),
        );
        let cmd_fx = reg
            .on_command(1, "shift", &args1, &ws1_in)
            .expect("on_command ws1");
        assert!(cmd_fx.handled);
        assert_eq!(cmd_fx.switch_workspace, Some(WorkspaceTarget::Down));

        let _ = reg
            .on_command(1, "toggle_tabs", &BTreeMap::new(), &ws1_in)
            .expect("toggle tabs");

        let mut args2 = BTreeMap::new();
        args2.insert("px".to_owned(), LayoutValue::Int(200));
        let _ = reg
            .on_command(2, "shift", &args2, &ws2_in)
            .expect("on_command ws2");

        // Verify per-workspace isolation + hidden/hover_focusable/tab_strip parsing.
        let poses_ws1 = reg.compute(&ws1_in).expect("compute ws1");
        let p1 = &poses_ws1[&WindowId(1)];
        let p2 = &poses_ws1[&WindowId(2)];
        assert_eq!(p1.rect.x, 125.0); // 50 + 75
        assert!(!p1.hidden);
        assert!(p1.hover_focusable);
        assert!(p2.hidden);
        assert!(!p2.hover_focusable);
        let strip = p1.tab_strip.as_ref().expect("tab strip parsed");
        assert_eq!(strip.position, TabPosition::Left);
        assert!(strip.place_within_column);
        assert_eq!(strip.tabs.len(), 2);
        assert!(strip.tabs[0].active);
        assert!(strip.tabs[1].urgent);

        let poses_ws2 = reg.compute(&ws2_in).expect("compute ws2");
        assert_eq!(poses_ws2[&WindowId(1)].rect.x, 200.0);
        assert!(!poses_ws2[&WindowId(2)].hidden);

        // Verify overview_order hook returns reversed order.
        assert_eq!(
            reg.overview_order(1, &ws1_in),
            Some(vec![WindowId(2), WindowId(1)])
        );

        // LIVE HOT-RELOAD: rewrite script with `migrate_workspace` adding +10 bonus during v1->v2
        // migration, reload registry, and verify BOTH workspaces survive intact!
        let v2_script = format!(
            "{}\n",
            v1_script.replace(
                "function M.init_workspace(ctx)",
                r#"function M.migrate_workspace(saved, ctx)
    saved.version = 2
    saved.offset_x = (saved.offset_x or 0) + 10
    return saved
end

function M.init_workspace(ctx)"#,
            )
        );
        std::fs::write(plugin_dir.join("layout.luau"), v2_script).expect("write v2");
        reg.rescan_and_reload();
        assert!(reg.is_plugin_loaded());

        let reloaded_ws1 = reg.compute(&ws1_in).expect("compute reloaded ws1");
        let reloaded_ws2 = reg.compute(&ws2_in).expect("compute reloaded ws2");
        assert_eq!(reloaded_ws1[&WindowId(1)].rect.x, 135.0); // 125 preserved + 10 migrated
        assert!(reloaded_ws1[&WindowId(2)].hidden); // tabbed flag preserved!
        assert_eq!(reloaded_ws2[&WindowId(1)].rect.x, 210.0); // 200 preserved + 10 migrated

        // Drop workspace 1 state -> resets cleanly to init_workspace (offset_x = 0).
        reg.drop_workspace_state(1);
        let reset_ws1 = reg.compute(&ws1_in).expect("compute reset ws1");
        assert_eq!(reset_ws1[&WindowId(1)].rect.x, 0.0);
        assert!(!reset_ws1[&WindowId(2)].hidden);
    }

    #[test]
    fn floating_layout_disables_hover_focus_and_unifies_z_order_for_pinned_floating_windows() {
        use kylver_core::{Action, CompositorState, Rect, reduce_with_layout};

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut reg =
            LayoutPluginRegistry::discover(vec![layouts_root], Some(DEFAULT_FLOATING_LAYOUT_ID));
        let mut state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce_with_layout(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: reg.ordered_layout_ids(),
                default_layout: DEFAULT_FLOATING_LAYOUT_ID.to_owned(),
            },
            Some(&mut reg),
        );

        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        for id in [w1, w2, w3] {
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
        }

        // Pin w2 as floating with explicit bounds.
        let pinned_rect = Rect::new(320.0, 140.0, 500.0, 360.0);
        let _ = reduce_with_layout(
            &mut state,
            Action::SetFloatingRect {
                id: w2,
                rect: pinned_rect,
            },
            Some(&mut reg),
        );

        // Every window in floating mode (both regular and pinned floating) must disable hover focus.
        for id in [w1, w2, w3] {
            let win = state.window(id).expect("window");
            assert!(
                !win.desired_pose.hover_focusable,
                "floating layout must emit hover_focusable = false for {id:?}"
            );
            assert_eq!(
                win.desired_pose.decorations,
                DecorationStyle::FloatingTitlebar
            );
        }
        assert_eq!(state.window(w2).expect("w2").desired_pose.rect, pinned_rect);

        // Focusing regular w1 must raise w1 strictly above pinned floating w2 and w3.
        let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
        let z1 = state.window(w1).expect("w1").desired_pose.z_index;
        let z2 = state.window(w2).expect("w2").desired_pose.z_index;
        let z3 = state.window(w3).expect("w3").desired_pose.z_index;
        assert!(
            z1 > z2 && z1 > z3,
            "regular focused w1 (z={z1}) must rise above pinned floating w2 (z={z2}) and w3 (z={z3})"
        );

        // Focusing w3 keeps MRU order: w3 > w1 > w2.
        let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w3 }, Some(&mut reg));
        let z1 = state.window(w1).expect("w1").desired_pose.z_index;
        let z2 = state.window(w2).expect("w2").desired_pose.z_index;
        let z3 = state.window(w3).expect("w3").desired_pose.z_index;
        assert!(
            z3 > z1 && z1 > z2,
            "MRU stack expected z3 ({z3}) > z1 ({z1}) > z2 ({z2})"
        );

        // Focusing pinned floating w2 brings it to top: w2 > w3 > w1.
        let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w2 }, Some(&mut reg));
        let z1 = state.window(w1).expect("w1").desired_pose.z_index;
        let z2 = state.window(w2).expect("w2").desired_pose.z_index;
        let z3 = state.window(w3).expect("w3").desired_pose.z_index;
        assert!(z2 > z3 && z3 > z1);

        // Hot-reload must preserve exact MRU z-order and hover_focusable = false.
        reg.rescan_and_reload();
        let _ = reduce_with_layout(&mut state, Action::Relayout, Some(&mut reg));
        assert_eq!(state.window(w1).expect("w1").desired_pose.z_index, z1);
        assert_eq!(state.window(w2).expect("w2").desired_pose.z_index, z2);
        assert_eq!(state.window(w3).expect("w3").desired_pose.z_index, z3);
        for id in [w1, w2, w3] {
            assert!(!state.window(id).expect("win").desired_pose.hover_focusable);
        }
    }

    #[test]
    fn tiling_layouts_own_pinned_floating_z_index_and_hover_focus() {
        use kylver_core::{Action, CompositorState, Rect, reduce_with_layout};

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        for layout_id in [
            DEFAULT_MASTER_LAYOUT_ID,
            DEFAULT_DWINDLE_LAYOUT_ID,
            DEFAULT_SCROLL_LAYOUT_ID,
        ] {
            let mut reg =
                LayoutPluginRegistry::discover(vec![layouts_root.clone()], Some(layout_id));
            let mut state = CompositorState::new(Size::new(1280, 720));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: reg.ordered_layout_ids(),
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );

            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            for id in [w1, w2, w3] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }

            let pinned_rect = Rect::new(260.0, 120.0, 480.0, 320.0);
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFloatingRect {
                    id: w2,
                    rect: pinned_rect,
                },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));

            let p1 = &state.window(w1).expect("w1").desired_pose;
            let p2 = &state.window(w2).expect("w2").desired_pose;
            let p3 = &state.window(w3).expect("w3").desired_pose;

            assert_eq!(
                p2.rect, pinned_rect,
                "{layout_id} must preserve pinned floating_rect"
            );
            assert_eq!(p2.decorations, DecorationStyle::FloatingTitlebar);
            assert!(
                p2.hover_focusable,
                "{layout_id} pinned floating should be hover_focusable"
            );
            assert!(
                p2.z_index > p1.z_index && p2.z_index > p3.z_index,
                "{layout_id} pinned floating w2 (z={}) must sit above tiled w1 (z={}) and w3 (z={})",
                p2.z_index,
                p1.z_index,
                p3.z_index
            );

            // Switching to floating mode must immediately drop the pinned z-index override and
            // disable hover focus for all windows.
            let _ = reduce_with_layout(
                &mut state,
                Action::SetWorkspaceLayout(DEFAULT_FLOATING_LAYOUT_ID.to_owned()),
                Some(&mut reg),
            );
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
            let fp1 = &state.window(w1).expect("w1").desired_pose;
            let fp2 = &state.window(w2).expect("w2").desired_pose;
            assert!(!fp1.hover_focusable && !fp2.hover_focusable);
            assert!(
                fp1.z_index > fp2.z_index,
                "switching {layout_id} -> floating must let focused w1 (z={}) rise above pinned floating w2 (z={})",
                fp1.z_index,
                fp2.z_index
            );
        }
    }

    #[test]
    fn all_bundled_layouts_position_floating_windows_accurately_across_non_origin_scaled_and_inset_outputs()
     {
        use kylver_core::{
            Action, CompositorState, OutputCoreState, OutputId, OutputInsets, Rect,
            reduce_with_layout,
        };

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        for layout_id in [
            DEFAULT_SCROLL_LAYOUT_ID,
            DEFAULT_MASTER_LAYOUT_ID,
            DEFAULT_DWINDLE_LAYOUT_ID,
            DEFAULT_FLOATING_LAYOUT_ID,
        ] {
            let mut reg =
                LayoutPluginRegistry::discover(vec![layouts_root.clone()], Some(layout_id));
            let mut state = CompositorState::new(Size::new(1920, 1080));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: reg.ordered_layout_ids(),
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::SetOutputInsets {
                    output: OutputId(1),
                    insets: OutputInsets::new(32, 0, 48, 0),
                },
                Some(&mut reg),
            );

            let mut out2 = OutputCoreState {
                id: OutputId(2),
                name: "DP-2".to_owned(),
                logical_rect: Rect::new(1920.0, 0.0, 1920.0, 1080.0),
                scale_120: 120,
                transform: 0,
                insets: OutputInsets::default(),
                active_workspace: 2,
                prev_workspace: 2,
                mirror_of: None,
                enabled: true,
            };
            let _ = reduce_with_layout(
                &mut state,
                Action::OutputAdded(out2.clone()),
                Some(&mut reg),
            );

            // Primary output with left inset=48: SetFloatingRect must not shift right by +48.
            let w1 = state.allocate_window_id();
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w1 }, Some(&mut reg));
            let r1 = Rect::new(220.0, 120.0, 440.0, 320.0);
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFloatingRect { id: w1, rect: r1 },
                Some(&mut reg),
            );
            assert_eq!(
                state.window(w1).expect("w1").desired_pose.rect,
                r1,
                "{layout_id} must not shift floating window by output 1 left inset"
            );

            // Secondary output at x=1920: SetFloatingRect must land at (2100, 100), not (4020, 100).
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusOutput { id: OutputId(2) },
                Some(&mut reg),
            );
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w2 }, Some(&mut reg));
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w3 }, Some(&mut reg));

            let r2 = Rect::new(2100.0, 100.0, 400.0, 300.0);
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFloatingRect { id: w2, rect: r2 },
                Some(&mut reg),
            );
            assert_eq!(
                state.window(w2).expect("w2").desired_pose.rect,
                r2,
                "{layout_id} must not double-offset SetFloatingRect on output 2"
            );

            // ToggleFloating on tiled window w3 on output 2 must remain inside output 2.
            let _ = reduce_with_layout(
                &mut state,
                Action::ToggleFloating { id: w3 },
                Some(&mut reg),
            );
            let p3 = state.window(w3).expect("w3").desired_pose.rect;
            assert!(
                p3.x >= 1920.0
                    && p3.x + p3.width <= 3840.0
                    && p3.y >= 0.0
                    && p3.y + p3.height <= 1080.0,
                "{layout_id} ToggleFloating on output 2 must land inside [1920..3840]x[0..1080], got {p3:?}"
            );

            // Scaled odd-offset output (1200x675 at (2300, 1457), scale 1.6x).
            out2.logical_rect = Rect::new(2300.0, 1457.0, 1200.0, 675.0);
            out2.scale_120 = 192;
            let _ = reduce_with_layout(
                &mut state,
                Action::OutputUpdated(out2.clone()),
                Some(&mut reg),
            );
            let odd_rect = Rect::new(2420.0, 1520.0, 420.0, 300.0);
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFloatingRect {
                    id: w2,
                    rect: odd_rect,
                },
                Some(&mut reg),
            );
            assert_eq!(
                state.window(w2).expect("w2").desired_pose.rect,
                odd_rect,
                "{layout_id} must preserve exact global floating_rect on scaled odd-offset output"
            );

            // Shrink output 2 to scale 2 (960x540 at x=1920), then move to x=-960: floating window
            // must clamp and translate cleanly inside output 2 on every layout.
            out2.logical_rect = Rect::new(1920.0, 0.0, 1920.0, 1080.0);
            out2.scale_120 = 120;
            let _ = reduce_with_layout(
                &mut state,
                Action::OutputUpdated(out2.clone()),
                Some(&mut reg),
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFloatingRect {
                    id: w2,
                    rect: Rect::new(3300.0, 600.0, 400.0, 300.0),
                },
                Some(&mut reg),
            );
            out2.logical_rect = Rect::new(1920.0, 0.0, 960.0, 540.0);
            out2.scale_120 = 240;
            let _ = reduce_with_layout(
                &mut state,
                Action::OutputUpdated(out2.clone()),
                Some(&mut reg),
            );
            let p2_shrunk = state.window(w2).expect("w2").desired_pose.rect;
            assert_eq!(
                p2_shrunk,
                Rect::new(2480.0, 240.0, 400.0, 300.0),
                "{layout_id} must clamp floating window inside shrunk output 2"
            );

            out2.logical_rect = Rect::new(-960.0, 0.0, 960.0, 540.0);
            let _ = reduce_with_layout(&mut state, Action::OutputUpdated(out2), Some(&mut reg));
            let p2_moved = state.window(w2).expect("w2").desired_pose.rect;
            assert_eq!(
                p2_moved,
                Rect::new(-400.0, 240.0, 400.0, 300.0),
                "{layout_id} must translate floating window when output 2 moves to x=-960"
            );
        }
    }

    #[test]
    fn workflow_new_generic_actions_context_fields_and_fallback_overview_bind() {
        use std::collections::BTreeMap;

        use kylver_core::{Action, Direction, LayoutValue};

        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("modern_binds");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            r#"
id = "test.modern"
name = "Modern"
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
    kylver.bind("Mod+O", function(_ctx)
        return { kylver.action.toggle_overview() }
    end)
    kylver.bind("Mod+H", function(ctx)
        if ctx.active_layout == "kylver.scroll" and not ctx.overview_active then
            return { kylver.action.focus_direction("left") }
        end
        return { kylver.action.focus_prev() }
    end)
    kylver.bind("Mod+Ctrl+L", function(_ctx)
        return { kylver.action.move_direction("right") }
    end)
    kylver.bind("Mod+Shift+F", function(_ctx)
        return { kylver.action.toggle_fullscreen() }
    end)
    kylver.bind("Mod+Shift+V", function(_ctx)
        return { kylver.action.switch_focus_floating_tiling() }
    end)
    kylver.bind("Mod+PageDown", function(_ctx)
        return { kylver.action.focus_workspace_delta(1) }
    end)
    kylver.bind("Mod+Grave", function(_ctx)
        return { kylver.action.focus_workspace_previous() }
    end)
    kylver.bind("Mod+R", function(_ctx)
        return { kylver.action.layout_command("switch_preset_column_width", { backwards = true, step = "next" }) }
    end)
end
return M
"#,
        )
        .expect("write script");

        let plugin = LuauWorkflowPlugin::load_dir(&dir).expect("load modern workflow");
        let ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: Some(WindowId(1)),
            window_count: 2,
            master_ratio: 0.55,
            focused_floating: false,
            active_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
            overview_active: false,
        };

        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+O").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::ToggleOverview]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+H").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::FocusDirection(Direction::Left)]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+Ctrl+L").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::MoveDirection(Direction::Right)]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+Shift+F").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::ToggleFullscreen]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+Shift+V").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::SwitchFocusBetweenFloatingAndTiling]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+PageDown").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::FocusWorkspaceDelta(1)]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+Grave").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::FocusWorkspacePrevious]
        );

        let mut expected_args = BTreeMap::new();
        expected_args.insert("backwards".to_owned(), LayoutValue::Bool(true));
        expected_args.insert("step".to_owned(), LayoutValue::String("next".to_owned()));
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+R").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::LayoutCommand {
                command: "switch_preset_column_width".to_owned(),
                args: expected_args,
            }]
        );

        // Fallback keybinds (empty registry) map Mod+O to ToggleOverview and Mod+S to StashFocused.
        let empty_reg = WorkflowRegistry::discover(Vec::new());
        assert_eq!(
            empty_reg.dispatch_key(&KeyChord::parse("Mod+O").expect("parse"), &ctx),
            Some(vec![Action::ToggleOverview])
        );
        assert_eq!(
            empty_reg.dispatch_key(&KeyChord::parse("Mod+S").expect("parse"), &ctx),
            Some(vec![Action::StashFocused])
        );
    }

    #[test]
    fn workflow_nil_return_passes_through_while_empty_table_intercepts() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("passthrough_binds");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            r#"
id = "test.passthrough"
name = "Passthrough"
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
    kylver.bind("Mod+T", function(ctx)
        if ctx.active_layout == "kylver.scroll" then
            return { kylver.action.layout_command("toggle_column_tabbed_display") }
        end
        return nil
    end)
    kylver.bind("Mod+X", function(_ctx)
        return {}
    end)
end
return M
"#,
        )
        .expect("write script");

        let registry = WorkflowRegistry::discover(vec![tmp.path().to_path_buf()]);
        let master_ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: Some(WindowId(1)),
            window_count: 1,
            master_ratio: 0.55,
            focused_floating: false,
            active_layout: DEFAULT_MASTER_LAYOUT_ID.to_owned(),
            overview_active: false,
        };
        let scroll_ctx = WorkflowContext {
            active_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
            ..master_ctx.clone()
        };

        let mod_t = KeyChord::parse("Mod+T").expect("parse Mod+T");
        let mod_x = KeyChord::parse("Mod+X").expect("parse Mod+X");

        // Returning `nil` means "not handled" -> pass through to clients (`None`).
        assert_eq!(registry.dispatch_key(&mod_t, &master_ctx), None);
        // Active scroll layout handles `Mod+T`.
        assert!(registry.dispatch_key(&mod_t, &scroll_ctx).is_some());
        // Returning `{}` explicitly intercepts with zero actions (`Some(vec![])`).
        assert_eq!(registry.dispatch_key(&mod_x, &master_ctx), Some(Vec::new()));
    }

    #[test]
    fn bundled_master_and_dwindle_isolate_split_ratio_per_workspace_and_output() {
        use kylver_core::{
            Action, CompositorState, DEFAULT_MASTER_RATIO, OutputCoreState, OutputId, OutputInsets,
            Rect, reduce_with_layout,
        };

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut reg = LayoutPluginRegistry::discover(vec![layouts_root], None);
        let available = reg.ordered_layout_ids();

        for layout_id in [DEFAULT_MASTER_LAYOUT_ID, DEFAULT_DWINDLE_LAYOUT_ID] {
            let mut state = CompositorState::new(Size::new(1920, 1080));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available.clone(),
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );

            // Workspace 1: 3 windows -> default primary width 1037 px.
            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            for id in [w1, w2, w3] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }
            let default_w = state.window(w1).expect("w1").desired_pose.rect.width;
            assert_eq!(default_w, 1037.0, "{layout_id} default width");

            // Grow workspace 1 by +0.10 -> 1226 px.
            let _ = reduce_with_layout(
                &mut state,
                Action::ResizeMaster { delta: 0.05 },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::ResizeMaster { delta: 0.05 },
                Some(&mut reg),
            );
            let ws1_resized_w = state.window(w1).expect("w1").desired_pose.rect.width;
            assert_eq!(ws1_resized_w, 1226.0, "{layout_id} resized ws1 width");

            // Workspace 2: 2 windows -> must stay at default 1037 px.
            let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut reg));
            let w4 = state.allocate_window_id();
            let w5 = state.allocate_window_id();
            for id in [w4, w5] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }
            assert!(
                (state.master_ratio() - DEFAULT_MASTER_RATIO).abs() < 1e-5,
                "{layout_id} ws2 must keep default ratio"
            );
            assert_eq!(
                state.window(w4).expect("w4").desired_pose.rect.width,
                default_w,
                "{layout_id} ws2 width must stay at default"
            );

            // Add a second output displaying workspace 3 -> independent split ratio.
            let out2 = OutputCoreState {
                id: OutputId(2),
                name: "DP-2".to_owned(),
                logical_rect: Rect::new(1920.0, 0.0, 1920.0, 1080.0),
                scale_120: 120,
                transform: 0,
                insets: OutputInsets::default(),
                active_workspace: 3,
                prev_workspace: 3,
                enabled: true,
                mirror_of: None,
            };
            let _ = reduce_with_layout(&mut state, Action::OutputAdded(out2), Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusOutput { id: OutputId(2) },
                Some(&mut reg),
            );
            let w6 = state.allocate_window_id();
            let w7 = state.allocate_window_id();
            for id in [w6, w7] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }
            assert_eq!(
                state.window(w6).expect("w6").desired_pose.rect.width,
                default_w,
                "{layout_id} output 2 ws3 must start at default width"
            );

            // Shrink output 2 (ws 3) via keyboard resize -> output 1 (ws 2) unchanged.
            let _ = reduce_with_layout(
                &mut state,
                Action::ResizeFocused {
                    dx: -150.0,
                    dy: 0.0,
                },
                Some(&mut reg),
            );
            let ws3_shrunk_w = state.window(w6).expect("w6").desired_pose.rect.width;
            assert!(ws3_shrunk_w < default_w - 100.0);
            assert_eq!(
                state.window(w4).expect("w4").desired_pose.rect.width,
                default_w,
                "{layout_id} output 1 ws2 must remain untouched"
            );

            // Switch output 1 back to workspace 1 -> restores 1226 px while output 2 keeps ws3's shrunk width.
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusOutput { id: OutputId(1) },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut reg));
            assert_eq!(
                state.window(w1).expect("w1").desired_pose.rect.width,
                ws1_resized_w,
                "{layout_id} ws1 must preserve its resized width"
            );
            assert_eq!(
                state.window(w6).expect("w6").desired_pose.rect.width,
                ws3_shrunk_w,
                "{layout_id} output 2 ws3 must preserve its shrunk width"
            );
        }
    }

    #[test]
    fn bundled_master_and_dwindle_drag_resize_respects_grabbed_edge() {
        use kylver_core::{Action, CompositorState, ResizeEdges, reduce_with_layout};

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut reg = LayoutPluginRegistry::discover(vec![layouts_root], None);
        let available = reg.ordered_layout_ids();

        let run_drag = |reg: &mut LayoutPluginRegistry,
                        layout_id: &str,
                        window_count: usize,
                        target_idx: usize,
                        edges: Option<ResizeEdges>,
                        pointer_rel: (f32, f32),
                        delta: (f32, f32)|
         -> Vec<kylver_core::Rect> {
            let mut state = CompositorState::new(Size::new(1920, 1080));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available.clone(),
                    default_layout: layout_id.to_owned(),
                },
                Some(reg),
            );
            let mut ids = Vec::with_capacity(window_count);
            for _ in 0..window_count {
                let id = state.allocate_window_id();
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(reg));
                ids.push(id);
            }
            let target = ids[target_idx];
            let rect0 = state.window(target).expect("target").desired_pose.rect;
            let px = rect0.x + rect0.width * pointer_rel.0;
            let py = rect0.y + rect0.height * pointer_rel.1;
            let _ = reduce_with_layout(
                &mut state,
                Action::BeginResize {
                    window: target,
                    pointer: (px, py),
                    edges,
                },
                Some(reg),
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::UpdateGrab {
                    pointer: (px + delta.0, py + delta.1),
                },
                Some(reg),
            );
            let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(reg));
            ids.into_iter()
                .map(|id| state.window(id).expect("window").desired_pose.rect)
                .collect()
        };

        // 2-window horizontal edge tests in BOTH bundled master and bundled dwindle.
        for layout_id in [DEFAULT_MASTER_LAYOUT_ID, DEFAULT_DWINDLE_LAYOUT_ID] {
            // Window 1 (left) + left (outer) edge dragged +100 -> window 1 shrinks 1037 -> 937.
            for edges in [Some(ResizeEdges::LEFT), None] {
                let rects = run_drag(&mut reg, layout_id, 2, 0, edges, (0.05, 0.5), (100.0, 0.0));
                assert!(
                    (rects[0].width - 937.0).abs() <= 1.0,
                    "{layout_id} 2-win w1 left +100 ({edges:?}) expected 937, got {}",
                    rects[0].width
                );
                assert!(
                    (rects[1].width - 949.0).abs() <= 1.0,
                    "{layout_id} 2-win w2 after w1 left +100 ({edges:?}) expected 949, got {}",
                    rects[1].width
                );
            }

            // Window 1 (left) + right (inner) edge dragged +100 -> window 1 grows 1037 -> 1137.
            let rects = run_drag(
                &mut reg,
                layout_id,
                2,
                0,
                Some(ResizeEdges::RIGHT),
                (0.95, 0.5),
                (100.0, 0.0),
            );
            assert!((rects[0].width - 1137.0).abs() <= 1.0);
            assert!((rects[1].width - 749.0).abs() <= 1.0);

            // Window 2 (right) + left (inner) edge dragged +100 -> window 2 shrinks 849 -> 749.
            let rects = run_drag(
                &mut reg,
                layout_id,
                2,
                1,
                Some(ResizeEdges::LEFT),
                (0.05, 0.5),
                (100.0, 0.0),
            );
            assert!((rects[0].width - 1137.0).abs() <= 1.0);
            assert!((rects[1].width - 749.0).abs() <= 1.0);

            // Window 2 (right) + right (outer) edge dragged +100 -> window 2 grows 849 -> 949.
            for edges in [Some(ResizeEdges::RIGHT), None] {
                let rects = run_drag(&mut reg, layout_id, 2, 1, edges, (0.95, 0.5), (100.0, 0.0));
                assert!(
                    (rects[1].width - 949.0).abs() <= 1.0,
                    "{layout_id} 2-win w2 right +100 ({edges:?}) expected 949, got {}",
                    rects[1].width
                );
                assert!(
                    (rects[0].width - 937.0).abs() <= 1.0,
                    "{layout_id} 2-win w1 after w2 right +100 ({edges:?}) expected 937, got {}",
                    rects[0].width
                );
            }

            // 3-window horizontal edge tests (w1 left, w2 top-right, w3 bottom-right).
            let rects = run_drag(
                &mut reg,
                layout_id,
                3,
                0,
                Some(ResizeEdges::LEFT),
                (0.05, 0.5),
                (100.0, 0.0),
            );
            assert!((rects[0].width - 937.0).abs() <= 1.0);
            assert!((rects[1].width - 949.0).abs() <= 1.0);
            assert!((rects[2].width - 949.0).abs() <= 1.0);

            let rects = run_drag(
                &mut reg,
                layout_id,
                3,
                2,
                Some(ResizeEdges::LEFT),
                (0.05, 0.5),
                (100.0, 0.0),
            );
            assert!((rects[0].width - 1137.0).abs() <= 1.0);
            assert!((rects[1].width - 749.0).abs() <= 1.0);
            assert!((rects[2].width - 749.0).abs() <= 1.0);

            let rects = run_drag(
                &mut reg,
                layout_id,
                3,
                2,
                Some(ResizeEdges::RIGHT),
                (0.95, 0.5),
                (100.0, 0.0),
            );
            assert!((rects[0].width - 937.0).abs() <= 1.0);
            assert!((rects[1].width - 949.0).abs() <= 1.0);
            assert!((rects[2].width - 949.0).abs() <= 1.0);
        }

        // Live layout-shift preview in BOTH bundled `kylver.master` and `kylver.dwindle`:
        // dragging w2 onto w1 previews the swap live with zero mid-drag ConfigureWindow,
        // suppressed drop_preview, frozen hit-test stability, and clean CancelGrab revert.
        for layout_id in [DEFAULT_MASTER_LAYOUT_ID, DEFAULT_DWINDLE_LAYOUT_ID] {
            let mut state = CompositorState::new(Size::new(1920, 1080));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetWorkspaceLayout(layout_id.to_owned()),
                Some(&mut reg),
            );
            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w1 }, Some(&mut reg));
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w2 }, Some(&mut reg));
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w3 }, Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::ResizeMaster { delta: 0.10 },
                Some(&mut reg),
            );

            let r1_orig = state.window(w1).expect("w1").desired_pose.rect;
            let r2_orig = state.window(w2).expect("w2").desired_pose.rect;
            let r3_orig = state.window(w3).expect("w3").desired_pose.rect;

            let begin_fx = reduce_with_layout(
                &mut state,
                Action::BeginMove {
                    window: w2,
                    pointer: (r2_orig.x + 60.0, r2_orig.y + 60.0),
                },
                Some(&mut reg),
            );
            assert!(
                !begin_fx
                    .iter()
                    .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
                "{layout_id}: BeginMove must emit zero ConfigureWindow"
            );

            // Hover near right edge of w1's wide primary slot -> w1 shifts into w2's slot live!
            let target_pt = (r1_orig.x + r1_orig.width - 25.0, r1_orig.y + 120.0);
            let update_fx = reduce_with_layout(
                &mut state,
                Action::UpdateGrab { pointer: target_pt },
                Some(&mut reg),
            );
            assert!(
                !update_fx
                    .iter()
                    .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
                "{layout_id}: UpdateGrab must emit zero ConfigureWindow"
            );
            assert_eq!(state.drop_preview(), None);
            assert_eq!(state.active_drop_target(), Some(w1));
            assert_eq!(
                state.window(w1).expect("w1").desired_pose.rect,
                r2_orig,
                "{layout_id}: w1 must shift into w2's slot during live preview"
            );
            assert_eq!(state.window(w3).expect("w3").desired_pose.rect, r3_orig);

            // 1px nudge inside w1's frozen pre-drag slot must not oscillate.
            let _ = reduce_with_layout(
                &mut state,
                Action::UpdateGrab {
                    pointer: (target_pt.0 - 1.0, target_pt.1),
                },
                Some(&mut reg),
            );
            assert_eq!(state.active_drop_target(), Some(w1));
            assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r2_orig);

            // CancelGrab restores exact pre-drag rects and order.
            let _ = reduce_with_layout(&mut state, Action::CancelGrab, Some(&mut reg));
            assert_eq!(state.window_order(), &[w1, w2, w3]);
            assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r1_orig);
            assert_eq!(state.window(w2).expect("w2").desired_pose.rect, r2_orig);
            assert_eq!(state.window(w3).expect("w3").desired_pose.rect, r3_orig);
        }

        // 3-window vertical stack edge tests in bundled `kylver.master`:
        // Top stack window's outer top screen edge dragged down (+100) must shrink it (523 -> 423).
        for edges in [Some(ResizeEdges::TOP), None] {
            let rects = run_drag(
                &mut reg,
                DEFAULT_MASTER_LAYOUT_ID,
                3,
                1,
                edges,
                (0.5, 0.05),
                (0.0, 100.0),
            );
            assert!(
                (rects[1].height - 423.0).abs() <= 1.0,
                "master w2 top outer +100 ({edges:?}) expected 423, got {}",
                rects[1].height
            );
            assert!(
                (rects[2].height - 623.0).abs() <= 1.0,
                "master w3 after w2 top outer +100 ({edges:?}) expected 623, got {}",
                rects[2].height
            );
        }

        // Top stack window's inner bottom edge dragged down (+100) grows it (523 -> 623).
        let rects = run_drag(
            &mut reg,
            DEFAULT_MASTER_LAYOUT_ID,
            3,
            1,
            Some(ResizeEdges::BOTTOM),
            (0.5, 0.95),
            (0.0, 100.0),
        );
        assert!((rects[1].height - 623.0).abs() <= 1.0);
        assert!((rects[2].height - 423.0).abs() <= 1.0);

        // Bottom stack window's inner top edge dragged up (-100) grows it (523 -> 623).
        let rects = run_drag(
            &mut reg,
            DEFAULT_MASTER_LAYOUT_ID,
            3,
            2,
            Some(ResizeEdges::TOP),
            (0.5, 0.05),
            (0.0, -100.0),
        );
        assert!((rects[1].height - 423.0).abs() <= 1.0);
        assert!((rects[2].height - 623.0).abs() <= 1.0);

        // Bottom stack window's outer bottom screen edge dragged down (+100) grows it (523 -> 623).
        for edges in [Some(ResizeEdges::BOTTOM), None] {
            let rects = run_drag(
                &mut reg,
                DEFAULT_MASTER_LAYOUT_ID,
                3,
                2,
                edges,
                (0.5, 0.95),
                (0.0, 100.0),
            );
            assert!(
                (rects[2].height - 623.0).abs() <= 1.0,
                "master w3 bottom outer +100 ({edges:?}) expected 623, got {}",
                rects[2].height
            );
            assert!(
                (rects[1].height - 423.0).abs() <= 1.0,
                "master w2 after w3 bottom outer +100 ({edges:?}) expected 423, got {}",
                rects[1].height
            );
        }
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

    #[test]
    fn host_bridge_panic_is_caught_across_luau_ffi_boundary() {
        struct PanickingBridge;
        impl HostBridge for PanickingBridge {
            fn pipewire_call(
                &self,
                _ext_id: &str,
                _method: &str,
                _params: serde_json::Value,
            ) -> HostResult<serde_json::Value> {
                panic!("simulated pipewire host panic");
            }
        }

        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("panic_probe");
        write_ext(
            &ext_dir,
            r#"
id = "kylver.panic-probe"
name = "Panic Probe"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["pipewire"]
"#,
            r#"
local M = {}
function M.init()
    return { last_err = "" }
end
function M.on_action(state, action_id)
    if action_id == "boom" then
        local ok, err = pcall(shell.pipewire.set_volume, 42, 0.5)
        state.last_err = if ok then "unexpected-ok" else tostring(err)
    end
end
function M.render_bar(state)
    return ui.text(state.last_err)
end
return M
"#,
        );

        let mut mgr = ExtensionManager::new(Arc::new(PanickingBridge));
        mgr.load_extension_dir(&ext_dir, ManifestSource::User)
            .expect("load panic_probe");
        mgr.dispatch_action("kylver.panic-probe", "boom", serde_json::Value::Null)
            .expect("panic inside HostBridge must be converted to a Luau error");

        let node = mgr
            .render_bar("kylver.panic-probe", &MonitorCtx::default())
            .expect("render_bar after caught host panic");
        match node {
            ViewNode::Text { text, .. } => {
                assert!(
                    text.contains("simulated pipewire host panic"),
                    "expected panic message in Luau pcall error, got `{text}`"
                );
            }
            other => panic!("expected ViewNode::Text, got {other:?}"),
        }
    }

    #[test]
    fn manifest_parses_polkit_and_portal_capabilities_and_aliases() {
        let lower = ExtensionManifest::from_toml_str(
            r#"
id = "kylver.security-test"
name = "Security Test"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["polkit", "portal"]
"#,
            Path::new("manifest.toml"),
        )
        .expect("parse lowercase polkit/portal capabilities");
        assert!(lower.has_capability(ExtensionCapability::Polkit));
        assert!(lower.has_capability(ExtensionCapability::Portal));
        assert_eq!(ExtensionCapability::Polkit.as_str(), "polkit");
        assert_eq!(ExtensionCapability::Portal.as_str(), "portal");
        assert_eq!(ExtensionCapability::Polkit.to_string(), "polkit");
        assert_eq!(ExtensionCapability::Portal.to_string(), "portal");
        assert_eq!(
            ServiceDomain::Polkit.required_capability(),
            ExtensionCapability::Polkit
        );
        assert_eq!(
            ServiceDomain::Portal.required_capability(),
            ExtensionCapability::Portal
        );
        assert_eq!(ServiceDomain::Polkit.as_str(), "polkit");
        assert_eq!(ServiceDomain::Portal.as_str(), "portal");

        let pascal = ExtensionManifest::from_toml_str(
            r#"
id = "kylver.security-alias-test"
name = "Security Alias Test"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["Polkit", "Portal"]
"#,
            Path::new("manifest.toml"),
        )
        .expect("parse PascalCase Polkit/Portal capability aliases");
        assert!(pascal.has_capability(ExtensionCapability::Polkit));
        assert!(pascal.has_capability(ExtensionCapability::Portal));

        let polkit_json =
            serde_json::to_string(&ExtensionCapability::Polkit).expect("serialize Polkit");
        let portal_json =
            serde_json::to_string(&ExtensionCapability::Portal).expect("serialize Portal");
        assert_eq!(polkit_json, "\"polkit\"");
        assert_eq!(portal_json, "\"portal\"");
    }

    #[test]
    fn polkit_and_portal_capabilities_and_topics_are_denied_when_omitted() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("no_polkit_portal");
        write_ext(
            &ext_dir,
            r#"
id = "kylver.no-polkit-portal"
name = "No Polkit Or Portal"
version = "0.1.0"
kinds = ["bar"]
capabilities = []
"#,
            r#"
local M = {}
function M.init()
    shell.on("*")
    return {}
end
function M.on_action(_state, action_id)
    if action_id == "polkit_snapshot" then
        shell.polkit.snapshot()
    elseif action_id == "polkit_state" then
        shell.polkit.state()
    elseif action_id == "polkit_status" then
        shell.polkit.status()
    elseif action_id == "polkit_active" then
        shell.polkit.active()
    elseif action_id == "polkit_queue" then
        shell.polkit.queue()
    elseif action_id == "polkit_respond" then
        shell.polkit.respond("cookie-1", "alice", "pw")
    elseif action_id == "polkit_submit" then
        shell.polkit.submit("cookie-1", "alice", "pw")
    elseif action_id == "polkit_cancel" then
        shell.polkit.cancel("cookie-1")
    elseif action_id == "polkit_select_identity" then
        shell.polkit.select_identity("cookie-1", "alice")
    elseif action_id == "polkit_unlock_drive" then
        shell.polkit.unlock_drive("/dev/nvme0n1p3", "Vault")
    elseif action_id == "polkit_on_change" then
        shell.polkit.on_change(function() end)
    elseif action_id == "polkit_topic" then
        shell.on("polkit.changed", function() end)
    elseif action_id == "polkit_topic_bare" then
        shell.on("polkit", function() end)
    elseif action_id == "portal_snapshot" then
        shell.portal.snapshot()
    elseif action_id == "portal_active" then
        shell.portal.active()
    elseif action_id == "portal_confirm" then
        shell.portal.confirm("req-1", { "mon-1" }, false)
    elseif action_id == "portal_cancel" then
        shell.portal.cancel("req-1")
    elseif action_id == "portal_on_change" then
        shell.portal.on_change(function() end)
    elseif action_id == "portal_topic" then
        shell.on("portal.changed", function() end)
    elseif action_id == "portal_topic_bare" then
        shell.on("portal", function() end)
    end
end
return M
"#,
        );

        let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
        mgr.load_extension_dir(&ext_dir, ManifestSource::User)
            .expect("load no_polkit_portal");

        // Even with a wildcard subscription, polkit.changed and portal.changed must not be
        // delivered without the matching capability.
        assert!(
            mgr.deliver_event("polkit.changed", serde_json::json!({ "registered": true }))
                .is_empty(),
            "polkit.changed must be gated on delivery when capability is missing"
        );
        assert!(
            mgr.deliver_event("portal.changed", serde_json::json!({ "queue_len": 1 }))
                .is_empty(),
            "portal.changed must be gated on delivery when capability is missing"
        );

        for (action_id, expected_cap) in [
            ("polkit_snapshot", "polkit"),
            ("polkit_state", "polkit"),
            ("polkit_status", "polkit"),
            ("polkit_active", "polkit"),
            ("polkit_queue", "polkit"),
            ("polkit_respond", "polkit"),
            ("polkit_submit", "polkit"),
            ("polkit_cancel", "polkit"),
            ("polkit_select_identity", "polkit"),
            ("polkit_unlock_drive", "polkit"),
            ("polkit_on_change", "polkit"),
            ("polkit_topic", "polkit"),
            ("polkit_topic_bare", "polkit"),
            ("portal_snapshot", "portal"),
            ("portal_active", "portal"),
            ("portal_confirm", "portal"),
            ("portal_cancel", "portal"),
            ("portal_on_change", "portal"),
            ("portal_topic", "portal"),
            ("portal_topic_bare", "portal"),
        ] {
            let err = mgr
                .dispatch_action(
                    "kylver.no-polkit-portal",
                    action_id,
                    serde_json::Value::Null,
                )
                .expect_err("undeclared polkit/portal capability must be denied");
            let msg = err.to_string();
            assert!(
                msg.contains("capability denied") && msg.contains(expected_cap),
                "action `{action_id}` expected capability `{expected_cap}` denial, got: {msg}"
            );
            mgr.reload_extension("kylver.no-polkit-portal")
                .expect("reload to reset Active status");
        }
    }

    #[test]
    fn polkit_and_portal_methods_and_topics_dispatch_through_host_bridge() {
        #[derive(Default)]
        struct RecordingSecurityBridge {
            service_calls: Mutex<Vec<(String, ServiceDomain, String, serde_json::Value)>>,
        }

        impl HostBridge for RecordingSecurityBridge {
            fn service_call(
                &self,
                ext_id: &str,
                domain: ServiceDomain,
                method: &str,
                params: serde_json::Value,
            ) -> HostResult<serde_json::Value> {
                self.service_calls
                    .lock()
                    .expect("lock service_calls")
                    .push((ext_id.to_owned(), domain, method.to_owned(), params));
                match (domain, method) {
                    (ServiceDomain::Polkit, "snapshot" | "state" | "status") => {
                        Ok(serde_json::json!({
                            "registered": true,
                            "active": null,
                            "queue": [],
                        }))
                    }
                    (ServiceDomain::Polkit, "active") => Ok(serde_json::json!({
                        "cookie": "c-1",
                        "action_id": "org.freedesktop.policykit.exec",
                    })),
                    (ServiceDomain::Polkit, "queue") => Ok(serde_json::json!([])),
                    (ServiceDomain::Polkit, "respond" | "submit") => Ok(serde_json::json!({
                        "ok": true,
                        "outcome": "succeeded",
                    })),
                    (ServiceDomain::Polkit, "cancel" | "select_identity") => {
                        Ok(serde_json::json!(true))
                    }
                    (ServiceDomain::Polkit, "unlock_drive") => {
                        Ok(serde_json::json!("drive-unlock:/dev/nvme0n1p3"))
                    }
                    (ServiceDomain::Portal, "snapshot") => Ok(serde_json::json!({
                        "active": null,
                        "queue_len": 0,
                    })),
                    (ServiceDomain::Portal, "active") => Ok(serde_json::json!({
                        "request_id": "req-42",
                        "app_id": "com.obsproject.Studio",
                    })),
                    (ServiceDomain::Portal, "confirm" | "cancel") => Ok(serde_json::json!(true)),
                    _ => Ok(serde_json::json!({ "ok": true })),
                }
            }
        }

        let host = Arc::new(RecordingSecurityBridge::default());
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("polkit_portal_dispatch");
        write_ext(
            &ext_dir,
            r#"
id = "kylver.security-dispatch"
name = "Security Dispatch"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["polkit", "portal"]
"#,
            r#"
local M = {}

function M.init()
    local state = { polkit_events = 0, portal_events = 0, results = {} }
    shell.polkit.on_change(function(payload, _topic, st)
        st.polkit_events = st.polkit_events + 1
        st.last_polkit = payload
    end)
    shell.portal.on_change(function(payload, _topic, st)
        st.portal_events = st.portal_events + 1
        st.last_portal = payload
    end)
    return state
end

function M.on_action(state, action_id)
    if action_id == "exercise_polkit" then
        local snap = shell.polkit.snapshot()
        local st = shell.polkit.state()
        local status = shell.polkit.status()
        local active = shell.polkit.active()
        local queue = shell.polkit.queue()
        local resp = shell.polkit.respond("c-1", "alice", "pw-1")
        local sub = shell.polkit.submit("c-1", "alice", "pw-2")
        local cancelled = shell.polkit.cancel("c-1")
        local selected = shell.polkit.select_identity("c-1", "root")
        local cookie = shell.polkit.unlock_drive("/dev/nvme0n1p3", "Vault")
        local generic = shell.polkit.call("status")
        assert(snap.registered == true)
        assert(st.registered == true)
        assert(status.registered == true)
        assert(active.cookie == "c-1")
        assert(#queue == 0)
        assert(resp.ok == true and resp.outcome == "succeeded")
        assert(sub.ok == true and sub.outcome == "succeeded")
        assert(cancelled == true)
        assert(selected == true)
        assert(cookie == "drive-unlock:/dev/nvme0n1p3")
        assert(generic.registered == true)
        state.results.polkit = true
    elseif action_id == "exercise_portal" then
        local snap = shell.portal.snapshot()
        local active = shell.portal.active()
        local confirmed = shell.portal.confirm("req-42", { "DP-1" }, true)
        local cancelled = shell.portal.cancel("req-42")
        local generic = shell.portal.call("snapshot")
        assert(snap.queue_len == 0)
        assert(active.request_id == "req-42")
        assert(confirmed == true)
        assert(cancelled == true)
        assert(generic.queue_len == 0)
        state.results.portal = true
    end
end

function M.render_modal(state)
    return ui.text(
        tostring(state.polkit_events)
            .. ":"
            .. tostring(state.portal_events)
            .. ":"
            .. tostring(state.results.polkit == true)
            .. ":"
            .. tostring(state.results.portal == true)
    )
end

return M
"#,
        );

        let mut mgr = ExtensionManager::new(Arc::clone(&host) as Arc<dyn HostBridge>);
        mgr.load_extension_dir(&ext_dir, ManifestSource::User)
            .expect("load polkit_portal_dispatch");

        mgr.dispatch_action(
            "kylver.security-dispatch",
            "exercise_polkit",
            serde_json::Value::Null,
        )
        .expect("exercise all shell.polkit.* methods");
        mgr.dispatch_action(
            "kylver.security-dispatch",
            "exercise_portal",
            serde_json::Value::Null,
        )
        .expect("exercise all shell.portal.* methods");

        // Verify topic delivery for both polkit.changed and portal.changed
        let polkit_notified = mgr.deliver_event(
            "polkit.changed",
            serde_json::json!({ "registered": true, "queue": [] }),
        );
        assert_eq!(polkit_notified, vec!["kylver.security-dispatch".to_owned()]);

        let portal_notified = mgr.deliver_event(
            "portal.changed",
            serde_json::json!({ "active": null, "queue_len": 1 }),
        );
        assert_eq!(portal_notified, vec!["kylver.security-dispatch".to_owned()]);

        let modal = mgr
            .render_modal("kylver.security-dispatch", &ModalCtx::default())
            .expect("render_modal");
        assert!(
            matches!(modal, ViewNode::Text { ref text, .. } if text == "1:1:true:true"),
            "unexpected modal output: {modal:?}"
        );

        // Verify every single call reached HostBridge::service_call via polkit_call / portal_call
        let recorded = host.service_calls.lock().expect("lock service_calls");
        let methods: Vec<(ServiceDomain, &str)> = recorded
            .iter()
            .map(|(ext_id, domain, method, _)| {
                assert_eq!(ext_id, "kylver.security-dispatch");
                (*domain, method.as_str())
            })
            .collect();
        assert_eq!(
            methods,
            vec![
                (ServiceDomain::Polkit, "snapshot"),
                (ServiceDomain::Polkit, "state"),
                (ServiceDomain::Polkit, "status"),
                (ServiceDomain::Polkit, "active"),
                (ServiceDomain::Polkit, "queue"),
                (ServiceDomain::Polkit, "respond"),
                (ServiceDomain::Polkit, "submit"),
                (ServiceDomain::Polkit, "cancel"),
                (ServiceDomain::Polkit, "select_identity"),
                (ServiceDomain::Polkit, "unlock_drive"),
                (ServiceDomain::Polkit, "status"),
                (ServiceDomain::Portal, "snapshot"),
                (ServiceDomain::Portal, "active"),
                (ServiceDomain::Portal, "confirm"),
                (ServiceDomain::Portal, "cancel"),
                (ServiceDomain::Portal, "snapshot"),
            ]
        );
        // Spot-check forwarded parameter payloads
        assert_eq!(
            recorded[5].3,
            serde_json::json!(["c-1", "alice", "pw-1"]),
            "respond params"
        );
        assert_eq!(
            recorded[6].3,
            serde_json::json!(["c-1", "alice", "pw-2"]),
            "submit params"
        );
        assert_eq!(
            recorded[9].3,
            serde_json::json!(["/dev/nvme0n1p3", "Vault"]),
            "unlock_drive params"
        );
        assert_eq!(
            recorded[13].3,
            serde_json::json!(["req-42", ["DP-1"], true]),
            "portal confirm params"
        );
        assert_eq!(
            recorded[14].3,
            serde_json::json!("req-42"),
            "portal cancel params"
        );
    }

    #[test]
    fn lock_capability_parses_in_manifest_and_gates_shell_lock_api() {
        let manifest_lower = ExtensionManifest::from_toml_str(
            r#"
id = "kylver.lock-status"
name = "Lock Status"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["lock"]
"#,
            Path::new("manifest.toml"),
        )
        .expect("lowercase lock capability parses");
        assert!(manifest_lower.has_capability(ExtensionCapability::Lock));
        assert_eq!(ExtensionCapability::Lock.as_str(), "lock");
        assert_eq!(ExtensionCapability::Lock.to_string(), "lock");
        assert_eq!(
            ServiceDomain::Lock.required_capability(),
            ExtensionCapability::Lock
        );
        assert_eq!(ServiceDomain::Lock.as_str(), "lock");

        let manifest_pascal = ExtensionManifest::from_toml_str(
            r#"
id = "kylver.lock-pascal"
name = "Lock Pascal"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["Lock"]
"#,
            Path::new("manifest.toml"),
        )
        .expect("PascalCase Lock capability parses");
        assert!(manifest_pascal.has_capability(ExtensionCapability::Lock));
        assert_eq!(
            serde_json::to_string(&ExtensionCapability::Lock).expect("serialize Lock"),
            "\"lock\""
        );

        // Extension WITHOUT `lock` capability must be denied on all shell.lock.* methods and
        // `shell.on("lock.changed")`!
        let tmp = TempDir::new().expect("tempdir");
        let denied_dir = tmp.path().join("denied-lock");
        std::fs::create_dir_all(&denied_dir).expect("mkdir denied");
        std::fs::write(
            denied_dir.join("manifest.toml"),
            r#"
id = "kylver.lock-denied"
name = "Lock Denied"
version = "0.1.0"
kinds = ["service"]
capabilities = []
"#,
        )
        .expect("write manifest");
        std::fs::write(
            denied_dir.join("init.luau"),
            r#"
local M = {}

function M.init()
    shell.on("*", function() end)
    return {}
end

function M.on_action(_state, action_id)
    if action_id == "status" then
        return shell.lock.status()
    elseif action_id == "is_locked" then
        return shell.lock.is_locked()
    elseif action_id == "lock" then
        return shell.lock.lock()
    elseif action_id == "on_change" then
        shell.lock.on_change(function() end)
    elseif action_id == "on_topic" then
        shell.on("lock.changed", function() end)
    elseif action_id == "on_topic_bare" then
        shell.on("lock", function() end)
    end
end

return M
"#,
        )
        .expect("write script");

        let mut mgr_denied = ExtensionManager::new(std::sync::Arc::new(NoopHostBridge));
        mgr_denied
            .load_extension_dir(&denied_dir, ManifestSource::User)
            .expect("load denied ext");
        assert!(
            mgr_denied
                .deliver_event("lock.changed", serde_json::json!({ "locked": true }))
                .is_empty(),
            "lock.changed must not be delivered even over wildcard without lock capability"
        );
        for action in [
            "status",
            "is_locked",
            "lock",
            "on_change",
            "on_topic",
            "on_topic_bare",
        ] {
            let err = mgr_denied
                .dispatch_action("kylver.lock-denied", action, serde_json::Value::Null)
                .expect_err("missing lock capability must fail");
            let msg = err.to_string();
            assert!(
                msg.contains("capability denied") && msg.contains("'lock'"),
                "expected lock capability denial for {action}, got: {msg}"
            );
            mgr_denied
                .reload_extension("kylver.lock-denied")
                .expect("reload to reset Active status");
        }

        // Extension WITH `lock` capability dispatches status, is_locked, lock, on_change and
        // never exposes any PAM or password methods.
        struct LockMockHost {
            calls: std::sync::Mutex<Vec<(String, ServiceDomain, String)>>,
        }
        impl HostBridge for LockMockHost {
            fn service_call(
                &self,
                ext_id: &str,
                domain: ServiceDomain,
                method: &str,
                _params: serde_json::Value,
            ) -> HostResult<serde_json::Value> {
                self.calls.lock().expect("lock calls").push((
                    ext_id.to_owned(),
                    domain,
                    method.to_owned(),
                ));
                match (domain, method) {
                    (ServiceDomain::Lock, "status") => Ok(serde_json::json!({
                        "locked": false,
                        "dpms_on": true,
                        "phase": "unlocked",
                    })),
                    (ServiceDomain::Lock, "is_locked") => Ok(serde_json::json!(false)),
                    (ServiceDomain::Lock, "lock") => Ok(serde_json::json!(true)),
                    _ => Err(HostError::Unsupported(format!(
                        "{}.{}",
                        domain.as_str(),
                        method
                    ))),
                }
            }
        }

        let allowed_dir = tmp.path().join("allowed-lock");
        std::fs::create_dir_all(&allowed_dir).expect("mkdir allowed");
        std::fs::write(
            allowed_dir.join("manifest.toml"),
            r#"
id = "kylver.lock-allowed"
name = "Lock Allowed"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["lock"]
"#,
        )
        .expect("write manifest");
        std::fs::write(
            allowed_dir.join("init.luau"),
            r#"
local M = {}

function M.init()
    local state = { changes = 0 }
    shell.lock.on_change(function(_payload, _topic, st)
        st.changes = st.changes + 1
    end)
    return state
end

function M.on_action(_state, action_id)
    if action_id == "exercise" then
        assert(shell.lock.authenticate == nil, "PAM/password API must never be exposed")
        assert(shell.lock.unlock == nil, "unlock API must never be exposed")
        local st = shell.lock.status()
        assert(st.locked == false and st.phase == "unlocked")
        assert(shell.lock.is_locked() == false)
        assert(shell.lock.lock() == true)
    end
end

function M.render_bar(state, _ctx)
    return ui.text(tostring(state.changes))
end

return M
"#,
        )
        .expect("write script");

        let host = std::sync::Arc::new(LockMockHost {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let mut mgr_ok = ExtensionManager::new(host.clone());
        mgr_ok
            .load_extension_dir(&allowed_dir, ManifestSource::Bundled)
            .expect("load allowed ext");
        mgr_ok
            .dispatch_action("kylver.lock-allowed", "exercise", serde_json::Value::Null)
            .expect("exercise shell.lock.*");

        let notified = mgr_ok.deliver_event(
            "lock.changed",
            serde_json::json!({ "locked": true, "secure": true }),
        );
        assert_eq!(notified, vec!["kylver.lock-allowed".to_owned()]);

        let bar = mgr_ok
            .render_bar("kylver.lock-allowed", &MonitorCtx::default())
            .expect("render_bar");
        assert!(
            matches!(bar, ViewNode::Text { ref text, .. } if text == "1"),
            "expected 1 lock.changed delivery, got {bar:?}"
        );

        let calls = host.calls.lock().expect("lock calls");
        let recorded: Vec<(ServiceDomain, &str)> = calls
            .iter()
            .map(|(ext_id, domain, method)| {
                assert_eq!(ext_id, "kylver.lock-allowed");
                (*domain, method.as_str())
            })
            .collect();
        assert_eq!(
            recorded,
            vec![
                (ServiceDomain::Lock, "status"),
                (ServiceDomain::Lock, "is_locked"),
                (ServiceDomain::Lock, "lock"),
            ]
        );
    }

    #[test]
    fn bundled_layouts_fullscreen_focus_cycling_direction_and_new_windows_exit_fullscreen() {
        use kylver_core::{Action, CompositorState, Direction, Effect, Size, reduce_with_layout};

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        for layout_id in [
            DEFAULT_MASTER_LAYOUT_ID,
            DEFAULT_DWINDLE_LAYOUT_ID,
            DEFAULT_SCROLL_LAYOUT_ID,
        ] {
            let mut reg = LayoutPluginRegistry::discover(vec![layouts_root.clone()], None);
            let available = reg.ordered_layout_ids();
            let mut state = CompositorState::new(Size::new(1280, 720));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available,
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );

            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            for id in [w1, w2, w3] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }

            // Issue #79: SetFullscreen{3, true} -> FocusNext twice must exit fullscreen so w1/w2
            // never receive keyboard focus while hidden behind w3.
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFullscreen {
                    id: w3,
                    fullscreen: true,
                },
                Some(&mut reg),
            );
            assert!(state.window(w3).expect("w3").fullscreen, "{layout_id}");
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");

            let next1_fx = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w1), "{layout_id}");
            assert!(
                !state.window(w3).expect("w3").fullscreen,
                "{layout_id}: FocusNext must exit fullscreen on w3"
            );
            assert!(
                next1_fx.iter().any(|e| matches!(
                    e,
                    Effect::ConfigureWindow {
                        id,
                        fullscreen: false,
                        ..
                    } if *id == w3
                )),
                "{layout_id}: FocusNext must emit ConfigureWindow(fullscreen=false) for w3"
            );
            let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
            assert!(!state.has_active_fullscreen(), "{layout_id}");

            // FocusDirection(Left) from fullscreen w3 must exit fullscreen in master, dwindle, and scroll.
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFullscreen {
                    id: w3,
                    fullscreen: true,
                },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_ne!(
                state.focused_window(),
                Some(w3),
                "{layout_id}: FocusDirection(Left) from w3 should move focus"
            );
            assert!(
                !state.window(w3).expect("w3").fullscreen,
                "{layout_id}: FocusDirection must exit fullscreen on w3"
            );

            // WindowAdded{4} during fullscreen must exit fullscreen so w4 is visible both tiled and floating.
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFullscreen {
                    id: w3,
                    fullscreen: true,
                },
                Some(&mut reg),
            );
            let w4 = state.allocate_window_id();
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w4 }, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w4), "{layout_id}");
            assert!(
                !state.window(w3).expect("w3").fullscreen,
                "{layout_id}: WindowAdded must exit fullscreen on w3"
            );

            let _ = reduce_with_layout(
                &mut state,
                Action::ToggleFloating { id: w4 },
                Some(&mut reg),
            );
            assert!(state.window(w4).expect("w4").floating, "{layout_id}");
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w4),
                "{layout_id}: floated w4 must stack on top"
            );
        }
    }

    #[test]
    fn bundled_layouts_two_fullscreen_windows_stacking_follows_focus() {
        use kylver_core::{Action, CompositorState, Direction, Size, reduce_with_layout};

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        for layout_id in [
            DEFAULT_MASTER_LAYOUT_ID,
            DEFAULT_DWINDLE_LAYOUT_ID,
            DEFAULT_SCROLL_LAYOUT_ID,
        ] {
            let mut reg = LayoutPluginRegistry::discover(vec![layouts_root.clone()], None);
            let available = reg.ordered_layout_ids();
            let mut state = CompositorState::new(Size::new(1280, 720));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available,
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );

            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w1 }, Some(&mut reg));
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w2 }, Some(&mut reg));

            // Issue #90: SetFullscreen{1, true}, SetFullscreen{2, true}, FocusWindow{1},
            // FocusNext, FocusDirection(Left) across all three bundled layouts.
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFullscreen {
                    id: w1,
                    fullscreen: true,
                },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::SetFullscreen {
                    id: w2,
                    fullscreen: true,
                },
                Some(&mut reg),
            );
            assert!(state.window(w1).expect("w1").fullscreen, "{layout_id}");
            assert!(state.window(w2).expect("w2").fullscreen, "{layout_id}");
            assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
            assert!(
                state.window(w2).expect("w2").desired_pose.z_index
                    > state.window(w1).expect("w1").desired_pose.z_index,
                "{layout_id}: newly fullscreened w2 must have strictly higher z_index than w1"
            );
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w2),
                "{layout_id}"
            );

            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w1), "{layout_id}");
            assert!(
                state.window(w1).expect("w1").desired_pose.z_index
                    > state.window(w2).expect("w2").desired_pose.z_index,
                "{layout_id}: FocusWindow(w1) must raise w1 strictly above w2"
            );
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w1),
                "{layout_id}: w1 must draw on top after FocusWindow(w1)"
            );

            let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
            assert!(
                state.window(w2).expect("w2").desired_pose.z_index
                    > state.window(w1).expect("w1").desired_pose.z_index,
                "{layout_id}: FocusNext must raise w2 strictly above w1"
            );
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w2),
                "{layout_id}"
            );

            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w1), "{layout_id}");
            assert!(
                state.window(w1).expect("w1").desired_pose.z_index
                    > state.window(w2).expect("w2").desired_pose.z_index,
                "{layout_id}: FocusDirection(Left) must raise w1 strictly above w2"
            );
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w1),
                "{layout_id}"
            );
        }
    }

    #[test]
    fn bundled_layouts_close_restores_mru_focus_and_respects_scroll_override() {
        use kylver_core::{Action, CompositorState, LayoutEngine, Size, reduce_with_layout};

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut reg = LayoutPluginRegistry::discover(vec![layouts_root], None);
        let available = reg.ordered_layout_ids();

        for layout_id in [
            DEFAULT_MASTER_LAYOUT_ID,
            DEFAULT_DWINDLE_LAYOUT_ID,
            DEFAULT_SCROLL_LAYOUT_ID,
        ] {
            let new_state = |reg: &mut LayoutPluginRegistry| {
                reg.drop_workspace_state(1);
                let mut state = CompositorState::new(Size::new(1280, 720));
                let _ = reduce_with_layout(
                    &mut state,
                    Action::SetAvailableLayouts {
                        layouts: available.clone(),
                        default_layout: layout_id.to_owned(),
                    },
                    Some(reg),
                );
                let w1 = state.allocate_window_id();
                let w2 = state.allocate_window_id();
                let w3 = state.allocate_window_id();
                for id in [w1, w2, w3] {
                    let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(reg));
                }
                (state, w1, w2, w3)
            };

            // Case A: FocusWindow(1) -> WindowAdded(4) -> WindowRemoved(4).
            // master/dwindle fall back to MRU (w1); scroll keeps its intentional neighbor override (w2).
            {
                let (mut state, w1, w2, _w3) = new_state(&mut reg);
                let w4 = state.allocate_window_id();
                let _ =
                    reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
                let _ =
                    reduce_with_layout(&mut state, Action::WindowAdded { id: w4 }, Some(&mut reg));
                let _ = reduce_with_layout(
                    &mut state,
                    Action::WindowRemoved { id: w4 },
                    Some(&mut reg),
                );
                let expected = if layout_id == DEFAULT_SCROLL_LAYOUT_ID {
                    w2
                } else {
                    w1
                };
                assert_eq!(
                    state.focused_window(),
                    Some(expected),
                    "{layout_id}: Case A focus after closing w4"
                );
            }

            // Case B: FocusWindow(2) -> FocusWindow(1) -> WindowRemoved(1) => w2 in all 3 layouts.
            {
                let (mut state, w1, w2, _w3) = new_state(&mut reg);
                let _ =
                    reduce_with_layout(&mut state, Action::FocusWindow { id: w2 }, Some(&mut reg));
                let _ =
                    reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
                let _ = reduce_with_layout(
                    &mut state,
                    Action::WindowRemoved { id: w1 },
                    Some(&mut reg),
                );
                assert_eq!(
                    state.focused_window(),
                    Some(w2),
                    "{layout_id}: Case B focus after closing w1"
                );
            }

            // Case C: FocusWindow(1) -> WindowAdded(4) -> ToggleFloating(4) -> WindowRemoved(4) => w1
            // in ALL 3 layouts (including scroll, because floating w4 left the scroll strip).
            {
                let (mut state, w1, _w2, _w3) = new_state(&mut reg);
                let w4 = state.allocate_window_id();
                let _ =
                    reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
                let _ =
                    reduce_with_layout(&mut state, Action::WindowAdded { id: w4 }, Some(&mut reg));
                let _ = reduce_with_layout(
                    &mut state,
                    Action::ToggleFloating { id: w4 },
                    Some(&mut reg),
                );
                let _ = reduce_with_layout(
                    &mut state,
                    Action::WindowRemoved { id: w4 },
                    Some(&mut reg),
                );
                assert_eq!(
                    state.focused_window(),
                    Some(w1),
                    "{layout_id}: Case C focus after closing floated transient dialog w4"
                );
            }

            // Peer fullscreen preservation on close across master, dwindle, AND scroll:
            // closing focused fullscreen w3 keeps peer fullscreen w1 focused and fullscreen.
            {
                let (mut state, w1, _w2, w3) = new_state(&mut reg);
                let _ = reduce_with_layout(
                    &mut state,
                    Action::SetFullscreen {
                        id: w1,
                        fullscreen: true,
                    },
                    Some(&mut reg),
                );
                let _ = reduce_with_layout(
                    &mut state,
                    Action::SetFullscreen {
                        id: w3,
                        fullscreen: true,
                    },
                    Some(&mut reg),
                );
                let _ = reduce_with_layout(
                    &mut state,
                    Action::WindowRemoved { id: w3 },
                    Some(&mut reg),
                );
                assert_eq!(
                    state.focused_window(),
                    Some(w1),
                    "{layout_id}: closing focused fullscreen w3 must focus peer fullscreen w1"
                );
                assert!(
                    state.window(w1).expect("w1").fullscreen,
                    "{layout_id}: peer fullscreen w1 must remain fullscreen"
                );
            }

            // SwitchFocusBetweenFloatingAndTiling still preserves last_floating_focus / last_tiled_focus.
            {
                let (mut state, w1, w2, _w3) = new_state(&mut reg);
                let _ = reduce_with_layout(
                    &mut state,
                    Action::ToggleFloating { id: w2 },
                    Some(&mut reg),
                );
                let _ =
                    reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
                let _ = reduce_with_layout(
                    &mut state,
                    Action::SwitchFocusBetweenFloatingAndTiling,
                    Some(&mut reg),
                );
                assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
                let _ = reduce_with_layout(
                    &mut state,
                    Action::SwitchFocusBetweenFloatingAndTiling,
                    Some(&mut reg),
                );
                assert_eq!(state.focused_window(), Some(w1), "{layout_id}");
            }
        }
    }

    #[test]
    fn bundled_layouts_overview_pull_promotes_primary_while_confirm_focuses_in_place() {
        use kylver_core::{
            Action, CloseOverviewMode, CompositorState, LayoutEngine, Size, reduce_with_layout,
        };

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut reg = LayoutPluginRegistry::discover(vec![layouts_root], None);
        let available = reg.ordered_layout_ids();
        for required in [
            DEFAULT_MASTER_LAYOUT_ID,
            DEFAULT_DWINDLE_LAYOUT_ID,
            DEFAULT_SCROLL_LAYOUT_ID,
            DEFAULT_FLOATING_LAYOUT_ID,
        ] {
            assert!(
                available.iter().any(|id| id == required),
                "expected bundled layout `{required}` to load, got {available:?}"
            );
        }

        // 1. `kylver.master` and `kylver.dwindle`: Confirm focuses in place without rearranging
        //    slot 0, while PullToCurrent promotes the secondary tiled window into slot 0.
        for layout_id in [DEFAULT_MASTER_LAYOUT_ID, DEFAULT_DWINDLE_LAYOUT_ID] {
            reg.drop_workspace_state(1);
            let mut state = CompositorState::new(Size::new(1280, 720));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available.clone(),
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );
            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            for id in [w1, w2, w3] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));

            let primary_rect = state.window(w1).expect("w1").desired_pose.rect;
            let slot1_rect = state.window(w2).expect("w2").desired_pose.rect;
            let secondary_rect = state.window(w3).expect("w3").desired_pose.rect;
            assert!(
                primary_rect.width * primary_rect.height
                    > secondary_rect.width * secondary_rect.height,
                "{layout_id}: primary slot must be strictly larger than 3rd tiled slot"
            );

            // Confirming w3 from overview focuses w3 in place without rearranging slot 0.
            let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut reg));
            let _ =
                reduce_with_layout(&mut state, Action::OverviewSelectWindow(w3), Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::CloseOverview {
                    mode: CloseOverviewMode::Confirm,
                },
                Some(&mut reg),
            );
            assert!(!state.is_overview_active(), "{layout_id}");
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
            assert_eq!(
                state.active_workspace_window_order(),
                vec![w1, w2, w3],
                "{layout_id}: Confirm must preserve tiled order"
            );

            // PullToCurrent on w3 promotes w3 to primary slot (0), shifting w1 -> 1, w2 -> 2.
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
            let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut reg));
            let _ =
                reduce_with_layout(&mut state, Action::OverviewSelectWindow(w3), Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::CloseOverview {
                    mode: CloseOverviewMode::PullToCurrent,
                },
                Some(&mut reg),
            );
            assert!(!state.is_overview_active(), "{layout_id}");
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
            assert_eq!(
                state.active_workspace_window_order(),
                vec![w3, w1, w2],
                "{layout_id}: w3 must be inserted at tiled[0]"
            );
            assert_eq!(
                state.window(w3).expect("w3").desired_pose.rect,
                primary_rect,
                "{layout_id}: w3 must receive the Luau primary slot rect"
            );
            assert_eq!(
                state.window(w1).expect("w1").desired_pose.rect,
                slot1_rect,
                "{layout_id}: former primary w1 must shift to slot 1 rect"
            );
            assert_eq!(
                state.window(w2).expect("w2").desired_pose.rect,
                secondary_rect,
                "{layout_id}: former slot 1 w2 must shift to slot 2 rect"
            );

            // Pulling already-primary w3 is a no-op on slot order and rect.
            let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut reg));
            let _ =
                reduce_with_layout(&mut state, Action::OverviewSelectWindow(w3), Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::CloseOverview {
                    mode: CloseOverviewMode::PullToCurrent,
                },
                Some(&mut reg),
            );
            assert_eq!(
                state.active_workspace_window_order(),
                vec![w3, w1, w2],
                "{layout_id}: already-primary pull must keep order"
            );
            assert_eq!(
                state.window(w3).expect("w3").desired_pose.rect,
                primary_rect,
                "{layout_id}"
            );

            // Cancelling overview after selecting w1 does not promote w1.
            let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut reg));
            let _ =
                reduce_with_layout(&mut state, Action::OverviewSelectWindow(w1), Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                },
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
            assert_eq!(
                state.active_workspace_window_order(),
                vec![w3, w1, w2],
                "{layout_id}: cancel must preserve order"
            );

            // Confirming a floating window leaves tiled primary slot untouched.
            let f1 = state.allocate_window_id();
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: f1 }, Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::ToggleFloating { id: f1 },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w3 }, Some(&mut reg));
            let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut reg));
            let _ =
                reduce_with_layout(&mut state, Action::OverviewSelectWindow(f1), Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::CloseOverview {
                    mode: CloseOverviewMode::Confirm,
                },
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(f1), "{layout_id}");
            assert!(state.window(f1).expect("f1").floating, "{layout_id}");
            assert_eq!(
                state.window(w3).expect("w3").desired_pose.rect,
                primary_rect,
                "{layout_id}: confirming floating window must keep w3 in primary slot"
            );
        }

        // 2. `kylver.scroll` and `kylver.floating` preserve window order on overview confirm.
        for layout_id in [DEFAULT_SCROLL_LAYOUT_ID, DEFAULT_FLOATING_LAYOUT_ID] {
            reg.drop_workspace_state(1);
            let mut state = CompositorState::new(Size::new(1280, 720));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available.clone(),
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );
            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            for id in [w1, w2, w3] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));

            let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut reg));
            let _ =
                reduce_with_layout(&mut state, Action::OverviewSelectWindow(w3), Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::CloseOverview {
                    mode: CloseOverviewMode::Confirm,
                },
                Some(&mut reg),
            );
            assert!(!state.is_overview_active(), "{layout_id}");
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
            assert_eq!(
                state.active_workspace_window_order(),
                vec![w1, w2, w3],
                "{layout_id}: overview confirm must not reorder windows"
            );
        }
    }

    #[test]
    fn bundled_layouts_focus_and_move_direction_are_spatial() {
        use kylver_core::{
            Action, CompositorState, Direction, LayoutEngine, Rect, Size, reduce_with_layout,
        };

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut reg = LayoutPluginRegistry::discover(vec![layouts_root], None);
        let available = reg.ordered_layout_ids();

        // 1. Issue #126 tiled repro across `kylver.master` and `kylver.dwindle` at 1920x1080:
        //    win1: (12, 12, 1037, 1056) left
        //    win2: (1059, 12, 849, 523) top-right
        //    win3: (1059, 545, 849, 523) bottom-right
        let left_rect = Rect::new(12.0, 12.0, 1037.0, 1056.0);
        let top_right_rect = Rect::new(1059.0, 12.0, 849.0, 523.0);
        let bottom_right_rect = Rect::new(1059.0, 545.0, 849.0, 523.0);

        for layout_id in [DEFAULT_MASTER_LAYOUT_ID, DEFAULT_DWINDLE_LAYOUT_ID] {
            reg.drop_workspace_state(1);
            let mut state = CompositorState::new(Size::new(1920, 1080));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available.clone(),
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );
            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            for id in [w1, w2, w3] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }
            assert_eq!(
                state.window(w1).expect("w1").desired_pose.rect,
                left_rect,
                "{layout_id}"
            );
            assert_eq!(
                state.window(w2).expect("w2").desired_pose.rect,
                top_right_rect,
                "{layout_id}"
            );
            assert_eq!(
                state.window(w3).expect("w3").desired_pose.rect,
                bottom_right_rect,
                "{layout_id}"
            );

            // FocusDirection: win3 + Left -> win1 (not win2); win1 + Down/Up/Left -> no-op.
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_eq!(
                state.focused_window(),
                Some(w1),
                "{layout_id}: FocusDirection(Left) from bottom-right w3 must focus left w1"
            );

            for dir in [Direction::Down, Direction::Up, Direction::Left] {
                let _ = reduce_with_layout(&mut state, Action::FocusDirection(dir), Some(&mut reg));
                assert_eq!(
                    state.focused_window(),
                    Some(w1),
                    "{layout_id}: FocusDirection({dir:?}) from full-height left w1 must be a no-op"
                );
            }

            // FocusDirection: win3 + Up -> win2; win2 + Left -> win1; win2 + Down -> win3;
            // boundary directions on win2/win3 are no-ops.
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w3 }, Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Up),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Up),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Right),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w1), "{layout_id}");
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w2 }, Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Down),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
            for dir in [Direction::Down, Direction::Right] {
                let _ = reduce_with_layout(&mut state, Action::FocusDirection(dir), Some(&mut reg));
                assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
            }

            // MoveDirection: win3 + Left swaps with left win1 (moving win3 into left slot and
            // leaving win2 untouched at top-right).
            let _ = reduce_with_layout(
                &mut state,
                Action::MoveDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
            assert_eq!(
                state.active_workspace_window_order(),
                vec![w3, w2, w1],
                "{layout_id}: MoveDirection(Left) from w3 must swap with w1, not w2"
            );
            assert_eq!(
                state.window(w3).expect("w3").desired_pose.rect,
                left_rect,
                "{layout_id}"
            );
            assert_eq!(
                state.window(w2).expect("w2").desired_pose.rect,
                top_right_rect,
                "{layout_id}"
            );
            assert_eq!(
                state.window(w1).expect("w1").desired_pose.rect,
                bottom_right_rect,
                "{layout_id}"
            );

            // MoveDirection from left win3 in Down/Up/Left -> no-op.
            for dir in [Direction::Down, Direction::Up, Direction::Left] {
                let _ = reduce_with_layout(&mut state, Action::MoveDirection(dir), Some(&mut reg));
                assert_eq!(
                    state.active_workspace_window_order(),
                    vec![w3, w2, w1],
                    "{layout_id}: MoveDirection({dir:?}) from left slot must be a no-op"
                );
            }

            // MoveDirection(Up) from bottom-right w1 swaps with top-right w2; Up/Right at top
            // edge are no-ops.
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::MoveDirection(Direction::Up),
                Some(&mut reg),
            );
            assert_eq!(
                state.active_workspace_window_order(),
                vec![w3, w1, w2],
                "{layout_id}"
            );
            assert_eq!(
                state.window(w1).expect("w1").desired_pose.rect,
                top_right_rect,
                "{layout_id}"
            );
            assert_eq!(
                state.window(w2).expect("w2").desired_pose.rect,
                bottom_right_rect,
                "{layout_id}"
            );
            for dir in [Direction::Up, Direction::Right] {
                let _ = reduce_with_layout(&mut state, Action::MoveDirection(dir), Some(&mut reg));
                assert_eq!(
                    state.active_workspace_window_order(),
                    vec![w3, w1, w2],
                    "{layout_id}"
                );
            }
        }

        // 2. 4-window `kylver.dwindle`: bottom-right-right w4 + MoveDirection(Up) must swap with
        //    top-right w2 (above it), NOT bottom-right-left w3 (to its left in list order).
        {
            reg.drop_workspace_state(1);
            let mut state = CompositorState::new(Size::new(1920, 1080));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available.clone(),
                    default_layout: DEFAULT_DWINDLE_LAYOUT_ID.to_owned(),
                },
                Some(&mut reg),
            );
            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            let w4 = state.allocate_window_id();
            for id in [w1, w2, w3, w4] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }
            let w2_rect_before = state.window(w2).expect("w2").desired_pose.rect;
            let w3_rect_before = state.window(w3).expect("w3").desired_pose.rect;
            let w4_rect_before = state.window(w4).expect("w4").desired_pose.rect;
            assert_eq!(state.focused_window(), Some(w4));

            let _ = reduce_with_layout(
                &mut state,
                Action::MoveDirection(Direction::Up),
                Some(&mut reg),
            );
            assert_eq!(
                state.active_workspace_window_order(),
                vec![w1, w4, w3, w2],
                "dwindle: MoveDirection(Up) from bottom-right w4 must swap with top-right w2"
            );
            assert_eq!(
                state.window(w4).expect("w4").desired_pose.rect,
                w2_rect_before
            );
            assert_eq!(
                state.window(w3).expect("w3").desired_pose.rect,
                w3_rect_before
            );
            assert_eq!(
                state.window(w2).expect("w2").desired_pose.rect,
                w4_rect_before
            );
        }

        // 3. Issue #126 floating repro across all three layouts (`master`, `dwindle`, `floating`):
        //    create w1, w2, w3 and place them at x=1300, 700, 100 (right-to-left against creation
        //    order). Focus w2: Right -> w1, Left -> w3. MoveDirection is a no-op for floating.
        for layout_id in [
            DEFAULT_MASTER_LAYOUT_ID,
            DEFAULT_DWINDLE_LAYOUT_ID,
            DEFAULT_FLOATING_LAYOUT_ID,
        ] {
            reg.drop_workspace_state(1);
            let mut state = CompositorState::new(Size::new(1920, 1080));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available.clone(),
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );
            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            for id in [w1, w2, w3] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }
            let r1 = Rect::new(1300.0, 200.0, 400.0, 300.0);
            let r2 = Rect::new(700.0, 200.0, 400.0, 300.0);
            let r3 = Rect::new(100.0, 200.0, 400.0, 300.0);
            for (id, rect) in [(w1, r1), (w2, r2), (w3, r3)] {
                let _ = reduce_with_layout(
                    &mut state,
                    Action::SetFloatingRect { id, rect },
                    Some(&mut reg),
                );
            }

            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w2 }, Some(&mut reg));
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Right),
                Some(&mut reg),
            );
            assert_eq!(
                state.focused_window(),
                Some(w1),
                "{layout_id}: Right from middle floating w2 (x=700) must focus rightmost w1 (x=1300)"
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Right),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w1), "{layout_id}");

            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w2), "{layout_id}");

            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_eq!(
                state.focused_window(),
                Some(w3),
                "{layout_id}: Left from middle floating w2 (x=700) must focus leftmost w3 (x=100)"
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");

            // MoveDirection on floating windows does not alter window order or rects.
            let order_before = state.active_workspace_window_order();
            for dir in [
                Direction::Left,
                Direction::Right,
                Direction::Up,
                Direction::Down,
            ] {
                let _ = reduce_with_layout(&mut state, Action::MoveDirection(dir), Some(&mut reg));
                assert_eq!(
                    state.active_workspace_window_order(),
                    order_before,
                    "{layout_id}: MoveDirection({dir:?}) on floating window must be a no-op"
                );
                assert_eq!(
                    state.window(w1).expect("w1").desired_pose.rect,
                    r1,
                    "{layout_id}"
                );
                assert_eq!(
                    state.window(w2).expect("w2").desired_pose.rect,
                    r2,
                    "{layout_id}"
                );
                assert_eq!(
                    state.window(w3).expect("w3").desired_pose.rect,
                    r3,
                    "{layout_id}"
                );
            }
        }
    }

    #[test]
    fn bundled_layouts_maximized_focus_cycling_direction_and_new_windows_visibility() {
        use kylver_core::{Action, CompositorState, Direction, Effect, Size, reduce_with_layout};

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        for layout_id in [
            DEFAULT_MASTER_LAYOUT_ID,
            DEFAULT_DWINDLE_LAYOUT_ID,
            DEFAULT_SCROLL_LAYOUT_ID,
        ] {
            let mut reg = LayoutPluginRegistry::discover(vec![layouts_root.clone()], None);
            let available = reg.ordered_layout_ids();
            let mut state = CompositorState::new(Size::new(1600, 900));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available,
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );

            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let w3 = state.allocate_window_id();
            for id in [w1, w2, w3] {
                let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut reg));
            }

            // Maximize w3; FocusNext must move focus to w1 and unmaximize w3.
            let _ = reduce_with_layout(
                &mut state,
                Action::SetMaximized {
                    id: w3,
                    maximized: true,
                },
                Some(&mut reg),
            );
            assert!(state.window(w3).expect("w3").maximized, "{layout_id}");
            assert_eq!(state.focused_window(), Some(w3), "{layout_id}");

            let next_fx = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w1), "{layout_id}");
            assert!(
                !state.window(w3).expect("w3").maximized,
                "{layout_id}: FocusNext must unmaximize obstructing w3"
            );
            assert!(
                next_fx.iter().any(|e| matches!(
                    e,
                    Effect::ConfigureWindow {
                        id,
                        maximized: false,
                        ..
                    } if *id == w3
                )),
                "{layout_id}: FocusNext must emit ConfigureWindow(maximized=false) for w3"
            );

            // Maximize w3 again; FocusPrev must unmaximize w3.
            let _ = reduce_with_layout(
                &mut state,
                Action::SetMaximized {
                    id: w3,
                    maximized: true,
                },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut reg));
            assert_ne!(state.focused_window(), Some(w3), "{layout_id}");
            assert!(
                !state.window(w3).expect("w3").maximized,
                "{layout_id}: FocusPrev must unmaximize obstructing w3"
            );

            // Maximize w3 again; FocusDirection(Left) must move focus and unmaximize w3.
            let _ = reduce_with_layout(
                &mut state,
                Action::SetMaximized {
                    id: w3,
                    maximized: true,
                },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_ne!(
                state.focused_window(),
                Some(w3),
                "{layout_id}: FocusDirection(Left) from w3 should move focus"
            );
            assert!(
                !state.window(w3).expect("w3").maximized,
                "{layout_id}: FocusDirection must unmaximize obstructing w3"
            );

            // Maximize w3 again; WindowAdded(w4) must unmaximize w3 so w4 is visible.
            let _ = reduce_with_layout(
                &mut state,
                Action::SetMaximized {
                    id: w3,
                    maximized: true,
                },
                Some(&mut reg),
            );
            let w4 = state.allocate_window_id();
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w4 }, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w4), "{layout_id}");
            assert!(
                !state.window(w3).expect("w3").maximized,
                "{layout_id}: WindowAdded must unmaximize obstructing w3"
            );

            // Floating window w4 focused over maximized w3 keeps w3 maximized and sits on top!
            let _ = reduce_with_layout(
                &mut state,
                Action::ToggleFloating { id: w4 },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::SetMaximized {
                    id: w3,
                    maximized: true,
                },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w4 }, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w4), "{layout_id}");
            assert!(
                state.window(w3).expect("w3").maximized,
                "{layout_id}: focusing floating w4 must keep w3 maximized"
            );
            assert!(
                state.window(w4).expect("w4").desired_pose.z_index
                    > state.window(w3).expect("w3").desired_pose.z_index,
                "{layout_id}: floating w4 must stack strictly above maximized w3"
            );
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w4),
                "{layout_id}: floating w4 must draw on top of maximized w3"
            );
        }

        // In `kylver.floating`, adding/focusing windows keeps maximized windows maximized and
        // raises the focused window strictly above them via MRU z-order.
        let mut reg = LayoutPluginRegistry::discover(vec![layouts_root], None);
        let available = reg.ordered_layout_ids();
        let mut state = CompositorState::new(Size::new(1600, 900));
        let _ = reduce_with_layout(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: available,
                default_layout: DEFAULT_FLOATING_LAYOUT_ID.to_owned(),
            },
            Some(&mut reg),
        );
        let f1 = state.allocate_window_id();
        let f2 = state.allocate_window_id();
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: f1 }, Some(&mut reg));
        let _ = reduce_with_layout(
            &mut state,
            Action::SetMaximized {
                id: f1,
                maximized: true,
            },
            Some(&mut reg),
        );
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: f2 }, Some(&mut reg));
        assert_eq!(state.focused_window(), Some(f2));
        assert!(
            state.window(f1).expect("f1").maximized,
            "floating layout must keep f1 maximized when f2 opens"
        );
        assert!(
            state.window(f2).expect("f2").desired_pose.z_index
                > state.window(f1).expect("f1").desired_pose.z_index,
            "floating layout must stack new window f2 strictly above maximized f1"
        );
        assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(f2));

        let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
        assert_eq!(state.focused_window(), Some(f1));
        assert!(state.window(f1).expect("f1").maximized);
        assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(f1));

        let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
        assert_eq!(state.focused_window(), Some(f2));
        assert!(state.window(f1).expect("f1").maximized);
        assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(f2));
    }

    #[test]
    fn bundled_layouts_two_maximized_windows_stacking_follows_focus() {
        use kylver_core::{Action, CompositorState, Direction, Size, reduce_with_layout};

        let layouts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        for layout_id in [
            DEFAULT_MASTER_LAYOUT_ID,
            DEFAULT_DWINDLE_LAYOUT_ID,
            DEFAULT_SCROLL_LAYOUT_ID,
        ] {
            let mut reg = LayoutPluginRegistry::discover(vec![layouts_root.clone()], None);
            let available = reg.ordered_layout_ids();
            let mut state = CompositorState::new(Size::new(1280, 720));
            let _ = reduce_with_layout(
                &mut state,
                Action::SetAvailableLayouts {
                    layouts: available,
                    default_layout: layout_id.to_owned(),
                },
                Some(&mut reg),
            );

            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w1 }, Some(&mut reg));
            let _ = reduce_with_layout(&mut state, Action::WindowAdded { id: w2 }, Some(&mut reg));

            let _ = reduce_with_layout(
                &mut state,
                Action::SetMaximized {
                    id: w1,
                    maximized: true,
                },
                Some(&mut reg),
            );
            let _ = reduce_with_layout(
                &mut state,
                Action::SetMaximized {
                    id: w2,
                    maximized: true,
                },
                Some(&mut reg),
            );
            assert!(state.window(w1).expect("w1").maximized, "{layout_id}");
            assert!(state.window(w2).expect("w2").maximized, "{layout_id}");
            assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
            assert!(
                state.window(w2).expect("w2").desired_pose.z_index
                    > state.window(w1).expect("w1").desired_pose.z_index,
                "{layout_id}: newly maximized w2 must have strictly higher z_index than w1"
            );
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w2),
                "{layout_id}"
            );

            let _ = reduce_with_layout(&mut state, Action::FocusWindow { id: w1 }, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w1), "{layout_id}");
            assert!(
                state.window(w1).expect("w1").desired_pose.z_index
                    > state.window(w2).expect("w2").desired_pose.z_index,
                "{layout_id}: FocusWindow(w1) must raise w1 strictly above w2"
            );
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w1),
                "{layout_id}"
            );

            let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut reg));
            assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
            assert!(
                state.window(w2).expect("w2").desired_pose.z_index
                    > state.window(w1).expect("w1").desired_pose.z_index,
                "{layout_id}: FocusNext must raise w2 strictly above w1"
            );
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w2),
                "{layout_id}"
            );

            let _ = reduce_with_layout(
                &mut state,
                Action::FocusDirection(Direction::Left),
                Some(&mut reg),
            );
            assert_eq!(state.focused_window(), Some(w1), "{layout_id}");
            assert!(
                state.window(w1).expect("w1").desired_pose.z_index
                    > state.window(w2).expect("w2").desired_pose.z_index,
                "{layout_id}: FocusDirection(Left) must raise w1 strictly above w2"
            );
            assert_eq!(
                state.windows_back_to_front().last().map(|w| w.id),
                Some(w1),
                "{layout_id}"
            );
        }
    }
}
