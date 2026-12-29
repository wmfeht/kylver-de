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
