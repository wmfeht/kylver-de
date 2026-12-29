// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn cold_start_loads_app_overrides_and_theme_refresh_preserves_menu_tree() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let app_dir = paths.app_dirs[0].clone();
    let pins_path = paths.pins.clone().expect("pins path");
    fs::create_dir_all(&app_dir).expect("mkdir apps");
    fs::create_dir_all(pins_path.parent().expect("pins parent")).expect("mkdir pins parent");
    fs::write(
        &pins_path,
        "version = 2\n[[entries]]\nkind = \"item\"\nid = \"apps.strata\"\nlabel = \"Legacy Pin\"\n",
    )
    .expect("write pins");
    fs::write(
        app_dir.join("strata.desktop"),
        "[Desktop Entry]\nType=Application\nName=Strata\nGenericName=Code Editor\nExec=strata --open\n",
    )
    .expect("write strata.desktop");

    let initial_hub = ServiceHub::with_paths(paths.clone());
    initial_hub
        .set_app_override(
            "strata",
            crate::AppOverride {
                display_name: Some("  Projects  ".to_owned()),
                icon: Some("git-branch".to_owned()),
                color: Some("gold".to_owned()),
            },
        )
        .expect("persist override");
    initial_hub.stop();

    let cold_hub = ServiceHub::with_paths(paths);
    assert_strata_override(&cold_hub, "cold start without refresh_launcher");

    let _ = cold_hub
        .save_theme_patch(&kylver_tokens::ThemeOverride {
            preset: Some("nord".to_owned()),
            ..kylver_tokens::ThemeOverride::default()
        })
        .expect("save theme patch");
    assert_strata_override(&cold_hub, "after save_theme_patch");

    let rev_before = cold_hub.snapshot().slices.launcher;
    let _ = cold_hub.reload_theme();
    assert_strata_override(&cold_hub, "after reload_theme");
    assert_eq!(
        cold_hub.snapshot().slices.launcher,
        rev_before,
        "reload_theme with unchanged palettes must not bump launcher slice"
    );
    cold_hub.stop();
}

fn assert_strata_override(hub: &ServiceHub, ctx: &str) {
    let snap = hub.snapshot();
    let stored = snap
        .launcher
        .app_overrides
        .get("strata")
        .expect("override loaded");
    assert_eq!(stored.display_name.as_deref(), Some("Projects"), "{ctx}");
    assert_eq!(stored.icon.as_deref(), Some("git-branch"), "{ctx}");
    assert_eq!(stored.color.as_deref(), Some("gold"), "{ctx}");
    let item = snap
        .launcher
        .menu_tree
        .get("apps.strata")
        .expect("strata item");
    assert_eq!(item.label, "Projects", "{ctx}");
    assert_eq!(item.icon_override.as_deref(), Some("git-branch"), "{ctx}");
    assert_eq!(item.color_override.as_deref(), Some("gold"), "{ctx}");
}
