//! Hermetic `TempDir` integration tests for `crates/xtask` installation, packaging, and
//! uninstallation workflows.
//!
//! Every test runs inside an isolated [`tempfile::TempDir`] with overridden `HOME`, `BIN_DIR`,
//! `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `CARGO_TARGET_DIR`, and an injectable [`SystemctlRunner`]
//! (or hermetic `PATH` stub for CLI end-to-end tests) so the host filesystem and user systemd
//! session are never touched.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use tempfile::TempDir;
use xtask::fs_ops::{MANAGED_MARKER, MODE_DATA_FILE, MODE_EXECUTABLE};
use xtask::runner::{BuildRunner, CommandOutcome, SystemctlRunner};
use xtask::{
    BINARIES, BUNDLED_ASSET_DIRS, EnvPaths, InstallArgs, TaskContext, UninstallArgs, run_install,
    run_uninstall,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve repository root")
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directory");
    }
    fs::write(path, content).expect("write file");
}

fn write_executable(path: &Path, content: &str) {
    write_file(path, content);
    fs::set_permissions(path, fs::Permissions::from_mode(MODE_EXECUTABLE))
        .expect("set executable mode");
}

fn file_mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("read file metadata")
        .permissions()
        .mode()
        & 0o777
}

/// Captures a deterministic snapshot of every entry under `root` so `--dry-run` and pre-flight
/// failure tests can prove zero filesystem mutations occurred.
fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .expect("read dir for snapshot")
            .map(|entry| entry.expect("dir entry"))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .expect("strip snapshot prefix")
                .to_path_buf();
            let meta = fs::symlink_metadata(&path).expect("symlink_metadata");
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&path).expect("read_link");
                out.insert(rel, format!("symlink:{}", target.display()));
            } else if meta.is_dir() {
                out.insert(rel, "dir".to_owned());
                walk(base, &path, out);
            } else {
                let bytes = fs::read(&path).expect("read file bytes");
                let mode = meta.permissions().mode() & 0o777;
                out.insert(
                    rel,
                    format!("file:{mode:o}:{}", String::from_utf8_lossy(&bytes)),
                );
            }
        }
    }

    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[derive(Default)]
struct RecordingSystemctl {
    calls: Vec<Vec<String>>,
    fail_on_subcommand: Option<String>,
}

impl SystemctlRunner for RecordingSystemctl {
    fn run_user(&mut self, args: &[&str]) -> Result<CommandOutcome> {
        let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let should_fail = self
            .fail_on_subcommand
            .as_deref()
            .is_some_and(|sub| args.first().copied() == Some(sub));
        self.calls.push(owned);
        if should_fail {
            Ok(CommandOutcome::failed("simulated systemctl failure"))
        } else {
            Ok(CommandOutcome::ok())
        }
    }
}

#[derive(Default)]
struct RecordingBuilder {
    calls: Vec<Vec<String>>,
}

impl BuildRunner for RecordingBuilder {
    fn build_release(&mut self, _repo_root: &Path, packages: &[&str]) -> Result<()> {
        self.calls
            .push(packages.iter().map(|pkg| (*pkg).to_owned()).collect());
        Ok(())
    }
}

struct Sandbox {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
    bin_dir: PathBuf,
    config_home: PathBuf,
    data_home: PathBuf,
    target_dir: PathBuf,
    source_bin_dir: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        Self::with_dir_names("local-bin", "data")
    }

    fn with_dir_names(bin_dir_name: &str, data_dir_name: &str) -> Self {
        let temp = tempfile::tempdir().expect("create isolated tempdir");
        let root = temp.path().to_path_buf();
        let home = root.join("home");
        let bin_dir = root.join(bin_dir_name);
        let config_home = root.join("config");
        let data_home = root.join(data_dir_name);
        let target_dir = root.join("target");
        let source_bin_dir = target_dir.join("release");

        for dir in [&home, &bin_dir, &config_home, &data_home, &source_bin_dir] {
            fs::create_dir_all(dir).expect("create sandbox directory");
        }

        let sb = Self {
            _temp: temp,
            root,
            home,
            bin_dir,
            config_home,
            data_home,
            target_dir,
            source_bin_dir,
        };
        sb.seed_dummy_binaries("v1");
        sb
    }

    fn seed_dummy_binaries(&self, tag: &str) {
        for bin in BINARIES {
            write_executable(
                &self.source_bin_dir.join(bin),
                &format!("#!/usr/bin/env bash\necho '{bin} {tag}'\n"),
            );
        }
    }

    fn env_paths(&self) -> EnvPaths {
        EnvPaths {
            home: Some(self.home.clone()),
            bin_dir: Some(self.bin_dir.clone()),
            xdg_config_home: Some(self.config_home.clone()),
            xdg_data_home: Some(self.data_home.clone()),
            cargo_target_dir: Some(self.target_dir.clone()),
        }
    }

    fn local_install_args(&self) -> InstallArgs {
        InstallArgs {
            local: true,
            destdir: None,
            prefix: None,
            dry_run: false,
            skip_build: true,
            bin_dir: None,
            enable_systemd: false,
            source_bin_dir: Some(self.source_bin_dir.clone()),
            repo_root: Some(repo_root()),
        }
    }

    fn local_uninstall_args(&self) -> UninstallArgs {
        UninstallArgs {
            local: true,
            dry_run: false,
            purge_config: false,
            bin_dir: None,
        }
    }

    fn run_install_captured(
        &self,
        args: &InstallArgs,
        systemctl: &mut RecordingSystemctl,
        builder: &mut RecordingBuilder,
    ) -> Result<(String, String)> {
        let env_paths = self.env_paths();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut ctx = TaskContext {
            env_paths: &env_paths,
            systemctl,
            builder,
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        run_install(args, &mut ctx)?;
        Ok((
            String::from_utf8(stdout).expect("utf8 stdout"),
            String::from_utf8(stderr).expect("utf8 stderr"),
        ))
    }

    fn run_uninstall_captured(
        &self,
        args: &UninstallArgs,
        systemctl: &mut RecordingSystemctl,
    ) -> Result<(String, String)> {
        let env_paths = self.env_paths();
        let mut builder = RecordingBuilder::default();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut ctx = TaskContext {
            env_paths: &env_paths,
            systemctl,
            builder: &mut builder,
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        run_uninstall(args, &mut ctx)?;
        Ok((
            String::from_utf8(stdout).expect("utf8 stdout"),
            String::from_utf8(stderr).expect("utf8 stderr"),
        ))
    }
}

#[test]
fn dry_run_install_and_uninstall_make_zero_fs_changes_and_zero_systemctl_calls() {
    let sb = Sandbox::new();
    write_file(&sb.config_home.join("kylver/shell.toml"), "# user config\n");
    write_file(
        &sb.data_home.join("kylver/extensions/stale.ext/init.luau"),
        "-- stale\n",
    );

    let before = snapshot_tree(&sb.root);
    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();

    // 1. Local install --dry-run (even without --skip-build, builder must not run)
    let mut local_args = sb.local_install_args();
    local_args.dry_run = true;
    local_args.skip_build = false;
    local_args.enable_systemd = true;
    let (stdout, stderr) = sb
        .run_install_captured(&local_args, &mut systemctl, &mut builder)
        .expect("local install --dry-run");
    assert!(stdout.contains("[dry-run]"));
    assert!(stdout.contains("cargo build --release"));
    assert!(stdout.contains("kylver-portal"));
    assert!(stdout.contains("input.toml"));
    assert!(stdout.contains("xdg-desktop-portal-kylver.service"));
    assert!(stdout.contains("org.freedesktop.impl.portal.desktop.kylver.service"));
    assert!(stdout.contains("xdg-desktop-portal/portals/kylver.portal"));
    assert!(stdout.contains("xdg-desktop-portal/kylver-portals.conf"));
    assert!(stdout.contains("/etc/pam.d/kylver-lock"));
    assert!(stdout.contains("/etc/pam.d/login"));
    assert!(stdout.contains("systemctl --user daemon-reload"));
    assert!(stdout.contains("systemctl --user enable kylver.service kylver-shell.service"));
    assert!(stderr.is_empty());
    assert_eq!(snapshot_tree(&sb.root), before);
    assert!(systemctl.calls.is_empty());
    assert!(builder.calls.is_empty());

    // 2. Destdir install --dry-run
    let destdir_args = InstallArgs {
        local: false,
        destdir: Some(sb.root.join("pkgdir")),
        prefix: Some(PathBuf::from("/usr")),
        dry_run: true,
        skip_build: true,
        bin_dir: None,
        enable_systemd: false,
        source_bin_dir: Some(sb.source_bin_dir.clone()),
        repo_root: Some(repo_root()),
    };
    let (stdout, stderr) = sb
        .run_install_captured(&destdir_args, &mut systemctl, &mut builder)
        .expect("destdir install --dry-run");
    assert!(stdout.contains("wayland-sessions/kylver.desktop"));
    assert!(stdout.contains("share/kylver/input.toml"));
    assert!(stdout.contains("xdg-desktop-portal-kylver.service"));
    assert!(stdout.contains("org.freedesktop.impl.portal.desktop.kylver.service"));
    assert!(stdout.contains("share/xdg-desktop-portal/portals/kylver.portal"));
    assert!(stdout.contains("share/xdg-desktop-portal/kylver-portals.conf"));
    assert!(stdout.contains("etc/pam.d/kylver-lock"));
    assert!(stderr.is_empty());
    assert_eq!(snapshot_tree(&sb.root), before);
    assert!(systemctl.calls.is_empty());
    assert!(builder.calls.is_empty());

    // 3. Uninstall --dry-run --purge-config
    let mut uninstall_args = sb.local_uninstall_args();
    uninstall_args.dry_run = true;
    uninstall_args.purge_config = true;
    let (stdout, stderr) = sb
        .run_uninstall_captured(&uninstall_args, &mut systemctl)
        .expect("uninstall --dry-run");
    assert!(stdout.contains("[dry-run]"));
    assert!(stdout.contains("purge user config directory"));
    assert!(stdout.contains("systemctl --user stop"));
    assert!(stdout.contains("xdg-desktop-portal-kylver.service"));
    assert!(stdout.contains("org.freedesktop.impl.portal.desktop.kylver.service"));
    assert!(stdout.contains("xdg-desktop-portal/portals/kylver.portal"));
    assert!(stdout.contains("xdg-desktop-portal/kylver-portals.conf"));
    assert!(stdout.contains("kylver-portal"));
    assert!(stderr.is_empty());
    assert_eq!(snapshot_tree(&sb.root), before);
    assert!(systemctl.calls.is_empty());
}

#[test]
fn local_install_is_idempotent_cleans_stale_assets_and_preserves_user_config() {
    let sb = Sandbox::new();

    // Seed stale bundled extension & layout that must vanish after atomic swap.
    write_file(
        &sb.data_home
            .join("kylver/extensions/stale.removed/init.luau"),
        "-- stale extension\n",
    );
    write_file(
        &sb.data_home.join("kylver/layouts/stale.layout/layout.luau"),
        "-- stale layout\n",
    );

    // Seed user config & user override extension under `~/.config/kylver/` that must NEVER be touched.
    let user_theme = sb.config_home.join("kylver/theme.toml");
    let user_input = sb.config_home.join("kylver/input.toml");
    let user_ext = sb
        .config_home
        .join("kylver/extensions/user.custom/init.luau");
    write_file(&user_theme, "name = \"user-custom\"\n");
    write_file(&user_input, "[keyboard]\nlayout = \"de\"\n");
    write_file(&user_ext, "-- user override\nreturn {}\n");

    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();
    let mut args = sb.local_install_args();
    args.enable_systemd = true;

    // First install
    let (stdout, stderr) = sb
        .run_install_captured(&args, &mut systemctl, &mut builder)
        .expect("first local install");
    assert!(stdout.contains("/usr/share/wayland-sessions/kylver.desktop"));
    assert!(stdout.contains("/etc/pam.d/kylver-lock"));
    assert!(stdout.contains("/etc/pam.d/login"));
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");

    // All 5 binaries installed with 0755
    assert_eq!(BINARIES.len(), 5);
    assert!(BINARIES.contains(&"kylver-portal"));
    for bin in BINARIES {
        let installed = sb.bin_dir.join(bin);
        assert!(installed.is_file(), "missing binary {bin}");
        assert_eq!(file_mode(&installed), MODE_EXECUTABLE);
    }

    // All 7 bundled asset subtrees + reference `input.toml` synced atomically, stale entries
    // removed, no leftover tmp/bak dirs
    let kylver_data = sb.data_home.join("kylver");
    assert!(
        kylver_data
            .join("extensions/kylver.clock/manifest.toml")
            .is_file()
    );
    assert!(kylver_data.join("layouts/dwindle/manifest.toml").is_file());
    assert!(
        kylver_data
            .join("decorations/default/manifest.toml")
            .is_file()
    );
    assert!(
        kylver_data
            .join("workflows/keybinds/manifest.toml")
            .is_file()
    );
    assert!(kylver_data.join("types/kylver-shell.d.luau").is_file());
    assert!(kylver_data.join("types/kylver-layout.d.luau").is_file());
    assert!(kylver_data.join("types/kylver-workflow.d.luau").is_file());
    assert!(kylver_data.join("types/kylver-decoration.d.luau").is_file());
    assert!(kylver_data.join("themes/default.toml").is_file());
    assert!(kylver_data.join("emojis/emojis.json").is_file());
    let local_input_toml = kylver_data.join("input.toml");
    assert!(local_input_toml.is_file(), "missing reference input.toml");
    assert_eq!(file_mode(&local_input_toml), MODE_DATA_FILE);
    assert_eq!(
        fs::read(&local_input_toml).expect("read installed input.toml"),
        fs::read(repo_root().join("data/input.toml")).expect("read repo data/input.toml")
    );
    assert!(!kylver_data.join("extensions/stale.removed").exists());
    assert!(!kylver_data.join("layouts/stale.layout").exists());

    let leftover: Vec<_> = fs::read_dir(&kylver_data)
        .expect("read kylver data dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.contains(".tmp.") || name.contains(".bak."))
        .collect();
    assert!(
        leftover.is_empty(),
        "found leftover staging/backup dirs: {leftover:?}"
    );

    // Desktop entry installed in local applications (0644), NOT wayland-sessions
    let settings_desktop = sb.data_home.join("applications/kylver-settings.desktop");
    assert!(settings_desktop.is_file());
    assert_eq!(file_mode(&settings_desktop), MODE_DATA_FILE);
    let settings_desktop_text =
        fs::read_to_string(&settings_desktop).expect("read kylver-settings.desktop");
    assert!(settings_desktop_text.contains(MANAGED_MARKER));
    assert!(settings_desktop_text.contains(&format!(
        "Exec={}",
        sb.bin_dir.join("kylver-settings").display()
    )));
    assert!(
        !sb.data_home
            .join("wayland-sessions/kylver.desktop")
            .exists()
    );

    // All 4 systemd units installed (0644) with `# managed-by: kylver`, malloc tuning, Conflicts,
    // and updated ExecStart
    let unit_dir = sb.config_home.join("systemd/user");
    for unit in [
        "kylver-session.target",
        "kylver.service",
        "kylver-shell.service",
        "xdg-desktop-portal-kylver.service",
    ] {
        let path = unit_dir.join(unit);
        assert!(path.is_file(), "missing unit {unit}");
        assert_eq!(file_mode(&path), MODE_DATA_FILE);
        let text = fs::read_to_string(&path).expect("read unit");
        assert!(text.lines().any(|line| line == MANAGED_MARKER));
    }
    let compositor_unit =
        fs::read_to_string(unit_dir.join("kylver.service")).expect("read kylver.service");
    assert!(compositor_unit.contains(&format!(
        "ExecStart={} --external-shell",
        sb.bin_dir.join("kylver").display()
    )));
    let shell_unit = fs::read_to_string(unit_dir.join("kylver-shell.service"))
        .expect("read kylver-shell.service");
    assert!(shell_unit.contains(&format!(
        "ExecStart={}",
        sb.bin_dir.join("kylver-shell").display()
    )));
    assert!(
        shell_unit.contains("Conflicts=mako.service dunst.service swaync.service hokum.service")
    );
    assert_eq!(
        shell_unit
            .lines()
            .filter(|line| *line == "Environment=MALLOC_ARENA_MAX=2")
            .count(),
        1
    );
    assert_eq!(
        shell_unit
            .lines()
            .filter(|line| *line == "Environment=MALLOC_MMAP_THRESHOLD_=131072")
            .count(),
        1
    );
    let portal_unit = fs::read_to_string(unit_dir.join("xdg-desktop-portal-kylver.service"))
        .expect("read xdg-desktop-portal-kylver.service");
    assert!(portal_unit.contains(&format!(
        "ExecStart={}",
        sb.bin_dir.join("kylver-portal").display()
    )));
    assert!(!portal_unit.contains("MALLOC_ARENA_MAX"));

    // All 3 D-Bus activation files installed (0644) with `# managed-by: kylver`
    let dbus_dir = sb.data_home.join("dbus-1/services");
    let notif_dbus = dbus_dir.join("org.kylver.Notifications.service");
    let comp_dbus = dbus_dir.join("org.kylver.Compositor.service");
    let portal_dbus = dbus_dir.join("org.freedesktop.impl.portal.desktop.kylver.service");
    assert_eq!(file_mode(&notif_dbus), MODE_DATA_FILE);
    assert_eq!(file_mode(&comp_dbus), MODE_DATA_FILE);
    assert_eq!(file_mode(&portal_dbus), MODE_DATA_FILE);
    let notif_text = fs::read_to_string(&notif_dbus).expect("read notif dbus");
    assert!(notif_text.contains(MANAGED_MARKER));
    assert!(notif_text.contains("[D-BUS Service]"));
    assert!(notif_text.contains("Name=org.freedesktop.Notifications"));
    assert!(notif_text.contains(&format!(
        "Exec={}",
        sb.bin_dir.join("kylver-shell").display()
    )));
    assert!(notif_text.contains("SystemdService=kylver-shell.service"));

    let comp_text = fs::read_to_string(&comp_dbus).expect("read comp dbus");
    assert!(comp_text.contains(MANAGED_MARKER));
    assert!(comp_text.contains("[D-BUS Service]"));
    assert!(comp_text.contains("Name=org.kylver.Compositor"));
    assert!(comp_text.contains("Exec=/usr/bin/false"));
    assert!(comp_text.contains("SystemdService=kylver.service"));

    let portal_dbus_text = fs::read_to_string(&portal_dbus).expect("read portal dbus");
    assert!(portal_dbus_text.contains(MANAGED_MARKER));
    assert!(portal_dbus_text.contains("[D-BUS Service]"));
    assert!(!portal_dbus_text.contains("[D-Bus Service]"));
    assert!(portal_dbus_text.contains("Name=org.freedesktop.impl.portal.desktop.kylver"));
    assert!(portal_dbus_text.contains(&format!(
        "Exec={}",
        sb.bin_dir.join("kylver-portal").display()
    )));
    assert!(portal_dbus_text.contains("SystemdService=xdg-desktop-portal-kylver.service"));

    // XDG Desktop Portal descriptors installed locally (0644) with `# managed-by: kylver`
    let local_portal_desc = sb
        .data_home
        .join("xdg-desktop-portal/portals/kylver.portal");
    let local_portal_conf = sb
        .config_home
        .join("xdg-desktop-portal/kylver-portals.conf");
    assert!(local_portal_desc.is_file());
    assert!(local_portal_conf.is_file());
    assert_eq!(file_mode(&local_portal_desc), MODE_DATA_FILE);
    assert_eq!(file_mode(&local_portal_conf), MODE_DATA_FILE);
    let portal_desc_text = fs::read_to_string(&local_portal_desc).expect("read kylver.portal");
    assert!(portal_desc_text.lines().any(|line| line == MANAGED_MARKER));
    assert!(portal_desc_text.contains("DBusName=org.freedesktop.impl.portal.desktop.kylver"));
    let portal_conf_text =
        fs::read_to_string(&local_portal_conf).expect("read kylver-portals.conf");
    assert!(portal_conf_text.lines().any(|line| line == MANAGED_MARKER));
    assert!(portal_conf_text.contains("org.freedesktop.impl.portal.ScreenCast=kylver"));

    // User config completely untouched (including user input.toml)
    assert_eq!(
        fs::read_to_string(&user_theme).expect("read user theme"),
        "name = \"user-custom\"\n"
    );
    assert_eq!(
        fs::read_to_string(&user_input).expect("read user input.toml"),
        "[keyboard]\nlayout = \"de\"\n"
    );
    assert_eq!(
        fs::read_to_string(&user_ext).expect("read user ext"),
        "-- user override\nreturn {}\n"
    );

    // systemctl invoked in exact order: daemon-reload then enable
    assert_eq!(
        systemctl.calls,
        vec![
            vec!["daemon-reload".to_owned()],
            vec![
                "enable".to_owned(),
                "kylver.service".to_owned(),
                "kylver-shell.service".to_owned()
            ],
        ]
    );

    // Idempotent second run produces identical filesystem state
    let after_first = snapshot_tree(&sb.root);
    systemctl.calls.clear();
    let (_stdout2, stderr2) = sb
        .run_install_captured(&args, &mut systemctl, &mut builder)
        .expect("second idempotent local install");
    assert!(
        stderr2.is_empty(),
        "unexpected stderr on second run: {stderr2}"
    );
    assert_eq!(snapshot_tree(&sb.root), after_first);
}

#[test]
fn spaces_percent_quotes_and_unmanaged_file_protection_work_correctly() {
    let sb = Sandbox::with_dir_names(r#"my o'brien "bin" 100%"#, "my share data %dir");

    // Seed unmanaged user unit (regular file), unmanaged D-Bus file (regular file), unmanaged
    // portal config file, and unmanaged symlink at another unit path — all must survive install
    // AND uninstall untouched.
    let unit_dir = sb.config_home.join("systemd/user");
    let custom_compositor_unit = unit_dir.join("kylver.service");
    let custom_compositor_content = "[Unit]\nDescription=User custom compositor unit\n";
    write_file(&custom_compositor_unit, custom_compositor_content);

    let symlink_target = sb.root.join("external-target.target");
    write_file(
        &symlink_target,
        "# managed-by: kylver\n[Unit]\nDescription=Through symlink\n",
    );
    let symlinked_target_unit = unit_dir.join("kylver-session.target");
    fs::create_dir_all(&unit_dir).expect("create unit dir");
    symlink(&symlink_target, &symlinked_target_unit).expect("create symlinked unit");

    let custom_dbus = sb
        .data_home
        .join("dbus-1/services/org.kylver.Compositor.service");
    let custom_dbus_content = "[D-BUS Service]\nName=org.kylver.Compositor\nExec=/custom/bin\n";
    write_file(&custom_dbus, custom_dbus_content);

    let custom_portal_conf = sb
        .config_home
        .join("xdg-desktop-portal/kylver-portals.conf");
    let custom_portal_conf_content = "[preferred]\ndefault=wlr\n";
    write_file(&custom_portal_conf, custom_portal_conf_content);

    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();
    let args = sb.local_install_args();

    let (_stdout, stderr) = sb
        .run_install_captured(&args, &mut systemctl, &mut builder)
        .expect("install with special chars and unmanaged files");

    // Warnings emitted for all unmanaged paths
    assert!(
        stderr.contains("refusing to overwrite unmanaged user file"),
        "expected unmanaged-file warning in stderr, got: {stderr}"
    );
    assert!(
        stderr.contains("kylver-portals.conf"),
        "expected unmanaged portal config warning in stderr, got: {stderr}"
    );

    // Unmanaged regular files and symlink untouched byte-for-byte
    assert_eq!(
        fs::read_to_string(&custom_compositor_unit).expect("read custom unit"),
        custom_compositor_content
    );
    assert!(
        fs::symlink_metadata(&symlinked_target_unit)
            .expect("symlink metadata")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(&custom_dbus).expect("read custom dbus"),
        custom_dbus_content
    );
    assert_eq!(
        fs::read_to_string(&custom_portal_conf).expect("read custom portal conf"),
        custom_portal_conf_content
    );

    // Managed kylver-shell.service rendered with properly quoted & escaped path (`\"` and `%%`)
    let shell_unit = fs::read_to_string(unit_dir.join("kylver-shell.service"))
        .expect("read kylver-shell.service");
    assert_eq!(
        file_mode(&unit_dir.join("kylver-shell.service")),
        MODE_DATA_FILE
    );
    let expected_escaped_shell = sb
        .bin_dir
        .join("kylver-shell")
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    assert!(
        shell_unit.contains(&format!("ExecStart=\"{expected_escaped_shell}\"")),
        "expected escaped ExecStart in kylver-shell.service:\n{shell_unit}"
    );
    assert!(shell_unit.contains("Environment=MALLOC_ARENA_MAX=2"));
    assert!(shell_unit.contains("Environment=MALLOC_MMAP_THRESHOLD_=131072"));
    assert!(
        shell_unit.contains("Conflicts=mako.service dunst.service swaync.service hokum.service")
    );

    // Managed xdg-desktop-portal-kylver.service also escapes & quotes spaced path
    let portal_unit = fs::read_to_string(unit_dir.join("xdg-desktop-portal-kylver.service"))
        .expect("read xdg-desktop-portal-kylver.service");
    let expected_escaped_portal = sb
        .bin_dir
        .join("kylver-portal")
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    assert!(
        portal_unit.contains(&format!("ExecStart=\"{expected_escaped_portal}\"")),
        "expected escaped ExecStart in xdg-desktop-portal-kylver.service:\n{portal_unit}"
    );

    // Managed D-Bus Notifications & Portal files POSIX single-quote the path containing space, `'`, `"`, `%`
    let notif_dbus = sb
        .data_home
        .join("dbus-1/services/org.kylver.Notifications.service");
    let notif_text = fs::read_to_string(&notif_dbus).expect("read notif dbus");
    let expected_posix_shell = sb
        .bin_dir
        .join("kylver-shell")
        .to_string_lossy()
        .replace('\'', "'\\''");
    assert!(
        notif_text.contains(&format!("Exec='{expected_posix_shell}'")),
        "expected POSIX-quoted Exec in D-Bus activation file:\n{notif_text}"
    );

    let portal_dbus = sb
        .data_home
        .join("dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service");
    let portal_dbus_text = fs::read_to_string(&portal_dbus).expect("read portal dbus");
    let expected_posix_portal = sb
        .bin_dir
        .join("kylver-portal")
        .to_string_lossy()
        .replace('\'', "'\\''");
    assert!(portal_dbus_text.contains("[D-BUS Service]"));
    assert!(
        portal_dbus_text.contains(&format!("Exec='{expected_posix_portal}'")),
        "expected POSIX-quoted Exec in portal D-Bus file:\n{portal_dbus_text}"
    );

    // Managed kylver.portal installed alongside preserved unmanaged kylver-portals.conf
    let managed_portal_desc = sb
        .data_home
        .join("xdg-desktop-portal/portals/kylver.portal");
    assert!(managed_portal_desc.is_file());

    // Managed kylver-settings.desktop applies two-layer Freedesktop escaping (layer-2 Exec
    // quoting/escaping followed by layer-1 key-file string escaping: `\` -> `\\\\`, `"` -> `\\"`,
    // `%` -> `%%`).
    let settings_desktop =
        fs::read_to_string(sb.data_home.join("applications/kylver-settings.desktop"))
            .expect("read settings desktop");
    let expected_desktop_settings = sb
        .bin_dir
        .join("kylver-settings")
        .to_string_lossy()
        .replace('\\', "\\\\\\\\")
        .replace('"', "\\\\\"")
        .replace('%', "%%");
    assert!(
        settings_desktop.contains(&format!("Exec=\"{expected_desktop_settings}\"")),
        "expected two-layer desktop-escaped Exec in kylver-settings.desktop:\n{settings_desktop}"
    );

    // Uninstall removes managed files while leaving all four unmanaged files untouched!
    let (_u_stdout, u_stderr) = sb
        .run_uninstall_captured(&sb.local_uninstall_args(), &mut systemctl)
        .expect("uninstall preserving unmanaged files");
    assert!(u_stderr.contains("preserving unmanaged user file"));
    assert_eq!(
        fs::read_to_string(&custom_compositor_unit).expect("custom unit preserved"),
        custom_compositor_content
    );
    assert!(
        fs::symlink_metadata(&symlinked_target_unit)
            .expect("symlink preserved")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(&custom_dbus).expect("custom dbus preserved"),
        custom_dbus_content
    );
    assert_eq!(
        fs::read_to_string(&custom_portal_conf).expect("custom portal conf preserved"),
        custom_portal_conf_content
    );
    assert!(!unit_dir.join("kylver-shell.service").exists());
    assert!(!unit_dir.join("xdg-desktop-portal-kylver.service").exists());
    assert!(!notif_dbus.exists());
    assert!(!portal_dbus.exists());
    assert!(!managed_portal_desc.exists());
}

#[test]
fn destdir_packaging_installs_exact_fhs_tree_without_touching_systemd_or_leaking_destdir() {
    let sb = Sandbox::new();
    let pkgdir = sb.root.join("pkgdir");
    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();

    let args = InstallArgs {
        local: false,
        destdir: Some(pkgdir.clone()),
        prefix: Some(PathBuf::from("/usr")),
        dry_run: false,
        skip_build: true,
        bin_dir: None,
        enable_systemd: false,
        source_bin_dir: Some(sb.source_bin_dir.clone()),
        repo_root: Some(repo_root()),
    };

    let (_stdout, stderr) = sb
        .run_install_captured(&args, &mut systemctl, &mut builder)
        .expect("destdir install");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert!(
        systemctl.calls.is_empty(),
        "--destdir must never invoke systemctl, got: {:?}",
        systemctl.calls
    );

    // 1. All 5 binaries in <pkgdir>/usr/bin (0755)
    assert_eq!(BINARIES.len(), 5);
    assert!(BINARIES.contains(&"kylver-portal"));
    for bin in BINARIES {
        let path = pkgdir.join("usr/bin").join(bin);
        assert!(path.is_file(), "missing FHS binary {}", path.display());
        assert_eq!(file_mode(&path), MODE_EXECUTABLE);
    }

    // 2. All 7 asset subtrees + reference `input.toml` in <pkgdir>/usr/share/kylver/
    for (_, subdir) in BUNDLED_ASSET_DIRS {
        let dir = pkgdir.join("usr/share/kylver").join(subdir);
        assert!(dir.is_dir(), "missing FHS data dir {}", dir.display());
    }
    assert!(
        pkgdir
            .join("usr/share/kylver/types/kylver-shell.d.luau")
            .is_file()
    );
    assert!(
        pkgdir
            .join("usr/share/kylver/themes/default.toml")
            .is_file()
    );
    assert!(
        pkgdir.join("usr/share/kylver/emojis/emojis.json").is_file(),
        "missing staged emoji dataset /usr/share/kylver/emojis/emojis.json"
    );
    let staged_input_toml = pkgdir.join("usr/share/kylver/input.toml");
    assert!(
        staged_input_toml.is_file(),
        "missing staged reference /usr/share/kylver/input.toml"
    );
    assert_eq!(file_mode(&staged_input_toml), MODE_DATA_FILE);
    assert_eq!(
        fs::read(&staged_input_toml).expect("read staged input.toml"),
        fs::read(repo_root().join("data/input.toml")).expect("read repo input.toml")
    );
    for ext_id in [
        "kylver.audio",
        "kylver.bluetooth",
        "kylver.capture",
        "kylver.clipboard",
        "kylver.clock",
        "kylver.emojis",
        "kylver.indicators",
        "kylver.keyboard-layout",
        "kylver.media",
        "kylver.menu-dialog",
        "kylver.monitor",
        "kylver.network",
        "kylver.notifications",
        "kylver.osd",
        "kylver.perf",
        "kylver.polkit",
        "kylver.portal-picker",
        "kylver.power",
        "kylver.theme-picker",
        "kylver.tray",
        "kylver.wallpaper-picker",
        "kylver.workspaces",
    ] {
        let manifest = pkgdir
            .join("usr/share/kylver/extensions")
            .join(ext_id)
            .join("manifest.toml");
        assert!(
            manifest.is_file(),
            "missing staged bundled extension manifest {}",
            manifest.display()
        );
    }

    // 3. Desktop entries (0644) pointing to /usr/bin/* (never leaking pkgdir!)
    let wayland_desktop = pkgdir.join("usr/share/wayland-sessions/kylver.desktop");
    let settings_desktop = pkgdir.join("usr/share/applications/kylver-settings.desktop");
    assert_eq!(file_mode(&wayland_desktop), MODE_DATA_FILE);
    assert_eq!(file_mode(&settings_desktop), MODE_DATA_FILE);

    let wayland_text = fs::read_to_string(&wayland_desktop).expect("read wayland desktop");
    assert!(wayland_text.contains("Exec=/usr/bin/kylver --session"));
    assert!(wayland_text.contains("TryExec=/usr/bin/kylver"));
    assert!(!wayland_text.contains(&pkgdir.display().to_string()));

    let settings_text = fs::read_to_string(&settings_desktop).expect("read settings desktop");
    assert!(settings_text.contains("Exec=/usr/bin/kylver-settings"));
    assert!(!settings_text.contains(&pkgdir.display().to_string()));

    // 4. All 4 systemd units in <pkgdir>/usr/lib/systemd/user/ (0644)
    for unit in [
        "kylver-session.target",
        "kylver.service",
        "kylver-shell.service",
        "xdg-desktop-portal-kylver.service",
    ] {
        let path = pkgdir.join("usr/lib/systemd/user").join(unit);
        assert!(path.is_file(), "missing staged unit {unit}");
        assert_eq!(file_mode(&path), MODE_DATA_FILE);
        let text = fs::read_to_string(&path).expect("read staged unit");
        assert!(text.contains(MANAGED_MARKER));
        assert!(!text.contains(&pkgdir.display().to_string()));
    }
    let staged_comp_unit = fs::read_to_string(pkgdir.join("usr/lib/systemd/user/kylver.service"))
        .expect("read staged kylver.service");
    assert!(staged_comp_unit.contains("ExecStart=/usr/bin/kylver --external-shell"));
    let staged_shell_unit =
        fs::read_to_string(pkgdir.join("usr/lib/systemd/user/kylver-shell.service"))
            .expect("read staged kylver-shell.service");
    assert!(staged_shell_unit.contains("ExecStart=/usr/bin/kylver-shell"));
    let staged_portal_unit =
        fs::read_to_string(pkgdir.join("usr/lib/systemd/user/xdg-desktop-portal-kylver.service"))
            .expect("read staged xdg-desktop-portal-kylver.service");
    assert!(staged_portal_unit.contains("ExecStart=/usr/bin/kylver-portal"));

    // 5. All 3 D-Bus activation files in <pkgdir>/usr/share/dbus-1/services/ (0644)
    let staged_notif_dbus =
        pkgdir.join("usr/share/dbus-1/services/org.kylver.Notifications.service");
    let staged_comp_dbus = pkgdir.join("usr/share/dbus-1/services/org.kylver.Compositor.service");
    let staged_portal_dbus =
        pkgdir.join("usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service");
    assert_eq!(file_mode(&staged_notif_dbus), MODE_DATA_FILE);
    assert_eq!(file_mode(&staged_comp_dbus), MODE_DATA_FILE);
    assert_eq!(file_mode(&staged_portal_dbus), MODE_DATA_FILE);
    let staged_notif_text = fs::read_to_string(&staged_notif_dbus).expect("read notif dbus");
    assert!(staged_notif_text.contains("[D-BUS Service]"));
    assert!(staged_notif_text.contains("Exec=/usr/bin/kylver-shell"));
    assert!(!staged_notif_text.contains(&pkgdir.display().to_string()));
    let staged_portal_dbus_text =
        fs::read_to_string(&staged_portal_dbus).expect("read portal dbus");
    assert!(staged_portal_dbus_text.contains(MANAGED_MARKER));
    assert!(staged_portal_dbus_text.contains("[D-BUS Service]"));
    assert!(!staged_portal_dbus_text.contains("[D-Bus Service]"));
    assert!(staged_portal_dbus_text.contains("Exec=/usr/bin/kylver-portal"));
    assert!(!staged_portal_dbus_text.contains(&pkgdir.display().to_string()));

    // 6. XDG Desktop Portal descriptors in <pkgdir>/usr/share/xdg-desktop-portal/ (0644)
    let staged_portal_desc = pkgdir.join("usr/share/xdg-desktop-portal/portals/kylver.portal");
    let staged_portal_conf = pkgdir.join("usr/share/xdg-desktop-portal/kylver-portals.conf");
    assert!(staged_portal_desc.is_file());
    assert!(staged_portal_conf.is_file());
    assert_eq!(file_mode(&staged_portal_desc), MODE_DATA_FILE);
    assert_eq!(file_mode(&staged_portal_conf), MODE_DATA_FILE);
    let staged_portal_desc_text =
        fs::read_to_string(&staged_portal_desc).expect("read staged kylver.portal");
    assert!(staged_portal_desc_text.contains("[portal]"));
    assert!(
        staged_portal_desc_text.contains("DBusName=org.freedesktop.impl.portal.desktop.kylver")
    );
    let staged_portal_conf_text =
        fs::read_to_string(&staged_portal_conf).expect("read staged kylver-portals.conf");
    assert!(staged_portal_conf_text.contains("[preferred]"));
    assert!(staged_portal_conf_text.contains("org.freedesktop.impl.portal.ScreenCast=kylver"));

    // 7. PAM lock-screen policy in <pkgdir>/etc/pam.d/kylver-lock (0644)
    let staged_pam = pkgdir.join("etc/pam.d/kylver-lock");
    assert!(
        staged_pam.is_file(),
        "missing staged /etc/pam.d/kylver-lock"
    );
    assert_eq!(file_mode(&staged_pam), MODE_DATA_FILE);
    let staged_pam_text = fs::read_to_string(&staged_pam).expect("read staged pam policy");
    assert!(staged_pam_text.starts_with("#%PAM-1.0\n"));
    assert_eq!(
        staged_pam_text,
        fs::read_to_string(repo_root().join("data/pam/kylver-lock")).expect("read repo pam policy")
    );

    // 8. Custom prefix (/usr/local) renders /usr/local/bin/* runtime paths while keeping
    //    /etc/pam.d/kylver-lock under <destdir>/etc/pam.d/
    let pkgdir_local = sb.root.join("pkgdir-local");
    let custom_args = InstallArgs {
        destdir: Some(pkgdir_local.clone()),
        prefix: Some(PathBuf::from("/usr/local")),
        ..args
    };
    sb.run_install_captured(&custom_args, &mut systemctl, &mut builder)
        .expect("destdir install with /usr/local prefix");
    let local_wayland =
        fs::read_to_string(pkgdir_local.join("usr/local/share/wayland-sessions/kylver.desktop"))
            .expect("read /usr/local wayland desktop");
    assert!(local_wayland.contains("Exec=/usr/local/bin/kylver --session"));
    assert!(local_wayland.contains("TryExec=/usr/local/bin/kylver"));
    let local_portal_unit = fs::read_to_string(
        pkgdir_local.join("usr/local/lib/systemd/user/xdg-desktop-portal-kylver.service"),
    )
    .expect("read /usr/local portal systemd unit");
    assert!(local_portal_unit.contains("ExecStart=/usr/local/bin/kylver-portal"));
    let local_portal_dbus = fs::read_to_string(pkgdir_local.join(
        "usr/local/share/dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service",
    ))
    .expect("read /usr/local portal D-Bus service");
    assert!(local_portal_dbus.contains("[D-BUS Service]"));
    assert!(local_portal_dbus.contains("Exec=/usr/local/bin/kylver-portal"));
    assert!(
        pkgdir_local
            .join("usr/local/share/xdg-desktop-portal/portals/kylver.portal")
            .is_file()
    );
    assert!(
        pkgdir_local
            .join("usr/local/share/xdg-desktop-portal/kylver-portals.conf")
            .is_file()
    );
    assert!(
        pkgdir_local
            .join("usr/local/share/kylver/input.toml")
            .is_file()
    );
    assert!(pkgdir_local.join("etc/pam.d/kylver-lock").is_file());
}

#[test]
fn uninstall_preserves_user_config_by_default_and_purges_only_with_flag() {
    let sb = Sandbox::new();
    let user_config_file = sb.config_home.join("kylver/shell.toml");
    write_file(&user_config_file, "[bar]\nposition = \"top\"\n");

    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();
    sb.run_install_captured(&sb.local_install_args(), &mut systemctl, &mut builder)
        .expect("install before uninstall");

    // 1. Default uninstall preserves ~/.config/kylver/
    systemctl.calls.clear();
    let (stdout, stderr) = sb
        .run_uninstall_captured(&sb.local_uninstall_args(), &mut systemctl)
        .expect("default uninstall");
    assert!(stdout.contains("Preserving user config directory"));
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");

    for bin in BINARIES {
        assert!(
            !sb.bin_dir.join(bin).exists(),
            "binary {bin} should be removed"
        );
    }
    assert!(!sb.data_home.join("kylver").exists());
    assert!(
        !sb.data_home
            .join("applications/kylver-settings.desktop")
            .exists()
    );
    assert!(
        !sb.config_home
            .join("systemd/user/kylver-session.target")
            .exists()
    );
    assert!(!sb.config_home.join("systemd/user/kylver.service").exists());
    assert!(
        !sb.config_home
            .join("systemd/user/kylver-shell.service")
            .exists()
    );
    assert!(
        !sb.config_home
            .join("systemd/user/xdg-desktop-portal-kylver.service")
            .exists()
    );
    assert!(
        !sb.data_home
            .join("dbus-1/services/org.kylver.Notifications.service")
            .exists()
    );
    assert!(
        !sb.data_home
            .join("dbus-1/services/org.kylver.Compositor.service")
            .exists()
    );
    assert!(
        !sb.data_home
            .join("dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service")
            .exists()
    );
    assert!(
        !sb.data_home
            .join("xdg-desktop-portal/portals/kylver.portal")
            .exists()
    );
    assert!(
        !sb.config_home
            .join("xdg-desktop-portal/kylver-portals.conf")
            .exists()
    );
    assert!(
        user_config_file.is_file(),
        "default uninstall must preserve user config"
    );
    assert_eq!(
        systemctl.calls,
        vec![
            vec![
                "stop".to_owned(),
                "kylver-session.target".to_owned(),
                "kylver-shell.service".to_owned(),
                "xdg-desktop-portal-kylver.service".to_owned(),
                "kylver.service".to_owned(),
            ],
            vec![
                "disable".to_owned(),
                "kylver-shell.service".to_owned(),
                "kylver.service".to_owned(),
            ],
            vec!["daemon-reload".to_owned()],
        ]
    );

    // 2. Re-install then uninstall --purge-config removes ~/.config/kylver/
    sb.run_install_captured(&sb.local_install_args(), &mut systemctl, &mut builder)
        .expect("re-install before purge");
    let mut purge_args = sb.local_uninstall_args();
    purge_args.purge_config = true;
    sb.run_uninstall_captured(&purge_args, &mut systemctl)
        .expect("uninstall --purge-config");
    assert!(
        !sb.config_home.join("kylver").exists(),
        "--purge-config must remove user config directory"
    );
}

#[test]
fn preflight_validation_fails_without_mutating_disk_when_binary_is_missing() {
    let sb = Sandbox::new();
    fs::remove_file(sb.source_bin_dir.join("kylver-portal")).expect("remove kylver-portal dummy");

    let before = snapshot_tree(&sb.root);
    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();

    let err = sb
        .run_install_captured(&sb.local_install_args(), &mut systemctl, &mut builder)
        .expect_err("missing binary should fail preflight");
    assert!(err.to_string().contains("kylver-portal"));
    assert_eq!(
        snapshot_tree(&sb.root),
        before,
        "preflight failure must leave filesystem completely untouched"
    );
    assert!(systemctl.calls.is_empty());
}

#[test]
fn cli_binary_end_to_end_local_install_and_uninstall_with_hermetic_systemctl_stub() {
    let sb = Sandbox::new();
    let fake_path = sb.root.join("fake-path");
    let log_file = sb.root.join("systemctl.log");
    write_executable(
        &fake_path.join("systemctl"),
        &format!(
            "#!/bin/sh\nprintf 'systemctl %s\\n' \"$*\" >> '{}'\nexit 0\n",
            log_file.display()
        ),
    );

    let xtask_bin = env!("CARGO_BIN_EXE_xtask");

    // 1. CLI install --local --skip-build
    let install_out = Command::new(xtask_bin)
        .args([
            "install",
            "--local",
            "--skip-build",
            "--bin-dir",
            sb.bin_dir.to_str().expect("utf8 bin_dir"),
        ])
        .env("PATH", &fake_path)
        .env("HOME", &sb.home)
        .env("XDG_CONFIG_HOME", &sb.config_home)
        .env("XDG_DATA_HOME", &sb.data_home)
        .env("CARGO_TARGET_DIR", &sb.target_dir)
        .output()
        .expect("run xtask install CLI");
    assert!(
        install_out.status.success(),
        "xtask install failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&install_out.stdout),
        String::from_utf8_lossy(&install_out.stderr)
    );
    assert!(sb.bin_dir.join("kylver").is_file());
    assert!(sb.bin_dir.join("kylver-portal").is_file());
    assert!(
        sb.config_home
            .join("systemd/user/kylver-shell.service")
            .is_file()
    );
    assert!(
        sb.config_home
            .join("systemd/user/xdg-desktop-portal-kylver.service")
            .is_file()
    );
    assert!(
        sb.data_home
            .join("xdg-desktop-portal/portals/kylver.portal")
            .is_file()
    );
    assert!(
        sb.config_home
            .join("xdg-desktop-portal/kylver-portals.conf")
            .is_file()
    );
    assert!(sb.data_home.join("kylver/input.toml").is_file());

    // 2. CLI uninstall --local
    let uninstall_out = Command::new(xtask_bin)
        .args([
            "uninstall",
            "--local",
            "--bin-dir",
            sb.bin_dir.to_str().expect("utf8 bin_dir"),
        ])
        .env("PATH", &fake_path)
        .env("HOME", &sb.home)
        .env("XDG_CONFIG_HOME", &sb.config_home)
        .env("XDG_DATA_HOME", &sb.data_home)
        .output()
        .expect("run xtask uninstall CLI");
    assert!(
        uninstall_out.status.success(),
        "xtask uninstall failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&uninstall_out.stdout),
        String::from_utf8_lossy(&uninstall_out.stderr)
    );
    assert!(!sb.bin_dir.join("kylver").exists());
    assert!(!sb.bin_dir.join("kylver-portal").exists());
    assert!(
        !sb.config_home
            .join("systemd/user/kylver-shell.service")
            .exists()
    );
    assert!(
        !sb.config_home
            .join("systemd/user/xdg-desktop-portal-kylver.service")
            .exists()
    );
    assert!(
        !sb.data_home
            .join("xdg-desktop-portal/portals/kylver.portal")
            .exists()
    );
    assert!(
        !sb.config_home
            .join("xdg-desktop-portal/kylver-portals.conf")
            .exists()
    );

    let log = fs::read_to_string(&log_file).expect("read systemctl stub log");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(
        lines,
        vec![
            "systemctl --user daemon-reload",
            "systemctl --user stop kylver-session.target kylver-shell.service xdg-desktop-portal-kylver.service kylver.service",
            "systemctl --user disable kylver-shell.service kylver.service",
            "systemctl --user daemon-reload",
        ]
    );
}

#[test]
fn arch_pkgbuild_and_mise_tasks_match_packaging_contract() {
    let root = repo_root();
    let pkgbuild = fs::read_to_string(root.join("packaging/arch/PKGBUILD")).expect("read PKGBUILD");
    for dep in [
        "vulkan-icd-loader",
        "mesa",
        "libinput",
        "seatd",
        "systemd",
        "xorg-xwayland",
        "pipewire",
        "wireplumber",
        "wl-clipboard",
        "polkit",
        "gnome-keyring",
        "ffmpeg",
        "fcitx5",
    ] {
        assert!(
            pkgbuild.contains(dep),
            "PKGBUILD missing expected dependency/optdepend `{dep}`"
        );
    }
    assert!(pkgbuild.contains("-p xtask"));
    assert!(pkgbuild.contains("release/xtask"));
    assert!(pkgbuild.contains("verify-staging"));
    assert!(pkgbuild.contains("--destdir \"$pkgdir\""));
    assert!(pkgbuild.contains("--prefix /usr"));
    assert!(pkgbuild.contains("--skip-build"));

    let mise = fs::read_to_string(root.join("mise.toml")).expect("read mise.toml");
    assert!(mise.contains("[tasks.install-local]"));
    assert!(mise.contains("[tasks.uninstall-local]"));
    assert!(mise.contains("[tasks.install-destdir]"));
    assert!(mise.contains("[tasks.\"pkg:arch:stage\"]"));
    assert!(mise.contains("[tasks.\"pkg:arch\"]"));
    assert!(mise.contains("[tasks.\"pkg:arch:container\"]"));
    assert!(mise.contains("[tasks.\"pkg:arch:verify\"]"));
}

#[test]
fn destdir_packaging_succeeds_in_clean_chroot_without_home() {
    let sb = Sandbox::new();
    let pkgdir = sb.root.join("chroot-pkgdir");
    let xtask_bin = env!("CARGO_BIN_EXE_xtask");

    // 1. CLI `--destdir --dry-run` with HOME/XDG_* completely unset succeeds and never prints
    //    `(preserving ...)`.
    let dry_out = Command::new(xtask_bin)
        .args([
            "install",
            "--destdir",
            pkgdir.to_str().expect("utf8 pkgdir"),
            "--prefix",
            "/usr",
            "--skip-build",
            "--dry-run",
        ])
        .env_remove("HOME")
        .env_remove("BIN_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env("CARGO_TARGET_DIR", &sb.target_dir)
        .output()
        .expect("run xtask destdir dry-run without HOME");
    assert!(
        dry_out.status.success(),
        "destdir --dry-run without HOME failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&dry_out.stdout),
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_stdout = String::from_utf8_lossy(&dry_out.stdout);
    assert!(
        !dry_stdout.contains("(preserving "),
        "--destdir dry-run must not mention user config preservation:\n{dry_stdout}"
    );
    assert!(!pkgdir.exists());

    // 2. CLI `--destdir` real install with HOME/XDG_* completely unset succeeds.
    let inst_out = Command::new(xtask_bin)
        .args([
            "install",
            "--destdir",
            pkgdir.to_str().expect("utf8 pkgdir"),
            "--prefix",
            "/usr",
            "--skip-build",
        ])
        .env_remove("HOME")
        .env_remove("BIN_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env("CARGO_TARGET_DIR", &sb.target_dir)
        .output()
        .expect("run xtask destdir install without HOME");
    assert!(
        inst_out.status.success(),
        "destdir install without HOME failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&inst_out.stdout),
        String::from_utf8_lossy(&inst_out.stderr)
    );
    assert!(pkgdir.join("usr/bin/kylver").is_file());
    assert!(pkgdir.join("usr/bin/kylver-portal").is_file());
    assert!(
        pkgdir
            .join("usr/share/wayland-sessions/kylver.desktop")
            .is_file()
    );
    assert!(pkgdir.join("usr/lib/systemd/user/kylver.service").is_file());
    assert!(
        pkgdir
            .join("usr/lib/systemd/user/xdg-desktop-portal-kylver.service")
            .is_file()
    );
    assert!(
        pkgdir
            .join("usr/share/xdg-desktop-portal/portals/kylver.portal")
            .is_file()
    );
    assert!(
        pkgdir
            .join("usr/share/xdg-desktop-portal/kylver-portals.conf")
            .is_file()
    );
    assert!(pkgdir.join("usr/share/kylver/input.toml").is_file());
    assert!(pkgdir.join("etc/pam.d/kylver-lock").is_file());

    // 3. `--local` without HOME (and without XDG_*/BIN_DIR overrides) still fails with a clear error.
    let local_out = Command::new(xtask_bin)
        .args(["install", "--local", "--skip-build", "--dry-run"])
        .env_remove("HOME")
        .env_remove("BIN_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env("CARGO_TARGET_DIR", &sb.target_dir)
        .output()
        .expect("run xtask local install without HOME");
    assert!(
        !local_out.status.success(),
        "--local without HOME should fail"
    );
    assert!(
        String::from_utf8_lossy(&local_out.stderr).contains("HOME"),
        "expected HOME error message, got: {}",
        String::from_utf8_lossy(&local_out.stderr)
    );
}
