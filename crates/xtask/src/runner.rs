// SPDX-License-Identifier: MIT

use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutcome {
    #[must_use]
    pub fn ok() -> Self {
        Self {
            success: true,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    #[must_use]
    pub fn failed(stderr: impl Into<String>) -> Self {
        Self {
            success: false,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }
}

pub trait SystemctlRunner {
    fn run_user(&mut self, args: &[&str]) -> Result<CommandOutcome>;
}

#[derive(Debug, Default)]
pub struct ProcessSystemctlRunner;

impl SystemctlRunner for ProcessSystemctlRunner {
    fn run_user(&mut self, args: &[&str]) -> Result<CommandOutcome> {
        let output = match Command::new("systemctl").arg("--user").args(args).output() {
            Ok(output) => output,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(CommandOutcome::failed(
                    "`systemctl` executable not found on PATH",
                ));
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("spawn `systemctl --user {}`", args.join(" ")));
            }
        };

        Ok(CommandOutcome {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

use crate::components::BuildProfile;

pub trait BuildRunner {
    fn build(&mut self, repo_root: &Path, profile: BuildProfile, packages: &[&str]) -> Result<()>;
}

#[derive(Debug, Default)]
pub struct CargoBuildRunner;

impl BuildRunner for CargoBuildRunner {
    fn build(&mut self, repo_root: &Path, profile: BuildProfile, packages: &[&str]) -> Result<()> {
        let mut cmd = Command::new("cargo");
        cmd.current_dir(repo_root)
            .arg("build")
            .args(profile.cargo_args());
        for pkg in packages {
            cmd.arg("-p").arg(pkg);
        }
        let label = profile.cargo_command_label();
        let status = cmd
            .status()
            .with_context(|| format!("spawn `{label}` in {}", repo_root.display()))?;
        if !status.success() {
            bail!(
                "`{label}` exited with status {}",
                status
                    .code()
                    .map_or_else(|| "signal".to_owned(), |code| code.to_string())
            );
        }
        Ok(())
    }
}

pub trait ControlRunner {
    fn run_kylverctl(&mut self, args: &[&str]) -> Result<CommandOutcome>;
}

#[derive(Debug, Default)]
pub struct ProcessControlRunner;

impl ControlRunner for ProcessControlRunner {
    fn run_kylverctl(&mut self, args: &[&str]) -> Result<CommandOutcome> {
        let output = match Command::new("kylverctl").args(args).output() {
            Ok(output) => output,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(CommandOutcome::failed(
                    "`kylverctl` executable not found on PATH",
                ));
            }
            Err(err) => {
                return Err(err).with_context(|| format!("spawn `kylverctl {}`", args.join(" ")));
            }
        };

        Ok(CommandOutcome {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}
