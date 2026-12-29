// SPDX-License-Identifier: MIT

use std::path::Path;

use crate::{PinStore, ServiceHub, ServicePaths, ShellConfig};

fn seed_hidden_test_fixture(dir: &Path) -> (ServiceHub, std::path::PathBuf, std::path::PathBuf) {
    let apps_dir = dir.join("applications");
    std::fs::create_dir_all(&apps_dir).expect("mkdir apps");
    std::fs::write(
        apps_dir.join("foot.desktop"),
        "[Desktop Entry]\nType=Application\nName=Foot\nExec=foot\n",
    )
    .expect("write foot");
    std::fs::write(
        apps_dir.join("btop.desktop"),
        "[Desktop Entry]\nType=Application\nName=Btop\nExec=btop\n",
    )
    .expect("write btop");

    let shell_path = dir.join("shell.toml");
    let pins_path = dir.join("pins.toml");
    std::fs::write(&pins_path, "pinned = []\n").expect("seed empty pins");
    let mut paths = ServicePaths::offline();
    paths.shell_config = Some(shell_path.clone());
    paths.pins = Some(pins_path.clone());
    paths.app_dirs = vec![apps_dir];

    let hub = ServiceHub::with_paths(paths);
    assert!(hub.pin_item("apps.foot").expect("pin foot"));
    (hub, shell_path, pins_path)
}

fn assert_foot_hidden(hub: &ServiceHub) {
    let snap = hub.snapshot();
    assert_eq!(snap.config.launcher.hidden_apps, vec!["foot"]);
    assert!(!snap.launcher.pins.is_pinned("apps.foot"));
    assert!(snap.launcher.menu_tree.get("apps.foot").is_none());
    assert_eq!(snap.launcher.menu_tree.child_count("apps"), 1);
    assert!(
        snap.launcher
            .search("apps", "", false)
            .iter()
            .all(|r| r.item_id != "apps.foot")
    );
    assert!(
        snap.launcher
            .search("root", "foot", false)
            .iter()
            .all(|r| r.item_id != "apps.foot")
    );
}

#[test]
fn set_app_hidden_persists_unpins_excludes_and_restores() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (hub, shell_path, pins_path) = seed_hidden_test_fixture(dir.path());
    assert_eq!(hub.snapshot().launcher.menu_tree.child_count("apps"), 2);

    assert!(hub.set_app_hidden("foot", true).expect("hide foot"));
    assert!(!hub.set_app_hidden("foot", true).expect("hide foot again"));
    assert_foot_hidden(&hub);

    let persisted = ShellConfig::load_from_path(&shell_path).expect("reload shell.toml");
    assert_eq!(persisted.launcher.hidden_apps, vec!["foot"]);
    let persisted_pins = PinStore::load(&pins_path).expect("reload pins.toml");
    assert!(!persisted_pins.is_pinned("apps.foot"));
    assert_eq!(hub.refresh_launcher_with_report().apps, 1);

    assert!(hub.set_app_hidden("foot", false).expect("restore foot"));
    let restored = hub.snapshot();
    assert!(restored.config.launcher.hidden_apps.is_empty());
    assert_eq!(restored.launcher.menu_tree.child_count("apps"), 2);
    assert!(
        restored
            .launcher
            .search("root", "foot", false)
            .iter()
            .any(|r| r.item_id == "apps.foot")
    );
}
