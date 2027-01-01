// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use kylver_services::{
    AudioMoveOutcome, AudioMoveRequest, AudioMoveStatus, AudioObjectHandle, AudioStreamDirection,
    ObservedRoute, PipeWireSnapshot, RememberRouteRequest, RememberRouteUpdate,
    SavedAudioDeviceTarget, SavedAudioRouteKey,
};
use rune::TextEdit;

mod geometry;
mod order;
use geometry::points_close;
pub use geometry::{AudioGraphGeometry, DEVICE_SNAP_MARGIN_PX, WIRE_DRAG_THRESHOLD_PX};
pub use order::{AppOrderKey, AudioStableOrder};

pub const CONFIRM_PULSE_DURATION: Duration = Duration::from_millis(160);
pub const PENDING_MOVE_TIMEOUT: Duration = Duration::from_secs(5);
pub const GRAPH_MIN_CONTENT_WIDTH: f32 = 760.0;
pub const GRAPH_AUTO_MAX_ROWS: usize = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioViewMode {
    #[default]
    Graph,
    List,
    Devices,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingMoveStage {
    Connecting,
    UnlinkedHistorical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioMoveIntent {
    pub stream_id: u32,
    pub direction: AudioStreamDirection,
    pub target_device_id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAudioMove {
    pub request_id: String,
    pub stream: AudioObjectHandle,
    pub direction: AudioStreamDirection,
    pub app_label: String,
    pub from_device: Option<AudioObjectHandle>,
    pub from_label: String,
    pub to_device: AudioObjectHandle,
    pub to_label: String,
    pub dispatched_at: Instant,
    pub stage: PendingMoveStage,
    pub reply_received: bool,
    pub was_undo: bool,
    pub restore_saved_route: Option<RememberRouteUpdate>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioUndoEntry {
    pub stream: AudioObjectHandle,
    pub direction: AudioStreamDirection,
    pub app_label: String,
    pub previous_device: AudioObjectHandle,
    pub previous_label: String,
    pub new_device: AudioObjectHandle,
    pub new_label: String,
    pub previous_saved_route: Option<RememberRouteUpdate>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveAudioWireDrag {
    pub stream: AudioObjectHandle,
    pub direction: AudioStreamDirection,
    pub entry_id: String,
    pub app_label: String,
    pub source_socket_key: String,
    pub current_device_id: Option<u32>,
    pub start_window: [f32; 2],
    pub pointer_window: [f32; 2],
    pub dragging: bool,
    pub snapped_device_id: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmPulse {
    pub device_id: u32,
    pub stream_id: u32,
    pub direction: AudioStreamDirection,
    pub started_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutePrefError {
    pub message: String,
    pub retry_request: RememberRouteRequest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingFeedback {
    pub stream_id: Option<u32>,
    pub is_error: bool,
    pub message: String,
    pub retry_move: Option<AudioMoveIntent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyboardWireOrigin {
    pub socket_key: String,
    pub stream_id: u32,
    pub direction: AudioStreamDirection,
    pub focused_index: usize,
}

pub struct AudioRoutingUiState {
    pub user_view: Option<AudioViewMode>,
    pub selected_entry_id: Option<String>,
    pub selected_direction: Option<AudioStreamDirection>,
    pub filter_query: TextEdit,
    pub drag: Option<ActiveAudioWireDrag>,
    pub geometry: AudioGraphGeometry,
    pub pending_moves: BTreeMap<u32, PendingAudioMove>,
    pub undo_entry: Option<AudioUndoEntry>,
    pub confirm_pulse: Option<ConfirmPulse>,
    pub pref_error: Option<RoutePrefError>,
    pub feedback: Option<RoutingFeedback>,
    pub keyboard_wire_origin: Option<KeyboardWireOrigin>,
    pub last_generation: u64,
    pub order: AudioStableOrder,
    pub(crate) mic_monitor: super::audio_volume::MicMonitorLease,
    next_request_seq: u64,
}

impl Default for AudioRoutingUiState {
    fn default() -> Self {
        Self {
            user_view: None,
            selected_entry_id: None,
            selected_direction: None,
            filter_query: TextEdit::new(""),
            drag: None,
            geometry: AudioGraphGeometry::default(),
            pending_moves: BTreeMap::new(),
            undo_entry: None,
            confirm_pulse: None,
            pref_error: None,
            feedback: None,
            keyboard_wire_origin: None,
            last_generation: 0,
            order: AudioStableOrder::default(),
            mic_monitor: super::audio_volume::MicMonitorLease::default(),
            next_request_seq: 1,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconcileEffects {
    pub remember_updates: Vec<RememberRouteUpdate>,
    pub fallback_focus_key: Option<String>,
}

struct ReconcileContext<'a> {
    snapshot: &'a PipeWireSnapshot,
    now: Instant,
    effects: ReconcileEffects,
}

fn should_auto_graph(content_width: f32, app_row_count: usize, routing_available: bool) -> bool {
    let fits = content_width >= GRAPH_MIN_CONTENT_WIDTH;
    let compact_enough = app_row_count <= GRAPH_AUTO_MAX_ROWS;
    fits && compact_enough && routing_available
}

impl AudioRoutingUiState {
    #[must_use]
    pub fn effective_view(
        &self,
        content_width: f32,
        app_row_count: usize,
        routing_available: bool,
    ) -> AudioViewMode {
        match self.user_view {
            Some(AudioViewMode::Devices) => AudioViewMode::Devices,
            Some(AudioViewMode::List) => AudioViewMode::List,
            Some(AudioViewMode::Graph) => {
                if content_width >= GRAPH_MIN_CONTENT_WIDTH {
                    AudioViewMode::Graph
                } else {
                    AudioViewMode::List
                }
            }
            None => {
                if should_auto_graph(content_width, app_row_count, routing_available) {
                    AudioViewMode::Graph
                } else {
                    AudioViewMode::List
                }
            }
        }
    }

    pub fn next_request_id(&mut self) -> String {
        let seq = self.next_request_seq;
        self.next_request_seq = self.next_request_seq.wrapping_add(1);
        format!("settings-move-{seq}")
    }

    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.dragging)
    }

    #[must_use]
    pub fn has_active_drag(&self) -> bool {
        self.drag.is_some()
    }

    pub fn cancel_drag(&mut self) -> Option<String> {
        self.drag.take().map(|d| d.source_socket_key)
    }

    #[must_use]
    pub fn has_pending_move(&self, stream_id: u32) -> bool {
        self.pending_moves.contains_key(&stream_id)
    }

    #[must_use]
    pub fn active_pulse(&self, now: Instant) -> Option<&ConfirmPulse> {
        self.confirm_pulse
            .as_ref()
            .filter(|p| now.saturating_duration_since(p.started_at) < CONFIRM_PULSE_DURATION)
    }

    pub fn prune_expired_pulse(&mut self, now: Instant) -> bool {
        if self
            .confirm_pulse
            .as_ref()
            .is_some_and(|p| now.saturating_duration_since(p.started_at) >= CONFIRM_PULSE_DURATION)
        {
            self.confirm_pulse = None;
            return true;
        }
        false
    }

    pub fn update_drag_pointer(
        &mut self,
        pointer_window: [f32; 2],
        snapshot: &PipeWireSnapshot,
    ) -> bool {
        let Some(drag) = self.drag.as_mut() else {
            return false;
        };
        let dx = pointer_window[0] - drag.start_window[0];
        let dy = pointer_window[1] - drag.start_window[1];
        let threshold_met = drag.dragging || (dx * dx + dy * dy).sqrt() >= WIRE_DRAG_THRESHOLD_PX;
        let compatible_ids = compatible_device_ids(snapshot, drag.direction);
        let next_snap = if threshold_met {
            self.geometry.resolve_snap_target(
                pointer_window,
                &compatible_ids,
                drag.current_device_id,
            )
        } else {
            None
        };
        let changed = drag.dragging != threshold_met
            || drag.snapped_device_id != next_snap
            || (threshold_met && !points_close(drag.pointer_window, pointer_window));
        drag.dragging = threshold_met;
        drag.pointer_window = pointer_window;
        drag.snapped_device_id = next_snap;
        changed
    }

    pub fn apply_move_outcome(&mut self, stream_id: u32, outcome: &AudioMoveOutcome) {
        let Some(pending) = self.pending_moves.get_mut(&stream_id) else {
            return;
        };
        if pending.request_id != outcome.request_id {
            return;
        }
        pending.reply_received = true;
        match &outcome.status {
            AudioMoveStatus::Accepted => {}
            AudioMoveStatus::Unchanged => {
                self.pending_moves.remove(&stream_id);
            }
            AudioMoveStatus::Failed { message, .. } => {
                let intent = AudioMoveIntent {
                    stream_id,
                    direction: pending.direction,
                    target_device_id: pending.to_device.node_id,
                };
                self.pending_moves.remove(&stream_id);
                self.feedback = Some(RoutingFeedback {
                    stream_id: Some(stream_id),
                    is_error: true,
                    message: message.clone(),
                    retry_move: Some(intent),
                });
            }
        }
    }

    pub fn reconcile_snapshot(
        &mut self,
        snapshot: &PipeWireSnapshot,
        now: Instant,
    ) -> ReconcileEffects {
        self.prune_expired_pulse(now);
        let gen_changed =
            self.last_generation != 0 && self.last_generation != snapshot.routing.generation;
        self.last_generation = snapshot.routing.generation;

        if !snapshot.available || gen_changed {
            self.handle_service_disruption(gen_changed);
            return ReconcileEffects::default();
        }

        let mut ctx = ReconcileContext {
            snapshot,
            now,
            effects: ReconcileEffects::default(),
        };
        self.reconcile_active_drag(&mut ctx);
        self.reconcile_pending_moves(&mut ctx);
        self.reconcile_undo(snapshot);
        ctx.effects
    }

    fn handle_service_disruption(&mut self, restarted: bool) {
        let had_pending = !self.pending_moves.is_empty();
        self.drag = None;
        self.pending_moves.clear();
        self.undo_entry = None;
        self.keyboard_wire_origin = None;
        if had_pending && restarted {
            self.feedback = Some(RoutingFeedback {
                stream_id: None,
                is_error: true,
                message: "Audio service restarted; refreshed active routes".to_owned(),
                retry_move: None,
            });
        }
    }

    fn reconcile_active_drag(&mut self, ctx: &mut ReconcileContext<'_>) {
        let snapshot = ctx.snapshot;
        let Some(drag) = self.drag.as_ref() else {
            return;
        };
        let drag_stream_id = drag.stream.node_id;
        let drag_direction = drag.direction;
        let stream_alive = snapshot
            .stream_handle(drag_stream_id)
            .is_some_and(|h| h == drag.stream);
        if !stream_alive {
            self.drag = None;
            return;
        }
        let compatible = compatible_device_ids(snapshot, drag_direction);
        if let Some(source_device_id) = parse_device_socket_key(&drag.source_socket_key)
            && !compatible.contains(&source_device_id)
        {
            let app_label = drag.app_label.clone();
            let actual = route_label(snapshot, drag_stream_id);
            self.drag = None;
            self.feedback = Some(RoutingFeedback {
                stream_id: Some(drag_stream_id),
                is_error: true,
                message: format!("Source device disconnected; {app_label} is now using {actual}"),
                retry_move: None,
            });
            ctx.effects.fallback_focus_key =
                Some(app_socket_element_key(drag_stream_id, drag_direction));
            return;
        }
        let observed_device_id = snapshot.stream_route(drag_stream_id).direct_device_id();
        let target_disconnected = drag
            .snapped_device_id
            .is_some_and(|target_id| !compatible.contains(&target_id));
        if let Some(d) = self.drag.as_mut() {
            d.current_device_id = observed_device_id;
            if target_disconnected || d.snapped_device_id == observed_device_id {
                d.snapped_device_id = None;
            }
        }
        if target_disconnected {
            let actual = route_label(snapshot, drag_stream_id);
            self.feedback = Some(RoutingFeedback {
                stream_id: Some(drag_stream_id),
                is_error: true,
                message: format!("Target device disconnected; still using {actual}"),
                retry_move: None,
            });
        }
    }

    fn reconcile_pending_moves(&mut self, ctx: &mut ReconcileContext<'_>) {
        let ids: Vec<u32> = self.pending_moves.keys().copied().collect();
        for stream_id in ids {
            self.reconcile_one_pending(stream_id, ctx);
        }
    }

    fn reconcile_one_pending(&mut self, stream_id: u32, ctx: &mut ReconcileContext<'_>) {
        let Some(pending) = self.pending_moves.get(&stream_id).cloned() else {
            return;
        };
        if !handles_still_valid(ctx.snapshot, &pending) {
            self.handle_missing_endpoint(pending, ctx.snapshot);
            return;
        }
        self.reconcile_observed_route(pending, ctx);
    }

    fn handle_missing_endpoint(&mut self, pending: PendingAudioMove, snapshot: &PipeWireSnapshot) {
        let stream_id = pending.stream.node_id;
        self.pending_moves.remove(&stream_id);
        let stream_alive = snapshot
            .stream_handle(stream_id)
            .is_some_and(|h| h == pending.stream);
        if stream_alive {
            let actual = route_label(snapshot, stream_id);
            self.feedback = Some(RoutingFeedback {
                stream_id: Some(stream_id),
                is_error: true,
                message: format!(
                    "{} disconnected; {} remains on {actual}",
                    pending.to_label, pending.app_label
                ),
                retry_move: None,
            });
        }
    }

    fn reconcile_observed_route(
        &mut self,
        pending: PendingAudioMove,
        ctx: &mut ReconcileContext<'_>,
    ) {
        let stream_id = pending.stream.node_id;
        let timed_out =
            ctx.now.saturating_duration_since(pending.dispatched_at) >= PENDING_MOVE_TIMEOUT;
        match ctx.snapshot.stream_route(stream_id) {
            ObservedRoute::Direct { device_id, .. } if device_id == pending.to_device.node_id => {
                self.confirm_pending_move(pending, ctx);
            }
            ObservedRoute::Unlinked if !timed_out => {
                if let Some(entry) = self.pending_moves.get_mut(&stream_id) {
                    entry.stage = PendingMoveStage::UnlinkedHistorical;
                }
            }
            ObservedRoute::Direct { device_id, .. }
                if pending.from_device.map(|d| d.node_id) != Some(device_id) =>
            {
                self.handle_competing_move(pending, device_id, ctx.snapshot);
            }
            _ if timed_out => self.timeout_pending_move(pending, ctx.snapshot),
            _ => {}
        }
    }

    fn handle_competing_move(
        &mut self,
        pending: PendingAudioMove,
        actual_device_id: u32,
        snapshot: &PipeWireSnapshot,
    ) {
        let stream_id = pending.stream.node_id;
        self.pending_moves.remove(&stream_id);
        let actual = device_label(snapshot, actual_device_id);
        self.feedback = Some(RoutingFeedback {
            stream_id: Some(stream_id),
            is_error: true,
            message: format!(
                "{} moved to {actual} instead of {}",
                pending.app_label, pending.to_label
            ),
            retry_move: Some(AudioMoveIntent {
                stream_id,
                direction: pending.direction,
                target_device_id: pending.to_device.node_id,
            }),
        });
    }

    fn confirm_pending_move(&mut self, pending: PendingAudioMove, ctx: &mut ReconcileContext<'_>) {
        self.pending_moves.remove(&pending.stream.node_id);
        self.confirm_pulse = Some(ConfirmPulse {
            device_id: pending.to_device.node_id,
            stream_id: pending.stream.node_id,
            direction: pending.direction,
            started_at: ctx.now,
        });
        if pending.was_undo {
            if let Some(restore) = pending.restore_saved_route {
                ctx.effects.remember_updates.push(restore);
            }
            self.undo_entry = None;
            self.feedback = Some(RoutingFeedback {
                stream_id: Some(pending.stream.node_id),
                is_error: false,
                message: format!("Restored {} to {}", pending.app_label, pending.to_label),
                retry_move: None,
            });
            return;
        }
        let previous_saved = saved_route_update_on_confirm(
            ctx.snapshot,
            pending.stream.node_id,
            pending.direction,
            pending.to_device.node_id,
        );
        if let Some((prev_restore, next_save)) = previous_saved {
            ctx.effects.remember_updates.push(next_save);
            self.record_undo(&pending, Some(prev_restore));
        } else {
            self.record_undo(&pending, None);
        }
        self.feedback = Some(RoutingFeedback {
            stream_id: Some(pending.stream.node_id),
            is_error: false,
            message: format!("Moved {} to {}", pending.app_label, pending.to_label),
            retry_move: None,
        });
    }

    fn record_undo(
        &mut self,
        pending: &PendingAudioMove,
        previous_saved_route: Option<RememberRouteUpdate>,
    ) {
        let Some(prev_dev) = pending.from_device else {
            self.undo_entry = None;
            return;
        };
        self.undo_entry = Some(AudioUndoEntry {
            stream: pending.stream,
            direction: pending.direction,
            app_label: pending.app_label.clone(),
            previous_device: prev_dev,
            previous_label: pending.from_label.clone(),
            new_device: pending.to_device,
            new_label: pending.to_label.clone(),
            previous_saved_route,
        });
    }

    fn timeout_pending_move(&mut self, pending: PendingAudioMove, snapshot: &PipeWireSnapshot) {
        self.pending_moves.remove(&pending.stream.node_id);
        let actual = route_label(snapshot, pending.stream.node_id);
        self.feedback = Some(RoutingFeedback {
            stream_id: Some(pending.stream.node_id),
            is_error: true,
            message: format!(
                "Could not confirm move to {}; currently {actual}",
                pending.to_label
            ),
            retry_move: Some(AudioMoveIntent {
                stream_id: pending.stream.node_id,
                direction: pending.direction,
                target_device_id: pending.to_device.node_id,
            }),
        });
    }

    fn reconcile_undo(&mut self, snapshot: &PipeWireSnapshot) {
        let valid = self
            .undo_entry
            .as_ref()
            .is_some_and(|undo| undo_entry_is_valid(undo, snapshot));
        if !valid {
            self.undo_entry = None;
        }
    }

    #[must_use]
    pub fn build_move_request(
        &mut self,
        snapshot: &PipeWireSnapshot,
        intent: AudioMoveIntent,
    ) -> Option<(AudioMoveRequest, PendingAudioMove)> {
        if self.has_pending_move(intent.stream_id) {
            return None;
        }
        let stream = snapshot.streams.iter().find(|s| s.id == intent.stream_id)?;
        if stream.direction != intent.direction {
            return None;
        }
        let stream_handle = snapshot.stream_handle(intent.stream_id)?;
        let target_handle = snapshot.device_handle(intent.target_device_id)?;
        let observed = snapshot.stream_route(intent.stream_id);
        if observed.direct_device_id() == Some(intent.target_device_id) || observed.is_read_only() {
            return None;
        }
        let expected_device = expected_device_handle(&observed, snapshot.routing.generation)?;
        let request_id = self.next_request_id();
        let req = AudioMoveRequest {
            request_id: request_id.clone(),
            direction: intent.direction,
            stream: stream_handle,
            expected_device,
            target_device: target_handle,
        };
        let app_label = stream
            .app_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(stream.description.as_str())
            .to_owned();
        let from_label = expected_device
            .map(|d| device_label(snapshot, d.node_id))
            .unwrap_or_else(|| "Unlinked".to_owned());
        let to_label = device_label(snapshot, intent.target_device_id);
        let pending = PendingAudioMove {
            request_id,
            stream: stream_handle,
            direction: intent.direction,
            app_label,
            from_device: expected_device,
            from_label,
            to_device: target_handle,
            to_label,
            dispatched_at: Instant::now(),
            stage: PendingMoveStage::Connecting,
            reply_received: false,
            was_undo: false,
            restore_saved_route: None,
        };
        Some((req, pending))
    }
}

fn handles_still_valid(snapshot: &PipeWireSnapshot, pending: &PendingAudioMove) -> bool {
    let stream_ok = snapshot
        .stream_handle(pending.stream.node_id)
        .is_some_and(|h| h == pending.stream);
    let target_ok = snapshot
        .device_handle(pending.to_device.node_id)
        .is_some_and(|h| h == pending.to_device);
    stream_ok && target_ok
}

fn undo_entry_is_valid(undo: &AudioUndoEntry, snapshot: &PipeWireSnapshot) -> bool {
    let stream_ok = snapshot
        .stream_handle(undo.stream.node_id)
        .is_some_and(|h| h == undo.stream);
    let on_new = snapshot
        .stream_route(undo.stream.node_id)
        .direct_device_id()
        == Some(undo.new_device.node_id);
    let prev_ok = snapshot
        .device_handle(undo.previous_device.node_id)
        .is_some_and(|h| h == undo.previous_device);
    stream_ok && on_new && prev_ok
}

fn expected_device_handle(
    observed: &ObservedRoute,
    generation: u64,
) -> Option<Option<AudioObjectHandle>> {
    match *observed {
        ObservedRoute::Direct {
            device_id,
            device_serial,
        } => Some(Some(AudioObjectHandle {
            generation,
            node_id: device_id,
            object_serial: device_serial,
        })),
        ObservedRoute::Unlinked => Some(None),
        ObservedRoute::Multiple { .. }
        | ObservedRoute::External { .. }
        | ObservedRoute::Unknown => None,
    }
}

const DEVICE_SOCKET_KEY_PREFIX: &str = "audio-device-socket-";

pub(crate) fn device_socket_element_key(device_id: u32) -> String {
    format!("{DEVICE_SOCKET_KEY_PREFIX}{device_id}")
}

pub(crate) fn parse_device_socket_key(key: &str) -> Option<u32> {
    key.strip_prefix(DEVICE_SOCKET_KEY_PREFIX)?.parse().ok()
}

pub(crate) fn app_socket_element_key(stream_id: u32, direction: AudioStreamDirection) -> String {
    let dir_tag = match direction {
        AudioStreamDirection::Record => "in",
        AudioStreamDirection::Playback => "out",
    };
    format!("audio-socket-{dir_tag}-{stream_id}")
}

#[must_use]
pub fn compatible_device_ids(
    snapshot: &PipeWireSnapshot,
    direction: AudioStreamDirection,
) -> Vec<u32> {
    match direction {
        AudioStreamDirection::Playback => snapshot.sinks.iter().map(|d| d.id).collect(),
        AudioStreamDirection::Record => snapshot.sources.iter().map(|d| d.id).collect(),
    }
}

#[must_use]
pub fn device_label(snapshot: &PipeWireSnapshot, device_id: u32) -> String {
    snapshot
        .sinks
        .iter()
        .chain(&snapshot.sources)
        .find(|d| d.id == device_id)
        .map(|d| {
            let desc = d.description.trim();
            if !desc.is_empty() {
                desc.to_owned()
            } else {
                d.name.clone()
            }
        })
        .unwrap_or_else(|| format!("Device {device_id}"))
}

#[must_use]
pub fn route_label(snapshot: &PipeWireSnapshot, stream_id: u32) -> String {
    match snapshot.stream_route(stream_id) {
        ObservedRoute::Direct { device_id, .. } => device_label(snapshot, device_id),
        ObservedRoute::Unlinked => "Unlinked".to_owned(),
        ObservedRoute::Multiple { device_ids } => format!("{} devices", device_ids.len()),
        ObservedRoute::External { target_name, .. } => target_name,
        ObservedRoute::Unknown => "Route unknown".to_owned(),
    }
}

fn saved_route_update_on_confirm(
    snapshot: &PipeWireSnapshot,
    stream_id: u32,
    direction: AudioStreamDirection,
    new_device_id: u32,
) -> Option<(RememberRouteUpdate, RememberRouteUpdate)> {
    let key: SavedAudioRouteKey = snapshot
        .routing
        .stream_meta
        .get(&stream_id)?
        .stable_route_key(direction)?;
    let existing = snapshot
        .routing
        .saved_routes
        .iter()
        .find(|r| r.key == key)?;
    let dev_meta = snapshot.routing.device_meta.get(&new_device_id)?;
    let next_target = SavedAudioDeviceTarget {
        device_key: dev_meta.device_key.clone(),
        port: dev_meta.port_key.clone(),
        last_known_label: device_label(snapshot, new_device_id),
    };
    let prev_restore = RememberRouteUpdate {
        key: key.clone(),
        target: Some(existing.target.clone()),
    };
    let next_save = RememberRouteUpdate {
        key,
        target: Some(next_target),
    };
    Some((prev_restore, next_save))
}
