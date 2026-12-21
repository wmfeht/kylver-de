// SPDX-License-Identifier: MIT

use super::*;

fn setup_notifications() -> (ExtensionManager, Arc<RealisticMockHostBridge>) {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(host.clone());
    assert!(mgr.discover_and_load().is_empty());
    (mgr, host)
}

fn bar_ctx(monitor: &str, panel_open: bool) -> MonitorCtx {
    MonitorCtx {
        monitor_name: monitor.to_owned(),
        panel_open,
        ..MonitorCtx::default()
    }
}

fn panel_ctx() -> PanelCtx {
    PanelCtx {
        monitor_name: "DP-1".to_owned(),
        ..PanelCtx::default()
    }
}

fn calls(host: &RealisticMockHostBridge) -> Vec<String> {
    host.lock_state()
        .notification_calls
        .iter()
        .filter(|(ext, _)| ext == "kylver.notifications")
        .map(|(_, action)| action.clone())
        .collect()
}

#[test]
fn opening_panel_preserves_unread_and_allows_filtering_and_per_item_read() {
    let (mut mgr, host) = setup_notifications();

    mgr.dispatch_action(
        "kylver.notifications",
        "toggle_panel",
        json!({ "monitor": "DP-1" }),
    )
    .expect("open panel");
    assert!(
        !calls(&host).iter().any(|c| c == "mark_all_read"),
        "opening panel must not call mark_all_read: {:?}",
        calls(&host)
    );
    assert_eq!(host.lock_state().unread_count, 2);

    let bar = mgr
        .render_bar("kylver.notifications", &bar_ctx("DP-1", true))
        .expect("bar");
    assert!(texts_in(&bar).contains(&"2"));

    mgr.dispatch_action(
        "kylver.notifications",
        "set_view_mode",
        json!({ "value": "unread" }),
    )
    .expect("set unread filter");
    let panel = mgr
        .render_panel("kylver.notifications", &panel_ctx())
        .expect("panel");
    let panel_texts = texts_in(&panel);
    assert!(panel_texts.contains(&"Build succeeded"));
    assert!(panel_texts.contains(&"Low disk space"));
    assert!(panel_texts.contains(&"Mark all read"));

    mgr.dispatch_action(
        "kylver.notifications",
        "invoke_notification",
        json!({ "id": 101 }),
    )
    .expect("invoke 101");
    assert_eq!(host.lock_state().unread_count, 1);
    assert!(calls(&host).iter().any(|c| c == "mark_read:101"));

    let bar_after = mgr
        .render_bar("kylver.notifications", &bar_ctx("DP-1", true))
        .expect("bar after invoke");
    assert!(texts_in(&bar_after).contains(&"1"));

    let panel_after = mgr
        .render_panel("kylver.notifications", &panel_ctx())
        .expect("panel after invoke");
    let texts_after = texts_in(&panel_after);
    assert!(!texts_after.contains(&"Build succeeded"));
    assert!(texts_after.contains(&"Low disk space"));

    mgr.dispatch_action("kylver.notifications", "mark_all_read", Value::Null)
        .expect("mark all read");
    assert_eq!(host.lock_state().unread_count, 0);
    let panel_empty = mgr
        .render_panel("kylver.notifications", &panel_ctx())
        .expect("panel after mark_all_read");
    let empty_texts = texts_in(&panel_empty);
    assert!(empty_texts.contains(&"No unread notifications"));
    assert!(!empty_texts.contains(&"Mark all read"));
    let bar_empty = mgr
        .render_bar("kylver.notifications", &bar_ctx("DP-1", true))
        .expect("bar after mark_all_read");
    assert!(!texts_in(&bar_empty).contains(&"1"));
    assert!(!texts_in(&bar_empty).contains(&"2"));
}

#[test]
fn invoke_action_marks_only_target_notification_read() {
    let (mut mgr, host) = setup_notifications();

    mgr.dispatch_action(
        "kylver.notifications",
        "toggle_panel",
        json!({ "monitor": "DP-1" }),
    )
    .expect("open panel");
    mgr.dispatch_action(
        "kylver.notifications",
        "invoke_action",
        json!({ "id": 101, "key": "reply" }),
    )
    .expect("invoke action");

    assert!(calls(&host).iter().any(|c| c == "mark_read:101"));
    assert_eq!(host.lock_state().unread_count, 1);
    assert_eq!(host.lock_state().history[0]["read"].as_bool(), Some(true));
    assert_eq!(host.lock_state().history[1]["read"].as_bool(), Some(false));
}

#[test]
fn closing_panel_via_toggle_escape_and_click_outside_marks_viewed_read() {
    // Bar toggle close
    let (mut mgr, host) = setup_notifications();
    mgr.dispatch_action(
        "kylver.notifications",
        "toggle_panel",
        json!({ "monitor": "DP-1" }),
    )
    .expect("open");
    assert_eq!(host.lock_state().unread_count, 2);
    // Stale bar render reporting panel_open = false before host update must not close early.
    let _ = mgr.render_bar("kylver.notifications", &bar_ctx("DP-1", false));
    assert_eq!(host.lock_state().unread_count, 2);
    // Close via bar toggle.
    mgr.dispatch_action(
        "kylver.notifications",
        "toggle_panel",
        json!({ "monitor": "DP-1" }),
    )
    .expect("close");
    assert_eq!(host.lock_state().unread_count, 0);
    let recorded = calls(&host);
    assert_eq!(
        recorded
            .iter()
            .filter(|c| c.starts_with("mark_read_ids:"))
            .count(),
        1,
        "closing panel must batch viewed IDs into one mark_read_ids call: {recorded:?}"
    );
    assert!(
        !recorded.iter().any(|c| c.starts_with("mark_read:")),
        "closing panel must not emit per-item mark_read calls: {recorded:?}"
    );

    // Escape close
    let (mut mgr, host) = setup_notifications();
    mgr.dispatch_action(
        "kylver.notifications",
        "toggle_panel",
        json!({ "monitor": "DP-1" }),
    )
    .expect("open");
    assert_eq!(host.lock_state().unread_count, 2);
    mgr.dispatch_action(
        "kylver.notifications",
        "panel_key",
        json!({ "key": "Escape" }),
    )
    .expect("escape");
    assert_eq!(host.lock_state().unread_count, 0);

    // Click-outside close (host flips monitor_ctx.panel_open true -> false)
    let (mut mgr, host) = setup_notifications();
    let _ = mgr.render_bar("kylver.notifications", &bar_ctx("DP-1", true));
    let _ = mgr.render_panel("kylver.notifications", &panel_ctx());
    assert_eq!(host.lock_state().unread_count, 2);
    // Secondary monitor still reporting false must not close DP-1's panel.
    let _ = mgr.render_bar("kylver.notifications", &bar_ctx("DP-2", false));
    assert_eq!(host.lock_state().unread_count, 2);
    let _ = mgr.render_bar("kylver.notifications", &bar_ctx("DP-1", false));
    assert_eq!(host.lock_state().unread_count, 0);
}

#[test]
fn notification_arriving_unseen_at_close_stays_unread() {
    let (mut mgr, host) = setup_notifications();
    let _ = mgr.render_bar("kylver.notifications", &bar_ctx("DP-1", true));
    let _ = mgr.render_panel("kylver.notifications", &panel_ctx());

    let new_item = json!({
        "id": 103,
        "app_name": "Chat",
        "summary": "Just arrived",
        "body_plain": "Unread while closing",
        "urgency": "normal",
        "actions": [],
        "created_at_ms": 1_765_350_100_000_u64,
        "silenced": false,
        "read": false,
        "is_active": true
    });
    let mut history_after = host.lock_state().history.clone();
    history_after.push(new_item.clone());
    {
        let mut st = host.lock_state();
        st.history = history_after.clone();
        st.unread_count = 3;
    }
    let _ = mgr.deliver_event(
        "notifications.changed",
        json!({
            "unread_count": 3,
            "history": history_after,
        }),
    );

    // Close without rendering item 103 in the open panel.
    let _ = mgr.render_bar("kylver.notifications", &bar_ctx("DP-1", false));
    let st = host.lock_state();
    assert_eq!(st.unread_count, 1);
    assert_eq!(st.history[0]["read"].as_bool(), Some(true));
    assert_eq!(st.history[1]["read"].as_bool(), Some(true));
    assert_eq!(st.history[2]["read"].as_bool(), Some(false));
}

#[test]
fn mark_read_action_and_ipc_dismiss_mark_only_target_read() {
    let (mut mgr, host) = setup_notifications();

    mgr.dispatch_action("kylver.notifications", "mark_read", json!({ "id": 102 }))
        .expect("mark_read action");
    assert!(calls(&host).iter().any(|c| c == "mark_read:102"));
    assert_eq!(host.lock_state().unread_count, 1);
    assert_eq!(host.lock_state().history[0]["read"].as_bool(), Some(false));
    assert_eq!(host.lock_state().history[1]["read"].as_bool(), Some(true));

    let miss = mgr
        .on_ipc("kylver.notifications", "dismiss", vec![json!(999)])
        .expect("dismiss missing");
    assert_eq!(miss["dismissed"], json!(false));
    assert_eq!(host.lock_state().unread_count, 1);

    let hit = mgr
        .on_ipc("kylver.notifications", "dismiss", vec![json!(101)])
        .expect("dismiss active");
    assert_eq!(hit["dismissed"], json!(true));
    assert!(calls(&host).iter().any(|c| c == "mark_read:101"));
    assert_eq!(host.lock_state().unread_count, 0);
}
