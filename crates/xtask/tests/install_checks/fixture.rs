// SPDX-License-Identifier: MIT

use super::{MODE_EXECUTABLE, repo_root};
use anyhow::Result;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use xtask::runner::{BuildRunner, CommandOutcome, ControlRunner, SystemctlRunner};
use xtask::{
    BINARIES, BuildProfile, EnvPaths, InstallArgs, TaskContext, UninstallArgs, run_install,
    run_uninstall,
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
    pub(crate) fail_on_subcommand: Option<String>,
    pub(crate) responses: Vec<(Vec<String>, CommandOutcome)>,
}

impl SystemctlRunner for RecordingSystemctl {
    fn run_user(&mut self, args: &[&str]) -> Result<CommandOutcome> {
        let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        self.calls.push(owned.clone());
        if let Some((_, outcome)) = self.responses.iter().find(|(pat, _)| pat == &owned) {
            return Ok(outcome.clone());
        }
        let should_fail = self
            .fail_on_subcommand
            .as_deref()
            .is_some_and(|sub| args.first().copied() == Some(sub));
        if should_fail {
            Ok(CommandOutcome::failed("simulated systemctl failure"))
        } else {
            Ok(CommandOutcome::ok())
        }
    }
}

#[derive(Default)]
pub(crate) struct RecordingBuilder {
    pub(crate) calls: Vec<(BuildProfile, Vec<String>)>,
}

impl BuildRunner for RecordingBuilder {
    fn build(&mut self, _repo_root: &Path, profile: BuildProfile, packages: &[&str]) -> Result<()> {
        self.calls.push((
            profile,
            packages.iter().map(|pkg| (*pkg).to_owned()).collect(),
        ));
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct RecordingControl {
    pub(crate) calls: Vec<Vec<String>>,
}

impl ControlRunner for RecordingControl {
    fn run_kylverctl(&mut self, args: &[&str]) -> Result<CommandOutcome> {
        self.calls
            .push(args.iter().map(|arg| (*arg).to_owned()).collect());
        Ok(CommandOutcome::ok())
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
    pub(crate) no_shell: Option<String>,
    pub(crate) xdg_current_desktop: Option<String>,
    pub(crate) xdg_session_desktop: Option<String>,
    pub(crate) kylver_socket: Option<PathBuf>,
    pub(crate) system_prefix: PathBuf,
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
        let source_bin_dir = target_dir.join("release-fast");

        for dir in [&home, &bin_dir, &config_home, &data_home, &source_bin_dir] {
            fs::create_dir_all(dir).expect("create sandbox directory");
        }

        let system_prefix = root.join("system-usr");
        let sb = Self {
            _temp: temp,
            root,
            home,
            bin_dir,
            config_home,
            data_home,
            target_dir,
            source_bin_dir,
            no_shell: None,
            xdg_current_desktop: None,
            xdg_session_desktop: None,
            kylver_socket: None,
            system_prefix,
        };
        sb.seed_dummy_binaries("v1");
        let release_bin_dir = sb.target_dir.join("release");
        fs::create_dir_all(&release_bin_dir).expect("create release bin dir");
        for bin in BINARIES {
            write_executable(
                &release_bin_dir.join(bin),
                &format!("#!/usr/bin/env bash\necho '{bin} v1'\n"),
            );
        }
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
            no_shell: self.no_shell.clone(),
            xdg_current_desktop: self.xdg_current_desktop.clone(),
            xdg_session_desktop: self.xdg_session_desktop.clone(),
            kylver_socket: self.kylver_socket.clone(),
            system_prefix: Some(self.system_prefix.clone()),
        }
    }

    pub(crate) fn local_install_args(&self) -> InstallArgs {
        InstallArgs {
            local: true,
            skip_build: true,
            source_bin_dir: Some(self.source_bin_dir.clone()),
            repo_root: Some(repo_root()),
            ..InstallArgs::default()
        }
    }

    pub(crate) fn local_uninstall_args(&self) -> UninstallArgs {
        UninstallArgs {
            local: true,
            ..UninstallArgs::default()
        }
    }

    pub(crate) fn run_install_captured(
        &self,
        args: &InstallArgs,
        systemctl: &mut RecordingSystemctl,
        builder: &mut RecordingBuilder,
    ) -> Result<(String, String)> {
        let mut control = RecordingControl::default();
        self.run_install_with_runners(
            args,
            TestRunners {
                systemctl,
                builder,
                control: &mut control,
            },
        )
    }

    pub(crate) fn run_install_with_runners(
        &self,
        args: &InstallArgs,
        runners: TestRunners<'_>,
    ) -> Result<(String, String)> {
        self.capture(runners, |ctx| run_install(args, ctx))
    }

    fn capture(
        &self,
        runners: TestRunners<'_>,
        run: impl FnOnce(&mut TaskContext<'_>) -> Result<()>,
    ) -> Result<(String, String)> {
        let env_paths = self.env_paths();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut ctx = TaskContext {
            env_paths: &env_paths,
            systemctl: runners.systemctl,
            builder: runners.builder,
            control: runners.control,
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
        let mut control = RecordingControl::default();
        self.run_uninstall_with_control(args, systemctl, &mut control)
    }

    pub(crate) fn run_uninstall_with_control(
        &self,
        args: &UninstallArgs,
        systemctl: &mut RecordingSystemctl,
        control: &mut RecordingControl,
    ) -> Result<(String, String)> {
        let mut builder = RecordingBuilder::default();
        self.capture(
            TestRunners {
                systemctl,
                builder: &mut builder,
                control,
            },
            |ctx| run_uninstall(args, ctx),
        )
    }
}

pub(crate) struct TestRunners<'a> {
    pub(crate) systemctl: &'a mut RecordingSystemctl,
    pub(crate) builder: &'a mut RecordingBuilder,
    pub(crate) control: &'a mut RecordingControl,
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
