// SPDX-License-Identifier: MIT

use super::{
    INITIAL_CONSTRAINTS_TIMEOUT, NODE_ID_ASSIGN_TIMEOUT, ResolvedCaptureSource, ScreenCastError,
    ScreenCastStreamInfo, StartedMediaStream,
};
use crate::{
    dmabuf_pool::{NegotiatedFormat, PixelFormat, compute_frame_geometry},
    pw_stream::{
        CapturePacing, PwCommand, PwFramePayload, PwStreamEngine, PwStreamEvent, PwVideoFrame,
        StreamConfig,
    },
    request::RequestCancelToken,
    wayland_capture::{
        CaptureSessionCommand, CaptureSessionEvent, CursorMode, SessionConstraints,
        WaylandCaptureClient,
    },
};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::timeout,
};
use tracing::{debug, info, warn};

pub(super) struct StreamRequest {
    pub(super) session_label: String,
    pub(super) stream_index: usize,
    pub(super) source: ResolvedCaptureSource,
    pub(super) cursor_mode: CursorMode,
    pub(super) cancel_token: RequestCancelToken,
    pub(super) on_target_closed: Arc<dyn Fn() + Send + Sync>,
}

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
    #[must_use]
    pub fn new() -> Self {
        Self {
            wayland: Mutex::new(None),
            pipewire: Mutex::new(None),
            next_stream_id: AtomicU64::new(1),
        }
    }

    #[must_use]
    pub fn with_wayland(wayland: Arc<WaylandCaptureClient>) -> Self {
        Self {
            wayland: Mutex::new(Some(wayland)),
            pipewire: Mutex::new(None),
            next_stream_id: AtomicU64::new(1),
        }
    }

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

    pub(super) async fn start_live_stream(
        &self,
        request: StreamRequest,
    ) -> Result<StartedMediaStream, ScreenCastError> {
        let StreamRequest {
            session_label,
            stream_index,
            source,
            cursor_mode,
            cancel_token,
            on_target_closed,
        } = request;
        let wl = self.ensure_wayland()?;
        let pw = self.ensure_pipewire()?;
        let stream_id = self.next_stream_id.fetch_add(1, Ordering::Relaxed);

        let (wl_session_id, mut wl_rx) = wl
            .start_external_session(source.target.clone(), cursor_mode, true)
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
            dmabuf_device: None,
            dmabuf_formats: Vec::new(),
            shm_formats: vec![
                PixelFormat::Xrgb8888,
                PixelFormat::Argb8888,
                PixelFormat::Abgr8888,
            ],
        };

        let endpoints = StreamEndpoints {
            wl,
            pw,
            wl_session_id,
            stream_id,
        };
        let (node_id, pw_rx) = endpoints
            .initialize(&mut stream_cfg, &mut wl_rx, &cancel_token)
            .await?;
        let initial_width = stream_cfg.width;
        let initial_height = stream_cfg.height;

        let (stop_tx, stop_rx) = watch::channel(false);
        let pump = StreamPump {
            endpoints: endpoints.clone(),
            stream_cfg,
            on_target_closed,
        };
        let pump_task: JoinHandle<()> = tokio::spawn(pump.run(stop_rx, pw_rx, wl_rx));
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
            endpoints.stop();
            pump_task.abort();
        }))
    }
}

#[derive(Clone)]
struct StreamEndpoints {
    wl: Arc<WaylandCaptureClient>,
    pw: Arc<PwStreamEngine>,
    wl_session_id: u64,
    stream_id: u64,
}

impl StreamEndpoints {
    fn stop_capture(&self) {
        let _ = self.wl.send_session_command(CaptureSessionCommand::Stop {
            session_id: self.wl_session_id,
        });
    }

    fn stop(&self) {
        self.stop_capture();
        let _ = self.pw.send(PwCommand::DestroyStream {
            stream_id: self.stream_id,
        });
    }

    async fn initialize(
        &self,
        stream_cfg: &mut StreamConfig,
        wl_rx: &mut mpsc::UnboundedReceiver<CaptureSessionEvent>,
        cancel_token: &RequestCancelToken,
    ) -> Result<(u32, mpsc::UnboundedReceiver<PwStreamEvent>), ScreenCastError> {
        if let Some(constraints) = wait_for_initial_constraints(wl_rx, cancel_token)
            .await
            .inspect_err(|_| self.stop_capture())?
        {
            apply_session_constraints(stream_cfg, &constraints);
        }
        let (pw_tx, mut pw_rx) = mpsc::unbounded_channel();
        if let Err(err) = self.pw.send(PwCommand::CreateStream {
            config: stream_cfg.clone(),
            event_tx: pw_tx,
        }) {
            self.stop_capture();
            return Err(ScreenCastError::Media(err.to_string()));
        }
        let (node_id, initial_pacing, initial_negotiated, early_events) = wait_for_node_id(
            &mut pw_rx,
            cancel_token,
            stream_cfg.effective_max_refresh_hz(),
        )
        .await
        .inspect_err(|_| self.stop())?;
        if let Some((negotiated, min_frame_interval)) = initial_negotiated {
            let _ = self
                .wl
                .send_session_command(CaptureSessionCommand::UpdateFormat {
                    session_id: self.wl_session_id,
                    format: negotiated,
                    min_frame_interval,
                });
        }
        self.forward_early_events(early_events, initial_pacing);
        Ok((node_id, pw_rx))
    }

    fn forward_early_events(&self, early_events: Vec<PwStreamEvent>, pacing: CapturePacing) {
        let mut deferred_leases = Vec::new();
        for ev in early_events {
            match ev {
                PwStreamEvent::SlotLeased { .. } => deferred_leases.push(ev),
                other => self.forward_buffer_event(other),
            }
        }
        if pacing == CapturePacing::Active {
            let _ = self.wl.send_session_command(CaptureSessionCommand::Resume {
                session_id: self.wl_session_id,
            });
        }
        for lease in deferred_leases {
            self.forward_buffer_event(lease);
        }
    }

    fn forward_buffer_event(&self, ev: PwStreamEvent) {
        let cmd = match ev {
            PwStreamEvent::BufferAdded {
                pool_generation,
                slot_id,
                buffer,
                ..
            } => CaptureSessionCommand::RegisterBuffer {
                session_id: self.wl_session_id,
                pool_generation,
                slot_id,
                buffer,
            },
            PwStreamEvent::BufferRemoved {
                pool_generation,
                slot_id,
                ..
            } => CaptureSessionCommand::UnregisterBuffer {
                session_id: self.wl_session_id,
                pool_generation,
                slot_id,
            },
            PwStreamEvent::SlotLeased {
                pool_generation,
                slot_id,
                ..
            } => CaptureSessionCommand::OfferSlot {
                session_id: self.wl_session_id,
                pool_generation,
                slot_id,
            },
            _ => return,
        };
        let _ = self.wl.send_session_command(cmd);
    }
}

struct StreamPump {
    endpoints: StreamEndpoints,
    stream_cfg: StreamConfig,
    on_target_closed: Arc<dyn Fn() + Send + Sync>,
}

impl StreamPump {
    async fn run(
        mut self,
        mut stop_rx: watch::Receiver<bool>,
        mut pw_rx: mpsc::UnboundedReceiver<PwStreamEvent>,
        mut wl_rx: mpsc::UnboundedReceiver<CaptureSessionEvent>,
    ) {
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
                        (self.on_target_closed)();
                        break;
                    };
                    if self.handle_pipewire(ev).is_break() {
                        break;
                    }
                }
                maybe_wl = wl_rx.recv() => {
                    let Some(ev) = maybe_wl else {
                        (self.on_target_closed)();
                        break;
                    };
                    if self.handle_wayland(ev).is_break() {
                        break;
                    }
                }
            }
        }
        self.endpoints.stop();
    }

    fn handle_pipewire(&self, ev: PwStreamEvent) -> ControlFlow<()> {
        let StreamEndpoints {
            ref wl,
            wl_session_id,
            stream_id,
            ..
        } = self.endpoints;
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
                let _ = wl.send_session_command(cmd);
            }
            PwStreamEvent::FormatNegotiated {
                format, allocation, ..
            } => {
                if let Some((negotiated, min_frame_interval)) = negotiated_format_with_pacing(
                    &format,
                    allocation,
                    self.stream_cfg.effective_max_refresh_hz(),
                ) {
                    let _ = wl.send_session_command(CaptureSessionCommand::UpdateFormat {
                        session_id: wl_session_id,
                        format: negotiated,
                        min_frame_interval,
                    });
                }
            }
            ev @ (PwStreamEvent::BufferAdded { .. }
            | PwStreamEvent::BufferRemoved { .. }
            | PwStreamEvent::SlotLeased { .. }) => {
                self.endpoints.forward_buffer_event(ev);
            }
            PwStreamEvent::FrameConsumed {
                pool_generation,
                slot_index,
                ..
            } => {
                let _ = wl.send_session_command(CaptureSessionCommand::ReleaseSlot {
                    session_id: wl_session_id,
                    pool_generation,
                    slot_index,
                });
            }
            PwStreamEvent::Error { message, .. } => {
                warn!(stream_id, error = %message, "PipeWire ScreenCast stream error");
                (self.on_target_closed)();
                return ControlFlow::Break(());
            }
            PwStreamEvent::Destroyed { .. } => {
                (self.on_target_closed)();
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }

    fn handle_wayland(&mut self, ev: CaptureSessionEvent) -> ControlFlow<()> {
        let StreamEndpoints {
            ref pw,
            wl_session_id,
            stream_id,
            ..
        } = self.endpoints;
        match ev {
            CaptureSessionEvent::ConstraintsChanged(constraints) => {
                if apply_session_constraints(&mut self.stream_cfg, &constraints) {
                    let _ = pw.send(PwCommand::UpdateParams {
                        stream_id,
                        config: self.stream_cfg.clone(),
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
                let _ = pw.send(PwCommand::PushFrame {
                    stream_id,
                    frame: pw_frame,
                });
            }
            CaptureSessionEvent::SlotFrameReady(frame) => {
                let pts_ns = frame
                    .presentation_time_ns
                    .and_then(|ns| i64::try_from(ns).ok())
                    .unwrap_or(-1);
                let pw_frame = PwVideoFrame {
                    width: frame.width,
                    height: frame.height,
                    stride: frame.stride,
                    format: frame.format,
                    payload: PwFramePayload::Slot {
                        slot_id: frame.slot_id,
                    },
                    pool_generation: frame.pool_generation,
                    slot_index: 0,
                    pts_ns,
                    damage: frame.damage,
                    cursor: frame.cursor,
                };
                let _ = pw.send(PwCommand::PushFrame {
                    stream_id,
                    frame: pw_frame,
                });
            }
            CaptureSessionEvent::SlotReturnedUnused {
                pool_generation,
                slot_id,
                retry_lease,
            } => {
                let _ = pw.send(PwCommand::SlotReturnedUnused {
                    stream_id,
                    pool_generation,
                    slot_id,
                    retry_lease,
                });
            }
            CaptureSessionEvent::CursorUpdated(cursor) => {
                let _ = pw.send(PwCommand::PushCursorUpdate { stream_id, cursor });
            }
            CaptureSessionEvent::Stopped { reason } => {
                info!(
                    stream_id,
                    wl_session_id,
                    ?reason,
                    "Wayland ScreenCast capture target stopped; closing portal session"
                );
                (self.on_target_closed)();
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }
}

fn dimensions_changed(cfg: &StreamConfig, constraints: &SessionConstraints) -> bool {
    if constraints.width == 0 || constraints.height == 0 {
        return false;
    }
    constraints.width != cfg.width || constraints.height != cfg.height
}

fn apply_session_constraints(
    stream_cfg: &mut StreamConfig,
    constraints: &SessionConstraints,
) -> bool {
    let mut changed = false;
    if dimensions_changed(stream_cfg, constraints) {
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

    if stream_cfg.dmabuf_device != constraints.dmabuf_device {
        stream_cfg.dmabuf_device = constraints.dmabuf_device;
        changed = true;
    }

    if stream_cfg.dmabuf_formats != constraints.dmabuf_formats {
        stream_cfg
            .dmabuf_formats
            .clone_from(&constraints.dmabuf_formats);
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
                CaptureSessionEvent::FrameReady(_)
                | CaptureSessionEvent::SlotFrameReady(_)
                | CaptureSessionEvent::SlotReturnedUnused { .. }
                | CaptureSessionEvent::CursorUpdated(_) => {}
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

type NegotiatedWithPacing = (NegotiatedFormat, Option<std::time::Duration>);

fn negotiated_format_with_pacing(
    format: &crate::pw_stream::ParsedVideoFormat,
    allocation: crate::dmabuf_pool::BufferAllocationKind,
    fallback_max_hz: u32,
) -> Option<NegotiatedWithPacing> {
    let geometry = compute_frame_geometry(format.width, format.height, format.format).ok()?;
    let min_frame_interval = format.min_frame_interval(fallback_max_hz);
    Some((
        NegotiatedFormat {
            format: format.format,
            geometry,
            allocation,
        },
        min_frame_interval,
    ))
}

async fn wait_for_node_id(
    pw_rx: &mut mpsc::UnboundedReceiver<PwStreamEvent>,
    cancel_token: &RequestCancelToken,
    fallback_max_hz: u32,
) -> Result<
    (
        u32,
        CapturePacing,
        Option<NegotiatedWithPacing>,
        Vec<PwStreamEvent>,
    ),
    ScreenCastError,
> {
    let mut pacing = CapturePacing::Paused;
    let mut negotiated: Option<NegotiatedWithPacing> = None;
    let mut early_events = Vec::new();
    let wait_fut = async {
        while let Some(ev) = pw_rx.recv().await {
            match ev {
                PwStreamEvent::NodeIdAssigned { node_id, .. } => {
                    return Ok((node_id, pacing, negotiated, early_events));
                }
                PwStreamEvent::PacingChanged { pacing: p, .. } => pacing = p,
                PwStreamEvent::FormatNegotiated {
                    format, allocation, ..
                } => {
                    if let Some(item) =
                        negotiated_format_with_pacing(&format, allocation, fallback_max_hz)
                    {
                        negotiated = Some(item);
                    }
                }
                ev @ (PwStreamEvent::BufferAdded { .. }
                | PwStreamEvent::BufferRemoved { .. }
                | PwStreamEvent::SlotLeased { .. }) => early_events.push(ev),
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

#[cfg(test)]
mod tests;
