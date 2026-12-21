// SPDX-License-Identifier: MIT

//! Bounded stream pools with background readers.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{Mutex as AsyncMutex, Notify};

use crate::ServiceError;

const MAX_SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const SOCKET_READ_CHUNK_BYTES: usize = 16 * 1024;
/// Default receive timeout applied when `timeout_ms` is omitted (5 seconds).
pub const DEFAULT_SOCKET_RECV_TIMEOUT_MS: u64 = 5_000;
/// Maximum permitted receive timeout (30 seconds).
pub const MAX_SOCKET_RECV_TIMEOUT_MS: u64 = 30_000;
/// Maximum number of simultaneously open sockets per [`TcpSocketManager`] or [`UnixSocketManager`].
pub const MAX_OPEN_SOCKETS: usize = 64;

pub(super) fn clamped_socket_timeout(timeout_ms: Option<u64>) -> Duration {
    Duration::from_millis(
        timeout_ms
            .unwrap_or(DEFAULT_SOCKET_RECV_TIMEOUT_MS)
            .clamp(1, MAX_SOCKET_RECV_TIMEOUT_MS),
    )
}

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

        tokio::time::timeout(clamped_socket_timeout(timeout_ms), wait_fut)
            .await
            .unwrap_or_default()
    }
}

struct Connection<W> {
    writer: Arc<AsyncMutex<W>>,
    read_buf: Arc<StreamReadBuffer>,
    reader_task: tokio::task::JoinHandle<()>,
}

impl<W> Drop for Connection<W> {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

struct SocketPool<W> {
    rt: tokio::runtime::Handle,
    max_sockets: usize,
    label: &'static str,
    prefix: &'static str,
    next_id: AtomicU64,
    conns: Mutex<HashMap<String, Connection<W>>>,
}

impl<W: tokio::io::AsyncWrite + Unpin> SocketPool<W> {
    fn new(
        rt: tokio::runtime::Handle,
        max_sockets: usize,
        label: &'static str,
        prefix: &'static str,
    ) -> Self {
        Self {
            rt,
            max_sockets,
            label,
            prefix,
            next_id: AtomicU64::new(1),
            conns: Mutex::new(HashMap::new()),
        }
    }

    fn connections(&self) -> std::sync::MutexGuard<'_, HashMap<String, Connection<W>>> {
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn check_capacity(&self, count: usize) -> Result<(), ServiceError> {
        if count >= self.max_sockets {
            return Err(ServiceError::InvalidArgs(format!(
                "maximum open {} sockets reached ({})",
                self.label, self.max_sockets
            )));
        }
        Ok(())
    }

    fn register<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
        &self,
        split: impl FnOnce() -> (R, W),
    ) -> Result<String, ServiceError> {
        // Recheck under the insertion lock: other connects may have finished first.
        let mut guard = self.connections();
        if let Err(err) = self.check_capacity(guard.len()) {
            drop(split);
            return Err(err);
        }
        let (mut reader, writer) = split();
        let read_buf = StreamReadBuffer::new();
        let buf = Arc::clone(&read_buf);
        let reader_task = self.rt.spawn(async move {
            let mut tmp = vec![0u8; SOCKET_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut tmp).await {
                    Ok(0) | Err(_) => {
                        buf.mark_eof();
                        break;
                    }
                    Ok(n) => buf.push(&tmp[..n]),
                }
            }
        });
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let handle = format!("{}-{id}", self.prefix);
        guard.insert(
            handle.clone(),
            Connection {
                writer: Arc::new(AsyncMutex::new(writer)),
                read_buf,
                reader_task,
            },
        );
        Ok(handle)
    }

    fn unknown(&self, handle: &str) -> ServiceError {
        ServiceError::InvalidArgs(format!("unknown {} handle: {handle}", self.label))
    }

    async fn send(&self, handle: &str, bytes: &[u8]) -> Result<usize, ServiceError> {
        let writer = self
            .connections()
            .get(handle)
            .map(|c| Arc::clone(&c.writer))
            .ok_or_else(|| self.unknown(handle))?;
        let mut w = writer.lock().await;
        w.write_all(bytes).await?;
        w.flush().await?;
        Ok(bytes.len())
    }

    async fn recv(
        &self,
        handle: &str,
        max_bytes: usize,
        timeout_ms: Option<u64>,
    ) -> Result<Vec<u8>, ServiceError> {
        let buf = self
            .connections()
            .get(handle)
            .map(|c| Arc::clone(&c.read_buf))
            .ok_or_else(|| self.unknown(handle))?;
        Ok(buf.recv(max_bytes, timeout_ms).await)
    }

    fn close(&self, handle: &str) -> Result<(), ServiceError> {
        let _removed = self
            .connections()
            .remove(handle)
            .ok_or_else(|| self.unknown(handle))?;
        Ok(())
    }
}

/// Binary-safe async TCP stream pool with `TCP_NODELAY` and background reader tasks.
#[derive(Clone)]
pub struct TcpSocketManager {
    pool: Arc<SocketPool<tokio::net::tcp::OwnedWriteHalf>>,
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
            pool: Arc::new(SocketPool::new(rt, max_sockets, "TCP", "tcp")),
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
        self.pool.check_capacity(self.pool.connections().len())?;
        let stream = TcpStream::connect((host, port)).await?;
        stream.set_nodelay(nodelay)?;
        self.pool.register(move || stream.into_split())
    }

    /// Writes raw `bytes` to `handle`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the handle is unknown or the socket write fails.
    pub async fn send_bytes(&self, handle: &str, bytes: &[u8]) -> Result<usize, ServiceError> {
        self.pool.send(handle, bytes).await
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
        self.pool.recv(handle, max_bytes, timeout_ms).await
    }

    /// Closes `handle` and aborts its background reader task.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub fn close(&self, handle: &str) -> Result<(), ServiceError> {
        self.pool.close(handle)
    }

    /// Closes all active TCP handles and aborts every background reader task.
    pub fn close_all(&self) {
        self.pool.connections().clear();
    }
}

/// Binary-safe async Unix domain socket pool with background reader tasks.
#[derive(Clone)]
pub struct UnixSocketManager {
    pool: Arc<SocketPool<tokio::net::unix::OwnedWriteHalf>>,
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
            pool: Arc::new(SocketPool::new(rt, max_sockets, "Unix", "unix")),
        }
    }

    /// Connects to a Unix stream socket at `path` and returns an opaque handle string.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the open socket cap is reached, or
    /// [`ServiceError::Io`] if connecting fails.
    pub async fn connect(&self, path: &Path) -> Result<String, ServiceError> {
        self.pool.check_capacity(self.pool.connections().len())?;
        let stream = UnixStream::connect(path).await?;
        self.pool.register(move || stream.into_split())
    }

    /// Writes raw `bytes` to `handle`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the handle is unknown or the write fails.
    pub async fn send_bytes(&self, handle: &str, bytes: &[u8]) -> Result<usize, ServiceError> {
        self.pool.send(handle, bytes).await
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
        self.pool.recv(handle, max_bytes, timeout_ms).await
    }

    /// Closes `handle` and aborts its background reader task.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the handle is unknown.
    pub fn close(&self, handle: &str) -> Result<(), ServiceError> {
        self.pool.close(handle)
    }

    /// Closes all active Unix socket handles and aborts every background reader task.
    pub fn close_all(&self) {
        self.pool.connections().clear();
    }
}
