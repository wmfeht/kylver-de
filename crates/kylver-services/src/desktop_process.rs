// SPDX-License-Identifier: MIT

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use tokio::process::Command;
use tokio::sync::watch;

use crate::io_host::{
    BoundedExitReason, BoundedProcessResult, BoundedProcessSpec, run_bounded_process,
};

pub const BWRAP_PATH: &str = "/usr/bin/bwrap";
pub const DESKTOP_PROCESS_MAX_OUTPUT_BYTES: usize = 32_768;
pub const DESKTOP_PROCESS_MAX_TIMEOUT_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopProcessProfile {
    pub program: &'static str,
    pub args: &'static [&'static str],
    pub needs_proc: bool,
    pub max_output_bytes: usize,
    pub max_timeout_ms: u64,
}

pub const BUILTIN_DESKTOP_PROCESS_PROFILES: &[DesktopProcessProfile] = &[DesktopProcessProfile {
    program: "/usr/bin/uptime",
    args: &["--pretty"],
    needs_proc: true,
    max_output_bytes: 4_096,
    max_timeout_ms: DESKTOP_PROCESS_MAX_TIMEOUT_MS,
}];

#[must_use]
pub fn lookup_desktop_process_profile(
    program: &str,
    args: &[String],
) -> Option<&'static DesktopProcessProfile> {
    BUILTIN_DESKTOP_PROCESS_PROFILES.iter().find(|profile| {
        profile.program == program
            && profile.args.len() == args.len()
            && profile
                .args
                .iter()
                .zip(args.iter())
                .all(|(expected, actual)| *expected == actual.as_str())
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopProcessRequest {
    pub program: String,
    pub args: Vec<String>,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopProcessOutcome {
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub error: Option<String>,
    pub elapsed_ms: u64,
    pub output_bytes: usize,
}

impl DesktopProcessOutcome {
    #[must_use]
    pub fn failure(error: impl Into<String>, elapsed_ms: u64) -> Self {
        Self {
            ok: false,
            exit_code: None,
            stdout: None,
            stderr: None,
            error: Some(error.into()),
            elapsed_ms,
            output_bytes: 0,
        }
    }
}

pub type DesktopProcessFuture<'a> =
    Pin<Box<dyn Future<Output = DesktopProcessOutcome> + Send + 'a>>;

pub trait DesktopProcessRunner: Send + Sync {
    fn run(
        &self,
        request: DesktopProcessRequest,
        cancel: watch::Receiver<bool>,
    ) -> DesktopProcessFuture<'_>;
}

#[derive(Clone, Debug)]
pub struct BwrapDesktopProcessRunner {
    bwrap_path: PathBuf,
    usr_root: PathBuf,
}

impl Default for BwrapDesktopProcessRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl BwrapDesktopProcessRunner {
    #[must_use]
    pub fn new() -> Self {
        Self {
            bwrap_path: PathBuf::from(BWRAP_PATH),
            usr_root: PathBuf::from("/usr"),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_paths(bwrap_path: PathBuf, usr_root: PathBuf) -> Self {
        Self {
            bwrap_path,
            usr_root,
        }
    }

    fn prepare_command(
        &self,
        request: &DesktopProcessRequest,
    ) -> Result<(Command, Duration, usize), &'static str> {
        if request.timeout_ms == 0 || request.max_output_bytes == 0 {
            return Err("invalid_bounds");
        }
        let profile = lookup_desktop_process_profile(&request.program, &request.args)
            .ok_or("profile_missing")?;
        if !verify_canonical_executable(&self.bwrap_path) {
            return Err("sandbox_unavailable");
        }
        if !verify_canonical_executable(Path::new(profile.program)) {
            return Err("executable_unverified");
        }
        let timeout_ms = request
            .timeout_ms
            .min(profile.max_timeout_ms)
            .min(DESKTOP_PROCESS_MAX_TIMEOUT_MS);
        let max_output_bytes = request
            .max_output_bytes
            .min(profile.max_output_bytes)
            .min(DESKTOP_PROCESS_MAX_OUTPUT_BYTES);
        let command = build_bwrap_command(&self.bwrap_path, profile, &self.usr_root);
        Ok((command, Duration::from_millis(timeout_ms), max_output_bytes))
    }
}

impl DesktopProcessRunner for BwrapDesktopProcessRunner {
    fn run(
        &self,
        request: DesktopProcessRequest,
        cancel: watch::Receiver<bool>,
    ) -> DesktopProcessFuture<'_> {
        let prepared = self.prepare_command(&request);
        Box::pin(async move {
            let (command, timeout, max_output_bytes) = match prepared {
                Ok(parts) => parts,
                Err(code) => return DesktopProcessOutcome::failure(code, 0),
            };
            let res = run_bounded_process(BoundedProcessSpec {
                command,
                timeout,
                max_output_bytes,
                cancel,
            })
            .await;
            match res {
                Ok(done) => map_bounded_result(done),
                Err(_) => DesktopProcessOutcome::failure("spawn_failed", 0),
            }
        })
    }
}

#[must_use]
pub fn build_bwrap_args(profile: &DesktopProcessProfile, usr_root: &Path) -> Vec<String> {
    let usr_bind = usr_root.to_string_lossy().into_owned();
    let mut args = vec![
        "--unshare-all".to_owned(),
        "--die-with-parent".to_owned(),
        "--new-session".to_owned(),
        "--clearenv".to_owned(),
        "--ro-bind".to_owned(),
        usr_bind,
        "/usr".to_owned(),
    ];

    if usr_root.join("lib").exists() {
        args.extend(["--symlink", "usr/lib", "/lib"].map(str::to_owned));
    }
    if usr_root.join("lib64").exists() {
        args.extend(["--symlink", "usr/lib64", "/lib64"].map(str::to_owned));
    } else if usr_root.join("lib").exists() {
        args.extend(["--symlink", "usr/lib", "/lib64"].map(str::to_owned));
    }
    if usr_root.join("bin").exists() {
        args.extend(["--symlink", "usr/bin", "/bin"].map(str::to_owned));
    }

    args.extend(["--tmpfs", "/tmp", "--dev", "/dev"].map(str::to_owned));
    if profile.needs_proc {
        args.extend(["--proc", "/proc"].map(str::to_owned));
    }
    args.extend(["--setenv", "LC_ALL", "C", "--", profile.program].map(str::to_owned));
    args.extend(profile.args.iter().copied().map(str::to_owned));
    args
}

fn build_bwrap_command(
    bwrap_path: &Path,
    profile: &DesktopProcessProfile,
    usr_root: &Path,
) -> Command {
    let mut cmd = Command::new(bwrap_path);
    cmd.args(build_bwrap_args(profile, usr_root))
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    crate::parent_death::configure_parent_death_signal(cmd.as_std_mut());
    crate::parent_death::configure_cloexec_above_stdio(cmd.as_std_mut());
    cmd
}

fn verify_regular_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_normalized_absolute_path(program: &str) -> bool {
    let path = Path::new(program);
    if !path.is_absolute() || program.contains("//") {
        return false;
    }
    !program.split('/').any(|seg| matches!(seg, "." | ".."))
}

fn verify_canonical_executable(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    if !is_normalized_absolute_path(raw) {
        return false;
    }
    if !verify_regular_executable(path) {
        return false;
    }
    std::fs::canonicalize(path).is_ok_and(|canonical| canonical == path)
}

fn map_bounded_result(res: BoundedProcessResult) -> DesktopProcessOutcome {
    let output_bytes = res.stdout.len().saturating_add(res.stderr.len());
    match res.reason {
        BoundedExitReason::TimedOut => DesktopProcessOutcome::failure("timeout", res.elapsed_ms),
        BoundedExitReason::DrainTimedOut => {
            DesktopProcessOutcome::failure("pipe_drain_timeout", res.elapsed_ms)
        }
        BoundedExitReason::Overflowed => {
            DesktopProcessOutcome::failure("output_limit_exceeded", res.elapsed_ms)
        }
        BoundedExitReason::Cancelled => DesktopProcessOutcome::failure("cancelled", res.elapsed_ms),
        BoundedExitReason::Exited => {
            let Ok(stdout) = String::from_utf8(res.stdout) else {
                return DesktopProcessOutcome::failure("invalid_utf8", res.elapsed_ms);
            };
            let Ok(stderr) = String::from_utf8(res.stderr) else {
                return DesktopProcessOutcome::failure("invalid_utf8", res.elapsed_ms);
            };
            let ok = res.exit_code == Some(0);
            DesktopProcessOutcome {
                ok,
                exit_code: res.exit_code,
                stdout: (!stdout.is_empty()).then_some(stdout),
                stderr: (!stderr.is_empty()).then_some(stderr),
                error: (!ok).then(|| "nonzero_exit".to_owned()),
                elapsed_ms: res.elapsed_ms,
                output_bytes,
            }
        }
    }
}

type FakeHandler = Box<dyn Fn(&DesktopProcessRequest, bool) -> DesktopProcessOutcome + Send + Sync>;

pub struct FakeDesktopProcessRunner {
    recorded: Mutex<Vec<DesktopProcessRequest>>,
    handler: FakeHandler,
}

impl FakeDesktopProcessRunner {
    #[must_use]
    pub fn new<F>(handler: F) -> Self
    where
        F: Fn(&DesktopProcessRequest, bool) -> DesktopProcessOutcome + Send + Sync + 'static,
    {
        Self {
            recorded: Mutex::new(Vec::new()),
            handler: Box::new(handler),
        }
    }

    #[must_use]
    pub fn recorded_requests(&self) -> Vec<DesktopProcessRequest> {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl DesktopProcessRunner for FakeDesktopProcessRunner {
    fn run(
        &self,
        request: DesktopProcessRequest,
        cancel: watch::Receiver<bool>,
    ) -> DesktopProcessFuture<'_> {
        let cancelled = *cancel.borrow();
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request.clone());
        let outcome = if lookup_desktop_process_profile(&request.program, &request.args).is_none() {
            DesktopProcessOutcome::failure("profile_missing", 0)
        } else {
            (self.handler)(&request, cancelled)
        };
        Box::pin(async move { outcome })
    }
}

#[cfg(test)]
mod tests;
