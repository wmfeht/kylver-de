// SPDX-License-Identifier: MIT

use super::*;

fn seed_pipewire(hub: &ServiceHub) {
    // Seed a realistic PipeWire snapshot with sink id 42 (at 50%) and stream id 99 (at 80%).
    let mut pw = kylver_services::pipewire::PipeWireSnapshot {
        available: true,
        default_sink_id: Some(42),
        ..Default::default()
    };
    pw.sinks.push(kylver_services::pipewire::AudioDevice {
        id: 42,
        name: "alsa_output.test".to_owned(),
        description: "Test Speakers".to_owned(),
        volume: 0.50,
        volume_pct: 50,
        muted: false,
        is_default: true,
        active_port: None,
        profile: None,
        state: "RUNNING".to_owned(),
    });
    pw.streams.push(kylver_services::pipewire::AudioStream {
        id: 99,
        name: "Music".to_owned(),
        description: "Music Player".to_owned(),
        app_name: Some("Music".to_owned()),
        sec_pid: None,
        direction: kylver_services::pipewire::AudioStreamDirection::Playback,
        volume: 0.80,
        volume_pct: 80,
        muted: false,
        state: "RUNNING".to_owned(),
    });
    hub.pipewire().set_snapshot(pw);
    hub.sync_service_snapshots();
}

#[test]
fn pipewire_positional_multi_args_and_try_block_on_panic_isolation() {
    let (bridge, hub, _rx) = make_bridge();
    let bridge = bridge.with_offline_io_sandbox(true);

    seed_pipewire(&hub);

    // Luau `shell.pipewire.set_volume(42, 0.35)` encodes as JSON array `[42, 0.35]`.
    // Previously `extract_f64` read index 0 (`42.0`) and clamped it to `1.5` (150%)!
    let res = bridge
        .pipewire_call("kylver.audio", "set_volume", json!([42, 0.35]))
        .expect("positional set_volume");
    let vol = res["sinks"][0]["volume"].as_f64().expect("sink volume");
    assert!(
        (vol - 0.35).abs() < 1e-4,
        "expected sink volume 0.35 (not node id 42 clamped to 1.5), got {vol}"
    );

    // Positional `set_muted(42, true)` and `set_muted(42, false)`.
    let muted_res = bridge
        .pipewire_call("kylver.audio", "set_muted", json!([42, true]))
        .expect("positional set_muted true");
    assert_eq!(muted_res["sinks"][0]["muted"], json!(true));
    let unmuted_res = bridge
        .pipewire_call("kylver.audio", "set_muted", json!([42, false]))
        .expect("positional set_muted false");
    assert_eq!(unmuted_res["sinks"][0]["muted"], json!(false));

    // Positional `set_stream_volume(99, 0.25)` and `set_stream_muted(99, true)`.
    let st_res = bridge
        .pipewire_call("kylver.audio", "set_stream_volume", json!([99, 0.25]))
        .expect("positional set_stream_volume");
    let st_vol = st_res["streams"][0]["volume"]
        .as_f64()
        .expect("stream volume");
    assert!(
        (st_vol - 0.25).abs() < 1e-4,
        "expected stream volume 0.25, got {st_vol}"
    );
    let st_mute = bridge
        .pipewire_call("kylver.audio", "set_stream_muted", json!([99, true]))
        .expect("positional set_stream_muted");
    assert_eq!(st_mute["streams"][0]["muted"], json!(true));

    // Positional `notifications.set_app_muted("Slack", true)`.
    let notif_res = bridge
        .notifications_call(
            "kylver.notifications",
            "set_app_muted",
            json!(["Slack", true]),
        )
        .expect("positional set_app_muted");
    assert_eq!(notif_res["ok"], json!(true));
    assert!(
        hub.notifications()
            .snapshot()
            .muted_apps
            .iter()
            .any(|app| app.eq_ignore_ascii_case("Slack")),
        "Slack should be muted after positional set_app_muted"
    );

    // `try_block_on` must catch panics cleanly instead of calling `std::process::abort()`.
    let err = bridge
        .try_block_on(async {
            panic!("simulated async future panic");
        })
        .expect_err("panicking future must return HostError instead of aborting");
    assert!(
        err.to_string().contains("simulated async future panic"),
        "unexpected error: {err}"
    );
}

fn seed_seekable_player(hub: &ServiceHub) {
    hub.media().set_players(
        vec![kylver_services::media::MprisPlayer {
            bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
            key: "spotify".to_owned(),
            identity: "Spotify".to_owned(),
            desktop_entry: None,
            owner_pid: None,
            playback_status: kylver_services::media::PlaybackStatus::Playing,
            title: "Track One".to_owned(),
            artist: "Artist".to_owned(),
            album: "Album".to_owned(),
            art_url: None,
            track_id: Some("/org/mpris/MediaPlayer2/Track/1".to_owned()),
            length_us: Some(180_000_000),
            position_us: Some(30_000_000),
            position_updated_at_ms: Some(1_000),
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: true,
            can_control: true,
            is_proxy: false,
            has_active_audio_stream: true,
        }],
        true,
    );
    hub.sync_service_snapshots();
}

fn check_live_player(hub: &ServiceHub, bridge: &RealHostBridge) {
    // Player with can_seek == false rejects seek & set_position.
    hub.media().set_players(
        vec![kylver_services::media::MprisPlayer {
            bus_name: "org.mpris.MediaPlayer2.radio".to_owned(),
            key: "radio".to_owned(),
            identity: "Radio".to_owned(),
            desktop_entry: None,
            owner_pid: None,
            playback_status: kylver_services::media::PlaybackStatus::Playing,
            title: "Live".to_owned(),
            artist: String::new(),
            album: String::new(),
            art_url: None,
            track_id: None,
            length_us: None,
            position_us: Some(0),
            position_updated_at_ms: Some(1_000),
            can_play: true,
            can_pause: true,
            can_go_next: false,
            can_go_previous: false,
            can_seek: false,
            can_control: true,
            is_proxy: false,
            has_active_audio_stream: true,
        }],
        true,
    );
    assert!(
        bridge
            .media_call("test.media", "set_position", json!(5_000_000))
            .is_err()
    );
    assert!(
        bridge
            .media_call("test.media", "seek", json!(5_000_000))
            .is_err()
    );
}

#[test]
fn wave8_media_seek_set_position_and_refresh_position_bridge() {
    let (bridge, hub, _rx) = make_bridge();

    seed_seekable_player(&hub);

    let refreshed = bridge
        .media_call("test.media", "refresh_position", Value::Null)
        .expect("refresh_position");
    assert_eq!(refreshed["ok"], json!(true));
    assert_eq!(refreshed["position_us"], json!(30_000_000));

    let set_res = bridge
        .media_call(
            "test.media",
            "set_position",
            json!({ "position_us": 60_000_000 }),
        )
        .expect("set_position");
    assert_eq!(set_res["ok"], json!(true));
    assert_eq!(set_res["position_us"], json!(60_000_000));
    assert_eq!(
        hub.snapshot().media.active.and_then(|p| p.position_us),
        Some(60_000_000)
    );

    let seek_res = bridge
        .media_call("test.media", "seek", json!({ "offset_us": -15_000_000 }))
        .expect("seek backward");
    assert_eq!(seek_res["ok"], json!(true));
    assert_eq!(seek_res["position_us"], json!(45_000_000));

    // Clamps above track length cleanly.
    let clamped_res = bridge
        .media_call("test.media", "set_position", json!(999_000_000))
        .expect("clamped set_position");
    assert_eq!(clamped_res["position_us"], json!(180_000_000));

    // Negative position_us and non-integer inputs are strictly rejected.
    assert!(
        bridge
            .media_call("test.media", "set_position", json!(-5))
            .is_err()
    );
    assert!(bridge.media_call("test.media", "seek", json!(1.5)).is_err());

    check_live_player(&hub, &bridge);

    hub.stop();
}
