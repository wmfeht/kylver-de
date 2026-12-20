// SPDX-License-Identifier: MIT

//! Reusable bounded async/non-blocking I/O helpers for `kylver-shell` and Luau extensions:
//! HTTP (`ureq` on `spawn_blocking` with TTL disk caching and size bounds), child processes
//! (stdin + timeout + detached spawn), binary-safe TCP & Unix socket pools with background
//! readers, and Wayland clipboard (`wl-copy` / `wl-paste`).

mod process;
mod sockets;
pub use process::{
    DEFAULT_PROCESS_TIMEOUT_MS, MAX_PROCESS_TIMEOUT_MS, ProcessRunResult, ProcessRunSpec,
    ProcessSpawnSpec, clipboard_copy, clipboard_read, process_run, process_spawn_detached,
    reap_detached_children,
};
pub use sockets::{
    DEFAULT_SOCKET_RECV_TIMEOUT_MS, MAX_OPEN_SOCKETS, MAX_SOCKET_RECV_TIMEOUT_MS, TcpSocketManager,
    UnixSocketManager,
};

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::write_file_atomic;

const DEFAULT_HTTP_TIMEOUT_MS: u64 = 15_000;
const MIN_HTTP_TIMEOUT_MS: u64 = 100;
/// Maximum permitted HTTP request timeout in milliseconds (60 seconds).
pub const MAX_HTTP_TIMEOUT_MS: u64 = 60_000;
const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: usize = 32 * 1024 * 1024;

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

    #[test]
    fn process_and_socket_timeouts_are_clamped_to_bounded_range() {
        assert_eq!(
            process::clamped_process_timeout(None),
            Duration::from_millis(DEFAULT_PROCESS_TIMEOUT_MS)
        );
        assert_eq!(
            process::clamped_process_timeout(Some(0)),
            Duration::from_millis(1)
        );
        assert_eq!(
            process::clamped_process_timeout(Some(u64::MAX)),
            Duration::from_millis(MAX_PROCESS_TIMEOUT_MS)
        );
        assert_eq!(
            sockets::clamped_socket_timeout(None),
            Duration::from_millis(DEFAULT_SOCKET_RECV_TIMEOUT_MS)
        );
        assert_eq!(
            sockets::clamped_socket_timeout(Some(0)),
            Duration::from_millis(1)
        );
        assert_eq!(
            sockets::clamped_socket_timeout(Some(u64::MAX)),
            Duration::from_millis(MAX_SOCKET_RECV_TIMEOUT_MS)
        );
    }

    #[cfg(unix)]
    fn is_process_exited(raw_pid: i32) -> bool {
        let Some(pid) = rustix::process::Pid::from_raw(raw_pid) else {
            return true;
        };
        if matches!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH)
        ) {
            return true;
        }
        std::fs::read_to_string(format!("/proc/{raw_pid}/stat"))
            .ok()
            .and_then(|stat| {
                let after_comm = stat.rsplit_once(')')?.1;
                after_comm.split_whitespace().next().map(|s| s == "Z")
            })
            .unwrap_or(false)
    }

    #[cfg(unix)]
    fn wait_for_grandchild_exit(pid_file: &std::path::Path) {
        let raw = std::fs::read_to_string(pid_file).expect("grandchild pid file written");
        let pid: i32 = raw.trim().parse().expect("valid grandchild pid");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !is_process_exited(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "grandchild pid {pid} remained alive after process_run exited"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn process_run_kills_grandchild_holding_pipes_on_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("grandchild.pid");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        rt.block_on(async {
            let mut env = BTreeMap::new();
            env.insert(
                "PID_FILE".to_owned(),
                pid_file.to_string_lossy().into_owned(),
            );
            let started = std::time::Instant::now();
            let res = process_run(ProcessRunSpec {
                program: "sh".to_owned(),
                args: vec![
                    "-c".to_owned(),
                    "sleep 30 & echo $! > \"$PID_FILE.tmp\" && mv \"$PID_FILE.tmp\" \"$PID_FILE\"; echo before; wait"
                        .to_owned(),
                ],
                stdin: None,
                timeout_ms: Some(250),
                cwd: None,
                env,
            })
            .await
            .expect("process_run timed out cleanly");
            assert!(res.timed_out);
            assert_eq!(res.exit_code, -1);
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "timeout with grandchild holding pipes took {:?}",
                started.elapsed()
            );
        });
        #[cfg(unix)]
        wait_for_grandchild_exit(&pid_file);
    }

    #[test]
    fn process_run_drop_kills_grandchild_when_outer_timeout_fires() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("outer-grandchild.pid");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");

        rt.block_on(async {
            let mut env = BTreeMap::new();
            env.insert(
                "PID_FILE".to_owned(),
                pid_file.to_string_lossy().into_owned(),
            );
            let outer = tokio::time::timeout(
                Duration::from_millis(250),
                process_run(ProcessRunSpec {
                    program: "sh".to_owned(),
                    args: vec![
                        "-c".to_owned(),
                        "sleep 30 & echo $! > \"$PID_FILE.tmp\" && mv \"$PID_FILE.tmp\" \"$PID_FILE\"; wait"
                            .to_owned(),
                    ],
                    stdin: None,
                    timeout_ms: Some(5_000),
                    cwd: None,
                    env,
                }),
            )
            .await;
            assert!(outer.is_err(), "outer timeout must cancel process_run");
        });
        #[cfg(unix)]
        wait_for_grandchild_exit(&pid_file);
    }
}
