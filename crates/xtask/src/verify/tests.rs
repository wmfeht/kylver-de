// SPDX-License-Identifier: MIT

use super::archive::{ArchiveEntry, is_valid_arch_pkginfo_pkgver, parse_tar_tv_line};
use super::json::validate_non_empty_json_container;
use super::plugins::parse_plugin_manifest_assets;
use super::runtime::{Config, systemd_exec_is_absolute};
use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn arch_pkgver_validation_accepts_valid_and_rejects_malformed_versions() {
    for valid in [
        "0.1.0-1",
        "0.1.0.r42.g1a2b3c4-1",
        "1:0.1.0-1.2",
        "0.1.0+git1-1",
        "0.1.0",
    ] {
        assert!(
            is_valid_arch_pkginfo_pkgver(valid),
            "expected valid Arch pkgver: {valid}"
        );
    }

    for invalid in [
        "",
        "0.1.0-rc1-1",
        "0.1.0-",
        "-1",
        "0.1.0 1",
        "abc:0.1.0-1",
        ".0.1.0-1",
        "0.1.0-1..2",
    ] {
        assert!(
            !is_valid_arch_pkginfo_pkgver(invalid),
            "expected invalid Arch pkgver: {invalid}"
        );
    }
}

#[test]
fn json_validator_accepts_containers_and_rejects_invalid_or_empty() {
    assert!(validate_non_empty_json_container(r#"[{"glyph":"😀","name":"grin"}]"#).is_ok());
    assert!(validate_non_empty_json_container(r#"{"emojis":[{"code":"1F600"}]}"#).is_ok());

    for bad in [
        "",
        "[]",
        "{}",
        "123",
        "\"hello\"",
        r#"[{"glyph":"😀"}"#,
        r#"[{"glyph":"😀",}]"#,
        r#"[{"glyph":"😀"}] trailing"#,
        r#"[{"glyph":"\x20"}]"#,
    ] {
        assert!(
            validate_non_empty_json_container(bad).is_err(),
            "expected JSON validation failure for `{bad}`"
        );
    }
}

#[test]
fn tar_tv_line_parser_handles_gnu_and_bsd_formats() {
    let gnu = "-rwxr-xr-x root/root 12345 2026-12-13 16:12 usr/bin/kylver";
    let (path, entry) = parse_tar_tv_line(gnu).expect("parse GNU tar line");
    assert_eq!(path, "usr/bin/kylver");
    assert_eq!(entry.mode, "-rwxr-xr-x");
    assert_eq!(entry.size, 12345);

    let gnu_dot = "-rw-r--r-- root/root 64 2026-12-13 16:12 ./etc/pam.d/kylver-lock";
    let (path, entry) = parse_tar_tv_line(gnu_dot).expect("parse ./ prefixed GNU tar line");
    assert_eq!(path, "etc/pam.d/kylver-lock");
    assert_eq!(entry.raw_path, "./etc/pam.d/kylver-lock");

    let bsd = "-rwxr-xr-x  0 root   root    4096 Dec 13 16:12 usr/bin/kylver-portal";
    let (path, entry) = parse_tar_tv_line(bsd).expect("parse BSD tar line");
    assert_eq!(path, "usr/bin/kylver-portal");
    assert_eq!(entry.mode, "-rwxr-xr-x");
    assert_eq!(entry.size, 4096);
}

#[test]
fn path_boundary_matcher_prevents_sibling_prefix_false_positives() {
    assert!(!contains_path_needle("/opt-kylver/bin/kylver", "/opt"));
    assert!(!contains_path_needle("/usr/bin/kylver", "kylver/usr"));
    assert!(contains_path_needle("/opt/bin/kylver", "/opt"));
    assert!(contains_path_needle(
        "/opt/opt/kylver/bin/kylver",
        "/opt/opt/kylver"
    ));
    assert!(contains_path_needle("\"/opt/bin/kylver\"", "/opt"));
    assert!(contains_path_needle("-/opt/bin/kylver", "/opt"));
    assert!(contains_path_needle("kylver/usr/bin/kylver", "kylver/usr"));
    assert!(contains_path_needle(
        "./kylver/usr/bin/kylver",
        "kylver/usr"
    ));
}

#[test]
fn systemd_exec_is_absolute_handles_prefixes_and_quotes() {
    assert!(systemd_exec_is_absolute("/usr/bin/kylver --external-shell"));
    assert!(systemd_exec_is_absolute("-/usr/bin/kylver"));
    assert!(systemd_exec_is_absolute("+@-/usr/bin/kylver"));
    assert!(systemd_exec_is_absolute("\"/opt/my bin/kylver-shell\""));
    assert!(systemd_exec_is_absolute("-\"/opt/my bin/kylver-shell\""));
    assert!(!systemd_exec_is_absolute("kylver-shell"));
    assert!(!systemd_exec_is_absolute("-kylver-shell"));
    assert!(!systemd_exec_is_absolute("kylver/usr/bin/kylver"));
}

#[test]
fn archive_entry_detects_special_permission_bits() {
    for special in [
        "-rwsr-xr-x",
        "-rwSr--r--",
        "-rwxr-sr-x",
        "-rw-r-Sr--",
        "-rwxr-xr-t",
        "-rw-r--r-T",
    ] {
        let entry = ArchiveEntry {
            mode: special.to_owned(),
            size: 16,
            raw_path: "usr/share/kylver/extensions/kylver.clock/manifest.toml".to_owned(),
        };
        assert!(
            entry.has_special_mode_bits(),
            "expected special bits detected for `{special}`"
        );
    }
    let normal = ArchiveEntry {
        mode: "-rw-r--r--".to_owned(),
        size: 16,
        raw_path: "usr/share/kylver/extensions/kylver.clock/manifest.toml".to_owned(),
    };
    assert!(!normal.has_special_mode_bits());
}

#[test]
fn collect_destdir_leak_needles_handles_ancestor_sibling_and_trailing_slash_destdirs() {
    // Ancestor destdir `/opt` (and `/opt/`) with runtime prefix `/opt/kylver`:
    // must NOT push bare `/opt`, MUST push `/opt/opt/kylver`.
    for raw_destdir in ["/opt", "/opt/"] {
        let needles =
            collect_destdir_leak_needles(Path::new(raw_destdir), Path::new("/opt/kylver"));
        assert!(
            needles.iter().any(|n| n == "/opt/opt/kylver"),
            "expected staged_prefix needle for `{raw_destdir}`, got: {needles:?}"
        );
        assert!(
            !needles.iter().any(|n| n == "/opt"),
            "ancestor destdir `{raw_destdir}` must not push bare `/opt`: {needles:?}"
        );

        let valid_unit = "[Unit]\n[Service]\nExecStart=/opt/kylver/bin/kylver\n";
        let mut valid_errors = Vec::new();
        Runtime {
            needles: &needles,
            errors: &mut valid_errors,
        }
        .systemd(
            "kylver.service",
            Config {
                label: "kylver.service",
                content: valid_unit,
            },
        );
        assert!(
            valid_errors.is_empty(),
            "valid runtime path under ancestor destdir failed: {valid_errors:?}"
        );

        let leaked_unit = "[Unit]\n[Service]\nExecStart=/opt/opt/kylver/bin/kylver\n";
        let mut leak_errors = Vec::new();
        Runtime {
            needles: &needles,
            errors: &mut leak_errors,
        }
        .systemd(
            "kylver.service",
            Config {
                label: "kylver.service",
                content: leaked_unit,
            },
        );
        assert!(
            leak_errors
                .iter()
                .any(|e| e.contains("leaks staging destdir `/opt/opt/kylver`")),
            "expected leaked staged_prefix error, got: {leak_errors:?}"
        );
    }
}

#[test]
fn sibling_destdir_matches_only_at_path_boundaries() {
    // Sibling destdir `/opt` with runtime prefix `/opt-kylver`:
    // `/opt` IS pushed, and path-boundary matching ensures `/opt-kylver/bin/kylver` passes
    // while `/opt/bin/kylver` and `/opt/opt-kylver/bin/kylver` fail.
    let sibling_needles = collect_destdir_leak_needles(Path::new("/opt"), Path::new("/opt-kylver"));
    assert!(sibling_needles.iter().any(|n| n == "/opt"));
    assert!(sibling_needles.iter().any(|n| n == "/opt/opt-kylver"));

    let mut sibling_ok = Vec::new();
    Runtime {
        needles: &sibling_needles,
        errors: &mut sibling_ok,
    }
    .systemd(
        "kylver.service",
        Config {
            label: "kylver.service",
            content: "[Unit]\n[Service]\nExecStart=/opt-kylver/bin/kylver\n",
        },
    );
    assert!(
        sibling_ok.is_empty(),
        "sibling prefix `/opt-kylver` must not falsely match `/opt`: {sibling_ok:?}"
    );

    let mut sibling_leak = Vec::new();
    Runtime {
        needles: &sibling_needles,
        errors: &mut sibling_leak,
    }
    .systemd(
        "kylver.service",
        Config {
            label: "kylver.service",
            content: "[Unit]\n[Service]\nExecStart=/opt/bin/kylver\n",
        },
    );
    assert!(
        sibling_leak
            .iter()
            .any(|e| e.contains("leaks staging destdir `/opt`")),
        "expected `/opt` leak error, got: {sibling_leak:?}"
    );
}

#[test]
fn parse_sync_manifest_entry_defaults_and_rejects_traversal_and_curdir() {
    let mut errors = Vec::new();
    assert_eq!(
        parse_plugin_manifest_assets(
            "sync target",
            "manifest.toml",
            "id = \"kylver.kitty\"\nkind = \"sync\"\n",
            "sync.luau",
            &mut errors,
        )
        .entry,
        Some("sync.luau".to_owned())
    );
    assert!(errors.is_empty());
    assert_eq!(
        parse_plugin_manifest_assets(
            "search provider",
            "manifest.toml",
            "id = \"kylver.demo\"\n",
            "init.luau",
            &mut errors,
        )
        .entry,
        Some("init.luau".to_owned())
    );
    assert!(errors.is_empty());

    assert_eq!(
            parse_plugin_manifest_assets(
                "sync target",
                "manifest.toml",
                "id = \"kylver.kitty\"\nentry = \"custom/reducer.luau\" # comment\n[defaults]\nentry = \"ignored\"\n",
                "sync.luau",
                &mut errors,
            ).entry,
            Some("custom/reducer.luau".to_owned())
        );
    assert!(errors.is_empty());

    assert_eq!(
        parse_plugin_manifest_assets(
            "search provider",
            "manifest.toml",
            "entry = \"../escape.luau\"\n",
            "sync.luau",
            &mut errors,
        )
        .entry,
        None
    );
    assert!(
        errors.iter().any(|e| {
            e.contains("search provider manifest")
                && e.contains("must be a canonical relative path")
        }),
        "expected traversal error, got: {errors:?}"
    );

    let mut curdir_errors = Vec::new();
    assert_eq!(
        parse_plugin_manifest_assets(
            "sync target",
            "manifest.toml",
            "entry = \"./sync.luau\"\n",
            "sync.luau",
            &mut curdir_errors,
        )
        .entry,
        None
    );
    assert!(
        curdir_errors
            .iter()
            .any(|e| e.contains("must be a canonical relative path")),
        "expected `./` CurDir rejection error, got: {curdir_errors:?}"
    );
}

#[test]
fn parse_sync_manifest_templates_parses_multiline_and_rejects_curdir_or_traversal() {
    let mut errors = Vec::new();
    let manifest = r#"
id = "kylver.demo"
kind = "sync"
entry = "sync.luau"
templates = [
    "templates/a.tmpl", # first
    "templates/b.tmpl",
]
[permissions]
writes = ["$XDG_CONFIG_HOME/demo/out"]
"#;
    let assets = parse_plugin_manifest_assets(
        "sync target",
        "manifest.toml",
        manifest,
        "sync.luau",
        &mut errors,
    );
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    assert_eq!(assets.entry.as_deref(), Some("sync.luau"));
    assert_eq!(
        assets.templates,
        vec!["templates/a.tmpl".to_owned(), "templates/b.tmpl".to_owned()]
    );

    let mut bad_errors = Vec::new();
    let bad_manifest = r#"
id = "kylver.demo"
kind = "sync"
templates = ["./templates/a.tmpl", "../escape.tmpl"]
"#;
    let bad_assets = parse_plugin_manifest_assets(
        "sync target",
        "manifest.toml",
        bad_manifest,
        "sync.luau",
        &mut bad_errors,
    );
    assert!(bad_assets.templates.is_empty());
    assert_eq!(
        bad_errors.len(),
        2,
        "expected errors for both `./` and `..` template paths, got: {bad_errors:?}"
    );
}

#[test]
fn check_staged_sync_targets_catches_missing_declared_template() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let sync_dir = temp.path().join("sync");
    let target_dir = sync_dir.join("kylver.demo");
    fs::create_dir_all(&target_dir).expect("create sync target dir");

    let manifest_path = target_dir.join("manifest.toml");
    fs::write(
            &manifest_path,
            "id = \"kylver.demo\"\nkind = \"sync\"\nentry = \"sync.luau\"\ntemplates = [\n    \"templates/missing.tmpl\",\n]\n",
        )
        .expect("write manifest");
    fs::set_permissions(&manifest_path, fs::Permissions::from_mode(MODE_DATA_FILE))
        .expect("chmod manifest");

    let entry_path = target_dir.join("sync.luau");
    fs::write(&entry_path, "--!strict\nreturn {}\n").expect("write sync.luau");
    fs::set_permissions(&entry_path, fs::Permissions::from_mode(MODE_DATA_FILE))
        .expect("chmod sync.luau");

    let mut errors = Vec::new();
    let count = check_staged_plugins(PluginKind::Sync, &sync_dir, None, &mut errors);
    assert_eq!(count, 1);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("missing sync template") && e.contains("templates/missing.tmpl")),
        "expected missing sync template error, got: {errors:?}"
    );
}
