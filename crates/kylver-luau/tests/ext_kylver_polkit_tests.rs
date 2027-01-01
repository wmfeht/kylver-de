// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    EffectSequencePreset, EffectSequenceSpec, ExtensionManager, HostBridge, HostResult, ModalCtx,
    ServiceDomain, UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[derive(Default)]
struct PolkitMockState {
    queue: VecDeque<Value>,
    submit_outcomes: VecDeque<Value>,
    calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
}

#[derive(Default)]
struct PolkitMockBridge {
    state: Mutex<PolkitMockState>,
}

impl PolkitMockBridge {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, PolkitMockState> {
        self.state.lock().expect("lock polkit mock state")
    }

    fn push_prompt(&self, prompt: Value) {
        self.lock_state().queue.push_back(prompt);
    }

    fn push_submit_outcome(&self, outcome: Value) {
        self.lock_state().submit_outcomes.push_back(outcome);
    }

    fn clear_calls(&self) {
        let mut s = self.lock_state();
        s.calls.clear();
        s.ui_commands.clear();
    }
}

impl PolkitMockState {
    fn dispatch(&mut self, domain: ServiceDomain, method: &str, params: &Value) -> Value {
        self.calls.push((domain, method.to_owned(), params.clone()));
        if domain != ServiceDomain::Polkit {
            return json!({ "ok": true });
        }

        match method {
            "active" => self.queue.front().cloned().unwrap_or(Value::Null),
            "queue" => Value::Array(self.queue.iter().cloned().collect()),
            "snapshot" | "state" | "status" => json!({
                "registered": true,
                "active": self.queue.front().cloned(),
                "queue": self.queue.iter().cloned().collect::<Vec<_>>(),
            }),
            "select_identity" => Value::Bool(self.select_identity(params)),
            "retry" => Value::Bool(true),
            "cancel" => Value::Bool(self.cancel(params)),
            "submit" | "respond" => self.submit(),
            "unlock_drive" => self.unlock_drive(params),
            _ => Value::Null,
        }
    }

    fn select_identity(&mut self, params: &Value) -> bool {
        let Some(arr) = params.as_array() else {
            return false;
        };
        let (Some(cookie), Some(user)) = (
            arr.first().and_then(Value::as_str),
            arr.get(1).and_then(Value::as_str),
        ) else {
            return false;
        };
        if let Some(front) = self.queue.front_mut()
            && front["cookie"].as_str() == Some(cookie)
        {
            front["selected_identity"] = Value::String(user.to_owned());
            return true;
        }
        false
    }

    fn cancel(&mut self, params: &Value) -> bool {
        let cookie = params
            .as_str()
            .or_else(|| self.queue.front().and_then(|p| p["cookie"].as_str()));
        if let Some(c) = cookie
            && let Some(pos) = self
                .queue
                .iter()
                .position(|p| p["cookie"].as_str() == Some(c))
        {
            self.queue.remove(pos);
            return true;
        }
        false
    }

    fn submit(&mut self) -> Value {
        let outcome = self
            .submit_outcomes
            .pop_front()
            .unwrap_or_else(|| json!({ "ok": true, "outcome": "succeeded" }));
        if outcome["ok"].as_bool() == Some(true) || outcome["outcome"].as_str() == Some("succeeded")
        {
            let _ = self.queue.pop_front();
        }
        outcome
    }

    fn unlock_drive(&mut self, params: &Value) -> Value {
        let dev = params
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or("/dev/nvme0n1p3");
        let label = params
            .as_array()
            .and_then(|a| a.get(1))
            .and_then(Value::as_str)
            .unwrap_or(dev);
        let cookie = format!("drive-unlock:{dev}");
        self.queue.push_back(json!({
            "cookie": cookie,
            "kind": { "kind": "drive-unlock", "device": dev, "label": label },
            "action_id": "org.kylver.drive-unlock",
            "message": format!("Unlock {label}"),
            "icon_name": "drive-harddisk-encrypted",
            "identities": [],
            "selected_identity": "",
            "status": { "state": "awaiting-input" },
            "prompt_text": "Passphrase",
            "echo_on": false,
        }));
        Value::String(cookie)
    }
}

impl HostBridge for PolkitMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock_state().ui_commands.push(command);
        Ok(json!({ "ok": true }))
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        Ok(self.lock_state().dispatch(domain, method, &params))
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<PolkitMockBridge>) -> ExtensionManager {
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
        ViewNode::Toggle { label, .. } => out.push(label.clone()),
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
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::Icon { props, .. } => props.events.key.as_deref(),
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

fn sample_polkit_prompt(cookie: &str) -> Value {
    json!({
        "cookie": cookie,
        "kind": { "kind": "polkit" },
        "action_id": "org.freedesktop.policykit.exec",
        "message": "Authentication is required to run GParted",
        "icon_name": "gparted",
        "details": {
            "program": "/usr/bin/gparted",
            "command_line": "/usr/bin/gparted --readonly",
            "vendor.org": "Kylver Admin"
        },
        "identities": [
            { "kind": "unix-user", "uid": 1000, "username": "alice" },
            { "kind": "unix-user", "uid": 0, "username": "root" }
        ],
        "selected_identity": "alice",
        "status": { "state": "awaiting-input" },
        "prompt_text": "Password:",
        "echo_on": false,
    })
}

fn type_and_check_masked_password(mgr: &mut ExtensionManager, ctx: &ModalCtx) {
    let secret = "S3cr3t!Pass";
    for ch in secret.chars() {
        assert!(mgr.on_modal_key(
            "kylver.polkit",
            json!({ "key": "a", "text": ch.to_string() })
        ));
    }

    let rendered = mgr
        .render_modal("kylver.polkit", ctx)
        .expect("render_modal");
    let mut texts = Vec::new();
    collect_all_strings(&rendered, &mut texts);
    assert!(
        texts
            .iter()
            .all(|t| !t.contains(secret) && !t.contains("S3cr3t")),
        "plaintext password must NEVER appear in rendered ViewNode tree: {texts:?}"
    );
    let expected_bullets = "•".repeat(secret.chars().count());
    assert!(
        texts.contains(&expected_bullets),
        "expected masked bullets `{expected_bullets}`, got {texts:?}"
    );

    // IPC state exposes password_len ONLY — never plaintext password.
    let ipc_state = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("ipc state");
    assert_eq!(ipc_state["password_len"], json!(secret.chars().count()));
    assert!(ipc_state.get("password").is_none());
    assert!(
        !ipc_state.to_string().contains(secret),
        "IPC state must never leak plaintext password"
    );
}

fn password_effect(tree: &ViewNode) -> Option<EffectSequenceSpec> {
    let pw_field =
        find_node_by_key(tree, "polkit-password-field").expect("polkit-password-field node");
    let ViewNode::Row { props, .. } = pw_field else {
        panic!("expected Row for polkit-password-field");
    };
    props.style.effect_sequence
}

fn assert_error_motion(mgr: &mut ExtensionManager) {
    let tree_shake = mgr
        .render_modal("kylver.polkit", &default_modal_ctx(false))
        .expect("render with shake");
    let seq = password_effect(&tree_shake).expect("expected shake effect_sequence on error");
    assert_eq!(seq.preset, EffectSequencePreset::Shake);
    assert_eq!(seq.amplitude, Some(8.0));
    assert_eq!(seq.trigger, Some(1));

    // Check reduce_motion = true suppresses shake effect
    let tree_reduced = mgr
        .render_modal("kylver.polkit", &default_modal_ctx(true))
        .expect("render with reduce_motion");
    assert!(
        password_effect(&tree_reduced).is_none(),
        "reduce_motion must suppress shake effect_sequence"
    );
}

#[test]
fn drive_action_requires_matching_active_cookie_and_device() {
    let bridge = Arc::new(PolkitMockBridge::default());
    bridge.push_prompt(json!({
        "cookie": "active",
        "kind": {"kind": "drive-unlock", "device": "/dev/example", "label": "Backup"},
        "action_id": "org.example.unlock"
    }));
    let mut mgr = load_manager(bridge);
    let ctx = default_modal_ctx(false);
    for (cookie, device, expected) in [
        ("active", "/dev/example", "org.example.unlock"),
        ("other", "/dev/example", ""),
        ("active", "/dev/other", ""),
        ("", "/dev/example", "org.example.unlock"),
    ] {
        let args = json!({"mode": "drive_unlock", "cookie": cookie, "device": device});
        mgr.on_modal_open("kylver.polkit", args, &ctx)
            .expect("open drive prompt");
        let state = mgr
            .on_ipc("kylver.polkit", "state", Vec::new())
            .expect("drive prompt state");
        assert_eq!(state["action_id"], expected, "{cookie:?} {device}");
        assert_eq!(
            state["cookie"],
            if cookie.is_empty() { "active" } else { cookie }
        );
    }
}

#[test]
fn polkit_masks_password_never_leaks_plaintext_and_wipes_on_error_submit_cancel_close() {
    let bridge = Arc::new(PolkitMockBridge::default());
    bridge.push_prompt(sample_polkit_prompt("cookie-mask-1"));
    let mut mgr = load_manager(Arc::clone(&bridge));

    assert_eq!(
        mgr.resolve_modal_id("polkit").as_deref(),
        Some("kylver.polkit")
    );
    let spec = mgr.modal_spec("kylver.polkit").expect("polkit modal spec");
    assert!(!spec.dismiss_on_escape);
    assert!(!spec.dismiss_on_outside_click);
    assert_eq!(spec.width, Some(500.0));

    let ctx = default_modal_ctx(false);
    let open = mgr
        .on_modal_open("kylver.polkit", json!({}), &ctx)
        .expect("on_modal_open");
    assert!(!open.cancel);
    type_and_check_masked_password(&mut mgr, &ctx);

    // Failed submit wipes password immediately, increments error_seq, and triggers shake effect.
    bridge.push_submit_outcome(json!({
        "ok": false,
        "outcome": "failed",
        "error": "Authentication failure"
    }));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Enter" })));

    let after_fail = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("ipc state after fail");
    assert_eq!(after_fail["password_len"], json!(0));
    assert_eq!(after_fail["error_text"], json!("Authentication failure"));
    assert_eq!(after_fail["error_seq"], json!(1));
    assert_error_motion(&mut mgr);

    // Type again, then Escape cancels via shell.polkit.cancel and wipes password.
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "x", "text": "x" })));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Escape" })));
    let after_esc = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("ipc state after escape");
    assert_eq!(after_esc["password_len"], json!(0));
    assert_eq!(after_esc["opened"], json!(false));

    let s = bridge.lock_state();
    assert!(
        s.calls
            .iter()
            .any(|(d, m, p)| *d == ServiceDomain::Polkit && m == "cancel" && p == "cookie-mask-1"),
        "Escape must call shell.polkit.cancel(cookie); calls={:?}",
        s.calls
    );
}

fn check_details_disclosure(mgr: &mut ExtensionManager, ctx: &ModalCtx) {
    let collapsed = mgr
        .render_modal("kylver.polkit", ctx)
        .expect("render collapsed");
    assert!(find_node_by_key(&collapsed, "polkit-details-panel").is_none());

    // Toggle details via Ctrl+D -> reveals program, command_line, and vendor metadata.
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "d", "ctrl": true })));
    let expanded = mgr
        .render_modal("kylver.polkit", ctx)
        .expect("render expanded");
    let details_panel = find_node_by_key(&expanded, "polkit-details-panel")
        .expect("details panel must appear after Ctrl+D");
    let mut detail_texts = Vec::new();
    collect_all_strings(details_panel, &mut detail_texts);
    assert!(
        detail_texts.iter().any(|t| t.contains("/usr/bin/gparted")),
        "expected program in details panel, got {detail_texts:?}"
    );
    assert!(
        detail_texts
            .iter()
            .any(|t| t.contains("/usr/bin/gparted --readonly")),
        "expected command_line in details panel, got {detail_texts:?}"
    );
    assert!(
        detail_texts.iter().any(|t| t.contains("Kylver Admin")),
        "expected vendor detail in details panel, got {detail_texts:?}"
    );

    // Toggle back off via action
    mgr.on_action("kylver.polkit", "toggle_details", Value::Null)
        .expect("toggle_details action");
    let collapsed_again = mgr
        .render_modal("kylver.polkit", ctx)
        .expect("render collapsed again");
    assert!(find_node_by_key(&collapsed_again, "polkit-details-panel").is_none());
}

fn check_identity_cycle(mgr: &mut ExtensionManager) {
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "p", "text": "p" })));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Tab" })));
    let st_after_tab = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state");
    assert_eq!(st_after_tab["selected_identity"], json!("root"));
    assert_eq!(st_after_tab["password_len"], json!(0));

    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Tab", "shift": true })));
    let st_after_shift_tab = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state");
    assert_eq!(st_after_shift_tab["selected_identity"], json!("alice"));
}

#[test]
fn polkit_and_drive_unlock_render_caps_lock_and_keyboard_layout_cues() {
    let bridge = Arc::new(PolkitMockBridge::default());
    bridge.push_prompt(sample_polkit_prompt("cookie-cues"));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let ctx_caps_off = ModalCtx {
        caps_lock: false,
        xkb_layout: "DE".to_owned(),
        ..default_modal_ctx(false)
    };
    let _ = mgr
        .on_modal_open("kylver.polkit", json!({}), &ctx_caps_off)
        .expect("open polkit");
    let tree_off = mgr
        .render_modal("kylver.polkit", &ctx_caps_off)
        .expect("render off");
    assert!(find_node_by_key(&tree_off, "polkit-xkb-badge").is_some());
    assert!(find_node_by_key(&tree_off, "polkit-caps-lock-badge").is_none());
    let mut texts_off = Vec::new();
    collect_all_strings(&tree_off, &mut texts_off);
    assert!(texts_off.contains(&"DE".to_owned()), "{texts_off:?}");
    assert!(!texts_off.contains(&"Caps Lock is on".to_owned()));

    let ctx_caps_on = ModalCtx {
        caps_lock: true,
        xkb_layout: "US".to_owned(),
        ..default_modal_ctx(false)
    };
    let tree_on = mgr
        .render_modal("kylver.polkit", &ctx_caps_on)
        .expect("render on");
    assert!(find_node_by_key(&tree_on, "polkit-xkb-badge").is_some());
    assert!(find_node_by_key(&tree_on, "polkit-caps-lock-badge").is_some());
    let mut texts_on = Vec::new();
    collect_all_strings(&tree_on, &mut texts_on);
    assert!(texts_on.contains(&"US".to_owned()), "{texts_on:?}");
    assert!(
        texts_on.contains(&"Caps Lock is on".to_owned()),
        "{texts_on:?}"
    );

    let drive_args = json!({
        "mode": "drive_unlock",
        "device": "/dev/example",
        "label": "Backup"
    });
    let _ = mgr
        .on_modal_open("kylver.polkit", drive_args, &ctx_caps_on)
        .expect("open drive unlock");
    let drive_tree = mgr
        .render_modal("kylver.polkit", &ctx_caps_on)
        .expect("render drive unlock");
    assert!(find_node_by_key(&drive_tree, "polkit-xkb-badge").is_some());
    assert!(find_node_by_key(&drive_tree, "polkit-caps-lock-badge").is_some());
}

fn submit_successfully(mgr: &mut ExtensionManager, bridge: &PolkitMockBridge, key: &str) {
    bridge.push_submit_outcome(json!({ "ok": true, "outcome": "succeeded" }));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": key, "text": key })));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Enter" })));
}

#[test]
fn polkit_identity_cycling_details_disclosure_queued_advance_and_zero_idle_work() {
    let bridge = Arc::new(PolkitMockBridge::default());
    bridge.push_prompt(sample_polkit_prompt("cookie-q1"));
    bridge.push_prompt(json!({
        "cookie": "cookie-q2",
        "kind": { "kind": "polkit" },
        "action_id": "org.freedesktop.systemd1.manage-units",
        "message": "Restart system service",
        "icon_name": "system-run",
        "identities": [
            { "kind": "unix-user", "uid": 0, "username": "root" }
        ],
        "selected_identity": "root",
        "status": { "state": "awaiting-input" },
        "echo_on": false,
    }));

    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx(false);

    // Before opening, polkit.changed must do zero host calls.
    bridge.clear_calls();
    let idle_notified = mgr.deliver_event("polkit.changed", json!({ "registered": true }));
    assert!(
        !idle_notified.iter().any(|id| id == "kylver.polkit"),
        "closed polkit modal must return false for polkit.changed"
    );
    assert!(
        bridge.lock_state().calls.is_empty(),
        "closed polkit modal must make zero host calls on polkit.changed"
    );

    let _ = mgr
        .on_modal_open("kylver.polkit", json!({}), &ctx)
        .expect("open");
    check_details_disclosure(&mut mgr, &ctx);
    check_identity_cycle(&mut mgr);

    // Succeeding first prompt auto-advances to queued second prompt cookie-q2 without closing.
    submit_successfully(&mut mgr, &bridge, "p");
    let st_q2 = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state q2");
    assert_eq!(st_q2["opened"], json!(true));
    assert_eq!(st_q2["cookie"], json!("cookie-q2"));
    assert_eq!(st_q2["password_len"], json!(0));
    assert_eq!(st_q2["selected_identity"], json!("root"));

    // Succeeding second prompt closes modal cleanly.
    submit_successfully(&mut mgr, &bridge, "q");
    let st_done = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state done");
    assert_eq!(st_done["opened"], json!(false));
    assert!(
        bridge.lock_state().ui_commands.iter().any(|cmd| matches!(
            cmd,
            UiCommand::CloseModal {
                modal_id,
                reason
            } if modal_id.as_deref() == Some("kylver.polkit") && reason.as_deref() == Some("apply")
        )),
        "expected CloseModal(apply) when final queued prompt succeeds"
    );
}

#[test]
fn polkit_multistep_echo_on_promptless_retry_and_clamshell_warning() {
    let bridge = Arc::new(PolkitMockBridge::default());
    bridge.push_prompt(json!({
        "cookie": "cookie-pam",
        "kind": { "kind": "polkit" },
        "action_id": "org.freedesktop.policykit.exec",
        "message": "Authenticate with fingerprint or OTP",
        "icon_name": "security-high",
        "identities": [
            { "kind": "unix-user", "uid": 1000, "username": "alice" },
            { "kind": "unix-user", "uid": 0, "username": "root" }
        ],
        "selected_identity": "alice",
        "status": { "state": "authenticating" },
        "echo_on": false,
        "info_message": "Place your right index finger on the reader",
        "session_active": true,
    }));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let open_ctx = ModalCtx {
        lid_closed: true,
        ..default_modal_ctx(false)
    };
    let _ = mgr
        .on_modal_open("kylver.polkit", json!({}), &open_ctx)
        .expect("open fprint");

    // Prompt-less fingerprint wait hides password input, shows info + clamshell notice,
    // and keeps identity switching active.
    let closed_tree = mgr
        .render_modal("kylver.polkit", &open_ctx)
        .expect("render clamshell");
    assert!(find_node_by_key(&closed_tree, "polkit-info-banner").is_some());
    assert!(find_node_by_key(&closed_tree, "polkit-clamshell-banner").is_some());
    assert!(find_node_by_key(&closed_tree, "polkit-password-field").is_none());
    assert!(find_node_by_key(&closed_tree, "polkit-submit-btn").is_none());
    let mut closed_texts = Vec::new();
    collect_all_strings(&closed_tree, &mut closed_texts);
    assert!(
        closed_texts
            .iter()
            .any(|t| t.contains("Laptop lid is closed")),
        "{closed_texts:?}"
    );

    // Lid open suppresses clamshell warning.
    let lid_open_tree = mgr
        .render_modal("kylver.polkit", &default_modal_ctx(false))
        .expect("render lid open");
    assert!(find_node_by_key(&lid_open_tree, "polkit-info-banner").is_some());
    assert!(find_node_by_key(&lid_open_tree, "polkit-clamshell-banner").is_none());

    // Identity switch works even while waiting passively for fingerprint.
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Tab" })));
    let after_tab = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state after tab");
    assert_eq!(after_tab["selected_identity"], json!("root"));

    // Prompt-less timeout shows Try again button which calls shell.polkit.retry.
    mgr.deliver_event(
        "polkit.changed",
        json!({
            "cookie": "cookie-pam",
            "kind": { "kind": "polkit" },
            "action_id": "org.freedesktop.policykit.exec",
            "message": "Authenticate with fingerprint or OTP",
            "identities": [
                { "kind": "unix-user", "uid": 1000, "username": "alice" },
                { "kind": "unix-user", "uid": 0, "username": "root" }
            ],
            "selected_identity": "root",
            "status": { "state": "error", "message": "Verification timed out" },
            "echo_on": false,
            "info_message": "Place your right index finger on the reader",
            "session_active": false,
        }),
    );
    let retry_tree = mgr
        .render_modal("kylver.polkit", &default_modal_ctx(false))
        .expect("render retry");
    assert!(find_node_by_key(&retry_tree, "polkit-retry-btn").is_some());
    mgr.on_action("kylver.polkit", "retry", Value::Null)
        .expect("retry action");
    assert!(
        bridge
            .lock_state()
            .calls
            .iter()
            .any(|(d, m, p)| { *d == ServiceDomain::Polkit && m == "retry" && p == "cookie-pam" })
    );

    // Transition to password prompt -> needs-input echo-on OTP prompt renders visible text.
    mgr.deliver_event(
        "polkit.changed",
        json!({
            "cookie": "cookie-pam",
            "kind": { "kind": "polkit" },
            "action_id": "org.freedesktop.policykit.exec",
            "message": "Authenticate with fingerprint or OTP",
            "identities": [{ "kind": "unix-user", "uid": 0, "username": "root" }],
            "selected_identity": "root",
            "status": { "state": "awaiting-input" },
            "prompt_text": "Password:",
            "echo_on": false,
            "session_active": true,
        }),
    );
    bridge.push_submit_outcome(json!({
        "ok": false,
        "outcome": "needs-input",
        "prompt_text": "Verification code:",
        "echo_on": true,
        "info_message": "Enter OTP",
        "error_message": "Check authenticator app",
    }));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "p", "text": "p" })));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Enter" })));
    let st_otp = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state otp");
    assert_eq!(st_otp["echo_on"], json!(true));
    assert_eq!(st_otp["password_len"], json!(0));
    assert_eq!(st_otp["info_message"], json!("Enter OTP"));
    assert_eq!(st_otp["error_text"], json!("Check authenticator app"));

    for ch in "123456".chars() {
        assert!(mgr.on_modal_key(
            "kylver.polkit",
            json!({ "key": "1", "text": ch.to_string() })
        ));
    }
    let otp_tree = mgr
        .render_modal("kylver.polkit", &default_modal_ctx(false))
        .expect("render otp");
    let mut otp_texts = Vec::new();
    collect_all_strings(&otp_tree, &mut otp_texts);
    assert!(
        otp_texts.contains(&"Verification code".to_owned()),
        "{otp_texts:?}"
    );
    assert!(otp_texts.contains(&"123456".to_owned()), "{otp_texts:?}");
    let ipc_otp = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("ipc otp");
    assert!(!ipc_otp.to_string().contains("123456"));
}

#[derive(Default)]
struct RetryFailBridge {
    inner: PolkitMockBridge,
}

impl HostBridge for RetryFailBridge {
    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.inner.ui_command(ext_id, command)
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        if domain == ServiceDomain::Polkit && method == "retry" {
            return Ok(Value::Bool(false));
        }
        if domain == ServiceDomain::Polkit
            && method == "unlock_drive"
            && params
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                == Some("/dev/fail")
        {
            return Err(kylver_luau::HostError::OperationFailed(
                "host\u{202e} boom\u{200b}".to_owned(),
            ));
        }
        self.inner.service_call(ext_id, domain, method, params)
    }
}

#[test]
fn polkit_sanitizes_bidi_preserves_prompt_on_failure_and_handles_retry_false() {
    let bridge = Arc::new(RetryFailBridge::default());
    bridge.inner.push_prompt(json!({
        "cookie": "cookie-sanitize",
        "kind": { "kind": "polkit" },
        "action_id": "org.freedesktop.policykit.exec",
        "message": "Run psql as postgres",
        "identities": [{ "kind": "unix-user", "uid": 1000, "username": "alice" }],
        "selected_identity": "alice",
        "details": {
            "command_line": "/usr/bin/psql\u{202e} -U postgres",
            "user": "postgres",
            "extra\u{202e}_key\u{200b}": "extra\u{2066}_val",
        },
        "requester": { "id": "claude\u{200b}-code", "name": "Claude\u{2066} Code" },
        "expected_reason": "Inspect\u{202e} schema\u{200b} safely\u{2028}!",
        "status": { "state": "authenticating" },
        "info_message": "Place your finger on the reader",
        "session_active": true,
    }));
    let bridge_clone = Arc::clone(&bridge);
    let mut mgr = ExtensionManager::with_dirs(bridge_clone, Some(bundled_extensions_dir()), None);
    assert!(mgr.discover_and_load().is_empty());

    let ctx = ModalCtx {
        lid_closed: true,
        ..default_modal_ctx(false)
    };
    let _ = mgr
        .on_modal_open("kylver.polkit", json!({}), &ctx)
        .expect("open");
    let st = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state");
    assert_eq!(st["requester_name"], json!("Claude Code"));
    assert_eq!(st["expected_reason"], json!("Inspect schema safely!"));

    mgr.on_action("kylver.polkit", "toggle_details", Value::Null)
        .expect("toggle details");
    let tree = mgr.render_modal("kylver.polkit", &ctx).expect("render");
    let mut texts = Vec::new();
    collect_all_strings(&tree, &mut texts);
    assert!(texts.contains(&"Reported reason:".to_owned()), "{texts:?}");
    assert!(
        texts.contains(&"Authorize Claude Code to run command as postgres".to_owned()),
        "{texts:?}"
    );
    assert!(
        texts.contains(&"/usr/bin/psql -U postgres".to_owned()),
        "{texts:?}"
    );
    assert!(texts.contains(&"extra_key:".to_owned()), "{texts:?}");
    assert!(texts.contains(&"extra_val".to_owned()), "{texts:?}");
    for bad_ch in ['\u{202e}', '\u{200b}', '\u{2066}', '\u{2028}'] {
        assert!(
            texts.iter().all(|t| !t.contains(bad_ch)),
            "unsanitized char {bad_ch:?} leaked into {texts:?}"
        );
    }
    assert!(
        texts.iter().any(
            |t| t.contains("Open the lid to use the fingerprint reader.")
                && !t.contains("switch account")
        ),
        "single-identity clamshell banner must omit switch account: {texts:?}"
    );
    let reason_banner =
        find_node_by_key(&tree, "polkit-reason-banner").expect("reason banner node");
    let ViewNode::Row { props, .. } = reason_banner else {
        panic!("expected Row for polkit-reason-banner");
    };
    assert_eq!(
        props.events.a11y_label.as_deref(),
        Some("Reported reason: Inspect schema safely!")
    );

    // retry returning false sets fallback error instead of clearing error_text.
    mgr.deliver_event(
        "polkit.changed",
        json!({
            "cookie": "cookie-sanitize",
            "kind": { "kind": "polkit" },
            "identities": [{ "kind": "unix-user", "uid": 1000, "username": "alice" }],
            "selected_identity": "alice",
            "status": { "state": "error", "message": "Timed out" },
            "info_message": "Place your finger on the reader",
            "session_active": false,
        }),
    );
    mgr.on_action("kylver.polkit", "retry", Value::Null)
        .expect("retry action");
    let after_retry = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state after retry");
    assert_eq!(
        after_retry["error_text"],
        json!("Failed to restart authentication.")
    );
    assert_eq!(after_retry["authenticating"], json!(false));

    // Once a prompt has been received, failure keeps the password field visible even with info_message.
    mgr.deliver_event(
        "polkit.changed",
        json!({
            "cookie": "cookie-sanitize",
            "kind": { "kind": "polkit" },
            "identities": [{ "kind": "unix-user", "uid": 1000, "username": "alice" }],
            "selected_identity": "alice",
            "status": { "state": "awaiting-input" },
            "prompt_text": "Password:",
            "info_message": "Enter password then code",
            "session_active": true,
        }),
    );
    for (outcome, expected_err) in [
        (
            json!({ "ok": false, "error": "Bad\u{202e} password\u{200b}" }),
            "Bad password",
        ),
        (
            json!({ "ok": false, "message": "Denied\u{2066} now\u{2028}!" }),
            "Denied now!",
        ),
        (
            Value::String("Plain\u{202e} failure".to_owned()),
            "Plain failure",
        ),
        (
            json!({ "ok": false, "error": "\u{202e}\u{200b}" }),
            "Authentication failed. Try again.",
        ),
    ] {
        bridge.inner.push_submit_outcome(outcome);
        assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "a", "text": "s" })));
        mgr.on_action("kylver.polkit", "submit", Value::Null)
            .expect("submit");
        let after_submit = mgr
            .on_ipc("kylver.polkit", "state", Vec::new())
            .expect("state after submit");
        assert_eq!(after_submit["error_text"], json!(expected_err));
    }

    mgr.deliver_event(
        "polkit.changed",
        json!({
            "cookie": "cookie-sanitize",
            "kind": { "kind": "polkit" },
            "identities": [{ "kind": "unix-user", "uid": 1000, "username": "alice" }],
            "selected_identity": "alice",
            "status": { "state": "error", "message": "Wrong password" },
            "info_message": "Enter password then code",
            "session_active": false,
        }),
    );
    let prompted_fail_tree = mgr
        .render_modal("kylver.polkit", &default_modal_ctx(false))
        .expect("render prompted failure");
    assert!(find_node_by_key(&prompted_fail_tree, "polkit-password-field").is_some());
    assert!(find_node_by_key(&prompted_fail_tree, "polkit-retry-btn").is_none());

    // on_open drive_unlock sanitizes device, label, and detail keys.
    let _ = mgr
        .on_modal_open(
            "kylver.polkit",
            json!({
                "mode": "drive_unlock",
                "device": "/dev/sda1\u{202e}",
                "label": "My\u{200b} Vault\u{2066}",
                "details": { "slot\u{202e}": "0\u{200b}" },
            }),
            &ctx,
        )
        .expect("open drive_unlock");
    let drive_st = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("drive state");
    assert_eq!(drive_st["drive_device"], json!("/dev/sda1"));
    assert_eq!(drive_st["drive_label"], json!("My Vault"));
    assert_eq!(drive_st["message"], json!("Unlock My Vault"));
    mgr.on_action("kylver.polkit", "toggle_details", Value::Null)
        .expect("toggle drive details");
    let drive_tree = mgr
        .render_modal("kylver.polkit", &ctx)
        .expect("render drive");
    let mut drive_texts = Vec::new();
    collect_all_strings(&drive_tree, &mut drive_texts);
    assert!(drive_texts.contains(&"slot:".to_owned()), "{drive_texts:?}");
    assert!(drive_texts.contains(&"0".to_owned()), "{drive_texts:?}");

    let _ = mgr
        .on_modal_open(
            "kylver.polkit",
            json!({
                "mode": "drive_unlock",
                "device": "/dev/sda2\u{202e}",
                "label": "\u{202e}\u{200b}",
            }),
            &ctx,
        )
        .expect("open drive_unlock fallback");
    let drive_fb = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("drive fallback state");
    assert_eq!(drive_fb["drive_device"], json!("/dev/sda2"));
    assert_eq!(drive_fb["drive_label"], json!("/dev/sda2"));
    assert_eq!(drive_fb["message"], json!("Unlock /dev/sda2"));

    // on_ipc unlockDrive sanitizes explicit label, fallback device label, and pcall error strings.
    bridge.inner.clear_calls();
    assert_eq!(
        mgr.on_ipc(
            "kylver.polkit",
            "unlockDrive",
            vec![
                json!("/dev/sdb1\u{202e}"),
                json!("Backup\u{202e} Drive\u{200b}")
            ],
        )
        .expect("unlockDrive"),
        json!("ok")
    );
    assert_eq!(
        mgr.on_ipc(
            "kylver.polkit",
            "unlockDrive",
            vec![json!("/dev/sdb2\u{202e}"), json!("\u{202e}")],
        )
        .expect("unlockDrive fallback"),
        json!("ok")
    );
    let err_res = mgr
        .on_ipc(
            "kylver.polkit",
            "unlockDrive",
            vec![json!("/dev/fail"), json!("Fail")],
        )
        .expect("unlockDrive err");
    let err_str = err_res.as_str().expect("error string");
    assert!(
        err_str.starts_with("error: runtime error: host boom"),
        "unexpected error: {err_str:?}"
    );
    assert!(
        !err_str.contains('\u{202e}') && !err_str.contains('\u{200b}'),
        "unsanitized error: {err_str:?}"
    );
    let unlock_labels: Vec<String> = bridge
        .inner
        .lock_state()
        .calls
        .iter()
        .filter(|(d, m, _)| *d == ServiceDomain::Polkit && m == "unlock_drive")
        .filter_map(|(_, _, p)| p.get(1).and_then(Value::as_str).map(str::to_owned))
        .collect();
    assert_eq!(unlock_labels, vec!["Backup Drive", "/dev/sdb2"]);

    // Execute the exact Luau helper slice to verify malformed UTF-8 strips 0x00..=0x1F, 0x7F, and 0x80..=0xFF.
    let src = std::fs::read_to_string(bundled_extensions_dir().join("kylver.polkit/init.luau"))
        .expect("read init.luau");
    let start = src.find("local function trim(").expect("trim start");
    let end = src
        .find("local function utf8_char_len(")
        .expect("utf8_char_len start");
    let helper_src = &src[start..end];
    let lua = mlua::Lua::new();
    let cleaned: String = lua
        .load(format!(
            "{helper_src}\nreturn sanitize_display_text(\"  a\\x01\\x1f b\\x7f\\x80\\x9f\\xfe\\xff~  \")"
        ))
        .eval()
        .expect("eval sanitize_display_text");
    assert_eq!(cleaned, "a b~");
}
