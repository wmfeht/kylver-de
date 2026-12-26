// SPDX-License-Identifier: MIT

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

use thiserror::Error;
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
    wayland_capture::CapturedImage,
};

pub const SCREENSHOT_VERSION: u32 = 2;

pub const INTERACTIVE_SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(120);

const INTERACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Debug, Error)]
pub enum ScreenshotError {
    #[error("screenshot path is not absolute: {0}")]
    RelativePath(PathBuf),
    #[error("refusing symlink path for portal screenshot: {0}")]
    SymlinkRefused(PathBuf),
    #[error("screenshot filesystem I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("screenshot capture failed: {0}")]
    Capture(String),
    #[error("compositor IPC screenshot request failed: {0}")]
    Ipc(String),
    #[error("screenshot request cancelled")]
    Cancelled,
}

#[must_use]
pub fn rgb8_to_portal_srgb(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    (
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
    )
}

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

pub type ScreenshotFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ScreenshotError>> + Send + 'a>>;

pub trait ScreenshotProvider: Send + Sync {
    fn capture_noninteractive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, CapturedImage>;

    fn capture_interactive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, PathBuf>;

    fn pick_color_rgb8<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, (u8, u8, u8)>;
}

mod live;
pub use live::{LiveScreenshotProvider, extract_focused_output_name};

#[derive(Clone)]
pub struct ScreenshotBackend {
    requests: RequestRegistry,
    provider: Arc<dyn ScreenshotProvider>,
    screenshots_dir_override: Option<PathBuf>,
}

impl ScreenshotBackend {
    #[must_use]
    pub fn live(requests: RequestRegistry, media: Arc<LiveScreenCastMediaBackend>) -> Self {
        Self {
            requests,
            provider: Arc::new(LiveScreenshotProvider::new(media)),
            screenshots_dir_override: None,
        }
    }

    #[must_use]
    pub fn with_provider(requests: RequestRegistry, provider: Arc<dyn ScreenshotProvider>) -> Self {
        Self {
            requests,
            provider,
            screenshots_dir_override: None,
        }
    }

    #[must_use]
    pub fn with_screenshots_dir(mut self, dir: PathBuf) -> Self {
        self.screenshots_dir_override = Some(dir);
        self
    }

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

    async fn begin_request(
        &self,
        connection: Option<&Connection>,
        caller_bus_name: Option<&str>,
        validated_handle: OwnedObjectPath,
    ) -> Result<crate::request::ActiveRequestGuard, crate::request::PortalLifecycleError> {
        match connection {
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
        }
    }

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
        let Ok(interactive) = options.get("interactive").map_or(Ok(false), bool::try_from) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };

        let Ok(req_guard) = self
            .begin_request(connection, caller_bus_name, validated_handle)
            .await
        else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let cancel_token = req_guard.cancel_token();

        let saved_path_res = if interactive {
            self.provider.capture_interactive(cancel_token).await
        } else {
            self.capture_and_save_noninteractive(cancel_token).await
        };

        req_guard.finish().await;

        Self::screenshot_response(saved_path_res, interactive)
    }

    fn screenshot_response(
        saved_path_res: Result<PathBuf, ScreenshotError>,
        interactive: bool,
    ) -> (u32, HashMap<String, OwnedValue>) {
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

        let Ok(req_guard) = self
            .begin_request(connection, caller_bus_name, validated_handle)
            .await
        else {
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
mod tests;
