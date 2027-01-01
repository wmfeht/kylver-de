// SPDX-License-Identifier: MIT

use kylver_services::{
    AutostartSource, BarLayoutConfig, CommandHistoryStore, NewAutostartSpec, ServicePaths,
};
use kylver_tokens::XdgEnv;
use serde_json::Value;
use std::fs;
use std::path::Path;

use super::KylverSettingsHost;
use crate::host::{
    ExtensionHealth, ExtensionSettingsDescriptor, LiveSettingsHost, copy_theme_file_on_edit,
    default_bar_layout, discover_cursor_themes_in, parse_shell_extensions_payload,
};

mod config_guard;
mod diagnostics;
mod display;
mod display_identify;
mod display_rollback;
mod hardware;
mod layouts;
mod sync;

#[test]
fn copy_theme_file_on_edit_copies_system_theme_without_clobbering_user_override() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sys_themes = tmp.path().join("usr/share/kylver/themes");
    let user_themes = tmp.path().join("config/kylver/themes");
    fs::create_dir_all(&sys_themes).expect("create sys themes dir");

    let sys_theme = sys_themes.join("everforest.toml");
    let original = "preset = \"kylver-dark\"\n[surface]\naccent = \"#a7c080\"\n";
    fs::write(&sys_theme, original).expect("write system theme");

    // First edit of a system theme creates a user override copy in user_themes.
    let (dest, created) =
        copy_theme_file_on_edit(&sys_theme, &user_themes).expect("copy system theme");
    let expected_dest = user_themes.join("everforest.toml");
    assert_eq!(dest, expected_dest);
    assert!(created, "first edit must report created=true");

    check_theme_contents(&expected_dest, original, "read copied theme");
    check_theme_contents(&sys_theme, original, "system theme remains untouched");

    // User customizes their override; clicking edit on the system theme again must NEVER
    // overwrite their edits.
    let customized = "preset = \"kylver-dark\"\n[surface]\naccent = \"#83c092\"\n";
    fs::write(&expected_dest, customized).expect("customize user override");

    let (dest_again, created_again) =
        copy_theme_file_on_edit(&sys_theme, &user_themes).expect("re-edit system theme");
    assert_eq!(dest_again, expected_dest);
    assert!(
        !created_again,
        "existing user override must report created=false"
    );

    check_theme_contents(&expected_dest, customized, "read preserved user override");
    check_theme_contents(&sys_theme, original, "system theme still untouched");

    // Editing a file already inside user_themes returns it directly without copying.
    let (user_dest, user_created) =
        copy_theme_file_on_edit(&expected_dest, &user_themes).expect("edit user theme");
    assert_eq!(user_dest, expected_dest);
    assert!(!user_created);
}

fn check_theme_contents(path: &Path, expected: &str, context: &str) {
    assert_eq!(fs::read_to_string(path).expect(context), expected);
}

#[test]
fn copy_theme_file_on_edit_rejects_non_toml_paths() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let bad_file = tmp.path().join("README.md");
    fs::write(&bad_file, "hello").expect("write bad file");
    let user_themes = tmp.path().join("themes");

    let err = copy_theme_file_on_edit(&bad_file, &user_themes)
        .expect_err("non-.toml paths must be rejected");
    assert!(err.contains(".toml"));
}

#[test]
fn parse_shell_extensions_payload_matches_shell_core_wire_contract() {
    let wire = shell_extension_payload();
    let parsed = parse_shell_extensions_payload(&wire, Path::new("/home/test/.config/kylver"))
        .expect("must parse shell-core list-extensions payload");
    assert_eq!(parsed.len(), 3);

    let clock = &parsed[0];
    assert_eq!(clock.id, "kylver.clock");
    assert!(clock.core);
    assert_eq!(clock.health, ExtensionHealth::Active);

    let schema = &clock.settings_schema;
    assert_eq!(schema.len(), 1);
    assert_eq!(schema[0].key, "format");
    assert_eq!(clock.values["format"], "%H:%M");

    check_clock_paths(clock);
    let broken = &parsed[1];
    assert_eq!(broken.id, "user.broken");
    assert!(!broken.core);
    assert_eq!(
        broken.health,
        ExtensionHealth::Error("syntax error\n\nmain.luau:3: expected '='".to_owned())
    );

    check_broken_paths(broken);

    assert_eq!(parsed[2].id, "kylver.perf");
    assert!(!parsed[2].core);
    assert!(!parsed[2].enabled);
    assert_eq!(parsed[2].health, ExtensionHealth::Disabled);
}

fn check_clock_paths(clock: &ExtensionSettingsDescriptor) {
    assert_eq!(
        clock.bundled_dir.as_deref(),
        Some(Path::new("/usr/share/kylver/extensions/kylver.clock"))
    );
    assert_eq!(
        clock.user_dir.as_deref(),
        Some(Path::new(
            "/home/test/.config/kylver/extensions/kylver.clock"
        ))
    );
}
fn check_broken_paths(broken: &ExtensionSettingsDescriptor) {
    assert!(broken.bundled_dir.is_none());
    assert_eq!(
        broken.user_dir.as_deref(),
        Some(Path::new(
            "/home/test/.config/kylver/extensions/user.broken"
        ))
    );
    assert_eq!(broken.entry_file, "main.luau");
}
fn shell_extension_payload() -> Value {
    serde_json::json!([
        {
            "id": "kylver.clock",
            "name": "Clock",
            "version": "1.2.0",
            "description": "Bar clock widget",
            "is_bar_widget": true,
            "core": true,
            "source": "bundled",
            "dir_path": "/usr/share/kylver/extensions/kylver.clock",
            "entry_file": "init.luau",
            "enabled": true,
            "status": "active",
            "error_message": null,
            "error_traceback": null,
            "schema": [
                {
                    "key": "format",
                    "label": "Format",
                    "type": "string",
                    "placeholder": "%H:%M"
                }
            ],
            "values": {
                "format": "%H:%M"
            }
        },
        {
            "id": "user.broken",
            "name": "Broken",
            "version": "0.1.0",
            "description": "Fails on load",
            "is_bar_widget": false,
            "core": false,
            "source": "user",
            "dir_path": "/home/test/.config/kylver/extensions/user.broken",
            "entry_file": "main.luau",
            "enabled": true,
            "status": "error",
            "error_message": "syntax error",
            "error_traceback": "main.luau:3: expected '='",
            "schema": [],
            "values": {}
        },
        {
            "id": "kylver.perf",
            "name": "Perf",
            "version": "0.1.0",
            "description": "Performance overlay",
            "is_bar_widget": true,
            "source": "bundled",
            "dir_path": "/usr/share/kylver/extensions/kylver.perf",
            "entry_file": "init.luau",
            "enabled": false,
            "status": "disabled",
            "error_message": null,
            "error_traceback": null,
            "schema": [],
            "values": {}
        }
    ])
}
#[test]
fn shell_variant_only_patches_the_selected_user_preference() {
    use kylver_tokens::ThemeTone;

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let user = tmp.path().join("config/shell.toml");
    fs::create_dir_all(tmp.path().join("config")).expect("mkdir");
    let existing = "# custom settings\n[compositor]\nlate_latching = true\n";
    fs::write(&user, existing).expect("user config");
    let host = LiveSettingsHost::with_service_paths(paths, None, tmp.path().join("no.sock"), None);
    host.save_theme_variant("nord", ThemeTone::Contrast)
        .expect("set nord");
    host.save_theme_variant("kylver-light", ThemeTone::Darker)
        .expect("set light");
    let written = fs::read_to_string(&user).expect("read user config");
    assert!(written.contains(existing));
    assert!(!written.contains("[bar]"));
    let config = host.shell_config();
    assert_eq!(config.theme_variant("nord"), ThemeTone::Contrast);
    assert_eq!(config.theme_variant("kylver-light"), ThemeTone::Darker);

    fs::write(&user, "[broken").expect("malformed config");
    assert!(host.save_theme_variant("nord", ThemeTone::Default).is_err());
    assert_eq!(fs::read_to_string(user).expect("read config"), "[broken");
}

#[test]
fn live_settings_host_loads_layered_shell_config_and_saves_only_user_path() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let sys_cfg = tmp.path().join("system/shell.toml");
    let user_cfg = tmp.path().join("config/shell.toml");
    fs::create_dir_all(sys_cfg.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_cfg.parent().expect("user parent")).expect("mkdir user");

    let sys_raw = "[bar]\nfloating = true\n\n[idle]\nlock_secs = 600\n";
    fs::write(&sys_cfg, sys_raw).expect("write sys shell.toml");
    fs::write(&user_cfg, "[bar]\nposition = \"bottom\"\n").expect("write user shell.toml");

    let host = LiveSettingsHost::with_service_paths(
        paths,
        Some(tmp.path().join("config/keybinds.toml")),
        tmp.path().join("missing.sock"),
        None,
    );

    let loaded = host.shell_config();
    assert!(loaded.bar.floating);
    assert_eq!(loaded.idle.lock_secs, 600);
    assert_eq!(loaded.bar.position, kylver_services::BarPosition::Bottom);

    let mut updated = loaded;
    updated.bar.position = kylver_services::BarPosition::Right;
    host.save_shell_config(&updated)
        .expect("save_shell_config must succeed");

    assert_eq!(
        fs::read_to_string(&sys_cfg).expect("read sys shell.toml"),
        sys_raw
    );
    assert!(
        fs::read_to_string(&user_cfg)
            .expect("read user shell.toml")
            .contains("position = \"right\"")
    );
}

#[test]
fn save_shell_config_preserves_stash_overview_comments_and_inherited_system_values() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let sys_cfg = tmp.path().join("system/shell.toml");
    let user_cfg = tmp.path().join("config/shell.toml");
    fs::create_dir_all(sys_cfg.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_cfg.parent().expect("user parent")).expect("mkdir user");

    fs::write(
        &sys_cfg,
        "[bar]\nfloating = true\n\n[idle]\nlock_secs = 600\n\n[launcher]\nmax_recent = 20\n",
    )
    .expect("write sys shell.toml");
    let user_initial = "# user note\n[stash]\nenable_freeze = false\nfreeze_grace_ms = 1200\nnever_suspend = [\"example.player\"]\nnever_freeze = [\"example.editor\"]\n[overview]\ncell_size = 190.0\nmax_ghost_cards = 0\n[launcher]\nbackdrop_dim = 36\nfuture_key = \"keep\"\n";
    fs::write(&user_cfg, user_initial).expect("write user shell.toml");

    let host = LiveSettingsHost::with_service_paths(
        paths,
        Some(tmp.path().join("config/keybinds.toml")),
        tmp.path().join("missing.sock"),
        None,
    );

    let mut updated = host.shell_config();
    assert!(updated.bar.floating);
    assert_eq!(updated.launcher.max_recent, 20);
    updated.launcher.backdrop_dim = 45;

    // Concurrent valid edit to an unrelated key must survive the save.
    let concurrent = user_initial.replace("freeze_grace_ms = 1200", "freeze_grace_ms = 1800");
    fs::write(&user_cfg, concurrent).expect("write concurrent edit");

    host.save_shell_config(&updated)
        .expect("save_shell_config must succeed");

    let written = fs::read_to_string(&user_cfg).expect("read user shell.toml");
    for expected in [
        "# user note",
        "enable_freeze = false",
        "freeze_grace_ms = 1800",
        "never_suspend = [\"example.player\"]",
        "never_freeze = [\"example.editor\"]",
        "cell_size = 190.0",
        "max_ghost_cards = 0",
        "backdrop_dim = 45",
        "future_key = \"keep\"",
    ] {
        assert!(
            written.contains(expected),
            "missing `{expected}`:\n{written}"
        );
    }
    for omitted in ["[bar]", "[idle]", "max_recent"] {
        assert!(
            !written.contains(omitted),
            "unexpected `{omitted}`:\n{written}"
        );
    }

    fs::write(
        &sys_cfg,
        "[bar]\nfloating = false\n\n[idle]\nlock_secs = 900\n\n[launcher]\nmax_recent = 11\n",
    )
    .expect("update sys shell.toml");
    let reloaded = host.shell_config();
    assert_eq!(
        (
            reloaded.bar.floating,
            reloaded.idle.lock_secs,
            reloaded.launcher.max_recent,
            reloaded.launcher.backdrop_dim,
        ),
        (false, 900, 11, 45)
    );
}

#[test]
fn find_bundled_subdir_with_resolves_xdg_data_home_xdg_data_dirs_and_dev_fallbacks() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let home = tmp.path().join("home/alice");
    let data_home_ext = home.join(".local/share/kylver/extensions/kylver.clock");
    let xdg_hi = tmp.path().join("opt/hi/share");
    let xdg_lo = tmp.path().join("opt/lo/share");
    let hi_deco = xdg_hi.join("kylver/decorations/compact");
    let lo_deco = xdg_lo.join("kylver/decorations/compact");
    let cwd_repo = tmp.path().join("repo");
    let cwd_layout = cwd_repo.join("layouts/master");

    fs::create_dir_all(&data_home_ext).expect("mkdir data_home ext");
    fs::create_dir_all(&hi_deco).expect("mkdir hi deco");
    fs::create_dir_all(&lo_deco).expect("mkdir lo deco");
    fs::create_dir_all(&cwd_layout).expect("mkdir cwd layout");

    let env = XdgEnv {
        home: Some(home),
        xdg_data_dirs: Some(format!("{}:{}", xdg_hi.display(), xdg_lo.display())),
        cwd: Some(cwd_repo),
        ..XdgEnv::default()
    };

    // ~/.local/share/kylver/extensions wins over lower data dirs.
    assert_eq!(
        LiveSettingsHost::find_bundled_subdir_with(&env, None, "extensions", "kylver.clock"),
        data_home_ext
    );
    // Higher-priority $XDG_DATA_DIRS entry wins over lower entry.
    assert_eq!(
        LiveSettingsHost::find_bundled_subdir_with(&env, None, "decorations", "compact"),
        hi_deco
    );
    // Dev checkout fallback resolves when data dirs don't contain the layout.
    assert_eq!(
        LiveSettingsHost::find_bundled_subdir_with(&env, None, "layouts", "master"),
        cwd_layout
    );
}

#[test]
fn default_bar_layout_matches_five_zone_bundled_bar_spec() {
    let layout = default_bar_layout();
    assert_eq!(layout.left, vec!["kylver.workspaces"]);

    check_center_zones(&layout);
    assert_eq!(
        layout.right,
        vec![
            "kylver.perf",
            "kylver.media",
            "kylver.tray",
            "kylver.keyboard-layout",
            "kylver.bluetooth",
            "kylver.audio",
            "kylver.network",
            "kylver.notifications",
            "kylver.power",
            "kylver.monitor",
        ]
    );
    // Normalized layout must preserve exact membership with zero duplicates.
    assert_eq!(layout.clone().normalized(), layout);
}

#[test]
fn discover_cursor_themes_in_filters_valid_cursor_subdirectories() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let dir_a = tmp.path().join("icons_a");
    let dir_b = tmp.path().join("icons_b");
    fs::create_dir_all(dir_a.join("Adwaita/cursors")).expect("Adwaita");
    fs::create_dir_all(dir_a.join("hicolor/scalable")).expect("non-cursor icon theme");
    fs::create_dir_all(dir_a.join("default/cursors")).expect("default alias skipped");
    fs::create_dir_all(dir_a.join(".hidden/cursors")).expect("hidden skipped");
    fs::create_dir_all(dir_b.join("Bibata-Modern-Classic/cursors")).expect("Bibata");
    fs::create_dir_all(dir_b.join("Adwaita/cursors")).expect("duplicate");

    assert_eq!(
        discover_cursor_themes_in(&[dir_a, dir_b]),
        vec!["Adwaita".to_owned(), "Bibata-Modern-Classic".to_owned()]
    );
}

fn check_center_zones(layout: &BarLayoutConfig) {
    assert!(layout.center_begin.is_empty());
    assert_eq!(layout.center, vec!["kylver.clock"]);
    assert_eq!(
        layout.center_end,
        vec!["kylver.capture", "kylver.indicators", "kylver.stay-awake"]
    );
}
#[test]
fn live_settings_host_isolated_round_trips_input_autostart_and_command_history() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    fs::create_dir_all(tmp.path().join("data/icons/TestCursor/cursors")).expect("cursor dir");
    fs::create_dir_all(tmp.path().join("system/autostart")).expect("sys autostart dir");
    fs::write(
        tmp.path().join("system/autostart/sys-demo.desktop"),
        "[Desktop Entry]\nType=Application\nName=System Demo\nExec=sys-demo\n",
    )
    .expect("write sys autostart");
    let hist_path = paths.command_history.clone().expect("hist path");
    let mut hist = CommandHistoryStore::default();
    hist.record("foot", false, 100);
    hist.save_to_path(&hist_path).expect("save hist");

    let host = LiveSettingsHost::with_service_paths(
        paths,
        Some(tmp.path().join("config/keybinds.toml")),
        tmp.path().join("missing.sock"),
        None,
    );

    let loaded_input = host.load_input_config();
    assert_eq!(loaded_input.available_cursor_themes, vec!["TestCursor"]);
    let mut cfg = loaded_input.config;
    cfg.keyboard.layout = "us,fr".to_owned();
    cfg.cursor.theme = Some("TestCursor".to_owned());
    host.save_input_config(&cfg).expect("save input.toml");
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,fr");

    let autostart = host.list_autostart();
    assert_eq!(autostart.len(), 1);
    assert_eq!(autostart[0].id, "sys-demo");
    let disabled = host
        .set_autostart_enabled("sys-demo", false)
        .expect("disable sys-demo");
    assert_eq!(disabled.source, AutostartSource::SystemOverridden);
    let created = host
        .create_autostart(&NewAutostartSpec {
            name: "Backup Agent".to_owned(),
            exec: "backup-agent".to_owned(),
            ..NewAutostartSpec::default()
        })
        .expect("create user autostart");
    assert_eq!(created.source, AutostartSource::User);
    host.remove_autostart(&created.id)
        .expect("remove user autostart");

    host.clear_command_history()
        .expect("clear_command_history falls back to file path when IPC offline");
    assert!(CommandHistoryStore::load_from_path(&hist_path).is_empty());
}

#[test]
fn live_host_move_and_reorder_pins_preserve_custom_names_and_folders() {
    use kylver_services::{PinEntry, PinStore, PinnedChild};

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let pins_path = paths.pins.clone().expect("pins path");
    let store = PinStore::from_entries(vec![
        PinEntry::Item {
            id: "apps.foot".to_owned(),
            label: Some("My Terminal".to_owned()),
        },
        PinEntry::Folder {
            id: "folder.work".to_owned(),
            name: "Work".to_owned(),
            expanded: true,
            items: vec![
                PinnedChild {
                    id: "apps.zed".to_owned(),
                    label: Some("Editor".to_owned()),
                },
                PinnedChild {
                    id: "apps.firefox".to_owned(),
                    label: Some("Browser".to_owned()),
                },
            ],
        },
    ]);
    store.save(&pins_path).expect("save pins.toml");

    let host =
        LiveSettingsHost::with_service_paths(paths, None, tmp.path().join("missing.sock"), None);

    host.move_pin("apps.zed", 1)
        .expect("move zed down in folder");
    let items = host.pinned_items();
    assert_eq!(items[0].id, "apps.foot");
    assert_eq!(items[0].label, "My Terminal");
    assert_eq!(items[0].folder_id, None);
    assert!(!items[0].available);
    assert_eq!(items[1].id, "apps.firefox");
    assert_eq!(items[1].label, "Browser");
    assert_eq!(items[1].folder_name.as_deref(), Some("Work"));
    assert!(!items[1].available);
    assert_eq!(items[2].id, "apps.zed");
    assert_eq!(items[2].label, "Editor");
    assert_eq!(items[2].folder_name.as_deref(), Some("Work"));
    assert!(!items[2].available);

    host.reorder_pin("apps.foot", "apps.zed", true)
        .expect("move foot after folder");
    let reloaded = PinStore::load(&pins_path).expect("reload pins.toml");
    assert_eq!(reloaded.entries().len(), 2);
    match &reloaded.entries()[0] {
        PinEntry::Folder { name, items, .. } => {
            assert_eq!(name, "Work");
            assert_eq!(items[0].id, "apps.firefox");
            assert_eq!(items[0].label.as_deref(), Some("Browser"));
            assert_eq!(items[1].id, "apps.zed");
            assert_eq!(items[1].label.as_deref(), Some("Editor"));
        }
        other => panic!("expected folder first, got {other:?}"),
    }
    assert_eq!(
        reloaded.entries()[1],
        PinEntry::Item {
            id: "apps.foot".to_owned(),
            label: Some("My Terminal".to_owned()),
        }
    );
}
