// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn assert_album_art(panel: &ViewNode) {
    // 64x64 rounded album art with sanitized file:// path and 128x128 decode bounds.
    let Some(ViewNode::Image {
        source,
        width,
        height,
        fit,
        decode_width,
        decode_height,
        placeholder_bg,
        ..
    }) = find_by_key(panel, "media-album-art")
    else {
        panic!("expected media-album-art ViewNode::Image in panel");
    };
    assert_eq!(source, "/tmp/my album.jpg");
    assert_eq!(*width, Some(64.0));
    assert_eq!(*height, Some(64.0));
    assert_eq!(*fit, ImageFit::Cover);
    assert_eq!(*decode_width, Some(128.0));
    assert_eq!(*decode_height, Some(128.0));
    assert_eq!(placeholder_bg.as_deref(), Some("surface.raised"));
}

pub(super) fn assert_interpolated_slider(panel: &ViewNode) {
    // Seek slider with live elapsed interpolation (65s + ~10s = ~75s -> "01:14".."01:16") and total "04:03".
    let Some(ViewNode::Slider {
        min,
        max,
        step,
        value,
        disabled,
        on_change,
        on_commit,
        ..
    }) = find_by_key(panel, "media-seek-slider")
    else {
        panic!("expected media-seek-slider");
    };
    assert_eq!(*min, 0.0);
    assert_eq!(*max, 243.0);
    assert_eq!(*step, Some(1.0));
    assert!(
        *value >= 74.0 && *value <= 77.0,
        "expected interpolated elapsed seconds around 75s, got {value}"
    );
    assert!(!disabled);
    assert_eq!(
        on_change.as_ref().map(|a| a.handler.as_str()),
        Some("seek_preview")
    );
    assert_eq!(
        on_commit.as_ref().map(|a| a.handler.as_str()),
        Some("seek_commit")
    );

    let Some(ViewNode::Text {
        text: total_txt, ..
    }) = find_by_key(panel, "media-seek-total")
    else {
        panic!("expected media-seek-total text");
    };
    assert_eq!(total_txt, "04:03");
}

pub(super) fn preview_and_commit_seek(mgr: &mut ExtensionManager, bridge: &MediaMockBridge) {
    // Scrub preview updates elapsed display without calling set_position; commit invokes exact integer us.
    bridge.clear_calls();
    dispatch_ok(
        mgr,
        "seek_preview",
        json!({ "value": 125.4, "phase": "move" }),
    );
    assert_eq!(
        bridge.count_media_call("set_position"),
        0,
        "seek_preview must NOT call shell.media.set_position while dragging"
    );
    let Some(panel_scrub) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected panel during scrub");
    };
    let Some(ViewNode::Text {
        text: scrub_txt, ..
    }) = find_by_key(&panel_scrub, "media-seek-elapsed")
    else {
        panic!("expected elapsed text during scrub");
    };
    assert_eq!(scrub_txt, "02:05");

    dispatch_ok(mgr, "seek_commit", json!({ "value": 125.6, "phase": "up" }));
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "set_position" && *p == json!({ "position_us": 126_000_000 })),
        "expected seek_commit to invoke set_position(126_000_000), got {:?}",
        bridge.media_calls()
    );
}

pub(super) fn assert_sources(panel: &ViewNode) {
    // Multi-player Sources section lists both Spotify (checked, Playing) and mpv (unchecked, Paused).
    let Some(ViewNode::MenuRow {
        label: sp_lbl,
        checked: sp_chk,
        trailing_text: sp_tr,
        ..
    }) = find_by_key(panel, "media-source:spotify")
    else {
        panic!("expected media-source:spotify row");
    };
    assert_eq!(sp_lbl, "Spotify");
    assert!(*sp_chk);
    assert_eq!(sp_tr.as_deref(), Some("Playing"));

    let Some(ViewNode::MenuRow {
        label: mpv_lbl,
        checked: mpv_chk,
        trailing_text: mpv_tr,
        ..
    }) = find_by_key(panel, "media-source:mpv")
    else {
        panic!("expected media-source:mpv row");
    };
    assert_eq!(mpv_lbl, "mpv");
    assert!(!*mpv_chk);
    assert_eq!(mpv_tr.as_deref(), Some("Paused"));
}

pub(super) fn switch_to_mpv(mgr: &mut ExtensionManager) {
    // Switch to mpv (no art_url -> fallback box, >= 3600s -> h:mm:ss timestamps!).
    dispatch_ok(mgr, "select_source", json!({ "key": "mpv" }));
    let Some(mpv_panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected mpv panel");
    };
    assert!(
        find_by_key(&mpv_panel, "media-album-art").is_none(),
        "mpv has no art_url and must not render ui.image"
    );
    assert!(
        find_by_key(&mpv_panel, "media-album-art-fallback").is_some(),
        "expected fallback music-note box when art_url is absent"
    );
    let Some(ViewNode::Text {
        text: mpv_elapsed, ..
    }) = find_by_key(&mpv_panel, "media-seek-elapsed")
    else {
        panic!("expected mpv elapsed text");
    };
    let Some(ViewNode::Text {
        text: mpv_total, ..
    }) = find_by_key(&mpv_panel, "media-seek-total")
    else {
        panic!("expected mpv total text");
    };
    assert_eq!(mpv_elapsed, "1:01:05");
    assert_eq!(mpv_total, "2:00:00");
}

pub(super) fn check_restricted_stream(mgr: &mut ExtensionManager, bridge: &MediaMockBridge) {
    // Transport capability gating & no-length stream hides seek slider & single-player hides Sources.
    let mut restricted = MockPlayer::spotify_playing(now_epoch_ms());
    restricted.art_url = Some("https://cdn.example.com/uncached.jpg".to_owned());
    restricted.length_us = None;
    restricted.can_seek = false;
    restricted.can_go_previous = false;
    restricted.can_pause = false;
    restricted.can_go_next = false;
    {
        let mut s = bridge.lock_state();
        s.players = vec![restricted];
        s.active_key = Some("spotify".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());

    let Some(restricted_panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected restricted panel");
    };
    assert!(
        find_by_key(&restricted_panel, "media-album-art-fallback").is_some(),
        "uncached remote https:// art_url must fall back to music-note box"
    );
    assert!(
        find_by_key(&restricted_panel, "media-seek-slider").is_none(),
        "live stream without length_us must omit seek slider"
    );
    assert!(
        find_by_key(&restricted_panel, "media-sources").is_none(),
        "single-player panel must hide Sources section"
    );

    let Some(ViewNode::Button {
        disabled: prev_dis,
        props: prev_props,
        ..
    }) = find_by_key(&restricted_panel, "media-btn-previous")
    else {
        panic!("missing previous button");
    };
    assert!(*prev_dis);
    assert!(prev_props.events.on_press.is_none());

    let Some(ViewNode::Button {
        disabled: pp_dis,
        variant: pp_var,
        props: pp_props,
        ..
    }) = find_by_key(&restricted_panel, "media-btn-play-pause")
    else {
        panic!("missing play-pause button");
    };
    assert_eq!(*pp_var, ButtonVariant::Primary);
    assert!(*pp_dis);
    assert!(pp_props.events.on_press.is_none());

    let Some(ViewNode::Button {
        disabled: next_dis,
        props: next_props,
        ..
    }) = find_by_key(&restricted_panel, "media-btn-next")
    else {
        panic!("missing next button");
    };
    assert!(*next_dis);
    assert!(next_props.events.on_press.is_none());
}

pub(super) fn restore_length_without_seeking(mgr: &mut ExtensionManager, bridge: &MediaMockBridge) {
    // Track with length_us > 0 but can_seek = false renders disabled slider and ignores seek_commit.
    {
        let mut s = bridge.lock_state();
        s.players[0].length_us = Some(180_000_000);
        s.players[0].can_seek = false;
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let Some(noseek_panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected non-seekable panel");
    };
    let Some(ViewNode::Slider { disabled, .. }) = find_by_key(&noseek_panel, "media-seek-slider")
    else {
        panic!("expected disabled seek slider");
    };
    assert!(*disabled, "slider must be disabled when can_seek is false");
    bridge.clear_calls();
    dispatch_ok(mgr, "seek_commit", json!({ "value": 42 }));
    assert_eq!(bridge.count_media_call("set_position"), 0);

    // Verify metadata texts rendered cleanly.
    let mut texts = Vec::new();
    collect_texts(&noseek_panel, &mut texts);
    assert!(texts.contains(&"Midnight City"));
    assert!(texts.contains(&"M83"));

    let narrow = PanelCtx {
        width: 170.0,
        ..dp1_panel()
    };
    let Some(narrow_panel) = mgr.render_panel(EXT_ID, &narrow) else {
        panic!("expected narrow panel");
    };
    assert!(find_by_key(&narrow_panel, "media-seek-timestamps").is_some());
}
