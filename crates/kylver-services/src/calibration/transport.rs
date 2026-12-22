// SPDX-License-Identifier: MIT

use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{
    ArgyllToolStatus, COLLINK_PROGRAM, COLPROF_PROGRAM, CcssEntry, CollinkRequest, CollinkResult,
    ColprofRequest, DEFAULT_PROCESS_TIMEOUT, DEFAULT_SENSOR_PROBE_TIMEOUT,
    DEFAULT_SPOTREAD_TIMEOUT, SPOTREAD_PROGRAM, SensorProbeResult, SpotMeasureRequest,
    SpotReadLineParser, SpotReading, SpotSessionConfig, build_collink_args, build_colprof_args,
    build_spotread_args, classify_spotread_error, default_ccss_dirs, discover_tools_in_dirs,
    list_ccss_in_dirs, locate_and_validate_cube, parse_sensor_probe_output,
};

const MAX_LOG_BYTES: usize = 256 * 1024;
const YXY_GRACE_TIMEOUT: Duration = Duration::from_millis(100);

pub type CalibrationFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CalibrationError {
    #[error("argyllcms tool unavailable: {0}")]
    ToolUnavailable(String),
    #[error("colorimeter USB permission denied (check udev rules): {0}")]
    PermissionDenied(String),
    #[error("no colorimeter instrument found: {0}")]
    NoInstrument(String),
    #[error("sensor calibration cap or shutter error: {0}")]
    CalibrationCap(String),
    #[error("{operation} timed out after {timeout_ms}ms")]
    Timeout { operation: String, timeout_ms: u64 },
    #[error("calibration operation cancelled")]
    Cancelled,
    #[error("invalid calibration tool output: {0}")]
    InvalidOutput(String),
    #[error("invalid calibration input: {0}")]
    InvalidInput(String),
    #[error("calibration I/O error: {0}")]
    Io(String),
    #[error("calibration command failed: {0}")]
    CommandFailed(String),
}

impl CalibrationError {
    #[must_use]
    pub const fn is_unavailable(&self) -> bool {
        matches!(
            self,
            Self::ToolUnavailable(_) | Self::PermissionDenied(_) | Self::NoInstrument(_)
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct CalibrationCancelToken {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CalibrationCancelToken {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub async fn cancelled(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

pub trait CalibrationTransport: Send + Sync {
    fn probe_tools(&self) -> CalibrationFuture<'_, Result<ArgyllToolStatus, CalibrationError>>;
    fn probe_sensor(&self) -> CalibrationFuture<'_, Result<SensorProbeResult, CalibrationError>>;
    fn list_ccss(&self) -> CalibrationFuture<'_, Result<Vec<CcssEntry>, CalibrationError>>;
    fn measure_spot(
        &self,
        request: SpotMeasureRequest,
        cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<SpotReading, CalibrationError>>;
    fn run_colprof(
        &self,
        request: ColprofRequest,
        cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<PathBuf, CalibrationError>>;
    fn run_collink(
        &self,
        request: CollinkRequest,
        cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<CollinkResult, CalibrationError>>;
}

#[derive(Clone, Debug)]
pub struct ArgyllTransport {
    spotread_program: OsString,
    colprof_program: OsString,
    collink_program: OsString,
    tool_search_dirs: Option<Vec<PathBuf>>,
    ccss_dirs: Vec<PathBuf>,
    reading_timeout: Duration,
    probe_timeout: Duration,
    process_timeout: Duration,
}

impl Default for ArgyllTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ArgyllTransport {
    #[must_use]
    pub fn new() -> Self {
        Self {
            spotread_program: OsString::from(SPOTREAD_PROGRAM),
            colprof_program: OsString::from(COLPROF_PROGRAM),
            collink_program: OsString::from(COLLINK_PROGRAM),
            tool_search_dirs: None,
            ccss_dirs: default_ccss_dirs(),
            reading_timeout: DEFAULT_SPOTREAD_TIMEOUT,
            probe_timeout: DEFAULT_SENSOR_PROBE_TIMEOUT,
            process_timeout: DEFAULT_PROCESS_TIMEOUT,
        }
    }

    #[must_use]
    pub fn with_programs(
        spotread: impl Into<OsString>,
        colprof: impl Into<OsString>,
        collink: impl Into<OsString>,
    ) -> Self {
        Self {
            spotread_program: spotread.into(),
            colprof_program: colprof.into(),
            collink_program: collink.into(),
            ..Self::new()
        }
    }

    #[must_use]
    pub fn with_tool_search_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.tool_search_dirs = Some(dirs);
        self
    }

    #[must_use]
    pub fn with_ccss_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.ccss_dirs = dirs;
        self
    }

    #[must_use]
    pub const fn with_reading_timeout(mut self, timeout: Duration) -> Self {
        self.reading_timeout = timeout;
        self
    }

    #[must_use]
    pub const fn with_probe_timeout(mut self, timeout: Duration) -> Self {
        self.probe_timeout = timeout;
        self
    }

    #[must_use]
    pub const fn with_process_timeout(mut self, timeout: Duration) -> Self {
        self.process_timeout = timeout;
        self
    }

    pub fn open_spot_session(
        &self,
        config: &SpotSessionConfig,
        cancel: CalibrationCancelToken,
    ) -> Result<ArgyllSpotSession, CalibrationError> {
        if cancel.is_cancelled() {
            return Err(CalibrationError::Cancelled);
        }
        let args = build_spotread_args(config)?;
        let mut child = spawn_piped(&self.spotread_program, &args, true)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CalibrationError::CommandFailed("spotread stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CalibrationError::CommandFailed("spotread stdout unavailable".into()))?;
        let stderr = child.stderr.take();
        let stderr_buf = Arc::new(std::sync::Mutex::new(String::new()));
        let stderr_task = stderr.map(|pipe| spawn_line_collector(pipe, Arc::clone(&stderr_buf)));

        Ok(ArgyllSpotSession {
            child,
            stdin,
            stdout_lines: BufReader::new(stdout).lines(),
            stderr_buf,
            stderr_task,
            reading_timeout: self.reading_timeout,
            cancel,
        })
    }

    async fn run_batch_command(
        &self,
        spec: BatchCommand<'_>,
        cancel: &CalibrationCancelToken,
    ) -> Result<(String, String), CalibrationError> {
        if cancel.is_cancelled() {
            return Err(CalibrationError::Cancelled);
        }
        let mut child = spawn_piped(spec.program, spec.args, false)?;
        let stdout_buf = Arc::new(std::sync::Mutex::new(String::new()));
        let stderr_buf = Arc::new(std::sync::Mutex::new(String::new()));
        let stdout_task = child
            .stdout
            .take()
            .map(|p| spawn_line_collector(p, Arc::clone(&stdout_buf)));
        let stderr_task = child
            .stderr
            .take()
            .map(|p| spawn_line_collector(p, Arc::clone(&stderr_buf)));

        let status =
            wait_child_bounded(&mut child, self.process_timeout, cancel, spec.operation).await;
        if let Some(task) = stdout_task {
            let _ = task.await;
        }
        if let Some(task) = stderr_task {
            let _ = task.await;
        }
        let status = status?;
        let stdout = take_buf(&stdout_buf);
        let stderr = take_buf(&stderr_buf);
        if !status.success() {
            let detail = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            return Err(CalibrationError::CommandFailed(format!(
                "{} exited with {status}: {detail}",
                spec.operation
            )));
        }
        Ok((stdout, stderr))
    }
}

impl CalibrationTransport for ArgyllTransport {
    fn probe_tools(&self) -> CalibrationFuture<'_, Result<ArgyllToolStatus, CalibrationError>> {
        let search_dirs = self.tool_search_dirs.clone();
        Box::pin(async move {
            let status = match search_dirs {
                Some(dirs) => discover_tools_in_dirs(&dirs),
                None => super::discover_tools(),
            };
            Ok(status)
        })
    }

    fn probe_sensor(&self) -> CalibrationFuture<'_, Result<SensorProbeResult, CalibrationError>> {
        let program = self.spotread_program.clone();
        let timeout = self.probe_timeout;
        Box::pin(async move {
            let args = vec!["-e".to_owned(), "-O".to_owned()];
            let mut child = spawn_piped(&program, &args, false)?;
            let stdout_buf = Arc::new(std::sync::Mutex::new(String::new()));
            let stderr_buf = Arc::new(std::sync::Mutex::new(String::new()));
            let stdout_task = child
                .stdout
                .take()
                .map(|p| spawn_line_collector(p, Arc::clone(&stdout_buf)));
            let stderr_task = child
                .stderr
                .take()
                .map(|p| spawn_line_collector(p, Arc::clone(&stderr_buf)));

            match tokio::time::timeout(timeout, child.wait()).await {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    kill_and_reap(&mut child).await;
                    abort_tasks(stdout_task, stderr_task);
                    return Err(CalibrationError::CommandFailed(err.to_string()));
                }
                Err(_) => {
                    kill_and_reap(&mut child).await;
                }
            }
            if let Some(task) = stdout_task {
                let _ = task.await;
            }
            if let Some(task) = stderr_task {
                let _ = task.await;
            }
            let stdout = take_buf(&stdout_buf);
            let stderr = take_buf(&stderr_buf);
            Ok(parse_sensor_probe_output(&stdout, &stderr))
        })
    }

    fn list_ccss(&self) -> CalibrationFuture<'_, Result<Vec<CcssEntry>, CalibrationError>> {
        let dirs = self.ccss_dirs.clone();
        Box::pin(async move { Ok(list_ccss_in_dirs(&dirs)) })
    }

    fn measure_spot(
        &self,
        request: SpotMeasureRequest,
        cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<SpotReading, CalibrationError>> {
        Box::pin(async move {
            let mut session = self.open_spot_session(&request.session, cancel.clone())?;
            if request.settle_ms > 0 {
                sleep_cancellable(Duration::from_millis(request.settle_ms), &cancel).await?;
            }
            let reading = session.trigger_reading().await;
            session.close().await;
            reading
        })
    }

    fn run_colprof(
        &self,
        request: ColprofRequest,
        cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<PathBuf, CalibrationError>> {
        Box::pin(async move {
            let args = build_colprof_args(&request)?;
            let spec = BatchCommand {
                operation: COLPROF_PROGRAM,
                program: &self.colprof_program,
                args: &args,
            };
            let _ = self.run_batch_command(spec, &cancel).await?;
            let icm_path = request.out_base.with_extension("icm");
            if !icm_path.is_file() {
                return Err(CalibrationError::CommandFailed(format!(
                    "colprof did not produce '{}'",
                    icm_path.display()
                )));
            }
            Ok(icm_path)
        })
    }

    fn run_collink(
        &self,
        request: CollinkRequest,
        cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<CollinkResult, CalibrationError>> {
        Box::pin(async move {
            let args = build_collink_args(&request)?;
            let spec = BatchCommand {
                operation: COLLINK_PROGRAM,
                program: &self.collink_program,
                args: &args,
            };
            let _ = self.run_batch_command(spec, &cancel).await?;
            locate_and_validate_cube(&request.devlink_output)
        })
    }
}

struct BatchCommand<'a> {
    operation: &'a str,
    program: &'a OsString,
    args: &'a [String],
}

pub struct ArgyllSpotSession {
    child: Child,
    stdin: ChildStdin,
    stdout_lines: tokio::io::Lines<BufReader<ChildStdout>>,
    stderr_buf: Arc<std::sync::Mutex<String>>,
    stderr_task: Option<JoinHandle<()>>,
    reading_timeout: Duration,
    cancel: CalibrationCancelToken,
}

impl ArgyllSpotSession {
    pub async fn trigger_reading(&mut self) -> Result<SpotReading, CalibrationError> {
        if self.cancel.is_cancelled() {
            kill_and_reap(&mut self.child).await;
            return Err(CalibrationError::Cancelled);
        }
        if let Err(err) = self.stdin.write_all(b"\n").await {
            return Err(self.classify_exit(Some(err.to_string())).await);
        }
        let _ = self.stdin.flush().await;
        self.read_until_spot().await
    }

    async fn read_until_spot(&mut self) -> Result<SpotReading, CalibrationError> {
        let deadline = Instant::now() + self.reading_timeout;
        let mut parser = SpotReadLineParser::new();
        let mut pending = false;

        loop {
            let step_deadline = if pending {
                (Instant::now() + YXY_GRACE_TIMEOUT).min(deadline)
            } else {
                deadline
            };
            let Some(line) = self.read_next_spot_line(step_deadline, pending).await? else {
                return self.finish_spot_eof(parser).await;
            };
            if let Some(reading) = parser.feed_line(&line)? {
                return Ok(reading);
            }
            pending = pending || line.trim_start().starts_with("Result is XYZ:");
        }
    }

    async fn read_next_spot_line(
        &mut self,
        deadline: Instant,
        pending: bool,
    ) -> Result<Option<String>, CalibrationError> {
        let next = tokio::select! {
            () = self.cancel.cancelled() => {
                kill_and_reap(&mut self.child).await;
                return Err(CalibrationError::Cancelled);
            }
            res = tokio::time::timeout_at(deadline, self.stdout_lines.next_line()) => res,
        };
        match next {
            Ok(Ok(line)) => Ok(line),
            Ok(Err(err)) => Err(CalibrationError::Io(err.to_string())),
            Err(_) if pending => Ok(None),
            Err(_) => {
                kill_and_reap(&mut self.child).await;
                Err(self.timeout_error())
            }
        }
    }

    async fn finish_spot_eof(
        &mut self,
        parser: SpotReadLineParser,
    ) -> Result<SpotReading, CalibrationError> {
        if let Some(reading) = parser.finish() {
            return Ok(reading);
        }
        Err(self.classify_exit(None).await)
    }

    async fn classify_exit(&mut self, fallback: Option<String>) -> CalibrationError {
        let _ = self.child.wait().await;
        if let Some(task) = self.stderr_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(200), task).await;
        }
        let stderr = take_buf(&self.stderr_buf);
        if let Some(classified) = classify_spotread_error(&stderr) {
            return classified;
        }
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_owned()
        } else {
            fallback.unwrap_or_else(|| "spotread exited before emitting XYZ".to_owned())
        };
        CalibrationError::CommandFailed(detail)
    }

    fn timeout_error(&self) -> CalibrationError {
        let timeout_ms = u64::try_from(self.reading_timeout.as_millis()).unwrap_or(u64::MAX);
        CalibrationError::Timeout {
            operation: SPOTREAD_PROGRAM.to_owned(),
            timeout_ms,
        }
    }

    pub async fn close(mut self) {
        kill_and_reap(&mut self.child).await;
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

impl Drop for ArgyllSpotSession {
    fn drop(&mut self) {
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

#[derive(Debug, Default)]
pub struct OfflineCalibrationTransport;

impl CalibrationTransport for OfflineCalibrationTransport {
    fn probe_tools(&self) -> CalibrationFuture<'_, Result<ArgyllToolStatus, CalibrationError>> {
        Box::pin(async { Ok(ArgyllToolStatus::default()) })
    }

    fn probe_sensor(&self) -> CalibrationFuture<'_, Result<SensorProbeResult, CalibrationError>> {
        Box::pin(async {
            Err(CalibrationError::ToolUnavailable(
                "offline calibration transport".to_owned(),
            ))
        })
    }

    fn list_ccss(&self) -> CalibrationFuture<'_, Result<Vec<CcssEntry>, CalibrationError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn measure_spot(
        &self,
        _request: SpotMeasureRequest,
        _cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<SpotReading, CalibrationError>> {
        Box::pin(async {
            Err(CalibrationError::ToolUnavailable(
                "offline calibration transport".to_owned(),
            ))
        })
    }

    fn run_colprof(
        &self,
        _request: ColprofRequest,
        _cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<PathBuf, CalibrationError>> {
        Box::pin(async {
            Err(CalibrationError::ToolUnavailable(
                "offline calibration transport".to_owned(),
            ))
        })
    }

    fn run_collink(
        &self,
        _request: CollinkRequest,
        _cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<CollinkResult, CalibrationError>> {
        Box::pin(async {
            Err(CalibrationError::ToolUnavailable(
                "offline calibration transport".to_owned(),
            ))
        })
    }
}

fn spawn_piped(
    program: &OsString,
    args: &[String],
    pipe_stdin: bool,
) -> Result<Child, CalibrationError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(if pipe_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd.spawn().map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => CalibrationError::ToolUnavailable(format!(
            "executable '{}' not found: {err}",
            program.to_string_lossy()
        )),
        std::io::ErrorKind::PermissionDenied => CalibrationError::PermissionDenied(format!(
            "cannot execute '{}': {err}",
            program.to_string_lossy()
        )),
        _ => CalibrationError::CommandFailed(format!(
            "failed to spawn '{}': {err}",
            program.to_string_lossy()
        )),
    })
}

async fn wait_child_bounded(
    child: &mut Child,
    timeout: Duration,
    cancel: &CalibrationCancelToken,
    operation: &str,
) -> Result<std::process::ExitStatus, CalibrationError> {
    tokio::select! {
        () = cancel.cancelled() => {
            kill_and_reap(child).await;
            Err(CalibrationError::Cancelled)
        }
        res = tokio::time::timeout(timeout, child.wait()) => match res {
            Ok(Ok(status)) => Ok(status),
            Ok(Err(err)) => {
                kill_and_reap(child).await;
                Err(CalibrationError::CommandFailed(format!(
                    "failed waiting for {operation}: {err}"
                )))
            }
            Err(_) => {
                kill_and_reap(child).await;
                let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
                Err(CalibrationError::Timeout {
                    operation: operation.to_owned(),
                    timeout_ms,
                })
            }
        }
    }
}

async fn kill_and_reap(child: &mut Child) {
    let _ = child.kill().await;
    let _ = child.wait().await;
}

fn spawn_line_collector<R>(pipe: R, buf: Arc<std::sync::Mutex<String>>) -> JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(pipe).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut guard = buf
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() < MAX_LOG_BYTES {
                guard.push_str(&line);
                guard.push('\n');
            }
        }
    })
}

fn take_buf(buf: &Arc<std::sync::Mutex<String>>) -> String {
    buf.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn abort_tasks(stdout_task: Option<JoinHandle<()>>, stderr_task: Option<JoinHandle<()>>) {
    if let Some(task) = stdout_task {
        task.abort();
    }
    if let Some(task) = stderr_task {
        task.abort();
    }
}

async fn sleep_cancellable(
    duration: Duration,
    cancel: &CalibrationCancelToken,
) -> Result<(), CalibrationError> {
    tokio::select! {
        () = cancel.cancelled() => Err(CalibrationError::Cancelled),
        () = tokio::time::sleep(duration) => Ok(()),
    }
}
