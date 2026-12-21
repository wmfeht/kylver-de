// SPDX-License-Identifier: MIT

use super::revert::{CREATED_TARGETS, VSCODE_LIKE};
use super::*;
use kylver_protocol::ipc::SyncRevertMode;

const TOML_APPEND_STAGE: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.toml-append",
    manifest: r#"
id = "kylver.toml-append"
name = "TOML Append"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/append/app.toml"]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    local item = ctx.theme.tone == "darker" and "b.toml" or "a.toml"
    return {
        ops = {
            {
                kind = "merge_toml",
                path = "$XDG_CONFIG_HOME/append/app.toml",
                create_if_missing = false,
                append_arrays = { "general.import" },
                patch = {
                    general = { import = { item } },
                },
            },
        },
    }
end
return Sync
"#,
};

const SHAPE_SHIFT_JSON: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.shape-json",
    manifest: r#"
id = "kylver.shape-json"
name = "Shape JSON"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "editor"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/shape/settings.json"]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    local b = ctx.theme.tone == "darker" and 2 or 1
    return {
        ops = {
            {
                kind = "merge_json",
                path = "$XDG_CONFIG_HOME/shape/settings.json",
                create_if_missing = false,
                patch = {
                    a = { b = b },
                },
            },
        },
    }
end
return Sync
"#,
};

const SHAPE_OBJ_TO_SCALAR_JSON: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.obj-scalar",
    manifest: r#"
id = "kylver.obj-scalar"
name = "Object To Scalar"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "editor"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/shape/settings.json"]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    local a
    if ctx.theme.tone == "darker" then
        a = "scalar"
    else
        a = { b = 1 }
    end
    return {
        ops = {
            {
                kind = "merge_json",
                path = "$XDG_CONFIG_HOME/shape/settings.json",
                create_if_missing = false,
                patch = { a = a },
            },
        },
    }
end
return Sync
"#,
};

#[test]
fn revert_toml_create_then_append_and_empty_array_preserve_expected_state() {
    let fx = TestFixture::new();
    fx.write_plugin(&TOML_APPEND_STAGE);
    let toml_path = fx.xdg.config_home().expect("cfg").join("append/app.toml");
    fs::create_dir_all(toml_path.parent().expect("parent")).expect("mkdir");
    fs::write(&toml_path, "[window]\nopacity = 0.85\n").expect("write");

    let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    let inputs = SyncRuntimeInputs::default();
    svc.run(None, false, &inputs).expect("sync 1");
    svc.set_global_tone(ThemeTone::Darker).expect("tone");
    svc.run(None, false, &inputs).expect("sync 2");

    let outcome = svc.revert("kylver.toml-append").expect("revert");
    assert_eq!(outcome.status, SyncTargetState::Ok);
    let after = fs::read_to_string(&toml_path).expect("read after");
    assert_eq!(after.trim(), "[window]\nopacity = 0.85");

    fs::write(&toml_path, "[general]\nimport = []\n").expect("write empty arr");
    svc.set_global_tone(ThemeTone::Default).expect("tone");
    svc.run(None, false, &inputs).expect("sync 1 empty");
    svc.set_global_tone(ThemeTone::Darker).expect("tone");
    svc.run(None, false, &inputs).expect("sync 2 empty");

    let outcome_empty = svc.revert("kylver.toml-append").expect("revert empty");
    assert_eq!(outcome_empty.status, SyncTargetState::Ok);
    let after_empty = fs::read_to_string(&toml_path).expect("read after empty");
    assert_eq!(after_empty.trim(), "[general]\nimport = []");
}

#[test]
fn revert_toml_create_then_append_preserves_user_added_items() {
    let fx = TestFixture::new();
    fx.write_plugin(&TOML_APPEND_STAGE);
    let toml_path = fx.xdg.config_home().expect("cfg").join("append/app.toml");
    fs::create_dir_all(toml_path.parent().expect("parent")).expect("mkdir");
    fs::write(&toml_path, "").expect("write empty");

    let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    let inputs = SyncRuntimeInputs::default();
    svc.run(None, false, &inputs).expect("sync 1");
    svc.set_global_tone(ThemeTone::Darker).expect("tone");
    svc.run(None, false, &inputs).expect("sync 2");

    let edited = fs::read_to_string(&toml_path)
        .expect("read")
        .replace("\"b.toml\"", "\"b.toml\", \"user.toml\"");
    fs::write(&toml_path, edited).expect("edit");

    let outcome = svc.revert("kylver.toml-append").expect("revert");
    assert_eq!(outcome.status, SyncTargetState::Ok);
    let after = fs::read_to_string(&toml_path).expect("read after");
    assert_contains(&after, &["user.toml"]);
    assert!(!after.contains("a.toml"));
    assert!(!after.contains("b.toml"));
}

#[test]
fn revert_toml_scalar_replaced_by_array_then_append_restores_scalar_or_conflicts() {
    let fx = TestFixture::new();
    fx.write_plugin(&TOML_APPEND_STAGE);
    let toml_path = fx.xdg.config_home().expect("cfg").join("append/app.toml");
    fs::create_dir_all(toml_path.parent().expect("parent")).expect("mkdir");
    fs::write(&toml_path, "[general]\nimport = \"legacy.toml\"\n").expect("write");

    let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    let inputs = SyncRuntimeInputs::default();
    svc.run(None, false, &inputs).expect("sync 1");
    svc.set_global_tone(ThemeTone::Darker).expect("tone");
    svc.run(None, false, &inputs).expect("sync 2");

    let edited = fs::read_to_string(&toml_path)
        .expect("read")
        .replace("\"b.toml\"", "\"b.toml\", \"c.toml\"");
    fs::write(&toml_path, &edited).expect("edit");
    let conflict = svc
        .revert_with_mode("kylver.toml-append", SyncRevertMode::Safe)
        .expect("conflict");
    assert_eq!(conflict.status, SyncTargetState::Conflict);

    fs::write(&toml_path, edited.replace(", \"c.toml\"", "")).expect("undo user edit");
    let ok = svc.revert("kylver.toml-append").expect("revert");
    assert_eq!(ok.status, SyncTargetState::Ok);
    assert_eq!(
        fs::read_to_string(&toml_path).expect("after").trim(),
        "[general]\nimport = \"legacy.toml\""
    );
}

#[test]
fn revert_handles_scalar_object_and_object_scalar_transitions_across_resyncs() {
    let fx = TestFixture::new();
    fx.write_plugin(&SHAPE_SHIFT_JSON);
    let settings_path = fx
        .xdg
        .config_home()
        .expect("cfg")
        .join("shape/settings.json");
    fs::create_dir_all(settings_path.parent().expect("parent")).expect("mkdir");
    fs::write(
        &settings_path,
        "{\n  \"a\": \"foo\",\n  \"editor.wordWrap\": \"off\"\n}\n",
    )
    .expect("write");

    let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    let inputs = SyncRuntimeInputs::default();
    svc.run(None, false, &inputs).expect("sync 1");
    svc.set_global_tone(ThemeTone::Darker).expect("tone");
    svc.run(None, false, &inputs).expect("sync 2");

    let mut cur: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("json");
    cur["a"]["b"] = serde_json::json!(99);
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&cur).expect("ser"),
    )
    .expect("edit b");
    let conflict = svc
        .revert_with_mode("kylver.shape-json", SyncRevertMode::Safe)
        .expect("conflict");
    assert_eq!(conflict.status, SyncTargetState::Conflict);

    cur["a"]["b"] = serde_json::json!(2);
    cur["editor.wordWrap"] = serde_json::json!("on");
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&cur).expect("ser"),
    )
    .expect("edit");

    let reverted = svc.revert("kylver.shape-json").expect("revert");
    assert_eq!(reverted.status, SyncTargetState::Ok);
    let after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("after")).expect("json");
    assert_eq!(
        after,
        serde_json::json!({ "a": "foo", "editor.wordWrap": "on" })
    );
}

#[test]
fn revert_object_to_scalar_restores_pre_first_sync_value_and_removes_created_object() {
    let fx = TestFixture::new();
    fx.write_plugin(&SHAPE_OBJ_TO_SCALAR_JSON);
    let settings_path = fx
        .xdg
        .config_home()
        .expect("cfg")
        .join("shape/settings.json");
    fs::create_dir_all(settings_path.parent().expect("parent")).expect("mkdir");
    fs::write(
        &settings_path,
        "{\n  \"a\": { \"b\": 10, \"keep\": true },\n  \"editor.wordWrap\": \"off\"\n}\n",
    )
    .expect("write");

    let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    let inputs = SyncRuntimeInputs::default();
    svc.run(None, false, &inputs).expect("sync 1");
    svc.set_global_tone(ThemeTone::Darker).expect("tone");
    svc.run(None, false, &inputs).expect("sync 2");

    let mut cur: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("json");
    cur["editor.wordWrap"] = serde_json::json!("on");
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&cur).expect("ser"),
    )
    .expect("edit");

    let reverted = svc.revert("kylver.obj-scalar").expect("revert");
    assert_eq!(reverted.status, SyncTargetState::Ok);
    let after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("after")).expect("json");
    assert_eq!(
        after,
        serde_json::json!({ "a": { "b": 10, "keep": true }, "editor.wordWrap": "on" })
    );

    fs::write(&settings_path, "{\n  \"editor.wordWrap\": \"off\"\n}\n").expect("write created");
    svc.set_global_tone(ThemeTone::Default).expect("tone");
    svc.run(None, false, &inputs).expect("sync 1 created");
    svc.set_global_tone(ThemeTone::Darker).expect("tone");
    svc.run(None, false, &inputs).expect("sync 2 created");

    let reverted_created = svc.revert("kylver.obj-scalar").expect("revert created");
    assert_eq!(reverted_created.status, SyncTargetState::Ok);
    let after_created: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("after created"))
            .expect("json");
    assert_eq!(
        after_created,
        serde_json::json!({ "editor.wordWrap": "off" })
    );
}

#[cfg(unix)]
#[test]
fn keep_mode_untracks_when_tracked_regular_file_was_replaced_by_symlink() {
    let fx = TestFixture::new();
    fx.write_plugin(&VSCODE_LIKE);
    let settings_path = fx
        .xdg
        .config_home()
        .expect("cfg")
        .join("Code/User/settings.json");
    let external = fx
        .xdg
        .config_home()
        .expect("cfg")
        .join("dotfiles-settings.json");
    fs::create_dir_all(settings_path.parent().expect("parent")).expect("mkdir");
    fs::write(&settings_path, "{}\n").expect("write settings");
    fs::write(&external, "{\"dotfiles\": true}\n").expect("write external");

    let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    svc.run(None, false, &SyncRuntimeInputs::default())
        .expect("sync");

    fs::remove_file(&settings_path).expect("rm regular");
    std::os::unix::fs::symlink(&external, &settings_path).expect("symlink");

    let kept = svc
        .revert_with_mode("kylver.vscode-test", SyncRevertMode::Keep)
        .expect("keep mode");
    assert_eq!(kept.status, SyncTargetState::Ok);
    assert!(
        fs::symlink_metadata(&settings_path)
            .expect("meta")
            .file_type()
            .is_symlink()
    );
    assert!(
        SyncLedger::load_from_path(&fx.ledger_path)
            .expect("load ledger")
            .targets
            .is_empty()
    );
}

#[test]
fn safe_revert_conflicts_on_corrupt_managed_block_and_invalid_utf8() {
    let fx = TestFixture::new();
    fx.write_plugin(&CREATED_TARGETS);
    let dir = fx.xdg.config_home().expect("cfg").join("created");
    let block_path = dir.join("block.conf");

    let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
    svc.run(None, false, &SyncRuntimeInputs::default())
        .expect("sync");

    fs::write(&block_path, "# BEGIN KYLVER SYNC kylver.created\norphan\n").expect("corrupt marker");
    let marker_conflict = svc
        .revert_with_mode("kylver.created", SyncRevertMode::Safe)
        .expect("safe revert marker");
    assert_eq!(marker_conflict.status, SyncTargetState::Conflict);
    assert_eq!(
        marker_conflict.conflicts,
        vec![block_path.to_string_lossy().into_owned()]
    );

    fs::write(&block_path, [0xff, 0xfe, 0xfd]).expect("invalid utf8");
    let utf8_conflict = svc
        .revert_with_mode("kylver.created", SyncRevertMode::Safe)
        .expect("safe revert utf8");
    assert_eq!(utf8_conflict.status, SyncTargetState::Conflict);
    assert_eq!(
        utf8_conflict.conflicts,
        vec![block_path.to_string_lossy().into_owned()]
    );
}
