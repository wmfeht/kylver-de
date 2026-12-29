// SPDX-License-Identifier: MIT

use super::*;

const FASTFETCH: PluginFixture = PluginFixture {
    source: ManifestSource::Bundled,
    dir_name: "kylver.fastfetch",
    manifest: include_str!("../../../../../sync/kylver.fastfetch/manifest.toml"),
    script: include_str!("../../../../../sync/kylver.fastfetch/sync.luau"),
};

const EXISTING_FASTFETCH_JSONC: &str = "\
{
  // Top Fastfetch comment
  \"$schema\": \"https://github.com/fastfetch-cli/fastfetch/raw/dev/doc/json_schema.json\",
  /* Keep custom logo notes */
  \"logo\": {
    \"type\": \"file\",
    \"source\": \"~/custom-logo.txt\",
    // Keep custom width
    \"width\": 40,
  },
  \"modules\": [
    \"title\",
    // Keep my custom module
    { \"type\": \"custom\", \"key\": \"Note\", \"format\": \"keep me\" },
  ],
  \"unrelated\": \"before\",
}
";

fn fastfetch_config_path(fx: &TestFixture) -> PathBuf {
    fx.xdg
        .config_home()
        .expect("cfg")
        .join("fastfetch/config.jsonc")
}

fn fastfetch_inputs(preset: &str) -> SyncRuntimeInputs {
    SyncRuntimeInputs {
        tokens: kylver_tokens::preset_by_name(preset).expect("preset tokens"),
        ..SyncRuntimeInputs::default()
    }
}

#[test]
fn fastfetch_fresh_config_preview_apply_repeat_and_revert() {
    let fx = TestFixture::new();
    fx.write_plugin(&FASTFETCH);
    let cfg_path = fastfetch_config_path(&fx);
    let svc = fx.build_service(
        MockDetectEnv::default().with_binary("fastfetch"),
        Arc::new(MockReloadRunner::new()),
    );
    let inputs = fastfetch_inputs("everfjord");

    let disabled = svc.run(None, false, &inputs).expect("disabled run");
    assert!(disabled.targets.is_empty());
    let auto_disabled = svc
        .run_if_auto_sync(Some("kylver.fastfetch"), &inputs)
        .expect("auto disabled run");
    assert!(auto_disabled.targets.is_empty());
    assert!(!cfg_path.exists());

    svc.set_target_mode("kylver.fastfetch", SyncTargetMode::Enabled)
        .expect("enable fastfetch");
    let preview = svc
        .preview(Some("kylver.fastfetch"), &inputs)
        .expect("preview");
    assert!(preview.targets[0].files[0].changed);
    assert!(
        preview.targets[0].files[0]
            .unified_diff
            .contains("data-raw")
    );
    assert!(!cfg_path.exists());

    let applied = svc
        .run(Some("kylver.fastfetch"), false, &inputs)
        .expect("apply");
    assert_eq!(applied.targets[0].status, SyncTargetState::Ok);
    let first_text = fs::read_to_string(&cfg_path).expect("read config");
    assert!(first_text.contains("210;222;228"));
    assert!(!first_text.contains("\"modules\""));

    let repeated = svc
        .run(Some("kylver.fastfetch"), false, &inputs)
        .expect("repeat apply");
    assert_eq!(repeated.targets[0].status, SyncTargetState::Skipped);
    assert_eq!(repeated.targets[0].files_written, 0);
    assert_eq!(repeated.targets[0].files_unchanged, 1);
    assert_eq!(
        fs::read_to_string(&cfg_path).expect("read config again"),
        first_text
    );

    let reverted = svc.revert("kylver.fastfetch").expect("revert");
    assert_eq!(reverted.status, SyncTargetState::Ok);
    assert!(!cfg_path.exists());
}

#[test]
fn fastfetch_existing_jsonc_preserves_comments_modules_and_later_edits() {
    let fx = TestFixture::new();
    fx.write_plugin(&FASTFETCH);
    let cfg_path = fastfetch_config_path(&fx);
    fs::create_dir_all(cfg_path.parent().expect("parent")).expect("mkdir fastfetch");
    fs::write(&cfg_path, EXISTING_FASTFETCH_JSONC).expect("write config.jsonc");

    let svc = fx.build_opted_in_service(
        MockDetectEnv::default().with_binary("fastfetch"),
        Arc::new(MockReloadRunner::new()),
    );
    let inputs = fastfetch_inputs("everfjord");

    let preview = svc
        .preview(Some("kylver.fastfetch"), &inputs)
        .expect("preview");
    let diff = &preview.targets[0].files[0].unified_diff;
    assert_contains(
        diff,
        &["-    \"type\": \"file\",", "+    \"type\": \"data-raw\","],
    );

    let applied = svc
        .run(Some("kylver.fastfetch"), false, &inputs)
        .expect("apply");
    assert_eq!(applied.targets[0].status, SyncTargetState::Ok);
    let merged = fs::read_to_string(&cfg_path).expect("read merged");
    assert_contains(
        &merged,
        &[
            "// Top Fastfetch comment",
            "/* Keep custom logo notes */",
            "// Keep custom width",
            "// Keep my custom module",
            "\"width\": 40,",
            "\"type\": \"data-raw\"",
            "\"keep me\"",
            "\"unrelated\": \"before\",",
        ],
    );

    let light_inputs = fastfetch_inputs("kylver-light");
    let recolored = svc
        .run(Some("kylver.fastfetch"), false, &light_inputs)
        .expect("recolor");
    assert_eq!(recolored.targets[0].status, SyncTargetState::Ok);
    let light_merged = fs::read_to_string(&cfg_path).expect("read light merged");
    assert_ne!(light_merged, merged);
    assert!(light_merged.contains("// Keep my custom module"));

    let edited = light_merged.replace("\"before\"", "\"after\"");
    fs::write(&cfg_path, &edited).expect("write later unrelated edit");

    let reverted = svc.revert("kylver.fastfetch").expect("revert");
    assert_eq!(reverted.status, SyncTargetState::Ok);
    let after_revert = fs::read_to_string(&cfg_path).expect("read reverted");
    assert_contains(
        &after_revert,
        &[
            "// Top Fastfetch comment",
            "/* Keep custom logo notes */",
            "// Keep custom width",
            "// Keep my custom module",
            "\"type\": \"file\"",
            "\"source\": \"~/custom-logo.txt\"",
            "\"width\": 40",
            "\"keep me\"",
            "\"unrelated\": \"after\"",
        ],
    );
    assert!(!after_revert.contains("data-raw"));
}
