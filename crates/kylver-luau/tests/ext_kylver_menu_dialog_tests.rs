//! Headless integration tests for the bundled `kylver.menu-dialog` `--!strict` Luau utility modal.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kylver_luau::{
    ExtensionManager, HostBridge, HostResult, ModalCtx, ProcessRunOutput, ProcessRunRequest,
    ProcessSpawnRequest, ServiceDomain, UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[derive(Debug)]
struct MenuMockState {
    files: BTreeMap<String, String>,
    process_calls: Vec<String>,
    service_calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    power_capabilities: Value,
    keybinds: Value,
}

impl Default for MenuMockState {
    fn default() -> Self {
        Self {
            files: BTreeMap::new(),
            process_calls: Vec::new(),
            service_calls: Vec::new(),
            ui_commands: Vec::new(),
            power_capabilities: json!({
                "can_suspend": true,
                "can_reboot": true,
                "can_poweroff": true,
            }),
            keybinds: json!([
                {
                    "id": "power_menu",
                    "chord": "Mod+Shift+P",
                    "default_chord": "Mod+Shift+P",
                    "label": "Power Menu",
                    "description": "Open the session power menu modal.",
                    "category": "System & Overlays",
                    "overridden": false
                },
                {
                    "id": "launcher_toggle",
                    "chord": "Mod+Space",
                    "default_chord": "Mod+Space",
                    "label": "Toggle Launcher",
                    "description": "Open or close the application launcher.",
                    "category": "Shell & Apps",
                    "overridden": false
                },
                {
                    "id": "terminal_open",
                    "chord": "Mod+Return",
                    "default_chord": "Mod+Return",
                    "label": "Open Terminal",
                    "description": "Launch the configured terminal emulator.",
                    "category": "Shell & Apps",
                    "overridden": true
                },
                {
                    "id": "window_close",
                    "chord": "Mod+W",
                    "default_chord": "Mod+W",
                    "label": "Close Window",
                    "description": "Close the currently focused window.",
                    "category": "Windows & Layout",
                    "overridden": false
                },
                {
                    "id": "workspace_next",
                    "chord": "Mod+I",
                    "default_chord": "Mod+I",
                    "label": "Next Workspace",
                    "description": "Switch to the next workspace.",
                    "category": "Workspaces & Session",
                    "overridden": false
                },
                {
                    "id": "audio_volume_up",
                    "chord": "XF86AudioRaiseVolume",
                    "default_chord": "XF86AudioRaiseVolume",
                    "label": "Volume Up",
                    "description": "Increase output speaker volume by 5%.",
                    "category": "Hardware & Media",
                    "overridden": false
                }
            ]),
        }
    }
}

#[derive(Default)]
struct MenuMockBridge {
    state: Mutex<MenuMockState>,
}

impl MenuMockBridge {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, MenuMockState> {
        self.state.lock().expect("lock menu mock state")
    }

    fn set_capabilities(&self, can_suspend: bool, can_reboot: bool, can_poweroff: bool) {
        self.lock_state().power_capabilities = json!({
            "can_suspend": can_suspend,
            "can_reboot": can_reboot,
            "can_poweroff": can_poweroff,
        });
    }

    fn clear_records(&self) {
        let mut s = self.lock_state();
        s.files.clear();
        s.process_calls.clear();
        s.service_calls.clear();
        s.ui_commands.clear();
    }

    fn file_text(&self, path: &str) -> Option<String> {
        self.lock_state().files.get(path).cloned()
    }
}

impl HostBridge for MenuMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock_state().ui_commands.push(command);
        Ok(json!({ "ok": true }))
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        let text = String::from_utf8_lossy(data).into_owned();
        self.lock_state().files.insert(path.to_owned(), text);
        Ok(())
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        Ok(self.lock_state().files.contains_key(path))
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        Ok(self
            .lock_state()
            .files
            .get(path)
            .cloned()
            .unwrap_or_default())
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        self.lock_state().process_calls.push(request.program);
        Ok(ProcessRunOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        })
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        self.lock_state().process_calls.push(request.program);
        Ok(42)
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.service_calls
            .push((domain, method.to_owned(), params.clone()));
        match (domain, method) {
            (ServiceDomain::Compositor, "keybinds") => Ok(s.keybinds.clone()),
            (ServiceDomain::Power, "capabilities") => Ok(s.power_capabilities.clone()),
            (ServiceDomain::Power, "session_action") => Ok(json!({ "ok": true, "params": params })),
            _ => Ok(json!({ "ok": true })),
        }
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<MenuMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(
        bridge as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "bundled extensions must load cleanly: {errs:?}"
    );
    mgr
}

fn default_modal_ctx(reduce_motion: bool) -> ModalCtx {
    ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 1920,
        monitor_height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 10.0,
        reduce_motion,
        is_light: false,
        args: json!({}),
        open_generation: 1,
    }
}

fn collect_all_strings(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.clone()),
        ViewNode::Button { label, .. } => out.push(label.clone()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for c in children {
                collect_all_strings(c, out);
            }
        }
        _ => {}
    }
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Button { props, .. } => props.events.key.as_deref(),
        _ => None,
    };
    if key == Some(target_key) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for c in children {
                if let Some(found) = find_node_by_key(c, target_key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

#[test]
fn menu_dialog_command_aliases_and_select_input_file_settlement_never_hang() {
    let bridge = Arc::new(MenuMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));

    for alias in [
        "menu-dialog",
        "menu.select",
        "menu.input",
        "menu.keybindings",
        "menu.confirm",
        "menu.power",
    ] {
        assert_eq!(
            mgr.resolve_modal_id(alias).as_deref(),
            Some("kylver.menu-dialog"),
            "command alias `{alias}` must resolve to kylver.menu-dialog"
        );
    }

    let ctx = default_modal_ctx(false);

    // 1. Select mode submit writes selectionFile + doneFile.
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({
                "_command": "menu.select",
                "prompt": "Pick Color",
                "options": ["󰏘\tCrimson\tWarm red", "󰏘\tCobalt\tDeep blue", "󰏘\tEmerald\tFresh green"],
                "selectionFile": "/tmp/sel-submit",
                "doneFile": "/tmp/done-submit"
            }),
            &ctx,
        )
        .expect("open select");
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "c", "text": "c" })));
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "o", "text": "o" })));
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Enter" })));
    assert_eq!(
        bridge.file_text("/tmp/sel-submit").as_deref(),
        Some("Cobalt\tDeep blue\n")
    );
    assert_eq!(bridge.file_text("/tmp/done-submit").as_deref(), Some(""));

    // 2. Select mode Escape settles empty selectionFile + doneFile.
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({
                "mode": "select",
                "options": ["Alpha", "Beta"],
                "selectionFile": "/tmp/sel-esc",
                "doneFile": "/tmp/done-esc"
            }),
            &ctx,
        )
        .expect("open select esc");
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Escape" })));
    assert_eq!(bridge.file_text("/tmp/sel-esc").as_deref(), Some(""));
    assert_eq!(bridge.file_text("/tmp/done-esc").as_deref(), Some(""));

    // 3. Input mode typing + UTF-8 backspace + password masking + submit.
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({
                "_command": "menu.input",
                "prompt": "Wi-Fi Passphrase",
                "password": true,
                "selectionFile": "/tmp/sel-in",
                "doneFile": "/tmp/done-in"
            }),
            &ctx,
        )
        .expect("open input");
    for ch in ["a", "b", "é", "🚀", "z"] {
        assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "a", "text": ch })));
    }
    // Pop ASCII 'z', then 4-byte UTF-8 '🚀', then 2-byte UTF-8 'é' to exercise continuation-byte loop.
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Backspace" })));
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Backspace" })));
    let tree_after_emoji_pop = mgr
        .render_modal("kylver.menu-dialog", &ctx)
        .expect("render masked input after popping 4-byte emoji");
    let mut texts_mid = Vec::new();
    collect_all_strings(&tree_after_emoji_pop, &mut texts_mid);
    assert!(
        texts_mid.contains(&"•••".to_owned()),
        "password input must render 3 bullets for 'abé' after popping 4-byte emoji: {texts_mid:?}"
    );
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Backspace" })));
    let tree_after_accent_pop = mgr
        .render_modal("kylver.menu-dialog", &ctx)
        .expect("render masked input after popping 2-byte char");
    let mut texts = Vec::new();
    collect_all_strings(&tree_after_accent_pop, &mut texts);
    assert!(
        texts.contains(&"••".to_owned()),
        "password input must render 2 bullets for 'ab' after popping 'é': {texts:?}"
    );
    assert!(texts.iter().all(|t| !t.contains("ab")));
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "e", "text": "é" })));
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Enter" })));
    assert_eq!(bridge.file_text("/tmp/sel-in").as_deref(), Some("abé\n"));
    assert_eq!(bridge.file_text("/tmp/done-in").as_deref(), Some(""));

    // 4. Outside-click (`on_modal_close`) settles pending request.
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({
                "mode": "input",
                "selectionFile": "/tmp/sel-outside",
                "doneFile": "/tmp/done-outside"
            }),
            &ctx,
        )
        .expect("open outside");
    mgr.on_modal_close("kylver.menu-dialog", "outside_click");
    assert_eq!(bridge.file_text("/tmp/sel-outside").as_deref(), Some(""));
    assert_eq!(bridge.file_text("/tmp/done-outside").as_deref(), Some(""));

    // 5. Re-open settles prior unsettled request before adopting new request.
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({
                "mode": "input",
                "selectionFile": "/tmp/sel-prior",
                "doneFile": "/tmp/done-prior"
            }),
            &ctx,
        )
        .expect("open prior");
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({
                "mode": "input",
                "selectionFile": "/tmp/sel-destroy",
                "doneFile": "/tmp/done-destroy"
            }),
            &ctx,
        )
        .expect("re-open");
    assert_eq!(bridge.file_text("/tmp/sel-prior").as_deref(), Some(""));
    assert_eq!(bridge.file_text("/tmp/done-prior").as_deref(), Some(""));

    // 6. Destroy (`set_enabled(..., false)`) settles remaining unsettled request.
    mgr.set_enabled("kylver.menu-dialog", false)
        .expect("disable menu-dialog triggers destroy");
    assert_eq!(bridge.file_text("/tmp/sel-destroy").as_deref(), Some(""));
    assert_eq!(bridge.file_text("/tmp/done-destroy").as_deref(), Some(""));
}

#[test]
fn menu_dialog_keybindings_mode_uses_native_compositor_api_with_zero_process_spawns() {
    let bridge = Arc::new(MenuMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx(false);

    bridge.clear_records();
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({ "_command": "menu.keybindings" }),
            &ctx,
        )
        .expect("open keybindings");

    // Must call shell.compositor.keybinds() and NEVER spawn any subprocess!
    {
        let s = bridge.lock_state();
        assert!(
            s.process_calls.is_empty(),
            "keybindings mode must make ZERO subprocess calls, got {:?}",
            s.process_calls
        );
        assert!(
            s.service_calls
                .iter()
                .any(|(d, m, _)| *d == ServiceDomain::Compositor && m == "keybinds"),
            "expected shell.compositor.keybinds() call; calls={:?}",
            s.service_calls
        );
    }

    let state = mgr
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("ipc state");
    assert_eq!(state["mode"], json!("keybindings"));
    assert_eq!(state["filtered_count"], json!(6));

    // Render and verify canonical category group ordering ("Shell & Apps" before "System & Overlays").
    let tree = mgr
        .render_modal("kylver.menu-dialog", &ctx)
        .expect("render keybindings");
    let mut texts = Vec::new();
    collect_all_strings(&tree, &mut texts);
    let pos_shell = texts
        .iter()
        .position(|t| t == "Shell & Apps")
        .expect("Shell & Apps group header");
    let pos_windows = texts
        .iter()
        .position(|t| t == "Windows & Layout")
        .expect("Windows & Layout group header");
    let pos_workspaces = texts
        .iter()
        .position(|t| t == "Workspaces & Session")
        .expect("Workspaces & Session group header");
    let pos_hw = texts
        .iter()
        .position(|t| t == "Hardware & Media")
        .expect("Hardware & Media group header");
    let pos_sys = texts
        .iter()
        .position(|t| t == "System & Overlays")
        .expect("System & Overlays group header");
    assert!(pos_shell < pos_windows);
    assert!(pos_windows < pos_workspaces);
    assert!(pos_workspaces < pos_hw);
    assert!(pos_hw < pos_sys);

    // Filter live by query "volume" -> narrows to Hardware & Media / Volume Up.
    for ch in ["v", "o", "l", "u", "m", "e"] {
        assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": ch, "text": ch })));
    }
    let filtered = mgr
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("filtered state");
    assert_eq!(filtered["filtered_count"], json!(1));
    let filtered_tree = mgr
        .render_modal("kylver.menu-dialog", &ctx)
        .expect("render filtered keybindings");
    let mut filtered_texts = Vec::new();
    collect_all_strings(&filtered_tree, &mut filtered_texts);
    assert!(filtered_texts.iter().any(|t| t.contains("Volume Up")));
    assert!(
        filtered_texts
            .iter()
            .any(|t| t.contains("XF86AudioRaiseVolume"))
    );

    // Pressing Enter closes cleanly with ZERO process spawns.
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Enter" })));
    assert!(bridge.lock_state().process_calls.is_empty());
}

#[test]
fn menu_dialog_power_mode_filters_capabilities_executes_lock_and_transitions_to_confirm() {
    let bridge = Arc::new(MenuMockBridge::default());
    // Suspend disabled; Reboot & PowerOff enabled.
    bridge.set_capabilities(false, true, true);
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx(false);

    // 1. Open menu.power -> Suspend row greyed out and non-activatable.
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({ "_command": "menu.power" }),
            &ctx,
        )
        .expect("open power");
    let power_tree = mgr
        .render_modal("kylver.menu-dialog", &ctx)
        .expect("render power");
    let suspend_row =
        find_node_by_key(&power_tree, "menu-power-row:suspend").expect("suspend power row");
    let ViewNode::Row { props, .. } = suspend_row else {
        panic!("expected Row for suspend");
    };
    assert_eq!(props.style.opacity, Some(0.45));
    assert!(props.events.on_press.is_none());

    // Down lands on Suspend (index 2); Enter must be ignored because can_suspend == false!
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Down" })));
    bridge.clear_records();
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Enter" })));
    let st_blocked = mgr
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("state after blocked suspend");
    assert_eq!(st_blocked["mode"], json!("power"));
    assert_eq!(st_blocked["opened"], json!(true));
    assert!(bridge.lock_state().service_calls.is_empty());

    // Up back to Lock (index 1) -> Enter executes shell.power.session_action("lock", true) immediately!
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Up" })));
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Enter" })));
    {
        let s = bridge.lock_state();
        assert!(
            s.service_calls.iter().any(|(d, m, p)| {
                *d == ServiceDomain::Power
                    && m == "session_action"
                    && *p == json!({ "action": "lock", "skip_confirm": true })
            }),
            "Lock must call session_action(lock, true) immediately; calls={:?}",
            s.service_calls
        );
    }

    // 2. Enable all capabilities and verify power -> confirm via keyboard (Down, Enter, Enter).
    bridge.set_capabilities(true, true, true);
    bridge.clear_records();
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({ "_command": "menu.power" }),
            &ctx,
        )
        .expect("reopen power");
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Down" })));
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Enter" })));

    // Must transition in-place to confirm WITHOUT closing the modal!
    let st_confirm = mgr
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("state in confirm");
    assert_eq!(st_confirm["mode"], json!("confirm"));
    assert_eq!(st_confirm["opened"], json!(true));
    assert_eq!(st_confirm["confirm_action"], json!("suspend"));
    assert_eq!(st_confirm["confirm_focus"], json!("confirm"));
    assert!(
        !bridge
            .lock_state()
            .ui_commands
            .iter()
            .any(|c| matches!(c, UiCommand::CloseModal { .. })),
        "power -> confirm transition must not flicker/close modal"
    );

    // Second Enter executes shell.power.session_action("suspend", true) and closes cleanly.
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Enter" })));
    {
        let s = bridge.lock_state();
        assert!(
            s.service_calls.iter().any(|(d, m, p)| {
                *d == ServiceDomain::Power
                    && m == "session_action"
                    && *p == json!({ "action": "suspend", "skip_confirm": true })
            }),
            "Confirm Enter must call session_action(suspend, true); calls={:?}",
            s.service_calls
        );
        assert!(
            s.ui_commands
                .iter()
                .any(|c| matches!(c, UiCommand::CloseModal { .. }))
        );
    }
}

#[test]
fn menu_dialog_confirm_focus_navigation_virtual_countdown_and_escape_cancellation() {
    let bridge = Arc::new(MenuMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx(false);

    // 1. Open confirm with default_focus = "cancel" -> immediate Enter cancels with ZERO session_action calls!
    bridge.clear_records();
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({
                "_command": "menu.confirm",
                "action": "logout",
                "default_focus": "cancel",
                "countdown_secs": 3,
                "doneFile": "/tmp/done-confirm-enter-cancel"
            }),
            &ctx,
        )
        .expect("open confirm cancel-default immediate enter");
    assert_eq!(
        mgr.on_ipc("kylver.menu-dialog", "state", Vec::new())
            .expect("initial cancel-default state")["confirm_focus"],
        json!("cancel")
    );
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Enter" })));
    let st_enter_cancel = mgr
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("state after Enter on cancel focus");
    assert_eq!(st_enter_cancel["opened"], json!(false));
    assert_eq!(st_enter_cancel["confirm_timer_active"], json!(false));
    assert_eq!(
        bridge
            .file_text("/tmp/done-confirm-enter-cancel")
            .as_deref(),
        Some("")
    );
    assert!(
        bridge.lock_state().service_calls.is_empty(),
        "Enter on default_focus=cancel must issue ZERO session_action calls; calls={:?}",
        bridge.lock_state().service_calls
    );

    // 2. Open confirm with default_focus = "cancel" and countdown_secs = 3 for focus navigation & Escape.
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({
                "_command": "menu.confirm",
                "action": "logout",
                "default_focus": "cancel",
                "countdown_secs": 3,
                "doneFile": "/tmp/done-confirm-cancel"
            }),
            &ctx,
        )
        .expect("open confirm cancel-default");

    let st0 = mgr
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("initial confirm state");
    assert_eq!(st0["mode"], json!("confirm"));
    assert_eq!(st0["confirm_action"], json!("logout"));
    assert_eq!(st0["confirm_focus"], json!("cancel"));
    assert_eq!(st0["confirm_countdown"], json!(3));
    assert_eq!(st0["confirm_timer_active"], json!(true));

    // Verify rendered copy includes title and countdown readout.
    let tree = mgr
        .render_modal("kylver.menu-dialog", &ctx)
        .expect("render confirm");
    let mut texts = Vec::new();
    collect_all_strings(&tree, &mut texts);
    assert!(texts.contains(&"Log Out of Kylver?".to_owned()));
    assert!(texts.contains(&"Proceeding automatically in 3s...".to_owned()));

    // Tab switches focus cancel -> confirm; Left switches back confirm -> cancel; Right switches to confirm.
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Tab" })));
    assert_eq!(
        mgr.on_ipc("kylver.menu-dialog", "state", Vec::new())
            .expect("after Tab")["confirm_focus"],
        json!("confirm")
    );
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Left" })));
    assert_eq!(
        mgr.on_ipc("kylver.menu-dialog", "state", Vec::new())
            .expect("after Left")["confirm_focus"],
        json!("cancel")
    );
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Right" })));
    assert_eq!(
        mgr.on_ipc("kylver.menu-dialog", "state", Vec::new())
            .expect("after Right")["confirm_focus"],
        json!("confirm")
    );

    // Escape cancels cleanly, settles doneFile, stops timer, and makes ZERO session_action calls.
    bridge.clear_records();
    assert!(mgr.on_modal_key("kylver.menu-dialog", json!({ "key": "Escape" })));
    let st_esc = mgr
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("after Escape");
    assert_eq!(st_esc["opened"], json!(false));
    assert_eq!(st_esc["confirm_timer_active"], json!(false));
    assert_eq!(
        bridge.file_text("/tmp/done-confirm-cancel").as_deref(),
        Some("")
    );

    // Advancing virtual timers after Escape must NOT fire or execute session_action!
    let fired_after_esc = mgr.tick_timers(Instant::now() + Duration::from_secs(10));
    assert!(
        !fired_after_esc.iter().any(|id| id == "kylver.menu-dialog"),
        "cancelled confirm timer must not fire after Escape"
    );
    assert!(bridge.lock_state().service_calls.is_empty());

    // 2. Open confirm with session_action = "reboot" and countdown_secs = 2 -> ticks down & auto-confirms!
    bridge.clear_records();
    let _ = mgr
        .on_modal_open(
            "kylver.menu-dialog",
            json!({
                "mode": "confirm",
                "session_action": "reboot",
                "countdown_secs": 2
            }),
            &ctx,
        )
        .expect("open confirm countdown");

    let base = Instant::now();
    // Tick 1: +1100ms -> countdown 2 -> 1 (not executed yet).
    let fired1 = mgr.tick_timers(base + Duration::from_millis(1_100));
    assert!(fired1.iter().any(|id| id == "kylver.menu-dialog"));
    let st1 = mgr
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("state after tick 1");
    assert_eq!(st1["confirm_countdown"], json!(1));
    assert_eq!(st1["opened"], json!(true));
    assert!(bridge.lock_state().service_calls.is_empty());

    // Tick 2: +2200ms -> countdown 1 -> 0 -> auto-confirms reboot and stops timer!
    let fired2 = mgr.tick_timers(base + Duration::from_millis(2_200));
    assert!(fired2.iter().any(|id| id == "kylver.menu-dialog"));
    let st2 = mgr
        .on_ipc("kylver.menu-dialog", "state", Vec::new())
        .expect("state after tick 2");
    assert_eq!(st2["confirm_countdown"], json!(0));
    assert_eq!(st2["opened"], json!(false));
    assert_eq!(st2["confirm_timer_active"], json!(false));
    assert!(
        bridge.lock_state().service_calls.iter().any(|(d, m, p)| {
            *d == ServiceDomain::Power
                && m == "session_action"
                && *p == json!({ "action": "reboot", "skip_confirm": true })
        }),
        "countdown reaching 0 must auto-confirm session_action(reboot, true); calls={:?}",
        bridge.lock_state().service_calls
    );
}
