//! `org.freedesktop.impl.portal.ScreenCast` (v5) D-Bus backend for `kylver-portal`.
//!
//! Implements the full XDG Desktop Portal ScreenCast v5 lifecycle:
//! `CreateSession` → `SelectSources` → `Start` → `Session.Close()` / target-closed `Session.Closed`.
//!
//! - Advertises `AvailableSourceTypes = 3` (`Monitor | Window`), `AvailableCursorModes = 7`
//!   (`Hidden | Embedded | Metadata`), and `version = 5`.
//! - Enforces strict per-session state transitions (`Created → SourcesSelected → Starting →
//!   Started → Closed`) and `app_id` + D-Bus sender ownership checks.
//! - Supports automatic restore-token redemption when a matching output/window still exists in
//!   [`CaptureCatalog`], falling back to the `org.kylver.Shell.PortalPicker` modal with `320×180`
//!   thumbnails (250 ms budget) raced against `org.freedesktop.impl.portal.Request.Close()`.
//! - Bridges live PipeWire streams ([`PwStreamEngine`]) with Wayland `ext-image-copy-capture-v1`
//!   sessions ([`WaylandCaptureClient`]): `CapturePacing::{Active, Paused}` ↔ `Resume`/`Pause`,
//!   `CapturedFrame` → `PwCommand::PushFrame`, `FrameConsumed` → `ReleaseSlot`,
//!   `FormatNegotiated` → `UpdateFormat`, `ConstraintsChanged` → `UpdateParams`, and target
//!   destruction (`StopReason::CompositorStopped`) → deterministic teardown + `Session.Closed`.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use thiserror::Error;
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::timeout,
};
use tracing::{debug, info, warn};
use zbus::{
    Connection,
    zvariant::{
        Array, Dict, OwnedObjectPath, OwnedValue, Str, Structure, StructureBuilder, Type, Value,
    },
};

use crate::{
    PORTAL_OBJECT_PATH,
    dmabuf_pool::{NegotiatedFormat, PixelFormat, compute_frame_geometry},
    picker_client::{
        DbusPickerClient, OfferedCandidate, PickerDecision, PortalPickerOptions,
        PortalPickerTransport, ThumbnailDirGuard, bound_picker_request_id,
        build_candidates_from_catalog, populate_thumbnails_from_wayland, run_picker_dialog,
    },
    pw_stream::{
        CapturePacing, PwCommand, PwFramePayload, PwStreamEngine, PwStreamEvent, PwVideoFrame,
        StreamConfig,
    },
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        PortalCallContext, RequestCancelToken, RequestRegistry, SessionRegistry,
        caller_matches_owner, validate_owned_object_path,
    },
    restore_tokens::{
        PersistMode, RestoreTargetKind, RestoreTargetSpec, RestoreTokenRecord, RestoreTokenStore,
        current_unix_ms,
    },
    wayland_capture::{
        CaptureCatalog, CaptureSessionCommand, CaptureSessionEvent, CaptureTarget, CursorMode,
        OutputCatalogEntry, SessionConstraints, ToplevelCatalogEntry, WaylandCaptureClient,
    },
};

/// Interface version advertised on `org.freedesktop.impl.portal.ScreenCast`.
pub const SCREENCAST_VERSION: u32 = 5;

/// ScreenCast source type bit for monitors/displays (`1`).
pub const SOURCE_TYPE_MONITOR: u32 = 1;

/// ScreenCast source type bit for application windows (`2`).
pub const SOURCE_TYPE_WINDOW: u32 = 2;

/// Bitmask of supported ScreenCast source types (`1 | 2 = 3`: Monitor | Window).
pub const AVAILABLE_SOURCE_TYPES: u32 = SOURCE_TYPE_MONITOR | SOURCE_TYPE_WINDOW;

/// ScreenCast cursor mode bit: cursor hidden (`1`).
pub const CURSOR_MODE_HIDDEN: u32 = 1;

/// ScreenCast cursor mode bit: cursor embedded into frames (`2`).
pub const CURSOR_MODE_EMBEDDED: u32 = 2;

/// ScreenCast cursor mode bit: cursor delivered as `SPA_META_Cursor` metadata (`4`).
pub const CURSOR_MODE_METADATA: u32 = 4;

/// Bitmask of supported ScreenCast cursor modes (`1 | 2 | 4 = 7`).
pub const AVAILABLE_CURSOR_MODES: u32 =
    CURSOR_MODE_HIDDEN | CURSOR_MODE_EMBEDDED | CURSOR_MODE_METADATA;

/// Upper bound on awaiting a PipeWire graph `node_id` assignment during `ScreenCast.Start`.
pub const NODE_ID_ASSIGN_TIMEOUT: Duration = Duration::from_secs(5);

/// Upper bound on awaiting initial Wayland `ConstraintsChanged` dimensions/formats before creating
/// the PipeWire stream (`500 ms`).
pub const INITIAL_CONSTRAINTS_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum accepted byte length for a `restore_token` supplied in `SelectSources`.
const MAX_RESTORE_TOKEN_LEN: usize = 256;

/// Validated `SelectSources` options saved on a ScreenCast session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectSourcesParams {
    /// Allowed source type bitmask (`1..=3`).
    pub types: u32,
    /// Whether multiple sources may be selected simultaneously.
    pub multiple: bool,
    /// Selected cursor rendering mode (`Hidden`, `Embedded`, or `Metadata`).
    pub cursor_mode: CursorMode,
    /// Optional restore token provided by the caller to skip interactive picking.
    pub restore_token: Option<String>,
    /// Requested persistence policy (`0`, `1`, or `2`).
    pub persist_mode: PersistMode,
}

impl SelectSourcesParams {
    /// Returns `true` when monitor sources are enabled in `types`.
    #[must_use]
    pub const fn allow_monitors(&self) -> bool {
        (self.types & SOURCE_TYPE_MONITOR) != 0
    }

    /// Returns `true` when window sources are enabled in `types`.
    #[must_use]
    pub const fn allow_windows(&self) -> bool {
        (self.types & SOURCE_TYPE_WINDOW) != 0
    }
}

/// Metadata published for a single active ScreenCast PipeWire stream in `Start`'s `streams` array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenCastStreamInfo {
    /// Assigned PipeWire graph node ID.
    pub node_id: u32,
    /// Stable stream identifier (e.g. `"monitor:DP-1"` or `"window:<id>"`).
    pub id: String,
    /// Logical desktop position `(x, y)` in compositor space.
    pub position: (i32, i32),
    /// Frame dimensions `(width, height)` in pixels.
    pub size: (i32, i32),
    /// XDG Desktop Portal source type (`1` Monitor or `2` Window).
    pub source_type: u32,
    /// Stable mapping identifier correlating the stream to its output connector or toplevel ID.
    pub mapping_id: String,
}

impl ScreenCastStreamInfo {
    /// Converts this stream descriptor into the XDG Desktop Portal `(u, a{sv})` tuple entry.
    #[must_use]
    pub fn to_portal_entry(&self) -> (u32, HashMap<String, OwnedValue>) {
        let mut props = HashMap::with_capacity(5);
        props.insert(
            "id".to_owned(),
            OwnedValue::from(Str::from(self.id.clone())),
        );
        if let Ok(pos) = OwnedValue::try_from(Value::Structure(Structure::from(self.position))) {
            props.insert("position".to_owned(), pos);
        }
        if let Ok(size) = OwnedValue::try_from(Value::Structure(Structure::from(self.size))) {
            props.insert("size".to_owned(), size);
        }
        props.insert("source_type".to_owned(), OwnedValue::from(self.source_type));
        props.insert(
            "mapping_id".to_owned(),
            OwnedValue::from(Str::from(self.mapping_id.clone())),
        );
        (self.node_id, props)
    }
}

/// Encodes a list of [`ScreenCastStreamInfo`] entries into a single D-Bus `OwnedValue` carrying
/// signature `a(ua{sv})` as required for the `"streams"` key of `ScreenCast.Start` results.
///
/// # Errors
/// Returns a [`zbus::zvariant::Error`] if `zvariant` value construction fails.
pub fn encode_streams_owned_value(
    streams: &[ScreenCastStreamInfo],
) -> Result<OwnedValue, zbus::zvariant::Error> {
    let elem_sig = <(u32, HashMap<String, OwnedValue>) as Type>::SIGNATURE;
    let mut array = Array::new(elem_sig);
    for stream in streams {
        let (node_id, props) = stream.to_portal_entry();
        let dict = Dict::from(props);
        let tuple = StructureBuilder::new()
            .add_field(node_id)
            .append_field(Value::Dict(dict))
            .build()?;
        array.append(Value::Structure(tuple))?;
    }
    OwnedValue::try_from(Value::Array(array))
}

/// Lifecycle state of a single `org.freedesktop.impl.portal.ScreenCast` session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenCastPhase {
    /// Session created via `CreateSession`; awaiting `SelectSources`.
    Created,
    /// Sources parameters validated via `SelectSources`; awaiting `Start`.
    SourcesSelected,
    /// `Start` is currently executing (picking sources or creating PipeWire streams).
    Starting,
    /// PipeWire streams and Wayland capture sessions are running.
    Started,
    /// Session has been closed and all media resources have been torn down.
    Closed,
}

/// Errors produced by ScreenCast option validation or stream startup.
#[derive(Debug, Error)]
pub enum ScreenCastError {
    /// Invalid option value passed in `SelectSources`.
    #[error("invalid ScreenCast option: {0}")]
    InvalidOption(String),
    /// Media pipeline (Wayland capture or PipeWire stream engine) failed to start a stream.
    #[error("ScreenCast media backend error: {0}")]
    Media(String),
    /// Stream startup was cancelled by `Request.Close()`.
    #[error("ScreenCast start cancelled")]
    Cancelled,
    /// PipeWire did not assign a `node_id` within [`NODE_ID_ASSIGN_TIMEOUT`].
    #[error("timed out waiting for PipeWire stream node_id after {0:?}")]
    NodeIdTimeout(Duration),
}

/// Handle representing a single running ScreenCast media stream owned by a started session.
pub struct StartedMediaStream {
    /// Published D-Bus metadata for the stream.
    pub info: ScreenCastStreamInfo,
    stop_fn: Option<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for StartedMediaStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartedMediaStream")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl StartedMediaStream {
    /// Creates a [`StartedMediaStream`] pairing published metadata with an idempotent teardown
    /// callback executed when the session closes or is dropped.
    #[must_use]
    pub fn new(info: ScreenCastStreamInfo, stop_fn: impl FnOnce() + Send + 'static) -> Self {
        Self {
            info,
            stop_fn: Some(Box::new(stop_fn)),
        }
    }

    /// Stops the underlying capture and PipeWire stream immediately (idempotent).
    pub fn stop(&mut self) {
        if let Some(cb) = self.stop_fn.take() {
            cb();
        }
    }
}

impl Drop for StartedMediaStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Target specification resolved from the live catalog for stream startup.
#[derive(Debug, Clone)]
pub struct ResolvedCaptureSource {
    /// Stable stream ID (e.g. `"monitor:DP-1"` or `"window:<id>"`).
    pub id: String,
    /// Underlying Wayland capture target.
    pub target: CaptureTarget,
    /// Restore-token target descriptor for persisting this selection.
    pub restore_spec: RestoreTargetSpec,
    /// Portal source type (`1` Monitor or `2` Window).
    pub source_type: u32,
    /// Stable mapping ID (connector name or toplevel identifier).
    pub mapping_id: String,
    /// Human-readable target label used in PipeWire `node.description`.
    pub target_label: String,
    /// Logical `(x, y)` desktop position.
    pub position: (i32, i32),
    /// Initial width in pixels (`>= 1` fallback if unknown until capture constraints arrive).
    pub width: u32,
    /// Initial height in pixels (`>= 1` fallback if unknown until capture constraints arrive).
    pub height: u32,
    /// Maximum refresh rate in Hz.
    pub max_refresh_hz: u32,
}

impl ResolvedCaptureSource {
    fn from_output(output: &OutputCatalogEntry) -> Self {
        let width = u32::try_from(if output.mode_width > 0 {
            output.mode_width
        } else {
            output.logical_width.max(1)
        })
        .unwrap_or(1920)
        .max(1);
        let height = u32::try_from(if output.mode_height > 0 {
            output.mode_height
        } else {
            output.logical_height.max(1)
        })
        .unwrap_or(1080)
        .max(1);
        Self {
            id: format!("monitor:{}", output.connector_name),
            target: CaptureTarget::Output(output.connector_name.clone()),
            restore_spec: RestoreTargetSpec {
                target_kind: RestoreTargetKind::Monitor,
                connector_name: Some(output.connector_name.clone()),
                target_app_id: None,
                window_title_hint: None,
            },
            source_type: SOURCE_TYPE_MONITOR,
            mapping_id: output.connector_name.clone(),
            target_label: output.connector_name.clone(),
            position: (output.logical_x, output.logical_y),
            width,
            height,
            max_refresh_hz: output.refresh_hz(),
        }
    }

    fn from_toplevel(toplevel: &ToplevelCatalogEntry, width_hint: u32, height_hint: u32) -> Self {
        let label = if !toplevel.title.is_empty() {
            toplevel.title.clone()
        } else if !toplevel.app_id.is_empty() {
            toplevel.app_id.clone()
        } else {
            toplevel.identifier.clone()
        };
        Self {
            id: format!("window:{}", toplevel.identifier),
            target: CaptureTarget::Toplevel(toplevel.identifier.clone()),
            restore_spec: RestoreTargetSpec {
                target_kind: RestoreTargetKind::Window,
                connector_name: None,
                target_app_id: (!toplevel.app_id.is_empty()).then(|| toplevel.app_id.clone()),
                window_title_hint: (!toplevel.title.is_empty()).then(|| toplevel.title.clone()),
            },
            source_type: SOURCE_TYPE_WINDOW,
            mapping_id: toplevel.identifier.clone(),
            target_label: label,
            position: (0, 0),
            width: width_hint.max(1),
            height: height_hint.max(1),
            max_refresh_hz: 60,
        }
    }
}

/// Boxed future alias returned by [`ScreenCastMediaBackend`] methods.
pub type MediaFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ScreenCastError>> + Send + 'a>>;

/// Media pipeline abstraction backing `org.freedesktop.impl.portal.ScreenCast` (live Wayland +
/// PipeWire in production; deterministic mock in unit tests).
pub trait ScreenCastMediaBackend: Send + Sync {
    /// Returns a snapshot of the live output and toplevel catalog.
    fn catalog(&self) -> Result<CaptureCatalog, ScreenCastError>;

    /// Optionally populates ephemeral `320×180` thumbnails for offered picker candidates within the
    /// 250 ms budget, raced against `cancel_token`.
    fn populate_thumbnails<'a>(
        &'a self,
        offered: &'a mut [OfferedCandidate],
        thumb_dir: &'a ThumbnailDirGuard,
        cancel_token: &'a RequestCancelToken,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

    /// Starts a single PipeWire + Wayland capture stream for `source`, awaiting `node_id`
    /// assignment bounded by [`NODE_ID_ASSIGN_TIMEOUT`] and `cancel_token`.
    ///
    /// When the target closes or errors, invokes `on_target_closed` so the ScreenCast backend
    /// tears down the session and emits `Session.Closed`.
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

/// Live Wayland (`ext-image-copy-capture-v1`) + PipeWire (`PwStreamEngine`) media backend with
/// lazy on-demand connection initialization.
pub struct LiveScreenCastMediaBackend {
    wayland: Mutex<Option<Arc<WaylandCaptureClient>>>,
    pipewire: Mutex<Option<Arc<PwStreamEngine>>>,
    next_stream_id: AtomicU64,
}

impl Default for LiveScreenCastMediaBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveScreenCastMediaBackend {
    /// Creates a new lazily-connected [`LiveScreenCastMediaBackend`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            wayland: Mutex::new(None),
            pipewire: Mutex::new(None),
            next_stream_id: AtomicU64::new(1),
        }
    }

    /// Creates a [`LiveScreenCastMediaBackend`] sharing a pre-existing [`WaylandCaptureClient`].
    #[must_use]
    pub fn with_wayland(wayland: Arc<WaylandCaptureClient>) -> Self {
        Self {
            wayland: Mutex::new(Some(wayland)),
            pipewire: Mutex::new(None),
            next_stream_id: AtomicU64::new(1),
        }
    }

    /// Returns or lazily connects the shared [`WaylandCaptureClient`].
    ///
    /// If a previously cached worker exited (for example after compositor disconnect/EOF), the
    /// stale handle is discarded so a fresh connection can be established cleanly.
    pub fn ensure_wayland(&self) -> Result<Arc<WaylandCaptureClient>, ScreenCastError> {
        let mut guard = self
            .wayland
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(client) = guard.as_ref() {
            if client.is_alive() {
                return Ok(Arc::clone(client));
            }
            debug!("cached WaylandCaptureClient worker exited; reconnecting");
            *guard = None;
        }
        let client = Arc::new(
            WaylandCaptureClient::connect()
                .map_err(|err| ScreenCastError::Media(err.to_string()))?,
        );
        *guard = Some(Arc::clone(&client));
        Ok(client)
    }

    fn ensure_pipewire(&self) -> Result<Arc<PwStreamEngine>, ScreenCastError> {
        let mut guard = self
            .pipewire
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(engine) = guard.as_ref() {
            return Ok(Arc::clone(engine));
        }
        let engine = Arc::new(
            PwStreamEngine::start().map_err(|err| ScreenCastError::Media(err.to_string()))?,
        );
        *guard = Some(Arc::clone(&engine));
        Ok(engine)
    }

    /// Gracefully shuts down any lazily started Wayland and PipeWire worker threads.
    pub fn shutdown(&self) {
        if let Some(pw) = self
            .pipewire
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            pw.shutdown();
        }
        if let Some(wl) = self
            .wayland
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            wl.shutdown();
        }
    }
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
        Box::pin(async move {
            let wl = self.ensure_wayland()?;
            let pw = self.ensure_pipewire()?;
            let stream_id = self.next_stream_id.fetch_add(1, Ordering::Relaxed);

            let (wl_session_id, mut wl_rx) = wl
                .start_session(source.target.clone(), cursor_mode, true)
                .map_err(|err| ScreenCastError::Media(err.to_string()))?;

            let mut stream_cfg = StreamConfig {
                stream_id,
                session_label,
                stream_index,
                target_label: source.target_label.clone(),
                width: source.width.max(1),
                height: source.height.max(1),
                max_refresh_hz: source.max_refresh_hz.max(1),
                cursor_mode,
                dmabuf_formats: Vec::new(),
                shm_formats: vec![
                    PixelFormat::Xrgb8888,
                    PixelFormat::Argb8888,
                    PixelFormat::Abgr8888,
                ],
            };

            // Await initial Wayland buffer constraints (bounded by INITIAL_CONSTRAINTS_TIMEOUT and
            // raced against cancel_token) so real window dimensions and supported SHM formats
            // populate StreamConfig and the reported portal stream size.
            match wait_for_initial_constraints(&mut wl_rx, &cancel_token).await {
                Ok(Some(constraints)) => {
                    let _ = apply_session_constraints(&mut stream_cfg, &constraints);
                }
                Ok(None) => {}
                Err(err) => {
                    let _ = wl.send_session_command(CaptureSessionCommand::Stop {
                        session_id: wl_session_id,
                    });
                    return Err(err);
                }
            }

            let initial_width = stream_cfg.width;
            let initial_height = stream_cfg.height;

            let (pw_tx, mut pw_rx) = mpsc::unbounded_channel();
            if let Err(err) = pw.send(PwCommand::CreateStream {
                config: stream_cfg.clone(),
                event_tx: pw_tx,
            }) {
                let _ = wl.send_session_command(CaptureSessionCommand::Stop {
                    session_id: wl_session_id,
                });
                return Err(ScreenCastError::Media(err.to_string()));
            }

            let assign_result = wait_for_node_id(&mut pw_rx, &cancel_token).await;
            let (node_id, initial_pacing, initial_negotiated) = match assign_result {
                Ok(assigned) => assigned,
                Err(err) => {
                    let _ = wl.send_session_command(CaptureSessionCommand::Stop {
                        session_id: wl_session_id,
                    });
                    let _ = pw.send(PwCommand::DestroyStream { stream_id });
                    return Err(err);
                }
            };

            if let Some(negotiated) = initial_negotiated {
                let _ = wl.send_session_command(CaptureSessionCommand::UpdateFormat {
                    session_id: wl_session_id,
                    format: negotiated,
                });
            }

            if initial_pacing == CapturePacing::Active {
                let _ = wl.send_session_command(CaptureSessionCommand::Resume {
                    session_id: wl_session_id,
                });
            }

            let (stop_tx, mut stop_rx) = watch::channel(false);
            let wl_bg = Arc::clone(&wl);
            let pw_bg = Arc::clone(&pw);
            let pump_task: JoinHandle<()> = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        changed = stop_rx.changed() => {
                            if changed.is_err() || *stop_rx.borrow() {
                                break;
                            }
                        }
                        maybe_pw = pw_rx.recv() => {
                            let Some(ev) = maybe_pw else {
                                on_target_closed();
                                break;
                            };
                            match ev {
                                PwStreamEvent::NodeIdAssigned { .. } => {}
                                PwStreamEvent::PacingChanged { pacing, .. } => {
                                    let cmd = match pacing {
                                        CapturePacing::Active => CaptureSessionCommand::Resume {
                                            session_id: wl_session_id,
                                        },
                                        CapturePacing::Paused => CaptureSessionCommand::Pause {
                                            session_id: wl_session_id,
                                        },
                                    };
                                    let _ = wl_bg.send_session_command(cmd);
                                }
                                PwStreamEvent::FormatNegotiated { format, allocation, .. } => {
                                    if let Ok(geometry) = compute_frame_geometry(
                                        format.width,
                                        format.height,
                                        format.format,
                                    ) {
                                        let negotiated = NegotiatedFormat {
                                            format: format.format,
                                            geometry,
                                            allocation,
                                        };
                                        let _ = wl_bg.send_session_command(
                                            CaptureSessionCommand::UpdateFormat {
                                                session_id: wl_session_id,
                                                format: negotiated,
                                            },
                                        );
                                    }
                                }
                                PwStreamEvent::FrameConsumed {
                                    pool_generation,
                                    slot_index,
                                    ..
                                } => {
                                    let _ = wl_bg.send_session_command(
                                        CaptureSessionCommand::ReleaseSlot {
                                            session_id: wl_session_id,
                                            pool_generation,
                                            slot_index,
                                        },
                                    );
                                }
                                PwStreamEvent::Error { message, .. } => {
                                    warn!(stream_id, error = %message, "PipeWire ScreenCast stream error");
                                    on_target_closed();
                                    break;
                                }
                                PwStreamEvent::Destroyed { .. } => {
                                    on_target_closed();
                                    break;
                                }
                            }
                        }
                        maybe_wl = wl_rx.recv() => {
                            let Some(ev) = maybe_wl else {
                                on_target_closed();
                                break;
                            };
                            match ev {
                                CaptureSessionEvent::ConstraintsChanged(constraints) => {
                                    if apply_session_constraints(&mut stream_cfg, &constraints) {
                                        let _ = pw_bg.send(PwCommand::UpdateParams {
                                            stream_id,
                                            config: stream_cfg.clone(),
                                        });
                                    }
                                }
                                CaptureSessionEvent::FrameReady(frame) => {
                                    let pts_ns = frame
                                        .presentation_time_ns
                                        .and_then(|ns| i64::try_from(ns).ok())
                                        .unwrap_or(-1);
                                    let pw_frame = PwVideoFrame {
                                        width: frame.width,
                                        height: frame.height,
                                        stride: frame.stride,
                                        format: frame.format,
                                        payload: PwFramePayload::MemFd {
                                            fd: frame.memfd,
                                            byte_size: frame.byte_size,
                                        },
                                        pool_generation: frame.pool_generation,
                                        slot_index: frame.slot_index,
                                        pts_ns,
                                        damage: frame.damage,
                                        cursor: frame.cursor,
                                    };
                                    let _ = pw_bg.send(PwCommand::PushFrame {
                                        stream_id,
                                        frame: pw_frame,
                                    });
                                }
                                CaptureSessionEvent::CursorUpdated(_) => {}
                                CaptureSessionEvent::Stopped { reason } => {
                                    info!(
                                        stream_id,
                                        wl_session_id,
                                        ?reason,
                                        "Wayland ScreenCast capture target stopped; closing portal session"
                                    );
                                    on_target_closed();
                                    break;
                                }
                            }
                        }
                    }
                }

                let _ = wl_bg.send_session_command(CaptureSessionCommand::Stop {
                    session_id: wl_session_id,
                });
                let _ = pw_bg.send(PwCommand::DestroyStream { stream_id });
            });

            let info = ScreenCastStreamInfo {
                node_id,
                id: source.id,
                position: source.position,
                size: (
                    i32::try_from(initial_width).unwrap_or(i32::MAX),
                    i32::try_from(initial_height).unwrap_or(i32::MAX),
                ),
                source_type: source.source_type,
                mapping_id: source.mapping_id,
            };

            Ok(StartedMediaStream::new(info, move || {
                let _ = stop_tx.send_replace(true);
                let _ = wl.send_session_command(CaptureSessionCommand::Stop {
                    session_id: wl_session_id,
                });
                let _ = pw.send(PwCommand::DestroyStream { stream_id });
                pump_task.abort();
            }))
        })
    }
}

fn apply_session_constraints(
    stream_cfg: &mut StreamConfig,
    constraints: &SessionConstraints,
) -> bool {
    let mut changed = false;
    if constraints.width > 0
        && constraints.height > 0
        && (constraints.width != stream_cfg.width || constraints.height != stream_cfg.height)
    {
        stream_cfg.width = constraints.width;
        stream_cfg.height = constraints.height;
        changed = true;
    }

    let mapped_shm: Vec<PixelFormat> = constraints
        .shm_formats
        .iter()
        .filter_map(|&fmt| PixelFormat::from_wl_shm(fmt))
        .collect();
    if !mapped_shm.is_empty() && mapped_shm != stream_cfg.shm_formats {
        stream_cfg.shm_formats = mapped_shm;
        changed = true;
    }

    // LiveScreenCastMediaBackend captures strictly via ShmBufferPool (PwFramePayload::MemFd) and
    // connects PipeWire streams with `StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS`. Do NOT
    // advertise compositor DMA-BUF formats until explicit DMA-BUF capture and `ALLOC_BUFFERS`
    // export are wired end-to-end, otherwise PipeWire fails with `"Buffer allocation failed"`.
    if !stream_cfg.dmabuf_formats.is_empty() {
        stream_cfg.dmabuf_formats.clear();
        changed = true;
    }

    changed
}

async fn wait_for_initial_constraints(
    wl_rx: &mut mpsc::UnboundedReceiver<CaptureSessionEvent>,
    cancel_token: &RequestCancelToken,
) -> Result<Option<SessionConstraints>, ScreenCastError> {
    let wait_fut = async {
        while let Some(ev) = wl_rx.recv().await {
            match ev {
                CaptureSessionEvent::ConstraintsChanged(constraints) => {
                    return Ok(Some(constraints));
                }
                CaptureSessionEvent::Stopped { reason } => {
                    return Err(ScreenCastError::Media(format!(
                        "Wayland capture session stopped before initial constraints ({reason:?})"
                    )));
                }
                CaptureSessionEvent::FrameReady(_) | CaptureSessionEvent::CursorUpdated(_) => {}
            }
        }
        Err(ScreenCastError::Media(
            "Wayland capture event channel closed before initial constraints".to_owned(),
        ))
    };

    tokio::select! {
        biased;
        () = cancel_token.cancelled() => Err(ScreenCastError::Cancelled),
        res = timeout(INITIAL_CONSTRAINTS_TIMEOUT, wait_fut) => {
            match res {
                Ok(inner) => inner,
                Err(_) => Ok(None),
            }
        }
    }
}

async fn wait_for_node_id(
    pw_rx: &mut mpsc::UnboundedReceiver<PwStreamEvent>,
    cancel_token: &RequestCancelToken,
) -> Result<(u32, CapturePacing, Option<NegotiatedFormat>), ScreenCastError> {
    let mut pacing = CapturePacing::Paused;
    let mut negotiated: Option<NegotiatedFormat> = None;
    let wait_fut = async {
        while let Some(ev) = pw_rx.recv().await {
            match ev {
                PwStreamEvent::NodeIdAssigned { node_id, .. } => {
                    return Ok((node_id, pacing, negotiated));
                }
                PwStreamEvent::PacingChanged { pacing: p, .. } => {
                    pacing = p;
                }
                PwStreamEvent::FormatNegotiated {
                    format, allocation, ..
                } => {
                    if let Ok(geometry) =
                        compute_frame_geometry(format.width, format.height, format.format)
                    {
                        negotiated = Some(NegotiatedFormat {
                            format: format.format,
                            geometry,
                            allocation,
                        });
                    }
                }
                PwStreamEvent::Error { message, .. } => {
                    return Err(ScreenCastError::Media(message));
                }
                PwStreamEvent::Destroyed { .. } => {
                    return Err(ScreenCastError::Media(
                        "PipeWire stream destroyed before node_id assignment".to_owned(),
                    ));
                }
                PwStreamEvent::FrameConsumed { .. } => {}
            }
        }
        Err(ScreenCastError::Media(
            "PipeWire event stream closed before node_id assignment".to_owned(),
        ))
    };

    tokio::select! {
        biased;
        () = cancel_token.cancelled() => Err(ScreenCastError::Cancelled),
        res = timeout(NODE_ID_ASSIGN_TIMEOUT, wait_fut) => {
            match res {
                Ok(inner) => inner,
                Err(_) => Err(ScreenCastError::NodeIdTimeout(NODE_ID_ASSIGN_TIMEOUT)),
            }
        }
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

/// Parses and validates the `options` dictionary passed to `ScreenCast.SelectSources`.
///
/// # Errors
/// Returns [`ScreenCastError::InvalidOption`] when `types`, `multiple`, `cursor_mode`,
/// `restore_token`, or `persist_mode` have invalid types or out-of-range values.
pub fn parse_select_sources_options(
    options: &HashMap<String, OwnedValue>,
) -> Result<SelectSourcesParams, ScreenCastError> {
    let types = match options.get("types") {
        Some(val) => u32::try_from(val)
            .map_err(|_| ScreenCastError::InvalidOption("`types` must be u32".to_owned()))?,
        None => SOURCE_TYPE_MONITOR,
    };
    if types == 0 || (types & !AVAILABLE_SOURCE_TYPES) != 0 {
        return Err(ScreenCastError::InvalidOption(format!(
            "unsupported `types` bitmask: {types} (allowed: 1..={AVAILABLE_SOURCE_TYPES})"
        )));
    }

    let multiple = match options.get("multiple") {
        Some(val) => bool::try_from(val)
            .map_err(|_| ScreenCastError::InvalidOption("`multiple` must be bool".to_owned()))?,
        None => false,
    };

    let cursor_mode_bits = match options.get("cursor_mode") {
        Some(val) => u32::try_from(val)
            .map_err(|_| ScreenCastError::InvalidOption("`cursor_mode` must be u32".to_owned()))?,
        None => CURSOR_MODE_HIDDEN,
    };
    let cursor_mode = CursorMode::from_portal_bits(cursor_mode_bits).ok_or_else(|| {
        ScreenCastError::InvalidOption(format!(
            "invalid `cursor_mode`: {cursor_mode_bits} (expected 1, 2, or 4)"
        ))
    })?;

    let restore_token = match options.get("restore_token") {
        Some(val) => {
            let token: &str = val.try_into().map_err(|_| {
                ScreenCastError::InvalidOption("`restore_token` must be string".to_owned())
            })?;
            if token.is_empty()
                || token.len() > MAX_RESTORE_TOKEN_LEN
                || token.chars().any(|c| c == '\0' || c.is_control())
            {
                return Err(ScreenCastError::InvalidOption(
                    "invalid `restore_token` syntax or length".to_owned(),
                ));
            }
            Some(token.to_owned())
        }
        None => None,
    };

    let persist_mode_raw = match options.get("persist_mode") {
        Some(val) => u32::try_from(val)
            .map_err(|_| ScreenCastError::InvalidOption("`persist_mode` must be u32".to_owned()))?,
        None => 0,
    };
    let persist_mode = PersistMode::from_portal_u32(persist_mode_raw).ok_or_else(|| {
        ScreenCastError::InvalidOption(format!(
            "invalid `persist_mode`: {persist_mode_raw} (expected 0, 1, or 2)"
        ))
    })?;

    Ok(SelectSourcesParams {
        types,
        multiple,
        cursor_mode,
        restore_token,
        persist_mode,
    })
}

/// Attempts to resolve all targets from a redeemed [`RestoreTokenRecord`] against the live
/// `catalog`, respecting the current `params.types` and `params.multiple` policy.
#[must_use]
pub fn match_restore_record_to_catalog(
    record: &RestoreTokenRecord,
    params: &SelectSourcesParams,
    catalog: &CaptureCatalog,
) -> Option<Vec<ResolvedCaptureSource>> {
    let specs = record.all_targets();
    if specs.is_empty() || (!params.multiple && specs.len() > 1) {
        return None;
    }

    let mut resolved = Vec::with_capacity(specs.len());
    for spec in &specs {
        match spec.target_kind {
            RestoreTargetKind::Monitor => {
                if !params.allow_monitors() {
                    return None;
                }
                let connector = spec.connector_name.as_deref()?;
                let output = catalog.output_by_name(connector)?;
                resolved.push(ResolvedCaptureSource::from_output(&output));
            }
            RestoreTargetKind::Window => {
                if !params.allow_windows() {
                    return None;
                }
                let want_app = spec.target_app_id.as_deref()?;
                let toplevels = catalog.toplevels();
                let matching: Vec<&ToplevelCatalogEntry> =
                    toplevels.iter().filter(|t| t.app_id == want_app).collect();
                if matching.is_empty() {
                    return None;
                }
                let chosen = if let Some(title_hint) = spec.window_title_hint.as_deref() {
                    matching
                        .iter()
                        .copied()
                        .find(|t| t.title == title_hint)
                        .unwrap_or(matching[0])
                } else {
                    matching[0]
                };
                resolved.push(ResolvedCaptureSource::from_toplevel(chosen, 0, 0));
            }
        }
    }
    Some(resolved)
}

/// Shared state controller and D-Bus registrar for `org.freedesktop.impl.portal.ScreenCast` v5.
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
}

impl ScreenCastBackend {
    /// Creates a production [`ScreenCastBackend`] wired to the live D-Bus `PortalPicker` client,
    /// on-disk restore-token store, and lazy Wayland + PipeWire media backend.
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
        }
    }

    /// Creates a custom [`ScreenCastBackend`] with injectable media backend, picker transport, and
    /// restore-token store (ideal for deterministic offline tests).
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
        }
    }

    /// Overrides the ephemeral thumbnail root directory (useful in isolated tests).
    #[must_use]
    pub fn with_thumbnail_root(mut self, root: std::path::PathBuf) -> Self {
        self.thumb_root_override = Some(root);
        self
    }

    /// Returns the current [`ScreenCastPhase`] of `session_handle`, if registered.
    #[must_use]
    pub fn session_phase(&self, session_handle: &str) -> Option<ScreenCastPhase> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_handle)
            .map(|rec| rec.state.phase())
    }

    /// Registers `org.freedesktop.impl.portal.ScreenCast` at [`PORTAL_OBJECT_PATH`] on
    /// `connection`.
    ///
    /// # Errors
    /// Returns [`zbus::Error`] if exporting the interface on the object server fails.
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

    /// Shuts down any lazily initialized live Wayland/PipeWire workers.
    pub fn shutdown_media(&self) {
        if let Some(live) = &self.live_media {
            live.shutdown();
        }
    }

    /// Handles `org.freedesktop.impl.portal.ScreenCast.CreateSession`.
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

        let sessions_for_close = Arc::clone(&self.sessions);
        let key_for_close = session_key.clone();
        let on_close: crate::request::SessionCloseCallback = Arc::new(move || {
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
                Some(SessionState::Started { streams }) => {
                    for mut stream in streams {
                        stream.stop();
                    }
                }
                Some(SessionState::Created | SessionState::SourcesSelected(_)) | None => {}
            }
        });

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

    /// Handles `org.freedesktop.impl.portal.ScreenCast.SelectSources`.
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

    /// Handles `org.freedesktop.impl.portal.ScreenCast.Start`.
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

        // Atomically verify ownership and transition SourcesSelected -> Starting { cancel }.
        let params = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.get_mut(&session_key) {
                Some(record) if caller_matches_session(record, &app_id, ctx.caller_bus_name) => {
                    let prev = std::mem::replace(
                        &mut record.state,
                        SessionState::Starting {
                            cancel: cancel_token.clone(),
                        },
                    );
                    match prev {
                        SessionState::SourcesSelected(p) => Some(p),
                        other => {
                            record.state = other;
                            None
                        }
                    }
                }
                _ => None,
            }
        };

        let Some(params) = params else {
            req_guard.finish().await;
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };

        let outcome = self
            .execute_start(
                &validated_handle,
                &session_key,
                &app_id,
                &params,
                &cancel_token,
            )
            .await;

        req_guard.finish().await;

        match outcome {
            Ok(exec) => {
                // Encode wire streams payload BEFORE committing SessionState::Started so an
                // encoding error never leaves orphan running streams behind.
                let Ok(streams_val) = encode_streams_owned_value(&exec.streams) else {
                    for mut h in exec.started_handles {
                        h.stop();
                    }
                    let mut guard = self
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(rec) = guard.get_mut(&session_key)
                        && matches!(rec.state, SessionState::Starting { .. })
                    {
                        rec.state = SessionState::SourcesSelected(params);
                    }
                    return (PORTAL_RESPONSE_OTHER, HashMap::new());
                };

                // Commit Started state unless Session.Close() raced while starting; stop handles
                // strictly OUTSIDE the sessions mutex if closed concurrently.
                let aborted_handles = {
                    let mut guard = self
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(rec) = guard.get_mut(&session_key)
                        && matches!(rec.state, SessionState::Starting { .. })
                    {
                        rec.state = SessionState::Started {
                            streams: exec.started_handles,
                        };
                        None
                    } else {
                        Some(exec.started_handles)
                    }
                };
                if let Some(handles) = aborted_handles {
                    for mut h in handles {
                        h.stop();
                    }
                    return (PORTAL_RESPONSE_CANCELLED, HashMap::new());
                }

                // Only persist/rotate restore tokens AFTER SessionState::Started is committed.
                let issued_token = if exec.should_issue_token {
                    let now = current_unix_ms();
                    if let Some(rec) = RestoreTokenRecord::from_targets(
                        &exec.restore_specs,
                        params.cursor_mode.to_portal_bits(),
                        params.persist_mode,
                        now,
                    ) {
                        match self
                            .restore_store
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .rotate(&app_id, exec.redeemed_token.as_deref(), rec, now)
                        {
                            Ok(token) => token,
                            Err(err) => {
                                warn!(session = %session_key, error = %err, "failed to store ScreenCast restore token");
                                None
                            }
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

                let mut results = HashMap::with_capacity(2);
                results.insert("streams".to_owned(), streams_val);
                if let Some(token) = issued_token {
                    results.insert(
                        "restore_token".to_owned(),
                        OwnedValue::from(Str::from(token)),
                    );
                }
                (PORTAL_RESPONSE_SUCCESS, results)
            }
            Err(code) => {
                // Roll back Starting -> SourcesSelected if session was not closed concurrently.
                let mut guard = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(rec) = guard.get_mut(&session_key)
                    && matches!(rec.state, SessionState::Starting { .. })
                {
                    rec.state = SessionState::SourcesSelected(params);
                }
                (code, HashMap::new())
            }
        }
    }

    async fn execute_start(
        &self,
        request_handle: &OwnedObjectPath,
        session_key: &str,
        app_id: &str,
        params: &SelectSourcesParams,
        cancel_token: &RequestCancelToken,
    ) -> Result<StartExecutionOutcome, u32> {
        if cancel_token.is_cancelled() {
            return Err(PORTAL_RESPONSE_CANCELLED);
        }

        let catalog = self.media.catalog().map_err(|err| {
            warn!(session = session_key, error = %err, "ScreenCast catalog unavailable");
            PORTAL_RESPONSE_OTHER
        })?;

        // 1. Try restore-token auto-match if supplied.
        let mut selected_sources: Option<Vec<ResolvedCaptureSource>> = None;
        let mut should_issue_token = false;
        let mut redeemed_token: Option<String> = None;

        if let Some(token) = params.restore_token.as_deref() {
            let now = current_unix_ms();
            let redeemed = self
                .restore_store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .redeem(app_id, token, now);
            if let Some(record) = redeemed
                && let Some(matched) = match_restore_record_to_catalog(&record, params, &catalog)
            {
                debug!(
                    session = session_key,
                    app_id,
                    stream_count = matched.len(),
                    "auto-matched ScreenCast sources from restore token"
                );
                selected_sources = Some(matched);
                redeemed_token = Some(token.to_owned());
                should_issue_token = params.persist_mode != PersistMode::DoNotPersist;
            }
        }

        // 2. Otherwise present interactive source picker via org.kylver.Shell.PortalPicker.
        let resolved_sources = if let Some(sources) = selected_sources {
            sources
        } else {
            let mut offered = build_candidates_from_catalog(
                &catalog,
                params.allow_monitors(),
                params.allow_windows(),
            );
            if offered.is_empty() {
                warn!(
                    session = session_key,
                    "no shareable ScreenCast sources available"
                );
                return Err(PORTAL_RESPONSE_OTHER);
            }

            let request_id = bound_picker_request_id(request_handle.as_str());
            let thumb_guard = match &self.thumb_root_override {
                Some(root) => ThumbnailDirGuard::create_in(root, &request_id).ok(),
                None => ThumbnailDirGuard::create_default(&request_id)
                    .ok()
                    .flatten(),
            };
            if let Some(guard) = thumb_guard.as_ref() {
                self.media
                    .populate_thumbnails(&mut offered, guard, cancel_token)
                    .await;
            }
            if cancel_token.is_cancelled() {
                drop(thumb_guard);
                return Err(PORTAL_RESPONSE_CANCELLED);
            }

            let wire_candidates: Vec<_> = offered.iter().map(|o| o.candidate.clone()).collect();
            let picker_opts = PortalPickerOptions {
                allow_monitors: params.allow_monitors(),
                allow_windows: params.allow_windows(),
                multiple: params.multiple,
                allow_persist: params.persist_mode != PersistMode::DoNotPersist,
                cursor_mode: params.cursor_mode.to_portal_bits(),
            };

            let decision = run_picker_dialog(
                self.picker.as_ref(),
                &request_id,
                app_id,
                &picker_opts,
                &wire_candidates,
                cancel_token,
            )
            .await;

            // Drop ephemeral thumbnails immediately once PickSources settles or cancels.
            drop(thumb_guard);

            match decision {
                Ok(PickerDecision::Cancelled) => return Err(PORTAL_RESPONSE_CANCELLED),
                Ok(PickerDecision::Selected {
                    selected_ids,
                    persist,
                }) => {
                    should_issue_token =
                        persist && params.persist_mode != PersistMode::DoNotPersist;
                    let mut chosen = Vec::with_capacity(selected_ids.len());
                    for id in selected_ids {
                        let Some(entry) = offered.iter().find(|o| o.candidate.id == id) else {
                            return Err(PORTAL_RESPONSE_OTHER);
                        };
                        if let Some(output) = &entry.output {
                            chosen.push(ResolvedCaptureSource::from_output(output));
                        } else if let Some(toplevel) = &entry.toplevel {
                            chosen.push(ResolvedCaptureSource::from_toplevel(
                                toplevel,
                                entry.candidate.width,
                                entry.candidate.height,
                            ));
                        } else {
                            return Err(PORTAL_RESPONSE_OTHER);
                        }
                    }
                    chosen
                }
                Err(err) => {
                    warn!(session = session_key, error = %err, "ScreenCast source picker failed");
                    return Err(PORTAL_RESPONSE_OTHER);
                }
            }
        };

        if cancel_token.is_cancelled() {
            return Err(PORTAL_RESPONSE_CANCELLED);
        }

        // 3. Spawn PipeWire stream + Wayland capture for every selected source.
        let session_label = sanitize_session_label(session_key);
        let mut started_handles: Vec<StartedMediaStream> =
            Vec::with_capacity(resolved_sources.len());
        let mut stream_infos: Vec<ScreenCastStreamInfo> =
            Vec::with_capacity(resolved_sources.len());
        let restore_specs: Vec<RestoreTargetSpec> = resolved_sources
            .iter()
            .map(|s| s.restore_spec.clone())
            .collect();

        for (idx, source) in resolved_sources.into_iter().enumerate() {
            let sess_reg = self.sessions_registry.clone();
            let sess_key_owned = session_key.to_owned();
            let on_target_closed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let reg = sess_reg.clone();
                    let key = sess_key_owned.clone();
                    rt.spawn(async move {
                        let _ = reg.close_session(&key, true, HashMap::new()).await;
                    });
                }
            });

            match self
                .media
                .start_stream(
                    session_label.clone(),
                    idx,
                    source,
                    params.cursor_mode,
                    cancel_token.clone(),
                    on_target_closed,
                )
                .await
            {
                Ok(started) => {
                    stream_infos.push(started.info.clone());
                    started_handles.push(started);
                }
                Err(ScreenCastError::Cancelled) => {
                    for mut h in started_handles {
                        h.stop();
                    }
                    return Err(PORTAL_RESPONSE_CANCELLED);
                }
                Err(err) => {
                    warn!(session = session_key, error = %err, "failed to start ScreenCast stream");
                    for mut h in started_handles {
                        h.stop();
                    }
                    return Err(PORTAL_RESPONSE_OTHER);
                }
            }
        }

        Ok(StartExecutionOutcome {
            streams: stream_infos,
            started_handles,
            restore_specs,
            should_issue_token,
            redeemed_token,
        })
    }
}

struct StartExecutionOutcome {
    streams: Vec<ScreenCastStreamInfo>,
    started_handles: Vec<StartedMediaStream>,
    restore_specs: Vec<RestoreTargetSpec>,
    should_issue_token: bool,
    redeemed_token: Option<String>,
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

fn sanitize_session_label(session_key: &str) -> String {
    let tail = session_key.rsplit('/').next().unwrap_or("session");
    let cleaned: String = tail
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(32)
        .collect();
    if cleaned.is_empty() {
        "session".to_owned()
    } else {
        cleaned
    }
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
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    };

    use wayland_client::protocol::wl_output;

    use super::*;
    use crate::{picker_client::PickerFuture, request::validate_object_path};

    struct MockMediaBackend {
        catalog: CaptureCatalog,
        next_node_id: AtomicU32,
        stopped_count: Arc<AtomicUsize>,
    }

    impl MockMediaBackend {
        fn new(catalog: CaptureCatalog) -> Self {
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

    struct MockPicker {
        reply: Mutex<Option<(bool, String, bool)>>,
        delay: Duration,
        calls: AtomicUsize,
        cancels: AtomicUsize,
    }

    impl MockPicker {
        fn accepting(ids_json: &str, persist: bool) -> Self {
            Self {
                reply: Mutex::new(Some((true, ids_json.to_owned(), persist))),
                delay: Duration::ZERO,
                calls: AtomicUsize::new(0),
                cancels: AtomicUsize::new(0),
            }
        }

        fn slow() -> Self {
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

    fn sample_catalog() -> CaptureCatalog {
        let mut catalog = CaptureCatalog::new();
        catalog.upsert_output(OutputCatalogEntry {
            global_id: 1,
            connector_name: "DP-1".to_owned(),
            description: "Primary Display".to_owned(),
            logical_x: 1920,
            logical_y: 0,
            logical_width: 2560,
            logical_height: 1440,
            mode_width: 2560,
            mode_height: 1440,
            refresh_mhz: 144_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        });
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-100".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Docs".to_owned(),
            handle: None,
        });
        catalog
    }

    #[tokio::test]
    async fn full_screencast_lifecycle_stream_metadata_and_restore_token_auto_match() {
        let req_reg = RequestRegistry::new();
        let sess_reg = SessionRegistry::new();
        let media = Arc::new(MockMediaBackend::new(sample_catalog()));
        let picker = Arc::new(MockPicker::accepting(r#"["monitor:DP-1"]"#, true));
        let backend = ScreenCastBackend::with_components(
            req_reg.clone(),
            sess_reg.clone(),
            RestoreTokenStore::in_memory(),
            Arc::clone(&media) as Arc<dyn ScreenCastMediaBackend>,
            Arc::clone(&picker) as Arc<dyn PortalPickerTransport>,
        );

        let h1 = validate_object_path("/org/freedesktop/portal/desktop/request/1/c1").expect("h1");
        let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/s1").expect("s1");

        // CreateSession
        let (code, _) = backend
            .create_session(
                None,
                Some(":1.5".to_owned()),
                h1.clone(),
                s1.clone(),
                "com.obsproject.Studio".to_owned(),
                HashMap::new(),
            )
            .await;
        assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
        assert_eq!(
            backend.session_phase(s1.as_str()),
            Some(ScreenCastPhase::Created)
        );

        // Start before SelectSources must fail cleanly.
        let (early_start, _) = backend
            .start(
                PortalCallContext::local_caller(":1.5"),
                h1.clone(),
                s1.clone(),
                "com.obsproject.Studio".to_owned(),
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(early_start, PORTAL_RESPONSE_OTHER);

        // Wrong app_id on SelectSources must fail cleanly.
        let (wrong_app, _) =
            backend.select_sources(Some(":1.5"), &h1, &s1, "org.other.App", &HashMap::new());
        assert_eq!(wrong_app, PORTAL_RESPONSE_OTHER);

        // Valid SelectSources with persist_mode=1 (in-memory) & cursor_mode=4 (Metadata).
        let mut sel_opts = HashMap::new();
        sel_opts.insert("types".to_owned(), OwnedValue::from(3_u32));
        sel_opts.insert("multiple".to_owned(), OwnedValue::from(false));
        sel_opts.insert("cursor_mode".to_owned(), OwnedValue::from(4_u32));
        sel_opts.insert("persist_mode".to_owned(), OwnedValue::from(1_u32));
        let (sel_code, _) =
            backend.select_sources(Some(":1.5"), &h1, &s1, "com.obsproject.Studio", &sel_opts);
        assert_eq!(sel_code, PORTAL_RESPONSE_SUCCESS);
        assert_eq!(
            backend.session_phase(s1.as_str()),
            Some(ScreenCastPhase::SourcesSelected)
        );

        // Duplicate SelectSources rejected.
        let (dup_sel, _) =
            backend.select_sources(Some(":1.5"), &h1, &s1, "com.obsproject.Studio", &sel_opts);
        assert_eq!(dup_sel, PORTAL_RESPONSE_OTHER);

        // Start succeeds, returns stream dict + restore_token.
        let h2 = validate_object_path("/org/freedesktop/portal/desktop/request/1/st1").expect("h2");
        let (start_code, start_res) = backend
            .start(
                PortalCallContext::local_caller(":1.5"),
                h2,
                s1.clone(),
                "com.obsproject.Studio".to_owned(),
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(start_code, PORTAL_RESPONSE_SUCCESS);
        assert_eq!(
            backend.session_phase(s1.as_str()),
            Some(ScreenCastPhase::Started)
        );
        assert_eq!(picker.calls.load(Ordering::SeqCst), 1);

        let streams_val = start_res.get("streams").expect("streams key");
        let decoded_streams: Vec<(u32, HashMap<String, OwnedValue>)> =
            streams_val.clone().try_into().expect("decode a(ua{sv})");
        assert_eq!(decoded_streams.len(), 1);
        let (node_id, props) = &decoded_streams[0];
        assert_eq!(*node_id, 42);
        let id_str: &str = props.get("id").expect("id").try_into().expect("id str");
        assert_eq!(id_str, "monitor:DP-1");
        let source_type: u32 = props
            .get("source_type")
            .expect("source_type")
            .try_into()
            .expect("source_type u32");
        assert_eq!(source_type, SOURCE_TYPE_MONITOR);
        let mapping_id: &str = props
            .get("mapping_id")
            .expect("mapping_id")
            .try_into()
            .expect("mapping_id str");
        assert_eq!(mapping_id, "DP-1");
        let pos: (i32, i32) = props
            .get("position")
            .expect("position")
            .clone()
            .try_into()
            .expect("position (ii)");
        assert_eq!(pos, (1920, 0));
        let size: (i32, i32) = props
            .get("size")
            .expect("size")
            .clone()
            .try_into()
            .expect("size (ii)");
        assert_eq!(size, (2560, 1440));

        let restore_token: String = start_res
            .get("restore_token")
            .expect("restore_token issued")
            .try_into()
            .map(str::to_owned)
            .expect("restore_token str");

        // Missing sender (None) when session has owner_bus_name = Some(":1.5") MUST fail closed!
        let (missing_sender_sel, _) =
            backend.select_sources(None, &h1, &s1, "com.obsproject.Studio", &HashMap::new());
        assert_eq!(missing_sender_sel, PORTAL_RESPONSE_OTHER);

        // Close session s1 -> media stream stopped deterministically and handle removed (reusable).
        assert!(
            sess_reg
                .close_session(s1.as_str(), false, HashMap::new())
                .await
        );
        assert_eq!(backend.session_phase(s1.as_str()), None);
        assert_eq!(media.stopped_count.load(Ordering::SeqCst), 1);

        // Reusing closed handle s1 with the issued restore_token skips picker AND rotates token!
        let (c2, _) = backend
            .create_session(
                None,
                Some(":1.5".to_owned()),
                h1.clone(),
                s1.clone(),
                "com.obsproject.Studio".to_owned(),
                HashMap::new(),
            )
            .await;
        assert_eq!(c2, PORTAL_RESPONSE_SUCCESS);
        let mut sel_opts2 = HashMap::new();
        sel_opts2.insert("types".to_owned(), OwnedValue::from(1_u32));
        sel_opts2.insert("persist_mode".to_owned(), OwnedValue::from(1_u32));
        sel_opts2.insert(
            "restore_token".to_owned(),
            OwnedValue::from(Str::from(restore_token.clone())),
        );
        let (sel2, _) =
            backend.select_sources(Some(":1.5"), &h1, &s1, "com.obsproject.Studio", &sel_opts2);
        assert_eq!(sel2, PORTAL_RESPONSE_SUCCESS);
        let h3 = validate_object_path("/org/freedesktop/portal/desktop/request/1/st2").expect("h3");
        let (st2, res2) = backend
            .start(
                PortalCallContext::local_caller(":1.5"),
                h3,
                s1.clone(),
                "com.obsproject.Studio".to_owned(),
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(st2, PORTAL_RESPONSE_SUCCESS);
        assert_eq!(
            picker.calls.load(Ordering::SeqCst),
            1,
            "restore token auto-match must skip interactive picker"
        );
        let rotated_token: String = res2
            .get("restore_token")
            .expect("rotated restore_token issued")
            .try_into()
            .map(str::to_owned)
            .expect("rotated token str");
        assert_ne!(rotated_token, restore_token);

        // Old redeemed token was revoked on rotation; replaying it falls back to picker.
        let s3 = validate_object_path("/org/freedesktop/portal/desktop/session/1/s3").expect("s3");
        let (c3, _) = backend
            .create_session(
                None,
                Some(":1.5".to_owned()),
                h1.clone(),
                s3.clone(),
                "com.obsproject.Studio".to_owned(),
                HashMap::new(),
            )
            .await;
        assert_eq!(c3, PORTAL_RESPONSE_SUCCESS);
        let (sel3, _) =
            backend.select_sources(Some(":1.5"), &h1, &s3, "com.obsproject.Studio", &sel_opts2);
        assert_eq!(sel3, PORTAL_RESPONSE_SUCCESS);
        let h4 = validate_object_path("/org/freedesktop/portal/desktop/request/1/st3").expect("h4");
        let (st3, _) = backend
            .start(
                PortalCallContext::local_caller(":1.5"),
                h4,
                s3,
                "com.obsproject.Studio".to_owned(),
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(st3, PORTAL_RESPONSE_SUCCESS);
        assert_eq!(
            picker.calls.load(Ordering::SeqCst),
            2,
            "revoked old token must not auto-match after rotation"
        );
    }

    #[tokio::test]
    async fn request_close_and_session_close_cancel_in_flight_start_with_code_1() {
        let req_reg = RequestRegistry::new();
        let sess_reg = SessionRegistry::new();
        let media = Arc::new(MockMediaBackend::new(sample_catalog()));
        let picker = Arc::new(MockPicker::slow());
        let backend = ScreenCastBackend::with_components(
            req_reg.clone(),
            sess_reg.clone(),
            RestoreTokenStore::in_memory(),
            media,
            Arc::clone(&picker) as Arc<dyn PortalPickerTransport>,
        );

        let h_create =
            validate_object_path("/org/freedesktop/portal/desktop/request/1/cr").expect("cr");
        let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/sc").expect("sc");
        let (c, _) = backend
            .create_session(
                None,
                None,
                h_create.clone(),
                s1.clone(),
                "app.test".to_owned(),
                HashMap::new(),
            )
            .await;
        assert_eq!(c, PORTAL_RESPONSE_SUCCESS);
        let (sel, _) = backend.select_sources(None, &h_create, &s1, "app.test", &HashMap::new());
        assert_eq!(sel, PORTAL_RESPONSE_SUCCESS);

        // 1. Request.Close() cancels Start and rolls back to SourcesSelected.
        let h_start =
            validate_object_path("/org/freedesktop/portal/desktop/request/1/start_cancel")
                .expect("st");
        let req_reg_bg = req_reg.clone();
        let h_start_str = h_start.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = req_reg_bg.cancel_by_path(&h_start_str);
        });

        let (code, res) = backend
            .start(
                PortalCallContext::local(),
                h_start,
                s1.clone(),
                "app.test".to_owned(),
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(code, PORTAL_RESPONSE_CANCELLED);
        assert!(res.is_empty());
        assert_eq!(picker.cancels.load(Ordering::SeqCst), 1);
        assert_eq!(req_reg.active_count(), 0);
        assert_eq!(
            backend.session_phase(s1.as_str()),
            Some(ScreenCastPhase::SourcesSelected)
        );

        // 2. Session.Close() during in-flight Start cancels picker immediately and removes session.
        let h_start2 =
            validate_object_path("/org/freedesktop/portal/desktop/request/1/start_sess_close")
                .expect("st2");
        let sess_reg_bg = sess_reg.clone();
        let s1_str = s1.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = sess_reg_bg
                .close_session(&s1_str, false, HashMap::new())
                .await;
        });

        let (code2, res2) = backend
            .start(
                PortalCallContext::local(),
                h_start2,
                s1.clone(),
                "app.test".to_owned(),
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(code2, PORTAL_RESPONSE_CANCELLED);
        assert!(res2.is_empty());
        assert_eq!(picker.cancels.load(Ordering::SeqCst), 2);
        assert_eq!(backend.session_phase(s1.as_str()), None);
    }

    #[tokio::test]
    async fn wait_for_node_id_retains_early_format_negotiated_and_constraints_update_formats() {
        use crate::{
            dmabuf_pool::{BufferAllocationKind, DRM_FORMAT_MOD_LINEAR, DmabufFormatOffer},
            pw_stream::ParsedVideoFormat,
        };
        use wayland_client::protocol::wl_shm;

        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(PwStreamEvent::FormatNegotiated {
            stream_id: 1,
            format: ParsedVideoFormat {
                format: PixelFormat::Argb8888,
                width: 1280,
                height: 720,
                framerate_num: 60,
                framerate_denom: 1,
                modifier: None,
                modifiers: Vec::new(),
                modifier_fixation_required: false,
            },
            allocation: BufferAllocationKind::MemFd,
        })
        .expect("send format");
        tx.send(PwStreamEvent::PacingChanged {
            stream_id: 1,
            pacing: CapturePacing::Active,
        })
        .expect("send pacing");
        tx.send(PwStreamEvent::NodeIdAssigned {
            stream_id: 1,
            node_id: 77,
        })
        .expect("send node_id");

        let cancel = RequestCancelToken::new();
        let (node_id, pacing, negotiated) = wait_for_node_id(&mut rx, &cancel)
            .await
            .expect("node id assigned");
        assert_eq!(node_id, 77);
        assert_eq!(pacing, CapturePacing::Active);
        let neg = negotiated.expect("early FormatNegotiated must be retained");
        assert_eq!(neg.format, PixelFormat::Argb8888);
        assert_eq!(neg.geometry.width, 1280);
        assert_eq!(neg.geometry.height, 720);

        // ConstraintsChanged updates dimensions and shm_formats while keeping dmabuf_formats
        // empty (matching the SHM-only capture backend and MAP_BUFFERS PipeWire stream).
        let mut cfg = StreamConfig {
            stream_id: 1,
            session_label: "s".to_owned(),
            stream_index: 0,
            target_label: "win".to_owned(),
            width: 1,
            height: 1,
            max_refresh_hz: 60,
            cursor_mode: CursorMode::Hidden,
            dmabuf_formats: Vec::new(),
            shm_formats: vec![PixelFormat::Xrgb8888],
        };
        let constraints = SessionConstraints {
            width: 800,
            height: 600,
            shm_formats: vec![wl_shm::Format::Argb8888],
            dmabuf_device: None,
            dmabuf_formats: vec![DmabufFormatOffer {
                fourcc: PixelFormat::Argb8888.to_fourcc(),
                modifiers: vec![DRM_FORMAT_MOD_LINEAR],
            }],
        };
        assert!(apply_session_constraints(&mut cfg, &constraints));
        assert_eq!(cfg.width, 800);
        assert_eq!(cfg.height, 600);
        assert_eq!(cfg.shm_formats, vec![PixelFormat::Argb8888]);
        assert!(
            cfg.dmabuf_formats.is_empty(),
            "SHM capture streams must not advertise compositor DMA-BUF formats under MAP_BUFFERS"
        );
        assert!(!apply_session_constraints(&mut cfg, &constraints));
    }

    #[test]
    fn dbus_interface_exposes_screencast_v5_contract_and_rejects_invalid_options() {
        use zbus::object_server::Interface;

        let backend = ScreenCastBackend::with_components(
            RequestRegistry::new(),
            SessionRegistry::new(),
            RestoreTokenStore::in_memory(),
            Arc::new(MockMediaBackend::new(sample_catalog())),
            Arc::new(MockPicker::accepting("[]", false)),
        );
        let iface = ScreenCastDbusInterface {
            backend,
            connection: None,
        };
        assert_eq!(
            ScreenCastDbusInterface::name(),
            crate::PORTAL_SCREENCAST_INTERFACE
        );
        assert_eq!(iface.version(), SCREENCAST_VERSION);
        assert_eq!(iface.available_source_types(), AVAILABLE_SOURCE_TYPES);
        assert_eq!(iface.available_cursor_modes(), AVAILABLE_CURSOR_MODES);

        let mut xml = String::new();
        iface.introspect_to_writer(&mut xml, 0);
        assert!(
            xml.contains("CreateSession"),
            "missing CreateSession: {xml}"
        );
        assert!(
            xml.contains("SelectSources"),
            "missing SelectSources: {xml}"
        );
        assert!(xml.contains("Start"), "missing Start: {xml}");
        assert!(
            xml.contains("name=\"AvailableSourceTypes\" type=\"u\" access=\"read\""),
            "missing AvailableSourceTypes: {xml}"
        );
        assert!(
            xml.contains("name=\"AvailableCursorModes\" type=\"u\" access=\"read\""),
            "missing AvailableCursorModes: {xml}"
        );
        assert!(
            xml.contains("name=\"version\" type=\"u\" access=\"read\""),
            "missing version property: {xml}"
        );

        // Verify wire signature of encoded streams value is strictly a(ua{sv}).
        let encoded = encode_streams_owned_value(&[ScreenCastStreamInfo {
            node_id: 99,
            id: "monitor:DP-1".to_owned(),
            position: (0, 0),
            size: (1920, 1080),
            source_type: SOURCE_TYPE_MONITOR,
            mapping_id: "DP-1".to_owned(),
        }])
        .expect("encode streams");
        assert_eq!(encoded.value_signature(), "a(ua{sv})");

        // Invalid SelectSources options are rejected cleanly.
        for (key, val) in [
            ("types", OwnedValue::from(0_u32)),
            ("types", OwnedValue::from(99_u32)),
            ("cursor_mode", OwnedValue::from(3_u32)),
            ("persist_mode", OwnedValue::from(5_u32)),
            ("restore_token", OwnedValue::from(Str::from(""))),
        ] {
            let mut opts = HashMap::new();
            opts.insert(key.to_owned(), val);
            assert!(
                parse_select_sources_options(&opts).is_err(),
                "expected invalid `{key}` to be rejected"
            );
        }
    }

    #[tokio::test]
    async fn ensure_wayland_evicts_dead_worker_after_peer_eof() {
        let (client, server_sock, _registry_id) =
            crate::wayland_capture::tests::spawn_test_mock_client();
        let client = Arc::new(client);
        let backend = LiveScreenCastMediaBackend::with_wayland(Arc::clone(&client));

        // While connected, ensure_wayland returns the cached live client.
        let cached = backend
            .ensure_wayland()
            .expect("live cached client must be returned");
        assert!(Arc::ptr_eq(&cached, &client));
        assert!(cached.is_alive());

        // Close peer socket and wait for worker exit.
        drop(server_sock);
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while client.is_alive() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!client.is_alive());

        // Once the cached worker exited, ensure_wayland must evict it and attempt a fresh
        // Wayland connection (which errors under headless WAYLAND_DISPLAY rather than returning
        // the stale dead client).
        let err = backend
            .ensure_wayland()
            .expect_err("dead client must be evicted instead of reused");
        assert!(matches!(err, ScreenCastError::Media(_)));
    }
}
