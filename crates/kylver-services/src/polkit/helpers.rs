// SPDX-License-Identifier: MIT

use std::fmt;
use std::path::Path;
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::oneshot;
use zeroize::Zeroize;

use super::{PolkitHelperConfig, ServiceError, validate_block_device_path};

const MAX_STDERR_BYTES: usize = 4096;

/// Parsed message emitted on stdout by `polkit-agent-helper-1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperLine {
    /// PAM prompt requesting masked user input (`PAM_PROMPT_ECHO_OFF`).
    PamPromptEchoOff(String),
    /// PAM prompt requesting visible user input (`PAM_PROMPT_ECHO_ON`).
    PamPromptEchoOn(String),
    /// PAM error message (`PAM_ERROR_MSG`).
    PamErrorMsg(String),
    /// Informational PAM message (`PAM_TEXT_INFO`).
    PamTextInfo(String),
    /// Authentication succeeded (`SUCCESS`).
    Success,
    /// Authentication failed (`FAILURE`).
    Failure,
    /// Unrecognized line emitted by the helper.
    Unknown(String),
}

/// Parses a single stdout line from `polkit-agent-helper-1`.
#[must_use]
pub fn parse_helper_line(line: &str) -> HelperLine {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed == "SUCCESS" {
        return HelperLine::Success;
    }
    if trimmed == "FAILURE" {
        return HelperLine::Failure;
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_PROMPT_ECHO_OFF") {
        return HelperLine::PamPromptEchoOff(rest.trim().to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_PROMPT_ECHO_ON") {
        return HelperLine::PamPromptEchoOn(rest.trim().to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_ERROR_MSG") {
        return HelperLine::PamErrorMsg(rest.trim().to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_TEXT_INFO") {
        return HelperLine::PamTextInfo(rest.trim().to_owned());
    }
    HelperLine::Unknown(trimmed.to_owned())
}

/// Outcome of a single authentication or drive-unlock attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// Credentials were accepted and the prompt has been completed.
    Succeeded,
    /// Credentials were rejected; the prompt remains active in error state for retry.
    Failed(String),
    /// The attempt was cancelled before completion.
    Cancelled,
}

/// Guarded byte buffer that overwrites its contents with zeroes on [`Self::zeroize_now`] or
/// [`Drop`], and always redacts its contents in [`fmt::Debug`].
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    /// Wraps raw secret bytes from `secret`, zeroizing the source [`String`] buffer.
    #[must_use]
    pub fn from_string(mut secret: String) -> Self {
        let bytes = std::mem::take(&mut secret).into_bytes();
        secret.zeroize();
        Self(bytes)
    }

    /// Wraps an owned byte vector for automatic zeroization on drop.
    #[must_use]
    fn from_vec(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Returns a read-only view of the secret bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Immediately overwrites every byte in the buffer with `0` and clears the length.
    pub fn zeroize_now(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBytes([REDACTED])")
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

pub(super) struct HelperRequest<'a> {
    pub(super) cookie: &'a str,
    pub(super) username: &'a str,
}

async fn write_bytes<W: AsyncWrite + Unpin>(writer: &mut Option<W>, data: &[u8], context: &str) {
    if let Some(w) = writer {
        let write_res = w.write_all(data).await;
        let flush_res = w.flush().await;
        if let Err(err) = write_res.and(flush_res) {
            tracing::debug!(target: "kylver_services::polkit", error = %err, "{context}");
            let _ = writer.take();
        }
    }
}

async fn write_cookie<W: AsyncWrite + Unpin>(writer: &mut Option<W>, cookie: &str) {
    let mut cookie_line = Vec::with_capacity(cookie.len() + 1);
    cookie_line.extend_from_slice(cookie.as_bytes());
    cookie_line.push(b'\n');
    write_bytes(
        writer,
        &cookie_line,
        "polkit helper closed stdin after cookie",
    )
    .await;
}

async fn write_socket_header<W: AsyncWrite + Unpin>(
    writer: &mut Option<W>,
    username: &str,
    cookie: &str,
) {
    // polkit-agent-helper-1 --socket-activated reads username first, then cookie.
    let mut header = Vec::with_capacity(username.len() + cookie.len() + 2);
    header.extend_from_slice(username.as_bytes());
    header.push(b'\n');
    header.extend_from_slice(cookie.as_bytes());
    header.push(b'\n');
    write_bytes(writer, &header, "polkit helper closed socket after header").await;
}

async fn answer_prompt<W: AsyncWrite + Unpin>(writer: &mut Option<W>, secret: &mut SecretBytes) {
    if let Some(mut w) = writer.take() {
        let mut raw_line = Vec::with_capacity(secret.as_bytes().len() + 1);
        raw_line.extend_from_slice(secret.as_bytes());
        raw_line.push(b'\n');
        secret.zeroize_now();
        let mut pw_line = SecretBytes::from_vec(raw_line);
        let write_res = w.write_all(pw_line.as_bytes()).await;
        pw_line.zeroize_now();
        let flush_res = w.flush().await;
        drop(w);
        if let Err(err) = write_res.and(flush_res) {
            tracing::debug!(target: "kylver_services::polkit", error = %err, "polkit helper closed stdin during password write");
        }
    }
}

fn spawn_polkit_helper(program: &Path, username: &str) -> std::io::Result<tokio::process::Child> {
    Command::new(program)
        .arg(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
}

fn spawn_bounded_stderr_drain(
    stderr: Option<tokio::process::ChildStderr>,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let Some(mut pipe) = stderr else {
            return String::new();
        };
        let mut collected = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let remaining = MAX_STDERR_BYTES.saturating_sub(collected.len());
                    if remaining > 0 {
                        collected.extend_from_slice(&chunk[..n.min(remaining)]);
                    }
                }
            }
        }
        String::from_utf8_lossy(&collected).trim().to_owned()
    })
}

async fn converse_with_helper<R, W>(
    reader: R,
    mut writer: Option<W>,
    mut secret: SecretBytes,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> Result<SubmitOutcome, ServiceError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(reader).lines();
    let mut last_error = None;
    let outcome = loop {
        let next = tokio::select! {
            _ = &mut *cancel_rx => {
                secret.zeroize_now();
                drop(writer);
                return Ok(SubmitOutcome::Cancelled);
            }
            next = lines.next_line() => next,
        };
        let line = match next {
            Ok(Some(line)) => line,
            Ok(None) => {
                break SubmitOutcome::Failed(
                    last_error.unwrap_or_else(|| "Authentication failed".to_owned()),
                );
            }
            Err(err) => {
                secret.zeroize_now();
                drop(writer);
                return Err(ServiceError::Io(err));
            }
        };
        match parse_helper_line(&line) {
            HelperLine::PamPromptEchoOff(_) | HelperLine::PamPromptEchoOn(_) => {
                answer_prompt(&mut writer, &mut secret).await;
            }
            HelperLine::Success => break SubmitOutcome::Succeeded,
            HelperLine::Failure => {
                break SubmitOutcome::Failed(
                    last_error.unwrap_or_else(|| "Authentication failed".to_owned()),
                );
            }
            HelperLine::PamErrorMsg(msg) if !msg.is_empty() => {
                last_error = Some(msg);
            }
            HelperLine::PamTextInfo(_) | HelperLine::PamErrorMsg(_) | HelperLine::Unknown(_) => {}
        }
    };
    secret.zeroize_now();
    drop(writer);
    Ok(outcome)
}

async fn run_polkit_helper_socket(
    stream: UnixStream,
    request: HelperRequest<'_>,
    secret: SecretBytes,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<SubmitOutcome, ServiceError> {
    let (read_half, write_half) = stream.into_split();
    let mut writer = Some(write_half);
    write_socket_header(&mut writer, request.username, request.cookie).await;
    converse_with_helper(read_half, writer, secret, &mut cancel_rx).await
}

async fn run_polkit_helper_process(
    program: &Path,
    request: HelperRequest<'_>,
    secret: SecretBytes,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<SubmitOutcome, ServiceError> {
    let mut child = spawn_polkit_helper(program, request.username)?;
    let stderr_task = spawn_bounded_stderr_drain(child.stderr.take());
    let mut stdin = child.stdin.take();
    write_cookie(&mut stdin, request.cookie).await;

    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        let _ = child.kill().await;
        stderr_task.abort();
        return Err(ServiceError::Dbus(
            "polkit helper missing stdout".to_owned(),
        ));
    };

    let outcome = match converse_with_helper(stdout, stdin, secret, &mut cancel_rx).await {
        Ok(SubmitOutcome::Cancelled) => {
            let _ = child.kill().await;
            stderr_task.abort();
            return Ok(SubmitOutcome::Cancelled);
        }
        Ok(outcome) => outcome,
        Err(err) => {
            let _ = child.kill().await;
            stderr_task.abort();
            return Err(err);
        }
    };

    let status = tokio::select! {
        _ = &mut cancel_rx => {
            let _ = child.kill().await;
            stderr_task.abort();
            return Ok(SubmitOutcome::Cancelled);
        }
        st = child.wait() => st?,
    };
    let stderr = stderr_task.await.unwrap_or_default();

    if matches!(outcome, SubmitOutcome::Succeeded) && status.success() {
        Ok(SubmitOutcome::Succeeded)
    } else {
        if !stderr.is_empty() {
            tracing::debug!(
                target: "kylver_services::polkit",
                status = %status,
                stderr = %stderr,
                "polkit helper binary failed"
            );
        }
        Ok(match outcome {
            SubmitOutcome::Failed(msg) => SubmitOutcome::Failed(msg),
            SubmitOutcome::Succeeded | SubmitOutcome::Cancelled => {
                SubmitOutcome::Failed("Authentication failed".to_owned())
            }
        })
    }
}

pub(super) async fn run_polkit_helper(
    helpers: &PolkitHelperConfig,
    request: HelperRequest<'_>,
    mut secret: SecretBytes,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<SubmitOutcome, ServiceError> {
    if let Some(socket_path) = helpers.polkit_helper_socket.as_deref() {
        let connect_res = tokio::select! {
            _ = &mut cancel_rx => {
                secret.zeroize_now();
                return Ok(SubmitOutcome::Cancelled);
            }
            res = UnixStream::connect(socket_path) => res,
        };
        match connect_res {
            Ok(stream) => {
                return run_polkit_helper_socket(stream, request, secret, cancel_rx).await;
            }
            Err(err) => {
                tracing::debug!(
                    target: "kylver_services::polkit",
                    socket = %socket_path.display(),
                    error = %err,
                    "polkit helper socket unavailable; falling back to helper binary"
                );
            }
        }
    }
    run_polkit_helper_process(&helpers.polkit_helper_program, request, secret, cancel_rx).await
}

pub(super) async fn run_udisks_unlock(
    program: &Path,
    device: &str,
    mut secret: SecretBytes,
    mut cancel_rx: oneshot::Receiver<()>,
) -> Result<SubmitOutcome, ServiceError> {
    if let Err(err) = validate_block_device_path(device) {
        secret.zeroize_now();
        return Err(err);
    }

    let device_arg = format!("--block-device={device}");
    let mut child = Command::new(program)
        .args([
            "unlock",
            "--no-user-interaction",
            &device_arg,
            "--key-file",
            "/dev/stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        let write_res = stdin.write_all(secret.as_bytes()).await;
        secret.zeroize_now();
        let flush_res = stdin.flush().await;
        drop(stdin);
        if let Err(err) = write_res.and(flush_res) {
            tracing::debug!(target: "kylver_services::polkit", error = %err, "udisksctl closed stdin early");
        }
    } else {
        secret.zeroize_now();
    }

    let mut stderr_pipe = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe.take() {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let status = tokio::select! {
        _ = &mut cancel_rx => {
            let _ = child.kill().await;
            stderr_task.abort();
            return Ok(SubmitOutcome::Cancelled);
        }
        st = child.wait() => st?,
    };

    let stderr_bytes = stderr_task.await.unwrap_or_default();
    if status.success() {
        Ok(SubmitOutcome::Succeeded)
    } else {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        let msg = if stderr.is_empty() {
            "Incorrect passphrase".to_owned()
        } else {
            stderr
        };
        Ok(SubmitOutcome::Failed(msg))
    }
}
