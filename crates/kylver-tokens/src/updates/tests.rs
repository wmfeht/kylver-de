// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::*;

#[derive(Default)]
struct FakeProbe {
    pacman: Option<PacmanOwnership>,
    rpm: Option<String>,
    dpkg: Option<String>,
    os_release: Option<String>,
}

impl PackageDbProbe for FakeProbe {
    fn pacman_owner(&self, _executable: &Path) -> Option<PacmanOwnership> {
        self.pacman.clone()
    }

    fn rpm_owner(&self, _executable: &Path) -> Option<String> {
        self.rpm.clone()
    }

    fn dpkg_owner(&self, _executable: &Path) -> Option<String> {
        self.dpkg.clone()
    }

    fn os_release(&self) -> Option<String> {
        self.os_release.clone()
    }
}

fn release(tag: &str, prerelease: bool, signed: bool) -> ReleaseSummary {
    let version = Version::parse(tag).expect("valid test tag");
    ReleaseSummary {
        tag: tag.to_owned(),
        version,
        draft: false,
        prerelease,
        has_signed_manifest: signed,
        asset_name: Some(format!("kylver-de-{tag}-x86_64.pkg.tar.zst")),
        download_url: Some(format!("https://example.invalid/{tag}")),
        published_at: Some("2026-06-01T00:00:00Z".to_owned()),
        notes: format!("Notes for {tag}"),
    }
}

#[test]
fn version_ordering_covers_prereleases_and_stable() {
    let ordered = [
        "v0.1.0-alpha.1",
        "v0.2.0-nightly.20260901",
        "v0.2.0-nightly.20260901.1",
        "v0.2.0-nightly.20260901.2",
        "v0.2.0-nightly.20260902",
        "v0.2.0-alpha.1",
        "v0.2.0-beta.1",
        "v0.2.0-rc.1",
        "v0.2.0-rc.2",
        "v0.2.0-rc.10",
        "v0.2.0",
        "v0.2.1",
    ];
    let parsed: Vec<Version> = ordered
        .iter()
        .map(|tag| Version::parse(tag).expect("valid version"))
        .collect();
    for pair in parsed.windows(2) {
        assert!(pair[0] < pair[1], "expected {} < {}", pair[0], pair[1]);
    }
}

#[test]
fn version_parse_rejects_malformed_tags() {
    for bad in [
        "",
        "v",
        "0.1",
        "0.01.0",
        "0.2.0-rc.0",
        "0.2.0-nightly.202609",
        "0.2.0-nightly.20260901.0",
        "0.2.0-unknown.1",
        "0.2.0-alpha.1.2",
    ] {
        assert!(
            Version::parse(bad).is_none(),
            "expected rejection for {bad}"
        );
    }
}

#[test]
fn arch_pkgver_parses_legacy_and_hyphen_free_formats() {
    assert_eq!(
        Version::parse_arch_pkgver("0.1.0.alpha.1-1"),
        Version::parse("0.1.0-alpha.1")
    );
    assert_eq!(
        Version::parse_arch_pkgver("0.2.0alpha.1-1"),
        Version::parse("0.2.0-alpha.1")
    );
    assert_eq!(
        Version::parse_arch_pkgver("0.2.0rc.2-1"),
        Version::parse("0.2.0-rc.2")
    );
    assert_eq!(
        Version::parse_arch_pkgver("1:0.2.0-1"),
        Version::parse("0.2.0")
    );
    assert!(Version::parse_arch_pkgver("0.1.0.alpha.1-1") < Version::parse_arch_pkgver("0.2.0-1"));
}

#[test]
fn channel_eligibility_and_return_to_stable() {
    let releases = vec![
        release("v0.2.0", false, true),
        release("v0.3.0-nightly.20260901", true, true),
        release("v0.3.0-rc.1", true, true),
        release("v0.4.0", false, false),
    ];

    let installed_stable = Version::parse("0.1.0-alpha.1").expect("installed");
    let (selected, rollback) =
        select_candidate(Channel::Stable, &installed_stable, &releases).expect("stable target");
    assert_eq!(selected.tag, "v0.2.0");
    assert!(!rollback);

    let installed_rc = Version::parse("0.3.0-rc.1").expect("rc");
    let (selected, rollback) =
        select_candidate(Channel::Stable, &installed_rc, &releases).expect("rollback target");
    assert_eq!(selected.tag, "v0.2.0");
    assert!(rollback);

    let (preview, _) = select_candidate(
        Channel::Preview,
        &Version::parse("0.2.0").expect("v"),
        &releases,
    )
    .expect("preview target");
    assert_eq!(preview.tag, "v0.3.0-rc.1");

    let nightly_eligible = installable_releases(Channel::Nightly, &releases);
    assert_eq!(nightly_eligible.len(), 3);
}

#[test]
fn updates_config_defaults_to_opt_in_auto_check() {
    let cfg = UpdatesConfig::default();
    assert!(!cfg.auto_check);
    assert!(cfg.notify);
    assert!(cfg.show_indicator);
    assert_eq!(cfg.channel, Channel::Stable);
}

#[test]
fn detect_prefers_cargo_dev_checkout() {
    let tmp = TempDir::new().expect("tempdir");
    fs::write(tmp.path().join("Cargo.toml"), "[workspace]\n").expect("cargo toml");
    let bin = tmp.path().join("target/debug/kylver-shell");
    fs::create_dir_all(bin.parent().expect("parent")).expect("mkdir");
    fs::write(&bin, b"").expect("bin");

    let source = detect_install_source_with(
        &bin,
        &tmp.path().join("missing-state.toml"),
        None,
        &FakeProbe::default(),
    );
    assert_eq!(source, InstallSource::DevCheckout);
    assert!(source.suppresses_auto_checks());
}

#[test]
fn detect_reads_marker_and_fails_closed_on_malformed_marker() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("usr/bin/kylver-shell");
    let marker = tmp.path().join("usr/share/kylver/install-source.toml");
    fs::create_dir_all(bin.parent().expect("bin dir")).expect("mkdir bin");
    fs::create_dir_all(marker.parent().expect("marker dir")).expect("mkdir marker");
    fs::write(&bin, b"").expect("bin");
    fs::write(
        &marker,
        "schema = 1\nprovider = \"other\"\nmanager = \"custom\"\npackage = \"kylver-custom\"\nupdate_command = \"custom-up\"\n",
    )
    .expect("marker");

    let source = detect_install_source_with(
        &bin,
        &tmp.path().join("no-state.toml"),
        None,
        &FakeProbe::default(),
    );
    assert_eq!(source.update_command().as_deref(), Some("custom-up"));

    fs::write(&marker, "not valid = [toml").expect("corrupt marker");
    let corrupted = detect_install_source_with(
        &bin,
        &tmp.path().join("no-state.toml"),
        None,
        &FakeProbe::default(),
    );
    assert!(matches!(corrupted, InstallSource::Managed { .. }));
    assert!(!corrupted.supports_script_upgrade());
}

#[test]
fn detect_distinguishes_install_sh_pacman_omarchy_rpm_dpkg_nix_and_local() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("usr/bin/kylver-shell");
    fs::create_dir_all(bin.parent().expect("bin dir")).expect("mkdir");
    fs::write(&bin, b"").expect("bin");

    let state_path = tmp.path().join("install-source.toml");
    fs::write(
        &state_path,
        "origin = \"release-pkg\"\ntarget = \"arch\"\nchannel = \"stable\"\n",
    )
    .expect("state");
    let foreign_probe = FakeProbe {
        pacman: Some(PacmanOwnership {
            package: "kylver-de".to_owned(),
            is_foreign: true,
            repo: None,
        }),
        ..FakeProbe::default()
    };
    let script_source = detect_install_source_with(&bin, &state_path, None, &foreign_probe);
    assert!(matches!(script_source, InstallSource::InstallScript { .. }));
    assert!(script_source.supports_script_upgrade());

    let omarchy_probe = FakeProbe {
        pacman: Some(PacmanOwnership {
            package: "kylver-de".to_owned(),
            is_foreign: false,
            repo: Some("omarchy".to_owned()),
        }),
        os_release: Some("ID=omarchy\n".to_owned()),
        ..FakeProbe::default()
    };
    assert!(matches!(
        detect_install_source_with(&bin, &tmp.path().join("none"), None, &omarchy_probe),
        InstallSource::Omarchy { .. }
    ));

    let rpm_probe = FakeProbe {
        rpm: Some("kylver-de".to_owned()),
        ..FakeProbe::default()
    };
    assert_eq!(
        detect_install_source_with(&bin, &tmp.path().join("none"), None, &rpm_probe),
        InstallSource::Rpm {
            package: "kylver-de".to_owned()
        }
    );

    let dpkg_probe = FakeProbe {
        dpkg: Some("kylver-de".to_owned()),
        ..FakeProbe::default()
    };
    assert_eq!(
        detect_install_source_with(&bin, &tmp.path().join("none"), None, &dpkg_probe),
        InstallSource::Dpkg {
            package: "kylver-de".to_owned()
        }
    );

    assert_eq!(
        detect_install_source_with(
            Path::new("/nix/store/abc123-kylver-de/bin/kylver-shell"),
            &tmp.path().join("none"),
            None,
            &FakeProbe::default(),
        ),
        InstallSource::Nix
    );

    let local_bin = tmp.path().join("home/.local/bin/kylver-shell");
    fs::create_dir_all(local_bin.parent().expect("local bin")).expect("mkdir");
    fs::write(&local_bin, b"").expect("bin");
    assert_eq!(
        detect_install_source_with(
            &local_bin,
            &tmp.path().join("none"),
            Some(&tmp.path().join("home")),
            &FakeProbe::default(),
        ),
        InstallSource::LocalSource
    );
}

#[test]
fn resolve_replaced_executable_strips_linux_deleted_suffix() {
    let tmp = TempDir::new().expect("tempdir");
    let real_bin = tmp.path().join("kylver-shell");
    fs::write(&real_bin, b"new").expect("write bin");
    let deleted_path = Path::new(&format!("{} (deleted)", real_bin.display())).to_path_buf();

    let resolved = resolve_replaced_executable(&deleted_path);
    assert_eq!(resolved.path, real_bin);
    assert!(resolved.replaced_on_disk);

    let live = resolve_replaced_executable(&real_bin);
    assert_eq!(live.path, real_bin);
    assert!(!live.replaced_on_disk);
}
