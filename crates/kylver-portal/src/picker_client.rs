//! Typed D-Bus client for `org.kylver.Shell.PortalPicker` and bounded `320×180` PNG thumbnail
//! preparation for interactive ScreenCast source selection.
//!
//! Wire signatures and JSON schemas match `crates/kylver-services/src/portal_picker.rs` 1:1:
//! - Bus name: [`PORTAL_PICKER_BUS_NAME`] (`org.kylver.Shell.PortalPicker`)
//! - Object path: [`PORTAL_PICKER_OBJECT_PATH`] (`/org/kylver/Shell/PortalPicker`)
//! - Interface: [`PORTAL_PICKER_INTERFACE`] (`org.kylver.Shell.PortalPicker`)
//! - Methods:
//!   - `PickSources(request_id, app_id, options_json, candidates_json) -> (bool, String, bool)`
//!   - `CancelPick(request_id) -> ()`
//!
//! Temporary thumbnails are written with mode `0o600` inside a `0o700` per-request directory under
//! `$XDG_RUNTIME_DIR/kylver-portal-thumbs/<sanitized_request_id>/` (refusing symlinks) within a
//! strict [`THUMBNAIL_BUDGET`] (`250 ms`) wall-clock budget and removed via [`ThumbnailDirGuard`]
//! as soon as `PickSources` settles or cancels.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    collections::HashSet,
    fs::{self, DirBuilder, OpenOptions},
    future::Future,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};

use futures_util::future::join_all;
use rustix::{
    fs::{Mode, OFlags, fchmod, open as rustix_open},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::time::{Instant, timeout_at};
use tracing::{debug, warn};
use zbus::{Connection, Proxy, proxy::CacheProperties};

use crate::{
    request::RequestCancelToken,
    restore_tokens::{PrivateDirError, ensure_private_dir_strict},
    wayland_capture::{
        CaptureCatalog, CaptureError, CaptureTarget, CapturedImage, OutputCatalogEntry,
        ToplevelCatalogEntry, WaylandCaptureClient,
    },
};

/// Well-known session D-Bus name owned by `kylver-shell` for ScreenCast source picking.
pub const PORTAL_PICKER_BUS_NAME: &str = "org.kylver.Shell.PortalPicker";

/// Session D-Bus object path exported by `kylver-shell` for ScreenCast source picking.
pub const PORTAL_PICKER_OBJECT_PATH: &str = "/org/kylver/Shell/PortalPicker";

/// Session D-Bus interface implemented by `kylver-shell` for ScreenCast source picking.
pub const PORTAL_PICKER_INTERFACE: &str = "org.kylver.Shell.PortalPicker";

/// Total wall-clock budget allocated to capturing all candidate thumbnails before invoking
/// `PickSources` (`250 ms`).
pub const THUMBNAIL_BUDGET: Duration = Duration::from_millis(250);

/// Subdirectory created under `$XDG_RUNTIME_DIR` for ephemeral picker thumbnail PNGs.
pub const THUMBNAIL_ROOT_DIR_NAME: &str = "kylver-portal-thumbs";

/// Maximum number of candidates sent to `org.kylver.Shell.PortalPicker` (matches
/// `kylver-services::portal_picker`'s 256-candidate wire limit).
pub const MAX_PICKER_CANDIDATES: usize = 256;

/// Maximum byte length of `request_id` accepted by `org.kylver.Shell.PortalPicker`.
pub const MAX_PICKER_REQUEST_ID_BYTES: usize = 256;

/// Maximum sanitized directory component length derived from a request ID.
const MAX_SANITIZED_REQUEST_ID_LEN: usize = 64;

/// Upper bound on sending `CancelPick` to `kylver-shell` after `Request.Close()`.
const CANCEL_PICK_TIMEOUT: Duration = Duration::from_secs(2);

/// Kind of shareable screen capture target offered in the portal source picker.
///
/// Mirrors `kylver_services::portal_picker::PortalSourceKind` (`"monitor"` / `"window"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PortalSourceKind {
    /// Physical or virtual display output (`wl_output`).
    Monitor,
    /// Open toplevel application window.
    Window,
}

/// Single selectable monitor or window candidate sent to `org.kylver.Shell.PortalPicker`.
///
/// Mirrors `kylver_services::portal_picker::PortalCandidate` 1:1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalCandidate {
    /// Stable candidate identifier returned in `selected_ids` on confirmation.
    pub id: String,
    /// Source category (`monitor` or `window`).
    pub kind: PortalSourceKind,
    /// Primary display label (connector name or window title).
    pub title: String,
    /// Secondary metadata line (e.g. resolution or application name).
    #[serde(default)]
    pub subtitle: String,
    /// Application identifier for window candidates, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// Candidate width in pixels.
    #[serde(default)]
    pub width: u32,
    /// Candidate height in pixels.
    #[serde(default)]
    pub height: u32,
    /// Optional path to a downscaled `320×180` preview thumbnail PNG.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_path: Option<String>,
}

/// JSON options payload sent to `org.kylver.Shell.PortalPicker.PickSources`.
///
/// Mirrors `kylver_services::portal_picker::PortalPickerOptions` 1:1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalPickerOptions {
    /// Whether monitor sources are permitted.
    pub allow_monitors: bool,
    /// Whether window sources are permitted.
    pub allow_windows: bool,
    /// Whether the user may select multiple sources simultaneously.
    pub multiple: bool,
    /// Whether the `"Remember this selection"` persistence toggle should be offered.
    pub allow_persist: bool,
    /// Requested cursor mode bitmask (`1` Hidden, `2` Embedded, `4` Metadata).
    pub cursor_mode: u32,
}

/// Offered ScreenCast candidate pairing wire metadata with its Wayland [`CaptureTarget`].
#[derive(Clone, Debug)]
pub struct OfferedCandidate {
    /// Wire candidate descriptor serialized into `candidates_json`.
    pub candidate: PortalCandidate,
    /// Underlying Wayland capture target.
    pub target: CaptureTarget,
    /// Logical/physical output metadata when this candidate is a monitor.
    pub output: Option<OutputCatalogEntry>,
    /// Toplevel metadata when this candidate is a window.
    pub toplevel: Option<ToplevelCatalogEntry>,
}

/// Validated decision returned by [`validate_picker_response`] and [`run_picker_dialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerDecision {
    /// User confirmed one or more validated candidate IDs.
    Selected {
        /// Validated, deduplicated candidate IDs belonging to the offered set.
        selected_ids: Vec<String>,
        /// Effective persistence consent (`true` only when both requested and allowed).
        persist: bool,
    },
    /// User dismissed the picker or `Request.Close()` cancelled the operation.
    Cancelled,
}

/// Errors produced while preparing thumbnails, invoking `org.kylver.Shell.PortalPicker`, or
/// validating the picker response.
#[derive(Debug, Error)]
pub enum PickerError {
    /// Failed to serialize options or candidates to JSON, or parse `selected_ids_json`.
    #[error("portal picker JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Picker response contained empty, unknown, duplicate, disallowed, or multi-select tampered
    /// candidate IDs.
    #[error("invalid portal picker selection: {0}")]
    InvalidSelection(String),
    /// Refused to write thumbnails through a symlinked directory or file path.
    #[error("refusing symlink path for portal picker thumbnails: {0}")]
    SymlinkRefused(PathBuf),
    /// Filesystem I/O error while creating or writing thumbnail files.
    #[error("portal picker thumbnail I/O error: {0}")]
    Io(#[from] io::Error),
    /// Underlying `zbus` RPC failure calling `org.kylver.Shell.PortalPicker`.
    #[error("D-Bus call to {PORTAL_PICKER_BUS_NAME} failed: {0}")]
    Dbus(#[from] zbus::Error),
    /// Picker backend is unavailable (for example, `kylver-shell` is not running).
    #[error("portal picker backend unavailable: {0}")]
    Unavailable(String),
}

/// Sanitizes an arbitrary request ID into a safe single path component containing only ASCII
/// alphanumerics, `-`, and `_` (bounded to `64` bytes).
#[must_use]
pub fn sanitize_request_id_for_path(request_id: &str) -> String {
    let mut sanitized = String::with_capacity(request_id.len().min(MAX_SANITIZED_REQUEST_ID_LEN));
    for ch in request_id.chars() {
        if sanitized.len() >= MAX_SANITIZED_REQUEST_ID_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    let trimmed = sanitized.trim_matches('_');
    if trimmed.is_empty() {
        "req".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Derives a valid `org.kylver.Shell.PortalPicker` `request_id` guaranteed to be non-empty, free
/// of NUL/control characters, and strictly `<= MAX_PICKER_REQUEST_ID_BYTES` (`256` bytes).
#[must_use]
pub fn bound_picker_request_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&ch| ch != '\0' && !ch.is_control())
        .collect();
    if cleaned.is_empty() {
        return "req".to_owned();
    }
    if cleaned.len() <= MAX_PICKER_REQUEST_ID_BYTES {
        return cleaned;
    }

    // Deterministic FNV-1a 64-bit hash suffix so truncated long D-Bus paths remain unique.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in cleaned.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let suffix = format!("-{hash:016x}");
    let max_prefix = MAX_PICKER_REQUEST_ID_BYTES.saturating_sub(suffix.len());
    let mut end = 0;
    for (idx, ch) in cleaned.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_prefix {
            break;
        }
        end = next;
    }
    let mut out = String::with_capacity(end + suffix.len());
    out.push_str(&cleaned[..end]);
    out.push_str(&suffix);
    out
}

/// Resolves the default root directory for ephemeral ScreenCast picker thumbnails:
/// `$XDG_RUNTIME_DIR/kylver-portal-thumbs`.
#[must_use]
pub fn default_thumbnail_root_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join(THUMBNAIL_ROOT_DIR_NAME))
}

/// RAII guard owning an ephemeral `0o700` per-request thumbnail directory.
///
/// Removes the entire request thumbnail directory when dropped so captured previews never linger
/// on disk after `PickSources` settles or cancels.
#[derive(Debug)]
pub struct ThumbnailDirGuard {
    dir: PathBuf,
}

impl ThumbnailDirGuard {
    /// Creates a `0o700` request directory under `root_dir` (refusing symlinks on both `root_dir`
    /// and the per-request directory).
    ///
    /// # Errors
    /// Returns [`PickerError::SymlinkRefused`] or [`PickerError::Io`] on permission/path failure.
    pub fn create_in(root_dir: &Path, request_id: &str) -> Result<Self, PickerError> {
        ensure_private_dir_no_symlink(root_dir)?;
        let safe_id = sanitize_request_id_for_path(request_id);
        let suffix = crate::restore_tokens::generate_restore_token()
            .unwrap_or_else(|_| format!("pid{}", std::process::id()));
        let short_suffix: String = suffix.chars().take(8).collect();
        let dir = root_dir.join(format!("{safe_id}-{short_suffix}"));

        if let Ok(meta) = fs::symlink_metadata(&dir)
            && meta.file_type().is_symlink()
        {
            return Err(PickerError::SymlinkRefused(dir));
        }

        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        builder.create(&dir)?;

        let dir_fd = rustix_open(
            &dir,
            OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|errno| {
            if errno == Errno::LOOP {
                PickerError::SymlinkRefused(dir.clone())
            } else {
                PickerError::Io(io::Error::from(errno))
            }
        })?;
        fchmod(&dir_fd, Mode::RWXU).map_err(|errno| PickerError::Io(io::Error::from(errno)))?;

        Ok(Self { dir })
    }

    /// Creates a `0o700` request directory under [`default_thumbnail_root_dir`].
    ///
    /// Returns `Ok(None)` when `$XDG_RUNTIME_DIR` is unset (allowing picker flow to proceed
    /// cleanly without thumbnails).
    ///
    /// # Errors
    /// Returns [`PickerError`] if the runtime directory exists as a symlink or cannot be created.
    pub fn create_default(request_id: &str) -> Result<Option<Self>, PickerError> {
        let Some(root) = default_thumbnail_root_dir() else {
            return Ok(None);
        };
        Self::create_in(&root, request_id).map(Some)
    }

    /// Returns the filesystem path of the ephemeral per-request thumbnail directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes `png_bytes` to `<dir>/thumb-<index>.png` using `create_new(true)` (`O_CREAT|O_EXCL`)
    /// and mode `0o600` (never following symlinks).
    ///
    /// # Errors
    /// Returns [`PickerError::Io`] if creating or writing the thumbnail file fails.
    pub fn write_thumbnail_png(
        &self,
        index: usize,
        png_bytes: &[u8],
    ) -> Result<PathBuf, PickerError> {
        write_thumbnail_png_in(&self.dir, index, png_bytes)
    }
}

fn write_thumbnail_png_in(
    dir: &Path,
    index: usize,
    png_bytes: &[u8],
) -> Result<PathBuf, PickerError> {
    let path = dir.join(format!("thumb-{index}.png"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(png_bytes)?;
    Ok(path)
}

impl Drop for ThumbnailDirGuard {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.dir)
            && err.kind() != io::ErrorKind::NotFound
        {
            debug!(
                dir = %self.dir.display(),
                error = %err,
                "failed to clean up ephemeral ScreenCast thumbnail directory"
            );
        }
    }
}

fn ensure_private_dir_no_symlink(dir: &Path) -> Result<(), PickerError> {
    ensure_private_dir_strict(dir).map_err(|err| match err {
        PrivateDirError::Symlink(path) => PickerError::SymlinkRefused(path),
        PrivateDirError::Io(io_err) => PickerError::Io(io_err),
    })
}

/// Builds deterministic monitor and window [`OfferedCandidate`] entries from a live
/// [`CaptureCatalog`], filtered by `allow_monitors` and `allow_windows` and bounded to
/// [`MAX_PICKER_CANDIDATES`] (`256`) matching `org.kylver.Shell.PortalPicker`.
#[must_use]
pub fn build_candidates_from_catalog(
    catalog: &CaptureCatalog,
    allow_monitors: bool,
    allow_windows: bool,
) -> Vec<OfferedCandidate> {
    let mut offered = Vec::new();

    if allow_monitors {
        for output in catalog.outputs() {
            if offered.len() >= MAX_PICKER_CANDIDATES {
                return offered;
            }
            if output.connector_name.is_empty() {
                continue;
            }
            let width = u32::try_from(if output.mode_width > 0 {
                output.mode_width
            } else {
                output.logical_width.max(0)
            })
            .unwrap_or(0);
            let height = u32::try_from(if output.mode_height > 0 {
                output.mode_height
            } else {
                output.logical_height.max(0)
            })
            .unwrap_or(0);
            let subtitle = if width > 0 && height > 0 {
                format!("{width}×{height} @ {} Hz", output.refresh_hz())
            } else if !output.description.is_empty() {
                output.description.clone()
            } else {
                "Display".to_owned()
            };
            let id = format!("monitor:{}", output.connector_name);
            let title = output.connector_name.clone();
            offered.push(OfferedCandidate {
                candidate: PortalCandidate {
                    id,
                    kind: PortalSourceKind::Monitor,
                    title,
                    subtitle,
                    app_id: None,
                    width,
                    height,
                    thumbnail_path: None,
                },
                target: CaptureTarget::Output(output.connector_name.clone()),
                output: Some(output),
                toplevel: None,
            });
        }
    }

    if allow_windows {
        for toplevel in catalog.toplevels() {
            if offered.len() >= MAX_PICKER_CANDIDATES {
                break;
            }
            if toplevel.identifier.is_empty() {
                continue;
            }
            let title = if toplevel.title.is_empty() {
                if toplevel.app_id.is_empty() {
                    toplevel.identifier.clone()
                } else {
                    toplevel.app_id.clone()
                }
            } else {
                toplevel.title.clone()
            };
            let app_id_opt = (!toplevel.app_id.is_empty()).then(|| toplevel.app_id.clone());
            let id = format!("window:{}", toplevel.identifier);
            offered.push(OfferedCandidate {
                candidate: PortalCandidate {
                    id,
                    kind: PortalSourceKind::Window,
                    title,
                    subtitle: toplevel.app_id.clone(),
                    app_id: app_id_opt,
                    width: 0,
                    height: 0,
                    thumbnail_path: None,
                },
                target: CaptureTarget::Toplevel(toplevel.identifier.clone()),
                output: None,
                toplevel: Some(toplevel),
            });
        }
    }

    offered
}

/// Captures fresh downscaled `320×180` PNG thumbnails for `offered` candidates into `thumb_dir`
/// within a strict `budget` (normally [`THUMBNAIL_BUDGET`] = `250 ms`), offloading CPU-bound
/// downscaling, PNG encoding, and file writes onto Tokio's blocking pool.
///
/// Any candidate whose snapshot times out, errors, or fails encoding gracefully keeps
/// `thumbnail_path = None` so the picker opens immediately without blocking.
pub async fn populate_thumbnails_with_budget<F, Fut>(
    offered: &mut [OfferedCandidate],
    thumb_dir: &ThumbnailDirGuard,
    budget: Duration,
    capture_fn: F,
) where
    F: Fn(CaptureTarget, Duration) -> Fut,
    Fut: Future<Output = Result<CapturedImage, CaptureError>>,
{
    populate_thumbnails_with_budget_cancellable(offered, thumb_dir, budget, None, capture_fn).await;
}

/// Same as [`populate_thumbnails_with_budget`], additionally racing the entire thumbnail batch
/// against an optional [`RequestCancelToken`] so `Request.Close()` aborts thumbnail capture
/// immediately.
pub async fn populate_thumbnails_with_budget_cancellable<F, Fut>(
    offered: &mut [OfferedCandidate],
    thumb_dir: &ThumbnailDirGuard,
    budget: Duration,
    cancel_token: Option<&RequestCancelToken>,
    capture_fn: F,
) where
    F: Fn(CaptureTarget, Duration) -> Fut,
    Fut: Future<Output = Result<CapturedImage, CaptureError>>,
{
    if offered.is_empty() || budget.is_zero() {
        return;
    }
    if cancel_token.is_some_and(RequestCancelToken::is_cancelled) {
        return;
    }

    let deadline = Instant::now() + budget;
    let base_dir = thumb_dir.dir().to_path_buf();
    let futures: Vec<_> = offered
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let target = item.target.clone();
            let dir_for_task = base_dir.clone();
            let remaining = deadline.saturating_duration_since(Instant::now());
            let fut = capture_fn(target, remaining);
            async move {
                let capture_and_write = async move {
                    let img = fut.await?;
                    let orig_w = img.width;
                    let orig_h = img.height;
                    let encode_res = tokio::task::spawn_blocking(move || {
                        let thumb_png = img
                            .to_picker_thumbnail()
                            .and_then(|thumb| thumb.encode_png())
                            .map_err(|err| err.to_string())?;
                        write_thumbnail_png_in(&dir_for_task, idx, &thumb_png)
                            .map_err(|err| err.to_string())
                    })
                    .await;
                    match encode_res {
                        Ok(Ok(path)) => Ok::<(u32, u32, PathBuf), CaptureError>((orig_w, orig_h, path)),
                        Ok(Err(msg)) => Err(CaptureError::ImageEncode(msg)),
                        Err(join_err) => Err(CaptureError::ImageEncode(join_err.to_string())),
                    }
                };
                match timeout_at(deadline, capture_and_write).await {
                    Ok(Ok((orig_w, orig_h, path))) => Some((idx, orig_w, orig_h, path)),
                    Ok(Err(err)) => {
                        debug!(candidate_index = idx, error = %err, "picker thumbnail snapshot failed; using placeholder");
                        None
                    }
                    Err(_) => {
                        debug!(candidate_index = idx, "picker thumbnail exceeded budget; using placeholder");
                        None
                    }
                }
            }
        })
        .collect();

    let captured = if let Some(token) = cancel_token {
        tokio::select! {
            biased;
            () = token.cancelled() => return,
            results = join_all(futures) => results,
        }
    } else {
        join_all(futures).await
    };

    for maybe_item in captured {
        let Some((idx, orig_w, orig_h, path)) = maybe_item else {
            continue;
        };
        if let Some(entry) = offered.get_mut(idx) {
            if entry.candidate.width == 0 {
                entry.candidate.width = orig_w;
            }
            if entry.candidate.height == 0 {
                entry.candidate.height = orig_h;
            }
            entry.candidate.thumbnail_path = Some(path.to_string_lossy().into_owned());
        }
    }
}

/// Convenience wrapper capturing fresh `320×180` candidate thumbnails from a live
/// [`WaylandCaptureClient`] within [`THUMBNAIL_BUDGET`] (`250 ms`), raced against `cancel_token`.
pub async fn populate_thumbnails_from_wayland(
    offered: &mut [OfferedCandidate],
    thumb_dir: &ThumbnailDirGuard,
    wayland: &WaylandCaptureClient,
    cancel_token: &RequestCancelToken,
) {
    populate_thumbnails_with_budget_cancellable(
        offered,
        thumb_dir,
        THUMBNAIL_BUDGET,
        Some(cancel_token),
        |target, remaining| async move {
            wayland
                .capture_snapshot_with_timeout(target, false, remaining)
                .await
        },
    )
    .await;
}

/// Strictly validates the wire reply `(accepted, selected_ids_json, persist)` returned by
/// `org.kylver.Shell.PortalPicker.PickSources` against `options` and the `offered` candidates.
///
/// Rejects tampered or out-of-policy responses:
/// - Invalid JSON in `selected_ids_json`
/// - Empty selection when `accepted == true`
/// - Any candidate ID not present in `offered`
/// - Duplicate candidate IDs
/// - Multiple candidate IDs when `!options.multiple`
/// - Any candidate whose [`PortalSourceKind`] is disallowed by `options`
///
/// # Errors
/// Returns [`PickerError::Json`] or [`PickerError::InvalidSelection`] when validation fails.
pub fn validate_picker_response(
    accepted: bool,
    selected_ids_json: &str,
    persist: bool,
    options: &PortalPickerOptions,
    offered: &[PortalCandidate],
) -> Result<PickerDecision, PickerError> {
    if !accepted {
        return Ok(PickerDecision::Cancelled);
    }

    let selected: Vec<String> = serde_json::from_str(selected_ids_json)?;
    if selected.is_empty() {
        return Err(PickerError::InvalidSelection(
            "accepted picker response contained no selected candidate IDs".to_owned(),
        ));
    }
    if !options.multiple && selected.len() > 1 {
        return Err(PickerError::InvalidSelection(format!(
            "picker returned {} IDs when multiple=false",
            selected.len()
        )));
    }

    let mut seen = HashSet::with_capacity(selected.len());
    for id in &selected {
        if id.is_empty() {
            return Err(PickerError::InvalidSelection(
                "picker returned empty candidate ID".to_owned(),
            ));
        }
        if !seen.insert(id.as_str()) {
            return Err(PickerError::InvalidSelection(format!(
                "picker returned duplicate candidate ID `{id}`"
            )));
        }
        let Some(cand) = offered.iter().find(|c| c.id == *id) else {
            return Err(PickerError::InvalidSelection(format!(
                "picker returned unknown candidate ID `{id}` not in offered set"
            )));
        };
        let allowed = match cand.kind {
            PortalSourceKind::Monitor => options.allow_monitors,
            PortalSourceKind::Window => options.allow_windows,
        };
        if !allowed {
            return Err(PickerError::InvalidSelection(format!(
                "picker returned disallowed source kind {:?} for candidate `{id}`",
                cand.kind
            )));
        }
    }

    Ok(PickerDecision::Selected {
        selected_ids: selected,
        persist: persist && options.allow_persist,
    })
}

/// Boxed future alias returned by [`PortalPickerTransport`] implementations.
pub type PickerFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, PickerError>> + Send + 'a>>;

/// Transport abstraction for invoking `org.kylver.Shell.PortalPicker` (real session D-Bus client
/// in production, deterministic mock in offline unit tests).
pub trait PortalPickerTransport: Send + Sync {
    /// Invokes `PickSources(request_id, app_id, options_json, candidates_json)` and returns the
    /// raw wire reply `(accepted, selected_ids_json, persist)`.
    fn pick_sources<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        options_json: &'a str,
        candidates_json: &'a str,
    ) -> PickerFuture<'a, (bool, String, bool)>;

    /// Invokes `CancelPick(request_id)` to dismiss an in-flight picker dialog when
    /// `org.freedesktop.impl.portal.Request.Close()` fires.
    fn cancel_pick<'a>(&'a self, request_id: &'a str) -> PickerFuture<'a, ()>;
}

/// Live session D-Bus client targeting `org.kylver.Shell.PortalPicker` at
/// `/org/kylver/Shell/PortalPicker`.
#[derive(Debug, Clone)]
pub struct DbusPickerClient {
    connection: Connection,
}

impl DbusPickerClient {
    /// Creates a new [`DbusPickerClient`] bound to an existing session D-Bus [`Connection`].
    #[must_use]
    pub fn new(connection: Connection) -> Self {
        Self { connection }
    }

    async fn build_proxy(&self) -> Result<Proxy<'static>, PickerError> {
        let builder = zbus::proxy::Builder::<Proxy<'static>>::new(&self.connection)
            .destination(PORTAL_PICKER_BUS_NAME)?
            .path(PORTAL_PICKER_OBJECT_PATH)?
            .interface(PORTAL_PICKER_INTERFACE)?;
        Ok(builder
            .cache_properties(CacheProperties::No)
            .build()
            .await?)
    }
}

impl PortalPickerTransport for DbusPickerClient {
    fn pick_sources<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        options_json: &'a str,
        candidates_json: &'a str,
    ) -> PickerFuture<'a, (bool, String, bool)> {
        Box::pin(async move {
            let proxy = self.build_proxy().await?;
            let reply: (bool, String, bool) = proxy
                .call(
                    "PickSources",
                    &(request_id, app_id, options_json, candidates_json),
                )
                .await?;
            Ok(reply)
        })
    }

    fn cancel_pick<'a>(&'a self, request_id: &'a str) -> PickerFuture<'a, ()> {
        Box::pin(async move {
            let proxy = self.build_proxy().await?;
            let _ = tokio::time::timeout(
                CANCEL_PICK_TIMEOUT,
                proxy.call::<_, _, ()>("CancelPick", &(request_id,)),
            )
            .await;
            Ok(())
        })
    }
}

/// High-level ScreenCast source picker helper that serializes options/candidates, races
/// `PickSources` against [`RequestCancelToken`], invokes `CancelPick` on cancellation, and
/// validates the returned candidate IDs against the offered list.
pub async fn run_picker_dialog(
    transport: &dyn PortalPickerTransport,
    request_id: &str,
    app_id: &str,
    options: &PortalPickerOptions,
    candidates: &[PortalCandidate],
    cancel_token: &RequestCancelToken,
) -> Result<PickerDecision, PickerError> {
    if cancel_token.is_cancelled() {
        return Ok(PickerDecision::Cancelled);
    }

    let options_json = serde_json::to_string(options)?;
    let candidates_json = serde_json::to_string(candidates)?;

    let pick_fut = transport.pick_sources(request_id, app_id, &options_json, &candidates_json);

    tokio::select! {
        biased;
        () = cancel_token.cancelled() => {
            if let Err(err) = transport.cancel_pick(request_id).await {
                warn!(
                    request_id,
                    error = %err,
                    "failed to send CancelPick after portal Request.Close()"
                );
            }
            Ok(PickerDecision::Cancelled)
        }
        result = pick_fut => {
            let (accepted, selected_ids_json, persist) = result?;
            validate_picker_response(accepted, &selected_ids_json, persist, options, candidates)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::{
            Arc, Mutex,
            atomic::{AtomicU64, Ordering},
        },
        time::Duration,
    };

    use wayland_client::protocol::wl_output;

    use super::*;

    static THUMB_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestTempRoot {
        path: PathBuf,
    }

    impl TestTempRoot {
        fn new(tag: &str) -> Self {
            let seq = THUMB_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kylver-portal-picker-test-{}-{}-{seq}",
                std::process::id(),
                tag
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp root");
            Self { path }
        }
    }

    impl Drop for TestTempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample_candidates() -> Vec<PortalCandidate> {
        vec![
            PortalCandidate {
                id: "monitor:DP-1".to_owned(),
                kind: PortalSourceKind::Monitor,
                title: "DP-1".to_owned(),
                subtitle: "2560×1440 @ 144 Hz".to_owned(),
                app_id: None,
                width: 2560,
                height: 1440,
                thumbnail_path: None,
            },
            PortalCandidate {
                id: "window:win-7".to_owned(),
                kind: PortalSourceKind::Window,
                title: "Terminal".to_owned(),
                subtitle: "org.example.Terminal".to_owned(),
                app_id: Some("org.example.Terminal".to_owned()),
                width: 1280,
                height: 720,
                thumbnail_path: None,
            },
        ]
    }

    #[test]
    fn json_schema_matches_kylver_services_portal_picker_wire_format() {
        let options = PortalPickerOptions {
            allow_monitors: true,
            allow_windows: true,
            multiple: false,
            allow_persist: true,
            cursor_mode: 2,
        };
        let opts_json = serde_json::to_string(&options).expect("serialize options");
        let opts_val: serde_json::Value =
            serde_json::from_str(&opts_json).expect("parse options JSON");
        assert_eq!(opts_val["allow_monitors"], true);
        assert_eq!(opts_val["allow_windows"], true);
        assert_eq!(opts_val["multiple"], false);
        assert_eq!(opts_val["allow_persist"], true);
        assert_eq!(opts_val["cursor_mode"], 2);

        let cands = sample_candidates();
        let cands_json = serde_json::to_string(&cands).expect("serialize candidates");
        let cands_val: serde_json::Value =
            serde_json::from_str(&cands_json).expect("parse candidates JSON");
        assert_eq!(cands_val[0]["kind"], "monitor");
        assert_eq!(cands_val[0]["id"], "monitor:DP-1");
        assert!(cands_val[0].get("app_id").is_none());
        assert!(cands_val[0].get("thumbnail_path").is_none());
        assert_eq!(cands_val[1]["kind"], "window");
        assert_eq!(cands_val[1]["app_id"], "org.example.Terminal");
    }

    #[test]
    fn validates_picker_responses_and_rejects_tampered_ids() {
        let offered = sample_candidates();
        let opts_single = PortalPickerOptions {
            allow_monitors: true,
            allow_windows: false,
            multiple: false,
            allow_persist: false,
            cursor_mode: 1,
        };

        // Valid monitor selection; persist clamped to false because allow_persist=false.
        let decision =
            validate_picker_response(true, r#"["monitor:DP-1"]"#, true, &opts_single, &offered)
                .expect("valid single selection");
        assert_eq!(
            decision,
            PickerDecision::Selected {
                selected_ids: vec!["monitor:DP-1".to_owned()],
                persist: false,
            }
        );

        // Cancelled response returns Cancelled.
        let cancelled =
            validate_picker_response(false, "[]", false, &opts_single, &offered).expect("cancel");
        assert_eq!(cancelled, PickerDecision::Cancelled);

        // Unknown / tampered ID rejected.
        assert!(matches!(
            validate_picker_response(true, r#"["monitor:FAKE-9"]"#, false, &opts_single, &offered),
            Err(PickerError::InvalidSelection(_))
        ));

        // Disallowed window kind rejected when allow_windows=false.
        assert!(matches!(
            validate_picker_response(true, r#"["window:win-7"]"#, false, &opts_single, &offered),
            Err(PickerError::InvalidSelection(_))
        ));

        // Multiple IDs rejected when multiple=false.
        let opts_both_single = PortalPickerOptions {
            allow_windows: true,
            ..opts_single.clone()
        };
        assert!(matches!(
            validate_picker_response(
                true,
                r#"["monitor:DP-1","window:win-7"]"#,
                false,
                &opts_both_single,
                &offered,
            ),
            Err(PickerError::InvalidSelection(_))
        ));

        // Duplicate IDs rejected even when multiple=true.
        let opts_multi = PortalPickerOptions {
            allow_monitors: true,
            allow_windows: true,
            multiple: true,
            allow_persist: true,
            cursor_mode: 2,
        };
        assert!(matches!(
            validate_picker_response(
                true,
                r#"["monitor:DP-1","monitor:DP-1"]"#,
                true,
                &opts_multi,
                &offered,
            ),
            Err(PickerError::InvalidSelection(_))
        ));

        // Valid multi-select with allow_persist=true succeeds.
        let multi = validate_picker_response(
            true,
            r#"["monitor:DP-1","window:win-7"]"#,
            true,
            &opts_multi,
            &offered,
        )
        .expect("valid multi selection");
        assert_eq!(
            multi,
            PickerDecision::Selected {
                selected_ids: vec!["monitor:DP-1".to_owned(), "window:win-7".to_owned()],
                persist: true,
            }
        );
    }

    #[tokio::test]
    async fn thumbnail_dir_is_0700_raii_cleaned_and_respects_250ms_budget() {
        let temp_root = TestTempRoot::new("thumbs-budget");
        let root_dir = temp_root.path.join(THUMBNAIL_ROOT_DIR_NAME);

        let mut catalog = CaptureCatalog::new();
        catalog.upsert_output(OutputCatalogEntry {
            global_id: 1,
            connector_name: "DP-1".to_owned(),
            description: "Fast Monitor".to_owned(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            mode_width: 1920,
            mode_height: 1080,
            refresh_mhz: 60_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        });
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "slow-win".to_owned(),
            app_id: "org.example.Slow".to_owned(),
            title: "Slow Window".to_owned(),
            handle: None,
        });

        let mut offered = build_candidates_from_catalog(&catalog, true, true);
        assert_eq!(offered.len(), 2);

        let guard_dir_path;
        {
            let guard = ThumbnailDirGuard::create_in(&root_dir, "/org/req/../../escape")
                .expect("create thumb dir");
            guard_dir_path = guard.dir().to_path_buf();

            let dir_mode = fs::metadata(&guard_dir_path)
                .expect("dir meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert!(guard_dir_path.starts_with(&root_dir));

            let started = Instant::now();
            populate_thumbnails_with_budget(
                &mut offered,
                &guard,
                Duration::from_millis(80),
                |target, _remaining| async move {
                    match target {
                        CaptureTarget::Output(_) => {
                            // Fast 16x16 RGBA frame.
                            CapturedImage::new(16, 16, vec![0x80; 16 * 16 * 4])
                        }
                        CaptureTarget::Toplevel(_) => {
                            // Exceeds budget -> must time out cleanly.
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            CapturedImage::new(16, 16, vec![0x20; 16 * 16 * 4])
                        }
                    }
                },
            )
            .await;
            let elapsed = started.elapsed();
            assert!(
                elapsed < Duration::from_millis(250),
                "thumbnail capture must respect budget (elapsed {elapsed:?})"
            );

            // Fast candidate has a 0o600 PNG thumbnail; slow candidate fell back to None.
            let thumb_path = offered[0]
                .candidate
                .thumbnail_path
                .as_deref()
                .expect("fast candidate thumbnail path");
            let file_mode = fs::metadata(thumb_path)
                .expect("thumb meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
            assert!(offered[1].candidate.thumbnail_path.is_none());
        }

        // RAII drop removed the request directory completely.
        assert!(!guard_dir_path.exists());
    }

    struct MockSlowPicker {
        cancelled_ids: Arc<Mutex<Vec<String>>>,
    }

    impl PortalPickerTransport for MockSlowPicker {
        fn pick_sources<'a>(
            &'a self,
            _request_id: &'a str,
            _app_id: &'a str,
            _options_json: &'a str,
            _candidates_json: &'a str,
        ) -> PickerFuture<'a, (bool, String, bool)> {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                Ok((true, r#"["monitor:DP-1"]"#.to_owned(), false))
            })
        }

        fn cancel_pick<'a>(&'a self, request_id: &'a str) -> PickerFuture<'a, ()> {
            let id = request_id.to_owned();
            let list = Arc::clone(&self.cancelled_ids);
            Box::pin(async move {
                list.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(id);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn cancelling_request_token_aborts_picker_and_calls_cancel_pick() {
        let cancelled_ids = Arc::new(Mutex::new(Vec::new()));
        let picker = MockSlowPicker {
            cancelled_ids: Arc::clone(&cancelled_ids),
        };
        let cancel = RequestCancelToken::new();
        let cancel_bg = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            cancel_bg.cancel();
        });

        let opts = PortalPickerOptions {
            allow_monitors: true,
            allow_windows: true,
            multiple: false,
            allow_persist: false,
            cursor_mode: 1,
        };
        let decision = run_picker_dialog(
            &picker,
            "req-cancel-1",
            "org.example.App",
            &opts,
            &sample_candidates(),
            &cancel,
        )
        .await
        .expect("cancel cleanly");
        assert_eq!(decision, PickerDecision::Cancelled);
        let called = cancelled_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(called, vec!["req-cancel-1".to_owned()]);
    }

    #[test]
    fn bounds_request_id_and_caps_candidates_at_256() {
        let long_a = format!(
            "/org/freedesktop/portal/desktop/request/{}a",
            "x".repeat(400)
        );
        let long_b = format!(
            "/org/freedesktop/portal/desktop/request/{}b",
            "x".repeat(400)
        );
        let bounded_a = bound_picker_request_id(&long_a);
        let bounded_b = bound_picker_request_id(&long_b);
        assert!(bounded_a.len() <= MAX_PICKER_REQUEST_ID_BYTES);
        assert!(bounded_b.len() <= MAX_PICKER_REQUEST_ID_BYTES);
        assert_ne!(bounded_a, bounded_b);
        assert_eq!(bound_picker_request_id("\0\n"), "req");

        let mut catalog = CaptureCatalog::new();
        for i in 0..300 {
            catalog.upsert_toplevel(ToplevelCatalogEntry {
                identifier: format!("win-{i:04}"),
                app_id: "org.example.Bulk".to_owned(),
                title: format!("Window {i}"),
                handle: None,
            });
        }
        let offered = build_candidates_from_catalog(&catalog, true, true);
        assert_eq!(offered.len(), MAX_PICKER_CANDIDATES);
    }
}
