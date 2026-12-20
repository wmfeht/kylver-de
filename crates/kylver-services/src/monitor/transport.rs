// SPDX-License-Identifier: MIT

use super::*;

/// Boxed asynchronous future returned by [`DdcTransport`] operations.
pub type DdcFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors returned by [`DdcTransport`] implementations.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum DdcError {
    /// `ddcutil` is not installed or unavailable in this environment.
    #[error("ddcutil unavailable: {0}")]
    ToolUnavailable(String),
    /// Current user lacks read/write permissions on `/dev/i2c-*` (e.g. not in `i2c` group).
    #[error("i2c permission denied: {0}")]
    PermissionDenied(String),
    /// Subprocess exceeded its bounded timeout.
    #[error("ddcutil timed out after {timeout_ms}ms on i2c bus {bus}")]
    Timeout {
        /// I2C bus index (`0` for `detect`).
        bus: u32,
        /// Configured timeout in milliseconds.
        timeout_ms: u64,
    },
    /// `ddcutil` exited with an error or returned unparseable output.
    #[error("ddcutil command failed: {0}")]
    CommandFailed(String),
}

impl DdcError {
    /// Returns `true` when this error indicates persistent host unavailability (missing `ddcutil`
    /// binary or missing `/dev/i2c-*` group permissions) rather than a transient bus error.
    #[must_use]
    pub const fn is_unavailable(&self) -> bool {
        matches!(self, Self::ToolUnavailable(_) | Self::PermissionDenied(_))
    }
}

/// Asynchronous DDC/CI brightness transport abstraction.
pub trait DdcTransport: Send + Sync {
    /// Reads current brightness percentage (`0..=100`, VCP `0x10`) from I2C `bus`.
    fn get_brightness(&self, bus: u32) -> DdcFuture<'_, Result<u32, DdcError>>;

    /// Sets brightness percentage (`1..=100`, VCP `0x10`) on I2C `bus`.
    fn set_brightness(&self, bus: u32, percent: u32) -> DdcFuture<'_, Result<(), DdcError>>;

    /// Discovers DDC/CI-capable displays via `ddcutil detect --terse`.
    fn detect_displays(&self) -> DdcFuture<'_, Result<Vec<DdcDetectedDisplay>, DdcError>>;
}

/// Production [`DdcTransport`] backed by asynchronous `ddcutil` invocations with bounded timeouts
/// and single-shot actionable diagnostics on missing binary or `i2c` group permissions.
#[derive(Debug)]
pub struct DdcutilTransport {
    program: OsString,
    timeout: Duration,
    warned_unavailable: AtomicBool,
}

impl Default for DdcutilTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl DdcutilTransport {
    /// Creates a [`DdcutilTransport`] invoking `ddcutil` from `PATH` with
    /// [`DEFAULT_DDCUTIL_TIMEOUT`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            program: OsString::from(DDCUTIL_PROGRAM),
            timeout: DEFAULT_DDCUTIL_TIMEOUT,
            warned_unavailable: AtomicBool::new(false),
        }
    }

    /// Creates a [`DdcutilTransport`] with an explicit executable path and bounded timeout.
    #[must_use]
    pub fn with_program(program: impl Into<OsString>, timeout: Duration) -> Self {
        Self {
            program: program.into(),
            timeout,
            warned_unavailable: AtomicBool::new(false),
        }
    }

    fn warn_once(&self, hint: &str) {
        if !self.warned_unavailable.swap(true, Ordering::AcqRel) {
            tracing::warn!(hint, "DDC/CI external monitor brightness unavailable");
        }
    }

    fn spawn_command(&self, args: &[String]) -> Result<tokio::process::Child, DdcError> {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.warn_once(
                    "install `ddcutil` and join the `i2c` group (`sudo usermod -aG i2c $USER`) to enable external monitor brightness control",
                );
                return Err(DdcError::ToolUnavailable(err.to_string()));
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                self.warn_once(
                    "insufficient permissions to execute `ddcutil` or access `/dev/i2c-*`; add your user to the `i2c` group (`sudo usermod -aG i2c $USER`)",
                );
                return Err(DdcError::PermissionDenied(err.to_string()));
            }
            Err(err) => {
                return Err(DdcError::CommandFailed(format!(
                    "failed to spawn ddcutil: {err}"
                )));
            }
        };
        Ok(child)
    }
    async fn run_command(&self, bus: u32, args: &[String]) -> Result<String, DdcError> {
        let mut child = self.spawn_command(args)?;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let mut stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf).await;
            }
            buf
        });
        let mut stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf).await;
            }
            buf
        });

        let wait_and_drain = async {
            let status = child.wait().await?;
            let stdout_bytes = (&mut stdout_task).await.unwrap_or_default();
            let stderr_bytes = (&mut stderr_task).await.unwrap_or_default();
            Ok::<_, std::io::Error>((status, stdout_bytes, stderr_bytes))
        };

        let (status, stdout_bytes, stderr_bytes) =
            match tokio::time::timeout(self.timeout, wait_and_drain).await {
                Ok(Ok(res)) => res,
                Ok(Err(err)) => {
                    let _ = child.kill().await;
                    stdout_task.abort();
                    stderr_task.abort();
                    return Err(DdcError::CommandFailed(format!(
                        "failed waiting for ddcutil: {err}"
                    )));
                }
                Err(_) => {
                    let _ = child.kill().await;
                    stdout_task.abort();
                    stderr_task.abort();
                    let timeout_ms = u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX);
                    return Err(DdcError::Timeout { bus, timeout_ms });
                }
            };

        let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
        let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
        if !status.success() {
            let combined_lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
            if Self::permission_denied(&combined_lower) {
                self.warn_once(
                    "insufficient `/dev/i2c-*` permissions for DDC/CI; add your user to the `i2c` group (`sudo usermod -aG i2c $USER`) and re-login",
                );
                return Err(DdcError::PermissionDenied(stderr.trim().to_owned()));
            }
            let detail = if stderr.trim().is_empty() {
                stdout.trim().to_owned()
            } else {
                stderr.trim().to_owned()
            };
            return Err(DdcError::CommandFailed(format!(
                "ddcutil exited with {status}: {detail}"
            )));
        }

        Ok(stdout)
    }
    fn permission_denied(combined_lower: &str) -> bool {
        combined_lower.contains("permission denied")
            || combined_lower.contains("eacces")
            || combined_lower.contains("no permission")
            || (combined_lower.contains("/dev/i2c") && combined_lower.contains("denied"))
    }
}

impl DdcTransport for DdcutilTransport {
    fn get_brightness(&self, bus: u32) -> DdcFuture<'_, Result<u32, DdcError>> {
        Box::pin(async move {
            let args = vec![
                "--bus".to_owned(),
                bus.to_string(),
                "--sleep-multiplier".to_owned(),
                DDCUTIL_SLEEP_MULTIPLIER.to_owned(),
                "--terse".to_owned(),
                "getvcp".to_owned(),
                DDC_VCP_BRIGHTNESS.to_owned(),
            ];
            let stdout = self.run_command(bus, &args).await?;
            parse_ddcutil_getvcp_terse(&stdout).ok_or_else(|| {
                DdcError::CommandFailed(format!(
                    "unparseable ddcutil getvcp output on bus {bus}: {}",
                    stdout.trim()
                ))
            })
        })
    }

    fn set_brightness(&self, bus: u32, percent: u32) -> DdcFuture<'_, Result<(), DdcError>> {
        Box::pin(async move {
            let clamped = percent.clamp(1, 100);
            let args = vec![
                "--bus".to_owned(),
                bus.to_string(),
                "--sleep-multiplier".to_owned(),
                DDCUTIL_SLEEP_MULTIPLIER.to_owned(),
                "--terse".to_owned(),
                "setvcp".to_owned(),
                DDC_VCP_BRIGHTNESS.to_owned(),
                clamped.to_string(),
            ];
            let _ = self.run_command(bus, &args).await?;
            Ok(())
        })
    }

    fn detect_displays(&self) -> DdcFuture<'_, Result<Vec<DdcDetectedDisplay>, DdcError>> {
        Box::pin(async move {
            let args = vec!["detect".to_owned(), "--terse".to_owned()];
            let stdout = self.run_command(0, &args).await?;
            Ok(parse_ddcutil_detect_terse(&stdout))
        })
    }
}

/// Offline no-op transport that never spawns subprocesses.
#[derive(Debug, Default)]
pub(super) struct OfflineDdcTransport;

impl DdcTransport for OfflineDdcTransport {
    fn get_brightness(&self, _bus: u32) -> DdcFuture<'_, Result<u32, DdcError>> {
        Box::pin(async { Err(DdcError::ToolUnavailable("offline mode".to_owned())) })
    }

    fn set_brightness(&self, _bus: u32, _percent: u32) -> DdcFuture<'_, Result<(), DdcError>> {
        Box::pin(async { Err(DdcError::ToolUnavailable("offline mode".to_owned())) })
    }

    fn detect_displays(&self) -> DdcFuture<'_, Result<Vec<DdcDetectedDisplay>, DdcError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}
