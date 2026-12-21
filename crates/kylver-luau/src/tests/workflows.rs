// SPDX-License-Identifier: MIT

use crate::*;
use kylver_core::{Action, Direction, KeyChord, LayoutValue, WindowId};
use std::collections::BTreeMap;
use tempfile::TempDir;

fn master_context() -> WorkflowContext {
    WorkflowContext {
        terminal: "foot".to_owned(),
        focused_id: Some(WindowId(1)),
        window_count: 2,
        master_ratio: 0.55,
        focused_floating: false,
        active_layout: DEFAULT_MASTER_LAYOUT_ID.to_owned(),
        overview_active: false,
    }
}

fn assert_binding(plugin: &LuauWorkflowPlugin, ctx: &WorkflowContext, chord: &str, action: Action) {
    let key = KeyChord::parse(chord).expect("parse");
    let actions = plugin
        .trigger(&key, ctx)
        .unwrap_or_else(|err| panic!("trigger {chord}: {err}"))
        .unwrap_or_else(|| panic!("{chord} not bound"));
    assert_eq!(actions, vec![action], "{chord}");
}

fn assert_dispatch(
    registry: &WorkflowRegistry,
    ctx: &WorkflowContext,
    chord: &str,
    expected: Option<Action>,
) {
    let key = KeyChord::parse(chord).unwrap_or_else(|err| panic!("parse {chord}: {err:?}"));
    assert_eq!(
        registry.dispatch_key(&key, ctx),
        expected.map(|action| vec![action]),
        "{chord}"
    );
}

fn spawn_terminal() -> Action {
    Action::Spawn {
        program: "foot".to_owned(),
        args: Vec::new(),
    }
}

#[test]
fn bundled_keybinds_workflow_handles_close_terminal_and_resize() {
    let keybinds_dir = super::bundled_root().join("workflows/keybinds");
    let plugin = LuauWorkflowPlugin::load_dir(&keybinds_dir).expect("load bundled keybinds");
    assert_eq!(plugin.manifest().id, DEFAULT_KEYBINDS_WORKFLOW_ID);

    let ctx = master_context();
    for (chord, action) in [
        ("Mod+W", Action::CloseFocused),
        ("Mod+Return", spawn_terminal()),
        ("Mod+Right", Action::FocusDirection(Direction::Right)),
        ("Mod+Equal", Action::ResizeFocused { dx: 64.0, dy: 0.0 }),
        ("Mod+Comma", Action::OpenSettings { page: None }),
        ("Mod+Grave", Action::FocusWorkspacePrevious),
    ] {
        assert_binding(&plugin, &ctx, chord, action);
    }
}

#[test]
fn catalog_shortcuts_reach_the_same_actions_on_scroll_and_master() {
    let registry = WorkflowRegistry::discover(vec![super::bundled_root().join("workflows")]);
    let master = master_context();
    let scroll = WorkflowContext {
        active_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
        ..master.clone()
    };
    for spec in BUILTIN_KEYBINDS {
        let chord = KeyChord::parse(spec.default_chord).expect("default chord");
        let expected = registry.dispatch_key(&chord, &master);
        assert!(expected.is_some(), "unbound action {}", spec.id);
        assert_eq!(
            registry.dispatch_key(&chord, &scroll),
            expected,
            "{}",
            spec.id
        );
    }
}

#[test]
fn explicit_shortcuts_win_over_new_defaults_and_release_old_aliases() {
    let overrides = KeybindOverrides {
        bindings: BTreeMap::from([
            ("window_close".into(), "Mod+BackSpace".into()),
            ("window_focus_left".into(), "Mod+Shift+BackSpace".into()),
            ("window_resize_width_up".into(), "Mod+F3".into()),
        ]),
        ..KeybindOverrides::default()
    };
    let registry = WorkflowRegistry::discover_with_overrides(
        vec![super::bundled_root().join("workflows")],
        overrides,
    );
    let ctx = master_context();
    for (key, action) in [
        ("Mod+BackSpace", Action::CloseFocused),
        (
            "Mod+Shift+BackSpace",
            Action::FocusDirection(Direction::Left),
        ),
        ("Mod+F3", Action::ResizeFocused { dx: 64.0, dy: 0.0 }),
    ] {
        assert_dispatch(&registry, &ctx, key, Some(action));
    }
    for key in ["Mod+W", "Mod+Q", "Mod+Left", "Mod+Equal", "Mod+Shift+L"] {
        assert_dispatch(&registry, &ctx, key, None);
    }
}

#[test]
fn workflow_registry_rebinds_chords_and_resize_step_via_keybind_overrides() {
    let workflows_root = super::bundled_root().join("workflows");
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

    let ctx = master_context();
    assert_dispatch(&registry, &ctx, "Mod+D", Some(Action::ToggleLauncher));
    assert_dispatch(&registry, &ctx, "Mod+Space", None);
    assert_dispatch(&registry, &ctx, "Mod+W", Some(Action::CloseFocused));
    assert_dispatch(
        &registry,
        &ctx,
        "Mod+Equal",
        Some(Action::ResizeFocused { dx: 96.0, dy: 0.0 }),
    );
    // Updating keybinds.toml on disk and calling rescan_and_reload picks up changes live.
    KeybindOverrides::default()
        .save_atomic(&keybinds_path)
        .expect("reset keybinds.toml");
    registry.rescan_and_reload();

    assert_dispatch(&registry, &ctx, "Mod+Space", Some(Action::ToggleLauncher));
    assert_dispatch(&registry, &ctx, "Mod+D", None);
}

fn claimed_aliases() -> KeybindOverrides {
    KeybindOverrides {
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
    }
}

fn assert_default_aliases(registry: &WorkflowRegistry, ctx: &WorkflowContext) {
    for (chord, action) in [
        ("Mod+Prior", Action::FocusWorkspaceDelta(-1)),
        ("Mod+Page_Up", Action::FocusWorkspaceDelta(-1)),
        ("Mod+U", Action::FocusWorkspaceDelta(-1)),
        ("Mod+Next", Action::FocusWorkspaceDelta(1)),
        ("Mod+Page_Down", Action::FocusWorkspaceDelta(1)),
        ("Mod+I", Action::FocusWorkspaceDelta(1)),
        ("Mod+T", Action::ToggleFocusedFloating),
        ("Mod+1", Action::SwitchWorkspace(1)),
    ] {
        assert_dispatch(registry, ctx, chord, Some(action));
    }
    assert_dispatch(registry, ctx, "Mod+V", None);
    assert_dispatch(registry, ctx, "Mod+C", None);
}

#[test]
fn bundled_keybinds_aliases_do_not_clobber_user_rebinds() {
    let workflows_root = super::bundled_root().join("workflows");
    let master_ctx = master_context();
    let scroll_ctx = WorkflowContext {
        active_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
        ..master_ctx.clone()
    };

    let default_registry = WorkflowRegistry::discover(vec![workflows_root.clone()]);
    assert_default_aliases(&default_registry, &master_ctx);

    // User bindings take precedence even with non-canonical casing or modifier spelling.
    let registry =
        WorkflowRegistry::discover_with_overrides(vec![workflows_root.clone()], claimed_aliases());

    for (chord, expected) in [
        ("Mod+F1", Some(Action::FocusWorkspaceDelta(-1))),
        ("Mod+F2", Some(Action::FocusWorkspaceDelta(1))),
        ("Mod+Prior", None),
        ("Mod+Next", None),
        ("Mod+Page_Up", Some(Action::ToggleLauncher)),
        ("Mod+Page_Down", Some(Action::CloseFocused)),
        ("Mod+U", Some(Action::ToggleOverview)),
        ("Mod+I", Some(Action::OpenSettings { page: None })),
        ("Mod+V", Some(spawn_terminal())),
    ] {
        assert_dispatch(&registry, &master_ctx, chord, expected);
    }
    assert_dispatch(
        &registry,
        &scroll_ctx,
        "Mod+H",
        Some(Action::OpenWallpaperPicker),
    );
    assert_dispatch(&registry, &scroll_ctx, "Mod+R", Some(Action::NextWallpaper));
    assert_dispatch(
        &registry,
        &master_ctx,
        "Mod+1",
        Some(Action::ToggleScreenRecording),
    );
    assert_dispatch(
        &registry,
        &scroll_ctx,
        "Mod+Ctrl+Page_Up",
        Some(Action::OpenShellModal {
            modal_id: "menu.confirm".to_owned(),
            args_json: Some("{\"action\":\"logout\"}".to_owned()),
        }),
    );

    // Claiming Mod+Page_Up leaves other aliases intact.
    let partial_overrides = KeybindOverrides {
        resize_step_px: None,
        bindings: BTreeMap::from([("launcher_toggle".to_owned(), "Mod+Page_Up".to_owned())]),
        ..KeybindOverrides::default()
    };
    let partial_registry =
        WorkflowRegistry::discover_with_overrides(vec![workflows_root], partial_overrides);

    for (chord, action) in [
        ("Mod+Page_Up", Action::ToggleLauncher),
        ("Mod+Prior", Action::FocusWorkspaceDelta(-1)),
        ("Mod+U", Action::FocusWorkspaceDelta(-1)),
        ("Mod+Page_Down", Action::FocusWorkspaceDelta(1)),
        ("Mod+2", Action::SwitchWorkspace(2)),
    ] {
        assert_dispatch(&partial_registry, &master_ctx, chord, Some(action));
    }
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
        focused_id: None,
        window_count: 0,

        ..master_context()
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

const MODERN_BINDS: &str = r#"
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
"#;

#[test]
fn workflow_new_generic_actions_context_fields_and_fallback_overview_bind() {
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
    std::fs::write(dir.join("keybinds.luau"), MODERN_BINDS).expect("write script");

    let plugin = LuauWorkflowPlugin::load_dir(&dir).expect("load modern workflow");
    let ctx = WorkflowContext {
        active_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),

        ..master_context()
    };
    for (chord, action) in [
        ("Mod+O", Action::ToggleOverview),
        ("Mod+H", Action::FocusDirection(Direction::Left)),
        ("Mod+Ctrl+L", Action::MoveDirection(Direction::Right)),
        ("Mod+Shift+F", Action::ToggleFullscreen),
        ("Mod+Shift+V", Action::SwitchFocusBetweenFloatingAndTiling),
        ("Mod+PageDown", Action::FocusWorkspaceDelta(1)),
        ("Mod+Grave", Action::FocusWorkspacePrevious),
    ] {
        assert_binding(&plugin, &ctx, chord, action);
    }

    let mut expected_args = BTreeMap::new();
    expected_args.insert("backwards".to_owned(), LayoutValue::Bool(true));
    expected_args.insert("step".to_owned(), LayoutValue::String("next".to_owned()));

    assert_binding(
        &plugin,
        &ctx,
        "Mod+R",
        Action::LayoutCommand {
            command: "switch_preset_column_width".to_owned(),
            args: expected_args,
        },
    );
    // Fallback keybinds (empty registry) map Mod+O to ToggleOverview and Mod+S to StashFocused.
    let empty_reg = WorkflowRegistry::discover(Vec::new());

    assert_dispatch(&empty_reg, &ctx, "Mod+O", Some(Action::ToggleOverview));
    assert_dispatch(&empty_reg, &ctx, "Mod+S", Some(Action::StashFocused));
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
        window_count: 1,

        ..master_context()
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
fn explicit_default_chord_drops_aliases_and_reset_restores_both() {
    let workflows_root = super::bundled_root().join("workflows");
    let tmp = TempDir::new().expect("tempdir");
    let keybinds_path = tmp.path().join("keybinds.toml");

    let overrides = KeybindOverrides {
        bindings: BTreeMap::from([("window_close".to_owned(), "Mod+W".to_owned())]),
        ..KeybindOverrides::default()
    };
    overrides
        .save_atomic(&keybinds_path)
        .expect("save keybinds.toml");

    let mut registry = WorkflowRegistry::discover_with_keybinds_path(
        vec![workflows_root],
        Some(keybinds_path.clone()),
    );
    let ctx = master_context();

    assert_dispatch(&registry, &ctx, "Mod+W", Some(Action::CloseFocused));
    assert_dispatch(&registry, &ctx, "Mod+Q", None);
    let active = registry.active_bindings(DEFAULT_MASTER_LAYOUT_ID);
    let close_binding = active
        .iter()
        .find(|kb| kb.id == "window_close")
        .expect("window_close binding");
    assert!(close_binding.overridden);

    KeybindOverrides::default()
        .save_atomic(&keybinds_path)
        .expect("reset keybinds.toml");
    registry.rescan_and_reload();

    assert_dispatch(&registry, &ctx, "Mod+W", Some(Action::CloseFocused));
    assert_dispatch(&registry, &ctx, "Mod+Q", Some(Action::CloseFocused));
    let restored: Vec<_> = registry
        .active_bindings(DEFAULT_MASTER_LAYOUT_ID)
        .into_iter()
        .filter(|kb| kb.id == "window_close")
        .collect();
    assert_eq!(restored.len(), 2);
    assert!(restored.iter().all(|kb| !kb.overridden));
}

#[test]
fn builtin_default_aliases_match_bundled_keybinds_workflow() {
    let registry = WorkflowRegistry::discover(vec![super::bundled_root().join("workflows")]);
    let bindings = registry.active_bindings(DEFAULT_MASTER_LAYOUT_ID);

    for spec in BUILTIN_KEYBINDS {
        let actual: std::collections::BTreeSet<&str> = bindings
            .iter()
            .filter(|kb| kb.id == spec.id)
            .map(|kb| kb.chord.as_str())
            .collect();
        let expected: std::collections::BTreeSet<&str> = std::iter::once(spec.default_chord)
            .chain(spec.default_aliases.iter().copied())
            .collect();
        assert_eq!(actual, expected, "mismatched chords for {}", spec.id);
    }
}
