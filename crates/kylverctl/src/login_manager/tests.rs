// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use serde_json::Value;
use tempfile::TempDir;

use super::backup::BackupStore;
use super::detect::{LoginManager, TargetProfile, detect_state};
use super::render::{
    GREETD_AGREETY_CMD, GREETD_AUTOLOGIN_CMD, GREETD_TUIGREET_CMD, render_greetd_config,
    render_sddm_autologin, render_sddm_picker, validate_username,
};
use super::{
    LoginManagerArgs, LoginManagerEnv, LoginManagerSubcommand, ManagerArg, SessionMode,
    SystemProbe, TargetArg, execute_with_env,
};
use crate::cli::{Cli, Command};

#[derive(Default)]
struct FakeProbe {
    enabled_units: BTreeSet<String>,
    installed_pkgs: BTreeSet<String>,
}

impl SystemProbe for FakeProbe {
    fn unit_enabled(&self, unit: &str) -> bool {
        self.enabled_units.contains(unit)
    }

    fn pkg_installed(&self, pkg: &str) -> bool {
        self.installed_pkgs.contains(pkg)
    }
}

struct Sandbox {
    _tmp: TempDir,
    root: PathBuf,
    state_dir: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("root");
        let state_dir = tmp.path().join("state");
        let home = tmp.path().join("home");
        fs::create_dir_all(root.join("etc/systemd/system")).expect("mkdir systemd");
        fs::create_dir_all(root.join("etc/sddm.conf.d")).expect("mkdir sddm");
        fs::create_dir_all(root.join("etc/greetd")).expect("mkdir greetd");
        fs::create_dir_all(root.join("usr/bin")).expect("mkdir usr/bin");
        fs::create_dir_all(&state_dir).expect("mkdir state");
        fs::create_dir_all(&home).expect("mkdir home");
        Self {
            _tmp: tmp,
            root,
            state_dir,
            home,
        }
    }

    fn env(&self, user: Option<&str>) -> LoginManagerEnv {
        LoginManagerEnv {
            root: self.root.clone(),
            state_dir: self.state_dir.clone(),
            user_home: Some(self.home.clone()),
            default_user: user.map(str::to_owned),
        }
    }

    fn write(&self, rel: &str, content: &str, mode: u32) -> PathBuf {
        let path = self.root.join(rel.trim_start_matches('/'));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir parent");
        }
        fs::write(&path, content).expect("write file");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod");
        path
    }

    fn link_dm(&self, dm_unit: &str) {
        let link = self.root.join("etc/systemd/system/display-manager.service");
        let target = format!("/usr/lib/systemd/system/{dm_unit}");
        symlink(target, link).expect("symlink display-manager.service");
    }

    fn link_wants(&self, target_wants: &str, unit: &str) {
        let dir = self.root.join("etc/systemd/system").join(target_wants);
        fs::create_dir_all(&dir).expect("mkdir wants");
        let target = format!("/usr/lib/systemd/system/{unit}");
        symlink(target, dir.join(unit)).expect("symlink wants unit");
    }

    fn run(
        &self,
        args: &LoginManagerArgs,
        user: Option<&str>,
        json: bool,
    ) -> (ExitCode, String, String) {
        let probe = FakeProbe::default();
        self.run_with_probe(args, user, &probe, json)
    }

    fn run_with_probe(
        &self,
        args: &LoginManagerArgs,
        user: Option<&str>,
        probe: &FakeProbe,
        json: bool,
    ) -> (ExitCode, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute_with_env(args, &self.env(user), probe, json, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).expect("stdout utf8"),
            String::from_utf8(err).expect("stderr utf8"),
        )
    }
}

fn parse_lm(argv: &[&str]) -> LoginManagerArgs {
    let mut full = vec!["kylverctl", "login-manager"];
    full.extend_from_slice(argv);
    let cli = Cli::try_parse_from(full).expect("parse login-manager CLI");
    match cli.command {
        Command::LoginManager(args) => args,
        other => panic!("expected LoginManager command, got {other:?}"),
    }
}

fn file_mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[test]
fn cli_parses_subcommands_aliases_and_revert_flag() {
    let status = parse_lm(&[]);
    assert_eq!(status.command, None);
    assert!(!status.revert);

    let setup = parse_lm(&[
        "setup",
        "--mode",
        "autologin",
        "--user",
        "alice",
        "--manager",
        "greetd",
        "--target",
        "omarchy",
        "--dry-run",
    ]);
    assert_eq!(
        setup.command,
        Some(LoginManagerSubcommand::Setup {
            mode: SessionMode::Autologin,
            user: Some("alice".to_owned()),
        })
    );
    assert_eq!(setup.manager, ManagerArg::Greetd);
    assert_eq!(setup.target, TargetArg::Omarchy);
    assert!(setup.dry_run);

    let configure = parse_lm(&["configure", "--mode", "picker"]);
    assert_eq!(
        configure.command,
        Some(LoginManagerSubcommand::Setup {
            mode: SessionMode::Picker,
            user: None,
        })
    );

    let restore = parse_lm(&["restore"]);
    assert_eq!(restore.command, Some(LoginManagerSubcommand::Restore));

    let revert_alias = parse_lm(&["revert"]);
    assert_eq!(revert_alias.command, Some(LoginManagerSubcommand::Restore));

    let revert_flag = parse_lm(&["--revert"]);
    assert!(revert_flag.revert);
    assert_eq!(revert_flag.command, None);

    assert!(Cli::try_parse_from(["kylverctl", "login-manager", "--revert", "status"]).is_err());
    assert!(
        Cli::try_parse_from(["kylverctl", "login-manager", "setup", "--mode", "bogus"]).is_err()
    );
}

#[test]
fn validate_username_rejects_injection_and_malformed_values() {
    for good in ["alice", "user_1", "foo-bar", "a.b", "svc$"] {
        assert!(validate_username(good).is_ok(), "expected valid: {good}");
    }
    let long_name = "a".repeat(65);
    for bad in [
        "",
        "-leading",
        "alice\"bob",
        "alice\\bob",
        "alice bob",
        "alice\nbob",
        "alice/bob",
        long_name.as_str(),
    ] {
        assert!(validate_username(bad).is_err(), "expected invalid: {bad:?}");
    }
}

#[test]
fn render_sddm_helpers_preserve_unrelated_sections_and_switch_modes_cleanly() {
    let orig = "\
[Theme]
Current=omarchy

[Autologin]
# existing comment
User=tester
Session = omarchy.desktop

[Users]
RememberLastUser=true
";
    let autologin = render_sddm_autologin(orig, "fallback");
    assert!(autologin.contains("User=tester\n"));
    assert!(autologin.contains("Session=kylver.desktop\n"));
    assert!(autologin.contains("[Theme]\nCurrent=omarchy\n"));
    assert!(autologin.contains("[Users]\nRememberLastUser=true\n"));
    assert!(!autologin.contains("omarchy.desktop"));

    let picker = render_sddm_picker(orig);
    assert!(picker.contains("# disabled-by-kylver: [Autologin]\n"));
    assert!(picker.contains("# disabled-by-kylver: User=tester\n"));
    assert!(picker.contains("# disabled-by-kylver: Session = omarchy.desktop\n"));
    assert!(picker.contains("# existing comment\n"));
    assert!(picker.contains("[Users]\nRememberLastUser=true\n"));

    let missing_keys = "[Autologin]\nRelogin=false\n";
    let filled = render_sddm_autologin(missing_keys, "alice");
    assert!(filled.contains("User=alice\n"));
    assert!(filled.contains("Session=kylver.desktop\n"));

    let no_section = "[Theme]\nCurrent=breeze\n";
    let appended = render_sddm_autologin(no_section, "alice");
    assert!(appended.contains("[Autologin]\nUser=alice\nSession=kylver.desktop\n"));
}

#[test]
fn render_greetd_handles_tuigreet_agreety_and_omarchy_note() {
    let omarchy_auto = render_greetd_config(
        SessionMode::Autologin,
        TargetProfile::Omarchy,
        Some("tester"),
        false,
    );
    assert!(omarchy_auto.contains("sudo kylverctl login-manager restore"));
    assert!(omarchy_auto.contains("sudo omarchy-system-login tester --autologin"));
    assert!(omarchy_auto.contains(GREETD_AUTOLOGIN_CMD));
    assert!(omarchy_auto.contains("user = \"tester\""));
    assert!(omarchy_auto.contains(GREETD_AGREETY_CMD));

    let arch_picker = render_greetd_config(
        SessionMode::Picker,
        TargetProfile::Arch,
        Some("tester"),
        true,
    );
    assert!(!arch_picker.contains("omarchy-system-login"));
    assert!(!arch_picker.contains("[initial_session]"));
    assert!(arch_picker.contains(GREETD_TUIGREET_CMD));
}

#[test]
fn detection_prioritizes_enabled_greetd_over_stale_sddm_on_omarchy() {
    let sb = Sandbox::new();
    sb.write("/etc/os-release", "ID=omarchy\nID_LIKE=arch\n", 0o644);
    sb.write(
        "/etc/sddm.conf.d/autologin.conf",
        "[Autologin]\nUser=tester\nSession=omarchy.desktop\n",
        0o644,
    );
    sb.write(
        "/etc/sddm.conf.d/99-omarchy-login.conf",
        "[Theme]\nCurrent=omarchy\n",
        0o644,
    );
    sb.write("/etc/greetd/config.toml", "[terminal]\nvt = 1\n", 0o644);
    sb.link_dm("greetd.service");

    let state = detect_state(
        &sb.env(Some("tester")),
        &FakeProbe::default(),
        TargetArg::Auto,
        ManagerArg::Auto,
    )
    .expect("detect");
    assert_eq!(state.target.profile, TargetProfile::Omarchy);
    assert_eq!(state.enabled_dm.as_deref(), Some("greetd"));
    assert_eq!(state.active_manager, LoginManager::Greetd);

    let sb_wants = Sandbox::new();
    sb_wants.write("/etc/os-release", "ID=omarchy\n", 0o644);
    sb_wants.write(
        "/etc/sddm.conf.d/autologin.conf",
        "[Autologin]\nUser=tester\nSession=omarchy.desktop\n",
        0o644,
    );
    sb_wants.link_wants("multi-user.target.wants", "sddm.service");
    sb_wants.link_wants("graphical.target.wants", "greetd.service");

    let wants_state = detect_state(
        &sb_wants.env(Some("tester")),
        &FakeProbe::default(),
        TargetArg::Auto,
        ManagerArg::Auto,
    )
    .expect("detect wants");
    assert_eq!(wants_state.enabled_dm.as_deref(), Some("greetd"));
    assert_eq!(wants_state.active_manager, LoginManager::Greetd);
}

#[test]
fn omarchy_greetd_mode_switches_preserve_original_bytes_and_mode_and_restore() {
    let sb = Sandbox::new();
    sb.write("/etc/os-release", "ID=omarchy\nID_LIKE=arch\n", 0o644);
    sb.link_dm("greetd.service");
    let orig_greetd = "[terminal]\nvt = 1\n\n[initial_session]\ncommand = \"/usr/share/omarchy/default/splash/login-session\"\nuser = \"tester\"";
    let greetd_path = sb.write("/etc/greetd/config.toml", orig_greetd, 0o640);
    let orig_sddm = "[Autologin]\nUser=tester\nSession=omarchy.desktop\n";
    let sddm_path = sb.write("/etc/sddm.conf.d/autologin.conf", orig_sddm, 0o644);

    let (code, out, err) = sb.run(
        &parse_lm(&["setup", "--mode", "autologin"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(out.contains("omarchy-system-login"));
    assert!(out.contains("agreety fallback"));
    assert_eq!(fs::read_to_string(&sddm_path).expect("sddm"), orig_sddm);

    let backup_file = sb
        .state_dir
        .join("greetd-backup/files/etc/greetd/config.toml");
    assert_eq!(
        fs::read_to_string(&backup_file).expect("backup"),
        orig_greetd
    );
    assert_eq!(file_mode(&backup_file), 0o640);

    // Re-running autologin must not overwrite the original backup.
    let (code, _, err) = sb.run(
        &parse_lm(&["setup", "--mode", "autologin"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert_eq!(
        fs::read_to_string(&backup_file).expect("backup unchanged"),
        orig_greetd
    );

    // Installing tuigreet and switching to picker writes tuigreet and drops [initial_session].
    sb.write("/usr/bin/tuigreet", "#!/bin/sh\n", 0o755);
    let (code, out, err) = sb.run(
        &parse_lm(&["setup", "--mode", "picker"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(!out.contains("agreety fallback"));
    let picker_cfg = fs::read_to_string(&greetd_path).expect("picker cfg");
    assert!(picker_cfg.contains(GREETD_TUIGREET_CMD));
    assert!(!picker_cfg.contains("[initial_session]"));
    assert_eq!(
        fs::read_to_string(&backup_file).expect("backup still original"),
        orig_greetd
    );

    // Keep mode leaves config untouched.
    let (code, _, err) = sb.run(
        &parse_lm(&["setup", "--mode", "keep"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert_eq!(
        fs::read_to_string(&greetd_path).expect("keep cfg"),
        picker_cfg
    );

    // Dry-run restore mutates nothing.
    let (code, out, err) = sb.run(&parse_lm(&["--revert", "--dry-run"]), Some("tester"), false);
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(out.contains("[dry-run]"));
    assert_eq!(
        fs::read_to_string(&greetd_path).expect("dry-run unchanged"),
        picker_cfg
    );
    assert!(backup_file.exists());

    // Restore brings back exact original bytes and mode and cleans up state dir.
    let (code, _, err) = sb.run(&parse_lm(&["--revert"]), Some("tester"), false);
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert_eq!(
        fs::read_to_string(&greetd_path).expect("restored"),
        orig_greetd
    );
    assert_eq!(file_mode(&greetd_path), 0o640);
    assert_eq!(
        fs::read_to_string(&sddm_path).expect("stale sddm untouched"),
        orig_sddm
    );
    assert!(!sb.state_dir.join("greetd-backup").exists());
    assert!(!sb.state_dir.exists());
}

#[test]
fn omarchy_sddm_round_trip_preserves_backup_and_avoids_stray_dropin() {
    let sb = Sandbox::new();
    sb.write("/etc/os-release", "ID=omarchy\nID_LIKE=arch\n", 0o644);
    let orig_auto = "[Autologin]\nUser=tester\nSession=omarchy.desktop\n";
    let orig_theme = "[Theme]\nCurrent=omarchy\n";
    let auto_path = sb.write("/etc/sddm.conf.d/autologin.conf", orig_auto, 0o640);
    let theme_path = sb.write("/etc/sddm.conf.d/99-omarchy-login.conf", orig_theme, 0o644);
    // Sibling state file ensures restore leaves state_dir in place.
    fs::write(
        sb.state_dir.join("install-source.toml"),
        "origin = \"release-pkg\"\n",
    )
    .expect("state");

    let (code, out, err) = sb.run(
        &parse_lm(&["setup", "--mode", "autologin"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(out.contains("omarchy-settings"));
    assert!(
        fs::read_to_string(&auto_path)
            .expect("auto")
            .contains("Session=kylver.desktop")
    );
    assert_eq!(fs::read_to_string(&theme_path).expect("theme"), orig_theme);

    let (code, _, err) = sb.run(
        &parse_lm(&["setup", "--mode", "picker"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(
        fs::read_to_string(&auto_path)
            .expect("picker")
            .contains("# disabled-by-kylver: [Autologin]")
    );

    // Switching picker -> autologin must update original autologin.conf instead of creating 99-kylver-autologin.conf.
    let (code, _, err) = sb.run(
        &parse_lm(&["setup", "--mode", "autologin"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(
        !sb.root
            .join("etc/sddm.conf.d/99-kylver-autologin.conf")
            .exists()
    );
    assert!(
        fs::read_to_string(&auto_path)
            .expect("auto2")
            .contains("Session=kylver.desktop")
    );

    let (code, _, err) = sb.run(&parse_lm(&["restore"]), Some("tester"), false);
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert_eq!(fs::read_to_string(&auto_path).expect("restored"), orig_auto);
    assert_eq!(file_mode(&auto_path), 0o640);
    assert!(!sb.state_dir.join("sddm-backup").exists());
    assert!(sb.state_dir.join("install-source.toml").exists());
}

#[test]
fn vanilla_arch_sddm_and_greetd_creation_and_no_dm_handling() {
    let sb_sddm = Sandbox::new();
    sb_sddm.write("/etc/os-release", "ID=arch\n", 0o644);
    sb_sddm.link_dm("sddm.service");

    let (code, out, err) = sb_sddm.run(
        &parse_lm(&["setup", "--mode", "picker"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(out.contains("picker mode is already active"));
    assert!(
        !sb_sddm
            .root
            .join("etc/sddm.conf.d/99-kylver-autologin.conf")
            .exists()
    );

    let (code, _, err) = sb_sddm.run(
        &parse_lm(&["setup", "--mode", "autologin"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    let created = sb_sddm
        .root
        .join("etc/sddm.conf.d/99-kylver-autologin.conf");
    assert!(created.is_file());

    // Switching created file to picker and back preserves `created` manifest entry so restore deletes it.
    let (code, _, err) = sb_sddm.run(
        &parse_lm(&["setup", "--mode", "picker"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(
        fs::read_to_string(&created)
            .expect("picker")
            .contains("# disabled-by-kylver: [Autologin]")
    );

    let (code, _, err) = sb_sddm.run(&parse_lm(&["restore"]), Some("tester"), false);
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(!created.exists());

    // Fresh no-DM Vanilla Arch reports none and refuses mutating setup without --manager.
    let sb_none = Sandbox::new();
    sb_none.write("/etc/os-release", "ID=arch\n", 0o644);
    let (code, out, err) = sb_none.run(&parse_lm(&["status"]), Some("tester"), true);
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    let parsed: Value = serde_json::from_str(&out).expect("status json");
    assert_eq!(parsed["target"], "arch");
    assert_eq!(parsed["active_manager"], "none");

    let (code, _, err) = sb_none.run(
        &parse_lm(&["setup", "--mode", "autologin"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::FAILURE);
    assert!(err.contains("--manager greetd|sddm"));

    let (code, out, err) = sb_none.run(
        &parse_lm(&["setup", "--mode", "keep"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(out.contains("kylver --session"));

    // Explicit --manager greetd creates /etc/greetd/config.toml and restore removes it.
    sb_none.write("/usr/bin/tuigreet", "#!/bin/sh\n", 0o755);
    let (code, out, err) = sb_none.run(
        &parse_lm(&["setup", "--manager", "greetd", "--mode", "picker"]),
        Some("tester"),
        true,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    let setup_json: Value = serde_json::from_str(&out).expect("setup json");
    assert_eq!(setup_json["manager"], "greetd");
    let greetd_cfg = sb_none.root.join("etc/greetd/config.toml");
    assert!(greetd_cfg.is_file());
    assert!(
        fs::read_to_string(&greetd_cfg)
            .expect("cfg")
            .contains(GREETD_TUIGREET_CMD)
    );

    let (code, out, err) = sb_none.run(&parse_lm(&["restore"]), Some("tester"), true);
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    let restore_json: Value = serde_json::from_str(&out).expect("restore json");
    assert_eq!(restore_json["ok"], true);
    assert!(!greetd_cfg.exists());
}

#[test]
fn implicit_root_autologin_is_refused_and_other_dm_is_reported() {
    let sb = Sandbox::new();
    sb.write("/etc/os-release", "ID=arch\n", 0o644);
    sb.link_dm("greetd.service");

    let (code, _, err) = sb.run(
        &parse_lm(&["setup", "--mode", "autologin"]),
        Some("root"),
        false,
    );
    assert_eq!(code, ExitCode::FAILURE);
    assert!(err.contains("--user"));

    let (code, out, err) = sb.run(
        &parse_lm(&["setup", "--mode", "picker"]),
        Some("root"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(out.contains("Configured greetd (picker"));

    let sb_gdm = Sandbox::new();
    sb_gdm.write("/etc/os-release", "ID=arch\n", 0o644);
    sb_gdm.link_dm("gdm.service");
    let (code, _, err) = sb_gdm.run(
        &parse_lm(&["setup", "--mode", "autologin"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::FAILURE);
    assert!(err.contains("gdm"));

    let (code, out, err) = sb_gdm.run(
        &parse_lm(&["setup", "--mode", "keep"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert!(out.contains("Leaving gdm untouched"));
}

#[test]
fn backup_manifest_rejects_unsafe_paths_and_keeps_dir_on_missing_backup() {
    let sb = Sandbox::new();
    let store = BackupStore::greetd(sb.root.clone(), sb.state_dir.clone());
    fs::create_dir_all(store.backup_dir()).expect("mkdir backup");

    for bad_manifest in [
        "modified\t/etc/passwd\tfiles/etc/passwd\n",
        "modified\t/etc/greetd/../passwd\tfiles/etc/greetd/config.toml\n",
        "modified\t/etc/greetd/config.toml\t../escape\n",
        "created\t/etc/greetd/config.toml\tfiles/etc/greetd/config.toml\n",
        "bogus\t/etc/greetd/config.toml\t-\n",
    ] {
        fs::write(store.manifest_path(), bad_manifest).expect("write bad manifest");
        assert!(
            store.restore(false).is_err(),
            "expected manifest error for: {bad_manifest:?}"
        );
    }

    fs::write(
        store.manifest_path(),
        "modified\t/etc/greetd/config.toml\tfiles/etc/greetd/config.toml\n",
    )
    .expect("write missing backup manifest");
    let report = store.restore(false).expect("restore missing backup");
    assert_eq!(report.warnings.len(), 1);
    assert!(store.backup_dir().exists());
}

#[test]
fn setup_preserves_existing_mode_and_records_owner_while_supporting_legacy_manifests() {
    use std::os::unix::fs::MetadataExt;

    let sb = Sandbox::new();
    sb.write("/etc/os-release", "ID=arch\n", 0o644);
    sb.link_dm("greetd.service");
    let greetd_path = sb.write("/etc/greetd/config.toml", "[terminal]\nvt = 1\n", 0o640);
    let orig_meta = fs::metadata(&greetd_path).expect("stat orig greetd");

    let (code, _, err) = sb.run(
        &parse_lm(&["setup", "--mode", "autologin", "--user", "tester"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert_eq!(file_mode(&greetd_path), 0o640);

    let store = BackupStore::greetd(sb.root.clone(), sb.state_dir.clone());
    let manifest = fs::read_to_string(store.manifest_path()).expect("read manifest");
    let cols: Vec<&str> = manifest.trim().split('\t').collect();
    assert_eq!(cols.len(), 6, "expected 6-column manifest: {manifest}");
    assert_eq!(cols[3], orig_meta.uid().to_string());
    assert_eq!(cols[4], orig_meta.gid().to_string());
    assert_eq!(cols[5], "0640");

    let (code, _, err) = sb.run(&parse_lm(&["restore"]), Some("tester"), false);
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert_eq!(file_mode(&greetd_path), 0o640);

    // Verify legacy 3-column manifests remain readable and preserve live file mode on re-setup.
    let sddm_sb = Sandbox::new();
    sddm_sb.write("/etc/os-release", "ID=omarchy\n", 0o644);
    sddm_sb.link_dm("sddm.service");
    let sddm_path = sddm_sb.write(
        "/etc/sddm.conf.d/autologin.conf",
        "[Autologin]\nUser=tester\nSession=hyprland\n",
        0o600,
    );
    let sddm_store = BackupStore::sddm(sddm_sb.root.clone(), sddm_sb.state_dir.clone());
    let backup_file = sddm_store.backup_file_for("/etc/sddm.conf.d/autologin.conf");
    fs::create_dir_all(backup_file.parent().expect("parent")).expect("mkdir backup files");
    fs::write(&backup_file, "[Autologin]\nUser=tester\nSession=hyprland\n").expect("write backup");
    fs::set_permissions(&backup_file, fs::Permissions::from_mode(0o600)).expect("chmod backup");
    fs::write(
        sddm_store.manifest_path(),
        "modified\t/etc/sddm.conf.d/autologin.conf\tfiles/etc/sddm.conf.d/autologin.conf\n",
    )
    .expect("write legacy manifest");

    let (code, _, err) = sddm_sb.run(
        &parse_lm(&["setup", "--mode", "picker"]),
        Some("tester"),
        false,
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert_eq!(file_mode(&sddm_path), 0o600);
    let report = sddm_store.restore(false).expect("restore legacy manifest");
    assert!(report.warnings.is_empty());
    assert_eq!(file_mode(&sddm_path), 0o600);
}

#[test]
fn backup_and_detect_reject_symlinks_oversized_files_control_chars_and_trailing_slashes() {
    let sb = Sandbox::new();
    let store = BackupStore::sddm(sb.root.clone(), sb.state_dir.clone());
    fs::create_dir_all(store.backup_dir()).expect("mkdir backup");

    let real_target = sb.write("/etc/real.conf", "secret", 0o600);
    let symlink_manifest = store.manifest_path().to_path_buf();
    symlink(&real_target, &symlink_manifest).expect("symlink manifest");
    assert!(store.load_entries().is_err());
    assert!(!store.has_manifest());
    fs::remove_file(&symlink_manifest).expect("remove symlink manifest");

    for bad_manifest in [
        "modified\t/etc/sddm.conf.d/a\rb.conf\tfiles/etc/sddm.conf.d/ab.conf\n",
        "modified\t/etc/sddm.conf.d/\tfiles/etc/sddm.conf.d/a.conf\n",
        "modified\t/etc/sddm.conf.d/a.conf\tfiles/etc/sddm.conf.d/\n",
        "modified\t/etc/sddm.conf.d/a.conf\tfiles/etc/sddm.conf.d/a\rb.conf\n",
    ] {
        fs::write(store.manifest_path(), bad_manifest).expect("write bad manifest");
        assert!(
            store.load_entries().is_err(),
            "expected rejection for {bad_manifest:?}"
        );
    }

    let huge_path = sb.write(
        "/etc/sddm.conf.d/huge.conf",
        &"x".repeat((super::backup::MAX_CONFIG_BYTES + 1) as usize),
        0o644,
    );
    fs::write(store.manifest_path(), "").expect("clear manifest");
    assert!(
        store
            .backup_once(&huge_path, "/etc/sddm.conf.d/huge.conf")
            .is_err()
    );

    let conf_dir = sb.root.join("etc/sddm.conf.d");
    symlink(&real_target, conf_dir.join("link.conf")).expect("symlink dropin");
    fs::write(
        conf_dir.join("bad\tname.conf"),
        "[Autologin]\nUser=tester\n",
    )
    .expect("write control char dropin");
    fs::write(conf_dir.join("good.conf"), "[Autologin]\nUser=tester\n")
        .expect("write valid dropin");
    let found = super::detect::find_sddm_autologin_files(&sb.root, &store).expect("scan dropins");
    let rels: Vec<&str> = found.iter().map(|f| f.rel_path.as_str()).collect();
    assert_eq!(rels, vec!["/etc/sddm.conf.d/good.conf"]);

    // Missing BackupKind::Created target must not error or be reported as removed.
    fs::write(
        store.manifest_path(),
        "created\t/etc/sddm.conf.d/never-created.conf\t-\n",
    )
    .expect("write created manifest");
    let report = store.restore(false).expect("restore missing created");
    assert!(report.removed.is_empty());
    assert!(report.warnings.is_empty());
}

#[test]
fn detect_enabled_dm_skips_dev_null_masked_links() {
    let sb = Sandbox::new();
    let systemd_dir = sb.root.join("etc/systemd/system");
    let wants_dir = systemd_dir.join("multi-user.target.wants");
    fs::create_dir_all(&wants_dir).expect("mkdir wants");
    symlink("/dev/null", systemd_dir.join("display-manager.service"))
        .expect("mask display-manager");
    symlink("/dev/null", wants_dir.join("greetd.service")).expect("mask greetd");

    let env = LoginManagerEnv {
        root: sb.root.clone(),
        state_dir: sb.state_dir.clone(),
        user_home: None,
        default_user: Some("tester".to_owned()),
    };
    let probe = FakeProbe::default();
    assert_eq!(super::detect::detect_enabled_dm(&env, &probe), None);

    symlink(
        "/usr/lib/systemd/system/sddm.service",
        wants_dir.join("sddm.service"),
    )
    .expect("enable sddm");
    assert_eq!(
        super::detect::detect_enabled_dm(&env, &probe).as_deref(),
        Some("sddm")
    );
}

#[test]
fn write_attrs_and_restore_preserve_owner_and_mode_for_3_and_5_column_manifests() {
    use std::os::unix::fs::MetadataExt;

    let sb = Sandbox::new();
    let target = sb.write("/etc/greetd/config.toml", "live\n", 0o640);
    let live_meta = fs::metadata(&target).expect("stat live target");
    let store = BackupStore::greetd(sb.root.clone(), sb.state_dir.clone());
    let backup_file = store.backup_file_for("/etc/greetd/config.toml");
    fs::create_dir_all(backup_file.parent().expect("backup parent")).expect("mkdir backup");
    fs::write(&backup_file, "orig\n").expect("write backup");
    fs::set_permissions(&backup_file, fs::Permissions::from_mode(0o600)).expect("chmod backup");

    // 5-column manifest: keep manifest owner even when live target exists with different owner,
    // while taking mode from the live file.
    fs::write(
        store.manifest_path(),
        "modified\t/etc/greetd/config.toml\tfiles/etc/greetd/config.toml\t1234\t5678\n",
    )
    .expect("write 5-column manifest");
    let five_col = store.load_entries().expect("load 5-column manifest");
    assert_eq!(
        store
            .write_attrs_for(&target, &five_col[0])
            .expect("5-col attrs with live file"),
        (0o640, Some((1234, 5678)))
    );
    let missing_target = sb.root.join("etc/greetd/missing.toml");
    assert_eq!(
        store
            .write_attrs_for(&missing_target, &five_col[0])
            .expect("5-col attrs without live file"),
        (0o644, Some((1234, 5678)))
    );

    // Restore attribute resolution preserves backup owner on legacy 3-column manifests
    // and manifest owner on 5-column manifests.
    assert_eq!(
        super::backup::resolve_restore_attrs(None, None, (42, 43), 0o600),
        (0o600, Some((42, 43)))
    );
    assert_eq!(
        super::backup::resolve_restore_attrs(Some((1234, 5678)), None, (42, 43), 0o600),
        (0o600, Some((1234, 5678)))
    );
    assert_eq!(
        super::backup::resolve_restore_attrs(Some((1234, 5678)), Some(0o640), (42, 43), 0o600),
        (0o640, Some((1234, 5678)))
    );

    // End-to-end 3-column manifest keeps live mode and owner in write_attrs_for.
    fs::write(
        store.manifest_path(),
        "modified\t/etc/greetd/config.toml\tfiles/etc/greetd/config.toml\n",
    )
    .expect("write 3-column manifest");
    let three_col = store.load_entries().expect("load 3-column manifest");
    assert_eq!(
        store
            .write_attrs_for(&target, &three_col[0])
            .expect("3-col attrs"),
        (0o640, Some((live_meta.uid(), live_meta.gid())))
    );

    // End-to-end 5-column restore (using current uid/gid so unprivileged fchown succeeds)
    // restores backup content and backup mode.
    fs::write(
        store.manifest_path(),
        format!(
            "modified\t/etc/greetd/config.toml\tfiles/etc/greetd/config.toml\t{}\t{}\n",
            live_meta.uid(),
            live_meta.gid()
        ),
    )
    .expect("write 5-column live-owner manifest");
    let report = store.restore(false).expect("restore 5-column manifest");
    assert!(report.warnings.is_empty());
    assert_eq!(
        fs::read_to_string(&target).expect("read restored"),
        "orig\n"
    );
    assert_eq!(file_mode(&target), 0o600);
}
