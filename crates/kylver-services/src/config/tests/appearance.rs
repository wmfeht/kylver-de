// SPDX-License-Identifier: MIT

use tempfile::TempDir;

use super::*;

#[test]
fn appearance_config_defaults_and_partial_overrides() {
    let empty = ShellConfig::from_toml_str("").expect("empty toml parses");
    assert!(empty.appearance.diffuse_backdrop);
    assert!(empty.appearance.live_preview_on_navigate);

    let partial = ShellConfig::from_toml_str(
        r#"
[appearance]
diffuse_backdrop = false
"#,
    )
    .expect("partial appearance parses");
    assert!(!partial.appearance.diffuse_backdrop);
    assert!(partial.appearance.live_preview_on_navigate);

    let disabled = ShellConfig::from_toml_str(
        r#"
[appearance]
diffuse_backdrop = false
live_preview_on_navigate = false
"#,
    )
    .expect("full appearance parses");
    assert!(!disabled.appearance.diffuse_backdrop);
    assert!(!disabled.appearance.live_preview_on_navigate);
}

#[test]
fn appearance_config_layered_and_diff_round_trip() {
    let dir = TempDir::new().expect("tempdir");
    let sys_path = dir.path().join("system.toml");
    let user_path = dir.path().join("user.toml");
    std::fs::write(
        &sys_path,
        "[appearance]\ndiffuse_backdrop = false\nlive_preview_on_navigate = true\n",
    )
    .expect("write system layer");
    std::fs::write(
        &user_path,
        "[appearance]\nlive_preview_on_navigate = false\n",
    )
    .expect("write user layer");

    let layers = [sys_path.clone(), user_path.clone()];
    let loaded = ShellConfig::load_layered(&layers).expect("load layered");
    assert!(!loaded.appearance.diffuse_backdrop);
    assert!(!loaded.appearance.live_preview_on_navigate);

    let mut next = loaded.clone();
    next.appearance.diffuse_backdrop = true;
    ShellConfig::save_diff_atomic(&user_path, &loaded, &next).expect("save diff");

    let reloaded = ShellConfig::load_layered(&layers).expect("reload layered");
    assert!(reloaded.appearance.diffuse_backdrop);
    assert!(!reloaded.appearance.live_preview_on_navigate);
}
