// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, oneshot};

use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;

mod bus;

pub const PORTAL_PICKER_BUS_NAME: &str = "org.kylver.Shell.PortalPicker";
pub const PORTAL_PICKER_OBJECT_PATH: &str = "/org/kylver/Shell/PortalPicker";
pub const PORTAL_PICKER_INTERFACE: &str = "org.kylver.Shell.PortalPicker";

const MAX_REQUEST_ID_BYTES: usize = 256;
const MAX_OPTIONS_JSON_BYTES: usize = 16 * 1024;
const MAX_CANDIDATES_JSON_BYTES: usize = 512 * 1024;
const MAX_CANDIDATES: usize = 256;
const MAX_WALLPAPER_FILENAME_BYTES: usize = 256;
const MAX_PREVIEW_PATH_BYTES: usize = 4096;

pub const WALLPAPER_PREVIEW_CONFIRM_ID: &str = "wallpaper";

const fn default_true() -> bool {
    true
}

const fn default_cursor_mode() -> u32 {
    1
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.kylver.Shell.PortalPicker.Error")]
pub enum PortalPickerDbusError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Unauthorized(String),
    InvalidArgs(String),
    Cancelled(String),
    Failed(String),
}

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
    #[serde(default = "default_true")]
    pub allow_monitors: bool,
    #[serde(default = "default_true")]
    pub allow_windows: bool,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub allow_persist: bool,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PortalPickerMode {
    #[default]
    ScreenCast,
    WallpaperPreview,
}

impl PortalPickerMode {
    #[must_use]
    pub const fn is_screen_cast(&self) -> bool {
        matches!(self, Self::ScreenCast)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperPreviewSpec {
    pub target: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_path: Option<String>,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalPickerRequest {
    pub request_id: String,
    pub app_id: String,
    #[serde(default, skip_serializing_if = "PortalPickerMode::is_screen_cast")]
    pub mode: PortalPickerMode,
    pub allow_monitors: bool,
    pub allow_windows: bool,
    pub multiple: bool,
    pub allow_persist: bool,
    pub cursor_mode: u32,
    pub candidates: Vec<PortalCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<WallpaperPreviewSpec>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalPickerSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<PortalPickerRequest>,
    pub queue_len: usize,
}

fn candidate_window_icon(
    candidate: &PortalCandidate,
    open_windows: &[crate::launcher::OpenWindowEntry],
    apps: &[crate::launcher::DesktopApp],
) -> (Option<String>, Option<String>) {
    let app_id = candidate.app_id.as_deref().unwrap_or("").trim();
    let title = candidate.title.trim();
    let mut matched = open_windows
        .iter()
        .filter(|w| w.app_id.trim() == app_id && w.title.trim() == title);
    if let Some(first) = matched.next() {
        let same_icon = matched
            .all(|other| other.icon_name == first.icon_name && other.icon_path == first.icon_path);
        if same_icon && (first.icon_name.is_some() || first.icon_path.is_some()) {
            return (first.icon_name.clone(), first.icon_path.clone());
        }
    }
    let desktop = crate::launcher::find_desktop_app_for_window(apps, app_id);
    let icon_name = desktop
        .map(|app| app.icon_name.clone())
        .filter(|s| !s.is_empty());
    let icon_path = desktop
        .and_then(|app| app.icon_path.as_ref())
        .map(|p| p.to_string_lossy().into_owned());
    (icon_name, icon_path)
}

pub fn enrich_portal_picker_snapshot_from_launcher(
    snapshot: &mut PortalPickerSnapshot,
    launcher: &crate::launcher::LauncherSnapshot,
) -> bool {
    let Some(req) = snapshot.active.as_mut() else {
        return false;
    };
    let mut changed = false;
    for candidate in &mut req.candidates {
        if candidate.kind != PortalSourceKind::Window {
            continue;
        }
        if candidate.icon_name.is_some() || candidate.icon_path.is_some() {
            continue;
        }
        let (icon_name, icon_path) =
            candidate_window_icon(candidate, &launcher.open_windows, &launcher.apps);
        if icon_name.is_some() || icon_path.is_some() {
            candidate.icon_name = icon_name;
            candidate.icon_path = icon_path;
            changed = true;
        }
    }
    changed
}

pub type PortalPickerReply = Result<(bool, String, bool), PortalPickerDbusError>;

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
        mode: PortalPickerMode::ScreenCast,
        allow_monitors: options.allow_monitors,
        allow_windows: options.allow_windows,
        multiple: options.multiple,
        allow_persist: options.allow_persist,
        cursor_mode: options.cursor_mode,
        candidates,
        wallpaper: None,
    })
}

fn validate_wallpaper_target(target: &str) -> Result<&str, PortalPickerDbusError> {
    match target {
        "background" | "lockscreen" | "both" => Ok(target),
        _ => Err(PortalPickerDbusError::InvalidArgs(format!(
            "invalid wallpaper preview target `{target}`"
        ))),
    }
}

fn validate_preview_text(raw: &str, max_bytes: usize) -> Result<String, PortalPickerDbusError> {
    if raw.len() > max_bytes || raw.chars().any(char::is_control) {
        return Err(PortalPickerDbusError::InvalidArgs(
            "invalid wallpaper preview metadata".to_owned(),
        ));
    }
    Ok(raw.to_owned())
}

pub fn parse_wallpaper_preview_payload(
    request_id: String,
    app_id: String,
    target: String,
    options_json: &str,
) -> Result<PortalPickerRequest, PortalPickerDbusError> {
    let _ = validate_request_id(&request_id)?;
    let _ = validate_wallpaper_target(&target)?;
    if options_json.len() > MAX_OPTIONS_JSON_BYTES {
        return Err(PortalPickerDbusError::InvalidArgs(
            "options_json exceeds maximum allowed size".to_owned(),
        ));
    }

    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct RawWallpaperOptions {
        filename: String,
        preview_path: Option<String>,
        width: u32,
        height: u32,
    }

    let raw: RawWallpaperOptions = if options_json.trim().is_empty() {
        RawWallpaperOptions::default()
    } else {
        serde_json::from_str(options_json).map_err(|e| {
            PortalPickerDbusError::InvalidArgs(format!("invalid wallpaper options_json: {e}"))
        })?
    };

    let filename = validate_preview_text(raw.filename.trim(), MAX_WALLPAPER_FILENAME_BYTES)?;
    let preview_path = match raw
        .preview_path
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        Some(path) => {
            let validated = validate_preview_text(&path, MAX_PREVIEW_PATH_BYTES)?;
            if !std::path::Path::new(&validated).is_absolute() {
                return Err(PortalPickerDbusError::InvalidArgs(
                    "wallpaper preview_path must be absolute".to_owned(),
                ));
            }
            Some(validated)
        }
        None => None,
    };

    Ok(PortalPickerRequest {
        request_id,
        app_id,
        mode: PortalPickerMode::WallpaperPreview,
        allow_monitors: false,
        allow_windows: false,
        multiple: false,
        allow_persist: false,
        cursor_mode: 1,
        candidates: Vec::new(),
        wallpaper: Some(WallpaperPreviewSpec {
            target,
            filename,
            preview_path,
            width: raw.width,
            height: raw.height,
        }),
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
        if self.mode == PortalPickerMode::WallpaperPreview {
            return if selected_ids
                .iter()
                .any(|id| id == WALLPAPER_PREVIEW_CONFIRM_ID)
            {
                vec![WALLPAPER_PREVIEW_CONFIRM_ID.to_owned()]
            } else {
                Vec::new()
            };
        }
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

    #[zbus(name = "PreviewWallpaper")]
    async fn preview_wallpaper(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        request_id: String,
        app_id: String,
        target: String,
        options_json: String,
    ) -> Result<bool, PortalPickerDbusError> {
        verify_sender_is_self_uid(conn, &header).await?;
        let request = parse_wallpaper_preview_payload(request_id, app_id, target, &options_json)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        self.inner.enqueue(request, Some(reply_tx))?;
        match reply_rx.await {
            Ok(Ok((accepted, _, _))) => Ok(accepted),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(PortalPickerDbusError::Cancelled(
                "Portal wallpaper preview request dropped".to_owned(),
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

    #[must_use]
    pub fn snapshot(&self) -> PortalPickerSnapshot {
        self.inner.snapshot()
    }

    pub fn subscribe(&self, callback: impl Fn(&PortalPickerSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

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

    pub fn confirm(&self, request_id: &str, selected_ids: Vec<String>, persist: bool) -> bool {
        self.inner.confirm(request_id, selected_ids, persist)
    }

    pub fn cancel(&self, request_id: &str) -> bool {
        self.inner.cancel(request_id)
    }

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
