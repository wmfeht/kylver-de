// SPDX-License-Identifier: MIT

use super::*;
use kylver_luau::{SyncScalar, SyncSignalKind};
use kylver_protocol::ipc::{
    SyncCommand, SyncRunReport, SyncTargetMode, SyncTargetState, SyncToneOverride,
};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tempfile::TempDir;

mod auto_sync;
mod commands;
mod fastfetch;
mod lifecycle;
mod opt_in;
mod ownership;
mod patching;
mod persistence;
mod restrictions;
mod revert;
mod revert_transitions;
mod settings;

struct PluginFixture {
    source: ManifestSource,
    dir_name: &'static str,
    manifest: &'static str,
    script: &'static str,
}

struct TestFixture {
    tmp: TempDir,
    xdg: XdgEnv,
    bundled_sync_dir: PathBuf,
    user_sync_dir: PathBuf,
    config_path: PathBuf,
    ledger_path: PathBuf,
    backups_dir: PathBuf,
}

impl TestFixture {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path().join("home");
        let config_home = home.join(".config");
        let data_home = home.join(".local/share");
        let cache_home = home.join(".cache");
        let state_home = home.join(".local/state");
        fs::create_dir_all(&config_home).expect("mkdir config");
        fs::create_dir_all(&data_home).expect("mkdir data");
        fs::create_dir_all(&cache_home).expect("mkdir cache");
        fs::create_dir_all(&state_home).expect("mkdir state");

        let bundled_sync_dir = tmp.path().join("usr/share/kylver/sync");
        let user_sync_dir = config_home.join("kylver/sync");
        fs::create_dir_all(&bundled_sync_dir).expect("mkdir bundled sync");
        fs::create_dir_all(&user_sync_dir).expect("mkdir user sync");

        let config_path = config_home.join("kylver/sync.toml");
        let ledger_path = state_home.join("kylver/sync-state.json");
        let backups_dir = state_home.join("kylver/sync-backups");

        let xdg = XdgEnv {
            home: Some(home),
            xdg_config_home: Some(config_home),
            xdg_data_home: Some(data_home),
            xdg_cache_home: Some(cache_home),
            xdg_state_home: Some(state_home),
            ..XdgEnv::default()
        };

        Self {
            tmp,
            xdg,
            bundled_sync_dir,
            user_sync_dir,
            config_path,
            ledger_path,
            backups_dir,
        }
    }

    fn write_plugin(&self, plugin: &PluginFixture) {
        let root = match plugin.source {
            ManifestSource::User => &self.user_sync_dir,
            ManifestSource::Bundled => &self.bundled_sync_dir,
        };
        let plugin_dir = root.join(plugin.dir_name);
        fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
        fs::write(plugin_dir.join("manifest.toml"), plugin.manifest).expect("write manifest");
        fs::write(plugin_dir.join("sync.luau"), plugin.script).expect("write sync.luau");
    }

    fn build_service(
        &self,
        detector: MockDetectEnv,
        reloader: Arc<MockReloadRunner>,
    ) -> SyncService {
        SyncService::with_env_and_runners(
            self.xdg.clone(),
            vec![
                (self.bundled_sync_dir.clone(), ManifestSource::Bundled),
                (self.user_sync_dir.clone(), ManifestSource::User),
            ],
            Some(self.config_path.clone()),
            Some(self.ledger_path.clone()),
            Some(self.backups_dir.clone()),
            Arc::new(detector),
            reloader,
        )
    }

    fn build_opted_in_service(
        &self,
        detector: MockDetectEnv,
        reloader: Arc<MockReloadRunner>,
    ) -> SyncService {
        let svc = self.build_service(detector, reloader);
        let ids: Vec<String> = svc.plugin_descriptors().into_iter().map(|d| d.id).collect();
        for id in ids {
            svc.set_target_mode(&id, SyncTargetMode::Enabled)
                .expect("opt in test target");
        }
        svc
    }
}

fn assert_contains(text: &str, expected: &[&str]) {
    for part in expected {
        assert!(text.contains(part), "missing {part:?} in {text:?}");
    }
}

const KITTY: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.kitty",
    manifest: r#"
id = "kylver.kitty"
name = "Kitty Terminal"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "terminal"
description = "Sync theme colors to Kitty."
default_mode = "auto"

[detect]
binaries = ["kitty"]
paths = ["$XDG_CONFIG_HOME/kitty"]

[permissions]
writes = [
    "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
    "$XDG_CONFIG_HOME/kitty/kitty.conf",
]
reads = ["$XDG_CONFIG_HOME/kitty/kitty.conf"]
signals = [{ process = "kitty", signal = "USR1" }]

[defaults]
sync_font = true
opacity_override = 0.0
palette_style = "semantic"

[[settings_schema]]
key = "sync_font"
label = "Sync Font"
type = "bool"

[[settings_schema]]
key = "opacity_override"
label = "Opacity Override"
type = "float"
min = 0.0
max = 1.0
step = 0.05

[[settings_schema]]
key = "palette_style"
label = "Palette Style"
type = "enum"
options = [
    { value = "semantic", label = "Semantic" },
    { value = "muted", label = "Muted" },
]
"#,
    script: r##"
local Sync = {}

function Sync.reduce(ctx)
    local t = ctx.theme
    local lines = {
        "# tone=" .. t.tone,
        "background " .. t.surface.base,
        "foreground " .. t.text.strong,
        "palette_style " .. tostring(ctx.settings.palette_style),
    }
    if ctx.settings.sync_font then
        table.insert(lines, "font_family " .. t.typography.mono)
    end
    if ctx.settings.opacity_override > 0 then
        table.insert(lines, string.format("background_opacity %.2f", ctx.settings.opacity_override))
    end
    local rendered = table.concat(lines, "\n") .. "\n"

    return {
        ops = {
            {
                kind = "write",
                path = "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
                content = rendered,
            },
            {
                kind = "managed_block",
                path = "$XDG_CONFIG_HOME/kitty/kitty.conf",
                marker = "kylver.kitty",
                comment = "#",
                create_if_missing = false,
                content = "include kylver-theme.conf",
            },
        },
        reload = {
            { kind = "signal", process = "kitty", signal = "USR1" },
        },
    }
end

return Sync
"##,
};

const EDITORS: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.editors",
    manifest: r#"
id = "kylver.editors"
name = "Structured Patchers Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "editor"
default_mode = "auto"

[detect]
binaries = ["zed"]

[permissions]
writes = [
    "$XDG_CONFIG_HOME/zed/settings.json",
    "$XDG_CONFIG_HOME/alacritty/alacritty.toml",
    "$XDG_CONFIG_HOME/gtk-3.0/settings.ini",
]
gsettings_schemas = ["org.gnome.desktop.interface"]
"#,
    script: r#"
local Sync = {}

function Sync.reduce(ctx)
    local t = ctx.theme
    return {
        ops = {
            {
                kind = "merge_json",
                path = "$XDG_CONFIG_HOME/zed/settings.json",
                create_if_missing = false,
                patch = {
                    theme = {
                        mode = "system",
                        dark = "Kylver-" .. t.tone,
                    },
                    buffer_font_family = t.typography.mono,
                },
            },
            {
                kind = "merge_toml",
                path = "$XDG_CONFIG_HOME/alacritty/alacritty.toml",
                create_if_missing = false,
                patch = {
                    colors = {
                        primary = {
                            background = t.surface.base,
                        },
                    },
                },
            },
            {
                kind = "merge_ini",
                path = "$XDG_CONFIG_HOME/gtk-3.0/settings.ini",
                create_if_missing = false,
                sections = {
                    Settings = {
                        ["gtk-application-prefer-dark-theme"] = not t.is_light,
                        ["gtk-cursor-theme-size"] = ctx.input.cursor_size,
                    },
                },
            },
            {
                kind = "gsettings",
                schema = "org.gnome.desktop.interface",
                key = "color-scheme",
                value = ctx.appearance.color_scheme,
            },
        },
    }
end

return Sync
"#,
};
