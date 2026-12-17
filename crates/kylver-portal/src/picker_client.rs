// SPDX-License-Identifier: MIT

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

use std::{collections::HashSet, future::Future, io, path::PathBuf, pin::Pin, time::Duration};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;
use zbus::{Connection, Proxy, proxy::CacheProperties};

use crate::{
    request::RequestCancelToken,
    wayland_capture::{
        CaptureError, CaptureTarget, CapturedImage, OutputCatalogEntry, ToplevelCatalogEntry,
        WaylandCaptureClient,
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

mod storage;
pub use storage::{ThumbnailDirGuard, default_thumbnail_root_dir, sanitize_request_id_for_path};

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

mod catalog;
pub use catalog::build_candidates_from_catalog;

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
    thumbnails::ThumbnailBatch {
        thumb_dir,
        budget,
        cancel_token,
    }
    .populate(offered, capture_fn)
    .await;
}

mod thumbnails;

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

    validate_selected_ids(&selected, options, offered)?;

    Ok(PickerDecision::Selected {
        selected_ids: selected,
        persist: persist && options.allow_persist,
    })
}

fn validate_selected_ids(
    selected: &[String],
    options: &PortalPickerOptions,
    offered: &[PortalCandidate],
) -> Result<(), PickerError> {
    let mut seen = HashSet::with_capacity(selected.len());
    for id in selected {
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
    Ok(())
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
        fs,
        os::unix::fs::PermissionsExt,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use tokio::time::Instant;

    use super::*;
    use crate::wayland_capture::CaptureCatalog;

    mod fixtures;
    use fixtures::{TestTempRoot, sample_candidates, thumbnail_catalog};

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

        assert_multi_selection(&offered);
    }

    fn assert_multi_selection(offered: &[PortalCandidate]) {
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
                offered,
            ),
            Err(PickerError::InvalidSelection(_))
        ));

        // Valid multi-select with allow_persist=true succeeds.
        let multi = validate_picker_response(
            true,
            r#"["monitor:DP-1","window:win-7"]"#,
            true,
            &opts_multi,
            offered,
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

        let catalog = thumbnail_catalog();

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
