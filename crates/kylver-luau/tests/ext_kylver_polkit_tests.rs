//! Integration tests for the bundled `kylver.polkit` `--!strict` Luau authentication modal.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    EffectSequencePreset, ExtensionManager, HostBridge, HostResult, ModalCtx, ServiceDomain,
    UiCommand, ViewNode,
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
        let mut s = self.lock_state();
        s.calls.push((domain, method.to_owned(), params.clone()));

        if domain != ServiceDomain::Polkit {
            return Ok(json!({ "ok": true }));
        }

        match method {
            "active" => Ok(s.queue.front().cloned().unwrap_or(Value::Null)),
            "queue" => Ok(Value::Array(s.queue.iter().cloned().collect())),
            "snapshot" | "state" | "status" => Ok(json!({
                "registered": true,
                "active": s.queue.front().cloned(),
                "queue": s.queue.iter().cloned().collect::<Vec<_>>(),
            })),
            "select_identity" => {
                if let Some(arr) = params.as_array()
                    && let (Some(cookie), Some(user)) = (
                        arr.first().and_then(Value::as_str),
                        arr.get(1).and_then(Value::as_str),
                    )
                    && let Some(front) = s.queue.front_mut()
                    && front["cookie"].as_str() == Some(cookie)
                {
                    front["selected_identity"] = Value::String(user.to_owned());
                    return Ok(Value::Bool(true));
                }
                Ok(Value::Bool(false))
            }
            "cancel" => {
                let cookie = params.as_str().map(str::to_owned).or_else(|| {
                    s.queue
                        .front()
                        .and_then(|p| p["cookie"].as_str())
                        .map(str::to_owned)
                });
                if let Some(c) = cookie
                    && let Some(pos) = s
                        .queue
                        .iter()
                        .position(|p| p["cookie"].as_str() == Some(&c))
                {
                    s.queue.remove(pos);
                    return Ok(Value::Bool(true));
                }
                Ok(Value::Bool(false))
            }
            "submit" | "respond" => {
                let outcome = s
                    .submit_outcomes
                    .pop_front()
                    .unwrap_or_else(|| json!({ "ok": true, "outcome": "succeeded" }));
                if outcome["ok"].as_bool() == Some(true)
                    || outcome["outcome"].as_str() == Some("succeeded")
                {
                    let _ = s.queue.pop_front();
                }
                Ok(outcome)
            }
            "unlock_drive" => {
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
                s.queue.push_back(json!({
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
                Ok(Value::String(cookie))
            }
            _ => Ok(Value::Null),
        }
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<PolkitMockBridge>) -> ExtensionManager {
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
    assert_eq!(spec.width, Some(420.0));

    let ctx = default_modal_ctx(false);
    let open = mgr
        .on_modal_open("kylver.polkit", json!({}), &ctx)
        .expect("on_modal_open");
    assert!(!open.cancel);

    // Type a secret password and verify ViewNode tree NEVER contains plaintext.
    let secret = "S3cr3t!Pass";
    for ch in secret.chars() {
        assert!(mgr.on_modal_key(
            "kylver.polkit",
            json!({ "key": "a", "text": ch.to_string() })
        ));
    }

    let rendered = mgr
        .render_modal("kylver.polkit", &ctx)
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

    // Check effect_sequence shake when reduce_motion = false
    let tree_shake = mgr
        .render_modal("kylver.polkit", &default_modal_ctx(false))
        .expect("render with shake");
    let pw_field =
        find_node_by_key(&tree_shake, "polkit-password-field").expect("polkit-password-field node");
    let ViewNode::Row { props, .. } = pw_field else {
        panic!("expected Row for polkit-password-field");
    };
    let seq = props
        .style
        .effect_sequence
        .expect("expected shake effect_sequence on error");
    assert_eq!(seq.preset, EffectSequencePreset::Shake);
    assert_eq!(seq.amplitude, Some(8.0));
    assert_eq!(seq.trigger, Some(1));

    // Check reduce_motion = true suppresses shake effect
    let tree_reduced = mgr
        .render_modal("kylver.polkit", &default_modal_ctx(true))
        .expect("render with reduce_motion");
    let pw_field_reduced = find_node_by_key(&tree_reduced, "polkit-password-field")
        .expect("polkit-password-field node");
    let ViewNode::Row { props, .. } = pw_field_reduced else {
        panic!("expected Row for polkit-password-field");
    };
    assert!(
        props.style.effect_sequence.is_none(),
        "reduce_motion must suppress shake effect_sequence"
    );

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

    // 1. Before opening, polkit.changed event must do ZERO host calls and return empty notified list.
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

    // 2. Open modal -> adopts cookie-q1; details collapsed by default.
    let _ = mgr
        .on_modal_open("kylver.polkit", json!({}), &ctx)
        .expect("open");
    let collapsed = mgr
        .render_modal("kylver.polkit", &ctx)
        .expect("render collapsed");
    assert!(find_node_by_key(&collapsed, "polkit-details-panel").is_none());

    // Toggle details via Ctrl+D -> reveals program, command_line, and vendor metadata.
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "d", "ctrl": true })));
    let expanded = mgr
        .render_modal("kylver.polkit", &ctx)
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
        .render_modal("kylver.polkit", &ctx)
        .expect("render collapsed again");
    assert!(find_node_by_key(&collapsed_again, "polkit-details-panel").is_none());

    // 3. Tab / Shift+Tab cycles identities and calls shell.polkit.select_identity.
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Tab" })));
    let st_after_tab = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state");
    assert_eq!(st_after_tab["selected_identity"], json!("root"));

    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Tab", "shift": true })));
    let st_after_shift_tab = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state");
    assert_eq!(st_after_shift_tab["selected_identity"], json!("alice"));

    // 4. Succeeding first prompt auto-advances to queued second prompt cookie-q2 without closing.
    bridge.push_submit_outcome(json!({ "ok": true, "outcome": "succeeded" }));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "p", "text": "p" })));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Enter" })));

    let st_q2 = mgr
        .on_ipc("kylver.polkit", "state", Vec::new())
        .expect("state q2");
    assert_eq!(st_q2["opened"], json!(true));
    assert_eq!(st_q2["cookie"], json!("cookie-q2"));
    assert_eq!(st_q2["password_len"], json!(0));
    assert_eq!(st_q2["selected_identity"], json!("root"));

    // 5. Succeeding second prompt closes modal cleanly.
    bridge.push_submit_outcome(json!({ "ok": true, "outcome": "succeeded" }));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "q", "text": "q" })));
    assert!(mgr.on_modal_key("kylver.polkit", json!({ "key": "Enter" })));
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
