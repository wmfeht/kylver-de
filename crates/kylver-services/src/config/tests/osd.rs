// SPDX-License-Identifier: MIT

use tempfile::TempDir;

use super::*;

#[test]
fn osd_config_defaults_and_partial_overrides() {
    let empty = ShellConfig::from_toml_str("").expect("empty toml parses");
    assert_eq!(empty.osd, OsdConfig::default());
    assert_eq!(empty.osd.timeout_ms, DEFAULT_OSD_TIMEOUT_MS);
    assert_eq!(empty.osd.bottom_margin, DEFAULT_OSD_BOTTOM_MARGIN);
    assert!(empty.osd.show_volume);
    assert!(empty.osd.show_mic);
    assert!(empty.osd.show_brightness);
    assert!(empty.osd.show_kbd_brightness);
    assert!(empty.osd.show_kbd_layout);
    assert!(empty.osd.show_lock_keys);
    assert!(empty.osd.show_power_profile);
    assert!(empty.osd.show_night_light);

    let partial = ShellConfig::from_toml_str(
        r#"
[osd]
timeout_ms = 2400
show_mic = false
show_night_light = false
"#,
    )
    .expect("partial osd parses");
    assert_eq!(partial.osd.timeout_ms, 2400);
    assert_eq!(partial.osd.bottom_margin, DEFAULT_OSD_BOTTOM_MARGIN);
    assert!(partial.osd.show_volume);
    assert!(!partial.osd.show_mic);
    assert!(partial.osd.show_brightness);
    assert!(partial.osd.show_kbd_brightness);
    assert!(partial.osd.show_kbd_layout);
    assert!(partial.osd.show_lock_keys);
    assert!(partial.osd.show_power_profile);
    assert!(!partial.osd.show_night_light);
}

#[test]
fn osd_config_clamps_bounds() {
    let low = ShellConfig::from_toml_str("[osd]\ntimeout_ms = 10\nbottom_margin = 0\n")
        .expect("low osd parses");
    assert_eq!(low.osd.timeout_ms, MIN_OSD_TIMEOUT_MS);
    assert_eq!(low.osd.bottom_margin, MIN_OSD_BOTTOM_MARGIN);

    let high = ShellConfig::from_toml_str("[osd]\ntimeout_ms = 99999\nbottom_margin = 999\n")
        .expect("high osd parses");
    assert_eq!(high.osd.timeout_ms, MAX_OSD_TIMEOUT_MS);
    assert_eq!(high.osd.bottom_margin, MAX_OSD_BOTTOM_MARGIN);
}

#[test]
fn osd_config_layered_and_diff_round_trip() {
    let dir = TempDir::new().expect("tempdir");
    let sys_path = dir.path().join("system.toml");
    let user_path = dir.path().join("user.toml");
    std::fs::write(
        &sys_path,
        "[osd]\ntimeout_ms = 2000\nbottom_margin = 80\nshow_lock_keys = false\n",
    )
    .expect("write system layer");
    std::fs::write(
        &user_path,
        "[osd]\nbottom_margin = 48\nshow_power_profile = false\n",
    )
    .expect("write user layer");

    let layers = [sys_path, user_path.clone()];
    let loaded = ShellConfig::load_layered(&layers).expect("load layered");
    assert_eq!(loaded.osd.timeout_ms, 2000);
    assert_eq!(loaded.osd.bottom_margin, 48);
    assert!(!loaded.osd.show_lock_keys);
    assert!(!loaded.osd.show_power_profile);
    assert!(loaded.osd.show_volume);

    let mut next = loaded.clone();
    next.osd.timeout_ms = 3200;
    next.osd.show_lock_keys = true;
    ShellConfig::save_diff_atomic(&user_path, &loaded, &next).expect("save diff");

    let reloaded = ShellConfig::load_layered(&layers).expect("reload layered");
    assert_eq!(reloaded.osd.timeout_ms, 3200);
    assert_eq!(reloaded.osd.bottom_margin, 48);
    assert!(reloaded.osd.show_lock_keys);
    assert!(!reloaded.osd.show_power_profile);
}
