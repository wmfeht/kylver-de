// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn refresh_launcher_with_malformed_pins_preserves_existing_pins() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let app_dir = paths.app_dirs[0].clone();
    let pins_path = paths.pins.clone().expect("pins path");
    fs::create_dir_all(&app_dir).expect("mkdir apps");
    fs::create_dir_all(pins_path.parent().expect("pins parent")).expect("mkdir pins parent");
    fs::write(
        app_dir.join("foot.desktop"),
        "[Desktop Entry]\nType=Application\nName=Foot\nExec=foot\n",
    )
    .expect("write foot desktop");
    fs::write(
        app_dir.join("custom.desktop"),
        "[Desktop Entry]\nType=Application\nName=Custom\nExec=custom\n",
    )
    .expect("write custom desktop");
    fs::write(&pins_path, "pinned = [\"app:custom.desktop\"]\n").expect("write valid pins");

    let hub = ServiceHub::with_paths(paths);
    let initial = hub.refresh_launcher_with_report();
    assert!(
        initial.errors.is_empty(),
        "unexpected errors: {:?}",
        initial.errors
    );
    let expected_pins = hub.snapshot().launcher.pins.clone();
    assert!(expected_pins.is_pinned("app:custom.desktop"));
    assert!(!expected_pins.is_pinned("app:foot.desktop"));

    fs::write(&pins_path, "not valid = [toml").expect("write malformed pins");
    let failed = hub.refresh_launcher_with_report();
    assert!(
        failed.errors.iter().any(|err| err.contains("pins.toml")),
        "expected pins.toml error, got {:?}",
        failed.errors
    );
    assert_eq!(hub.snapshot().launcher.pins, expected_pins);
}
