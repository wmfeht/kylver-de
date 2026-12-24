// SPDX-License-Identifier: MIT

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::{ControlRequest, ControlResponse};

use super::argyll::{SpotReadLineParser, classify_stderr, parse_spotread_output};
use super::{PatchIpc, ProcessRunner, SPOTREAD_PROGRAM, SpotReadSession, SpotReading, ToolOutput};

const MAX_STDERR_BYTES: usize = 8192;
const STDERR_EXIT_WAIT: Duration = Duration::from_millis(250);
const STDERR_POLL_INTERVAL: Duration = Duration::from_millis(10);

pub struct SocketPatchIpc {
    socket_path: PathBuf,
}

impl SocketPatchIpc {
    #[must_use]
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }
}

impl PatchIpc for SocketPatchIpc {
    fn send(&mut self, request: &ControlRequest) -> Result<ControlResponse, String> {
        kylver_protocol::ipc::send_request(&self.socket_path, request).map_err(|e| e.to_string())
    }
}

pub struct StdProcessRunner;

impl ProcessRunner for StdProcessRunner {
    fn start_spotread(&mut self, args: &[String]) -> Result<Box<dyn SpotReadSession>, String> {
        Ok(Box::new(RealSpotReadSession::spawn(args)?))
    }

    fn probe_spotread(&mut self, args: &[String]) -> Result<SpotReading, String> {
        let output = run_command_output(SPOTREAD_PROGRAM, args)?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            return Err(format_probe_exit_error(output.status, &stderr));
        }
        parse_spotread_output(&stdout).map_err(|err| classify_stderr(&stderr).unwrap_or(err))
    }

    fn run_tool(&mut self, program: &str, args: &[String]) -> Result<ToolOutput, String> {
        run_command_checked(program, args)
    }

    fn sleep(&mut self, duration: Duration) {
        if !duration.is_zero() {
            thread::sleep(duration);
        }
    }
}

fn run_command_output(program: &str, args: &[String]) -> Result<Output, String> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| format!("failed to spawn `{program}`: {err}"))
}

fn run_command_checked(program: &str, args: &[String]) -> Result<ToolOutput, String> {
    let output = run_command_output(program, args)?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        return Err(format_command_failure(program, output.status, &stderr));
    }
    Ok(ToolOutput { stdout, stderr })
}

fn format_probe_exit_error(status: ExitStatus, stderr: &str) -> String {
    if let Some(classified) = classify_stderr(stderr) {
        return format!("`{SPOTREAD_PROGRAM}` failed: {classified}");
    }
    format_command_failure(SPOTREAD_PROGRAM, status, stderr)
}

fn format_command_failure(program: &str, status: ExitStatus, stderr: &str) -> String {
    let detail = stderr.trim();
    if detail.is_empty() {
        format!("`{program}` exited with {status}")
    } else {
        format!("`{program}` failed: {detail}")
    }
}

struct RealSpotReadSession {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<Result<SpotReading, String>>,
    stderr_buf: Arc<Mutex<String>>,
    stderr_thread: Option<thread::JoinHandle<()>>,
    warmed_up: bool,
}

impl RealSpotReadSession {
    fn spawn(args: &[String]) -> Result<Self, String> {
        let mut child = Command::new(SPOTREAD_PROGRAM)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| format!("failed to spawn `{SPOTREAD_PROGRAM}`: {err}"))?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing stdout pipe for spotread".to_owned())?;
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stderr_thread = child
            .stderr
            .take()
            .map(|stderr_pipe| spawn_stderr_collector(stderr_pipe, Arc::clone(&stderr_buf)));
        let (tx, rx) = mpsc::channel();
        spawn_stdout_parser(stdout, tx);
        Ok(Self {
            child,
            stdin,
            rx,
            stderr_buf,
            stderr_thread,
            warmed_up: false,
        })
    }

    fn join_stderr(&mut self) {
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }

    fn collect_stderr_hint(&mut self) -> String {
        let _ = self.stdin.take();
        let deadline = Instant::now() + STDERR_EXIT_WAIT;
        while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
            thread::sleep(STDERR_POLL_INTERVAL);
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        self.join_stderr();
        self.stderr_hint()
    }

    fn stderr_hint(&self) -> String {
        let raw = self
            .stderr_buf
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        classify_stderr(&raw).unwrap_or_else(|| raw.trim().to_owned())
    }

    fn send_trigger(&mut self) -> Result<(), String> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Ok(());
        };
        stdin
            .write_all(b"\n")
            .and_then(|()| stdin.flush())
            .map_err(|err| format!("failed to trigger spotread: {err}"))
    }

    fn poll_reading(
        &mut self,
        remaining: Duration,
        timeout: Duration,
    ) -> Option<Result<SpotReading, String>> {
        match self.rx.recv_timeout(remaining) {
            Ok(Ok(reading)) => Some(Ok(reading)),
            Ok(Err(err)) => Some(Err(with_hint(err, self.collect_stderr_hint()))),
            Err(mpsc::RecvTimeoutError::Timeout) => Some(Err(timeout_error(timeout))),
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Err(with_hint(
                "spotread exited before emitting a reading".to_owned(),
                self.collect_stderr_hint(),
            ))),
        }
    }
    fn read_single(&mut self, timeout: Duration) -> Result<SpotReading, String> {
        self.send_trigger()?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(timeout_error(timeout));
            }
            if let Some(result) = self.poll_reading(remaining, timeout) {
                return result;
            }
        }
    }
}

impl SpotReadSession for RealSpotReadSession {
    fn read_next(&mut self, timeout: Duration) -> Result<SpotReading, String> {
        // Discard one initial reading so sensor startup/shutter transients never taint patch 1.
        if !self.warmed_up {
            self.warmed_up = true;
            let _ = self.read_single(timeout)?;
        }
        self.read_single(timeout)
    }
}

impl Drop for RealSpotReadSession {
    fn drop(&mut self) {
        let _ = self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.join_stderr();
    }
}

fn timeout_error(timeout: Duration) -> String {
    format!("spotread reading timed out after {}s", timeout.as_secs())
}

fn with_hint(base: String, hint: String) -> String {
    if hint.is_empty() {
        base
    } else {
        format!("{base}: {hint}")
    }
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn append_capped_line(buf: &mut String, line: &str, max_bytes: usize) {
    let sep = usize::from(!buf.is_empty());
    let Some(remaining) = max_bytes.checked_sub(buf.len().saturating_add(sep)) else {
        return;
    };
    let slice = truncate_utf8(line, remaining);
    if sep == 0 {
        buf.push_str(slice);
        return;
    }
    if should_skip_newline_only(slice, line) {
        return;
    }
    buf.push('\n');
    buf.push_str(slice);
}

const fn should_skip_newline_only(slice: &str, line: &str) -> bool {
    slice.is_empty() && !line.is_empty()
}

fn spawn_stderr_collector(
    pipe: impl std::io::Read + Send + 'static,
    buf: Arc<Mutex<String>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let reader = BufReader::new(pipe);
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(mut guard) = buf.lock() {
                append_capped_line(&mut guard, &line, MAX_STDERR_BYTES);
            }
        }
    })
}

fn spawn_stdout_parser(
    pipe: impl std::io::Read + Send + 'static,
    tx: mpsc::Sender<Result<SpotReading, String>>,
) {
    thread::spawn(move || {
        let reader = BufReader::new(pipe);
        let mut parser = SpotReadLineParser::new();
        for line in reader.lines() {
            if !forward_stdout_line(&mut parser, line, &tx) {
                return;
            }
        }
        if let Some(reading) = parser.finish() {
            let _ = tx.send(Ok(reading));
        }
    });
}

fn forward_stdout_line(
    parser: &mut SpotReadLineParser,
    line: std::io::Result<String>,
    tx: &mpsc::Sender<Result<SpotReading, String>>,
) -> bool {
    let text = match line {
        Ok(text) => text,
        Err(err) => {
            let _ = tx.send(Err(format!("failed reading spotread stdout: {err}")));
            return false;
        }
    };
    match parser.feed_line(&text) {
        Ok(Some(reading)) => tx.send(Ok(reading)).is_ok(),
        Ok(None) => true,
        Err(err) => {
            let _ = tx.send(Err(err));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;

    use super::*;

    #[test]
    fn append_capped_line_respects_budget_and_utf8_boundaries() {
        let mut buf = String::new();
        append_capped_line(&mut buf, "abcé", 5);
        assert_eq!(buf, "abcé");
        append_capped_line(&mut buf, "more", 5);
        assert_eq!(buf, "abcé");

        let mut split = String::new();
        append_capped_line(&mut split, "abé", 3);
        assert_eq!(split, "ab");

        let mut no_dangling = String::from("1234");
        append_capped_line(&mut no_dangling, "x", 5);
        assert_eq!(no_dangling, "1234");
    }

    #[test]
    fn format_probe_exit_error_classifies_known_stderr() {
        let status = ExitStatus::from_raw(1 << 8);
        let classified = format_probe_exit_error(status, "Error - No instrument found\n");
        assert!(classified.contains("no colorimeter instrument found"));
        let fallback = format_probe_exit_error(status, "unexpected boom\n");
        assert_eq!(fallback, "`spotread` failed: unexpected boom");
    }
}
