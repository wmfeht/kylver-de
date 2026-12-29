// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::SyncRevertMode;

pub(super) const VSCODE_LIKE: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.vscode-test",
    manifest: r#"
id = "kylver.vscode-test"
name = "VS Code Test"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "editor"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/Code/User/settings.json"]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            {
                kind = "merge_json",
                path = "$XDG_CONFIG_HOME/Code/User/settings.json",
                create_if_missing = false,
                patch = {
                    ["workbench.colorTheme"] = "Kylver-" .. ctx.theme.tone,
                    ["workbench.colorCustomizations"] = {
                        ["editor.background"] = ctx.theme.surface.base,
                    },
                    ["editor.fontFamily"] = ctx.theme.typography.mono,
                },
            },
        },
    }
end
return Sync
"#,
};

pub(super) const CREATED_TARGETS: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.created",
    manifest: r#"
id = "kylver.created"
name = "Created Targets"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "editor"
default_mode = "always"

[permissions]
writes = [
    "$XDG_CONFIG_HOME/created/settings.json",
    "$XDG_CONFIG_HOME/created/block.conf",
    "$XDG_CONFIG_HOME/created/theme.conf",
    "$XDG_CONFIG_HOME/created/current.conf",
]
"#,
    script: r##"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            {
                kind = "merge_json",
                path = "$XDG_CONFIG_HOME/created/settings.json",
                create_if_missing = true,
                patch = {
                    ["workbench.colorTheme"] = "Kylver-" .. ctx.theme.tone,
                },
            },
            {
                kind = "managed_block",
                path = "$XDG_CONFIG_HOME/created/block.conf",
                marker = "kylver.created",
                comment = "#",
                create_if_missing = true,
                content = "include theme.conf",
            },
            {
                kind = "write",
                path = "$XDG_CONFIG_HOME/created/theme.conf",
                content = "bg=" .. ctx.theme.surface.base .. "\n",
            },
            {
                kind = "symlink",
                path = "$XDG_CONFIG_HOME/created/current.conf",
                target = "theme.conf",
            },
        },
    }
end
return Sync
"##,
};

const ALACRITTY_AND_GTK: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.toml-ini",
    manifest: r#"
id = "kylver.toml-ini"
name = "TOML and INI"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = [
    "$XDG_CONFIG_HOME/alacritty/alacritty.toml",
    "$XDG_CONFIG_HOME/gtk-3.0/settings.ini",
]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            {
                kind = "merge_toml",
                path = "$XDG_CONFIG_HOME/alacritty/alacritty.toml",
                create_if_missing = false,
                append_arrays = { "general.import" },
                patch = {
                    general = {
                        import = { "~/.config/alacritty/kylver-theme.toml" },
                    },
                    colors = {
                        primary = {
                            background = ctx.theme.surface.base,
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
                        ["gtk-application-prefer-dark-theme"] = not ctx.theme.is_light,
                        ["gtk-cursor-theme-size"] = 24,
                    },
                },
            },
        },
    }
end
return Sync
"#,
};

#[test]
fn revert_preserves_post_sync_vscode_word_wrap_across_resync() {
    let fx = TestFixture::new();
    fx.write_plugin(&VSCODE_LIKE);
    let settings_path = fx
        .xdg
        .config_home()
        .expect("cfg")
        .join("Code/User/settings.json");
    fs::create_dir_all(settings_path.parent().expect("parent")).expect("mkdir");
    fs::write(
        &settings_path,
        r#"{
  "editor.wordWrap": "off",
  "workbench.colorTheme": "Default Dark Modern"
}
"#,
    )
    .expect("write settings.json");

    let svc =
        fx.build_opted_in_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    let inputs = SyncRuntimeInputs::default();

    svc.run(None, false, &inputs).expect("first sync");
    svc.set_default_tone(ThemeTone::Darker);
    svc.run(None, false, &inputs).expect("second sync");

    let mut current: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("json");
    current["editor.wordWrap"] = serde_json::json!("on");
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&current).expect("serialize"),
    )
    .expect("write edited");

    let outcome = svc.revert("kylver.vscode-test").expect("revert");
    assert_eq!(outcome.status, SyncTargetState::Ok);
    assert_eq!(outcome.files_written, 1);

    let after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read after"))
            .expect("json after");
    assert_eq!(after["editor.wordWrap"], "on");
    assert_eq!(after["workbench.colorTheme"], "Default Dark Modern");
    assert!(after.get("workbench.colorCustomizations").is_none());
    assert!(after.get("editor.fontFamily").is_none());
}

#[test]
fn revert_conflicts_on_owned_key_edit_or_invalid_json_and_supports_keep_and_force() {
    let fx = TestFixture::new();
    fx.write_plugin(&VSCODE_LIKE);
    let settings_path = fx
        .xdg
        .config_home()
        .expect("cfg")
        .join("Code/User/settings.json");
    fs::create_dir_all(settings_path.parent().expect("parent")).expect("mkdir");
    let orig = "{\n  \"editor.wordWrap\": \"off\",\n  \"workbench.colorTheme\": \"Default Dark Modern\"\n}\n";
    fs::write(&settings_path, orig).expect("write orig");

    let svc =
        fx.build_opted_in_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    let inputs = SyncRuntimeInputs::default();
    svc.run(None, false, &inputs).expect("sync");

    let mut modified: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("json");
    modified["workbench.colorTheme"] = serde_json::json!("Solarized Dark");
    let modified_text = serde_json::to_string_pretty(&modified).expect("serialize");
    fs::write(&settings_path, &modified_text).expect("edit owned key");

    let conflict = svc
        .revert_with_mode("kylver.vscode-test", SyncRevertMode::Safe)
        .expect("safe revert");
    assert_eq!(conflict.status, SyncTargetState::Conflict);
    assert_eq!(
        conflict.conflicts,
        vec![settings_path.to_string_lossy().into_owned()]
    );
    assert_eq!(
        fs::read_to_string(&settings_path).expect("still modified"),
        modified_text
    );

    fs::write(&settings_path, "{ not valid json").expect("corrupt json");
    let parse_conflict = svc
        .revert_with_mode("kylver.vscode-test", SyncRevertMode::Safe)
        .expect("safe revert on corrupt json");
    assert_eq!(parse_conflict.status, SyncTargetState::Conflict);

    let forced = svc
        .revert_with_mode("kylver.vscode-test", SyncRevertMode::Force)
        .expect("force revert");
    assert_eq!(forced.status, SyncTargetState::Ok);
    assert_eq!(fs::read_to_string(&settings_path).expect("restored"), orig);

    svc.run(None, false, &inputs).expect("re-sync");
    fs::write(&settings_path, &modified_text).expect("edit owned key again");
    let kept = svc
        .revert_with_mode("kylver.vscode-test", SyncRevertMode::Keep)
        .expect("keep and untrack");
    assert_eq!(kept.status, SyncTargetState::Ok);
    assert_eq!(
        fs::read_to_string(&settings_path).expect("kept"),
        modified_text
    );
    assert!(
        SyncLedger::load_from_path(&fx.ledger_path)
            .expect("load ledger")
            .targets
            .is_empty()
    );
}

#[test]
fn revert_handles_newly_created_files_and_managed_blocks_with_post_sync_edits() {
    let fx = TestFixture::new();
    fx.write_plugin(&CREATED_TARGETS);
    let dir = fx.xdg.config_home().expect("cfg").join("created");
    let json_path = dir.join("settings.json");
    let block_path = dir.join("block.conf");
    let write_path = dir.join("theme.conf");
    let link_path = dir.join("current.conf");

    let svc =
        fx.build_opted_in_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    svc.run(None, false, &SyncRuntimeInputs::default())
        .expect("sync");

    let mut json_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).expect("read json")).expect("json");
    json_val["editor.wordWrap"] = serde_json::json!("on");
    fs::write(
        &json_path,
        serde_json::to_string_pretty(&json_val).expect("serialize"),
    )
    .expect("edit created json");

    let mut block_text = fs::read_to_string(&block_path).expect("read block");
    block_text.push_str("font_size 15\n");
    fs::write(&block_path, block_text).expect("edit created block");

    fs::write(&write_path, "bg=#ffffff\n# custom\n").expect("edit created write file");

    let conflict = svc
        .revert_with_mode("kylver.created", SyncRevertMode::Safe)
        .expect("safe revert");
    assert_eq!(conflict.status, SyncTargetState::Conflict);
    assert_eq!(
        conflict.conflicts,
        vec![write_path.to_string_lossy().into_owned()]
    );
    assert!(block_path.exists());
    assert!(link_path.exists());

    let orig_write = format!("bg={}\n", SyncRuntimeInputs::default().tokens.surface.base);
    fs::write(&write_path, orig_write).expect("restore write file");

    let reverted = svc
        .revert_with_mode("kylver.created", SyncRevertMode::Safe)
        .expect("safe revert after restoring write file");
    assert_eq!(reverted.status, SyncTargetState::Ok);
    assert!(!write_path.exists());
    assert!(fs::symlink_metadata(&link_path).is_err());

    let remaining_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).expect("read remaining json"))
            .expect("json");
    assert_eq!(
        remaining_json,
        serde_json::json!({ "editor.wordWrap": "on" })
    );

    let remaining_block = fs::read_to_string(&block_path).expect("read remaining block");
    assert!(!remaining_block.contains("BEGIN KYLVER SYNC"));
    assert_eq!(remaining_block, "font_size 15\n");
}

#[test]
fn revert_preserves_toml_append_arrays_comments_and_ini_user_edits() {
    let fx = TestFixture::new();
    fx.write_plugin(&ALACRITTY_AND_GTK);
    let cfg = fx.xdg.config_home().expect("cfg");
    let toml_path = cfg.join("alacritty/alacritty.toml");
    let ini_path = cfg.join("gtk-3.0/settings.ini");
    fs::create_dir_all(toml_path.parent().expect("parent")).expect("mkdir alacritty");
    fs::create_dir_all(ini_path.parent().expect("parent")).expect("mkdir gtk");

    fs::write(
        &toml_path,
        "# top comment\n[general]\nimport = [\"~/.config/alacritty/user.toml\"]\n\n[colors.primary]\nbackground = \"#111111\" # bg comment\n",
    )
    .expect("write toml");
    fs::write(
        &ini_path,
        "# gtk comment\n[Settings]\ngtk-application-prefer-dark-theme = false\n",
    )
    .expect("write ini");

    let svc =
        fx.build_opted_in_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    svc.run(None, false, &SyncRuntimeInputs::default())
        .expect("sync");

    let edited_toml = fs::read_to_string(&toml_path).expect("read toml").replace(
        "\"~/.config/alacritty/kylver-theme.toml\"",
        "\"~/.config/alacritty/kylver-theme.toml\", \"~/.config/alacritty/extra.toml\"",
    ) + "\n[window]\nopacity = 0.9\n";
    fs::write(&toml_path, edited_toml).expect("edit toml");

    let mut edited_ini = fs::read_to_string(&ini_path).expect("read ini");
    edited_ini.push_str("gtk-font-name = Inter 11\n");
    fs::write(&ini_path, edited_ini).expect("edit ini");

    let rev = svc.revert("kylver.toml-ini").expect("revert");
    assert_eq!(rev.status, SyncTargetState::Ok);

    let after_toml = fs::read_to_string(&toml_path).expect("after toml");
    assert_contains(
        &after_toml,
        &[
            "# top comment",
            "# bg comment",
            "background = \"#111111\"",
            "~/.config/alacritty/user.toml",
            "~/.config/alacritty/extra.toml",
            "opacity = 0.9",
        ],
    );
    assert!(!after_toml.contains("kylver-theme.toml"));

    let after_ini = fs::read_to_string(&ini_path).expect("after ini");
    assert_contains(
        &after_ini,
        &[
            "# gtk comment",
            "gtk-application-prefer-dark-theme = false",
            "gtk-font-name = Inter 11",
        ],
    );
    assert!(!after_ini.contains("gtk-cursor-theme-size"));
}

#[test]
fn legacy_ledger_without_owned_keys_conflicts_when_merged_file_drifted() {
    let fx = TestFixture::new();
    fx.write_plugin(&VSCODE_LIKE);
    let settings_path = fx
        .xdg
        .config_home()
        .expect("cfg")
        .join("Code/User/settings.json");
    fs::create_dir_all(settings_path.parent().expect("parent")).expect("mkdir");
    fs::write(&settings_path, "{\n  \"editor.wordWrap\": \"off\"\n}\n").expect("write");

    let svc =
        fx.build_opted_in_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    svc.run(None, false, &SyncRuntimeInputs::default())
        .expect("sync");

    let mut ledger = SyncLedger::load_from_path(&fx.ledger_path).expect("load ledger");
    let rec = ledger
        .targets
        .get_mut("kylver.vscode-test")
        .expect("entry")
        .owned_files
        .get_mut(&settings_path.to_string_lossy().into_owned())
        .expect("record");
    rec.owned_keys.clear();
    ledger.save_to_path(&fx.ledger_path).expect("save legacy");

    let mut current: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("json");
    current["editor.wordWrap"] = serde_json::json!("on");
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&current).expect("serialize"),
    )
    .expect("edit");

    let outcome = svc.revert("kylver.vscode-test").expect("revert");
    assert_eq!(outcome.status, SyncTargetState::Conflict);
}

fn resync_with_ledger_mutation(
    mutate: impl FnOnce(&mut OwnedFileRecord),
) -> (TestFixture, SyncService, PathBuf, String, String) {
    let fx = TestFixture::new();
    fx.write_plugin(&VSCODE_LIKE);
    let settings_path = fx
        .xdg
        .config_home()
        .expect("cfg")
        .join("Code/User/settings.json");
    fs::create_dir_all(settings_path.parent().expect("parent")).expect("mkdir");
    let original =
        "{\n  \"editor.wordWrap\": \"off\",\n  \"workbench.colorTheme\": \"Default Dark Modern\"\n}\n"
            .to_owned();
    fs::write(&settings_path, &original).expect("write");

    let svc =
        fx.build_opted_in_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    let inputs = SyncRuntimeInputs::default();
    svc.run(None, false, &inputs).expect("first sync");

    let key = settings_path.to_string_lossy().into_owned();
    let mut ledger = SyncLedger::load_from_path(&fx.ledger_path).expect("load ledger");
    let record = ledger
        .targets
        .get_mut("kylver.vscode-test")
        .expect("entry")
        .owned_files
        .get_mut(&key)
        .expect("record");
    mutate(record);
    ledger.save_to_path(&fx.ledger_path).expect("save ledger");

    svc.set_default_tone(ThemeTone::Darker);
    svc.run(None, false, &inputs).expect("second sync");
    (fx, svc, settings_path, key, original)
}

fn edit_word_wrap_on(settings_path: &Path) -> String {
    let mut current: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(settings_path).expect("read")).expect("json");
    current["editor.wordWrap"] = serde_json::json!("on");
    let edited = serde_json::to_string_pretty(&current).expect("serialize");
    fs::write(settings_path, &edited).expect("edit");
    edited
}

#[test]
fn legacy_ledger_resync_does_not_adopt_previous_sync_values_as_original() {
    let (fx, svc, settings_path, key, original) =
        resync_with_ledger_mutation(|rec| rec.owned_keys.clear());

    let after_resync = SyncLedger::load_from_path(&fx.ledger_path).expect("reload ledger");
    assert!(
        after_resync.targets["kylver.vscode-test"].owned_files[&key]
            .owned_keys
            .is_empty()
    );

    let edited = edit_word_wrap_on(&settings_path);
    let conflict = svc
        .revert_with_mode("kylver.vscode-test", SyncRevertMode::Safe)
        .expect("safe revert");
    assert_eq!(conflict.status, SyncTargetState::Conflict);
    assert_eq!(conflict.conflicts, vec![key]);
    assert_eq!(
        fs::read_to_string(&settings_path).expect("still edited"),
        edited
    );
    assert!(
        SyncLedger::load_from_path(&fx.ledger_path)
            .expect("ledger still tracked")
            .targets
            .contains_key("kylver.vscode-test")
    );

    let forced = svc
        .revert_with_mode("kylver.vscode-test", SyncRevertMode::Force)
        .expect("force revert");
    assert_eq!(forced.status, SyncTargetState::Ok);
    assert_eq!(
        fs::read_to_string(&settings_path).expect("restored"),
        original
    );
}

#[test]
fn resync_with_mismatched_op_kind_does_not_adopt_previous_sync_values_as_original() {
    let (fx, svc, settings_path, key, _original) =
        resync_with_ledger_mutation(|rec| rec.op_kind = "write".to_owned());

    let after_resync = SyncLedger::load_from_path(&fx.ledger_path).expect("reload ledger");
    assert!(
        after_resync.targets["kylver.vscode-test"].owned_files[&key]
            .owned_keys
            .is_empty()
    );

    edit_word_wrap_on(&settings_path);
    let conflict = svc
        .revert_with_mode("kylver.vscode-test", SyncRevertMode::Safe)
        .expect("safe revert");
    assert_eq!(conflict.status, SyncTargetState::Conflict);
    assert_eq!(conflict.conflicts, vec![key]);
}

#[cfg(unix)]
#[test]
fn drifted_symlink_conflicts_on_safe_revert_and_deletes_on_force() {
    let fx = TestFixture::new();
    fx.write_plugin(&CREATED_TARGETS);
    let dir = fx.xdg.config_home().expect("cfg").join("created");
    let link_path = dir.join("current.conf");

    let svc =
        fx.build_opted_in_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    svc.run(None, false, &SyncRuntimeInputs::default())
        .expect("sync");

    fs::remove_file(&link_path).expect("rm symlink");
    std::os::unix::fs::symlink("other.conf", &link_path).expect("relink");

    let conflict = svc
        .revert_with_mode("kylver.created", SyncRevertMode::Safe)
        .expect("safe revert");
    assert_eq!(conflict.status, SyncTargetState::Conflict);
    assert_eq!(
        conflict.conflicts,
        vec![link_path.to_string_lossy().into_owned()]
    );
    assert!(fs::symlink_metadata(&link_path).is_ok());

    let forced = svc
        .revert_with_mode("kylver.created", SyncRevertMode::Force)
        .expect("force revert");
    assert_eq!(forced.status, SyncTargetState::Ok);
    assert!(fs::symlink_metadata(&link_path).is_err());
}

#[test]
fn revert_conflicts_on_duplicate_owned_ini_keys_and_sections_but_keeps_unrelated_duplicates() {
    let fx = TestFixture::new();
    fx.write_plugin(&ALACRITTY_AND_GTK);
    let cfg = fx.xdg.config_home().expect("cfg");
    let toml_path = cfg.join("alacritty/alacritty.toml");
    let ini_path = cfg.join("gtk-3.0/settings.ini");
    fs::create_dir_all(toml_path.parent().expect("parent")).expect("mkdir alacritty");
    fs::create_dir_all(ini_path.parent().expect("parent")).expect("mkdir gtk");

    fs::write(&toml_path, "[general]\nimport = []\n").expect("write toml");
    fs::write(
        &ini_path,
        "[Settings]\ngtk-application-prefer-dark-theme = false\n",
    )
    .expect("write ini");

    let svc =
        fx.build_opted_in_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    svc.run(None, false, &SyncRuntimeInputs::default())
        .expect("sync");
    let synced_ini = fs::read_to_string(&ini_path).expect("read synced ini");
    let ini_key = ini_path.to_string_lossy().into_owned();

    let same_section_dup = format!("{synced_ini}gtk-cursor-theme-size = 32\n");
    fs::write(&ini_path, &same_section_dup).expect("write same-section dup");
    let conflict = svc
        .revert_with_mode("kylver.toml-ini", SyncRevertMode::Safe)
        .expect("safe revert same-section dup");
    assert_eq!(conflict.status, SyncTargetState::Conflict);
    assert_eq!(conflict.conflicts, vec![ini_key.clone()]);
    assert_eq!(
        fs::read_to_string(&ini_path).expect("still intact"),
        same_section_dup
    );

    let dup_section =
        format!("{synced_ini}\n[Settings]\ngtk-application-prefer-dark-theme = true\n");
    fs::write(&ini_path, &dup_section).expect("write dup section");
    let section_conflict = svc
        .revert_with_mode("kylver.toml-ini", SyncRevertMode::Safe)
        .expect("safe revert dup section");
    assert_eq!(section_conflict.status, SyncTargetState::Conflict);
    assert_eq!(section_conflict.conflicts, vec![ini_key]);
    assert_eq!(
        fs::read_to_string(&ini_path).expect("still intact"),
        dup_section
    );

    let unrelated_dup = format!("{synced_ini}gtk-font-name = Inter 11\ngtk-font-name = Inter 12\n");
    fs::write(&ini_path, unrelated_dup).expect("write unrelated dup");
    let reverted = svc
        .revert_with_mode("kylver.toml-ini", SyncRevertMode::Safe)
        .expect("safe revert unrelated dup");
    assert_eq!(reverted.status, SyncTargetState::Ok);
    let after_ini = fs::read_to_string(&ini_path).expect("read after revert");
    assert_contains(
        &after_ini,
        &[
            "gtk-application-prefer-dark-theme = false",
            "gtk-font-name = Inter 11",
            "gtk-font-name = Inter 12",
        ],
    );
    assert!(!after_ini.contains("gtk-cursor-theme-size"));
}
