// SPDX-License-Identifier: MIT

use std::fmt;
use std::path::Path;
use std::process::Stdio;

use std::time::Duration;

use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroize;

use super::validation::validate_polkit_username_syntax;
use super::{PolkitHelperConfig, ServiceError, validate_block_device_path, validate_polkit_cookie};

const MAX_STDERR_BYTES: usize = 4096;
const MAX_HELPER_LINE_BYTES: usize = 16 * 1024;
const HELPER_EXIT_GRACE: Duration = Duration::from_secs(2);
const STDERR_DRAIN_GRACE: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperLine {
    PamPromptEchoOff(String),
    PamPromptEchoOn(String),
    PamErrorMsg(String),
    PamTextInfo(String),
    Success,
    Failure,
    Unknown(String),
}

fn strip_keyword<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(keyword)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

#[must_use]
pub fn parse_helper_line(line: &str) -> HelperLine {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed == "SUCCESS" {
        return HelperLine::Success;
    }
    if trimmed == "FAILURE" {
        return HelperLine::Failure;
    }
    if let Some(rest) = strip_keyword(trimmed, "PAM_PROMPT_ECHO_OFF") {
        return HelperLine::PamPromptEchoOff(rest.to_owned());
    }
    if let Some(rest) = strip_keyword(trimmed, "PAM_PROMPT_ECHO_ON") {
        return HelperLine::PamPromptEchoOn(rest.to_owned());
    }
    if let Some(rest) = strip_keyword(trimmed, "PAM_ERROR_MSG") {
        return HelperLine::PamErrorMsg(rest.to_owned());
    }
    if let Some(rest) = strip_keyword(trimmed, "PAM_TEXT_INFO") {
        return HelperLine::PamTextInfo(rest.to_owned());
    }
    HelperLine::Unknown(trimmed.to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    Succeeded,
    NeedsInput {
        prompt_text: String,
        echo_on: bool,
        info_message: Option<String>,
        error_message: Option<String>,
    },
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SessionUpdate {
    Prompt { prompt_text: String, echo_on: bool },
    Info(String),
    Error(String),
    Submitting,
}

pub(super) struct SessionResponse {
    pub(super) secret: SecretBytes,
    pub(super) reply_tx: oneshot::Sender<Result<SubmitOutcome, ServiceError>>,
}

pub(super) struct SessionResult {
    pub(super) outcome: Result<SubmitOutcome, ServiceError>,
    pub(super) waiters: Vec<oneshot::Sender<Result<SubmitOutcome, ServiceError>>>,
}

impl SessionResult {
    pub(super) fn resolve_waiters(self, final_outcome: Result<SubmitOutcome, ServiceError>) {
        for tx in self.waiters {
            let reply = match &final_outcome {
                Ok(out) => Ok(out.clone()),
                Err(err) => Err(clone_service_error(err)),
            };
            let _ = tx.send(reply);
        }
    }
}

fn clone_service_error(err: &ServiceError) -> ServiceError {
    match err {
        ServiceError::Io(io_err) => {
            ServiceError::Io(std::io::Error::new(io_err.kind(), io_err.to_string()))
        }
        ServiceError::Dbus(msg) => ServiceError::Dbus(msg.clone()),
        ServiceError::InvalidArgs(msg) => ServiceError::InvalidArgs(msg.clone()),
        ServiceError::PermissionDenied(msg) => ServiceError::PermissionDenied(msg.clone()),
        other => ServiceError::Dbus(other.to_string()),
    }
}

pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    #[must_use]
    pub fn from_string(mut secret: String) -> Self {
        let bytes = std::mem::take(&mut secret).into_bytes();
        secret.zeroize();
        Self(bytes)
    }

    #[must_use]
    fn from_vec(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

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

pub(super) struct HelperRequest {
    pub(super) cookie: String,
    pub(super) username: String,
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

async fn write_cookie<W: AsyncWrite + Unpin>(
    writer: &mut Option<W>,
    cookie: &str,
) -> Result<(), ServiceError> {
    validate_polkit_cookie(cookie)?;
    let mut cookie_line = Vec::with_capacity(cookie.len() + 1);
    cookie_line.extend_from_slice(cookie.as_bytes());
    cookie_line.push(b'\n');
    write_bytes(
        writer,
        &cookie_line,
        "polkit helper closed stdin after cookie",
    )
    .await;
    Ok(())
}

async fn write_socket_header<W: AsyncWrite + Unpin>(
    writer: &mut Option<W>,
    username: &str,
    cookie: &str,
) -> Result<(), ServiceError> {
    validate_polkit_username_syntax(username)?;
    validate_polkit_cookie(cookie)?;
    // polkit-agent-helper-1 --socket-activated reads username first, then cookie.
    let mut header = Vec::with_capacity(username.len() + cookie.len() + 2);
    header.extend_from_slice(username.as_bytes());
    header.push(b'\n');
    header.extend_from_slice(cookie.as_bytes());
    header.push(b'\n');
    write_bytes(writer, &header, "polkit helper closed socket after header").await;
    Ok(())
}

async fn write_prompt_response<W: AsyncWrite + Unpin>(
    writer: &mut Option<W>,
    secret: &mut SecretBytes,
) {
    let Some(w) = writer.as_mut() else {
        secret.zeroize_now();
        return;
    };
    let mut raw_line = Vec::with_capacity(secret.as_bytes().len() + 1);
    raw_line.extend_from_slice(secret.as_bytes());
    raw_line.push(b'\n');
    secret.zeroize_now();
    let mut pw_line = SecretBytes::from_vec(raw_line);
    let write_res = w.write_all(pw_line.as_bytes()).await;
    pw_line.zeroize_now();
    let flush_res = w.flush().await;
    if let Err(err) = write_res.and(flush_res) {
        tracing::debug!(
            target: "kylver_services::polkit",
            error = %err,
            "polkit helper closed stdin during prompt response write"
        );
        let _ = writer.take();
    }
}

fn spawn_polkit_helper(program: &Path, username: &str) -> std::io::Result<tokio::process::Child> {
    validate_polkit_username_syntax(username)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err.to_string()))?;
    let mut cmd = Command::new(program);
    cmd.arg(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::parent_death::configure_parent_death_signal(cmd.as_std_mut());
    cmd.spawn()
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

enum NextConvEvent {
    Cancelled,
    Line(std::io::Result<Option<String>>),
    Response(SessionResponse),
}

async fn recv_response_or_pending(
    rx: &mut mpsc::Receiver<SessionResponse>,
    open: bool,
) -> Option<SessionResponse> {
    if open {
        rx.recv().await
    } else {
        std::future::pending().await
    }
}

struct ConversationState {
    last_info: Option<String>,
    last_error: Option<String>,
    pending_reply: Option<oneshot::Sender<Result<SubmitOutcome, ServiceError>>>,
    queued_response: Option<SessionResponse>,
    awaiting_prompt: bool,
    response_open: bool,
}

impl ConversationState {
    fn new(initial_response: Option<SessionResponse>) -> Self {
        Self {
            last_info: None,
            last_error: None,
            pending_reply: None,
            queued_response: initial_response,
            awaiting_prompt: false,
            response_open: true,
        }
    }

    fn store_queued_response(&mut self, resp: SessionResponse) {
        if let Some(mut prev) = self.queued_response.replace(resp) {
            prev.secret.zeroize_now();
            let _ = prev.reply_tx.send(Ok(SubmitOutcome::Cancelled));
        }
    }

    fn take_waiters(&mut self) -> Vec<oneshot::Sender<Result<SubmitOutcome, ServiceError>>> {
        let mut waiters = Vec::new();
        if let Some(tx) = self.pending_reply.take() {
            waiters.push(tx);
        }
        if let Some(mut resp) = self.queued_response.take() {
            resp.secret.zeroize_now();
            waiters.push(resp.reply_tx);
        }
        waiters
    }

    fn finish(mut self, outcome: Result<SubmitOutcome, ServiceError>) -> SessionResult {
        SessionResult {
            outcome,
            waiters: self.take_waiters(),
        }
    }

    async fn handle_prompt<W: AsyncWrite + Unpin>(
        &mut self,
        writer: &mut Option<W>,
        prompt_text: String,
        echo_on: bool,
        on_update: &mut impl FnMut(SessionUpdate),
    ) {
        if let Some(mut resp) = self.queued_response.take() {
            if !echo_on && !resp.reply_tx.is_closed() {
                self.last_error = None;
                on_update(SessionUpdate::Submitting);
                write_prompt_response(writer, &mut resp.secret).await;
                self.pending_reply = Some(resp.reply_tx);
                self.awaiting_prompt = false;
                return;
            }
            resp.secret.zeroize_now();
            if echo_on && !resp.reply_tx.is_closed() {
                on_update(SessionUpdate::Prompt {
                    prompt_text: prompt_text.clone(),
                    echo_on,
                });
                let _ = resp.reply_tx.send(Ok(SubmitOutcome::NeedsInput {
                    prompt_text,
                    echo_on,
                    info_message: self.last_info.clone(),
                    error_message: self.last_error.clone(),
                }));
                self.awaiting_prompt = true;
                return;
            }
        }
        on_update(SessionUpdate::Prompt {
            prompt_text: prompt_text.clone(),
            echo_on,
        });
        if let Some(reply_tx) = self.pending_reply.take() {
            let _ = reply_tx.send(Ok(SubmitOutcome::NeedsInput {
                prompt_text,
                echo_on,
                info_message: self.last_info.clone(),
                error_message: self.last_error.clone(),
            }));
        }
        self.awaiting_prompt = true;
    }

    async fn handle_response<W: AsyncWrite + Unpin>(
        &mut self,
        writer: &mut Option<W>,
        mut resp: SessionResponse,
        on_update: &mut impl FnMut(SessionUpdate),
    ) {
        if resp.reply_tx.is_closed() {
            resp.secret.zeroize_now();
            return;
        }
        if !self.awaiting_prompt {
            self.store_queued_response(resp);
            return;
        }
        self.last_error = None;
        on_update(SessionUpdate::Submitting);
        write_prompt_response(writer, &mut resp.secret).await;
        self.pending_reply = Some(resp.reply_tx);
        self.awaiting_prompt = false;
    }

    fn failure_outcome(&self) -> SubmitOutcome {
        SubmitOutcome::Failed(
            self.last_error
                .clone()
                .unwrap_or_else(|| "Authentication failed".to_owned()),
        )
    }
}

// Does not clear `buf` on entry so partial reads survive `tokio::select!` cancellation.
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let chunk_len = pos + 1;
            if buf.len().saturating_add(chunk_len) > max_bytes {
                buf.clear();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "polkit helper line exceeded maximum length",
                ));
            }
            buf.extend_from_slice(&available[..chunk_len]);
            reader.consume(chunk_len);
            break;
        }
        let len = available.len();
        if buf.len().saturating_add(len) > max_bytes {
            buf.clear();
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "polkit helper line exceeded maximum length",
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
    let raw = std::mem::take(buf);
    String::from_utf8(raw).map(Some).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid utf-8 line from polkit helper",
        )
    })
}

async fn next_conversation_event<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    line_buf: &mut Vec<u8>,
    max_line_bytes: usize,
    response_rx: &mut mpsc::Receiver<SessionResponse>,
    response_open: &mut bool,
    cancel_rx: &mut oneshot::Receiver<()>,
) -> Option<NextConvEvent> {
    tokio::select! {
        _ = &mut *cancel_rx => Some(NextConvEvent::Cancelled),
        next = read_bounded_line(reader, line_buf, max_line_bytes) => Some(NextConvEvent::Line(next)),
        maybe_resp = recv_response_or_pending(response_rx, *response_open) => {
            if let Some(resp) = maybe_resp {
                Some(NextConvEvent::Response(resp))
            } else {
                *response_open = false;
                None
            }
        }
    }
}

pub(super) async fn converse_with_helper<R, W>(
    reader: R,
    writer: Option<W>,
    initial_response: Option<SessionResponse>,
    response_rx: mpsc::Receiver<SessionResponse>,
    cancel_rx: &mut oneshot::Receiver<()>,
    on_update: impl FnMut(SessionUpdate),
) -> SessionResult
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    converse_with_helper_max_line(
        reader,
        writer,
        initial_response,
        response_rx,
        cancel_rx,
        MAX_HELPER_LINE_BYTES,
        on_update,
    )
    .await
}

async fn converse_with_helper_max_line<R, W>(
    reader: R,
    mut writer: Option<W>,
    initial_response: Option<SessionResponse>,
    mut response_rx: mpsc::Receiver<SessionResponse>,
    cancel_rx: &mut oneshot::Receiver<()>,
    max_line_bytes: usize,
    mut on_update: impl FnMut(SessionUpdate),
) -> SessionResult
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf_reader = BufReader::new(reader);
    let mut line_buf = Vec::new();
    let mut state = ConversationState::new(initial_response);
    let outcome = loop {
        let Some(event) = next_conversation_event(
            &mut buf_reader,
            &mut line_buf,
            max_line_bytes,
            &mut response_rx,
            &mut state.response_open,
            cancel_rx,
        )
        .await
        else {
            continue;
        };
        let line = match event {
            NextConvEvent::Cancelled => break Ok(SubmitOutcome::Cancelled),
            NextConvEvent::Response(resp) => {
                state
                    .handle_response(&mut writer, resp, &mut on_update)
                    .await;
                continue;
            }
            NextConvEvent::Line(Ok(Some(line))) => line,
            NextConvEvent::Line(Ok(None)) => break Ok(state.failure_outcome()),
            NextConvEvent::Line(Err(err)) => break Err(ServiceError::Io(err)),
        };
        match parse_helper_line(&line) {
            HelperLine::PamPromptEchoOff(prompt_text) => {
                state
                    .handle_prompt(&mut writer, prompt_text, false, &mut on_update)
                    .await;
            }
            HelperLine::PamPromptEchoOn(prompt_text) => {
                state
                    .handle_prompt(&mut writer, prompt_text, true, &mut on_update)
                    .await;
            }
            HelperLine::Success => break Ok(SubmitOutcome::Succeeded),
            HelperLine::Failure => break Ok(state.failure_outcome()),
            HelperLine::PamErrorMsg(msg) if !msg.is_empty() => {
                state.last_error = Some(msg.clone());
                on_update(SessionUpdate::Error(msg));
            }
            HelperLine::PamTextInfo(msg) if !msg.is_empty() => {
                state.last_info = Some(msg.clone());
                on_update(SessionUpdate::Info(msg));
            }
            HelperLine::PamTextInfo(_) | HelperLine::PamErrorMsg(_) | HelperLine::Unknown(_) => {}
        }
    };
    drop(writer);
    response_rx.close();
    while let Ok(resp) = response_rx.try_recv() {
        state.store_queued_response(resp);
    }
    state.finish(outcome)
}

async fn run_polkit_helper_socket(
    stream: UnixStream,
    request: &HelperRequest,
    initial_response: Option<SessionResponse>,
    response_rx: mpsc::Receiver<SessionResponse>,
    cancel_rx: &mut oneshot::Receiver<()>,
    on_update: impl FnMut(SessionUpdate),
) -> SessionResult {
    let (read_half, write_half) = stream.into_split();
    let mut writer = Some(write_half);
    if let Err(err) = write_socket_header(&mut writer, &request.username, &request.cookie).await {
        return error_result(err, initial_response);
    }
    converse_with_helper(
        read_half,
        writer,
        initial_response,
        response_rx,
        cancel_rx,
        on_update,
    )
    .await
}

fn cancelled_result(initial_response: Option<SessionResponse>) -> SessionResult {
    let mut waiters = Vec::new();
    if let Some(mut resp) = initial_response {
        resp.secret.zeroize_now();
        waiters.push(resp.reply_tx);
    }
    SessionResult {
        outcome: Ok(SubmitOutcome::Cancelled),
        waiters,
    }
}

fn error_result(err: ServiceError, initial_response: Option<SessionResponse>) -> SessionResult {
    let mut waiters = Vec::new();
    if let Some(mut resp) = initial_response {
        resp.secret.zeroize_now();
        waiters.push(resp.reply_tx);
    }
    SessionResult {
        outcome: Err(err),
        waiters,
    }
}

async fn run_polkit_helper_process(
    program: &Path,
    request: &HelperRequest,
    initial_response: Option<SessionResponse>,
    response_rx: mpsc::Receiver<SessionResponse>,
    cancel_rx: &mut oneshot::Receiver<()>,
    on_update: impl FnMut(SessionUpdate),
) -> SessionResult {
    run_polkit_helper_process_with_grace(
        program,
        request,
        initial_response,
        response_rx,
        cancel_rx,
        HELPER_EXIT_GRACE,
        on_update,
    )
    .await
}

pub(super) async fn run_polkit_helper_process_with_grace(
    program: &Path,
    request: &HelperRequest,
    initial_response: Option<SessionResponse>,
    response_rx: mpsc::Receiver<SessionResponse>,
    cancel_rx: &mut oneshot::Receiver<()>,
    exit_grace: Duration,
    on_update: impl FnMut(SessionUpdate),
) -> SessionResult {
    let mut child = match spawn_polkit_helper(program, &request.username) {
        Ok(child) => child,
        Err(err) => return error_result(ServiceError::Io(err), initial_response),
    };
    let mut stderr_task = spawn_bounded_stderr_drain(child.stderr.take());
    let mut stdin = child.stdin.take();
    if let Err(err) = write_cookie(&mut stdin, &request.cookie).await {
        drop(stdin);
        let _ = child.kill().await;
        stderr_task.abort();
        return error_result(err, initial_response);
    }

    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        let _ = child.kill().await;
        stderr_task.abort();
        return error_result(
            ServiceError::Dbus("polkit helper missing stdout".to_owned()),
            initial_response,
        );
    };

    let conv = converse_with_helper(
        stdout,
        stdin,
        initial_response,
        response_rx,
        cancel_rx,
        on_update,
    )
    .await;
    if matches!(conv.outcome, Ok(SubmitOutcome::Cancelled) | Err(_)) {
        let _ = child.kill().await;
        stderr_task.abort();
        return conv;
    }

    let status = tokio::select! {
        _ = &mut *cancel_rx => {
            let _ = child.kill().await;
            stderr_task.abort();
            return SessionResult {
                outcome: Ok(SubmitOutcome::Cancelled),
                waiters: conv.waiters,
            };
        }
        waited = tokio::time::timeout(exit_grace, child.wait()) => match waited {
            Ok(Ok(st)) => st,
            Ok(Err(err)) => {
                stderr_task.abort();
                return SessionResult {
                    outcome: Err(ServiceError::Io(err)),
                    waiters: conv.waiters,
                };
            }
            Err(_elapsed) => {
                let _ = child.kill().await;
                stderr_task.abort();
                return SessionResult {
                    outcome: Ok(SubmitOutcome::Failed(
                        "Authentication helper timed out exiting".to_owned(),
                    )),
                    waiters: conv.waiters,
                };
            }
        },
    };
    let stderr = match tokio::time::timeout(STDERR_DRAIN_GRACE, &mut stderr_task).await {
        Ok(res) => res.unwrap_or_default(),
        Err(_) => {
            stderr_task.abort();
            String::new()
        }
    };

    let outcome = if matches!(conv.outcome, Ok(SubmitOutcome::Succeeded)) && status.success() {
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
        Ok(match conv.outcome {
            Ok(SubmitOutcome::Failed(msg)) => SubmitOutcome::Failed(msg),
            _ => SubmitOutcome::Failed("Authentication failed".to_owned()),
        })
    };
    SessionResult {
        outcome,
        waiters: conv.waiters,
    }
}

pub(super) async fn run_polkit_helper_session(
    helpers: &PolkitHelperConfig,
    request: HelperRequest,
    initial_response: Option<SessionResponse>,
    response_rx: mpsc::Receiver<SessionResponse>,
    mut cancel_rx: oneshot::Receiver<()>,
    on_update: impl FnMut(SessionUpdate),
) -> SessionResult {
    if let Err(err) = validate_polkit_cookie(&request.cookie)
        .and_then(|_| validate_polkit_username_syntax(&request.username))
    {
        return error_result(err, initial_response);
    }
    if let Some(socket_path) = helpers.polkit_helper_socket.as_deref() {
        let connect_res = tokio::select! {
            _ = &mut cancel_rx => {
                return cancelled_result(initial_response);
            }
            res = UnixStream::connect(socket_path) => res,
        };
        match connect_res {
            Ok(stream) => {
                return run_polkit_helper_socket(
                    stream,
                    &request,
                    initial_response,
                    response_rx,
                    &mut cancel_rx,
                    on_update,
                )
                .await;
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
    run_polkit_helper_process(
        &helpers.polkit_helper_program,
        &request,
        initial_response,
        response_rx,
        &mut cancel_rx,
        on_update,
    )
    .await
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
    let mut cmd = Command::new(program);
    cmd.args([
        "unlock",
        "--no-user-interaction",
        &device_arg,
        "--key-file",
        "/dev/stdin",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    crate::parent_death::configure_parent_death_signal(cmd.as_std_mut());
    let mut child = cmd.spawn()?;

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
