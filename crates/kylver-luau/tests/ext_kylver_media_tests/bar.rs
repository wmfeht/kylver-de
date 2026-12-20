// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn assert_autohide(mgr: &mut ExtensionManager, bridge: &MediaMockBridge) {
    // No players -> render_bar returns None.
    assert!(
        mgr.render_bar(EXT_ID, &dp1_monitor()).is_none(),
        "expected render_bar to return None when no players exist"
    );

    // Player with blank title & artist -> render_bar returns None.
    let mut empty_player = MockPlayer::spotify_playing(now_epoch_ms());
    empty_player.title = "   ".to_owned();
    empty_player.artist = String::new();
    empty_player.playback_status = "stopped".to_owned();
    {
        let mut s = bridge.lock_state();
        s.players = vec![empty_player];
        s.active_key = Some("spotify".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    assert!(
        mgr.render_bar(EXT_ID, &dp1_monitor()).is_none(),
        "expected render_bar to return None when title and artist are blank"
    );
}

pub(super) fn show_playing_track(mgr: &mut ExtensionManager, bridge: &MediaMockBridge) {
    // Active playing track -> renders Row pill with running marquee (paused = false).
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let Some(bar) = mgr.render_bar(EXT_ID, &dp1_monitor()) else {
        panic!("expected bar ViewNode for active playing track");
    };
    let ViewNode::Row { props, .. } = &bar else {
        panic!("expected horizontal Row container, got {bar:?}");
    };
    assert_eq!(
        props.events.on_press.as_ref().map(|a| a.handler.as_str()),
        Some("toggle_panel")
    );
    assert_eq!(
        props
            .events
            .on_middle_press
            .as_ref()
            .map(|a| a.handler.as_str()),
        Some("play_pause")
    );
    assert_eq!(
        props.events.on_wheel.as_ref().map(|a| a.handler.as_str()),
        Some("wheel")
    );
    let Some(ViewNode::Marquee {
        text,
        paused,
        max_width,
        ..
    }) = find_by_key(&bar, "media-marquee")
    else {
        panic!("expected media-marquee node in bar: {bar:?}");
    };
    assert_eq!(text, "Midnight City  ·  M83");
    assert!(!paused, "marquee should run while playing normally");
    assert_eq!(*max_width, Some(180.0));
}

pub(super) fn check_hover_and_layout(mgr: &mut ExtensionManager) {
    // Hover pauses marquee, unhover resumes.
    dispatch_ok(mgr, "hover_change", json!({ "hovered": true }));
    let Some(bar_hovered) = mgr.render_bar(EXT_ID, &dp1_monitor()) else {
        panic!("expected bar ViewNode while hovered");
    };
    let Some(ViewNode::Marquee { paused, .. }) = find_by_key(&bar_hovered, "media-marquee") else {
        panic!("missing marquee while hovered");
    };
    assert!(*paused, "marquee must pause on hover");
    dispatch_ok(mgr, "hover_change", json!({ "hovered": false }));

    // reduce_motion pauses marquee.
    let mut reduced = dp1_monitor();
    reduced.reduce_motion = true;
    let Some(bar_rm) = mgr.render_bar(EXT_ID, &reduced) else {
        panic!("expected bar ViewNode under reduce_motion");
    };
    let Some(ViewNode::Marquee { paused, .. }) = find_by_key(&bar_rm, "media-marquee") else {
        panic!("missing marquee under reduce_motion");
    };
    assert!(*paused, "marquee must pause under reduce_motion");

    // Vertical bars keep track details in the tooltip, outside the icon slot.
    let mut vert = dp1_monitor();
    vert.vertical = true;
    let Some(bar_vert) = mgr.render_bar(EXT_ID, &vert) else {
        panic!("expected bar ViewNode in vertical bar");
    };
    let ViewNode::BarIconButton { props, label, .. } = bar_vert else {
        panic!("expected compact media control");
    };
    assert!(label.is_none());
    assert_eq!(props.events.tooltip.as_deref(), Some("Midnight City — M83"));
    assert!(props.events.on_middle_press.is_some());
    assert!(props.events.on_wheel.is_some());
}

pub(super) fn check_fullscreen_and_visibility(mgr: &mut ExtensionManager) {
    // Fullscreen pauses marquee.
    let mut fs_ctx = dp1_monitor();
    fs_ctx.fullscreen = true;
    let Some(bar_fs) = mgr.render_bar(EXT_ID, &fs_ctx) else {
        panic!("expected bar ViewNode under fullscreen");
    };
    let Some(ViewNode::Marquee { paused, .. }) = find_by_key(&bar_fs, "media-marquee") else {
        panic!("missing marquee under fullscreen");
    };
    assert!(*paused, "marquee must pause under fullscreen");

    // Hidden bar (`bar.visibility`) pauses marquee.
    let _ = mgr.deliver_event("bar.visibility", json!({ "hidden": true }));
    let Some(bar_hidden) = mgr.render_bar(EXT_ID, &dp1_monitor()) else {
        panic!("expected bar ViewNode when bar_hidden");
    };
    let Some(ViewNode::Marquee { paused, .. }) = find_by_key(&bar_hidden, "media-marquee") else {
        panic!("missing marquee when bar_hidden");
    };
    assert!(*paused, "marquee must pause when bar is hidden");
    let _ = mgr.deliver_event("bar.visibility", json!({ "hidden": false }));
}

pub(super) fn disable_marquee_and_check_width(mgr: &mut ExtensionManager) {
    // Config `marquee_enabled = false` pauses marquee, and `max_label_width` clamps to 80..=360.
    if let Err(err) = mgr.on_config_changed(
        EXT_ID,
        json!({ "marquee_enabled": false, "max_label_width": 500 }),
    ) {
        panic!("on_config_changed failed: {err}");
    }
    let Some(bar_cfg) = mgr.render_bar(EXT_ID, &dp1_monitor()) else {
        panic!("expected bar ViewNode after config change");
    };
    let Some(ViewNode::Marquee {
        paused, max_width, ..
    }) = find_by_key(&bar_cfg, "media-marquee")
    else {
        panic!("missing marquee after config change");
    };
    assert!(*paused, "marquee must pause when marquee_enabled = false");
    assert_eq!(*max_width, Some(360.0));
}

pub(super) fn restore_marquee_and_cycle_players(
    mgr: &mut ExtensionManager,
    bridge: &MediaMockBridge,
) {
    // Re-enable marquee, then verify middle-click play_pause and wheel player cycling.
    if let Err(err) = mgr.on_config_changed(
        EXT_ID,
        json!({ "marquee_enabled": true, "max_label_width": 120 }),
    ) {
        panic!("on_config_changed restore failed: {err}");
    }
    {
        let mut s = bridge.lock_state();
        s.players = vec![
            MockPlayer::spotify_playing(now_epoch_ms()),
            MockPlayer::mpv_paused(),
        ];
        s.active_key = Some("spotify".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    bridge.clear_calls();

    // Middle click -> play_pause.
    dispatch_ok(mgr, "play_pause", Value::Null);
    assert_eq!(bridge.count_media_call("play_pause"), 1);
    assert_eq!(
        bridge.lock_state().players[0].playback_status,
        "paused",
        "middle-click play_pause should toggle playback"
    );

    // Wheel down -> cycles from spotify to mpv via shell.media.select("mpv").
    dispatch_ok(mgr, "wheel", json!({ "direction": "down", "step_y": -1 }));
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "select" && *p == json!("mpv")),
        "expected wheel down to select mpv, calls: {:?}",
        bridge.media_calls()
    );
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("mpv"));

    // Wheel up -> cycles back from mpv to spotify.
    dispatch_ok(mgr, "wheel", json!({ "direction": "up", "step_y": 1 }));
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("spotify"));
}
