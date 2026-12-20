// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn check_monitor_specific_close(
    mgr: &mut ExtensionManager,
    bridge: &MediaMockBridge,
) -> Instant {
    // Direct render_panel open calls refresh_position() and starts 1s interpolation timer.
    let _ = mgr.render_panel(EXT_ID, &dp1_panel());
    assert_eq!(
        bridge.count_media_call("refresh_position"),
        1,
        "opening panel via direct render_panel must call shell.media.refresh_position()"
    );
    let t1 = Instant::now() + Duration::from_millis(1_100);
    let fired = mgr.tick_timers(t1);
    assert_eq!(
        fired,
        vec![EXT_ID.to_owned()],
        "expected 1s interpolation timer to fire while panel is open & playing"
    );

    // Multi-monitor safety: rendering DP-2 (panel_open = false) MUST NOT stop DP-1's timer.
    let dp2_closed = MonitorCtx {
        monitor_name: "DP-2".to_owned(),
        panel_open: false,
        ..MonitorCtx::default()
    };
    let _ = mgr.render_bar(EXT_ID, &dp2_closed);
    let t2 = t1 + Duration::from_millis(1_100);
    assert_eq!(
        mgr.tick_timers(t2),
        vec![EXT_ID.to_owned()],
        "other monitor bar render must NOT cancel open panel timer"
    );

    // Backdrop / external close on DP-1 (render_bar("DP-1", panel_open = false)) cancels timer!
    //    Verifies NO synthetic "primary" key leaked into panel_open_by_monitor.
    let dp1_closed = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        panel_open: false,
        ..MonitorCtx::default()
    };
    let _ = mgr.render_bar(EXT_ID, &dp1_closed);
    let t3 = t2 + Duration::from_secs(10);
    assert!(
        mgr.tick_timers(t3).is_empty(),
        "backdrop close on DP-1 must cancel interpolation timer immediately"
    );
    assert_eq!(
        ipc_ok(mgr, "media", "status", vec![])["panel_open"],
        json!(false)
    );
    t3
}

pub(super) fn close_with_escape_and_toggle(
    mgr: &mut ExtensionManager,
    bridge: &MediaMockBridge,
    t3: Instant,
) -> Instant {
    // Open via toggle_panel (no monitor arg), render_panel on DP-1, then close via panel_key Escape.
    bridge.clear_calls();
    dispatch_ok(mgr, "toggle_panel", json!({}));
    assert_eq!(bridge.count_media_call("refresh_position"), 1);
    let _ = mgr.render_panel(EXT_ID, &dp1_panel());
    assert_eq!(
        mgr.tick_timers(t3 + Duration::from_millis(1_100)),
        vec![EXT_ID.to_owned()]
    );
    dispatch_ok(mgr, "panel_key", json!({ "key": "Escape" }));
    assert!(
        mgr.tick_timers(t3 + Duration::from_secs(10)).is_empty(),
        "Escape key must cancel interpolation timer immediately"
    );

    // Open via toggle_panel -> close via toggle_panel (`visible: false`).
    //    First sync host mock panel_visible = false (since Escape called close_panel).
    assert!(!bridge.lock_state().panel_visible);
    dispatch_ok(mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    assert!(bridge.lock_state().panel_visible);
    let t4 = t3 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t4), vec![EXT_ID.to_owned()]);
    dispatch_ok(mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    assert!(!bridge.lock_state().panel_visible);
    assert!(
        mgr.tick_timers(t4 + Duration::from_secs(10)).is_empty(),
        "toggle_panel close must cancel interpolation timer immediately"
    );
    t4
}

pub(super) fn pause_resume_and_remove_length(
    mgr: &mut ExtensionManager,
    bridge: &MediaMockBridge,
    t4: Instant,
) -> Instant {
    // Open panel on playing track, then pause -> timer MUST cancel immediately!
    dispatch_ok(mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    let t5 = t4 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t5), vec![EXT_ID.to_owned()]);
    {
        let mut s = bridge.lock_state();
        s.players[0].playback_status = "paused".to_owned();
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    assert!(
        mgr.tick_timers(t5 + Duration::from_secs(10)).is_empty(),
        "pausing playback must cancel interpolation timer immediately"
    );

    // Stale timer tick delivered after cancel is ignored cleanly (returns empty notified list).
    let stale_notified = mgr.deliver_event(
        "media.position_tick",
        json!({ "timer_id": "stale-timer-999" }),
    );
    assert!(
        stale_notified.is_empty(),
        "stale timer tick must be ignored, got {stale_notified:?}"
    );

    // Resuming playback while panel is still open restarts timer; switching to no-length stream cancels it!
    {
        let mut s = bridge.lock_state();
        s.players[0].playback_status = "playing".to_owned();
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let t6 = t5 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t6), vec![EXT_ID.to_owned()]);

    {
        let mut s = bridge.lock_state();
        s.players[0].length_us = None;
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    assert!(
        mgr.tick_timers(t6 + Duration::from_secs(10)).is_empty(),
        "no-length track must cancel interpolation timer immediately"
    );
    t6
}

pub(super) fn restore_length_then_close_and_disable(
    mgr: &mut ExtensionManager,
    bridge: &MediaMockBridge,
    t6: Instant,
) {
    // Restore length_us and test IPC close & destroy (`set_enabled(false)`) timer cancellation.
    {
        let mut s = bridge.lock_state();
        s.players[0].length_us = Some(243_000_000);
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let t7 = t6 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t7), vec![EXT_ID.to_owned()]);

    let close_res = ipc_ok(mgr, "media", "close", vec![]);
    assert_eq!(close_res["open"], json!(false));
    assert!(
        mgr.tick_timers(t7 + Duration::from_secs(10)).is_empty(),
        "IPC close must cancel interpolation timer immediately"
    );

    let open_res = ipc_ok(mgr, "kylver.media", "open", vec![]);
    assert_eq!(open_res["open"], json!(true));
    let t8 = t7 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t8), vec![EXT_ID.to_owned()]);

    if let Err(err) = mgr.set_enabled(EXT_ID, false) {
        panic!("set_enabled(false) failed: {err}");
    }
    assert!(
        mgr.tick_timers(t8 + Duration::from_secs(10)).is_empty(),
        "destroy via set_enabled(false) must cancel interpolation timer immediately"
    );
}
