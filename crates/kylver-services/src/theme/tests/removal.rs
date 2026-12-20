// SPDX-License-Identifier: MIT

use super::*;
use crate::ServiceHub;

use std::os::unix::fs::symlink;

fn assert_invalid_slugs_rejected(hub: &ServiceHub) {
    // Reject invalid / traversal slugs (including control chars before trim and leading `_`).
    for bad in [
        "",
        "   ",
        "../escape",
        "foo/bar",
        "foo\\bar",
        "foo\0bar",
        ".hidden",
        "-leading-dash",
        "_leading",
        "\nfoo\r",
    ] {
        assert!(
            hub.remove_user_theme(bad).is_err(),
            "expected invalid slug {bad:?} to be rejected"
        );
    }
}

fn assert_stock_protected(hub: &ServiceHub, user_themes: &Path, sys_themes: &Path) {
    // Reject bundled stock presets (including uppercase variants), user override of stock
    // preset, and system stock themes.
    for slug in ["tokyo-night", "nord", "NORD"] {
        assert!(hub.remove_user_theme(slug).is_err());
    }
    assert!(user_themes.join("nord.toml").exists());
    assert!(hub.remove_user_theme("distro-stock").is_err());
    assert!(sys_themes.join("distro-stock.toml").exists());
}

fn assert_absent(hub: &ServiceHub, slug: &str) {
    assert!(!hub.list_theme_entries().iter().any(|e| e.slug == slug));
    assert!(!hub.available_themes().contains(&slug.to_owned()));
}

fn assert_preview_protection(hub: &ServiceHub, removable_path: &Path) {
    // Reject active persisted user theme (including mixed-case/underscore variants, both
    // normally and while previewing another theme).
    assert!(hub.remove_user_theme("active-custom").is_err());
    assert!(hub.remove_user_theme("Active_Custom").is_err());
    let _ = hub
        .preview_theme_preset(Some("removable-custom"))
        .expect("preview removable-custom");
    assert!(hub.remove_user_theme("active-custom").is_err());

    // Reject theme currently under transient preview.
    assert!(hub.remove_user_theme("removable-custom").is_err());
    assert!(removable_path.exists());

    // Clear preview so `removable-custom` becomes deletable.
    let _ = hub.preview_theme_preset(None).expect("clear preview");
}

#[test]
fn remove_user_theme_enforces_strict_validation_containment_and_deletes_inactive_user_theme() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(dir.path());
    let sys_themes = dir.path().join("system/themes");
    let user_themes = dir.path().join("config/themes");
    fs::create_dir_all(&sys_themes).expect("mkdir sys themes");
    fs::create_dir_all(&user_themes).expect("mkdir user themes");

    // External file outside `user_themes_dir` targeted by an escaping symlink.
    let outside_file = dir.path().join("outside-secret.toml");
    fs::write(&outside_file, "[surface]\naccent = \"#112233\"\n").expect("write outside");
    symlink(&outside_file, user_themes.join("escaped-link.toml")).expect("create symlink");

    // System stock theme.
    fs::write(
        sys_themes.join("distro-stock.toml"),
        "[surface]\naccent = \"#556677\"\n",
    )
    .expect("write distro-stock");

    // User override of bundled stock preset.
    fs::write(
        user_themes.join("nord.toml"),
        "preset = \"nord\"\n[surface]\naccent = \"#88c0d0\"\n",
    )
    .expect("write nord override");

    // Active user theme.
    fs::write(
        user_themes.join("active-custom.toml"),
        "[surface]\naccent = \"#aabbcc\"\n",
    )
    .expect("write active-custom");
    fs::write(
        dir.path().join("config/theme.toml"),
        "preset = \"active-custom\"\n",
    )
    .expect("write theme.toml");

    // Inactive user theme (deletable).
    let removable_path = user_themes.join("removable-custom.toml");
    fs::write(&removable_path, "[surface]\naccent = \"#ddeeff\"\n")
        .expect("write removable-custom");

    let hub = crate::ServiceHub::with_paths(paths);

    assert_invalid_slugs_rejected(&hub);
    assert_stock_protected(&hub, &user_themes, &sys_themes);
    assert_preview_protection(&hub, &removable_path);

    // Reject symlink escaping `user_themes_dir()` and preserve external target file.
    assert!(hub.remove_user_theme("escaped-link").is_err());
    assert!(outside_file.exists());

    // Reject nonexistent slug.
    assert!(hub.remove_user_theme("does-not-exist").is_err());

    // Cleanly delete inactive user `.toml` theme and verify catalog updates & slice bumps.
    let rev_before = hub.snapshot().slices.theme;
    hub.remove_user_theme("removable-custom")
        .expect("remove inactive user theme");
    assert!(!removable_path.exists());
    assert!(hub.snapshot().slices.theme > rev_before);
    assert_absent(&hub, "removable-custom");
}

fn seed_unsafe_wallpapers(dir: &Path, user_themes: &Path, wallpapers_root: &Path) {
    // 2. Traversal filename `...toml` (stem `..`) + decoy `.png` in parent `config/` dir.
    fs::write(dir.join("config/decoy.png"), b"not-a-theme-wallpaper").expect("write parent decoy");
    fs::write(
        user_themes.join("...toml"),
        "[surface]\naccent = \"#ff0000\"\n",
    )
    .expect("write dotdot toml");

    // 3. Symlinked explicit wallpaper spoofing `.png` extension -> non-image secret file, plus
    // relative explicit wallpaper path.
    let secret_txt = dir.join("secret.txt");
    fs::write(&secret_txt, b"top-secret-contents").expect("write secret");
    let spoof_png = dir.join("evil.png");
    symlink(&secret_txt, &spoof_png).expect("symlink evil.png -> secret.txt");
    fs::write(
        user_themes.join("spoof-explicit.toml"),
        format!(
            "wallpaper = \"{}\"\n[surface]\naccent = \"#223344\"\n",
            spoof_png.display()
        ),
    )
    .expect("write spoof-explicit");
    fs::write(
        user_themes.join("relative-explicit.toml"),
        "wallpaper = \"relative/pic.png\"\n[surface]\naccent = \"#334455\"\n",
    )
    .expect("write relative-explicit");

    // 4. Symlink inside `<wallpapers_root>/<slug>/` spoofing extension or escaping root.
    let spoof_dir = wallpapers_root.join("spoof-dir");
    fs::create_dir_all(&spoof_dir).expect("mkdir spoof-dir");
    symlink(&secret_txt, spoof_dir.join("01-spoof.png")).expect("symlink 01-spoof.png");
    let outside_png = dir.join("outside.png");
    fs::write(&outside_png, b"outside-image").expect("write outside.png");
    symlink(&outside_png, spoof_dir.join("02-escape.png")).expect("symlink 02-escape.png");
    fs::write(
        user_themes.join("spoof-dir.toml"),
        "[surface]\naccent = \"#445566\"\n",
    )
    .expect("write spoof-dir");
}

fn assert_no_wallpapers(dotdot: &ThemeCatalogEntry) {
    assert_eq!(dotdot.background_count, 0);
    assert!(dotdot.preview_path.is_none());
    assert!(dotdot.preview_file_size.is_none());
}

fn assert_unsafe_wallpapers_ignored(entries: &[ThemeCatalogEntry]) {
    // `...toml` (`slug == ".."`) cannot traverse into parent wallpaper dir and is not deletable.
    if let Some(dotdot) = entries.iter().find(|e| e.slug == "..") {
        assert!(!dotdot.deletable);
        assert_no_wallpapers(dotdot);
    }

    // Spoofed/relative explicit wallpapers and escaping themed-dir symlinks are all ignored.
    for slug in ["spoof-explicit", "relative-explicit", "spoof-dir"] {
        let entry = entries
            .iter()
            .find(|e| e.slug == slug)
            .expect("spoof test entry");
        assert_eq!(
            entry.background_count, 0,
            "expected 0 wallpapers for {slug}"
        );
        assert!(
            entry.preview_path.is_none(),
            "expected no preview_path for {slug}"
        );
        assert!(
            entry.preview_file_size.is_none(),
            "expected no preview_file_size for {slug}"
        );
    }
}

fn assert_alias_preserved(alias_theme: &Path, real_theme: &Path) {
    assert!(alias_theme.symlink_metadata().is_ok());
    assert!(real_theme.exists());
}

#[test]
fn security_edge_cases_symlink_spoofing_traversal_and_duplicate_slugs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(dir.path());
    let user_themes = dir.path().join("config/themes");
    let wallpapers_root = dir.path().join("config/wallpapers");
    fs::create_dir_all(&user_themes).expect("mkdir user themes");
    fs::create_dir_all(&wallpapers_root).expect("mkdir wallpapers");

    // 1. Internal symlink inside `user_themes_dir`: `alias.toml -> real.toml` must report
    // `deletable == false` and be rejected by `remove_user_theme`.
    let real_theme = user_themes.join("real-theme.toml");
    let alias_theme = user_themes.join("alias-theme.toml");
    fs::write(&real_theme, "[surface]\naccent = \"#11aa77\"\n").expect("write real");
    symlink(&real_theme, &alias_theme).expect("symlink alias -> real");

    seed_unsafe_wallpapers(dir.path(), &user_themes, &wallpapers_root);

    // 5. Duplicate normalized user theme files (`sunset-glow.toml` + `sunset_glow.toml`).
    let dup_hyphen = user_themes.join("sunset-glow.toml");
    let dup_underscore = user_themes.join("sunset_glow.toml");
    fs::write(&dup_hyphen, "[surface]\naccent = \"#ff9944\"\n").expect("write hyphen");
    fs::write(&dup_underscore, "[surface]\naccent = \"#ffaa55\"\n").expect("write underscore");

    let hub = crate::ServiceHub::with_paths(paths);
    let entries = hub.list_theme_entries();

    // Internal symlink is NOT deletable and is rejected by `remove_user_theme`.
    let alias_entry = entries
        .iter()
        .find(|e| e.slug == "alias-theme")
        .expect("alias-theme entry");
    assert!(!alias_entry.deletable);
    assert!(hub.remove_user_theme("alias-theme").is_err());
    assert_alias_preserved(&alias_theme, &real_theme);
    assert_unsafe_wallpapers_ignored(&entries);

    // Slug validation rejects leading underscore and embedded/leading control characters.
    let invalid = ["_leading", "\nfoo\r"];
    for slug in invalid {
        assert!(validate_theme_slug(slug).is_err());
    }
    for slug in invalid {
        assert!(hub.preview_theme_preset(Some(slug)).is_err());
    }

    // Removing a duplicate normalized user theme removes ALL matching `.toml` files cleanly.
    hub.remove_user_theme("sunset-glow")
        .expect("remove duplicate normalized user theme");
    assert!(!dup_hyphen.exists());
    assert!(!dup_underscore.exists());
    assert_absent(&hub, "sunset-glow");
}
