// SPDX-License-Identifier: MIT

//! Bounded output capture and reaping for session helper processes.

use std::{
    io::Read,
    process::Child,
    sync::mpsc,
    time::{Duration, Instant},
};

use tracing::debug;

use super::CommandOutput;

/// Maximum bytes captured from a single helper command's stdout or stderr stream (`64 KiB`).
const MAX_COMMAND_OUTPUT_BYTES: u64 = 64 * 1024;

/// Polling granularity while waiting on a bounded child process.
const CHILD_POLL_STEP: Duration = Duration::from_millis(5);

/// Maximum time spent draining `stderr` after the direct child process has already exited, so a
/// daemonized grandchild (such as `gnome-keyring-daemon --start`) holding `stderr` open never
/// hangs or burns the full command timeout budget.
const POST_EXIT_STDERR_DRAIN_CAP: Duration = Duration::from_millis(100);

fn drain_output(stream: impl Read + Send + 'static, name: &'static str) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = stream.take(MAX_COMMAND_OUTPUT_BYTES).read_to_end(&mut buf);
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        });
    rx
}

pub(super) fn capture(mut child: Child, timeout: Duration) -> std::io::Result<CommandOutput> {
    let stdout_rx = child
        .stdout
        .take()
        .map(|out| drain_output(out, "kylver-cmd-stdout"));
    let stderr_rx = child
        .stderr
        .take()
        .map(|err| drain_output(err, "kylver-cmd-stderr"));

    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            let stdout_wait = deadline.saturating_duration_since(Instant::now());
            let stdout = stdout_rx
                .and_then(|rx| rx.recv_timeout(stdout_wait).ok())
                .unwrap_or_default();
            let stderr_wait = deadline
                .saturating_duration_since(Instant::now())
                .min(POST_EXIT_STDERR_DRAIN_CAP);
            let stderr = stderr_rx
                .and_then(|rx| rx.recv_timeout(stderr_wait).ok())
                .unwrap_or_default();
            return Ok(CommandOutput {
                status_code: status.code(),
                stdout,
                stderr,
                timed_out: false,
            });
        }

        let now = Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(CommandOutput {
                status_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: true,
            });
        }

        std::thread::sleep((deadline - now).min(CHILD_POLL_STEP));
    }
}

pub(super) fn reap_with_timeout(mut child: Child, label: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    debug!(
                        target: "kylver_compositor::session",
                        program = label,
                        timeout_secs = timeout.as_secs(),
                        "background session helper timed out; terminating"
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                std::thread::sleep((deadline - now).min(CHILD_POLL_STEP));
            }
            Err(err) => {
                debug!(target: "kylver_compositor::session", program = label, error = %err, "failed to poll background session helper");
                return;
            }
        }
    }
}
