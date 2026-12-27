// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn assert_initial_status(mgr: &mut ExtensionManager) {
    // status via alias "media" and primary "kylver.media".
    let status = ipc_ok(mgr, "media", "status", vec![]);
    assert_eq!(status["ok"], json!(true));
    assert_eq!(status["available"], json!(true));
    assert_eq!(status["active_key"], json!("spotify"));
    assert_eq!(status["title"], json!("Midnight City"));
    assert_eq!(status["playing"], json!(true));
    assert_eq!(status["player_count"], json!(2));
}

pub(super) fn check_transport(mgr: &mut ExtensionManager, bridge: &MediaMockBridge) {
    // play-pause, play, pause, next, previous.
    let pp = ipc_ok(mgr, "media", "play-pause", vec![]);
    assert_eq!(pp["ok"], json!(true));
    assert_eq!(pp["status"]["playing"], json!(false));

    let pl = ipc_ok(mgr, "kylver.media", "play", vec![]);
    assert_eq!(pl["ok"], json!(true));
    assert_eq!(pl["status"]["playing"], json!(true));

    let pa = ipc_ok(mgr, "media", "pause", vec![]);
    assert_eq!(pa["ok"], json!(true));
    assert_eq!(pa["status"]["playing"], json!(false));

    let nx = ipc_ok(mgr, "media", "next", vec![]);
    assert_eq!(nx["ok"], json!(true));
    let pv = ipc_ok(mgr, "media", "previous", vec![]);
    assert_eq!(pv["ok"], json!(true));

    assert_eq!(bridge.count_media_call("play_pause"), 1);
    assert_eq!(bridge.count_media_call("play"), 1);
    assert_eq!(bridge.count_media_call("pause"), 1);
    assert_eq!(bridge.count_media_call("next"), 1);
    assert_eq!(bridge.count_media_call("previous"), 1);
}

pub(super) fn select_player(mgr: &mut ExtensionManager) {
    // select <key> + invalid empty select.
    let bad_sel = ipc_ok(mgr, "media", "select", vec![json!("")]);
    assert_eq!(bad_sel["ok"], json!(false));
    let sel = ipc_ok(mgr, "media", "select", vec![json!("mpv")]);
    assert_eq!(sel["ok"], json!(true));
    assert_eq!(sel["status"]["active_key"], json!("mpv"));
}

pub(super) fn check_seek_validation(mgr: &mut ExtensionManager, bridge: &MediaMockBridge) {
    // seek <seconds>: absolute integer, signed relative integer, and strict rejection of non-integers.
    bridge.clear_calls();
    for invalid in [
        json!(1.5),
        json!("2.5"),
        json!("abc"),
        json!(""),
        Value::Null,
    ] {
        let res = ipc_ok(mgr, "media", "seek", vec![invalid.clone()]);
        assert_eq!(
            res["ok"],
            json!(false),
            "seek must reject non-integer input {invalid:?}, got {res:?}"
        );
    }
    assert_eq!(bridge.count_media_call("set_position"), 0);
    assert_eq!(bridge.count_media_call("seek"), 0);

    let abs_seek = ipc_ok(mgr, "media", "seek", vec![json!(90)]);
    assert_eq!(abs_seek["ok"], json!(true));
    assert_eq!(abs_seek["position_us"], json!(90_000_000));
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "set_position" && *p == json!({ "position_us": 90_000_000 }))
    );

    let str_seek = ipc_ok(mgr, "media", "seek", vec![json!("120")]);
    assert_eq!(str_seek["ok"], json!(true));
    assert_eq!(str_seek["position_us"], json!(120_000_000));

    let rel_fwd = ipc_ok(mgr, "media", "seek", vec![json!("+15")]);
    assert_eq!(rel_fwd["ok"], json!(true));
    assert_eq!(rel_fwd["offset_us"], json!(15_000_000));
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "seek" && *p == json!({ "offset_us": 15_000_000 }))
    );

    let rel_back = ipc_ok(mgr, "media", "seek", vec![json!(-10)]);
    assert_eq!(rel_back["ok"], json!(true));
    assert_eq!(rel_back["offset_us"], json!(-10_000_000));
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "seek" && *p == json!({ "offset_us": -10_000_000 }))
    );
}

pub(super) fn toggle_panel(mgr: &mut ExtensionManager, bridge: &MediaMockBridge) {
    let tog1 = ipc_ok(mgr, "media", "toggle", vec![]);
    assert_eq!(tog1["ok"], json!(true));
    assert_eq!(tog1["open"], json!(true));
    let tog2 = ipc_ok(mgr, "media", "toggle", vec![]);
    assert_eq!(tog2["ok"], json!(true));
    assert_eq!(tog2["open"], json!(false));

    {
        let mut s = bridge.lock_state();
        s.players.clear();
        s.active_key = None;
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let empty_open = ipc_ok(mgr, "media", "open", vec![]);
    assert_eq!(empty_open["ok"], json!(false));
    assert_eq!(empty_open["open"], json!(false));
    let empty_toggle = ipc_ok(mgr, "media", "toggle", vec![]);
    assert_eq!(empty_toggle["ok"], json!(false));
    assert_eq!(empty_toggle["open"], json!(false));
    assert!(mgr.render_panel(EXT_ID, &dp1_panel()).is_none());
}
