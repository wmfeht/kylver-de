// SPDX-License-Identifier: MIT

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

pub const PORTAL_PICKER_BUS_NAME: &str = "org.kylver.Shell.PortalPicker";

pub const PORTAL_PICKER_OBJECT_PATH: &str = "/org/kylver/Shell/PortalPicker";

pub const PORTAL_PICKER_INTERFACE: &str = "org.kylver.Shell.PortalPicker";

pub const THUMBNAIL_BUDGET: Duration = Duration::from_millis(250);

pub const THUMBNAIL_ROOT_DIR_NAME: &str = "kylver-portal-thumbs";

pub const MAX_PICKER_CANDIDATES: usize = 256;

pub const MAX_PICKER_REQUEST_ID_BYTES: usize = 256;

const CANCEL_PICK_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PortalSourceKind {
    Monitor,
    Window,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalCandidate {
    pub id: String,
    pub kind: PortalSourceKind,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalPickerOptions {
    pub allow_monitors: bool,
    pub allow_windows: bool,
    pub multiple: bool,
    pub allow_persist: bool,
    pub cursor_mode: u32,
}

#[derive(Clone, Debug)]
pub struct OfferedCandidate {
    pub candidate: PortalCandidate,
    pub target: CaptureTarget,
    pub output: Option<OutputCatalogEntry>,
    pub toplevel: Option<ToplevelCatalogEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerDecision {
    Selected {
        selected_ids: Vec<String>,
        persist: bool,
    },
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDesktopPickerOptions {
    pub device_types: u32,
    pub has_screencast: bool,
    pub allow_monitors: bool,
    pub allow_windows: bool,
    pub multiple: bool,
    pub allow_persist: bool,
    pub cursor_mode: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteDesktopPickerDecision {
    Accepted {
        granted_devices: u32,
        selected_ids: Vec<String>,
        persist: bool,
    },
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputCapturePickerOptions {
    pub capabilities: u32,
    pub allow_persist: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputCapturePickerDecision {
    Accepted {
        granted_capabilities: u32,
        persist: bool,
    },
    Cancelled,
}

#[derive(Debug, Error)]
pub enum PickerError {
    #[error("portal picker JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid portal picker selection: {0}")]
    InvalidSelection(String),
    #[error("refusing symlink path for portal picker thumbnails: {0}")]
    SymlinkRefused(PathBuf),
    #[error("portal picker thumbnail I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("D-Bus call to {PORTAL_PICKER_BUS_NAME} failed: {0}")]
    Dbus(#[from] zbus::Error),
    #[error("portal picker backend unavailable: {0}")]
    Unavailable(String),
}

mod storage;
pub use storage::{ThumbnailDirGuard, default_thumbnail_root_dir, sanitize_request_id_for_path};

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

pub type PickerFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, PickerError>> + Send + 'a>>;

pub trait PortalPickerTransport: Send + Sync {
    fn pick_sources<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        options_json: &'a str,
        candidates_json: &'a str,
    ) -> PickerFuture<'a, (bool, String, bool)>;

    fn cancel_pick<'a>(&'a self, request_id: &'a str) -> PickerFuture<'a, ()>;

    fn pick_remote_desktop<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        _options_json: &'a str,
        _candidates_json: &'a str,
    ) -> PickerFuture<'a, (bool, String, u32, bool)> {
        Box::pin(async {
            Err(PickerError::Unavailable(
                "PickRemoteDesktop is not supported by this picker transport".to_owned(),
            ))
        })
    }

    fn pick_input_capture<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        _options_json: &'a str,
    ) -> PickerFuture<'a, (bool, u32, bool)> {
        Box::pin(async {
            Err(PickerError::Unavailable(
                "PickInputCapture is not supported by this picker transport".to_owned(),
            ))
        })
    }

    fn clear_connection(&self) {}
}

#[derive(Debug, Clone)]
pub struct DbusPickerClient {
    connection: std::sync::Arc<std::sync::Mutex<Option<Connection>>>,
}

impl DbusPickerClient {
    #[must_use]
    pub fn new(connection: Connection) -> Self {
        Self {
            connection: std::sync::Arc::new(std::sync::Mutex::new(Some(connection))),
        }
    }

    async fn build_proxy(&self) -> Result<Proxy<'static>, PickerError> {
        let conn = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| {
                PickerError::Unavailable("kylver-shell portal picker is shut down".to_owned())
            })?;
        let builder = zbus::proxy::Builder::<Proxy<'static>>::new(&conn)
            .destination(PORTAL_PICKER_BUS_NAME)?
            .path(PORTAL_PICKER_OBJECT_PATH)?
            .interface(PORTAL_PICKER_INTERFACE)?;
        Ok(builder
            .cache_properties(CacheProperties::No)
            .build()
            .await?)
    }
}

fn classify_picker_dbus_error(err: zbus::Error) -> PickerError {
    match &err {
        zbus::Error::MethodError(name, _, _)
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
            ) =>
        {
            PickerError::Unavailable("kylver-shell portal picker is not running".to_owned())
        }
        _ => PickerError::Dbus(err),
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
                .await
                .map_err(classify_picker_dbus_error)?;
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

    fn pick_remote_desktop<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        options_json: &'a str,
        candidates_json: &'a str,
    ) -> PickerFuture<'a, (bool, String, u32, bool)> {
        Box::pin(async move {
            let proxy = self.build_proxy().await?;
            let reply: (bool, String, u32, bool) = proxy
                .call(
                    "PickRemoteDesktop",
                    &(request_id, app_id, options_json, candidates_json),
                )
                .await
                .map_err(classify_picker_dbus_error)?;
            Ok(reply)
        })
    }

    fn pick_input_capture<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        options_json: &'a str,
    ) -> PickerFuture<'a, (bool, u32, bool)> {
        Box::pin(async move {
            let proxy = self.build_proxy().await?;
            let reply: (bool, u32, bool) = proxy
                .call("PickInputCapture", &(request_id, app_id, options_json))
                .await
                .map_err(classify_picker_dbus_error)?;
            Ok(reply)
        })
    }

    fn clear_connection(&self) {
        *self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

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

pub fn validate_remote_desktop_response(
    accepted: bool,
    selected_ids_json: &str,
    granted_devices: u32,
    persist: bool,
    options: &RemoteDesktopPickerOptions,
    offered: &[PortalCandidate],
) -> Result<RemoteDesktopPickerDecision, PickerError> {
    if !accepted {
        return Ok(RemoteDesktopPickerDecision::Cancelled);
    }
    if (granted_devices & !options.device_types) != 0 {
        return Err(PickerError::InvalidSelection(format!(
            "picker returned unrequested device_types {granted_devices} (requested {})",
            options.device_types
        )));
    }
    let selected: Vec<String> = if selected_ids_json.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(selected_ids_json)?
    };
    if !options.has_screencast {
        if granted_devices == 0 {
            return Err(PickerError::InvalidSelection(
                "accepted standalone remote desktop response granted no device types".to_owned(),
            ));
        }
        if !selected.is_empty() {
            return Err(PickerError::InvalidSelection(
                "standalone remote desktop response unexpectedly selected sources".to_owned(),
            ));
        }
        return Ok(RemoteDesktopPickerDecision::Accepted {
            granted_devices,
            selected_ids: Vec::new(),
            persist: persist && options.allow_persist,
        });
    }
    if selected.is_empty() {
        return Err(PickerError::InvalidSelection(
            "accepted combined remote desktop response selected no screencast sources".to_owned(),
        ));
    }
    if !options.multiple && selected.len() > 1 {
        return Err(PickerError::InvalidSelection(format!(
            "picker returned {} IDs when multiple=false",
            selected.len()
        )));
    }
    let sc_opts = PortalPickerOptions {
        allow_monitors: options.allow_monitors,
        allow_windows: options.allow_windows,
        multiple: options.multiple,
        allow_persist: options.allow_persist,
        cursor_mode: options.cursor_mode,
    };
    validate_selected_ids(&selected, &sc_opts, offered)?;
    Ok(RemoteDesktopPickerDecision::Accepted {
        granted_devices,
        selected_ids: selected,
        persist: persist && options.allow_persist,
    })
}

pub async fn run_remote_desktop_picker_dialog(
    transport: &dyn PortalPickerTransport,
    request_id: &str,
    app_id: &str,
    options: &RemoteDesktopPickerOptions,
    candidates: &[PortalCandidate],
    cancel_token: &RequestCancelToken,
) -> Result<RemoteDesktopPickerDecision, PickerError> {
    if cancel_token.is_cancelled() {
        return Ok(RemoteDesktopPickerDecision::Cancelled);
    }
    let options_json = serde_json::to_string(options)?;
    let candidates_json = serde_json::to_string(candidates)?;
    let pick_fut =
        transport.pick_remote_desktop(request_id, app_id, &options_json, &candidates_json);

    tokio::select! {
        biased;
        () = cancel_token.cancelled() => {
            if let Err(err) = transport.cancel_pick(request_id).await {
                warn!(
                    request_id,
                    error = %err,
                    "failed to send CancelPick after remote desktop Request.Close()"
                );
            }
            Ok(RemoteDesktopPickerDecision::Cancelled)
        }
        result = pick_fut => {
            let (accepted, selected_ids_json, granted_devices, persist) = result?;
            validate_remote_desktop_response(
                accepted,
                &selected_ids_json,
                granted_devices,
                persist,
                options,
                candidates,
            )
        }
    }
}

pub fn validate_input_capture_response(
    accepted: bool,
    granted_capabilities: u32,
    persist: bool,
    options: &InputCapturePickerOptions,
) -> Result<InputCapturePickerDecision, PickerError> {
    if !accepted {
        return Ok(InputCapturePickerDecision::Cancelled);
    }
    if granted_capabilities == 0 || (granted_capabilities & !options.capabilities) != 0 {
        return Err(PickerError::InvalidSelection(format!(
            "picker returned invalid input capture capabilities {granted_capabilities} (requested {})",
            options.capabilities
        )));
    }
    Ok(InputCapturePickerDecision::Accepted {
        granted_capabilities,
        persist: persist && options.allow_persist,
    })
}

pub async fn run_input_capture_picker_dialog(
    transport: &dyn PortalPickerTransport,
    request_id: &str,
    app_id: &str,
    options: &InputCapturePickerOptions,
    cancel_token: &RequestCancelToken,
) -> Result<InputCapturePickerDecision, PickerError> {
    if cancel_token.is_cancelled() {
        return Ok(InputCapturePickerDecision::Cancelled);
    }
    let options_json = serde_json::to_string(options)?;
    let pick_fut = transport.pick_input_capture(request_id, app_id, &options_json);

    tokio::select! {
        biased;
        () = cancel_token.cancelled() => {
            if let Err(err) = transport.cancel_pick(request_id).await {
                warn!(
                    request_id,
                    error = %err,
                    "failed to send CancelPick after input capture Request.Close()"
                );
            }
            Ok(InputCapturePickerDecision::Cancelled)
        }
        result = pick_fut => {
            let (accepted, granted_capabilities, persist) = result?;
            validate_input_capture_response(accepted, granted_capabilities, persist, options)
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

    fn make_method_error(error_name: &str, detail: &str) -> zbus::Error {
        let call = zbus::Message::method_call(PORTAL_PICKER_OBJECT_PATH, "PickSources")
            .expect("build method call")
            .build(&())
            .expect("finalize method call");
        let reply = zbus::Message::error(&call.header(), error_name)
            .expect("build error reply")
            .build(&detail)
            .expect("finalize error reply");
        zbus::Error::from(reply)
    }

    #[test]
    fn classifies_missing_picker_dbus_errors_as_unavailable() {
        for missing_name in [
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
        ] {
            let err = classify_picker_dbus_error(make_method_error(missing_name, "not owned"));
            assert!(
                matches!(
                    err,
                    PickerError::Unavailable(ref msg)
                        if msg == "kylver-shell portal picker is not running"
                ),
                "expected Unavailable for {missing_name}, got {err:?}"
            );
        }

        let denied_name = "org.freedesktop.DBus.Error.AccessDenied";
        let denied = classify_picker_dbus_error(make_method_error(denied_name, "denied"));
        assert!(
            matches!(
                denied,
                PickerError::Dbus(zbus::Error::MethodError(ref name, Some(ref detail), _))
                    if name.as_str() == denied_name && detail == "denied"
            ),
            "expected Dbus MethodError for {denied_name}, got {denied:?}"
        );

        let other = classify_picker_dbus_error(zbus::Error::InvalidReply);
        assert!(
            matches!(other, PickerError::Dbus(zbus::Error::InvalidReply)),
            "expected Dbus(InvalidReply), got {other:?}"
        );
    }
}
