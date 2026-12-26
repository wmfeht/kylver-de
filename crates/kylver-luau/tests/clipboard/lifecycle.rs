// SPDX-License-Identifier: MIT

use super::*;

fn call_ipc(mgr: &mut ExtensionManager, target: &str, action: &str, args: Vec<Value>) -> Value {
    match mgr.on_ipc(target, action, args) {
        Ok(v) => v,
        Err(err) => panic!("ipc {target} {action} failed: {err}"),
    }
}

fn dispatch_action(mgr: &mut ExtensionManager, action: &str) {
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", action, Value::Null) {
        panic!("action {action} failed: {err}");
    }
}

fn last_timer_id(bridge: &ClipboardMockBridge, context: &str) -> String {
    match bridge.scheduled_timers().last() {
        Some((id, _)) => id.clone(),
        None => panic!("expected scheduled timer ({context})"),
    }
}

fn has_clear_call(bridge: &ClipboardMockBridge, include_pinned: bool) -> bool {
    let expected = json!({ "include_pinned": include_pinned });
    bridge
        .service_calls()
        .iter()
        .any(|(d, m, p)| *d == ServiceDomain::Clipboard && m == "clear" && p == &expected)
}

#[test]
fn on_close_releases_entries_cancels_timer_and_ipc_targets_work() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("k1", "first", false),
        text_entry("k2", "second", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let _ctx = open_modal(&mut mgr);

    check_close_and_closed_events(&mut mgr, &bridge);
    check_ipc_open_and_edit(&mut mgr, &bridge);
    check_ipc_clear_and_close(&mut mgr, &bridge);

    // Re-open, seed an entry, arm timer, and verify destroy (via set_enabled(false)) cancels timer.
    bridge.set_entries(vec![text_entry("k9", "survive", false)]);
    let _ctx3 = open_modal(&mut mgr);
    dispatch_action(&mut mgr, "clear");
    let destroy_timer_id = last_timer_id(&bridge, "before destroy");
    if let Err(err) = mgr.set_enabled("kylver.clipboard", false) {
        panic!("set_enabled(false) failed: {err}");
    }
    assert!(
        bridge.cancelled_timers().contains(&destroy_timer_id),
        "destroy must cancel any active disarm timer"
    );
}

fn check_close_and_closed_events(mgr: &mut ExtensionManager, bridge: &ClipboardMockBridge) {
    // Arm clear timer, then close modal -> timer cancelled & entry refs released.
    dispatch_action(mgr, "clear");
    let armed_timer_id = last_timer_id(bridge, "disarm timer");
    assert_eq!(ipc_status(mgr, "kylver.clipboard")["count"], json!(2));

    mgr.on_modal_close("kylver.clipboard", "escape");
    assert!(
        bridge.cancelled_timers().contains(&armed_timer_id),
        "on_close must cancel any active disarm timer"
    );
    let closed_status = ipc_status(mgr, "clipboard");
    assert_eq!(closed_status["opened"], json!(false));
    assert_eq!(
        closed_status["count"],
        json!(0),
        "on_close must release entries"
    );
    assert_eq!(
        closed_status["filtered"],
        json!(0),
        "on_close must release filtered entries"
    );

    // Events while closed must NOT retain entries or trigger redraws.
    let notified = mgr.deliver_event(
        "clipboard.changed",
        json!({ "entries": [text_entry("k3", "bg update", false)] }),
    );
    assert!(
        !notified.iter().any(|id| id == "kylver.clipboard"),
        "closed clipboard modal must ignore background clipboard.changed events"
    );
    assert_eq!(ipc_status(mgr, "kylver.clipboard")["count"], json!(0));
}

fn check_ipc_open_and_edit(mgr: &mut ExtensionManager, bridge: &ClipboardMockBridge) {
    // IPC commands via both "kylver.clipboard" and alias "clipboard".
    bridge.clear_logs();
    let open_res = call_ipc(mgr, "clipboard", "open", vec![]);
    assert_eq!(open_res["ok"], json!(true));
    assert!(bridge.ui_commands().iter().any(|cmd| matches!(
        cmd,
        UiCommand::OpenModal { modal_id, .. } if modal_id == "kylver.clipboard"
    )));

    let pin_res = call_ipc(mgr, "kylver.clipboard", "pin", vec![json!("k1")]);
    assert_eq!(pin_res["ok"], json!(true));
    assert_eq!(pin_res["pinned"], json!(true));

    let unpin_res = call_ipc(mgr, "clipboard", "unpin", vec![json!("k1")]);
    assert_eq!(unpin_res["ok"], json!(true));
    assert_eq!(unpin_res["pinned"], json!(false));

    let toggle_res = call_ipc(mgr, "kylver.clipboard", "toggle_pin", vec![json!("k2")]);
    assert_eq!(toggle_res["ok"], json!(true));
    assert_eq!(toggle_res["pinned"], json!(true));

    let del_res = call_ipc(mgr, "clipboard", "delete", vec![json!("k1")]);
    assert_eq!(del_res["ok"], json!(true));
}

fn check_ipc_clear_and_close(mgr: &mut ExtensionManager, bridge: &ClipboardMockBridge) {
    // IPC clear (without 'all') preserves pinned k2.
    let clear_unpinned = call_ipc(mgr, "kylver.clipboard", "clear", vec![]);
    assert_eq!(clear_unpinned["include_pinned"], json!(false));
    assert_eq!(bridge.lock_state().entries.len(), 1);

    // IPC clear all wipes pinned k2 as well.
    let clear_all = call_ipc(mgr, "clipboard", "clear", vec![json!("all")]);
    assert_eq!(clear_all["include_pinned"], json!(true));
    assert!(bridge.lock_state().entries.is_empty());

    let close_res = call_ipc(mgr, "kylver.clipboard", "close", vec![]);
    assert_eq!(close_res["ok"], json!(true));
    assert!(bridge.ui_commands().iter().any(|cmd| matches!(
        cmd,
        UiCommand::CloseModal { modal_id, reason }
            if modal_id.as_deref() == Some("kylver.clipboard") && reason.as_deref() == Some("ipc")
    )));
}

#[test]
fn host_error_on_delete_and_clear_preserves_local_state_and_reports_ipc_failure() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("h1", "keep one", false),
        text_entry("h2", "keep two", false),
    ]));
    {
        let mut s = bridge.lock_state();
        s.fail_delete = true;
        s.fail_clear = true;
    }

    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);

    // Delete via keyboard fails on host -> local entries must remain untouched.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Delete" })));
    assert_eq!(
        rendered_row_ids(&render_modal(&mut mgr, &ctx)),
        vec!["h1", "h2"]
    );

    // IPC delete reports { ok = false } and preserves local entries.
    let del_res = call_ipc(&mut mgr, "kylver.clipboard", "delete", vec![json!("h1")]);
    assert_eq!(del_res["ok"], json!(false));
    assert_eq!(ipc_status(&mut mgr, "kylver.clipboard")["count"], json!(2));

    // 2-click clear fails on host -> local entries must remain untouched.
    dispatch_action(&mut mgr, "clear");
    dispatch_action(&mut mgr, "clear");
    assert_eq!(
        rendered_row_ids(&render_modal(&mut mgr, &ctx)),
        vec!["h1", "h2"]
    );

    // IPC clear reports { ok = false } and preserves local entries.
    let clear_res = call_ipc(&mut mgr, "kylver.clipboard", "clear", vec![json!("all")]);
    assert_eq!(clear_res["ok"], json!(false));
    assert_eq!(ipc_status(&mut mgr, "kylver.clipboard")["count"], json!(2));
}

fn assert_closed_ipc_clear_unpinned(
    mgr: &mut ExtensionManager,
    bridge: &ClipboardMockBridge,
    expected_pinned_id: &str,
) {
    assert_eq!(ipc_status(mgr, "kylver.clipboard")["opened"], json!(false));
    assert_eq!(ipc_status(mgr, "kylver.clipboard")["count"], json!(0));
    bridge.clear_logs();

    let res = call_ipc(mgr, "kylver.clipboard", "clear", vec![]);
    assert_eq!(res["ok"], json!(true));
    assert_eq!(res["include_pinned"], json!(false));
    assert!(
        has_clear_call(bridge, false),
        "closed ipc clear must forward clear(false) to the host"
    );
    let state = bridge.lock_state();
    let remaining: Vec<Option<&str>> = state
        .entries
        .iter()
        .map(|entry| entry.get("id").and_then(Value::as_str))
        .collect();
    assert_eq!(remaining, vec![Some(expected_pinned_id)]);
}

#[test]
fn ipc_clear_while_closed_removes_unpinned_and_preserves_pinned() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("u1", "drop me", false),
        text_entry("p1", "keep me", true),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    assert_closed_ipc_clear_unpinned(&mut mgr, &bridge, "p1");

    bridge.set_entries(vec![
        text_entry("u2", "drop after close", false),
        text_entry("p2", "keep after close", true),
    ]);
    let _ctx = open_modal(&mut mgr);
    mgr.on_modal_close("kylver.clipboard", "escape");
    assert_closed_ipc_clear_unpinned(&mut mgr, &bridge, "p2");
}
