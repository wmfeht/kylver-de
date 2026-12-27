// SPDX-License-Identifier: MIT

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

    fn dispatch(&self, domain: ServiceDomain, method: &str, params: &Value) -> Value {
        let mut s = self.lock_state();
        s.service_calls
            .push((domain, method.to_owned(), params.clone()));
        match (domain, method) {
            (ServiceDomain::Compositor, "keybinds") => s.keybinds.clone(),
            (ServiceDomain::Power, "capabilities") => s.power_capabilities.clone(),
            (ServiceDomain::Power, "session_action") => json!({ "ok": true, "params": params }),
            _ => json!({ "ok": true }),
        }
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
        Ok(self.file_text(path).unwrap_or_default())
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
        Ok(self.dispatch(domain, method, &params))
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<MenuMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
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
        ..ModalCtx::default()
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

struct MenuDialog {
    mgr: ExtensionManager,
    bridge: Arc<MenuMockBridge>,
    ctx: ModalCtx,
}

impl MenuDialog {
    fn load(mock: MenuMockBridge) -> Self {
        let bridge = Arc::new(mock);
        Self {
            mgr: load_manager(Arc::clone(&bridge)),
            bridge,
            ctx: default_modal_ctx(false),
        }
    }

    fn open(&mut self, args: Value, context: &str) {
        let _ = self
            .mgr
            .on_modal_open("kylver.menu-dialog", args, &self.ctx)
            .expect(context);
    }

    #[track_caller]
    fn press(&mut self, key: &str) {
        assert!(
            self.mgr
                .on_modal_key("kylver.menu-dialog", json!({ "key": key })),
            "menu must handle {key}"
        );
    }

    #[track_caller]
    fn type_char(&mut self, key: &str, text: &str) {
        assert!(
            self.mgr
                .on_modal_key("kylver.menu-dialog", json!({ "key": key, "text": text })),
            "menu must handle {key} with text {text}"
        );
    }

    fn state(&mut self, context: &str) -> Value {
        self.mgr
            .on_ipc("kylver.menu-dialog", "state", Vec::new())
            .expect(context)
    }

    fn rendered_texts(&mut self, context: &str) -> Vec<String> {
        let tree = self
            .mgr
            .render_modal("kylver.menu-dialog", &self.ctx)
            .expect(context);
        let mut texts = Vec::new();
        collect_all_strings(&tree, &mut texts);
        texts
    }
}

fn assert_command_aliases(mgr: &ExtensionManager) {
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
}

struct SettlementFiles {
    selection: &'static str,
    done: &'static str,
}

impl SettlementFiles {
    fn pending_input(&self) -> Value {
        json!({ "mode": "input", "selectionFile": self.selection, "doneFile": self.done })
    }

    #[track_caller]
    fn assert_settled(&self, bridge: &MenuMockBridge, expected: &str) {
        assert_eq!(
            bridge.file_text(self.selection).as_deref(),
            Some(expected),
            "{}",
            self.selection
        );
        assert_eq!(
            bridge.file_text(self.done).as_deref(),
            Some(""),
            "{}",
            self.done
        );
    }
}

fn check_selection_settlement(dialog: &mut MenuDialog) {
    let submit = SettlementFiles {
        selection: "/tmp/sel-submit",
        done: "/tmp/done-submit",
    };
    dialog.open(
        json!({
            "_command": "menu.select",
            "prompt": "Pick Color",
            "options": ["󰏘\tCrimson\tWarm red", "󰏘\tCobalt\tDeep blue", "󰏘\tEmerald\tFresh green"],
            "selectionFile": submit.selection,
            "doneFile": submit.done
        }),
        "open select",
    );
    dialog.type_char("c", "c");
    dialog.type_char("o", "o");
    dialog.press("Enter");
    submit.assert_settled(&dialog.bridge, "Cobalt\tDeep blue\n");

    let escape = SettlementFiles {
        selection: "/tmp/sel-esc",
        done: "/tmp/done-esc",
    };
    dialog.open(
        json!({
            "mode": "select",
            "options": ["Alpha", "Beta"],
            "selectionFile": escape.selection,
            "doneFile": escape.done
        }),
        "open select esc",
    );
    dialog.press("Escape");
    escape.assert_settled(&dialog.bridge, "");
}

fn check_masked_input_submission(dialog: &mut MenuDialog) {
    let input = SettlementFiles {
        selection: "/tmp/sel-in",
        done: "/tmp/done-in",
    };
    dialog.open(
        json!({
            "_command": "menu.input",
            "prompt": "Wi-Fi Passphrase",
            "password": true,
            "selectionFile": input.selection,
            "doneFile": input.done
        }),
        "open input",
    );
    for ch in ["a", "b", "é", "🚀", "z"] {
        dialog.type_char("a", ch);
    }
    // Pop ASCII 'z', then 4-byte UTF-8 '🚀', then 2-byte UTF-8 'é' to exercise continuation-byte loop.
    dialog.press("Backspace");
    dialog.press("Backspace");
    let texts_mid = dialog.rendered_texts("render masked input after popping 4-byte emoji");
    assert!(
        texts_mid.contains(&"•••".to_owned()),
        "password input must render 3 bullets for 'abé' after popping 4-byte emoji: {texts_mid:?}"
    );
    dialog.press("Backspace");
    let texts = dialog.rendered_texts("render masked input after popping 2-byte char");
    assert!(
        texts.contains(&"••".to_owned()),
        "password input must render 2 bullets for 'ab' after popping 'é': {texts:?}"
    );
    assert!(texts.iter().all(|t| !t.contains("ab")));
    dialog.type_char("e", "é");
    dialog.press("Enter");
    input.assert_settled(&dialog.bridge, "abé\n");
}

#[test]
fn menu_dialog_command_aliases_and_select_input_file_settlement_never_hang() {
    let mut dialog = MenuDialog::load(MenuMockBridge::default());
    assert_command_aliases(&dialog.mgr);
    check_selection_settlement(&mut dialog);
    check_masked_input_submission(&mut dialog);

    let outside = SettlementFiles {
        selection: "/tmp/sel-outside",
        done: "/tmp/done-outside",
    };
    dialog.open(outside.pending_input(), "open outside");
    dialog
        .mgr
        .on_modal_close("kylver.menu-dialog", "outside_click");
    outside.assert_settled(&dialog.bridge, "");

    // Re-opening settles the prior request; destroying settles its replacement.
    let prior = SettlementFiles {
        selection: "/tmp/sel-prior",
        done: "/tmp/done-prior",
    };
    let replacement = SettlementFiles {
        selection: "/tmp/sel-destroy",
        done: "/tmp/done-destroy",
    };
    dialog.open(prior.pending_input(), "open prior");
    dialog.open(replacement.pending_input(), "re-open");
    prior.assert_settled(&dialog.bridge, "");
    dialog
        .mgr
        .set_enabled("kylver.menu-dialog", false)
        .expect("disable menu-dialog triggers destroy");
    replacement.assert_settled(&dialog.bridge, "");
}

fn assert_category_order(texts: &[String]) {
    let headers = [
        "Shell & Apps",
        "Windows & Layout",
        "Workspaces & Session",
        "Hardware & Media",
        "System & Overlays",
    ];
    let positions = headers.map(|header| {
        texts
            .iter()
            .position(|t| t == header)
            .unwrap_or_else(|| panic!("{header} group header"))
    });
    for pair in positions.windows(2) {
        assert!(
            pair[0] < pair[1],
            "expected category order {headers:?}, got {texts:?}"
        );
    }
}

#[test]
fn menu_dialog_keybindings_mode_uses_native_compositor_api_with_zero_process_spawns() {
    let mut dialog = MenuDialog::load(MenuMockBridge::default());
    dialog.bridge.clear_records();
    dialog.open(
        json!({ "_command": "menu.keybindings" }),
        "open keybindings",
    );

    // Must call shell.compositor.keybinds() and NEVER spawn any subprocess!
    {
        let s = dialog.bridge.lock_state();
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

    let state = dialog.state("ipc state");
    assert_eq!(state["mode"], json!("keybindings"));
    assert_eq!(state["filtered_count"], json!(6));

    assert_category_order(&dialog.rendered_texts("render keybindings"));

    // Filter live by query "volume" -> narrows to Hardware & Media / Volume Up.
    for ch in ["v", "o", "l", "u", "m", "e"] {
        dialog.type_char(ch, ch);
    }
    let filtered = dialog.state("filtered state");
    assert_eq!(filtered["filtered_count"], json!(1));
    let filtered_texts = dialog.rendered_texts("render filtered keybindings");
    assert!(filtered_texts.iter().any(|t| t.contains("Volume Up")));
    assert!(
        filtered_texts
            .iter()
            .any(|t| t.contains("XF86AudioRaiseVolume"))
    );

    // Pressing Enter closes cleanly with ZERO process spawns.
    dialog.press("Enter");
    assert!(dialog.bridge.lock_state().process_calls.is_empty());
}

#[test]
fn menu_dialog_keybindings_supports_multitoken_action_alias_filter_and_clamped_paging() {
    let mut dialog = MenuDialog::load(MenuMockBridge::default());
    let mut rows = vec![
        json!({
            "id": "keybinds_cheatsheet",
            "chord": "Mod+Slash",
            "label": "Keybindings Cheatsheet",
            "description": "Open help dialog.",
            "category": "System & Overlays",
            "overridden": false
        }),
        json!({
            "id": "window_close",
            "chord": "Mod+W",
            "label": "Close Focused Window",
            "description": "Request the focused window to close.",
            "category": "Windows & Layout",
            "overridden": true
        }),
        json!({
            "id": "scroll.center_column",
            "chord": "Mod+C",
            "label": "Center Column",
            "description": "Center focused column in viewport.",
            "category": "Windows & Layout",
            "layout": "kylver.scroll",
            "overridden": false
        }),
    ];
    for i in 1..=20 {
        rows.push(json!({
            "id": format!("extra_{i:02}"),
            "chord": format!("Mod+Ctrl+F{i}"),
            "label": format!("Extra Action {i:02}"),
            "description": "Filler binding for paging tests.",
            "category": "Custom Workflows",
            "overridden": false
        }));
    }

    dialog.open(
        json!({ "_command": "menu.keybindings", "keybindings": rows }),
        "open keybindings with fixtures",
    );

    let initial_texts = dialog.rendered_texts("render initial keybindings");
    assert!(initial_texts.iter().any(|t| t == "scroll"));
    assert!(initial_texts.iter().any(|t| t == "Custom"));

    dialog.press("End");
    assert_eq!(dialog.state("after End")["selected_index"], json!(23));
    dialog.press("PageDown");
    assert_eq!(
        dialog.state("PageDown clamps at end")["selected_index"],
        json!(23)
    );
    dialog.press("Home");
    assert_eq!(dialog.state("after Home")["selected_index"], json!(1));
    dialog.press("PageUp");
    assert_eq!(
        dialog.state("PageUp clamps at start")["selected_index"],
        json!(1)
    );

    for ch in "super /".chars() {
        let s = ch.to_string();
        dialog.type_char(&s, &s);
    }
    assert_eq!(dialog.state("super / match")["filtered_count"], json!(1));
    assert_eq!(dialog.state("selection reset")["selected_index"], json!(1));
    assert!(
        dialog
            .rendered_texts("render super /")
            .iter()
            .any(|t| t.contains("Keybindings Cheatsheet"))
    );

    assert!(
        dialog
            .mgr
            .on_modal_key("kylver.menu-dialog", json!({ "key": "u", "ctrl": true }))
    );
    for ch in "close mod".chars() {
        let s = ch.to_string();
        dialog.type_char(&s, &s);
    }
    assert_eq!(dialog.state("close mod match")["filtered_count"], json!(1));
    assert!(
        dialog
            .rendered_texts("render close mod")
            .iter()
            .any(|t| t.contains("Close Focused Window"))
    );

    assert!(
        dialog
            .mgr
            .on_modal_key("kylver.menu-dialog", json!({ "key": "u", "ctrl": true }))
    );
    for ch in "window_close".chars() {
        let s = ch.to_string();
        dialog.type_char(&s, &s);
    }
    assert_eq!(dialog.state("action id match")["filtered_count"], json!(1));

    assert!(
        dialog
            .mgr
            .on_modal_key("kylver.menu-dialog", json!({ "key": "u", "ctrl": true }))
    );
    for ch in "viewport".chars() {
        let s = ch.to_string();
        dialog.type_char(&s, &s);
    }
    assert_eq!(
        dialog.state("description-only match")["filtered_count"],
        json!(1)
    );
    assert!(
        dialog
            .rendered_texts("render viewport match")
            .iter()
            .any(|t| t.contains("Center Column"))
    );

    dialog.press("Escape");
    assert_eq!(dialog.state("closed by escape")["opened"], json!(false));
}

impl MenuMockState {
    #[track_caller]
    fn assert_session_action(&self, action: &str, context: &str) {
        assert!(
            self.service_calls.iter().any(|(d, m, p)| {
                *d == ServiceDomain::Power
                    && m == "session_action"
                    && *p == json!({ "action": action, "skip_confirm": true })
            }),
            "{context}; calls={:?}",
            self.service_calls
        );
    }

    fn has_close_command(&self) -> bool {
        self.ui_commands
            .iter()
            .any(|c| matches!(c, UiCommand::CloseModal { .. }))
    }
}

fn check_disabled_suspend(dialog: &mut MenuDialog) {
    dialog.open(json!({ "_command": "menu.power" }), "open power");
    let power_tree = dialog
        .mgr
        .render_modal("kylver.menu-dialog", &dialog.ctx)
        .expect("render power");
    let suspend_row =
        find_node_by_key(&power_tree, "menu-power-row:suspend").expect("suspend power row");
    let ViewNode::Row { props, .. } = suspend_row else {
        panic!("expected Row for suspend");
    };
    assert_eq!(props.style.opacity, Some(0.45));
    assert!(props.events.on_press.is_none());

    // Down lands on Suspend (index 2); Enter must be ignored because can_suspend == false!
    dialog.press("Down");
    dialog.bridge.clear_records();
    dialog.press("Enter");
    let st_blocked = dialog.state("state after blocked suspend");
    assert_eq!(st_blocked["mode"], json!("power"));
    assert_eq!(st_blocked["opened"], json!(true));
    assert!(dialog.bridge.lock_state().service_calls.is_empty());
}

fn assert_suspend_confirmation(dialog: &mut MenuDialog) {
    let st_confirm = dialog.state("state in confirm");
    assert_eq!(st_confirm["mode"], json!("confirm"));
    assert_eq!(st_confirm["opened"], json!(true));
    assert_eq!(st_confirm["confirm_action"], json!("suspend"));
    assert_eq!(st_confirm["confirm_focus"], json!("cancel"));
    assert!(
        !dialog.bridge.lock_state().has_close_command(),
        "power -> confirm transition must not flicker/close modal"
    );
}

#[test]
fn menu_dialog_power_mode_filters_capabilities_executes_lock_and_transitions_to_confirm() {
    let mock = MenuMockBridge::default();
    mock.set_capabilities(false, true, true);
    let mut dialog = MenuDialog::load(mock);
    check_disabled_suspend(&mut dialog);

    // Move back from disabled Suspend to Lock.
    dialog.press("Up");
    dialog.press("Enter");
    dialog.bridge.lock_state().assert_session_action(
        "lock",
        "Lock must call session_action(lock, true) immediately",
    );

    dialog.bridge.set_capabilities(true, true, true);
    dialog.bridge.clear_records();
    dialog.open(json!({ "_command": "menu.power" }), "reopen power");
    dialog.press("Down");
    dialog.press("Enter");
    assert_suspend_confirmation(&mut dialog);

    dialog.press("Tab");
    dialog.press("Enter");
    let state = dialog.bridge.lock_state();
    state.assert_session_action(
        "suspend",
        "Confirm Enter must call session_action(suspend, true)",
    );
    assert!(state.has_close_command());
}

fn logout_confirmation(done: &str) -> Value {
    json!({
        "_command": "menu.confirm",
        "action": "logout",
        "default_focus": "cancel",
        "countdown_secs": 3,
        "doneFile": done
    })
}

fn assert_cancelled(dialog: &mut MenuDialog, context: &str, done: &str) {
    let state = dialog.state(context);
    assert_eq!(state["opened"], json!(false));
    assert_eq!(state["confirm_timer_active"], json!(false));
    assert_eq!(dialog.bridge.file_text(done).as_deref(), Some(""));
}

fn check_logout_focus_navigation(dialog: &mut MenuDialog) {
    let st0 = dialog.state("initial confirm state");
    assert_eq!(st0["mode"], json!("confirm"));
    assert_eq!(st0["confirm_action"], json!("logout"));
    assert_eq!(st0["confirm_focus"], json!("cancel"));
    assert_eq!(st0["confirm_countdown"], json!(3));
    assert_eq!(st0["confirm_timer_active"], json!(true));

    let texts = dialog.rendered_texts("render confirm");
    assert!(texts.contains(&"Log Out of Kylver?".to_owned()));
    assert!(texts.contains(&"Proceeding automatically in 3s...".to_owned()));

    for (key, focus) in [("Tab", "confirm"), ("Left", "cancel"), ("Right", "confirm")] {
        dialog.press(key);
        let state = dialog.state(&format!("after {key}"));
        assert_eq!(state["confirm_focus"], json!(focus), "after {key}");
    }
}

fn check_reboot_countdown(dialog: &mut MenuDialog) {
    dialog.bridge.clear_records();
    dialog.open(
        json!({
            "mode": "confirm",
            "session_action": "reboot",
            "countdown_secs": 2
        }),
        "open confirm countdown",
    );

    let base = Instant::now();
    // Tick 1: +1100ms -> countdown 2 -> 1 (not executed yet).
    let fired1 = dialog.mgr.tick_timers(base + Duration::from_millis(1_100));
    assert!(fired1.iter().any(|id| id == "kylver.menu-dialog"));
    let st1 = dialog.state("state after tick 1");
    assert_eq!(st1["confirm_countdown"], json!(1));
    assert_eq!(st1["opened"], json!(true));
    assert!(dialog.bridge.lock_state().service_calls.is_empty());

    // Tick 2: +2200ms -> countdown 1 -> 0 -> auto-confirms reboot and stops timer!
    let fired2 = dialog.mgr.tick_timers(base + Duration::from_millis(2_200));
    assert!(fired2.iter().any(|id| id == "kylver.menu-dialog"));
    let st2 = dialog.state("state after tick 2");
    assert_eq!(st2["confirm_countdown"], json!(0));
    assert_eq!(st2["opened"], json!(false));
    assert_eq!(st2["confirm_timer_active"], json!(false));
    dialog.bridge.lock_state().assert_session_action(
        "reboot",
        "countdown reaching 0 must auto-confirm session_action(reboot, true)",
    );
}

#[test]
fn menu_dialog_confirm_focus_navigation_virtual_countdown_and_escape_cancellation() {
    let mut dialog = MenuDialog::load(MenuMockBridge::default());
    dialog.bridge.clear_records();
    dialog.open(
        logout_confirmation("/tmp/done-confirm-enter-cancel"),
        "open confirm cancel-default immediate enter",
    );
    assert_eq!(
        dialog.state("initial cancel-default state")["confirm_focus"],
        json!("cancel")
    );
    dialog.press("Enter");
    assert_cancelled(
        &mut dialog,
        "state after Enter on cancel focus",
        "/tmp/done-confirm-enter-cancel",
    );
    assert!(
        dialog.bridge.lock_state().service_calls.is_empty(),
        "Enter on default_focus=cancel must issue ZERO session_action calls; calls={:?}",
        dialog.bridge.lock_state().service_calls
    );

    dialog.open(
        logout_confirmation("/tmp/done-confirm-cancel"),
        "open confirm cancel-default",
    );
    check_logout_focus_navigation(&mut dialog);
    dialog.bridge.clear_records();
    dialog.press("Escape");
    assert_cancelled(&mut dialog, "after Escape", "/tmp/done-confirm-cancel");

    // Advancing virtual timers after Escape must NOT fire or execute session_action!
    let fired_after_esc = dialog
        .mgr
        .tick_timers(Instant::now() + Duration::from_secs(10));
    assert!(
        !fired_after_esc.iter().any(|id| id == "kylver.menu-dialog"),
        "cancelled confirm timer must not fire after Escape"
    );
    assert!(dialog.bridge.lock_state().service_calls.is_empty());

    check_reboot_countdown(&mut dialog);
}

#[test]
fn menu_dialog_shutdown_confirm_defaults_to_cancel_and_renders_risk_copy() {
    let mut dialog = MenuDialog::load(MenuMockBridge::default());
    dialog.bridge.clear_records();
    dialog.open(
        json!({
            "_command": "menu.confirm",
            "action": "shutdown",
            "doneFile": "/tmp/done-shutdown-default"
        }),
        "open shutdown confirm without explicit default_focus",
    );

    let st = dialog.state("shutdown confirm state");
    assert_eq!(st["mode"], json!("confirm"));
    assert_eq!(st["confirm_action"], json!("shutdown"));
    assert_eq!(st["confirm_focus"], json!("cancel"));

    let texts = dialog.rendered_texts("render shutdown confirm");
    for expected in [
        "Shut Down System?",
        "All open applications will close and the system will power off.",
        "Unsaved changes may be lost.",
        "Cancel",
        "Shut Down",
    ] {
        assert!(
            texts.iter().any(|t| t == expected),
            "missing `{expected}` in {texts:?}"
        );
    }

    dialog.press("Enter");
    assert_cancelled(
        &mut dialog,
        "shutdown cancel default",
        "/tmp/done-shutdown-default",
    );
    assert!(dialog.bridge.lock_state().service_calls.is_empty());
}
