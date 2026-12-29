// SPDX-License-Identifier: MIT

use tempfile::TempDir;

use super::*;

#[test]
fn clipboard_and_emoji_config_defaults_and_clamping() {
    let empty = ShellConfig::from_toml_str("").expect("empty toml parses");
    assert_eq!(empty.clipboard.max_visible, 50);
    assert_eq!(empty.clipboard.decode_max_px, 320);
    assert_eq!(empty.emoji.columns, 10);
    assert_eq!(empty.emoji.max_recents, 32);
    assert!(empty.emoji.emojis_path.is_empty());

    let clamped_low = ShellConfig::from_toml_str(
        r#"
[clipboard]
max_visible = 1
decode_max_px = 16

[emoji]
columns = 1
max_recents = 2
emojis_path = "  /tmp/emojis.json  "
"#,
    )
    .expect("low values parse and clamp");
    assert_eq!(clamped_low.clipboard.max_visible, 10);
    assert_eq!(clamped_low.clipboard.decode_max_px, 128);
    assert_eq!(clamped_low.emoji.columns, 4);
    assert_eq!(clamped_low.emoji.max_recents, 8);
    assert_eq!(clamped_low.emoji.emojis_path, "/tmp/emojis.json");

    let clamped_high = ShellConfig::from_toml_str(
        r#"
[clipboard]
max_visible = 999
decode_max_px = 2048

[emoji]
columns = 40
max_recents = 512
"#,
    )
    .expect("high values parse and clamp");
    assert_eq!(clamped_high.clipboard.max_visible, 200);
    assert_eq!(clamped_high.clipboard.decode_max_px, 512);
    assert_eq!(clamped_high.emoji.columns, 12);
    assert_eq!(clamped_high.emoji.max_recents, 64);
}

#[test]
fn clipboard_and_emoji_config_layered_and_diff_round_trip() {
    let dir = TempDir::new().expect("tempdir");
    let sys_path = dir.path().join("system.toml");
    let user_path = dir.path().join("user.toml");
    std::fs::write(
        &sys_path,
        "[clipboard]\nmax_visible = 80\ndecode_max_px = 256\n\n[emoji]\ncolumns = 8\nmax_recents = 24\n",
    )
    .expect("write system layer");
    std::fs::write(&user_path, "[emoji]\ncolumns = 6\n").expect("write user layer");

    let layers = [sys_path, user_path.clone()];
    let loaded = ShellConfig::load_layered(&layers).expect("load layered");
    assert_eq!(loaded.clipboard.max_visible, 80);
    assert_eq!(loaded.clipboard.decode_max_px, 256);
    assert_eq!(loaded.emoji.columns, 6);
    assert_eq!(loaded.emoji.max_recents, 24);

    let mut next = loaded.clone();
    next.clipboard.max_visible = 120;
    next.clipboard.decode_max_px = 448;
    next.emoji.max_recents = 48;
    ShellConfig::save_diff_atomic(&user_path, &loaded, &next).expect("save diff");

    let reloaded = ShellConfig::load_layered(&layers).expect("reload layered");
    assert_eq!(reloaded.clipboard.max_visible, 120);
    assert_eq!(reloaded.clipboard.decode_max_px, 448);
    assert_eq!(reloaded.emoji.columns, 6);
    assert_eq!(reloaded.emoji.max_recents, 48);
}
