// SPDX-License-Identifier: MIT

//! Session D-Bus ScreenCast source-picker service (`org.kylver.Shell.PortalPicker`).
//!
//! Exports `org.kylver.Shell.PortalPicker` at `/org/kylver/Shell/PortalPicker` on the user's
//! session D-Bus so `kylver-portal` can trigger interactive monitor/window selection inside
//! `kylver-shell` without hitting the compositor's 1.5 s control-IPC timeout. Every incoming
//! D-Bus method call verifies that the caller's Unix UID matches the current user's UID via
//! `org.freedesktop.DBus.GetConnectionUnixUser` using 100% safe Rust (`rustix::process::getuid`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, oneshot};

use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;

mod bus;

/// Well-known session D-Bus service name exported by `kylver-shell` for ScreenCast source picking.
pub const PORTAL_PICKER_BUS_NAME: &str = "org.kylver.Shell.PortalPicker";
/// Session D-Bus object path exported by [`PortalPickerService`].
pub const PORTAL_PICKER_OBJECT_PATH: &str = "/org/kylver/Shell/PortalPicker";
/// D-Bus interface name implemented by [`PortalPickerService`].
pub const PORTAL_PICKER_INTERFACE: &str = "org.kylver.Shell.PortalPicker";

const MAX_REQUEST_ID_BYTES: usize = 256;
const MAX_OPTIONS_JSON_BYTES: usize = 16 * 1024;
const MAX_CANDIDATES_JSON_BYTES: usize = 512 * 1024;
const MAX_CANDIDATES: usize = 256;

const fn default_true() -> bool {
    true
}

const fn default_cursor_mode() -> u32 {
    1
}

/// D-Bus errors returned by `org.kylver.Shell.PortalPicker`.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.kylver.Shell.PortalPicker.Error")]
pub enum PortalPickerDbusError {
    /// Underlying `zbus` transport or wire error.
    #[zbus(error)]
    ZBus(zbus::Error),
    /// Caller Unix UID does not match the current user's UID.
    Unauthorized(String),
    /// Request identifier, options JSON, or candidates JSON failed validation.
    InvalidArgs(String),
    /// Picker request was cancelled due to service shutdown or request drop.
    Cancelled(String),
    /// Internal portal picker failure.
    Failed(String),
}

/// Kind of shareable screen capture target offered in the portal source picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PortalSourceKind {
    /// Physical or virtual display output (`wl_output`).
    Monitor,
    /// Open toplevel application window.
    Window,
}

/// Single selectable monitor or window candidate shown in the ScreenCast source picker.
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
    /// Optional path to a downscaled preview thumbnail image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_path: Option<String>,
}

/// JSON options payload accepted by `org.kylver.Shell.PortalPicker.PickSources`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalPickerOptions {
    /// Whether monitor sources are permitted.
    #[serde(default = "default_true")]
    pub allow_monitors: bool,
    /// Whether window sources are permitted.
    #[serde(default = "default_true")]
    pub allow_windows: bool,
    /// Whether the user may select multiple sources simultaneously.
    #[serde(default)]
    pub multiple: bool,
    /// Whether the `"Remember this selection"` persistence toggle should be offered.
    #[serde(default)]
    pub allow_persist: bool,
    /// Requested cursor mode bitmask (`1` Hidden, `2` Embedded, `4` Metadata).
    #[serde(default = "default_cursor_mode")]
    pub cursor_mode: u32,
}

impl Default for PortalPickerOptions {
    fn default() -> Self {
        Self {
            allow_monitors: true,
            allow_windows: true,
            multiple: false,
            allow_persist: false,
            cursor_mode: default_cursor_mode(),
        }
    }
}

/// Active or queued ScreenCast source-picker request awaiting user decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalPickerRequest {
    /// Unique caller-assigned request identifier.
    pub request_id: String,
    /// Requesting application identifier (may be empty for unsandboxed apps).
    pub app_id: String,
    /// Whether monitor sources may be selected.
    pub allow_monitors: bool,
    /// Whether window sources may be selected.
    pub allow_windows: bool,
    /// Whether multiple sources may be selected simultaneously.
    pub multiple: bool,
    /// Whether `"Remember this selection"` persistence is offered.
    pub allow_persist: bool,
    /// Requested cursor mode bitmask (`1` Hidden, `2` Embedded, `4` Metadata).
    pub cursor_mode: u32,
    /// Candidate monitors and/or windows available for selection.
    pub candidates: Vec<PortalCandidate>,
}

/// Reactive snapshot of the portal source picker queue.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalPickerSnapshot {
    /// Currently active picker request at the front of the queue, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<PortalPickerRequest>,
    /// Total number of pending picker requests (including `active`).
    pub queue_len: usize,
}

/// Reply payload resolved for a single `PickSources` D-Bus invocation:
/// `(accepted, selected_ids_json, persist)`.
pub type PortalPickerReply = Result<(bool, String, bool), PortalPickerDbusError>;

/// Validates a portal picker `request_id` (non-empty, bounded length, no NUL/control characters).
///
/// # Errors
/// Returns [`PortalPickerDbusError::InvalidArgs`] if `request_id` is empty, oversized, or contains
/// control characters.
pub fn validate_request_id(request_id: &str) -> Result<&str, PortalPickerDbusError> {
    if !(1..=MAX_REQUEST_ID_BYTES).contains(&request_id.len())
        || request_id.chars().any(char::is_control)
    {
        return Err(PortalPickerDbusError::InvalidArgs(
            "invalid portal picker request_id".to_owned(),
        ));
    }
    Ok(request_id)
}

/// Parses and validates `PickSources` wire arguments into a [`PortalPickerRequest`].
///
/// # Errors
/// Returns [`PortalPickerDbusError::InvalidArgs`] if any field exceeds size/count limits or fails
/// JSON deserialization.
pub fn parse_pick_sources_payload(
    request_id: String,
    app_id: String,
    options_json: &str,
    candidates_json: &str,
) -> Result<PortalPickerRequest, PortalPickerDbusError> {
    let _ = validate_request_id(&request_id)?;
    if options_json.len() > MAX_OPTIONS_JSON_BYTES {
        return Err(PortalPickerDbusError::InvalidArgs(
            "options_json exceeds maximum allowed size".to_owned(),
        ));
    }
    if candidates_json.len() > MAX_CANDIDATES_JSON_BYTES {
        return Err(PortalPickerDbusError::InvalidArgs(
            "candidates_json exceeds maximum allowed size".to_owned(),
        ));
    }

    let options: PortalPickerOptions = if options_json.trim().is_empty() {
        PortalPickerOptions::default()
    } else {
        serde_json::from_str(options_json)
            .map_err(|e| PortalPickerDbusError::InvalidArgs(format!("invalid options_json: {e}")))?
    };

    let candidates: Vec<PortalCandidate> = if candidates_json.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(candidates_json).map_err(|e| {
            PortalPickerDbusError::InvalidArgs(format!("invalid candidates_json: {e}"))
        })?
    };
    if candidates.len() > MAX_CANDIDATES {
        return Err(PortalPickerDbusError::InvalidArgs(format!(
            "too many candidates ({} > {MAX_CANDIDATES})",
            candidates.len()
        )));
    }
    if candidates.iter().any(|c| c.id.is_empty()) {
        return Err(PortalPickerDbusError::InvalidArgs(
            "candidate id cannot be empty".to_owned(),
        ));
    }

    Ok(PortalPickerRequest {
        request_id,
        app_id,
        allow_monitors: options.allow_monitors,
        allow_windows: options.allow_windows,
        multiple: options.multiple,
        allow_persist: options.allow_persist,
        cursor_mode: options.cursor_mode,
        candidates,
    })
}

type Subscriber = Arc<dyn Fn(&PortalPickerSnapshot) + Send + Sync>;

impl PortalPickerRequest {
    fn allows_candidate(&self, id: &str) -> bool {
        let Some(candidate) = self.candidates.iter().find(|c| c.id == id) else {
            return false;
        };
        match candidate.kind {
            PortalSourceKind::Monitor => self.allow_monitors,
            PortalSourceKind::Window => self.allow_windows,
        }
    }

    fn normalize_selection(&self, selected_ids: Vec<String>) -> Vec<String> {
        let mut normalized = Vec::new();
        for id in selected_ids {
            if id.is_empty() || normalized.contains(&id) {
                continue;
            }
            if !self.allows_candidate(&id) {
                continue;
            }
            normalized.push(id);
            if !self.multiple {
                break;
            }
        }
        normalized
    }
}

struct RequestEntry {
    request: PortalPickerRequest,
    reply_tx: Option<oneshot::Sender<PortalPickerReply>>,
}

struct PortalPickerState {
    queue: VecDeque<RequestEntry>,
}

impl PortalPickerState {
    fn snapshot(&self) -> PortalPickerSnapshot {
        PortalPickerSnapshot {
            active: self.queue.front().map(|entry| entry.request.clone()),
            queue_len: self.queue.len(),
        }
    }
}

struct PortalPickerInner {
    state: RwLock<PortalPickerState>,
    subscribers: Mutex<Vec<Subscriber>>,
    stopped: AtomicBool,
    stop_notify: Notify,
}

impl PortalPickerInner {
    fn snapshot(&self) -> PortalPickerSnapshot {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    fn notify(&self) {
        let snap = self.snapshot();
        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in listeners {
            cb(&snap);
        }
    }

    fn enqueue(
        &self,
        request: PortalPickerRequest,
        reply_tx: Option<oneshot::Sender<PortalPickerReply>>,
    ) -> Result<(), PortalPickerDbusError> {
        {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st
                .queue
                .iter()
                .any(|entry| entry.request.request_id == request.request_id)
            {
                return Err(PortalPickerDbusError::InvalidArgs(format!(
                    "duplicate portal picker request_id: {}",
                    request.request_id
                )));
            }
            st.queue.push_back(RequestEntry { request, reply_tx });
        }
        self.notify();
        Ok(())
    }

    fn confirm(&self, request_id: &str, selected_ids: Vec<String>, persist: bool) -> bool {
        if request_id.is_empty() {
            return false;
        }

        let resolved = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(pos) = st
                .queue
                .iter()
                .position(|entry| entry.request.request_id == request_id)
            else {
                return false;
            };

            let req = &st.queue[pos].request;
            let normalized = req.normalize_selection(selected_ids);
            if normalized.is_empty() {
                return false;
            }
            let effective_persist = persist && req.allow_persist;
            let Ok(selected_json) = serde_json::to_string(&normalized) else {
                return false;
            };
            let entry = st.queue.remove(pos);
            entry.map(|e| (e.reply_tx, selected_json, effective_persist))
        };

        if let Some((reply_tx, selected_json, effective_persist)) = resolved {
            if let Some(tx) = reply_tx {
                let _ = tx.send(Ok((true, selected_json, effective_persist)));
            }
            self.notify();
            true
        } else {
            false
        }
    }

    fn cancel(&self, request_id: &str) -> bool {
        if request_id.is_empty() {
            return false;
        }

        let removed = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.queue
                .iter()
                .position(|entry| entry.request.request_id == request_id)
                .and_then(|pos| st.queue.remove(pos))
        };

        if let Some(entry) = removed {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Ok((false, "[]".to_owned(), false)));
            }
            self.notify();
            true
        } else {
            false
        }
    }

    fn drain_pending_shutdown(&self) -> bool {
        let entries: Vec<RequestEntry> = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.queue.drain(..).collect()
        };
        let had_entries = !entries.is_empty();
        for entry in entries {
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(Err(PortalPickerDbusError::Cancelled(
                    "Portal picker service shutting down".to_owned(),
                )));
            }
        }
        had_entries
    }
}

impl Drop for PortalPickerInner {
    fn drop(&mut self) {
        let _ = self.drain_pending_shutdown();
    }
}

async fn verify_sender_is_self_uid(
    conn: &Connection,
    header: &zbus::message::Header<'_>,
) -> Result<(), PortalPickerDbusError> {
    let sender = header
        .sender()
        .ok_or_else(|| PortalPickerDbusError::Unauthorized("missing D-Bus sender".to_owned()))?;
    let dbus = DBusProxy::new(conn)
        .await
        .map_err(|e| PortalPickerDbusError::Failed(format!("DBusProxy failed: {e}")))?;
    let caller_uid = dbus
        .get_connection_unix_user(BusName::from(sender.clone()))
        .await
        .map_err(|e| PortalPickerDbusError::Failed(format!("GetConnectionUnixUser failed: {e}")))?;
    let current_uid = rustix::process::getuid().as_raw();
    if caller_uid != current_uid {
        return Err(PortalPickerDbusError::Unauthorized(format!(
            "unauthorized PortalPicker caller uid {caller_uid} (expected uid {current_uid})"
        )));
    }
    Ok(())
}

struct PortalPickerDbusInterface {
    inner: Arc<PortalPickerInner>,
}

#[zbus::interface(name = "org.kylver.Shell.PortalPicker")]
impl PortalPickerDbusInterface {
    #[zbus(name = "PickSources")]
    async fn pick_sources(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        request_id: String,
        app_id: String,
        options_json: String,
        candidates_json: String,
    ) -> Result<(bool, String, bool), PortalPickerDbusError> {
        verify_sender_is_self_uid(conn, &header).await?;
        let request =
            parse_pick_sources_payload(request_id, app_id, &options_json, &candidates_json)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        self.inner.enqueue(request, Some(reply_tx))?;
        match reply_rx.await {
            Ok(result) => result,
            Err(_) => Err(PortalPickerDbusError::Cancelled(
                "Portal picker request dropped".to_owned(),
            )),
        }
    }

    #[zbus(name = "CancelPick")]
    async fn cancel_pick(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        request_id: String,
    ) -> Result<(), PortalPickerDbusError> {
        verify_sender_is_self_uid(conn, &header).await?;
        let _ = validate_request_id(&request_id)?;
        let _ = self.inner.cancel(&request_id);
        Ok(())
    }
}

/// Session D-Bus ScreenCast source-picker service for `kylver-shell`.
#[derive(Clone)]
pub struct PortalPickerService {
    inner: Arc<PortalPickerInner>,
}

impl Default for PortalPickerService {
    fn default() -> Self {
        Self::offline()
    }
}

impl PortalPickerService {
    /// Creates an offline [`PortalPickerService`] without connecting to the session D-Bus (ideal
    /// for unit tests and headless execution).
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(PortalPickerInner {
                state: RwLock::new(PortalPickerState {
                    queue: VecDeque::new(),
                }),
                subscribers: Mutex::new(Vec::new()),
                stopped: AtomicBool::new(false),
                stop_notify: Notify::new(),
            }),
        }
    }

    /// Returns a cloned snapshot of the active request and queue depth.
    #[must_use]
    pub fn snapshot(&self) -> PortalPickerSnapshot {
        self.inner.snapshot()
    }

    /// Registers a reactive listener notified whenever the picker queue changes.
    pub fn subscribe(&self, callback: impl Fn(&PortalPickerSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    /// Exports `org.kylver.Shell.PortalPicker` at `/org/kylver/Shell/PortalPicker` on the user's
    /// session D-Bus on `rt` and forwards state changes to `on_change`.
    ///
    /// Degrades gracefully if the session bus is unavailable.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(PortalPickerSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        self.inner.stopped.store(false, Ordering::Release);
        self.subscribe(move |snap| on_change(snap.clone()));
        let inner = Arc::clone(&self.inner);
        rt.spawn(bus::serve(inner, running))
    }

    /// Confirms the request identified by `request_id` with `selected_ids` and `persist`,
    /// resolving the waiting `PickSources` D-Bus reply and advancing the queue.
    ///
    /// Returns `true` if `request_id` was found and resolved with at least one valid candidate ID.
    pub fn confirm(&self, request_id: &str, selected_ids: Vec<String>, persist: bool) -> bool {
        self.inner.confirm(request_id, selected_ids, persist)
    }

    /// Cancels the request identified by `request_id`, resolving `PickSources` with
    /// `(false, "[]", false)` and advancing the queue.
    ///
    /// Returns `true` if a matching request was removed.
    pub fn cancel(&self, request_id: &str) -> bool {
        self.inner.cancel(request_id)
    }

    /// Enqueues a synthetic [`PortalPickerRequest`] directly (useful for deterministic offline
    /// unit tests without a session bus).
    #[must_use]
    pub fn enqueue_test_request(
        &self,
        request: PortalPickerRequest,
    ) -> oneshot::Receiver<PortalPickerReply> {
        let (tx, rx) = oneshot::channel();
        if let Err(err) = self.inner.enqueue(request, Some(tx)) {
            let (err_tx, err_rx) = oneshot::channel();
            let _ = err_tx.send(Err(err));
            return err_rx;
        }
        rx
    }

    /// Stops the D-Bus loop (if running) and cancels all pending picker requests with a shutdown
    /// error so awaiting callers never hang.
    pub fn stop(&self) {
        self.inner.stopped.store(true, Ordering::Release);
        self.inner.stop_notify.notify_waiters();
        if self.inner.drain_pending_shutdown() {
            self.inner.notify();
        }
    }
}

#[cfg(test)]
mod tests;
