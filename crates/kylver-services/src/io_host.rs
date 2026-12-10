//! Reusable bounded async/non-blocking I/O helpers for `kylver-shell` and Luau extensions:
//! HTTP (`ureq` on `spawn_blocking` with TTL disk caching and size bounds), child processes
//! (stdin + timeout + detached spawn), binary-safe TCP & Unix socket pools with background
//! readers, and Wayland clipboard (`wl-copy` / `wl-paste`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};
use tokio::process::Command;
use tokio::sync::{Mutex as AsyncMutex, Notify};

use crate::ServiceError;
use crate::config::write_file_atomic;

const DEFAULT_HTTP_TIMEOUT_MS: u64 = 15_000;
const MIN_HTTP_TIMEOUT_MS: u64 = 100;
/// Maximum permitted HTTP request timeout in milliseconds (60 seconds).
pub const MAX_HTTP_TIMEOUT_MS: u64 = 60_000;
const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: usize = 32 * 1024 * 1024;
const MAX_PROCESS_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const SOCKET_READ_CHUNK_BYTES: usize = 16 * 1024;
/// Maximum number of simultaneously open sockets per [`TcpSocketManager`] or [`UnixSocketManager`].
pub const MAX_OPEN_SOCKETS: usize = 64;
const POST_EXIT_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);

/// Clamps an optional HTTP timeout into `100ms..=MAX_HTTP_TIMEOUT_MS`.
#[must_use]
fn clamped_http_timeout(timeout_ms: Option<u64>) -> Duration {
    Duration::from_millis(
        timeout_ms
            .unwrap_or(DEFAULT_HTTP_TIMEOUT_MS)
            .clamp(MIN_HTTP_TIMEOUT_MS, MAX_HTTP_TIMEOUT_MS),
    )
}

/// Request specification for [`http_get`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpHostRequest {
    /// Target HTTP or HTTPS URL.
    pub url: String,
    /// Optional request headers (`name -> value`).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Optional total request timeout in milliseconds (clamped to `100ms..=MAX_HTTP_TIMEOUT_MS`).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Response returned by [`http_get`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpHostResponse {
    /// HTTP numeric status code (e.g. `200`, `404`).
    pub status: u16,
    /// Decoded UTF-8 response body.
    pub body: String,
    /// Response headers (`name -> value`).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// Request specification for [`process_run`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunSpec {
    /// Executable program name or path (never invoked through a shell).
    pub program: String,
    /// Positional arguments passed directly to `program`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional UTF-8 stdin payload written to the child process.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Optional execution timeout in milliseconds.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Optional working directory for the child process.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional environment variable overrides.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Output returned by [`process_run`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunResult {
    /// Process exit status code (`-1` when killed by signal or timed out).
    pub exit_code: i32,
    /// Captured UTF-8 (lossy) standard output.
    pub stdout: String,
    /// Captured UTF-8 (lossy) standard error.
    pub stderr: String,
    /// `true` when the child exceeded `timeout_ms` and was terminated.
    pub timed_out: bool,
}

/// Request specification for [`process_spawn_detached`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSpawnSpec {
    /// Executable program name or path.
    pub program: String,
    /// Positional arguments passed directly to `program`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional environment variable overrides.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Performs an HTTP GET request via `ureq` on `rt`'s blocking thread pool so callers never stall
/// async workers or the UI thread, enforcing an 8 MiB response body cap.
///
/// # Errors
/// Returns [`ServiceError::Http`] if the transport fails, the response exceeds the size limit,
/// or the body cannot be read.
pub async fn http_get(
    rt: &tokio::runtime::Handle,
    req: HttpHostRequest,
) -> Result<HttpHostResponse, ServiceError> {
    rt.spawn_blocking(move || http_get_blocking(req))
        .await
        .map_err(|e| ServiceError::Http(format!("http task join error: {e}")))?
}

fn http_get_blocking(req: HttpHostRequest) -> Result<HttpHostResponse, ServiceError> {
    let timeout = clamped_http_timeout(req.timeout_ms);
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build();
    let agent = ureq::Agent::new_with_config(config);

    let mut builder = agent.get(&req.url);
    for (k, v) in &req.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }

    let response = builder
        .call()
        .map_err(|e| ServiceError::Http(e.to_string()))?;
    let status = response.status().as_u16();

    let mut headers = BTreeMap::new();
    for (name, val) in response.headers() {
        if let Ok(text) = val.to_str() {
            headers.insert(name.as_str().to_owned(), text.to_owned());
        }
    }

    let take_limit = (MAX_HTTP_BODY_BYTES as u64).saturating_add(1);
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(take_limit)
        .read_to_end(&mut bytes)
        .map_err(|e| ServiceError::Http(e.to_string()))?;

    if bytes.len() > MAX_HTTP_BODY_BYTES {
        return Err(ServiceError::Http(format!(
            "HTTP response from {} exceeded maximum allowed size of {MAX_HTTP_BODY_BYTES} bytes",
            req.url
        )));
    }
    let body = String::from_utf8_lossy(&bytes).into_owned();

    Ok(HttpHostResponse {
        status,
        body,
        headers,
    })
}

/// Computes a deterministic, filesystem-safe cache key for `url` using 128-bit FNV-1a.
#[must_use]
pub fn cache_key_for_url(url: &str) -> String {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for byte in url.as_bytes() {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    format!("{hash:032x}")
}

/// Downloads `url` into `cache_dir` with a `ttl_secs` freshness window, returning the local cached
/// file path. Uses atomic temp-file + rename writes so concurrent readers never observe partial
/// downloads, and rejects responses larger than 32 MiB without caching truncated files.
///
/// # Errors
/// Returns [`ServiceError::Http`] or [`ServiceError::Io`] on network, size-limit, or disk errors.
pub async fn http_download_cached(
    rt: &tokio::runtime::Handle,
    cache_dir: &Path,
    url: &str,
    ttl_secs: u64,
) -> Result<PathBuf, ServiceError> {
    http_download_cached_with_limit(rt, cache_dir, url, ttl_secs, MAX_DOWNLOAD_BYTES).await
}

/// Downloads `url` into `cache_dir` enforcing an explicit maximum response byte limit.
///
/// # Errors
/// Returns [`ServiceError::Http`] if the response exceeds `max_bytes` or the request fails.
pub async fn http_download_cached_with_limit(
    rt: &tokio::runtime::Handle,
    cache_dir: &Path,
    url: &str,
    ttl_secs: u64,
    max_bytes: usize,
) -> Result<PathBuf, ServiceError> {
    if cache_dir.as_os_str().is_empty() {
        return Err(ServiceError::InvalidArgs(
            "cache directory is empty".to_owned(),
        ));
    }
    let key = cache_key_for_url(url);
    let path = cache_dir.join(format!("{key}.cache"));

    if is_cache_fresh(&path, ttl_secs) {
        return Ok(path);
    }

    let url_owned = url.to_owned();
    let path_owned = path.clone();
    rt.spawn_blocking(move || -> Result<PathBuf, ServiceError> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_millis(DEFAULT_HTTP_TIMEOUT_MS)))
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let response = agent
            .get(&url_owned)
            .call()
            .map_err(|e| ServiceError::Http(e.to_string()))?;

        let take_limit = (max_bytes as u64).saturating_add(1);
        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(take_limit)
            .read_to_end(&mut bytes)?;

        if bytes.len() > max_bytes {
            return Err(ServiceError::Http(format!(
                "download from {url_owned} exceeded maximum allowed size of {max_bytes} bytes"
            )));
        }

        write_file_atomic(&path_owned, &bytes)?;
        Ok(path_owned)
    })
    .await
    .map_err(|e| ServiceError::Http(format!("download task join error: {e}")))?
}

fn is_cache_fresh(path: &Path, ttl_secs: u64) -> bool {
    if ttl_secs == 0 {
        return false;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Ok(modified) = meta.modified() else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age < Duration::from_secs(ttl_secs))
}

/// Runs a child process asynchronously with optional `stdin` and `timeout_ms` and bounded stdout /
/// stderr capture.
///
/// # Errors
/// Returns [`ServiceError::Io`] if spawning or writing stdin fails.
pub async fn process_run(spec: ProcessRunSpec) -> Result<ProcessRunResult, ServiceError> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .env_remove("WAYLAND_SOCKET")
        .kill_on_drop(true);

    if let Some(cwd) = &spec.cwd
        && !cwd.trim().is_empty()
    {
        cmd.current_dir(cwd);
    }
    if !spec.env.is_empty() {
        cmd.envs(&spec.env);
    }

    let mut child = cmd.spawn()?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    // Drain stdout & stderr concurrently with stdin writing so large payloads cannot deadlock OS
    // pipe buffers, and bound captured bytes to MAX_PROCESS_OUTPUT_BYTES.
    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout_pipe {
            let mut limited = pipe.take(MAX_PROCESS_OUTPUT_BYTES as u64);
            let _ = limited.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr_pipe {
            let mut limited = pipe.take(MAX_PROCESS_OUTPUT_BYTES as u64);
            let _ = limited.read_to_end(&mut buf).await;
        }
        buf
    });

    let stdin_task = if let Some(input) = spec.stdin
        && let Some(mut stdin) = child.stdin.take()
    {
        Some(tokio::spawn(async move {
            let _ = stdin.write_all(input.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }))
    } else {
        None
    };

    let wait_res = if let Some(ms) = spec.timeout_ms {
        match tokio::time::timeout(Duration::from_millis(ms.max(1)), child.wait()).await {
            Ok(status_res) => Some(status_res?),
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                None
            }
        }
    } else {
        Some(child.wait().await?)
    };

    if let Some(task) = stdin_task {
        if wait_res.is_none() {
            task.abort();
        } else {
            let _ = tokio::time::timeout(POST_EXIT_PIPE_DRAIN_GRACE, task).await;
        }
    }

    let (stdout_bytes, stderr_bytes) = if wait_res.is_none() {
        stdout_task.abort();
        stderr_task.abort();
        (Vec::new(), Vec::new())
    } else {
        let out_abort = stdout_task.abort_handle();
        let err_abort = stderr_task.abort_handle();
        let out = match tokio::time::timeout(POST_EXIT_PIPE_DRAIN_GRACE, stdout_task).await {
            Ok(Ok(bytes)) => bytes,
            _ => {
                out_abort.abort();
                Vec::new()
            }
        };
        let err = match tokio::time::timeout(POST_EXIT_PIPE_DRAIN_GRACE, stderr_task).await {
            Ok(Ok(bytes)) => bytes,
            _ => {
                err_abort.abort();
                Vec::new()
            }
        };
        (out, err)
    };

    let (exit_code, timed_out) = match wait_res {
        Some(status) => (status.code().unwrap_or(-1), false),
        None => (-1, true),
    };

    Ok(ProcessRunResult {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
    })
}

static DETACHED_CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

/// Non-blockingly reaps any previously spawned detached child processes from
/// [`process_spawn_detached`] that have already exited, returning the number of reaped children.
pub fn reap_detached_children() -> usize {
    let mut guard = DETACHED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = guard.len();
    guard.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    before.saturating_sub(guard.len())
}

fn track_detached_child(child: Child) {
    let mut guard = DETACHED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|existing| matches!(existing.try_wait(), Ok(None)));
    guard.push(child);
}

/// Spawns a detached child process with null stdio, tracks it in the non-blocking child reaper
/// so short-lived processes never linger as zombies, and returns its OS PID.
///
/// # Errors
/// Returns [`ServiceError::Io`] if spawning fails.
pub fn process_spawn_detached(spec: &ProcessSpawnSpec) -> Result<u32, ServiceError> {
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET");
    if let Some(cwd) = &spec.cwd
        && !cwd.trim().is_empty()
    {
        cmd.current_dir(cwd);
    }
    if !spec.env.is_empty() {
        cmd.envs(&spec.env);
    }
    let child = cmd.spawn()?;
    let pid = child.id();
    track_detached_child(child);
    Ok(pid)
}

/// Copies `text` to the Wayland clipboard using `wl-copy` via stdin (never argv).
///
/// # Errors
/// Returns [`ServiceError`] if `wl-copy` fails or times out.
pub async fn clipboard_copy(text: &str) -> Result<(), ServiceError> {
    let res = process_run(ProcessRunSpec {
        program: "wl-copy".to_owned(),
        args: Vec::new(),
        stdin: Some(text.to_owned()),
        timeout_ms: Some(3_000),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;
    if res.timed_out || res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "wl-copy failed (code {}, timed_out={}): {}",
            res.exit_code,
            res.timed_out,
            res.stderr.trim()
        )));
    }
    Ok(())
}

/// Reads the current Wayland clipboard text using `wl-paste --no-newline`.
///
/// # Errors
/// Returns [`ServiceError`] if `wl-paste` fails or times out.
pub async fn clipboard_read() -> Result<String, ServiceError> {
    let res = process_run(ProcessRunSpec {
        program: "wl-paste".to_owned(),
        args: vec!["--no-newline".to_owned()],
        stdin: None,
        timeout_ms: Some(3_000),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;
    if res.timed_out || res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "wl-paste failed (code {}, timed_out={}): {}",
            res.exit_code,
            res.timed_out,
            res.stderr.trim()
        )));
    }
    Ok(res.stdout)
}

// ============================================================================
// Binary-Safe Async Socket Pools (TCP + Unix) with Background Readers
// ============================================================================

struct StreamReadBuffer {
    bytes: Mutex<VecDeque<u8>>,
    eof: AtomicBool,
    notify: Notify,
}

impl StreamReadBuffer {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            bytes: Mutex::new(VecDeque::new()),
            eof: AtomicBool::new(false),
            notify: Notify::new(),
        })
    }

    fn push(&self, chunk: &[u8]) {
        let mut guard = self
            .bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let overflow = (guard.len() + chunk.len()).saturating_sub(MAX_SOCKET_BUFFER_BYTES);
        if overflow > 0 {
            let drain = overflow.min(guard.len());
            guard.drain(..drain);
        }
        guard.extend(chunk);
        drop(guard);
        self.notify.notify_waiters();
    }

    fn mark_eof(&self) {
        self.eof.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    fn pop(&self, max_bytes: usize) -> Vec<u8> {
        let mut guard = self
            .bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = max_bytes.min(guard.len());
        guard.drain(..count).collect()
    }

    async fn recv(&self, max_bytes: usize, timeout_ms: Option<u64>) -> Vec<u8> {
        let limit = max_bytes.max(1);
        let wait_fut = async {
            loop {
                // Register waiter BEFORE checking the buffer or EOF flag so concurrent
                // `push()` / `mark_eof()` notifications can never be lost.
                let notified = self.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                let data = self.pop(limit);
                if !data.is_empty() || self.eof.load(Ordering::Acquire) {
                    return data;
                }
                notified.await;
            }
        };

        match timeout_ms {
            Some(ms) => tokio::time::timeout(Duration::from_millis(ms), wait_fut)
                .await
                .unwrap_or_default(),
            None => wait_fut.await,
        }
    }
}

struct ManagedTcpConn {
    writer: Arc<AsyncMutex<tokio::net::tcp::OwnedWriteHalf>>,
    read_buf: Arc<StreamReadBuffer>,
    reader_task: tokio::task::JoinHandle<()>,
}

impl Drop for ManagedTcpConn {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

/// Binary-safe async TCP stream pool with `TCP_NODELAY` and background reader tasks.
#[derive(Clone)]
pub struct TcpSocketManager {
    rt: tokio::runtime::Handle,
    max_sockets: usize,
    next_id: Arc<AtomicU64>,
    conns: Arc<Mutex<HashMap<String, ManagedTcpConn>>>,
}

impl TcpSocketManager {
    /// Creates a new [`TcpSocketManager`] spawning background readers onto `rt` with the default
    /// [`MAX_OPEN_SOCKETS`] connection cap.
    #[must_use]
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        Self::with_max_sockets(rt, MAX_OPEN_SOCKETS)
    }

    /// Creates a new [`TcpSocketManager`] enforcing an explicit maximum open socket count.
    #[must_use]
    pub fn with_max_sockets(rt: tokio::runtime::Handle, max_sockets: usize) -> Self {
        Self {
            rt,
            max_sockets,
            next_id: Arc::new(AtomicU64::new(1)),
            conns: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Connects to `host:port`, configures `TCP_NODELAY`, starts a background reader, and returns
    /// an opaque handle string.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the open socket cap is reached, or
    /// [`ServiceError::Io`] if connecting or configuring the socket fails.
    pub async fn connect(
        &self,
        host: &str,
        port: u16,
        nodelay: bool,
    ) -> Result<String, ServiceError> {
        {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() >= self.max_sockets {
                return Err(ServiceError::InvalidArgs(format!(
                    "maximum open TCP sockets reached ({})",
                    self.max_sockets
                )));
            }
        }

        let stream = TcpStream::connect((host, port)).await?;
        stream.set_nodelay(nodelay)?;

        let mut guard = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= self.max_sockets {
            drop(stream);
            return Err(ServiceError::InvalidArgs(format!(
                "maximum open TCP sockets reached ({})",
                self.max_sockets
            )));
        }

        let (mut reader, writer) = stream.into_split();
        let read_buf = StreamReadBuffer::new();
        let buf_clone = Arc::clone(&read_buf);
        let reader_task = self.rt.spawn(async move {
            let mut tmp = vec![0u8; SOCKET_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut tmp).await {
                    Ok(0) | Err(_) => {
                        buf_clone.mark_eof();
                        break;
                    }
                    Ok(n) => {
                        buf_clone.push(&tmp[..n]);
                    }
                }
            }
        });

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let handle = format!("tcp-{id}");
        guard.insert(
            handle.clone(),
            ManagedTcpConn {
                writer: Arc::new(AsyncMutex::new(writer)),
                read_buf,
                reader_task,
            },
        );
        Ok(handle)
    }

    /// Writes raw `bytes` to `handle`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the handle is unknown or the socket write fails.
    pub async fn send_bytes(&self, handle: &str, bytes: &[u8]) -> Result<usize, ServiceError> {
        let writer = {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(handle)
                .map(|c| Arc::clone(&c.writer))
                .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown TCP handle: {handle}")))?
        };
        let mut w = writer.lock().await;
        w.write_all(bytes).await?;
        w.flush().await?;
        Ok(bytes.len())
    }

    /// Reads up to `max_bytes` from `handle`'s background buffer, waiting up to `timeout_ms`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub async fn recv_bytes(
        &self,
        handle: &str,
        max_bytes: usize,
        timeout_ms: Option<u64>,
    ) -> Result<Vec<u8>, ServiceError> {
        let read_buf = {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(handle)
                .map(|c| Arc::clone(&c.read_buf))
                .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown TCP handle: {handle}")))?
        };
        Ok(read_buf.recv(max_bytes, timeout_ms).await)
    }

    /// Closes `handle` and aborts its background reader task.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub fn close(&self, handle: &str) -> Result<(), ServiceError> {
        let _removed = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(handle)
            .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown TCP handle: {handle}")))?;
        Ok(())
    }

    /// Closes all active TCP handles and aborts every background reader task.
    pub fn close_all(&self) {
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

struct ManagedUnixConn {
    writer: Arc<AsyncMutex<tokio::net::unix::OwnedWriteHalf>>,
    read_buf: Arc<StreamReadBuffer>,
    reader_task: tokio::task::JoinHandle<()>,
}

impl Drop for ManagedUnixConn {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

/// Binary-safe async Unix domain socket pool with background reader tasks.
#[derive(Clone)]
pub struct UnixSocketManager {
    rt: tokio::runtime::Handle,
    max_sockets: usize,
    next_id: Arc<AtomicU64>,
    conns: Arc<Mutex<HashMap<String, ManagedUnixConn>>>,
}

impl UnixSocketManager {
    /// Creates a new [`UnixSocketManager`] spawning background readers onto `rt` with the default
    /// [`MAX_OPEN_SOCKETS`] connection cap.
    #[must_use]
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        Self::with_max_sockets(rt, MAX_OPEN_SOCKETS)
    }

    /// Creates a new [`UnixSocketManager`] enforcing an explicit maximum open socket count.
    #[must_use]
    pub fn with_max_sockets(rt: tokio::runtime::Handle, max_sockets: usize) -> Self {
        Self {
            rt,
            max_sockets,
            next_id: Arc::new(AtomicU64::new(1)),
            conns: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Connects to a Unix stream socket at `path` and returns an opaque handle string.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the open socket cap is reached, or
    /// [`ServiceError::Io`] if connecting fails.
    pub async fn connect(&self, path: &Path) -> Result<String, ServiceError> {
        {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() >= self.max_sockets {
                return Err(ServiceError::InvalidArgs(format!(
                    "maximum open Unix sockets reached ({})",
                    self.max_sockets
                )));
            }
        }

        let stream = UnixStream::connect(path).await?;

        let mut guard = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= self.max_sockets {
            drop(stream);
            return Err(ServiceError::InvalidArgs(format!(
                "maximum open Unix sockets reached ({})",
                self.max_sockets
            )));
        }

        let (mut reader, writer) = stream.into_split();
        let read_buf = StreamReadBuffer::new();
        let buf_clone = Arc::clone(&read_buf);
        let reader_task = self.rt.spawn(async move {
            let mut tmp = vec![0u8; SOCKET_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut tmp).await {
                    Ok(0) | Err(_) => {
                        buf_clone.mark_eof();
                        break;
                    }
                    Ok(n) => {
                        buf_clone.push(&tmp[..n]);
                    }
                }
            }
        });

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let handle = format!("unix-{id}");
        guard.insert(
            handle.clone(),
            ManagedUnixConn {
                writer: Arc::new(AsyncMutex::new(writer)),
                read_buf,
                reader_task,
            },
        );
        Ok(handle)
    }

    /// Writes raw `bytes` to `handle`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the handle is unknown or the write fails.
    pub async fn send_bytes(&self, handle: &str, bytes: &[u8]) -> Result<usize, ServiceError> {
        let writer = {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(handle)
                .map(|c| Arc::clone(&c.writer))
                .ok_or_else(|| {
                    ServiceError::InvalidArgs(format!("unknown Unix handle: {handle}"))
                })?
        };
        let mut w = writer.lock().await;
        w.write_all(bytes).await?;
        w.flush().await?;
        Ok(bytes.len())
    }

    /// Reads up to `max_bytes` from `handle`'s background buffer, waiting up to `timeout_ms`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub async fn recv_bytes(
        &self,
        handle: &str,
        max_bytes: usize,
        timeout_ms: Option<u64>,
    ) -> Result<Vec<u8>, ServiceError> {
        let read_buf = {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(handle)
                .map(|c| Arc::clone(&c.read_buf))
                .ok_or_else(|| {
                    ServiceError::InvalidArgs(format!("unknown Unix handle: {handle}"))
                })?
        };
        Ok(read_buf.recv(max_bytes, timeout_ms).await)
    }

    /// Closes `handle` and aborts its background reader task.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub fn close(&self, handle: &str) -> Result<(), ServiceError> {
        let _removed = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(handle)
            .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown Unix handle: {handle}")))?;
        Ok(())
    }

    /// Closes all active Unix socket handles and aborts every background reader task.
    pub fn close_all(&self) {
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, UnixListener};

    use super::*;

    #[test]
    fn tcp_socket_manager_binary_echo_round_trip() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
            let addr = listener.local_addr().expect("local_addr");
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 64];
                let n = sock.read(&mut buf).await.expect("read");
                sock.write_all(&buf[..n]).await.expect("write");
            });

            let mgr = TcpSocketManager::new(tokio::runtime::Handle::current());
            let handle = mgr
                .connect("127.0.0.1", addr.port(), true)
                .await
                .expect("connect");
            let payload = b"\x00\x01\xffhello\x00world";
            assert_eq!(
                mgr.send_bytes(&handle, payload).await.expect("send"),
                payload.len()
            );
            let echoed = mgr
                .recv_bytes(&handle, 64, Some(2_000))
                .await
                .expect("recv");
            assert_eq!(echoed, payload);
            mgr.close(&handle).expect("close");
            server.await.expect("server");
        });
    }

    #[test]
    fn unix_socket_manager_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("echo.sock");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        rt.block_on(async {
            let listener = UnixListener::bind(&sock_path).expect("bind unix");
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 32];
                let n = sock.read(&mut buf).await.expect("read");
                sock.write_all(&buf[..n]).await.expect("write");
            });

            let mgr = UnixSocketManager::new(tokio::runtime::Handle::current());
            let handle = mgr.connect(&sock_path).await.expect("connect");
            mgr.send_bytes(&handle, b"ping").await.expect("send");
            let reply = mgr
                .recv_bytes(&handle, 32, Some(2_000))
                .await
                .expect("recv");
            assert_eq!(reply, b"ping");
            mgr.close(&handle).expect("close");
            server.await.expect("server");
        });
    }

    #[test]
    fn process_run_handles_stdin_and_timeout() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        rt.block_on(async {
            let echoed = process_run(ProcessRunSpec {
                program: "cat".to_owned(),
                args: Vec::new(),
                stdin: Some("hello-kylver".to_owned()),
                timeout_ms: Some(2_000),
                cwd: None,
                env: BTreeMap::new(),
            })
            .await
            .expect("cat");
            assert_eq!(echoed.exit_code, 0);
            assert!(!echoed.timed_out);
            assert_eq!(echoed.stdout, "hello-kylver");

            let timed = process_run(ProcessRunSpec {
                program: "sleep".to_owned(),
                args: vec!["5".to_owned()],
                stdin: None,
                timeout_ms: Some(80),
                cwd: None,
                env: BTreeMap::new(),
            })
            .await
            .expect("sleep");
            assert!(timed.timed_out);
            assert_eq!(timed.exit_code, -1);
        });
    }

    #[test]
    fn http_get_and_download_cached_enforce_limits_against_local_server() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let server = tokio::spawn(async move {
                for _ in 0..2 {
                    if let Ok((mut sock, _)) = listener.accept().await {
                        let mut req = [0u8; 512];
                        let _ = sock.read(&mut req).await;
                        let body = "0123456789abcdef";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                }
            });

            let url = format!("http://127.0.0.1:{}/test", addr.port());
            let handle = tokio::runtime::Handle::current();
            let res = http_get(
                &handle,
                HttpHostRequest {
                    url: url.clone(),
                    headers: BTreeMap::new(),
                    timeout_ms: Some(2_000),
                },
            )
            .await
            .expect("http_get");
            assert_eq!(res.status, 200);
            assert_eq!(res.body, "0123456789abcdef");

            // Oversized download rejected without writing cache file.
            let err = http_download_cached_with_limit(&handle, dir.path(), &url, 60, 8).await;
            assert!(err.is_err());

            server.abort();
        });
    }

    #[test]
    fn http_timeout_is_clamped_to_bounded_range() {
        assert_eq!(
            clamped_http_timeout(None),
            Duration::from_millis(DEFAULT_HTTP_TIMEOUT_MS)
        );
        assert_eq!(clamped_http_timeout(Some(0)), Duration::from_millis(100));
        assert_eq!(clamped_http_timeout(Some(50)), Duration::from_millis(100));
        assert_eq!(
            clamped_http_timeout(Some(5_000)),
            Duration::from_millis(5_000)
        );
        assert_eq!(
            clamped_http_timeout(Some(MAX_HTTP_TIMEOUT_MS)),
            Duration::from_millis(MAX_HTTP_TIMEOUT_MS)
        );
        assert_eq!(
            clamped_http_timeout(Some(u64::MAX)),
            Duration::from_millis(MAX_HTTP_TIMEOUT_MS)
        );
    }

    #[test]
    fn process_spawn_detached_tracks_and_reaps_short_lived_child() {
        let pid = process_spawn_detached(&ProcessSpawnSpec {
            program: "sh".to_owned(),
            args: vec!["-c".to_owned(), "true".to_owned()],
            cwd: None,
            env: BTreeMap::new(),
        })
        .expect("spawn detached sh -c true");
        assert!(pid > 0);

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut reaped = 0usize;
        while std::time::Instant::now() < deadline {
            reaped += reap_detached_children();
            if reaped >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            reaped >= 1,
            "detached short-lived child should be reaped without lingering as zombie"
        );
    }

    #[test]
    fn tcp_socket_manager_enforces_max_open_sockets_and_recovers_after_close() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let server = tokio::spawn(async move {
                let mut accepted = Vec::new();
                while let Ok((sock, _)) = listener.accept().await {
                    accepted.push(sock);
                }
            });

            let mgr = TcpSocketManager::with_max_sockets(tokio::runtime::Handle::current(), 2);
            let h1 = mgr
                .connect("127.0.0.1", addr.port(), true)
                .await
                .expect("connect 1");
            let h2 = mgr
                .connect("127.0.0.1", addr.port(), true)
                .await
                .expect("connect 2");
            let err = mgr.connect("127.0.0.1", addr.port(), true).await;
            assert!(err.is_err(), "3rd connection must be rejected at cap=2");

            mgr.close(&h1).expect("close 1");
            let h3 = mgr
                .connect("127.0.0.1", addr.port(), true)
                .await
                .expect("connect 3 after close");
            mgr.close(&h2).expect("close 2");
            mgr.close(&h3).expect("close 3");
            server.abort();
        });
    }

    #[test]
    fn unix_socket_manager_enforces_max_open_sockets_and_recovers_after_close() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("cap.sock");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        rt.block_on(async {
            let listener = UnixListener::bind(&sock_path).expect("bind unix");
            let server = tokio::spawn(async move {
                let mut accepted = Vec::new();
                while let Ok((sock, _)) = listener.accept().await {
                    accepted.push(sock);
                }
            });

            let mgr = UnixSocketManager::with_max_sockets(tokio::runtime::Handle::current(), 2);
            let h1 = mgr.connect(&sock_path).await.expect("connect 1");
            let h2 = mgr.connect(&sock_path).await.expect("connect 2");
            let err = mgr.connect(&sock_path).await;
            assert!(
                err.is_err(),
                "3rd unix connection must be rejected at cap=2"
            );

            mgr.close(&h1).expect("close 1");
            let h3 = mgr
                .connect(&sock_path)
                .await
                .expect("connect 3 after close");
            mgr.close(&h2).expect("close 2");
            mgr.close(&h3).expect("close 3");
            server.abort();
        });
    }
}
