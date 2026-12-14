use super::*;

use kylver_core::{Direction, KeyChord};
use kylver_luau::{LuauWorkflowPlugin, WorkflowContext};

#[test]
fn bundled_keybinds_workflow_dispatches_niri_scroll_and_preserves_master_bindings() {
    let keybinds_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows/keybinds");
    let plugin = LuauWorkflowPlugin::load_dir(&keybinds_dir).expect("load bundled keybinds");

    let scroll_ctx = WorkflowContext {
        terminal: "foot".to_owned(),
        focused_id: Some(WindowId(1)),
        window_count: 3,
        master_ratio: 0.55,
        focused_floating: false,
        active_layout: "kylver.scroll".to_owned(),
        overview_active: false,
    };
    let master_ctx = WorkflowContext {
        active_layout: "kylver.master".to_owned(),
        ..scroll_ctx.clone()
    };

    // Global across all layouts
    for ctx in [&scroll_ctx, &master_ctx] {
        global_window_keys(&plugin, ctx);
        global_shell_keys(&plugin, ctx);
        global_workspace_keys(&plugin, ctx);
    }
    layout_keys(&plugin, &scroll_ctx, &master_ctx);
    vim_keys(&plugin, &scroll_ctx);
    scroll_keys(&plugin, &scroll_ctx);
    passthrough_keys(&plugin, &master_ctx);
}

fn trigger(plugin: &LuauWorkflowPlugin, spec: &str, ctx: &WorkflowContext) -> Vec<Action> {
    plugin
        .trigger(&KeyChord::parse(spec).expect("parse chord"), ctx)
        .expect("trigger chord")
        .unwrap_or_default()
}

fn layout_cmd(command: &str, pairs: &[(&str, &str)]) -> Action {
    Action::LayoutCommand {
        command: command.to_owned(),
        args: pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), LayoutValue::String((*v).to_owned())))
            .collect(),
    }
}

fn global_window_keys(plugin: &LuauWorkflowPlugin, ctx: &WorkflowContext) {
    for (chord, expected) in [
        ("Mod+W", Action::CloseFocused),
        ("Mod+O", Action::ToggleOverview),
        ("Mod+S", Action::StashFocused),
        ("Mod+Shift+F", Action::ToggleFullscreen),
        ("Mod+V", Action::ToggleFocusedFloating),
        ("Mod+Ctrl+V", Action::SwitchFocusBetweenFloatingAndTiling),
        (
            "Mod+Shift+V",
            Action::OpenShellModal {
                modal_id: "kylver.clipboard".to_owned(),
                args_json: None,
            },
        ),
        ("Mod+Prior", Action::FocusWorkspaceDelta(-1)),
        ("Mod+U", Action::FocusWorkspaceDelta(-1)),
        ("Mod+Next", Action::FocusWorkspaceDelta(1)),
        ("Mod+I", Action::FocusWorkspaceDelta(1)),
    ] {
        assert_eq!(trigger(plugin, chord, ctx), vec![expected], "{chord}");
    }
}

fn global_shell_keys(plugin: &LuauWorkflowPlugin, ctx: &WorkflowContext) {
    for (chord, expected) in [
        ("Mod+Space", Action::ToggleLauncher),
        ("Mod+Shift+W", Action::OpenWallpaperPicker),
        ("Mod+Ctrl+Space", Action::NextWallpaper),
        (
            "Print",
            Action::OpenCaptureOverlay {
                mode: Some("screenshot".to_owned()),
            },
        ),
        (
            "Mod+Shift+S",
            Action::OpenCaptureOverlay {
                mode: Some("screenshot".to_owned()),
            },
        ),
        ("Mod+Shift+R", Action::ToggleScreenRecording),
        (
            "Mod+Return",
            Action::Spawn {
                program: "foot".to_owned(),
                args: Vec::new(),
            },
        ),
    ] {
        assert_eq!(trigger(plugin, chord, ctx), vec![expected], "{chord}");
    }
}

fn global_workspace_keys(plugin: &LuauWorkflowPlugin, ctx: &WorkflowContext) {
    for (chord, expected) in [
        ("Mod+1", Action::SwitchWorkspace(1)),
        ("Mod+9", Action::SwitchWorkspace(9)),
        ("Mod+0", Action::SwitchWorkspace(10)),
        ("Mod+Shift+3", Action::MoveFocusedToWorkspace(3)),
        ("Mod+Shift+9", Action::MoveFocusedToWorkspace(9)),
        ("Mod+Shift+0", Action::MoveFocusedToWorkspace(10)),
        ("Mod+Tab", Action::FocusNext),
        ("Mod+Shift+Tab", Action::FocusPrev),
        ("Mod+Shift+Return", Action::SwapMaster),
        (
            "Mod+Shift+E",
            Action::OpenShellModal {
                modal_id: "menu.confirm".to_owned(),
                args_json: Some(r#"{"action":"logout"}"#.to_owned()),
            },
        ),
    ] {
        assert_eq!(trigger(plugin, chord, ctx), vec![expected], "{chord}");
    }
}

fn layout_keys(
    plugin: &LuauWorkflowPlugin,
    scroll_ctx: &WorkflowContext,
    master_ctx: &WorkflowContext,
) {
    // Layout-aware arrows & Mod+F
    for (chord, context, expected) in [
        (
            "Mod+Left",
            scroll_ctx,
            Action::FocusDirection(Direction::Left),
        ),
        (
            "Mod+Right",
            scroll_ctx,
            Action::FocusDirection(Direction::Right),
        ),
        ("Mod+Up", scroll_ctx, Action::FocusDirection(Direction::Up)),
        (
            "Mod+Down",
            scroll_ctx,
            Action::FocusDirection(Direction::Down),
        ),
        (
            "Mod+Left",
            master_ctx,
            Action::ResizeFocused { dx: -64.0, dy: 0.0 },
        ),
        (
            "Mod+Right",
            master_ctx,
            Action::ResizeFocused { dx: 64.0, dy: 0.0 },
        ),
        (
            "Mod+Up",
            master_ctx,
            Action::ResizeFocused { dx: 0.0, dy: -64.0 },
        ),
        (
            "Mod+Down",
            master_ctx,
            Action::ResizeFocused { dx: 0.0, dy: 64.0 },
        ),
        ("Mod+F", scroll_ctx, layout_cmd("maximize_column", &[])),
        ("Mod+F", master_ctx, Action::ToggleFocusedFloating),
    ] {
        assert_eq!(trigger(plugin, chord, context), vec![expected], "{chord}");
    }
}

fn vim_keys(plugin: &LuauWorkflowPlugin, scroll_ctx: &WorkflowContext) {
    // Vim directional focus & Ctrl directional move
    for (chord, expected) in [
        ("Mod+H", Action::FocusDirection(Direction::Left)),
        ("Mod+L", Action::FocusDirection(Direction::Right)),
        ("Mod+J", Action::FocusDirection(Direction::Down)),
        ("Mod+K", Action::FocusDirection(Direction::Up)),
        ("Mod+Ctrl+H", Action::MoveDirection(Direction::Left)),
        ("Mod+Ctrl+L", Action::MoveDirection(Direction::Right)),
        ("Mod+Ctrl+J", Action::MoveDirection(Direction::Down)),
        ("Mod+Ctrl+K", Action::MoveDirection(Direction::Up)),
        ("Mod+Ctrl+Left", Action::MoveDirection(Direction::Left)),
        ("Mod+Ctrl+Right", Action::MoveDirection(Direction::Right)),
        ("Mod+Ctrl+Down", Action::MoveDirection(Direction::Down)),
        ("Mod+Ctrl+Up", Action::MoveDirection(Direction::Up)),
    ] {
        assert_eq!(
            trigger(plugin, chord, scroll_ctx),
            vec![expected],
            "{chord}"
        );
    }
}

fn scroll_keys(plugin: &LuauWorkflowPlugin, scroll_ctx: &WorkflowContext) {
    // Niri-ergonomic scroll commands (active on kylver.scroll, empty on master)
    for (chord, expected) in [
        ("Mod+Home", layout_cmd("focus_column_first", &[])),
        ("Mod+End", layout_cmd("focus_column_last", &[])),
        ("Mod+bracketleft", layout_cmd("consume_or_expel_left", &[])),
        (
            "Mod+bracketright",
            layout_cmd("consume_or_expel_right", &[]),
        ),
        ("Mod+R", layout_cmd("switch_preset_column_width", &[])),
        (
            "Mod+minus",
            layout_cmd("set_column_width", &[("spec", "-10%")]),
        ),
        (
            "Mod+equal",
            layout_cmd("set_column_width", &[("spec", "+10%")]),
        ),
        (
            "Mod+Shift+minus",
            layout_cmd("set_window_height", &[("spec", "-10%")]),
        ),
        (
            "Mod+Shift+equal",
            layout_cmd("set_window_height", &[("spec", "+10%")]),
        ),
        (
            "Mod+Ctrl+F",
            layout_cmd("expand_column_to_available_width", &[]),
        ),
        ("Mod+C", layout_cmd("center_column", &[])),
        ("Mod+Ctrl+C", layout_cmd("center_visible_columns", &[])),
        ("Mod+T", layout_cmd("toggle_column_tabbed_display", &[])),
        (
            "Mod+Ctrl+Prior",
            layout_cmd("move_column_to_workspace", &[("target", "up")]),
        ),
        (
            "Mod+Ctrl+Next",
            layout_cmd("move_column_to_workspace", &[("target", "down")]),
        ),
    ] {
        assert_eq!(
            trigger(plugin, chord, scroll_ctx),
            vec![expected],
            "{chord}"
        );
    }
}

fn passthrough_keys(plugin: &LuauWorkflowPlugin, master_ctx: &WorkflowContext) {
    // Scroll-only chords MUST return `Ok(None)` on non-scroll layouts so they pass through
    // cleanly to Wayland clients instead of being swallowed.
    for scroll_only_chord in [
        "Mod+Home",
        "Mod+End",
        "Mod+bracketleft",
        "Mod+bracketright",
        "Mod+R",
        "Mod+minus",
        "Mod+equal",
        "Mod+Shift+minus",
        "Mod+Shift+equal",
        "Mod+Ctrl+F",
        "Mod+C",
        "Mod+Ctrl+C",
        "Mod+T",
        "Mod+Ctrl+Prior",
        "Mod+Ctrl+Next",
    ] {
        let chord = KeyChord::parse(scroll_only_chord).expect("parse scroll-only chord");
        assert!(
            plugin
                .trigger(&chord, master_ctx)
                .expect("trigger scroll-only chord")
                .is_none(),
            "{scroll_only_chord} must pass through (return None) on non-scroll layouts"
        );
    }
}

#[test]
fn workflow_reload_ipc_applies_keybinds_toml_overrides() {
    use kylver_core::{KeyChord, Size};
    use kylver_luau::{WorkflowContext, WorkflowRegistry};
    use smithay::reexports::wayland_server::Display;

    let tmp = tempfile::tempdir().expect("tempdir");
    let keybinds_path = tmp.path().join("keybinds.toml");
    let workflows_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-workflow-reload-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        Some(&workflows_root),
        None,
    )
    .expect("init KylverState");

    state.workflow_registry = WorkflowRegistry::discover_with_keybinds_path(
        vec![workflows_root],
        Some(keybinds_path.clone()),
    );

    let ctx = WorkflowContext {
        terminal: "foot".to_owned(),
        focused_id: Some(WindowId(1)),
        window_count: 1,
        master_ratio: 0.55,
        focused_floating: false,
        active_layout: "kylver.master".to_owned(),
        overview_active: false,
    };

    // Initially Mod+Space triggers ToggleLauncher and Mod+D is unbound.
    assert_eq!(
        state
            .workflow_registry
            .dispatch_key(&KeyChord::parse("Mod+Space").expect("parse"), &ctx),
        Some(vec![Action::ToggleLauncher])
    );
    assert_eq!(
        state
            .workflow_registry
            .dispatch_key(&KeyChord::parse("Mod+D").expect("parse"), &ctx),
        None
    );

    reload_overrides(&mut state, &keybinds_path);
    // After reload, Mod+D triggers ToggleLauncher and old default Mod+Space is unbound.
    assert_eq!(
        state
            .workflow_registry
            .dispatch_key(&KeyChord::parse("Mod+D").expect("parse"), &ctx),
        Some(vec![Action::ToggleLauncher])
    );
    assert_eq!(
        state
            .workflow_registry
            .dispatch_key(&KeyChord::parse("Mod+Space").expect("parse"), &ctx),
        None
    );
}

fn reload_overrides(state: &mut KylverState, keybinds_path: &Path) {
    use kylver_luau::KeybindOverrides;
    // Write a keybinds.toml override rebinding launcher_toggle -> Mod+D and reload via IPC.
    let mut overrides = KeybindOverrides::default();
    overrides
        .bindings
        .insert("launcher_toggle".to_owned(), "Mod+D".to_owned());
    overrides
        .save_atomic(keybinds_path)
        .expect("save keybinds.toml");

    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) =
        handle_request(state, ControlRequest::WorkflowReload)
    else {
        panic!("expected immediate Ok response for WorkflowReload");
    };
    assert_eq!(message.as_deref(), Some("Workflows reloaded"));
    let payload = data.expect("workflow reload payload");
    assert_eq!(payload["override_count"], json!(1));
}
