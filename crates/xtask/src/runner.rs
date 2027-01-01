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

pub(crate) const RECORDER_REQUIRE_LIBAV_ENV: &str = "KYLVER_RECORDER_REQUIRE_LIBAV";

pub(crate) fn resolve_recorder_require_libav(
    packages: &[&str],
    explicit_env: Option<&str>,
) -> Result<Option<&'static str>> {
    if !packages.contains(&"kylver-recorder") {
        return Ok(None);
    }
    match explicit_env.map(str::trim).filter(|val| !val.is_empty()) {
        None | Some("1") => Ok(Some("1")),
        Some("0") => Ok(Some("0")),
        Some(other) => bail!(
            "invalid `{RECORDER_REQUIRE_LIBAV_ENV}={other}` (expected `1` to require libav or `0` to explicitly allow the mock recorder backend)"
        ),
    }
}

pub(crate) fn configure_cargo_build_command(
    repo_root: &Path,
    profile: BuildProfile,
    packages: &[&str],
    explicit_require_libav: Option<&str>,
) -> Result<(Command, Option<&'static str>)> {
    let require_libav = resolve_recorder_require_libav(packages, explicit_require_libav)?;
    let mut cmd = Command::new("cargo");
    cmd.current_dir(repo_root)
        .arg("build")
        .args(profile.cargo_args());
    for pkg in packages {
        cmd.arg("-p").arg(pkg);
    }
    if let Some(value) = require_libav {
        cmd.env(RECORDER_REQUIRE_LIBAV_ENV, value);
    }
    Ok((cmd, require_libav))
}

pub trait BuildRunner {
    fn build(&mut self, repo_root: &Path, profile: BuildProfile, packages: &[&str]) -> Result<()>;
}

#[derive(Debug, Default)]
pub struct CargoBuildRunner;

impl BuildRunner for CargoBuildRunner {
    fn build(&mut self, repo_root: &Path, profile: BuildProfile, packages: &[&str]) -> Result<()> {
        let explicit_require_libav = std::env::var(RECORDER_REQUIRE_LIBAV_ENV).ok();
        let (mut cmd, require_libav) = configure_cargo_build_command(
            repo_root,
            profile,
            packages,
            explicit_require_libav.as_deref(),
        )?;
        let label = profile.cargo_command_label();
        let status = cmd
            .status()
            .with_context(|| format!("spawn `{label}` in {}", repo_root.display()))?;
        if !status.success() {
            let code = status
                .code()
                .map_or_else(|| "signal".to_owned(), |code| code.to_string());
            if require_libav == Some("1") {
                bail!(
                    "`{label}` exited with status {code} ({RECORDER_REQUIRE_LIBAV_ENV}=1 is enabled for kylver-recorder; if the error mentions libav/ffmpeg, install libav development packages or pass {RECORDER_REQUIRE_LIBAV_ENV}=0 to explicitly allow the mock backend)"
                );
            }
            bail!("`{label}` exited with status {code}");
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

#[cfg(test)]
mod tests {
    use super::*;

    fn env_value(cmd: &Command, key: &str) -> Option<Option<String>> {
        cmd.get_envs()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.map(|val| val.to_string_lossy().into_owned()))
    }

    #[test]
    fn resolve_recorder_require_libav_enforces_by_default_and_allows_explicit_zero() {
        assert_eq!(
            resolve_recorder_require_libav(&["kylver-shell"], None).expect("non-recorder"),
            None
        );
        assert_eq!(
            resolve_recorder_require_libav(&["kylver-recorder"], None).expect("default"),
            Some("1")
        );
        assert_eq!(
            resolve_recorder_require_libav(&["kylver-shell", "kylver-recorder"], Some("  "))
                .expect("blank"),
            Some("1")
        );
        assert_eq!(
            resolve_recorder_require_libav(&["kylver-recorder"], Some("1")).expect("explicit 1"),
            Some("1")
        );
        assert_eq!(
            resolve_recorder_require_libav(&["kylver-recorder"], Some("0")).expect("opt-out 0"),
            Some("0")
        );
        let err = resolve_recorder_require_libav(&["kylver-recorder"], Some("yes"))
            .expect_err("invalid value");
        assert!(err.to_string().contains(RECORDER_REQUIRE_LIBAV_ENV));
    }

    #[test]
    fn configure_cargo_build_command_sets_require_libav_only_for_recorder() {
        let (rec_cmd, rec_val) = configure_cargo_build_command(
            Path::new("."),
            BuildProfile::ReleaseFast,
            &["kylver-recorder"],
            None,
        )
        .expect("recorder cmd");
        assert_eq!(rec_val, Some("1"));
        assert_eq!(
            env_value(&rec_cmd, RECORDER_REQUIRE_LIBAV_ENV),
            Some(Some("1".to_owned()))
        );

        let (opt_out_cmd, opt_out_val) = configure_cargo_build_command(
            Path::new("."),
            BuildProfile::Debug,
            &["kylver-recorder"],
            Some("0"),
        )
        .expect("opt-out cmd");
        assert_eq!(opt_out_val, Some("0"));
        assert_eq!(
            env_value(&opt_out_cmd, RECORDER_REQUIRE_LIBAV_ENV),
            Some(Some("0".to_owned()))
        );

        let (shell_cmd, shell_val) = configure_cargo_build_command(
            Path::new("."),
            BuildProfile::Debug,
            &["kylver-shell"],
            Some("invalid"),
        )
        .expect("shell cmd");
        assert_eq!(shell_val, None);
        assert_eq!(env_value(&shell_cmd, RECORDER_REQUIRE_LIBAV_ENV), None);
    }
}
