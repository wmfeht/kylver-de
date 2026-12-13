//! `org.freedesktop.impl.portal.Screenshot` (v2) D-Bus backend for `kylver-portal`.
//!
//! Implements both `Screenshot` (non-interactive one-shot Wayland capture + interactive compositor
//! capture overlay via `kylver-protocol` IPC) and `PickColor` (1×1 pixel sRGB sampling normalized
//! to `(f64, f64, f64)` in `[0.0, 1.0]`).
//!
//! Security & durability invariants:
//! - Every interactive and non-interactive call exports a transient
//!   `org.freedesktop.impl.portal.Request` at `handle` so `Request.Close()` cancels cleanly with
//!   portal response code `1`.
//! - Screenshots are written atomically via `O_CREAT | O_EXCL` (`create_new(true)`, mode `0o600`)
//!   temporary file + `sync_all()` + `rename` inside a `0o700` directory
//!   (`$XDG_CACHE_HOME/kylver/portal-screenshots`, refusing symlinks).
//! - Returned URIs follow RFC 8089 / RFC 3986 percent-encoding (`file://...`) so paths with
//!   spaces, UTF-8 characters, `#`, or `%` are always valid URIs.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    future::Future,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use kylver_protocol::ipc::{
    CaptureAction, CaptureOverlayMode, ControlRequest, ControlResponse, default_socket_path,
    send_request,
};
use thiserror::Error;
use tokio::time::{Instant, sleep};
use tracing::{debug, warn};
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue, Str, Structure, Value},
};

use crate::{
    PORTAL_OBJECT_PATH,
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        RequestCancelToken, RequestRegistry, validate_owned_object_path,
    },
    restore_tokens::{
        PrivateDirError, current_unix_ms, ensure_private_dir_strict, generate_restore_token,
    },
    screencast::LiveScreenCastMediaBackend,
    wayland_capture::{CaptureTarget, CapturedImage},
};

/// Interface version advertised on `org.freedesktop.impl.portal.Screenshot`.
pub const SCREENSHOT_VERSION: u32 = 2;

/// Maximum wait duration for an interactive compositor screenshot overlay capture (`120 s`).
pub const INTERACTIVE_SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(120);

/// Polling interval while waiting for the compositor capture overlay to save a new screenshot.
const INTERACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// Errors returned by screenshot capture, atomic PNG storage, URI formatting, or color picking.
#[derive(Debug, Error)]
pub enum ScreenshotError {
    /// Target screenshot path must be absolute to form a valid RFC 8089 `file://` URI.
    #[error("screenshot path is not absolute: {0}")]
    RelativePath(PathBuf),
    /// Refused to write through a symlinked screenshot directory or file.
    #[error("refusing symlink path for portal screenshot: {0}")]
    SymlinkRefused(PathBuf),
    /// Filesystem I/O error while creating the cache directory or writing PNG bytes.
    #[error("screenshot filesystem I/O error: {0}")]
    Io(#[from] io::Error),
    /// Underlying Wayland capture or PNG encoding failed.
    #[error("screenshot capture failed: {0}")]
    Capture(String),
    /// Compositor IPC request failed or timed out.
    #[error("compositor IPC screenshot request failed: {0}")]
    Ipc(String),
    /// Operation was cancelled by `org.freedesktop.impl.portal.Request.Close()`.
    #[error("screenshot request cancelled")]
    Cancelled,
}

/// Converts an 8-bit per-channel sRGB triple `(r, g, b)` into normalized portal `(f64, f64, f64)`
/// coordinates in `[0.0, 1.0]`.
#[must_use]
pub fn rgb8_to_portal_srgb(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    (
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
    )
}

/// Samples a single 1×1 pixel `(r, g, b)` at `(x, y)` from a tightly-packed `RGBA8`
/// [`CapturedImage`], returning `None` when coordinates fall outside image bounds.
#[must_use]
pub fn sample_pixel_rgb8(image: &CapturedImage, x: u32, y: u32) -> Option<(u8, u8, u8)> {
    if x >= image.width || y >= image.height {
        return None;
    }
    let idx = (y as usize)
        .checked_mul(image.width as usize)?
        .checked_add(x as usize)?
        .checked_mul(4)?;
    let r = *image.rgba8.get(idx)?;
    let g = *image.rgba8.get(idx + 1)?;
    let b = *image.rgba8.get(idx + 2)?;
    Some((r, g, b))
}

/// Formats an absolute Unix filesystem path into an RFC 8089 / RFC 3986 percent-encoded
/// `file://` URI.
///
/// Preserves RFC 3986 unreserved characters (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`) and `/` path
/// separators while percent-encoding spaces (`%20`), `#` (`%23`), `%` (`%25`), `?` (`%3F`), and
/// raw UTF-8 / non-ASCII bytes.
///
/// # Errors
/// Returns [`ScreenshotError::RelativePath`] if `path` is not absolute.
pub fn path_to_file_uri(path: &Path) -> Result<String, ScreenshotError> {
    if !path.is_absolute() {
        return Err(ScreenshotError::RelativePath(path.to_path_buf()));
    }
    let raw = path.as_os_str().as_bytes();
    let mut uri = String::with_capacity("file://".len() + raw.len() + 16);
    uri.push_str("file://");

    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &byte in raw {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            uri.push(char::from(byte));
        } else {
            uri.push('%');
            uri.push(char::from(HEX[usize::from(byte >> 4)]));
            uri.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    Ok(uri)
}

/// Resolves the default portal screenshot cache directory:
/// `$XDG_CACHE_HOME/kylver/portal-screenshots`, falling back to
/// `$HOME/.cache/kylver/portal-screenshots`.
#[must_use]
pub fn default_screenshots_dir() -> Option<PathBuf> {
    if let Some(cache_home) = std::env::var_os("XDG_CACHE_HOME")
        && !cache_home.is_empty()
    {
        return Some(
            PathBuf::from(cache_home)
                .join("kylver")
                .join("portal-screenshots"),
        );
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".cache")
                .join("kylver")
                .join("portal-screenshots")
        })
}

/// Atomically writes `png_bytes` to a newly created `0o600` file inside `dir` (creating `dir`
/// with mode `0o700` and refusing symlinks).
///
/// Uses `OpenOptions::new().write(true).create_new(true).mode(0o600)` on a temporary file, calls
/// `sync_all()`, and atomically renames to `screenshot-<unix_ms>-<rand8>.png`.
///
/// # Errors
/// Returns [`ScreenshotError::SymlinkRefused`] or [`ScreenshotError::Io`] on failure.
pub fn write_png_atomic(dir: &Path, png_bytes: &[u8]) -> Result<PathBuf, ScreenshotError> {
    ensure_private_dir_no_symlink(dir)?;

    let ts = current_unix_ms();
    let rand_full =
        generate_restore_token().unwrap_or_else(|_| format!("{:08x}", std::process::id()));
    let rand_short: String = rand_full.chars().filter(|c| *c != '-').take(8).collect();
    let final_path = dir.join(format!("screenshot-{ts}-{rand_short}.png"));
    let tmp_path = dir.join(format!(
        ".screenshot-{}-{ts}-{rand_short}.tmp",
        std::process::id()
    ));

    if let Ok(meta) = fs::symlink_metadata(&final_path)
        && meta.file_type().is_symlink()
    {
        return Err(ScreenshotError::SymlinkRefused(final_path));
    }

    let write_res = (|| -> Result<(), ScreenshotError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(png_bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, &final_path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(final_path)
}

fn ensure_private_dir_no_symlink(dir: &Path) -> Result<(), ScreenshotError> {
    ensure_private_dir_strict(dir).map_err(|err| match err {
        PrivateDirError::Symlink(path) => ScreenshotError::SymlinkRefused(path),
        PrivateDirError::Io(io_err) => ScreenshotError::Io(io_err),
    })
}

/// Boxed future alias returned by [`ScreenshotProvider`] implementations.
pub type ScreenshotFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ScreenshotError>> + Send + 'a>>;

/// Backend provider executing non-interactive snapshots, interactive compositor captures, and
/// 1×1 color sampling for [`ScreenshotBackend`].
pub trait ScreenshotProvider: Send + Sync {
    /// Captures a full-output one-shot snapshot when `interactive == false`.
    fn capture_noninteractive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, CapturedImage>;

    /// Triggers the interactive compositor capture overlay (`CaptureAction::Overlay { mode:
    /// Some(Screenshot) }`) and awaits the resulting saved PNG path or cancellation.
    fn capture_interactive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, PathBuf>;

    /// Samples a single 8-bit sRGB pixel `(r, g, b)` for `Screenshot.PickColor`.
    fn pick_color_rgb8<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, (u8, u8, u8)>;
}

/// Live [`ScreenshotProvider`] backed by [`LiveScreenCastMediaBackend`]'s `WaylandCaptureClient`
/// and `kylver-protocol` compositor control IPC.
pub struct LiveScreenshotProvider {
    media: Arc<LiveScreenCastMediaBackend>,
    socket_path: PathBuf,
}

impl LiveScreenshotProvider {
    /// Creates a live provider using `media` for Wayland snapshots and `kylver`'s default Unix
    /// control socket path for interactive overlay requests.
    #[must_use]
    pub fn new(media: Arc<LiveScreenCastMediaBackend>) -> Self {
        Self {
            media,
            socket_path: default_socket_path(),
        }
    }

    /// Creates a live provider targeting an explicit compositor control socket path.
    #[must_use]
    pub fn with_socket_path(media: Arc<LiveScreenCastMediaBackend>, socket_path: PathBuf) -> Self {
        Self { media, socket_path }
    }
}

impl ScreenshotProvider for LiveScreenshotProvider {
    fn capture_noninteractive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, CapturedImage> {
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }
            let wl = self
                .media
                .ensure_wayland()
                .map_err(|err| ScreenshotError::Capture(err.to_string()))?;
            let target_output = resolve_primary_or_focused_output(&wl, &self.socket_path).await?;
            tokio::select! {
                biased;
                () = cancel_token.cancelled() => Err(ScreenshotError::Cancelled),
                res = wl.capture_snapshot(CaptureTarget::Output(target_output), false) => {
                    res.map_err(|err| ScreenshotError::Capture(err.to_string()))
                }
            }
        })
    }

    fn capture_interactive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, PathBuf> {
        let socket_path = self.socket_path.clone();
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }

            // Record any previously saved screenshot path so we only accept a freshly saved image.
            let prior_path = query_last_screenshot_path(&socket_path).await;

            let overlay_req = ControlRequest::Capture {
                action: CaptureAction::Overlay {
                    mode: Some(CaptureOverlayMode::Screenshot),
                },
            };
            let overlay_resp = send_ipc_async(socket_path.clone(), overlay_req).await?;
            if let Some(direct_path) = extract_screenshot_path_from_response(&overlay_resp)
                && Some(&direct_path) != prior_path.as_ref()
            {
                return Ok(direct_path);
            }

            let deadline = Instant::now() + INTERACTIVE_SCREENSHOT_TIMEOUT;
            loop {
                if cancel_token.is_cancelled() {
                    return Err(ScreenshotError::Cancelled);
                }
                if Instant::now() >= deadline {
                    return Err(ScreenshotError::Ipc(
                        "interactive screenshot overlay timed out".to_owned(),
                    ));
                }

                tokio::select! {
                    biased;
                    () = cancel_token.cancelled() => return Err(ScreenshotError::Cancelled),
                    () = sleep(INTERACTIVE_POLL_INTERVAL) => {}
                }

                if let Some(latest) = query_last_screenshot_path(&socket_path).await
                    && Some(&latest) != prior_path.as_ref()
                    && latest.is_file()
                {
                    return Ok(latest);
                }
            }
        })
    }

    fn pick_color_rgb8<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, (u8, u8, u8)> {
        let socket_path = self.socket_path.clone();
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }

            // Try compositor interactive color-pick coordinate or direct RGB response first, then
            // sample 1x1 pixel from the active output snapshot.
            let wl = self
                .media
                .ensure_wayland()
                .map_err(|err| ScreenshotError::Capture(err.to_string()))?;
            let target_output = resolve_primary_or_focused_output(&wl, &socket_path).await?;
            let sample_coord = query_compositor_pick_point(&socket_path).await;

            let image = tokio::select! {
                biased;
                () = cancel_token.cancelled() => return Err(ScreenshotError::Cancelled),
                res = wl.capture_snapshot(CaptureTarget::Output(target_output), false) => {
                    res.map_err(|err| ScreenshotError::Capture(err.to_string()))?
                }
            };

            let (px, py) = sample_coord.unwrap_or((image.width / 2, image.height / 2));
            let clamped_x = px.min(image.width.saturating_sub(1));
            let clamped_y = py.min(image.height.saturating_sub(1));
            sample_pixel_rgb8(&image, clamped_x, clamped_y).ok_or_else(|| {
                ScreenshotError::Capture("failed to sample pixel from output snapshot".to_owned())
            })
        })
    }
}

async fn send_ipc_async(
    socket_path: PathBuf,
    req: ControlRequest,
) -> Result<ControlResponse, ScreenshotError> {
    let resp = tokio::task::spawn_blocking(move || send_request(&socket_path, &req))
        .await
        .map_err(|err| ScreenshotError::Ipc(err.to_string()))?
        .map_err(|err| ScreenshotError::Ipc(err.to_string()))?;
    match resp {
        ControlResponse::Ok { .. } => Ok(resp),
        ControlResponse::Err { message } => Err(ScreenshotError::Ipc(message)),
    }
}

async fn query_last_screenshot_path(socket_path: &Path) -> Option<PathBuf> {
    let req = ControlRequest::Capture {
        action: CaptureAction::Status,
    };
    let resp = send_ipc_async(socket_path.to_path_buf(), req).await.ok()?;
    extract_screenshot_path_from_response(&resp)
}

fn extract_screenshot_path_from_response(resp: &ControlResponse) -> Option<PathBuf> {
    let ControlResponse::Ok {
        data: Some(data), ..
    } = resp
    else {
        return None;
    };
    let raw = data
        .get("last_screenshot_path")
        .or_else(|| data.get("path"))
        .and_then(serde_json::Value::as_str)?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
}

async fn query_compositor_pick_point(socket_path: &Path) -> Option<(u32, u32)> {
    let resp = send_ipc_async(socket_path.to_path_buf(), ControlRequest::Status)
        .await
        .ok()?;
    let ControlResponse::Ok {
        data: Some(data), ..
    } = resp
    else {
        return None;
    };
    let x = data
        .get("pointer_x")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())?;
    let y = data
        .get("pointer_y")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())?;
    Some((x, y))
}

/// Extracts the focused output connector name from a compositor `ControlRequest::Status` JSON
/// payload, checking the canonical `CompositorSnapshot.outputs` array (`item["focused"] == true`
/// → `item["name"]`) first and falling back to a flat `"focused_output"` string field.
#[must_use]
pub fn extract_focused_output_name(data: &serde_json::Value) -> Option<&str> {
    if let Some(outputs) = data.get("outputs").and_then(serde_json::Value::as_array)
        && let Some(name) = outputs.iter().find_map(|item| {
            let focused = item
                .get("focused")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if focused {
                item.get("name")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
            } else {
                None
            }
        })
    {
        return Some(name);
    }
    data.get("focused_output")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
}

async fn resolve_primary_or_focused_output(
    wl: &crate::wayland_capture::WaylandCaptureClient,
    socket_path: &Path,
) -> Result<String, ScreenshotError> {
    let outputs = wl.outputs();
    if outputs.is_empty() {
        return Err(ScreenshotError::Capture(
            "no connected Wayland outputs available for screenshot".to_owned(),
        ));
    }

    if let Ok(ControlResponse::Ok {
        data: Some(data), ..
    }) = send_ipc_async(socket_path.to_path_buf(), ControlRequest::Status).await
        && let Some(focused) = extract_focused_output_name(&data)
        && outputs.iter().any(|o| o.connector_name == focused)
    {
        return Ok(focused.to_owned());
    }

    outputs
        .into_iter()
        .find(|o| !o.connector_name.is_empty())
        .map(|o| o.connector_name)
        .ok_or_else(|| {
            ScreenshotError::Capture("connected output had empty connector name".to_owned())
        })
}

/// Shared state controller and D-Bus registrar for `org.freedesktop.impl.portal.Screenshot` v2.
#[derive(Clone)]
pub struct ScreenshotBackend {
    requests: RequestRegistry,
    provider: Arc<dyn ScreenshotProvider>,
    screenshots_dir_override: Option<PathBuf>,
}

impl ScreenshotBackend {
    /// Creates a production [`ScreenshotBackend`] backed by Wayland capture and compositor IPC.
    #[must_use]
    pub fn live(requests: RequestRegistry, media: Arc<LiveScreenCastMediaBackend>) -> Self {
        Self {
            requests,
            provider: Arc::new(LiveScreenshotProvider::new(media)),
            screenshots_dir_override: None,
        }
    }

    /// Creates a [`ScreenshotBackend`] with an injected [`ScreenshotProvider`] (for offline tests).
    #[must_use]
    pub fn with_provider(requests: RequestRegistry, provider: Arc<dyn ScreenshotProvider>) -> Self {
        Self {
            requests,
            provider,
            screenshots_dir_override: None,
        }
    }

    /// Overrides the output directory used for non-interactive PNG screenshots.
    #[must_use]
    pub fn with_screenshots_dir(mut self, dir: PathBuf) -> Self {
        self.screenshots_dir_override = Some(dir);
        self
    }

    /// Registers `org.freedesktop.impl.portal.Screenshot` at [`PORTAL_OBJECT_PATH`] on
    /// `connection`.
    ///
    /// # Errors
    /// Returns [`zbus::Error`] if exporting the interface fails.
    pub async fn register(&self, connection: &Connection) -> zbus::Result<()> {
        let iface = ScreenshotDbusInterface {
            backend: self.clone(),
        };
        let _ = connection
            .object_server()
            .at(PORTAL_OBJECT_PATH, iface)
            .await?;
        Ok(())
    }

    /// Handles `org.freedesktop.impl.portal.Screenshot.Screenshot`.
    pub async fn screenshot(
        &self,
        connection: Option<&Connection>,
        caller_bus_name: Option<&str>,
        handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let Ok(validated_handle) = validate_owned_object_path(&handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let interactive = match options.get("interactive") {
            Some(val) => match bool::try_from(val) {
                Ok(b) => b,
                Err(_) => return (PORTAL_RESPONSE_OTHER, HashMap::new()),
            },
            None => false,
        };

        let req_guard = match connection {
            Some(conn) => {
                self.requests
                    .begin_dbus(
                        conn.clone(),
                        validated_handle,
                        caller_bus_name.map(str::to_owned),
                    )
                    .await
            }
            None => self.requests.begin_local(&validated_handle),
        };
        let Ok(req_guard) = req_guard else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let cancel_token = req_guard.cancel_token();

        let saved_path_res = if interactive {
            self.provider.capture_interactive(cancel_token).await
        } else {
            self.capture_and_save_noninteractive(cancel_token).await
        };

        req_guard.finish().await;

        match saved_path_res {
            Ok(path) => match path_to_file_uri(&path) {
                Ok(uri) => {
                    let mut out = HashMap::with_capacity(1);
                    out.insert("uri".to_owned(), OwnedValue::from(Str::from(uri)));
                    (PORTAL_RESPONSE_SUCCESS, out)
                }
                Err(err) => {
                    warn!(error = %err, "failed to format screenshot file:// URI");
                    (PORTAL_RESPONSE_OTHER, HashMap::new())
                }
            },
            Err(ScreenshotError::Cancelled) => (PORTAL_RESPONSE_CANCELLED, HashMap::new()),
            Err(err) => {
                debug!(interactive, error = %err, "Screenshot request failed");
                (PORTAL_RESPONSE_OTHER, HashMap::new())
            }
        }
    }

    /// Handles `org.freedesktop.impl.portal.Screenshot.PickColor`.
    pub async fn pick_color(
        &self,
        connection: Option<&Connection>,
        caller_bus_name: Option<&str>,
        handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let Ok(validated_handle) = validate_owned_object_path(&handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };

        let req_guard = match connection {
            Some(conn) => {
                self.requests
                    .begin_dbus(
                        conn.clone(),
                        validated_handle,
                        caller_bus_name.map(str::to_owned),
                    )
                    .await
            }
            None => self.requests.begin_local(&validated_handle),
        };
        let Ok(req_guard) = req_guard else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let cancel_token = req_guard.cancel_token();

        let color_res = self.provider.pick_color_rgb8(cancel_token).await;
        req_guard.finish().await;

        match color_res {
            Ok((r, g, b)) => {
                let srgb = rgb8_to_portal_srgb(r, g, b);
                let Ok(val) = OwnedValue::try_from(Value::Structure(Structure::from(srgb))) else {
                    return (PORTAL_RESPONSE_OTHER, HashMap::new());
                };
                let mut out = HashMap::with_capacity(1);
                out.insert("color".to_owned(), val);
                (PORTAL_RESPONSE_SUCCESS, out)
            }
            Err(ScreenshotError::Cancelled) => (PORTAL_RESPONSE_CANCELLED, HashMap::new()),
            Err(err) => {
                debug!(error = %err, "PickColor request failed");
                (PORTAL_RESPONSE_OTHER, HashMap::new())
            }
        }
    }

    async fn capture_and_save_noninteractive(
        &self,
        cancel_token: RequestCancelToken,
    ) -> Result<PathBuf, ScreenshotError> {
        let image = self
            .provider
            .capture_noninteractive(cancel_token.clone())
            .await?;
        if cancel_token.is_cancelled() {
            return Err(ScreenshotError::Cancelled);
        }
        let dir = self
            .screenshots_dir_override
            .clone()
            .or_else(default_screenshots_dir)
            .ok_or_else(|| {
                ScreenshotError::Io(io::Error::new(
                    io::ErrorKind::NotFound,
                    "neither XDG_CACHE_HOME nor HOME is set",
                ))
            })?;
        tokio::task::spawn_blocking(move || {
            let png_bytes = image
                .encode_png()
                .map_err(|err| ScreenshotError::Capture(err.to_string()))?;
            write_png_atomic(&dir, &png_bytes)
        })
        .await
        .map_err(|err| ScreenshotError::Capture(err.to_string()))?
    }
}

mod dbus_interface {
    use std::collections::HashMap;

    use zbus::{
        Connection,
        message::Header,
        zvariant::{OwnedObjectPath, OwnedValue},
    };

    use super::{SCREENSHOT_VERSION, ScreenshotBackend};

    pub(super) struct ScreenshotDbusInterface {
        pub(super) backend: ScreenshotBackend,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.Screenshot")]
    impl ScreenshotDbusInterface {
        #[zbus(name = "Screenshot")]
        pub(super) async fn screenshot(
            &self,
            #[zbus(connection)] conn: &Connection,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            app_id: String,
            parent_window: String,
            options: HashMap<String, OwnedValue>,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            self.backend
                .screenshot(
                    Some(conn),
                    sender.as_deref(),
                    handle,
                    app_id,
                    parent_window,
                    options,
                )
                .await
        }

        #[zbus(name = "PickColor")]
        pub(super) async fn pick_color(
            &self,
            #[zbus(connection)] conn: &Connection,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            app_id: String,
            parent_window: String,
            options: HashMap<String, OwnedValue>,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            self.backend
                .pick_color(
                    Some(conn),
                    sender.as_deref(),
                    handle,
                    app_id,
                    parent_window,
                    options,
                )
                .await
        }

        #[zbus(property, name = "version")]
        pub(super) fn version(&self) -> u32 {
            SCREENSHOT_VERSION
        }
    }
}

use dbus_interface::ScreenshotDbusInterface;

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;
    use crate::request::validate_object_path;

    static SHOT_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(tag: &str) -> Self {
            let seq = SHOT_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kylver-portal-shot-test-{}-{}-{seq}",
                std::process::id(),
                tag
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct MockScreenshotProvider {
        interactive_delay: Duration,
        interactive_path: PathBuf,
        sample_rgb: (u8, u8, u8),
    }

    impl ScreenshotProvider for MockScreenshotProvider {
        fn capture_noninteractive<'a>(
            &'a self,
            cancel_token: RequestCancelToken,
        ) -> ScreenshotFuture<'a, CapturedImage> {
            Box::pin(async move {
                if cancel_token.is_cancelled() {
                    return Err(ScreenshotError::Cancelled);
                }
                CapturedImage::new(
                    2,
                    2,
                    vec![
                        255, 0, 0, 255, // (0, 0) red
                        0, 255, 0, 255, // (1, 0) green
                        0, 0, 255, 255, // (0, 1) blue
                        51, 102, 153, 255, // (1, 1) slate
                    ],
                )
                .map_err(|err| ScreenshotError::Capture(err.to_string()))
            })
        }

        fn capture_interactive<'a>(
            &'a self,
            cancel_token: RequestCancelToken,
        ) -> ScreenshotFuture<'a, PathBuf> {
            let delay = self.interactive_delay;
            let path = self.interactive_path.clone();
            Box::pin(async move {
                tokio::select! {
                    biased;
                    () = cancel_token.cancelled() => Err(ScreenshotError::Cancelled),
                    () = sleep(delay) => Ok(path),
                }
            })
        }

        fn pick_color_rgb8<'a>(
            &'a self,
            cancel_token: RequestCancelToken,
        ) -> ScreenshotFuture<'a, (u8, u8, u8)> {
            let rgb = self.sample_rgb;
            Box::pin(async move {
                if cancel_token.is_cancelled() {
                    return Err(ScreenshotError::Cancelled);
                }
                Ok(rgb)
            })
        }
    }

    #[test]
    fn encodes_rfc8089_file_uris_with_spaces_utf8_hash_and_percent() {
        let uri = path_to_file_uri(Path::new("/home/user/My Shots/100% #1 café.png"))
            .expect("valid absolute path");
        assert_eq!(
            uri,
            "file:///home/user/My%20Shots/100%25%20%231%20caf%C3%A9.png"
        );
        assert!(path_to_file_uri(Path::new("relative/shot.png")).is_err());
    }

    #[test]
    fn converts_rgb8_to_portal_srgb_and_samples_pixels() {
        assert_eq!(rgb8_to_portal_srgb(0, 0, 0), (0.0, 0.0, 0.0));
        assert_eq!(rgb8_to_portal_srgb(255, 255, 255), (1.0, 1.0, 1.0));
        let (r, g, b) = rgb8_to_portal_srgb(51, 102, 204);
        assert!((r - 0.2).abs() < 1e-12);
        assert!((g - 0.4).abs() < 1e-12);
        assert!((b - 0.8).abs() < 1e-12);

        let img = CapturedImage::new(
            2,
            2,
            vec![
                10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
            ],
        )
        .expect("img");
        assert_eq!(sample_pixel_rgb8(&img, 0, 0), Some((10, 20, 30)));
        assert_eq!(sample_pixel_rgb8(&img, 1, 0), Some((40, 50, 60)));
        assert_eq!(sample_pixel_rgb8(&img, 1, 1), Some((100, 110, 120)));
        assert_eq!(sample_pixel_rgb8(&img, 2, 0), None);
    }

    #[tokio::test]
    async fn noninteractive_screenshot_writes_atomic_0600_png_and_returns_file_uri() {
        let temp = TestDir::new("atomic-png");
        let shot_dir = temp.path.join("portal-screenshots");
        let req_reg = RequestRegistry::new();
        let provider = Arc::new(MockScreenshotProvider {
            interactive_delay: Duration::from_millis(10),
            interactive_path: temp.path.join("interactive.png"),
            sample_rgb: (51, 102, 204),
        });
        let backend = ScreenshotBackend::with_provider(req_reg, provider)
            .with_screenshots_dir(shot_dir.clone());

        let handle = validate_object_path("/org/freedesktop/portal/desktop/request/1/shot1")
            .expect("handle");
        let (code, res) = backend
            .screenshot(
                None,
                None,
                handle,
                "org.example.App".to_owned(),
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

        let uri: &str = res.get("uri").expect("uri").try_into().expect("uri str");
        assert!(uri.starts_with("file://"));
        assert!(uri.ends_with(".png"));

        let saved_path = PathBuf::from(uri.trim_start_matches("file://"));
        assert!(saved_path.is_file());
        let dir_mode = fs::metadata(&shot_dir)
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = fs::metadata(&saved_path)
            .expect("file meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);

        let bytes = fs::read(&saved_path).expect("read png");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[tokio::test]
    async fn interactive_screenshot_cancel_returns_code_1_and_pick_color_returns_srgb() {
        let temp = TestDir::new("interactive-and-color");
        let req_reg = RequestRegistry::new();
        let provider = Arc::new(MockScreenshotProvider {
            interactive_delay: Duration::from_secs(10),
            interactive_path: temp.path.join("never.png"),
            sample_rgb: (255, 0, 128),
        });
        let backend = ScreenshotBackend::with_provider(req_reg.clone(), provider);

        // Interactive screenshot cancelled via Request.Close() -> code 1.
        let h_cancel =
            validate_object_path("/org/freedesktop/portal/desktop/request/1/ic").expect("handle");
        let req_bg = req_reg.clone();
        let h_str = h_cancel.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = req_bg.cancel_by_path(&h_str);
        });
        let mut opts = HashMap::new();
        opts.insert("interactive".to_owned(), OwnedValue::from(true));
        let (code, res) = backend
            .screenshot(
                None,
                None,
                h_cancel,
                "org.example.App".to_owned(),
                String::new(),
                opts,
            )
            .await;
        assert_eq!(code, PORTAL_RESPONSE_CANCELLED);
        assert!(res.is_empty());

        // PickColor returns normalized (f64, f64, f64).
        let h_color =
            validate_object_path("/org/freedesktop/portal/desktop/request/1/pc").expect("handle");
        let (c_code, c_res) = backend
            .pick_color(
                None,
                None,
                h_color,
                "org.example.App".to_owned(),
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(c_code, PORTAL_RESPONSE_SUCCESS);
        let color: (f64, f64, f64) = c_res
            .get("color")
            .expect("color")
            .clone()
            .try_into()
            .expect("color (ddd)");
        assert!((color.0 - 1.0).abs() < 1e-12);
        assert!((color.1 - 0.0).abs() < 1e-12);
        assert!((color.2 - (128.0 / 255.0)).abs() < 1e-12);
    }

    #[test]
    fn dbus_interface_exposes_screenshot_v2_contract_and_refuses_symlinks() {
        use zbus::object_server::Interface;

        // Focused output extraction supports real CompositorSnapshot outputs array + flat fallback.
        let snapshot_json = serde_json::json!({
            "outputs": [
                { "name": "DP-1", "focused": false },
                { "name": "HDMI-A-1", "focused": true }
            ]
        });
        assert_eq!(
            extract_focused_output_name(&snapshot_json),
            Some("HDMI-A-1")
        );
        let fallback_json = serde_json::json!({ "focused_output": "eDP-1" });
        assert_eq!(extract_focused_output_name(&fallback_json), Some("eDP-1"));

        let temp = TestDir::new("symlink-shot");
        let real_dir = temp.path.join("real");
        fs::create_dir_all(&real_dir).expect("create real dir");
        let link_dir = temp.path.join("link-shots");
        std::os::unix::fs::symlink(&real_dir, &link_dir).expect("symlink dir");
        assert!(matches!(
            write_png_atomic(&link_dir, b"\x89PNG\r\n\x1a\n"),
            Err(ScreenshotError::SymlinkRefused(_))
        ));

        let provider = Arc::new(MockScreenshotProvider {
            interactive_delay: Duration::ZERO,
            interactive_path: temp.path.join("out.png"),
            sample_rgb: (0, 0, 0),
        });
        let iface = ScreenshotDbusInterface {
            backend: ScreenshotBackend::with_provider(RequestRegistry::new(), provider),
        };
        assert_eq!(
            ScreenshotDbusInterface::name(),
            crate::PORTAL_SCREENSHOT_INTERFACE
        );
        assert_eq!(iface.version(), SCREENSHOT_VERSION);
        let mut xml = String::new();
        iface.introspect_to_writer(&mut xml, 0);
        assert!(xml.contains("Screenshot"), "missing Screenshot: {xml}");
        assert!(xml.contains("PickColor"), "missing PickColor: {xml}");
        assert!(
            xml.contains("name=\"version\" type=\"u\" access=\"read\""),
            "missing version property: {xml}"
        );
    }
}
