// SPDX-License-Identifier: MIT

use super::*;
use kylver_luau::NoopHostBridge;
use kylver_services::{ServicePaths, ShellConfig};
use std::os::unix::net::UnixListener;
use tempfile::TempDir;

#[test]
fn settings_variant_reload_updates_the_active_preview_in_place() {
    use kylver_tokens::ThemeTone;

    let tmp = TempDir::new().expect("tempdir");
    let hub = ServiceHub::with_paths(ServicePaths::in_dir(tmp.path()));
    let preview = hub.preview_theme_preset(Some("nord")).expect("preview");
    let (mut host, _) =
        new_test_host_with_hub(hub, DisplayCutouts::empty(), tmp.path().join("awake"));
    let path = tmp.path().join("config/shell.toml");
    ShellConfig::save_theme_variant(&path, "nord", ThemeTone::Contrast).expect("save");
    host.handle_settings_command("reload-shell-config", &[])
        .expect("reload shell config");
    assert_eq!(host.hub.preview_theme_slug().as_deref(), Some("nord"));
    assert_eq!(
        host.hub.snapshot().theme.tokens,
        preview.tokens.with_tone(ThemeTone::Contrast)
    );
}

#[test]
fn settings_shell_commands_cover_all_ten_contract_actions_and_persist_shell_toml() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_mgr = load_extensions(&tmp);
    let hub = ServiceHub::with_paths(ServicePaths::in_dir(tmp.path()));
    let (mut host, records) = settings_host(&hub, &ext_mgr);
    let dispatch = |host: &mut HostRuntime<MockHostTransport>,
                    seq: u32,
                    action: &str,
                    args: &[&str]|
     -> (bool, serde_json::Value) {
        let args_json = serde_json::to_string(&args).expect("serialize args");
        host.wayland.push_event(WaylandEvent::ShellCommand {
            seq,
            target: "settings".to_owned(),
            action: action.to_owned(),
            args_json,
        });
        host.process_wayland_events();
        let replies = records.lock().expect("records lock");
        let last = replies.shell_replies.last().expect("shell reply");
        assert_eq!(last.0, seq);
        (
            last.1,
            serde_json::from_str(&last.2).expect("valid JSON reply"),
        )
    };
    check_extensions(&mut host, &dispatch, &tmp);
    check_enable_reload(&mut host, &dispatch, &ext_mgr, &tmp);
    check_services(&mut host, &dispatch);
    focus_settings(&mut host, &tmp);
}

fn load_extensions(tmp: &TempDir) -> Arc<Mutex<ExtensionManager>> {
    let ext_root = tmp.path().join("extensions");

    // 1. Healthy bar widget extension with settings_schema + on_config_changed hook.
    let good_dir = ext_root.join("good-clock");
    std::fs::create_dir_all(&good_dir).expect("mkdir good");
    std::fs::write(
        good_dir.join("manifest.toml"),
        r#"
id = "test.clock"
name = "Test Clock"
version = "1.2.3"
description = "Clock widget"
kinds = ["bar"]
core = true

[defaults]
format = "24h"
show_seconds = false

[[settings_schema]]
key = "format"
label = "Time format"
type = "enum"
options = [
  { value = "24h", label = "24-hour" },
  { value = "12h", label = "12-hour" },
]
"#,
    )
    .expect("write good manifest");
    std::fs::write(
        good_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    return { format = "24h", updates = 0 }
end
function M.on_config_changed(state, cfg)
    state.format = cfg.format or state.format
    state.updates = state.updates + 1
end
function M.render_bar(state, _ctx)
    return ui.text(state.format)
end
return M
"#,
    )
    .expect("write good script");

    // 2. Broken extension isolated into Error status.
    let bad_dir = ext_root.join("broken-ext");
    std::fs::create_dir_all(&bad_dir).expect("mkdir bad");
    std::fs::write(
        bad_dir.join("manifest.toml"),
        r#"
id = "test.broken"
name = "Broken Ext"
version = "0.0.1"
kinds = ["service"]
"#,
    )
    .expect("write bad manifest");
    std::fs::write(bad_dir.join("init.luau"), "syntax error !!!").expect("write bad script");

    let mut mgr =
        ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(ext_root.clone()), None);
    let _ = mgr.discover_and_load();
    Arc::new(Mutex::new(mgr))
}

fn settings_host(hub: &ServiceHub, ext_mgr: &Arc<Mutex<ExtensionManager>>) -> (TestHost, Records) {
    let snap = Arc::new(hub.snapshot());
    let slices = snap.slices;
    let idle_daemon = IdleDaemon::new(&snap.config.idle, PathBuf::from("/tmp/stay-awake"));
    let (transport, records) = MockHostTransport::new();
    let host = HostRuntime {
        observation: None,
        a11y_wake: None,
        hub: hub.clone(),
        wayland: transport,
        dispatcher: ShellDispatcher::noop(),
        sync_reply_tx: None,
        clipboard_reply_tx: None,
        clipboard_copy_seq: 0,
        launch_reply_tx: None,
        launch_seq: 0,
        pin_result_seq: 0,
        bar_factory: None,
        luau_panel_factory: None,
        cutouts: DisplayCutouts::empty(),
        bar_anchors: Arc::new(BarAnchorRegistry::new()),
        popups: Arc::new(Mutex::new(PopupCoordinator::new())),
        last_luau_popout: None,
        active_modal: ActiveModalState::new(),
        ext_configs: Arc::new(Mutex::new(std::collections::HashMap::new())),
        extensions: Some(Arc::clone(ext_mgr)),
        desktop_widgets: None,
        on_reload: None,
        tooltips: Arc::new(TooltipManager::new()),
        idle_daemon,
        launcher_panel_id: DEFAULT_LAUNCHER_PANEL_ID.to_owned(),
        launcher_provider_diagnostics: kylver_services::LauncherProviderDiagnostics::default(),
        notified_launcher_conflict_keys: std::collections::BTreeSet::new(),
        outputs: BTreeMap::new(),
        configured_geometry: BTreeMap::new(),
        panels: BTreeMap::new(),
        latest_snapshot: snap,
        snapshot_channel_active: false,
        last_slices: slices,
        last_activity_snapshot: None,
        last_app_catalog: None,
        activity_pipewire_ready: true,
        activity_media_ready: true,
        activity_tray_ready: true,
        bar_hidden: false,
        held_repeat: None,
        hovered_panel_id: None,
        hovered_panel_surface: None,
        tooltip_source_panel_id: None,
        focused_keyboard_panel: None,
        focused_ime_panel: None,
        hdr_ab_bypass_window: None,
        should_quit: false,
        session_quit_requested: false,
        settings_socket_override: None,
        settings_bin_override: None,
        launched_desktop_apps: None,
        clipboard_override: None,
        launch_override: None,
        audio_test_sound_override: None,
    };

    (host, records)
}

type Dispatch<'a> = dyn Fn(&mut TestHost, u32, &str, &[&str]) -> (bool, serde_json::Value) + 'a;
fn check_extensions(host: &mut TestHost, dispatch: &Dispatch<'_>, tmp: &tempfile::TempDir) {
    // 1. list-extensions
    let (ok, list) = dispatch(host, 1, "list-extensions", &[]);
    assert!(ok);
    let arr = list.as_array().expect("extensions array");
    assert_eq!(arr.len(), 2);
    let clock = arr
        .iter()
        .find(|e| e["id"] == "test.clock")
        .expect("test.clock entry");
    assert_eq!(clock["name"], "Test Clock");
    assert_eq!(clock["version"], "1.2.3");
    assert_eq!(clock["description"], "Clock widget");
    assert_eq!(clock["is_bar_widget"], true);
    assert_eq!(clock["core"], true);
    assert_eq!(clock["source"], "bundled");
    assert_eq!(clock["entry_file"], "init.luau");
    assert_eq!(clock["enabled"], true);
    assert_eq!(clock["status"], "active");
    assert_eq!(clock["error_message"], serde_json::Value::Null);
    assert_eq!(clock["schema"].as_array().expect("schema").len(), 1);
    assert_eq!(clock["values"]["format"], "24h");

    let broken = arr
        .iter()
        .find(|e| e["id"] == "test.broken")
        .expect("test.broken entry");
    assert_eq!(broken["status"], "error");
    assert_eq!(broken["core"], false);
    assert!(broken["error_message"].as_str().is_some());

    // 2. update-extension-setting -> persists to shell.toml + calls on_config_changed
    let (ok, upd) = dispatch(
        host,
        2,
        "update-extension-setting",
        &["test.clock", "format", "\"12h\""],
    );
    assert!(ok, "update-extension-setting failed: {upd}");
    assert_eq!(upd, serde_json::json!({ "ok": true }));
    let saved_cfg = ShellConfig::load_from_path(&tmp.path().join("config/shell.toml"))
        .expect("load shell.toml");
    assert_eq!(
        saved_cfg.extensions.extension_settings_json("test.clock")["format"],
        "12h"
    );
    let (ok, list_after) = dispatch(host, 3, "list-extensions", &[]);
    assert!(ok);
    let updated_clock = list_after
        .as_array()
        .expect("arr")
        .iter()
        .find(|e| e["id"] == "test.clock")
        .expect("test.clock");
    assert_eq!(updated_clock["values"]["format"], "12h");
}

fn check_enable_reload(
    host: &mut TestHost,
    dispatch: &Dispatch<'_>,
    ext_mgr: &Mutex<ExtensionManager>,
    tmp: &tempfile::TempDir,
) {
    // 3. set-extension-enabled -> persists disabled in shell.toml + calls set_enabled
    let (ok, dis) = dispatch(host, 4, "set-extension-enabled", &["test.clock", "false"]);
    assert!(ok);
    assert_eq!(dis, serde_json::json!({ "ok": true }));
    let saved_cfg = ShellConfig::load_from_path(&tmp.path().join("config/shell.toml"))
        .expect("load shell.toml");
    assert!(saved_cfg.extensions.is_disabled("test.clock"));
    assert!(matches!(
        ext_mgr.lock().expect("lock").extension_status("test.clock"),
        Some(ExtensionStatus::Disabled)
    ));

    let (ok, en) = dispatch(host, 5, "set-extension-enabled", &["test.clock", "true"]);
    assert!(ok);
    assert_eq!(en, serde_json::json!({ "ok": true }));
    assert!(matches!(
        ext_mgr.lock().expect("lock").extension_status("test.clock"),
        Some(ExtensionStatus::Active)
    ));

    // 4. reload-extension
    let (ok, rel) = dispatch(host, 6, "reload-extension", &["test.clock"]);
    assert!(ok);
    assert_eq!(rel, serde_json::json!({ "ok": true }));
}

fn check_services(host: &mut TestHost, dispatch: &Dispatch<'_>) {
    // 5. notifications-status + 6. set-dnd + 7. send-test-notification
    let (ok, nstat) = dispatch(host, 7, "notifications-status", &[]);
    assert!(ok);
    assert_eq!(nstat["dbus_owned"], false);
    assert_eq!(nstat["dnd"], false);
    assert!(nstat["muted_apps"].is_array());

    let (ok, dnd_on) = dispatch(host, 8, "set-dnd", &["true"]);
    assert!(ok);
    assert_eq!(dnd_on, serde_json::json!({ "ok": true, "dnd": true }));

    let (ok, nstat2) = dispatch(host, 9, "notifications-status", &[]);
    assert!(ok);
    assert_eq!(nstat2["dnd"], true);
    assert_eq!(nstat2["fullscreen_quiet_active"], false);
    check_test_notification(host, dispatch, 10, (false, Some("do_not_disturb")));

    let (ok, dnd_off) = dispatch(host, 16, "set-dnd", &["false"]);
    assert!(ok);
    assert_eq!(dnd_off, serde_json::json!({ "ok": true, "dnd": false }));
    check_test_notification(host, dispatch, 17, (true, None));

    // 8. idle-status + 9. set-stay-awake
    let (ok, istat) = dispatch(host, 11, "idle-status", &[]);
    assert!(ok);
    assert_eq!(
        istat,
        serde_json::json!({ "stay_awake": false, "active_inhibitors": 0 })
    );

    let (ok, awake) = dispatch(host, 12, "set-stay-awake", &["true"]);
    assert!(ok);
    assert_eq!(awake, serde_json::json!({ "ok": true, "stay_awake": true }));

    let (ok, istat2) = dispatch(host, 13, "idle-status", &[]);
    assert!(ok);
    assert_eq!(istat2["stay_awake"], true);

    // 10. bar-state
    let (ok, bstat) = dispatch(host, 14, "bar-state", &[]);
    assert!(ok);
    assert_eq!(bstat, serde_json::json!({ "hidden": false }));

    host.handle_bar_command("hide");
    let (ok, bstat2) = dispatch(host, 15, "bar-state", &[]);
    assert!(ok);
    assert_eq!(bstat2, serde_json::json!({ "hidden": true }));
}

fn check_test_notification(
    host: &mut TestHost,
    dispatch: &Dispatch<'_>,
    id: u32,
    expected: (bool, Option<&str>),
) {
    let (ok, payload) = dispatch(host, id, "send-test-notification", &[]);
    assert!(ok);
    assert!(payload["id"].as_u64().is_some_and(|n| n > 0));
    assert_eq!(
        (
            payload["ignored"].as_bool(),
            payload["shown_toast"].as_bool(),
            payload["suppression"].as_str(),
        ),
        (Some(false), Some(expected.0), expected.1),
    );
}

fn focus_settings(host: &mut TestHost, tmp: &tempfile::TempDir) {
    // Bonus: ShellAction::OpenSettings focuses a running settings instance over Unix socket.
    let sock_path = tmp.path().join("kylver-settings.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind mock settings sock");
    let receiver = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("read line");
        let _ = stream.write_all(b"{\"ok\":true}\n");
        line
    });
    host.settings_socket_override = Some(sock_path);
    host.handle_action(ShellAction::OpenSettings(Some("bar".to_owned())));
    let line = receiver.join().expect("receiver finished");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(line.trim()).expect("json"),
        serde_json::json!({ "op": "focus", "page": "bar" })
    );
}

#[test]
fn config_reload_preserves_runtime_clock_show_seconds_override() {
    use kylver_luau::HostBridge;

    let tmp = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_paths(kylver_services::ServicePaths::in_dir(tmp.path()));
    let (mut host, _) = new_test_host_with_hub(
        hub.clone(),
        DisplayCutouts::empty(),
        tmp.path().join("stay-awake"),
    );
    let bridge = crate::RealHostBridge::new(
        hub.clone(),
        host.dispatcher.clone(),
        Arc::clone(&host.popups),
    )
    .with_ext_configs(Arc::clone(&host.ext_configs))
    .with_offline_io_sandbox(true);

    host.sync_clock_precision();
    assert!(!hub.clock_seconds_needed());

    let _ = bridge
        .config_update_self("kylver.clock", serde_json::json!({ "show_seconds": true }))
        .expect("update kylver.clock runtime override");
    assert!(hub.clock_seconds_needed());

    let _ = hub
        .update_config(|cfg| {
            cfg.bar.floating = !cfg.bar.floating;
        })
        .expect("unrelated config update");
    host.apply_service_snapshot(hub.snapshot_arc());
    assert!(
        hub.clock_seconds_needed(),
        "unrelated shell.toml reload must not clobber runtime kylver.clock show_seconds override"
    );
}

fn attach_deferred_reply_loop(
    runtime: &mut HostRuntime<MockHostTransport>,
) -> calloop::EventLoop<'static, HostRuntime<MockHostTransport>> {
    use calloop::EventLoop;
    use calloop::channel::{self, Channel, Event as ChannelEvent, Sender};

    let (reply_tx, reply_rx): (Sender<DeferredShellReply>, Channel<DeferredShellReply>) =
        channel::channel();
    runtime.sync_reply_tx = Some(reply_tx);
    let event_loop: EventLoop<'static, HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create calloop EventLoop");
    event_loop
        .handle()
        .insert_source(
            reply_rx,
            |event, _, rt: &mut HostRuntime<MockHostTransport>| {
                if let ChannelEvent::Msg(reply) = event {
                    rt.wayland.shell_reply(reply.seq, reply.ok, &reply.payload);
                }
            },
        )
        .expect("insert reply source");
    event_loop
}

fn write_audio_test_sound_fixture(tmp: &TempDir) -> (String, String, PathBuf) {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let sound = tmp.path().join("chime.oga");
    fs::write(&sound, b"fixture").expect("write sound");
    let log = tmp.path().join("played.log");
    let player = tmp.path().join("fixture-pw-play");
    fs::write(
        &player,
        format!("#!/bin/sh\nprintf '%s' \"$1\" > \"{}\"\n", log.display()),
    )
    .expect("write fixture player");
    fs::set_permissions(&player, fs::Permissions::from_mode(0o755)).expect("chmod fixture player");
    (
        sound.to_str().expect("utf8").to_owned(),
        player.to_str().expect("utf8").to_owned(),
        log,
    )
}

#[test]
fn audio_test_sound_offloads_to_deferred_reply_on_live_calloop_host() {
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().expect("tempdir");
    let (sound_str, player_str, log) = write_audio_test_sound_fixture(&tmp);
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    runtime.audio_test_sound_override = Some(audio::AudioTestSoundCandidates {
        sounds: vec![sound_str.clone()],
        players: vec![player_str.clone()],
    });
    let mut event_loop = attach_deferred_reply_loop(&mut runtime);

    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 51,
        target: "settings".to_owned(),
        action: "audio-test-sound".to_owned(),
        args_json: "[]".to_owned(),
    });
    runtime.process_wayland_events();
    let replies = records.lock().expect("records lock").shell_replies.clone();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].0, 51);
    assert!(replies[0].1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&replies[0].2).expect("json"),
        serde_json::json!({ "ok": true, "played": false, "reason": "offline" })
    );
    assert!(!log.exists(), "offline path must not invoke player fixture");

    let running = Arc::new(AtomicBool::new(false));
    let handle = runtime
        .hub
        .pipewire()
        .start(&runtime.hub.runtime_handle(), running, |_| {});
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 52,
        target: "settings".to_owned(),
        action: "audio-test-sound".to_owned(),
        args_json: "[]".to_owned(),
    });
    runtime.process_wayland_events();
    assert_eq!(
        records.lock().expect("records lock").shell_replies.len(),
        1,
        "deferred audio-test-sound must not emit synchronous inline reply"
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while records.lock().expect("records lock").shell_replies.len() < 2 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for deferred audio-test-sound reply"
        );
        event_loop
            .dispatch(Some(Duration::from_millis(10)), &mut runtime)
            .expect("dispatch calloop");
    }
    let replies = records.lock().expect("records lock").shell_replies.clone();
    assert_eq!(replies[1].0, 52);
    assert!(replies[1].1);
    let body: serde_json::Value = serde_json::from_str(&replies[1].2).expect("json");
    assert_eq!(
        body,
        serde_json::json!({ "ok": true, "played": true, "player": player_str })
    );
    assert_eq!(std::fs::read_to_string(&log).expect("read log"), sound_str);
    handle.abort();
    runtime.hub.pipewire().stop();
}
