// SPDX-License-Identifier: MIT

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::{ControlRequest, ControlResponse};

use super::argyll::{SpotReadLineParser, classify_stderr, parse_spotread_output};
use super::{PatchIpc, ProcessRunner, SPOTREAD_PROGRAM, SpotReadSession, SpotReading, ToolOutput};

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
        let output = run_command_checked(SPOTREAD_PROGRAM, args)?;
        parse_spotread_output(&output.stdout)
            .map_err(|err| classify_stderr(&output.stderr).unwrap_or(err))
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

fn run_command_checked(program: &str, args: &[String]) -> Result<ToolOutput, String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| format!("failed to spawn `{program}`: {err}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("`{program}` exited with {}", output.status)
        } else {
            format!("`{program}` failed: {detail}")
        });
    }
    Ok(ToolOutput { stdout, stderr })
}

struct RealSpotReadSession {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<Result<SpotReading, String>>,
    stderr_buf: Arc<Mutex<String>>,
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
        if let Some(stderr_pipe) = child.stderr.take() {
            spawn_stderr_collector(stderr_pipe, Arc::clone(&stderr_buf));
        }
        let (tx, rx) = mpsc::channel();
        spawn_stdout_parser(stdout, tx);
        Ok(Self {
            child,
            stdin,
            rx,
            stderr_buf,
        })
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
        &self,
        remaining: Duration,
        timeout: Duration,
    ) -> Option<Result<SpotReading, String>> {
        match self.rx.recv_timeout(remaining) {
            Ok(Ok(reading)) => Some(Ok(reading)),
            Ok(Err(err)) => Some(Err(with_hint(err, self.stderr_hint()))),
            Err(mpsc::RecvTimeoutError::Timeout) => Some(Err(timeout_error(timeout))),
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Err(with_hint(
                "spotread exited before emitting a reading".to_owned(),
                self.stderr_hint(),
            ))),
        }
    }
}

impl SpotReadSession for RealSpotReadSession {
    fn read_next(&mut self, timeout: Duration) -> Result<SpotReading, String> {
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

impl Drop for RealSpotReadSession {
    fn drop(&mut self) {
        let _ = self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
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

fn spawn_stderr_collector(pipe: impl std::io::Read + Send + 'static, buf: Arc<Mutex<String>>) {
    thread::spawn(move || {
        let reader = BufReader::new(pipe);
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(mut guard) = buf.lock() {
                if guard.len() > 8192 {
                    continue;
                }
                if !guard.is_empty() {
                    guard.push('\n');
                }
                guard.push_str(&line);
            }
        }
    });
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
