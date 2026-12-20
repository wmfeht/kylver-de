// SPDX-License-Identifier: MIT

use super::{MODE_EXECUTABLE, repo_root};
use anyhow::Result;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use xtask::runner::{BuildRunner, CommandOutcome, SystemctlRunner};
use xtask::{
    BINARIES, EnvPaths, InstallArgs, TaskContext, UninstallArgs, run_install, run_uninstall,
};

pub(crate) fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directory");
    }
    fs::write(path, content).expect("write file");
}

pub(crate) fn write_executable(path: &Path, content: &str) {
    write_file(path, content);
    fs::set_permissions(path, fs::Permissions::from_mode(MODE_EXECUTABLE))
        .expect("set executable mode");
}

#[derive(Default)]
pub(crate) struct RecordingSystemctl {
    pub(crate) calls: Vec<Vec<String>>,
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
pub(crate) struct RecordingBuilder {
    pub(crate) calls: Vec<Vec<String>>,
}

impl BuildRunner for RecordingBuilder {
    fn build_release(&mut self, _repo_root: &Path, packages: &[&str]) -> Result<()> {
        self.calls
            .push(packages.iter().map(|pkg| (*pkg).to_owned()).collect());
        Ok(())
    }
}

pub(crate) struct Sandbox {
    _temp: TempDir,
    pub(crate) root: PathBuf,
    pub(crate) home: PathBuf,
    pub(crate) bin_dir: PathBuf,
    pub(crate) config_home: PathBuf,
    pub(crate) data_home: PathBuf,
    pub(crate) target_dir: PathBuf,
    pub(crate) source_bin_dir: PathBuf,
}

impl Sandbox {
    pub(crate) fn new() -> Self {
        Self::with_dir_names("local-bin", "data")
    }

    pub(crate) fn with_dir_names(bin_dir_name: &str, data_dir_name: &str) -> Self {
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

    pub(crate) fn local_install_args(&self) -> InstallArgs {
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

    pub(crate) fn local_uninstall_args(&self) -> UninstallArgs {
        UninstallArgs {
            local: true,
            dry_run: false,
            purge_config: false,
            bin_dir: None,
        }
    }

    pub(crate) fn run_install_captured(
        &self,
        args: &InstallArgs,
        systemctl: &mut RecordingSystemctl,
        builder: &mut RecordingBuilder,
    ) -> Result<(String, String)> {
        self.capture(systemctl, builder, |ctx| run_install(args, ctx))
    }

    fn capture(
        &self,
        systemctl: &mut RecordingSystemctl,
        builder: &mut RecordingBuilder,
        run: impl FnOnce(&mut TaskContext<'_>) -> Result<()>,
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
        run(&mut ctx)?;
        Ok((
            String::from_utf8(stdout).expect("utf8 stdout"),
            String::from_utf8(stderr).expect("utf8 stderr"),
        ))
    }

    pub(crate) fn run_uninstall_captured(
        &self,
        args: &UninstallArgs,
        systemctl: &mut RecordingSystemctl,
    ) -> Result<(String, String)> {
        let mut builder = RecordingBuilder::default();
        self.capture(systemctl, &mut builder, |ctx| run_uninstall(args, ctx))
    }
}

pub(crate) fn seed_unmanaged(sb: &Sandbox, unit_dir: &Path) -> impl Fn() + use<> {
    let custom_compositor_unit = unit_dir.join("kylver.service");
    let custom_compositor_content = "[Unit]\nDescription=User custom compositor unit\n";
    write_file(&custom_compositor_unit, custom_compositor_content);

    let symlink_target = sb.root.join("external-target.target");
    write_file(
        &symlink_target,
        "# managed-by: kylver\n[Unit]\nDescription=Through symlink\n",
    );
    let symlinked_target_unit = unit_dir.join("kylver-session.target");
    fs::create_dir_all(unit_dir).expect("create unit dir");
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

    move || {
        // Unmanaged regular files and symlink untouched byte-for-byte
        assert_eq!(
            fs::read_to_string(&custom_compositor_unit).expect("read custom unit"),
            custom_compositor_content
        );
        assert_symlink(&symlinked_target_unit);
        assert_eq!(
            fs::read_to_string(&custom_dbus).expect("read custom dbus"),
            custom_dbus_content
        );
        assert_eq!(
            fs::read_to_string(&custom_portal_conf).expect("read custom portal conf"),
            custom_portal_conf_content
        );
    }
}

fn assert_symlink(symlinked_target_unit: &Path) {
    assert!(
        fs::symlink_metadata(symlinked_target_unit)
            .expect("symlink metadata")
            .file_type()
            .is_symlink()
    );
}
