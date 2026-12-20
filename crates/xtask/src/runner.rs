// SPDX-License-Identifier: MIT

//! Injectable external command runners (`systemctl --user` and `cargo build`) for hermetic
//! testing without touching a live systemd session or recompiling binaries during tests.

use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

/// Outcome returned by a [`SystemctlRunner`] invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    /// Whether the command exited with status 0.
    pub success: bool,
    /// Captured standard output (trimmed or raw).
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
}

impl CommandOutcome {
    /// Creates a successful empty [`CommandOutcome`].
    #[must_use]
    pub fn ok() -> Self {
        Self {
            success: true,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    /// Creates a failed [`CommandOutcome`] with an explanatory stderr message.
    #[must_use]
    pub fn failed(stderr: impl Into<String>) -> Self {
        Self {
            success: false,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }
}

/// Abstraction for executing `systemctl --user <args...>`, injectable in tests.
pub trait SystemctlRunner {
    /// Invokes `systemctl --user <args...>`.
    fn run_user(&mut self, args: &[&str]) -> Result<CommandOutcome>;
}

/// Production [`SystemctlRunner`] that spawns the `systemctl` executable found on `PATH`.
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

/// Abstraction for building the workspace release binaries, injectable in tests.
pub trait BuildRunner {
    /// Builds the specified binary packages in release mode inside `repo_root`.
    fn build_release(&mut self, repo_root: &Path, packages: &[&str]) -> Result<()>;
}

/// Production [`BuildRunner`] that executes `cargo build --release`.
#[derive(Debug, Default)]
pub struct CargoBuildRunner;

impl BuildRunner for CargoBuildRunner {
    fn build_release(&mut self, repo_root: &Path, packages: &[&str]) -> Result<()> {
        let mut cmd = Command::new("cargo");
        cmd.current_dir(repo_root).arg("build").arg("--release");
        for pkg in packages {
            cmd.arg("-p").arg(pkg);
        }
        let status = cmd
            .status()
            .with_context(|| format!("spawn `cargo build --release` in {}", repo_root.display()))?;
        if !status.success() {
            bail!(
                "`cargo build --release` exited with status {}",
                status
                    .code()
                    .map_or_else(|| "signal".to_owned(), |code| code.to_string())
            );
        }
        Ok(())
    }
}
