// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use thiserror::Error;
use tracing::{debug, warn};
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use crate::{
    PORTAL_OBJECT_PATH,
    picker_client::{
        DbusPickerClient, OfferedCandidate, PortalPickerTransport, ThumbnailDirGuard,
        populate_thumbnails_from_wayland,
    },
    request::{
        PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS, PortalCallContext, RequestCancelToken,
        RequestRegistry, SessionRegistry, caller_matches_owner, validate_owned_object_path,
    },
    restore_tokens::RestoreTokenStore,
    wayland_capture::{CaptureCatalog, CursorMode},
};

mod live;
mod selection;
mod start;
mod stream;

pub use live::LiveScreenCastMediaBackend;
pub use selection::{
    ResolvedCaptureSource, SelectSourcesParams, match_restore_record_to_catalog,
    parse_select_sources_options,
};
use start::StartRequest;
pub use stream::{ScreenCastStreamInfo, StartedMediaStream, encode_streams_owned_value};

pub const SCREENCAST_VERSION: u32 = 5;

pub const SOURCE_TYPE_MONITOR: u32 = 1;

pub const SOURCE_TYPE_WINDOW: u32 = 2;

pub const AVAILABLE_SOURCE_TYPES: u32 = SOURCE_TYPE_MONITOR | SOURCE_TYPE_WINDOW;

pub const CURSOR_MODE_HIDDEN: u32 = 1;

pub const CURSOR_MODE_EMBEDDED: u32 = 2;

pub const CURSOR_MODE_METADATA: u32 = 4;

pub const AVAILABLE_CURSOR_MODES: u32 =
    CURSOR_MODE_HIDDEN | CURSOR_MODE_EMBEDDED | CURSOR_MODE_METADATA;

pub const NODE_ID_ASSIGN_TIMEOUT: Duration = Duration::from_secs(5);

pub const INITIAL_CONSTRAINTS_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenCastPhase {
    Created,
    SourcesSelected,
    Starting,
    Started,
    Closed,
}

#[derive(Debug, Error)]
pub enum ScreenCastError {
    #[error("invalid ScreenCast option: {0}")]
    InvalidOption(String),
    #[error("ScreenCast media backend error: {0}")]
    Media(String),
    #[error("ScreenCast start cancelled")]
    Cancelled,
    #[error("timed out waiting for PipeWire stream node_id after {0:?}")]
    NodeIdTimeout(Duration),
}

pub type MediaFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ScreenCastError>> + Send + 'a>>;

pub trait ScreenCastMediaBackend: Send + Sync {
    fn catalog(&self) -> Result<CaptureCatalog, ScreenCastError>;

    fn populate_thumbnails<'a>(
        &'a self,
        offered: &'a mut [OfferedCandidate],
        thumb_dir: &'a ThumbnailDirGuard,
        cancel_token: &'a RequestCancelToken,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

    fn start_stream<'a>(
        &'a self,
        session_label: String,
        stream_index: usize,
        source: ResolvedCaptureSource,
        cursor_mode: CursorMode,
        cancel_token: RequestCancelToken,
        on_target_closed: Arc<dyn Fn() + Send + Sync>,
    ) -> MediaFuture<'a, StartedMediaStream>;
}

impl ScreenCastMediaBackend for LiveScreenCastMediaBackend {
    fn catalog(&self) -> Result<CaptureCatalog, ScreenCastError> {
        let wl = self.ensure_wayland()?;
        Ok(wl.catalog())
    }

    fn populate_thumbnails<'a>(
        &'a self,
        offered: &'a mut [OfferedCandidate],
        thumb_dir: &'a ThumbnailDirGuard,
        cancel_token: &'a RequestCancelToken,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let Ok(wl) = self.ensure_wayland() else {
                return;
            };
            populate_thumbnails_from_wayland(offered, thumb_dir, &wl, cancel_token).await;
        })
    }

    fn start_stream<'a>(
        &'a self,
        session_label: String,
        stream_index: usize,
        source: ResolvedCaptureSource,
        cursor_mode: CursorMode,
        cancel_token: RequestCancelToken,
        on_target_closed: Arc<dyn Fn() + Send + Sync>,
    ) -> MediaFuture<'a, StartedMediaStream> {
        let request = live::StreamRequest {
            session_label,
            stream_index,
            source,
            cursor_mode,
            cancel_token,
            on_target_closed,
        };
        Box::pin(self.start_live_stream(request))
    }
}

enum SessionState {
    Created,
    SourcesSelected(SelectSourcesParams),
    Starting { cancel: RequestCancelToken },
    Started { streams: Vec<StartedMediaStream> },
}

impl SessionState {
    const fn phase(&self) -> ScreenCastPhase {
        match self {
            Self::Created => ScreenCastPhase::Created,
            Self::SourcesSelected(_) => ScreenCastPhase::SourcesSelected,
            Self::Starting { .. } => ScreenCastPhase::Starting,
            Self::Started { .. } => ScreenCastPhase::Started,
        }
    }
}

struct ScreenCastSessionRecord {
    owner_app_id: String,
    owner_bus_name: Option<String>,
    state: SessionState,
}

pub(crate) trait RemoteDesktopSelectSourcesHook: Send + Sync {
    fn try_select_sources(
        &self,
        caller_bus_name: Option<&str>,
        session_handle: &str,
        app_id: &str,
        params: SelectSourcesParams,
    ) -> Option<u32>;
}

#[derive(Clone)]
pub struct ScreenCastBackend {
    requests: RequestRegistry,
    sessions_registry: SessionRegistry,
    sessions: Arc<Mutex<HashMap<String, ScreenCastSessionRecord>>>,
    restore_store: Arc<Mutex<RestoreTokenStore>>,
    media: Arc<dyn ScreenCastMediaBackend>,
    picker: Arc<dyn PortalPickerTransport>,
    thumb_root_override: Option<std::path::PathBuf>,
    live_media: Option<Arc<LiveScreenCastMediaBackend>>,
    remote_desktop_hook: Arc<Mutex<Option<Arc<dyn RemoteDesktopSelectSourcesHook>>>>,
}

impl ScreenCastBackend {
    #[must_use]
    pub fn live(
        connection: Connection,
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        live_media: Arc<LiveScreenCastMediaBackend>,
    ) -> Self {
        let media: Arc<dyn ScreenCastMediaBackend> =
            Arc::clone(&live_media) as Arc<dyn ScreenCastMediaBackend>;
        let picker: Arc<dyn PortalPickerTransport> = Arc::new(DbusPickerClient::new(connection));
        Self {
            requests,
            sessions_registry,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            restore_store: Arc::new(Mutex::new(RestoreTokenStore::load_default())),
            media,
            picker,
            thumb_root_override: None,
            live_media: Some(live_media),
            remote_desktop_hook: Arc::new(Mutex::new(None)),
        }
    }

    #[must_use]
    pub fn with_components(
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        restore_store: RestoreTokenStore,
        media: Arc<dyn ScreenCastMediaBackend>,
        picker: Arc<dyn PortalPickerTransport>,
    ) -> Self {
        Self {
            requests,
            sessions_registry,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            restore_store: Arc::new(Mutex::new(restore_store)),
            media,
            picker,
            thumb_root_override: None,
            live_media: None,
            remote_desktop_hook: Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) fn set_remote_desktop_hook(&self, hook: Arc<dyn RemoteDesktopSelectSourcesHook>) {
        *self
            .remote_desktop_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    pub(crate) fn restore_store(&self) -> Arc<Mutex<RestoreTokenStore>> {
        Arc::clone(&self.restore_store)
    }

    pub(crate) fn media(&self) -> Arc<dyn ScreenCastMediaBackend> {
        Arc::clone(&self.media)
    }

    pub(crate) fn picker(&self) -> Arc<dyn PortalPickerTransport> {
        Arc::clone(&self.picker)
    }

    pub(crate) fn thumb_root_override(&self) -> Option<std::path::PathBuf> {
        self.thumb_root_override.clone()
    }

    #[must_use]
    pub fn with_thumbnail_root(mut self, root: std::path::PathBuf) -> Self {
        self.thumb_root_override = Some(root);
        self
    }

    #[must_use]
    pub fn session_phase(&self, session_handle: &str) -> Option<ScreenCastPhase> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_handle)
            .map(|rec| rec.state.phase())
    }

    pub async fn register(&self, connection: &Connection) -> zbus::Result<()> {
        let iface = ScreenCastDbusInterface {
            backend: self.clone(),
            connection: Some(connection.clone()),
        };
        let _ = connection
            .object_server()
            .at(PORTAL_OBJECT_PATH, iface)
            .await?;
        Ok(())
    }

    pub fn shutdown_media(&self) {
        if let Some(live) = &self.live_media {
            live.shutdown();
        }
    }

    pub async fn create_session(
        &self,
        connection: Option<&Connection>,
        owner_bus_name: Option<String>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        if validate_owned_object_path(&handle).is_err() {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        let Ok(validated_session) = validate_owned_object_path(&session_handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let session_key = validated_session.to_string();

        // Reserve session slot before exporting D-Bus Session object.
        {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.contains_key(&session_key) {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
            guard.insert(
                session_key.clone(),
                ScreenCastSessionRecord {
                    owner_app_id: app_id,
                    owner_bus_name: owner_bus_name.clone(),
                    state: SessionState::Created,
                },
            );
        }

        let on_close = self.close_callback(session_key.clone());
        let reg_res = match connection {
            Some(conn) => {
                self.sessions_registry
                    .register_dbus(conn.clone(), validated_session, owner_bus_name, on_close)
                    .await
            }
            None => {
                self.sessions_registry
                    .register_local(validated_session, owner_bus_name, on_close)
            }
        };

        if let Err(err) = reg_res {
            warn!(session = %session_key, error = %err, "failed to register ScreenCast Session");
            let _ = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_key);
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }

        (PORTAL_RESPONSE_SUCCESS, HashMap::new())
    }

    fn close_callback(&self, key_for_close: String) -> crate::request::SessionCloseCallback {
        let sessions_for_close = Arc::clone(&self.sessions);
        Arc::new(move || {
            let removed_state = {
                let mut guard = sessions_for_close
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.remove(&key_for_close).map(|rec| rec.state)
            };
            match removed_state {
                Some(SessionState::Starting { cancel }) => {
                    cancel.cancel();
                }
                Some(SessionState::Started { streams }) => stop_streams(streams),
                Some(SessionState::Created | SessionState::SourcesSelected(_)) | None => {}
            }
        })
    }

    pub fn select_sources(
        &self,
        caller_bus_name: Option<&str>,
        handle: &OwnedObjectPath,
        session_handle: &OwnedObjectPath,
        app_id: &str,
        options: &HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        if validate_owned_object_path(handle).is_err()
            || validate_owned_object_path(session_handle).is_err()
        {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        let params = match parse_select_sources_options(options) {
            Ok(params) => params,
            Err(err) => {
                debug!(session = %session_handle, error = %err, "rejected ScreenCast.SelectSources options");
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
        };

        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(record) = guard.get_mut(session_handle.as_str()) else {
            drop(guard);
            let hook = self
                .remote_desktop_hook
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(hook) = hook
                && let Some(code) = hook.try_select_sources(
                    caller_bus_name,
                    session_handle.as_str(),
                    app_id,
                    params,
                )
            {
                return (code, HashMap::new());
            }
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        if !caller_matches_session(record, app_id, caller_bus_name) {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        if !matches!(record.state, SessionState::Created) {
            debug!(
                session = %session_handle,
                phase = ?record.state.phase(),
                "rejected ScreenCast.SelectSources in invalid state"
            );
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        record.state = SessionState::SourcesSelected(params);
        (PORTAL_RESPONSE_SUCCESS, HashMap::new())
    }

    pub async fn start(
        &self,
        ctx: PortalCallContext<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let Ok(validated_handle) = validate_owned_object_path(&handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let Ok(validated_session) = validate_owned_object_path(&session_handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let session_key = validated_session.to_string();

        // Register transient Request object immediately so Request.Close() can cancel Start.
        let req_guard = match ctx.connection {
            Some(conn) => {
                self.requests
                    .begin_dbus(
                        conn.clone(),
                        validated_handle.clone(),
                        ctx.caller_bus_name.map(str::to_owned),
                    )
                    .await
            }
            None => self.requests.begin_local(&validated_handle),
        };
        let Ok(req_guard) = req_guard else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let cancel_token = req_guard.cancel_token();

        let request = StartRequest {
            backend: self,
            request_handle: &validated_handle,
            session_key: &session_key,
            app_id: &app_id,
            cancel_token: &cancel_token,
        };
        let params = request.begin(ctx.caller_bus_name);
        let Some(params) = params else {
            req_guard.finish().await;
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };

        let outcome = request.execute(&params).await;
        req_guard.finish().await;
        request.finish(params, outcome)
    }
}

fn stop_streams(streams: Vec<StartedMediaStream>) {
    for mut stream in streams {
        stream.stop();
    }
}

fn caller_matches_session(
    record: &ScreenCastSessionRecord,
    app_id: &str,
    caller_bus_name: Option<&str>,
) -> bool {
    if record.owner_app_id != app_id {
        return false;
    }
    caller_matches_owner(record.owner_bus_name.as_deref(), caller_bus_name)
}

mod dbus_interface {
    use std::collections::HashMap;

    use zbus::{
        Connection,
        message::Header,
        zvariant::{OwnedObjectPath, OwnedValue},
    };

    use super::{
        AVAILABLE_CURSOR_MODES, AVAILABLE_SOURCE_TYPES, PortalCallContext, SCREENCAST_VERSION,
        ScreenCastBackend,
    };

    pub(super) struct ScreenCastDbusInterface {
        pub(super) backend: ScreenCastBackend,
        pub(super) connection: Option<Connection>,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.ScreenCast")]
    impl ScreenCastDbusInterface {
        #[zbus(name = "CreateSession")]
        pub(super) async fn create_session(
            &self,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            session_handle: OwnedObjectPath,
            app_id: String,
            options: HashMap<String, OwnedValue>,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            self.backend
                .create_session(
                    self.connection.as_ref(),
                    sender,
                    handle,
                    session_handle,
                    app_id,
                    options,
                )
                .await
        }

        #[zbus(name = "SelectSources")]
        pub(super) fn select_sources(
            &self,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            session_handle: OwnedObjectPath,
            app_id: String,
            options: HashMap<String, OwnedValue>,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            self.backend.select_sources(
                sender.as_deref(),
                &handle,
                &session_handle,
                &app_id,
                &options,
            )
        }

        #[zbus(name = "Start")]
        pub(super) async fn start(
            &self,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            session_handle: OwnedObjectPath,
            app_id: String,
            parent_window: String,
            options: HashMap<String, OwnedValue>,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            let ctx = PortalCallContext {
                connection: self.connection.as_ref(),
                caller_bus_name: sender.as_deref(),
            };
            self.backend
                .start(ctx, handle, session_handle, app_id, parent_window, options)
                .await
        }

        #[zbus(property, name = "AvailableSourceTypes")]
        pub(super) fn available_source_types(&self) -> u32 {
            AVAILABLE_SOURCE_TYPES
        }

        #[zbus(property, name = "AvailableCursorModes")]
        pub(super) fn available_cursor_modes(&self) -> u32 {
            AVAILABLE_CURSOR_MODES
        }

        #[zbus(property, name = "version")]
        pub(super) fn version(&self) -> u32 {
            SCREENCAST_VERSION
        }
    }
}

use dbus_interface::ScreenCastDbusInterface;

#[cfg(test)]
mod mocks {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    };

    use super::*;
    use crate::picker_client::PickerFuture;

    pub(super) struct MockMediaBackend {
        catalog: CaptureCatalog,
        next_node_id: AtomicU32,
        pub(super) stopped_count: Arc<AtomicUsize>,
    }

    impl MockMediaBackend {
        pub(super) fn new(catalog: CaptureCatalog) -> Self {
            Self {
                catalog,
                next_node_id: AtomicU32::new(42),
                stopped_count: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl ScreenCastMediaBackend for MockMediaBackend {
        fn catalog(&self) -> Result<CaptureCatalog, ScreenCastError> {
            Ok(self.catalog.clone())
        }

        fn populate_thumbnails<'a>(
            &'a self,
            _offered: &'a mut [OfferedCandidate],
            _thumb_dir: &'a ThumbnailDirGuard,
            _cancel_token: &'a RequestCancelToken,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
            Box::pin(async {})
        }

        fn start_stream<'a>(
            &'a self,
            _session_label: String,
            _stream_index: usize,
            source: ResolvedCaptureSource,
            _cursor_mode: CursorMode,
            cancel_token: RequestCancelToken,
            _on_target_closed: Arc<dyn Fn() + Send + Sync>,
        ) -> MediaFuture<'a, StartedMediaStream> {
            let node_id = self.next_node_id.fetch_add(1, Ordering::Relaxed);
            let stopped = Arc::clone(&self.stopped_count);
            Box::pin(async move {
                if cancel_token.is_cancelled() {
                    return Err(ScreenCastError::Cancelled);
                }
                let info = ScreenCastStreamInfo {
                    node_id,
                    id: source.id,
                    position: source.position,
                    size: (
                        i32::try_from(source.width).unwrap_or(1920),
                        i32::try_from(source.height).unwrap_or(1080),
                    ),
                    source_type: source.source_type,
                    mapping_id: source.mapping_id,
                };
                Ok(StartedMediaStream::new(info, move || {
                    stopped.fetch_add(1, Ordering::SeqCst);
                }))
            })
        }
    }

    pub(super) struct MockPicker {
        reply: Mutex<Option<(bool, String, bool)>>,
        delay: Duration,
        pub(super) calls: AtomicUsize,
        pub(super) cancels: AtomicUsize,
    }

    impl MockPicker {
        pub(super) fn accepting(ids_json: &str, persist: bool) -> Self {
            Self {
                reply: Mutex::new(Some((true, ids_json.to_owned(), persist))),
                delay: Duration::ZERO,
                calls: AtomicUsize::new(0),
                cancels: AtomicUsize::new(0),
            }
        }

        pub(super) fn slow() -> Self {
            Self {
                reply: Mutex::new(Some((true, r#"["monitor:DP-1"]"#.to_owned(), false))),
                delay: Duration::from_secs(10),
                calls: AtomicUsize::new(0),
                cancels: AtomicUsize::new(0),
            }
        }
    }

    impl PortalPickerTransport for MockPicker {
        fn pick_sources<'a>(
            &'a self,
            _request_id: &'a str,
            _app_id: &'a str,
            _options_json: &'a str,
            _candidates_json: &'a str,
        ) -> PickerFuture<'a, (bool, String, bool)> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let delay = self.delay;
            let reply = self
                .reply
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
                .unwrap_or((false, "[]".to_owned(), false));
            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                Ok(reply)
            })
        }

        fn cancel_pick<'a>(&'a self, _request_id: &'a str) -> PickerFuture<'a, ()> {
            self.cancels.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }
}

#[cfg(test)]
mod tests;
