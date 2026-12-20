// SPDX-License-Identifier: MIT

//! Integration tests for the bundled `kylver.media` `--!strict` Luau extension
//! (bar marquee & pause rules, 64x64 album-art popup panel, interactive seek slider,
//! live elapsed interpolation, strict 1s timer lifecycle, multi-player switcher, and IPC).

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use kylver_luau::{
    ButtonVariant, ExtensionCapability, ExtensionKind, ExtensionManager, ExtensionManifest,
    ExtensionStatus, HostBridge, HostError, HostResult, ImageFit, ManifestSource, MonitorCtx,
    PanelCtx, ServiceDomain, SettingFieldKind, UiCommand, ViewNode,
};
use serde_json::{Value, json};

const EXT_ID: &str = "kylver.media";

#[path = "ext_kylver_media_tests/mock.rs"]
mod mock;
use mock::{MediaMockBridge, MockPlayer};

impl HostBridge for MediaMockBridge {
    fn config_get(&self, _ext_id: &str) -> HostResult<Value> {
        Ok(self.lock_state().config.clone())
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock_state().ui_command(ext_id, command)
    }

    fn ipc_register(&self, _ext_id: &str, target: &str) -> HostResult<()> {
        self.lock_state().ipc_targets.push(target.to_owned());
        Ok(())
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

        if domain != ServiceDomain::Media {
            return Ok(json!({ "ok": true }));
        }

        s.media_call(method, &params)
    }
}

fn now_epoch_ms() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as u64,
        Err(_) => 1_765_359_735_000,
    }
}

fn media_extension_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/kylver.media")
}

fn load_media_extension(bridge: Arc<MediaMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::new(bridge);
    match mgr.load_extension_dir(&media_extension_dir(), ManifestSource::Bundled) {
        Ok(id) => assert_eq!(id, EXT_ID),
        Err(err) => panic!("failed to load {EXT_ID}: {err}"),
    }
    assert_eq!(mgr.extension_status(EXT_ID), Some(&ExtensionStatus::Active));
    mgr
}

fn assert_clean(mgr: &ExtensionManager) {
    assert_eq!(mgr.extension_status(EXT_ID), Some(&ExtensionStatus::Active));
    let Some(diag) = mgr.diagnostics(EXT_ID) else {
        panic!("missing diagnostics for {EXT_ID}");
    };
    assert_eq!(
        diag.errors, 0,
        "expected zero runtime errors for {EXT_ID}, got: {diag:?}"
    );
}

fn dispatch_ok(mgr: &mut ExtensionManager, action: &str, payload: Value) {
    if let Err(err) = mgr.dispatch_action(EXT_ID, action, payload) {
        panic!("action '{action}' failed: {err}");
    }
}

fn ipc_ok(mgr: &mut ExtensionManager, target: &str, action: &str, args: Vec<Value>) -> Value {
    match mgr.on_ipc(target, action, args) {
        Ok(v) => v,
        Err(err) => panic!("IPC {target}.{action} failed: {err}"),
    }
}

#[path = "ext_kylver_media_tests/view.rs"]
mod view;
use view::{collect_texts, find_by_key};

fn dp1_monitor() -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    }
}

fn dp1_panel() -> PanelCtx {
    PanelCtx {
        monitor_name: "DP-1".to_owned(),
        panel_id: Some(EXT_ID.to_owned()),
        width: 320.0,
        max_height: 460.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

#[path = "ext_kylver_media_tests/bar.rs"]
mod bar;

#[path = "ext_kylver_media_tests/panel.rs"]
mod panel;

#[path = "ext_kylver_media_tests/timers.rs"]
mod timers;

#[path = "ext_kylver_media_tests/ipc.rs"]
mod ipc;

#[test]
fn manifest_schema_ipc_registration_and_zero_idle_timers() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    let Some(manifest) = mgr.extension_manifest(EXT_ID) else {
        panic!("missing manifest for {EXT_ID}");
    };

    assert_eq!(manifest.id, EXT_ID);
    assert_eq!(manifest.name, "Media Player");
    assert_eq!(manifest.version, "1.0.0");
    assert_media_capabilities(manifest);
    assert_media_defaults(manifest);
    assert_marquee_settings(manifest);

    // Both primary and alias IPC targets are registered.
    let targets = bridge.lock_state().ipc_targets.clone();
    assert!(targets.iter().any(|t| t == "kylver.media"));
    assert!(targets.iter().any(|t| t == "media"));

    // Playing track while panel is closed MUST NOT schedule any background timers.
    let fired = mgr.tick_timers(Instant::now() + Duration::from_secs(60));
    assert!(
        fired.is_empty(),
        "expected ZERO idle timers while panel is closed, got {fired:?}"
    );
    assert_clean(&mgr);
}

fn assert_media_capabilities(manifest: &ExtensionManifest) {
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    assert!(manifest.has_capability(ExtensionCapability::Media));
    assert!(manifest.has_capability(ExtensionCapability::Ui));
    assert!(manifest.has_capability(ExtensionCapability::Timer));
    assert!(manifest.has_capability(ExtensionCapability::Ipc));
}

fn assert_media_defaults(manifest: &ExtensionManifest) {
    assert_eq!(
        manifest.defaults.get("section"),
        Some(&json!("center-begin"))
    );
    assert_eq!(manifest.defaults.get("priority"), Some(&json!(0)));
    assert_eq!(manifest.defaults.get("marquee_enabled"), Some(&json!(true)));
    assert_eq!(manifest.defaults.get("max_label_width"), Some(&json!(180)));
}

fn assert_marquee_settings(manifest: &ExtensionManifest) {
    assert_eq!(manifest.settings_schema.len(), 2);
    assert_eq!(manifest.settings_schema[0].key, "marquee_enabled");
    assert_eq!(manifest.settings_schema[0].kind, SettingFieldKind::Bool);
    assert_eq!(manifest.settings_schema[1].key, "max_label_width");
    assert_eq!(
        manifest.settings_schema[1].kind,
        SettingFieldKind::Int {
            min: Some(80),
            max: Some(360),
            step: Some(10),
            unit: Some("px".to_owned()),
        }
    );
}

#[test]
fn bar_autohides_when_empty_and_pauses_marquee_under_all_conditions() {
    let bridge = Arc::new(MediaMockBridge::default());
    let mut mgr = load_media_extension(bridge.clone());

    bar::assert_autohide(&mut mgr, &bridge);
    bar::show_playing_track(&mut mgr, &bridge);
    bar::check_hover_and_layout(&mut mgr);
    bar::check_fullscreen_and_visibility(&mut mgr);
    bar::disable_marquee_and_check_width(&mut mgr);
    bar::restore_marquee_and_cycle_players(&mut mgr, &bridge);

    assert_clean(&mgr);
}

#[test]
fn panel_renders_album_art_fallback_seek_slider_interpolation_transport_gating_and_sources() {
    let bridge = Arc::new(MediaMockBridge::default());
    // Set position_updated_at_ms to 10 seconds in the past to verify live elapsed interpolation.
    let ten_secs_ago_ms = now_epoch_ms().saturating_sub(10_000);
    {
        let mut s = bridge.lock_state();
        s.players = vec![
            MockPlayer::spotify_playing(ten_secs_ago_ms),
            MockPlayer::mpv_paused(),
        ];
        s.active_key = Some("spotify".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    // Open the panel first (which calls refresh_position), then push a snapshot whose
    // position_updated_at_ms is 10s in the past to verify live elapsed interpolation.
    let _ = mgr.render_panel(EXT_ID, &dp1_panel());
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let Some(panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected panel ViewNode");
    };

    panel::assert_album_art(&panel);
    panel::assert_interpolated_slider(&panel);
    panel::preview_and_commit_seek(&mut mgr, &bridge);
    panel::assert_sources(&panel);
    panel::switch_to_mpv(&mut mgr);
    panel::check_restricted_stream(&mut mgr, &bridge);
    panel::restore_length_without_seeking(&mut mgr, &bridge);

    assert_clean(&mgr);
}

#[test]
fn timer_lifecycle_strictly_starts_on_playing_open_and_cancels_on_all_close_and_pause_paths() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    bridge.clear_calls();

    let t3 = timers::check_monitor_specific_close(&mut mgr, &bridge);
    let t4 = timers::close_with_escape_and_toggle(&mut mgr, &bridge, t3);
    let t6 = timers::pause_resume_and_remove_length(&mut mgr, &bridge, t4);
    timers::restore_length_then_close_and_disable(&mut mgr, &bridge, t6);
}

#[test]
fn ipc_commands_cover_status_transport_select_seek_validation_and_panel_toggle() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![
            MockPlayer::spotify_playing(now_epoch_ms()),
            MockPlayer::mpv_paused(),
        ];
        s.active_key = Some("spotify".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    bridge.clear_calls();

    ipc::assert_initial_status(&mut mgr);
    ipc::check_transport(&mut mgr, &bridge);
    ipc::select_player(&mut mgr);
    ipc::check_seek_validation(&mut mgr, &bridge);
    ipc::toggle_panel(&mut mgr);

    assert_clean(&mgr);
}

#[test]
fn art_url_sanitization_blocks_traversal_non_local_schemes_and_control_bytes() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
    }
    let mut mgr = load_media_extension(bridge.clone());

    // Valid local sources: file:/// with query/fragment, file://localhost/, bare absolute path.
    let valid_cases = [
        ("file:///tmp/my%20album.jpg?v=2#cover", "/tmp/my album.jpg"),
        ("file://localhost/tmp/cover.png?size=128", "/tmp/cover.png"),
        ("/tmp/direct_cover.webp", "/tmp/direct_cover.webp"),
    ];
    for (raw_url, expected_path) in valid_cases {
        {
            let mut s = bridge.lock_state();
            s.players[0].art_url = Some(raw_url.to_owned());
        }
        let _ = mgr.deliver_event("media.changed", bridge.snapshot());
        let Some(panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
            panic!("expected panel for valid art_url {raw_url}");
        };
        let Some(ViewNode::Image { source, .. }) = find_by_key(&panel, "media-album-art") else {
            panic!("expected ViewNode::Image for valid art_url {raw_url}");
        };
        assert_eq!(source, expected_path, "art_url={raw_url}");
    }

    // Rejected traversal, non-localhost file URI, non-file schemes, relative paths, NUL/control/backslash.
    let rejected_cases = [
        "file:///tmp/%2e%2e/etc/passwd",
        "file:///tmp/%2E%2E/etc/passwd",
        "/tmp/../secret.png",
        "file:///tmp/..",
        "file://evil.example/art.jpg",
        "data:image/png;base64,iVBORw0KGgo=",
        "ftp://host/art.jpg",
        "smb://server/share/art.jpg",
        "http://example.com/art.jpg",
        "https://cdn.example.com/art.jpg",
        "cover.png",
        "./cover.png",
        "file:///tmp/art%00.png",
        "file:///tmp/art%0a.png",
        "file:///tmp/art%5csecret.png",
        "file:///",
        "/",
    ];
    for bad_url in rejected_cases {
        {
            let mut s = bridge.lock_state();
            s.players[0].art_url = Some(bad_url.to_owned());
        }
        let _ = mgr.deliver_event("media.changed", bridge.snapshot());
        let Some(panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
            panic!("expected panel for rejected art_url {bad_url}");
        };
        assert!(
            find_by_key(&panel, "media-album-art").is_none(),
            "unsafe art_url `{bad_url}` must NOT render ViewNode::Image"
        );
        assert!(
            find_by_key(&panel, "media-album-art-fallback").is_some(),
            "unsafe art_url `{bad_url}` must render media-album-art-fallback"
        );
    }

    assert_clean(&mgr);
}

#[test]
fn fallback_active_player_syncs_before_transport_seek_and_wheel_cycling() {
    let bridge = Arc::new(MediaMockBridge::default());
    let mut empty_active = MockPlayer::spotify_playing(now_epoch_ms());
    empty_active.key = "idle".to_owned();
    empty_active.bus_name = "org.mpris.MediaPlayer2.idle".to_owned();
    empty_active.identity = "IdlePlayer".to_owned();
    empty_active.title = String::new();
    empty_active.artist = String::new();
    empty_active.playback_status = "stopped".to_owned();
    empty_active.position_us = Some(0);

    let spotify = MockPlayer::spotify_playing(now_epoch_ms());
    let mpv = MockPlayer::mpv_paused();

    {
        let mut s = bridge.lock_state();
        s.players = vec![empty_active, spotify, mpv];
        // Service active player has blank metadata, so UI displays fallback player "spotify".
        s.active_key = Some("idle".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    bridge.clear_calls();

    // 1. Triggering play_pause while displayed player ("spotify") != service active ("idle")
    //    must select "spotify" FIRST before invoking play_pause.
    dispatch_ok(&mut mgr, "play_pause", Value::Null);
    let calls = bridge.media_calls();
    let select_pos = calls
        .iter()
        .position(|(m, p)| m == "select" && *p == json!("spotify"));
    let pp_pos = calls.iter().position(|(m, _)| m == "play_pause");
    assert!(
        matches!((select_pos, pp_pos), (Some(s), Some(p)) if s < p),
        "expected select(\"spotify\") before play_pause, got {calls:?}"
    );
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("spotify"));

    // 2. Reset service active back to "idle" and verify seek_commit selects "spotify" before set_position.
    {
        let mut s = bridge.lock_state();
        s.active_key = Some("idle".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    bridge.clear_calls();

    dispatch_ok(&mut mgr, "seek_commit", json!({ "value": 95 }));
    let seek_calls = bridge.media_calls();
    let sel_before_seek = seek_calls
        .iter()
        .position(|(m, p)| m == "select" && *p == json!("spotify"));
    let set_pos_idx = seek_calls
        .iter()
        .position(|(m, p)| m == "set_position" && *p == json!({ "position_us": 95_000_000 }));
    assert!(
        matches!((sel_before_seek, set_pos_idx), (Some(s), Some(p)) if s < p),
        "expected select(\"spotify\") before set_position, got {seek_calls:?}"
    );
    assert_eq!(bridge.lock_state().players[1].position_us, Some(95_000_000));
    assert_eq!(
        bridge.lock_state().players[0].position_us,
        Some(0),
        "idle player position must remain untouched"
    );

    // 3. Wheel fallback without `direction` uses luau_renderer sign: step_y < 0 = down (+1), step_y > 0 = up (-1).
    //    Also verify indexing starts from displayed player ("spotify" at index 2) even when active is "idle".
    {
        let mut s = bridge.lock_state();
        s.active_key = Some("idle".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    bridge.clear_calls();

    // step_y = -1 (scroll down -> next player after displayed "spotify" => "mpv")
    dispatch_ok(&mut mgr, "wheel", json!({ "step_y": -1 }));
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("mpv"));

    // step_y = 1 (scroll up -> previous player before "mpv" => "spotify")
    dispatch_ok(&mut mgr, "wheel", json!({ "step_y": 1 }));
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("spotify"));

    assert_clean(&mgr);
}

#[test]
fn failed_ui_panel_calls_and_failed_refresh_position_do_not_corrupt_state_or_start_timers() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
        s.fail_ui_panel = true;
    }

    let mut mgr = load_media_extension(bridge.clone());
    bridge.clear_calls();

    // 1. Failed toggle_panel action MUST NOT set panel_open or start the 1s timer.
    dispatch_ok(&mut mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    assert_eq!(
        ipc_ok(&mut mgr, "media", "status", vec![])["panel_open"],
        json!(false)
    );
    assert!(
        mgr.tick_timers(Instant::now() + Duration::from_secs(10))
            .is_empty(),
        "failed toggle_panel must NOT start interpolation timer"
    );

    // 2. Failed IPC open and toggle MUST return ok: false, open: false, and zero timers.
    let open_res = ipc_ok(&mut mgr, "media", "open", vec![]);
    assert_eq!(open_res["ok"], json!(false));
    assert_eq!(open_res["open"], json!(false));

    let toggle_res = ipc_ok(&mut mgr, "media", "toggle", vec![]);
    assert_eq!(toggle_res["ok"], json!(false));
    assert_eq!(toggle_res["open"], json!(false));
    assert!(
        mgr.tick_timers(Instant::now() + Duration::from_secs(20))
            .is_empty(),
        "failed IPC open/toggle must NOT start interpolation timer"
    );

    // 3. When refresh_position returns `{ ok: false, position_us: 199_000_000 }`, active position is NOT overwritten.
    {
        let mut s = bridge.lock_state();
        s.fail_ui_panel = false;
        s.refresh_position_ok = false;
        s.players[0].playback_status = "paused".to_owned();
        s.players[0].position_us = Some(65_000_000);
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());

    let Some(panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected panel");
    };
    let Some(ViewNode::Text { text: elapsed, .. }) = find_by_key(&panel, "media-seek-elapsed")
    else {
        panic!("expected media-seek-elapsed");
    };
    assert_eq!(
        elapsed, "01:05",
        "refresh_position with ok=false must not overwrite active position"
    );

    assert_clean(&mgr);
}
