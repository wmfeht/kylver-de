// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn reads_backlight_status_from_mock_sysfs() {
    let tmp = TempDir::new().expect("tempdir");
    let bl = tmp.path().join("intel_backlight");
    fs::create_dir_all(&bl).expect("mkdir");
    fs::write(bl.join("brightness"), "600\n").expect("write brightness");
    fs::write(bl.join("max_brightness"), "1000\n").expect("write max_brightness");

    let status = read_backlight_status_in(tmp.path());
    assert!(status.available);
    assert_eq!(status.percent, 60);
    assert_eq!(status.device.as_deref(), Some("intel_backlight"));
}

#[test]
fn reports_unavailable_when_backlight_dir_is_empty() {
    let tmp = TempDir::new().expect("tempdir");
    let status = read_backlight_status_in(tmp.path());
    assert!(!status.available);
    assert_eq!(status.percent, 100);
    assert!(status.device.is_none());
}

#[test]
fn kbd_backlight_sysfs_read_write_adjust_and_filtering() {
    let dir = TempDir::new().expect("leds tempdir");

    // Empty leds dir reports unavailable cleanly.
    assert_eq!(
        read_kbd_backlight_status_in(dir.path()),
        KbdBacklightStatus {
            available: false,
            percent: 0,
            device: None,
        }
    );
    assert!(set_kbd_backlight_percent_in(dir.path(), 50).is_err());
    assert!(adjust_kbd_backlight_percent_in(dir.path(), 10).is_err());

    // Non-keyboard LEDs (e.g. capslock) are ignored.
    let caps_dir = dir.path().join("input0::capslock");
    fs::create_dir_all(&caps_dir).expect("mkdir capslock");
    fs::write(caps_dir.join("brightness"), "1\n").expect("write capslock brightness");
    fs::write(caps_dir.join("max_brightness"), "1\n").expect("write capslock max");
    assert!(!read_kbd_backlight_status_in(dir.path()).available);

    // Add a realistic `*kbd_backlight` sysfs device (max_brightness = 255).
    let kbd_dir = dir.path().join("tpacpi::kbd_backlight");
    fs::create_dir_all(&kbd_dir).expect("mkdir kbd_backlight");
    fs::write(kbd_dir.join("brightness"), "128\n").expect("write brightness");
    fs::write(kbd_dir.join("max_brightness"), "255\n").expect("write max_brightness");

    let initial = read_kbd_backlight_status_in(dir.path());
    assert_eq!(
        initial,
        KbdBacklightStatus {
            available: true,
            percent: 50,
            device: Some("tpacpi::kbd_backlight".to_owned()),
        }
    );

    // Adjust up by +25% -> 75%.
    let raised = adjust_kbd_backlight_percent_in(dir.path(), 25).expect("adjust +25");
    assert_eq!(raised.percent, 75);
    assert_eq!(read_kbd_backlight_status_in(dir.path()).percent, 75);

    // Adjust down below 0 clamps cleanly to 0% (keyboard backlight can turn off).
    let off = adjust_kbd_backlight_percent_in(dir.path(), -100).expect("adjust -100");
    assert_eq!(off.percent, 0);
    assert_eq!(
        fs::read_to_string(kbd_dir.join("brightness"))
            .expect("read off raw")
            .trim(),
        "0"
    );
    assert_eq!(read_kbd_backlight_status_in(dir.path()).percent, 0);

    // Setting above 100 clamps to 100% (max_brightness).
    let full = set_kbd_backlight_percent_in(dir.path(), 150).expect("set 150");
    assert_eq!(full.percent, 100);
    assert_eq!(
        fs::read_to_string(kbd_dir.join("brightness"))
            .expect("read full raw")
            .trim(),
        "255"
    );

    // MonitorSnapshot defaults to neutral 6500K with Night Light disabled.
    let snap = MonitorSnapshot::default();
    assert_backlights_unavailable(&snap);
    assert!(!snap.night_light_enabled);
    assert_eq!(snap.night_light_kelvin, kylver_core::DEFAULT_DAY_TEMP_K);
}

#[test]
fn kbd_backlight_steps_cleanly_on_small_max_brightness_and_quantizes_percent() {
    let dir = TempDir::new().expect("small max_brightness tempdir");
    let kbd_dir = dir.path().join("tpacpi::kbd_backlight");
    fs::create_dir_all(&kbd_dir).expect("mkdir tpacpi");
    fs::write(kbd_dir.join("brightness"), "0\n").expect("write initial 0");
    fs::write(kbd_dir.join("max_brightness"), "2\n").expect("write max 2");

    // Stepping with ±10% on max_brightness=2 must advance through 0% -> 50% -> 100% -> 50% -> 0%
    // without stalling.
    let s1 = adjust_kbd_backlight_percent_in(dir.path(), 10).expect("step 0 -> 1");
    assert_eq!(s1.percent, 50);
    assert_eq!(
        fs::read_to_string(kbd_dir.join("brightness"))
            .expect("read raw 1")
            .trim(),
        "1"
    );

    let s2 = adjust_kbd_backlight_percent_in(dir.path(), 10).expect("step 1 -> 2");
    assert_eq!(s2.percent, 100);
    assert_eq!(
        fs::read_to_string(kbd_dir.join("brightness"))
            .expect("read raw 2")
            .trim(),
        "2"
    );

    // At upper boundary stays at 100%.
    let s_top = adjust_kbd_backlight_percent_in(dir.path(), 10).expect("clamp top");
    assert_eq!(s_top.percent, 100);

    let s3 = adjust_kbd_backlight_percent_in(dir.path(), -10).expect("step 2 -> 1");
    assert_eq!(s3.percent, 50);
    assert_eq!(
        fs::read_to_string(kbd_dir.join("brightness"))
            .expect("read raw 1 down")
            .trim(),
        "1"
    );

    let s4 = adjust_kbd_backlight_percent_in(dir.path(), -10).expect("step 1 -> 0");
    assert_eq!(s4.percent, 0);
    assert_eq!(
        fs::read_to_string(kbd_dir.join("brightness"))
            .expect("read raw 0 down")
            .trim(),
        "0"
    );

    // At lower boundary stays at 0%.
    let s_bot = adjust_kbd_backlight_percent_in(dir.path(), -10).expect("clamp bottom");
    assert_eq!(s_bot.percent, 0);

    // set_kbd_backlight_percent_in reports the actual quantized hardware percentage.
    let quantized = set_kbd_backlight_percent_in(dir.path(), 40).expect("set 40% on max=2");
    assert_eq!(quantized.percent, 50);
    assert_eq!(
        fs::read_to_string(kbd_dir.join("brightness"))
            .expect("read quantized raw")
            .trim(),
        "1"
    );
}

#[test]
fn kbd_backlight_handles_zero_max_overflow_bounds_and_rejects_symlink_attributes() {
    // max_brightness == 0 must degrade gracefully as unavailable/error.
    let zero_dir = TempDir::new().expect("zero max tempdir");
    let zero_dev = zero_dir.path().join("broken::kbd_backlight");
    fs::create_dir_all(&zero_dev).expect("mkdir broken");
    fs::write(zero_dev.join("brightness"), "0\n").expect("write cur");
    fs::write(zero_dev.join("max_brightness"), "0\n").expect("write max 0");
    assert!(!read_kbd_backlight_status_in(zero_dir.path()).available);
    assert!(set_kbd_backlight_percent_in(zero_dir.path(), 50).is_err());
    assert!(adjust_kbd_backlight_percent_in(zero_dir.path(), 10).is_err());

    // Exact u128 scaling must not overflow or lose precision near u64::MAX.
    let huge = u64::MAX - 10;
    assert_keyboard_raw_bounds(huge);
    assert_eq!(kbd_raw_to_percent(huge, huge), 100);
    assert_eq!(kbd_raw_to_percent(0, huge), 0);
    let half_raw = kbd_percent_to_raw(50, huge);
    assert_eq!(kbd_raw_to_percent(half_raw, huge), 50);
    assert_eq!(percent_to_raw(100, huge), huge);
    assert_eq!(raw_to_percent(huge, huge), 100);
    assert_zero_max_scaling();

    // Symlinked `brightness` / `max_brightness` attributes must be ignored during discovery so
    // spoofed entries cannot shadow real `*kbd_backlight` LEDs.
    let sym_dir = TempDir::new().expect("symlink tempdir");
    let fake_dev = sym_dir.path().join("aaa::kbd_backlight");
    let real_dev = sym_dir.path().join("zzz::kbd_backlight");
    fs::create_dir_all(&fake_dev).expect("mkdir fake");
    fs::create_dir_all(&real_dev).expect("mkdir real");
    let target_file = sym_dir.path().join("target.txt");
    fs::write(&target_file, "100\n").expect("write target");
    std::os::unix::fs::symlink(&target_file, fake_dev.join("brightness"))
        .expect("symlink brightness");
    std::os::unix::fs::symlink(&target_file, fake_dev.join("max_brightness"))
        .expect("symlink max_brightness");
    fs::write(real_dev.join("brightness"), "1\n").expect("write real cur");
    fs::write(real_dev.join("max_brightness"), "2\n").expect("write real max");

    let status = read_kbd_backlight_status_in(sym_dir.path());
    assert_eq!(
        status,
        KbdBacklightStatus {
            available: true,
            percent: 50,
            device: Some("zzz::kbd_backlight".to_owned()),
        }
    );
}

fn assert_backlights_unavailable(snap: &MonitorSnapshot) {
    assert!(!snap.display_backlight.available);
    assert!(!snap.kbd_backlight.available);
}

fn assert_keyboard_raw_bounds(huge: u64) {
    assert_eq!(kbd_percent_to_raw(0, huge), 0);
    assert_eq!(kbd_percent_to_raw(100, huge), huge);
}

fn assert_zero_max_scaling() {
    assert_eq!(kbd_percent_to_raw(50, 0), 0);
    assert_eq!(kbd_raw_to_percent(10, 0), 0);
    assert_eq!(percent_to_raw(50, 0), 0);
}
