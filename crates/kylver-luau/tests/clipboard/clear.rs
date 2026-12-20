// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn two_click_clear_preserves_pinned_or_wipes_all_and_disarms_on_escape_typing_or_timer() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("p1", "pinned secret", true),
        text_entry("u1", "temp alpha", false),
        text_entry("u2", "temp beta", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);
    bridge.clear_logs();

    check_escape_disarms(&mut mgr, &bridge, &ctx);

    check_typing_disarms(&mut mgr);

    check_timer_disarms(&mut mgr, &bridge);

    clear_unpinned(&mut mgr, &bridge, &ctx);

    clear_all(&mut mgr, &bridge, &ctx);
}

fn check_escape_disarms(mgr: &mut ExtensionManager, bridge: &ClipboardMockBridge, ctx: &ModalCtx) {
    // 1st click on Clear arms confirmation without calling clipboard.clear yet.
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "clear",
        json!({ "include_pinned": false }),
    ) {
        panic!("clear arm action failed: {err}");
    }
    assert!(
        !bridge
            .service_calls()
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::Clipboard && m == "clear"),
        "1st click on Clear must only arm confirmation"
    );
    let armed_tree = render_modal(mgr, ctx);
    assert_eq!(
        button_label_at_key(&armed_tree, "clipboard-clear-btn"),
        Some("Confirm Clear?")
    );
    assert_eq!(
        button_label_at_key(&armed_tree, "clipboard-clear-all-btn"),
        Some("Clear All")
    );
    let timers_after_arm = bridge.scheduled_timers();
    assert_eq!(
        timers_after_arm.len(),
        1,
        "arming clear must schedule disarm timer"
    );
    let first_timer_id = timers_after_arm[0].0.clone();

    // Escape disarms confirmation and cancels the disarm timer without closing the modal.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Escape" })));
    assert!(
        bridge.cancelled_timers().contains(&first_timer_id),
        "Escape disarm must cancel active disarm timer"
    );
    assert!(
        bridge.ui_commands().is_empty(),
        "Escape disarm must NOT close the modal"
    );
    assert_eq!(
        ipc_status(mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );
}

fn check_typing_disarms(mgr: &mut ExtensionManager) {
    // Arm again, then typing a character must disarm confirmation.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", json!({})) {
        panic!("clear arm failed: {err}");
    }
    assert_eq!(
        ipc_status(mgr, "kylver.clipboard")["clear_confirm"],
        json!(true)
    );
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "t", "text": "t" })));
    assert_eq!(
        ipc_status(mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );
    assert_eq!(ipc_status(mgr, "kylver.clipboard")["query"], json!("t"));
    // Clear query for next steps.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Escape" })));
}

fn check_timer_disarms(mgr: &mut ExtensionManager, bridge: &ClipboardMockBridge) {
    // Arm again, then firing disarm timer event disarms confirmation cleanly.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", json!({})) {
        panic!("clear arm failed: {err}");
    }
    let Some((timer_id, _)) = bridge.scheduled_timers().last().cloned() else {
        panic!("expected scheduled disarm timer");
    };
    let notified = mgr.deliver_event("clipboard.clear_disarm", json!({ "timer_id": timer_id }));
    assert!(notified.iter().any(|id| id == "kylver.clipboard"));
    assert_eq!(
        ipc_status(mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );
}

fn clear_unpinned(mgr: &mut ExtensionManager, bridge: &ClipboardMockBridge, ctx: &ModalCtx) {
    // 2-click Clear (preserve pinned): calls clear({ include_pinned: false }) and keeps p1.
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "clear",
        json!({ "include_pinned": false }),
    ) {
        panic!("clear arm failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "clear",
        json!({ "include_pinned": false }),
    ) {
        panic!("clear confirm failed: {err}");
    }
    assert!(
        bridge.service_calls().iter().any(|(d, m, p)| {
            *d == ServiceDomain::Clipboard
                && m == "clear"
                && p == &json!({ "include_pinned": false })
        }),
        "2-click Clear must call shell.clipboard.clear(false)"
    );
    let after_unpinned_clear = render_modal(mgr, ctx);
    assert_eq!(
        rendered_row_ids(&after_unpinned_clear),
        vec!["p1"],
        "clear(false) must preserve pinned entry p1"
    );
}

fn clear_all(mgr: &mut ExtensionManager, bridge: &ClipboardMockBridge, ctx: &ModalCtx) {
    // 2-click Clear All (wipes pinned too): click Clear -> click Clear All.
    bridge.clear_logs();
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "clear",
        json!({ "include_pinned": false }),
    ) {
        panic!("clear arm failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear_all", Value::Null) {
        panic!("clear_all confirm failed: {err}");
    }
    assert!(
        bridge.service_calls().iter().any(|(d, m, p)| {
            *d == ServiceDomain::Clipboard
                && m == "clear"
                && p == &json!({ "include_pinned": true })
        }),
        "Clear All must call shell.clipboard.clear(true)"
    );
    let after_wipe = render_modal(mgr, ctx);
    assert!(rendered_row_ids(&after_wipe).is_empty());
    assert_eq!(
        text_at_key(&after_wipe, "clipboard-empty-label"),
        Some("Clipboard history is empty")
    );
}

#[test]
fn stale_clear_disarm_timer_does_not_disarm_rearmed_confirmation_and_wheel_disarms() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("w1", "alpha", false),
        text_entry("w2", "beta", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let _ctx = open_modal(&mut mgr);

    // 1. Arm clear -> capture timer_1.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear arm 1 failed: {err}");
    }
    let Some((timer_1, _)) = bridge.scheduled_timers().last().cloned() else {
        panic!("expected timer_1");
    };
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(true)
    );

    // 2. Scroll wheel disarms clear_confirm and cancels timer_1.
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "list_wheel",
        json!({ "step_y": -1, "direction": "down" }),
    ) {
        panic!("list_wheel failed: {err}");
    }
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(false),
        "list_wheel must disarm clear_confirm"
    );
    assert!(
        bridge.cancelled_timers().contains(&timer_1),
        "list_wheel disarm must cancel timer_1"
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["selected"],
        json!(2)
    );

    // 3. Re-arm clear -> capture timer_2.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear arm 2 failed: {err}");
    }
    let Some((timer_2, _)) = bridge.scheduled_timers().last().cloned() else {
        panic!("expected timer_2");
    };
    assert_ne!(timer_1, timer_2);
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(true)
    );

    // 4. Stale timer_1 delivery must be ignored and must NOT disarm active confirmation!
    let stale_notified =
        mgr.deliver_event("clipboard.clear_disarm", json!({ "timer_id": timer_1 }));
    assert!(
        !stale_notified.iter().any(|id| id == "kylver.clipboard"),
        "stale timer_1 must be ignored"
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(true),
        "stale timer_1 must NOT disarm active clear_confirm"
    );

    check_active_and_duplicate_timer(&mut mgr, timer_2);
}

fn check_active_and_duplicate_timer(mgr: &mut ExtensionManager, timer_2: String) {
    // 5. Active timer_2 disarms cleanly; duplicate delivery of timer_2 is ignored.
    let active_notified = mgr.deliver_event(
        "clipboard.clear_disarm",
        json!({ "timer_id": timer_2.clone() }),
    );
    assert!(active_notified.iter().any(|id| id == "kylver.clipboard"));
    assert_eq!(
        ipc_status(mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );
    let dup_notified = mgr.deliver_event("clipboard.clear_disarm", json!({ "timer_id": timer_2 }));
    assert!(
        !dup_notified.iter().any(|id| id == "kylver.clipboard"),
        "duplicate timer_2 delivery must be ignored"
    );
}
