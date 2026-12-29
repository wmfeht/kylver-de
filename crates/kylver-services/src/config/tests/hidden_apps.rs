// SPDX-License-Identifier: MIT

use std::fs;

use crate::{LauncherConfig, ShellConfig};

#[test]
fn hidden_apps_defaults_normalizes_and_updates_atomically() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");
    fs::write(
        &user_path,
        "# keep launcher comment\n[launcher]\nmax_recent = 6\n",
    )
    .expect("seed user shell.toml");

    let legacy = ShellConfig::load_from_path(&user_path).expect("parse legacy");
    assert!(legacy.launcher.hidden_apps.is_empty());

    ShellConfig::update_hidden_apps_atomic(&user_path, "foot", true, &[]).expect("hide foot");
    ShellConfig::update_hidden_apps_atomic(&user_path, "btop", true, &[]).expect("hide btop");
    ShellConfig::update_hidden_apps_atomic(&user_path, "foot", true, &[]).expect("dedup foot");

    let raw = fs::read_to_string(&user_path).expect("read updated");
    assert!(raw.contains("# keep launcher comment"), "{raw}");
    let hidden = ShellConfig::load_from_path(&user_path).expect("parse hidden");
    assert_eq!(hidden.launcher.hidden_apps, vec!["foot", "btop"]);
    assert!(hidden.launcher.is_app_hidden("foot"));
    assert!(!hidden.launcher.is_app_hidden("firefox"));

    ShellConfig::update_hidden_apps_atomic(&user_path, "foot", false, &[]).expect("restore foot");
    let restored = ShellConfig::load_from_path(&user_path).expect("parse restored");
    assert_eq!(restored.launcher.hidden_apps, vec!["btop"]);

    let normalized = LauncherConfig {
        hidden_apps: vec![
            "  alpha ".to_owned(),
            String::new(),
            "alpha".to_owned(),
            "beta".to_owned(),
        ],
        ..LauncherConfig::default()
    }
    .normalized();
    assert_eq!(normalized.hidden_apps, vec!["alpha", "beta"]);
}

#[test]
fn layered_save_persists_empty_hidden_apps_to_override_system_layer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_path = dir.path().join("system/shell.toml");
    let user_path = dir.path().join("user/shell.toml");
    fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_path.parent().expect("user parent")).expect("mkdir user");
    fs::write(&sys_path, "[launcher]\nhidden_apps = [\"sys-app\"]\n").expect("write system");

    let layers = vec![sys_path, user_path.clone()];
    let base = ShellConfig::load_layered(&layers).expect("load layered base");
    assert_eq!(base.launcher.hidden_apps, vec!["sys-app"]);

    let mut next = base.clone();
    next.launcher.hidden_apps.clear();
    ShellConfig::save_diff_atomic_layered(&user_path, &base, &next, Some(&base))
        .expect("save empty hidden_apps override");

    let user_raw = fs::read_to_string(&user_path).expect("read user shell.toml");
    assert!(
        user_raw.contains("hidden_apps = []"),
        "expected explicit empty array in user override:\n{user_raw}"
    );
    let reloaded = ShellConfig::load_layered(&layers).expect("reload layered");
    assert!(reloaded.launcher.hidden_apps.is_empty());
}
