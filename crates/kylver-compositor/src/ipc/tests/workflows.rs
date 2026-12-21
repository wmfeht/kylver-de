// SPDX-License-Identifier: MIT

use super::*;

use kylver_core::{Direction, KeyChord};
use kylver_luau::{LuauWorkflowPlugin, WorkflowContext};

#[test]
fn bundled_keybinds_are_consistent_across_layouts() {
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
    for layout in [
        "kylver.master",
        "kylver.dwindle",
        "kylver.floating",
        "kylver.scroll",
    ] {
        let ctx = WorkflowContext {
            active_layout: layout.to_owned(),
            ..scroll_ctx.clone()
        };
        global_window_keys(&plugin, &ctx);
        global_shell_keys(&plugin, &ctx);
        global_workspace_keys(&plugin, &ctx);
        standard_keys(&plugin, &ctx);
        if layout != "kylver.scroll" {
            passthrough_keys(&plugin, &ctx);
        }
    }
    scroll_keys(&plugin, &scroll_ctx);
    scroll_column_keys(&plugin, &scroll_ctx);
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
        ("Mod+Left", Action::FocusDirection(Direction::Left)),
        ("Mod+Right", Action::FocusDirection(Direction::Right)),
        ("Mod+Up", Action::FocusDirection(Direction::Up)),
        ("Mod+Down", Action::FocusDirection(Direction::Down)),
        ("Mod+O", Action::ToggleOverview),
        ("Mod+S", Action::StashFocused),
        ("Mod+Shift+F", Action::ToggleFullscreen),
        ("Mod+T", Action::ToggleFocusedFloating),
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
        ("Mod+BackSpace", Action::FocusNext),
        ("Mod+Shift+BackSpace", Action::FocusPrev),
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

fn standard_keys(plugin: &LuauWorkflowPlugin, ctx: &WorkflowContext) {
    for (chord, expected) in [
        ("Mod+W", Action::CloseFocused),
        ("Mod+Q", Action::CloseFocused),
        ("Mod+L", Action::CycleWorkspaceLayout),
        ("XF86Display", Action::CycleWorkspaceLayout),
        ("Mod+T", Action::ToggleFocusedFloating),
        ("Mod+F", Action::ToggleFullscreen),
        ("Mod+Shift+Left", Action::MoveDirection(Direction::Left)),
        ("Mod+Shift+Right", Action::MoveDirection(Direction::Right)),
        ("Mod+Shift+Up", Action::MoveDirection(Direction::Up)),
        ("Mod+Shift+Down", Action::MoveDirection(Direction::Down)),
        ("Mod+Minus", Action::ResizeFocused { dx: -64.0, dy: 0.0 }),
        ("Mod+Equal", Action::ResizeFocused { dx: 64.0, dy: 0.0 }),
        (
            "Mod+Ctrl+Equal",
            Action::ResizeFocused { dx: 192.0, dy: 0.0 },
        ),
        ("Mod+Shift+H", Action::ResizeFocused { dx: -64.0, dy: 0.0 }),
        (
            "Mod+Shift+Minus",
            Action::ResizeFocused { dx: 0.0, dy: -64.0 },
        ),
        (
            "Mod+Shift+Equal",
            Action::ResizeFocused { dx: 0.0, dy: 64.0 },
        ),
        ("Mod+Tab", Action::FocusWorkspaceDelta(1)),
        ("Mod+Shift+Tab", Action::FocusWorkspaceDelta(-1)),
        ("Mod+Ctrl+Tab", Action::FocusWorkspacePrevious),
        ("Mod+Shift+R", Action::ToggleScreenRecording),
        ("Mod+Ctrl+V", Action::SwitchFocusBetweenFloatingAndTiling),
        ("Mod+Comma", Action::OpenSettings { page: None }),
    ] {
        assert_eq!(trigger(plugin, chord, ctx), vec![expected], "{chord}");
    }
}

fn scroll_keys(plugin: &LuauWorkflowPlugin, scroll_ctx: &WorkflowContext) {
    for (chord, expected) in [
        ("Mod+Ctrl+M", layout_cmd("maximize_column", &[])),
        ("Mod+Ctrl+Home", layout_cmd("move_column_to_first", &[])),
        ("Mod+Ctrl+End", layout_cmd("move_column_to_last", &[])),
        ("Mod+Ctrl+R", layout_cmd("reset_window_height", &[])),
        (
            "Mod+Ctrl+Shift+R",
            layout_cmd("switch_preset_window_height", &[]),
        ),
        (
            "Mod+Ctrl+3",
            Action::LayoutCommand {
                command: "move_column_to_workspace".to_owned(),
                args: [("target".to_owned(), LayoutValue::Int(3))].into(),
            },
        ),
    ] {
        assert_eq!(
            trigger(plugin, chord, scroll_ctx),
            vec![expected],
            "{chord}"
        );
    }
}

fn scroll_column_keys(plugin: &LuauWorkflowPlugin, scroll_ctx: &WorkflowContext) {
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
            "Mod+Ctrl+F",
            layout_cmd("expand_column_to_available_width", &[]),
        ),
        ("Mod+Shift+C", layout_cmd("center_column", &[])),
        ("Mod+Ctrl+C", layout_cmd("center_visible_columns", &[])),
        ("Mod+G", layout_cmd("toggle_column_tabbed_display", &[])),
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
        "Mod+Ctrl+3",
        "Mod+Ctrl+Home",
        "Mod+Ctrl+M",
        "Mod+G",
        "Mod+Ctrl+F",
        "Mod+Shift+C",
        "Mod+Ctrl+C",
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
