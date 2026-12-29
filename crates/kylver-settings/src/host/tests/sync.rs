// SPDX-License-Identifier: MIT

use std::fs;

use kylver_protocol::ipc::{SyncTargetMode, SyncToneOverride};
use kylver_services::{ServicePaths, SyncLedger};
use serde_json::json;

use crate::host::{KylverSettingsHost, LiveSettingsHost};

fn setup_offline_sync_host(
    root: &std::path::Path,
) -> (LiveSettingsHost, std::path::PathBuf, std::path::PathBuf) {
    let plugin_dir = root.join("config/kylver/sync/kylver.demo");
    fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    fs::write(
        plugin_dir.join("manifest.toml"),
        r#"
id = "kylver.demo"
name = "Demo Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "editor"
default_mode = "opt-in"

[detect]
binaries = []
paths = []

[permissions]
writes = ["$XDG_CONFIG_HOME/demo/settings.conf"]

[defaults]
label = "default"

[[settings_schema]]
key = "label"
label = "Label"
type = "string"
"#,
    )
    .expect("write manifest");
    fs::write(
        plugin_dir.join("sync.luau"),
        r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            {
                kind = "write",
                path = "$XDG_CONFIG_HOME/demo/settings.conf",
                content = "tone=" .. ctx.theme.tone .. "\nlabel=" .. tostring(ctx.settings.label) .. "\n",
            },
        },
    }
end
return Sync
"#,
    )
    .expect("write script");

    let target_dir = root.join("config/demo");
    fs::create_dir_all(&target_dir).expect("mkdir target");
    let target_file = target_dir.join("settings.conf");
    let sentinel = "sentinel=1\n";
    fs::write(&target_file, sentinel).expect("write sentinel");

    let paths = ServicePaths::in_dir(root);
    let ledger_path = root.join("state/sync-state.json");
    let host = LiveSettingsHost::with_service_paths(
        paths,
        Some(root.join("config/keybinds.toml")),
        root.join("missing.sock"),
        None,
    );
    (host, target_file, ledger_path)
}

#[test]
fn offline_fallback_defers_writes_and_tracks_pending_until_sync_now() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (host, target_file, ledger_path) = setup_offline_sync_host(tmp.path());
    let sentinel = "sentinel=1\n";

    host.sync_set_enabled(true).expect("enable master sync");
    host.sync_set_auto(false).expect("disable auto sync");

    host.sync_set_target_mode("kylver.demo", SyncTargetMode::Enabled)
        .expect("enable target");
    assert_eq!(fs::read_to_string(&target_file).expect("read"), sentinel);
    let ledger = SyncLedger::load_from_path(&ledger_path).expect("load ledger");
    assert!(ledger.pending_targets.contains("kylver.demo"));
    assert!(!ledger.pending_global);

    host.sync_set_target_tone("kylver.demo", SyncToneOverride::Darker)
        .expect("set target tone");
    assert_eq!(fs::read_to_string(&target_file).expect("read"), sentinel);

    host.sync_set_target_setting("kylver.demo", "label", json!("custom"))
        .expect("set setting");
    assert_eq!(fs::read_to_string(&target_file).expect("read"), sentinel);

    host.sync_reset_target_settings("kylver.demo")
        .expect("reset settings");
    assert_eq!(fs::read_to_string(&target_file).expect("read"), sentinel);

    let report = host.sync_run(None, true).expect("sync now");
    assert_eq!(report.targets.len(), 1);
    assert_eq!(
        fs::read_to_string(&target_file).expect("read synced"),
        "tone=darker\nlabel=default\n"
    );
    let cleared = SyncLedger::load_from_path(&ledger_path).expect("load ledger");
    assert!(!cleared.pending_global);
    assert!(cleared.pending_targets.is_empty());
}

#[test]
fn in_memory_patch_and_clone_theme_refresh_sync_default_tone() {
    use crate::host::InMemorySettingsHost;
    use kylver_tokens::{ThemeOverride, ThemeTone};

    let host = InMemorySettingsHost::new();
    let initial_slug = host.theme_snapshot().active_preset;
    host.save_theme_variant(&initial_slug, ThemeTone::Contrast)
        .expect("set initial variant");
    host.save_theme_variant("kylver-light", ThemeTone::Darker)
        .expect("set light variant");
    assert_eq!(host.sync_status().global_tone, ThemeTone::Contrast);

    host.patch_theme(&ThemeOverride {
        preset: Some("kylver-light".to_owned()),
        ..ThemeOverride::default()
    })
    .expect("patch preset");
    let after_patch = host.sync_status();
    assert_eq!(
        (
            after_patch.global_tone,
            after_patch
                .targets
                .iter()
                .find(|t| t.id == "kylver.kitty")
                .map(|t| t.effective_tone),
        ),
        (ThemeTone::Darker, Some(ThemeTone::Darker))
    );

    host.clone_theme("kylver-light", "Custom Clone")
        .expect("clone theme");
    let after_clone = host.sync_status();
    assert_eq!(
        (
            after_clone.global_tone,
            after_clone
                .targets
                .iter()
                .find(|t| t.id == "kylver.kitty")
                .map(|t| t.effective_tone),
        ),
        (ThemeTone::Default, Some(ThemeTone::Default))
    );
}

fn spawn_mock_late_sync_server(sock_path: &std::path::Path) -> std::thread::JoinHandle<()> {
    use std::io::Write;
    use std::os::unix::net::UnixListener;

    use kylver_protocol::ipc::{
        ControlRequest, ControlResponse, SyncCommand, SyncStatusSnapshot, SyncTargetState,
        SyncTargetSummary, read_request,
    };
    use kylver_tokens::ThemeTone;

    let listener = UnixListener::bind(sock_path).expect("bind mock socket");
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let req = read_request(&stream).expect("read request");
        let resp = match req {
            ControlRequest::Sync {
                command: SyncCommand::Status,
            } => {
                let snap = SyncStatusSnapshot {
                    enabled: true,
                    auto_sync_on_change: true,
                    global_tone: ThemeTone::Default,
                    last_context_hash: None,
                    targets: vec![SyncTargetSummary {
                        id: "kylver.late".to_owned(),
                        name: "Late Target".to_owned(),
                        category: "desktop".to_owned(),
                        source: "user".to_owned(),
                        mode: SyncTargetMode::Enabled,
                        tone_override: None,
                        effective_tone: ThemeTone::Default,
                        detected: true,
                        active: true,
                        status: SyncTargetState::Ok,
                        last_run_unix: None,
                        last_error: None,
                        conflict_paths: Vec::new(),
                        owned_file_count: 1,
                    }],
                };
                ControlResponse::ok_data("ok", serde_json::to_value(snap).expect("json"))
            }
            other => ControlResponse::err(format!("unexpected request: {other:?}")),
        };
        let mut line = serde_json::to_vec(&resp).expect("serialize response");
        line.push(b'\n');
        stream.write_all(&line).expect("write response");
    })
}

fn write_late_sync_plugin(root: &std::path::Path) {
    let plugin_dir = root.join("config/kylver/sync/kylver.late");
    fs::create_dir_all(&plugin_dir).expect("mkdir late plugin");
    fs::write(
        plugin_dir.join("manifest.toml"),
        "id = \"kylver.late\"\nname = \"Late Target\"\nversion = \"0.1.0\"\nkind = \"sync\"\nentry = \"sync.luau\"\ncategory = \"desktop\"\ndefault_mode = \"always\"\n",
    )
    .expect("write manifest");
    fs::write(
        plugin_dir.join("sync.luau"),
        "return { reduce = function() return { ops = {} } end }\n",
    )
    .expect("write script");
}

#[test]
fn sync_plugin_descriptors_reloads_local_plugins_when_shell_reports_new_target() {
    use kylver_protocol::ipc::SyncTargetState;

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sock_path = tmp.path().join("mock-sync.sock");
    let paths = ServicePaths::in_dir(tmp.path());
    let host = LiveSettingsHost::with_service_paths(paths, None, sock_path.clone(), None);
    assert!(
        host.sync_plugin_descriptors().is_empty(),
        "local sync_service starts empty before plugin exists on disk"
    );

    write_late_sync_plugin(tmp.path());
    let server = spawn_mock_late_sync_server(&sock_path);
    let descriptors = host.sync_plugin_descriptors();
    server.join().expect("mock server thread");

    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].id, "kylver.late");
    assert_eq!(descriptors[0].status, SyncTargetState::Ok);
    assert_eq!(descriptors[0].owned_file_count, 1);
}
