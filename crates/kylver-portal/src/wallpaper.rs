// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use tokio::sync::Semaphore;
use tracing::{debug, warn};
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use crate::{
    PORTAL_OBJECT_PATH,
    picker_client::{ThumbnailDirGuard, bound_picker_request_id},
    portal_wayland::{PortalWallpaperApplyError, PortalWaylandClient},
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        PortalCallContext, RequestCancelToken, RequestRegistry, validate_owned_object_path,
    },
};

mod bridge;
mod validation;

pub use bridge::{
    DbusWallpaperPreviewClient, WallpaperBridge, WallpaperFuture, WallpaperPreviewClient,
    WallpaperPreviewError, WallpaperPreviewRequest, WaylandWallpaperBridge,
};
pub use validation::{
    MAX_PREVIEW_HEIGHT, MAX_PREVIEW_WIDTH, MAX_WALLPAPER_ALLOC_BYTES, MAX_WALLPAPER_DIM,
    MAX_WALLPAPER_FILE_BYTES, MAX_WALLPAPER_PATH_BYTES, MAX_WALLPAPER_URI_BYTES,
    ValidatedWallpaper, WallpaperValidationError, is_supported_wallpaper_extension, parse_file_uri,
    validate_wallpaper_file,
};

pub const WALLPAPER_VERSION: u32 = 1;
pub const MAX_CONCURRENT_WALLPAPER_DECODES: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperTarget {
    Background = 1,
    Lockscreen = 2,
    Both = 3,
}

impl WallpaperTarget {
    pub fn parse_option(raw: &str) -> Option<Self> {
        match raw {
            "background" => Some(Self::Background),
            "lockscreen" => Some(Self::Lockscreen),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Lockscreen => "lockscreen",
            Self::Both => "both",
        }
    }

    #[must_use]
    pub const fn as_wire(self) -> u32 {
        self as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetWallpaperOptions {
    pub target: WallpaperTarget,
    pub show_preview: bool,
}

impl SetWallpaperOptions {
    pub fn from_portal_options(options: &HashMap<String, OwnedValue>) -> Result<Self, String> {
        let target = match options.get("set-on") {
            Some(val) => {
                let raw = <&str>::try_from(val)
                    .map_err(|_| "option `set-on` must be a string".to_owned())?;
                WallpaperTarget::parse_option(raw)
                    .ok_or_else(|| format!("invalid `set-on` target `{raw}`"))?
            }
            None => WallpaperTarget::Both,
        };
        let show_preview = match options.get("show-preview") {
            Some(val) => bool::try_from(val)
                .map_err(|_| "option `show-preview` must be a boolean".to_owned())?,
            None => false,
        };
        Ok(Self {
            target,
            show_preview,
        })
    }
}

fn write_preview_png(
    preview_root: Option<&std::path::Path>,
    request_id: &str,
    png_bytes: &[u8],
) -> Option<(ThumbnailDirGuard, PathBuf)> {
    let guard_res = match preview_root {
        Some(root) => ThumbnailDirGuard::create_in(root, request_id).map(Some),
        None => ThumbnailDirGuard::create_default(request_id),
    };
    let guard = match guard_res {
        Ok(Some(guard)) => guard,
        Ok(None) => return None,
        Err(err) => {
            warn!(error = %err, "failed to create preview directory for wallpaper portal");
            return None;
        }
    };
    let path = guard.dir().join("preview.png");
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
    {
        Ok(file) => file,
        Err(err) => {
            warn!(error = %err, "failed to create wallpaper preview PNG");
            return None;
        }
    };
    if let Err(err) = file.write_all(png_bytes).and_then(|()| file.flush()) {
        warn!(error = %err, "failed to write wallpaper preview PNG");
        return None;
    }
    Some((guard, path))
}

fn default_pinned_wallpaper_dir() -> Option<PathBuf> {
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(state_home).join("kylver/portal-wallpapers"));
    }
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(data_home).join("kylver/portal-wallpapers"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/state/kylver/portal-wallpapers"))
}

struct WallpaperPreviewMeta {
    filename: String,
    width: u32,
    height: u32,
    preview_png: Option<Vec<u8>>,
}

struct StagedPinnedWallpaper {
    tmp_path: Option<PathBuf>,
    final_path: PathBuf,
    expected_len: u64,
}

impl StagedPinnedWallpaper {
    fn promote(mut self) -> Result<PathBuf, std::io::Error> {
        if let Ok(meta) = fs::symlink_metadata(&self.final_path)
            && meta.file_type().is_file()
            && meta.len() == self.expected_len
        {
            if let Some(tmp_path) = self.tmp_path.take() {
                let _ = fs::remove_file(tmp_path);
            }
            return Ok(self.final_path.clone());
        }
        if let Some(tmp_path) = self.tmp_path.take() {
            fs::rename(&tmp_path, &self.final_path).inspect_err(|_| {
                let _ = fs::remove_file(&tmp_path);
            })?;
        }
        Ok(self.final_path.clone())
    }
}

impl Drop for StagedPinnedWallpaper {
    fn drop(&mut self) {
        if let Some(tmp_path) = self.tmp_path.take() {
            let _ = fs::remove_file(tmp_path);
        }
    }
}

fn stage_validated_wallpaper_bytes(
    pinned_root: Option<&std::path::Path>,
    extension: &str,
    bytes: &[u8],
) -> Result<StagedPinnedWallpaper, std::io::Error> {
    let dir = pinned_root
        .map(std::path::Path::to_path_buf)
        .or_else(default_pinned_wallpaper_dir)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "unable to resolve pinned portal wallpaper directory",
            )
        })?;
    crate::restore_tokens::ensure_private_dir_strict(&dir).map_err(|err| match err {
        crate::restore_tokens::PrivateDirError::Io(io_err) => io_err,
        crate::restore_tokens::PrivateDirError::Symlink(path) => std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("refusing symlink directory {}", path.display()),
        ),
    })?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let ext = match extension {
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" => extension,
        _ => "png",
    };
    let expected_len = bytes.len() as u64;
    let final_path = dir.join(format!("wp-{hash:016x}-{expected_len}.{ext}"));
    if let Ok(meta) = fs::symlink_metadata(&final_path)
        && meta.file_type().is_file()
        && meta.len() == expected_len
    {
        return Ok(StagedPinnedWallpaper {
            tmp_path: None,
            final_path,
            expected_len,
        });
    }
    static PIN_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = PIN_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(".tmp-{}-{seq}-{hash:016x}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp_path)?;
    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(StagedPinnedWallpaper {
        tmp_path: Some(tmp_path),
        final_path,
        expected_len,
    })
}

#[derive(Clone)]
pub struct WallpaperBackend {
    requests: RequestRegistry,
    bridge: Arc<dyn WallpaperBridge>,
    preview: Arc<dyn WallpaperPreviewClient>,
    preview_root: Option<PathBuf>,
    decode_permits: Arc<Semaphore>,
}

impl std::fmt::Debug for WallpaperBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WallpaperBackend").finish_non_exhaustive()
    }
}

impl WallpaperBackend {
    #[must_use]
    pub fn live(
        connection: Connection,
        requests: RequestRegistry,
        wayland: Arc<PortalWaylandClient>,
    ) -> Self {
        Self::with_deps(
            requests,
            Arc::new(WaylandWallpaperBridge::new(wayland)),
            Arc::new(DbusWallpaperPreviewClient::new(connection)),
        )
    }

    #[must_use]
    pub fn with_deps(
        requests: RequestRegistry,
        bridge: Arc<dyn WallpaperBridge>,
        preview: Arc<dyn WallpaperPreviewClient>,
    ) -> Self {
        Self {
            requests,
            bridge,
            preview,
            preview_root: None,
            decode_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_WALLPAPER_DECODES)),
        }
    }

    #[must_use]
    pub fn with_preview_root(mut self, preview_root: PathBuf) -> Self {
        self.preview_root = Some(preview_root);
        self
    }

    pub async fn register(&self, connection: &Connection) -> zbus::Result<()> {
        let iface = WallpaperDbusInterface {
            backend: self.clone(),
        };
        let _ = connection
            .object_server()
            .at(PORTAL_OBJECT_PATH, iface)
            .await?;
        Ok(())
    }

    pub async fn unregister(&self, connection: &Connection) {
        let _ = connection
            .object_server()
            .remove::<WallpaperDbusInterface, _>(PORTAL_OBJECT_PATH)
            .await;
    }

    pub fn clear_connection(&self) {
        self.preview.clear_connection();
    }

    async fn begin_request(
        &self,
        ctx: PortalCallContext<'_>,
        handle: OwnedObjectPath,
    ) -> Result<crate::request::ActiveRequestGuard, crate::request::PortalLifecycleError> {
        match ctx.connection {
            Some(conn) => {
                self.requests
                    .begin_dbus(conn.clone(), handle, ctx.caller_bus_name.map(str::to_owned))
                    .await
            }
            None => self.requests.begin_local(&handle),
        }
    }

    pub async fn set_wallpaper_uri(
        &self,
        ctx: PortalCallContext<'_>,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        uri: String,
        options: HashMap<String, OwnedValue>,
    ) -> u32 {
        let Ok(validated_handle) = validate_owned_object_path(&handle) else {
            return PORTAL_RESPONSE_OTHER;
        };
        let parsed_options = match SetWallpaperOptions::from_portal_options(&options) {
            Ok(opts) => opts,
            Err(err) => {
                debug!(error = %err, "rejected invalid SetWallpaperURI options");
                return PORTAL_RESPONSE_OTHER;
            }
        };
        let path = match parse_file_uri(&uri) {
            Ok(path) => path,
            Err(err) => {
                debug!(error = %err, "rejected invalid SetWallpaperURI URI");
                return PORTAL_RESPONSE_OTHER;
            }
        };
        let Ok(req_guard) = self.begin_request(ctx, validated_handle.clone()).await else {
            return PORTAL_RESPONSE_OTHER;
        };
        let cancel_token = req_guard.cancel_token();
        let response = self
            .execute_set_wallpaper(
                &validated_handle,
                &app_id,
                path,
                parsed_options,
                cancel_token,
            )
            .await;
        req_guard.finish().await;
        response
    }

    async fn execute_set_wallpaper(
        &self,
        handle: &OwnedObjectPath,
        app_id: &str,
        path: PathBuf,
        options: SetWallpaperOptions,
        cancel_token: RequestCancelToken,
    ) -> u32 {
        let show_preview = options.show_preview;
        let _permit = tokio::select! {
            biased;
            () = cancel_token.cancelled() => return PORTAL_RESPONSE_CANCELLED,
            permit = self.decode_permits.acquire() => match permit {
                Ok(p) => p,
                Err(_) => return PORTAL_RESPONSE_OTHER,
            },
        };
        let preview_root = self.preview_root.clone();
        let (staged, pinned_early, preview_meta) = match tokio::task::spawn_blocking(move || {
            let validated = validate_wallpaper_file(&path, show_preview)?;
            let ValidatedWallpaper {
                canonical_path: _,
                filename,
                extension,
                validated_bytes,
                width,
                height,
                preview_png,
            } = validated;
            let staged = stage_validated_wallpaper_bytes(
                preview_root.as_deref(),
                &extension,
                &validated_bytes,
            )
            .map_err(WallpaperValidationError::Io)?;
            drop(validated_bytes);
            let (staged, pinned_early) = if show_preview {
                (Some(staged), None)
            } else {
                let final_path = staged.promote().map_err(WallpaperValidationError::Io)?;
                (None, Some(final_path))
            };
            Ok::<_, WallpaperValidationError>((
                staged,
                pinned_early,
                WallpaperPreviewMeta {
                    filename,
                    width,
                    height,
                    preview_png,
                },
            ))
        })
        .await
        {
            Ok(Ok(res)) => res,
            Ok(Err(err)) => {
                debug!(error = %err, "rejected wallpaper image file");
                return PORTAL_RESPONSE_OTHER;
            }
            Err(err) => {
                warn!(error = %err, "wallpaper validation task panicked");
                return PORTAL_RESPONSE_OTHER;
            }
        };
        drop(_permit);
        if cancel_token.is_cancelled() {
            return PORTAL_RESPONSE_CANCELLED;
        }

        if show_preview {
            let preview_req_id = bound_picker_request_id(handle.as_str());
            let preview_outcome = self
                .confirm_preview(
                    &preview_req_id,
                    app_id,
                    options.target,
                    &preview_meta,
                    &cancel_token,
                )
                .await;
            match preview_outcome {
                PreviewOutcome::Approved => {}
                PreviewOutcome::Cancelled => return PORTAL_RESPONSE_CANCELLED,
                PreviewOutcome::Failed => return PORTAL_RESPONSE_OTHER,
            }
        }
        drop(preview_meta);
        if cancel_token.is_cancelled() {
            return PORTAL_RESPONSE_CANCELLED;
        }

        let pinned_path = match (pinned_early, staged) {
            (Some(path), _) => path,
            (None, Some(staged)) => match staged.promote() {
                Ok(path) => path,
                Err(err) => {
                    warn!(error = %err, "failed to promote staged wallpaper file");
                    return PORTAL_RESPONSE_OTHER;
                }
            },
            (None, None) => return PORTAL_RESPONSE_OTHER,
        };
        let pinned_str = pinned_path.to_string_lossy().into_owned();
        match self
            .bridge
            .apply_wallpaper(
                app_id.to_owned(),
                pinned_str,
                options.target.as_wire(),
                cancel_token,
            )
            .await
        {
            Ok(()) => PORTAL_RESPONSE_SUCCESS,
            Err(PortalWallpaperApplyError::Cancelled) => PORTAL_RESPONSE_CANCELLED,
            Err(err) => {
                debug!(error = %err, "failed to apply wallpaper via compositor bridge");
                PORTAL_RESPONSE_OTHER
            }
        }
    }

    async fn confirm_preview(
        &self,
        request_id: &str,
        app_id: &str,
        target: WallpaperTarget,
        meta: &WallpaperPreviewMeta,
        cancel_token: &RequestCancelToken,
    ) -> PreviewOutcome {
        let preview_file = meta
            .preview_png
            .as_deref()
            .and_then(|bytes| write_preview_png(self.preview_root.as_deref(), request_id, bytes));
        let preview_path = preview_file
            .as_ref()
            .map(|(_, path)| path.to_string_lossy().into_owned());
        let preview_req = WallpaperPreviewRequest {
            filename: meta.filename.clone(),
            preview_path,
            width: meta.width,
            height: meta.height,
        };
        let decision = self
            .preview
            .confirm_wallpaper(
                request_id,
                app_id,
                target.as_str(),
                &preview_req,
                cancel_token,
            )
            .await;
        drop(preview_file);
        if cancel_token.is_cancelled() {
            return PreviewOutcome::Cancelled;
        }
        match decision {
            Ok(true) => PreviewOutcome::Approved,
            Ok(false) => PreviewOutcome::Cancelled,
            Err(err) => {
                debug!(error = %err, "wallpaper preview dialog failed");
                PreviewOutcome::Failed
            }
        }
    }
}

enum PreviewOutcome {
    Approved,
    Cancelled,
    Failed,
}

mod dbus_interface {
    use std::collections::HashMap;

    use zbus::{Connection, message::Header, zvariant::OwnedObjectPath, zvariant::OwnedValue};

    use super::{WALLPAPER_VERSION, WallpaperBackend};

    pub(super) struct WallpaperDbusInterface {
        pub(super) backend: WallpaperBackend,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.Wallpaper")]
    impl WallpaperDbusInterface {
        #[zbus(name = "SetWallpaperURI")]
        #[expect(
            clippy::too_many_arguments,
            reason = "D-Bus method signature mirrors XDG Wallpaper.SetWallpaperURI plus zbus header/connection"
        )]
        pub(super) async fn set_wallpaper_uri(
            &self,
            #[zbus(connection)] conn: &Connection,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            app_id: String,
            parent_window: String,
            uri: String,
            options: HashMap<String, OwnedValue>,
        ) -> u32 {
            let sender = header.sender().map(|s| s.to_string());
            let ctx = crate::request::PortalCallContext {
                connection: Some(conn),
                caller_bus_name: sender.as_deref(),
            };
            self.backend
                .set_wallpaper_uri(ctx, handle, app_id, parent_window, uri, options)
                .await
        }

        #[zbus(property, name = "version")]
        pub(super) fn version(&self) -> u32 {
            WALLPAPER_VERSION
        }
    }
}

use dbus_interface::WallpaperDbusInterface;

#[cfg(test)]
mod tests;
