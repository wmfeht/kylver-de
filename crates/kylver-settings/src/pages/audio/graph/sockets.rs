// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_kit::KylverLook;
use kylver_services::{AudioStream, AudioStreamDirection};
use rune::{Cursor, Drag, El, Key, KeyEvent, Phase, Tx, el, row};

use crate::state::audio_routing::{
    app_socket_element_key, device_socket_element_key, parse_device_socket_key,
};
use crate::state::{ActiveAudioWireDrag, AudioMoveIntent, KeyboardWireOrigin, SettingsState};

use super::super::model::{AppRoutingEntry, build_ordered_app_entries};
use super::super::resolve_selected_entry;

const SOCKET_HIT_SIZE: f32 = 24.0;
const SOCKET_RING_SIZE: f32 = 10.0;
// Preserves the previous resting vertical center (44 + 10/2) with the 24px hit box.
const DEVICE_SOCKET_CENTER_Y: f32 = 49.0;

pub(super) struct DeviceSocketSpec<'a> {
    pub device_id: u32,
    pub device_label: String,
    pub entries: &'a [AppRoutingEntry<'a>],
    pub is_input: bool,
    pub highlighted: bool,
    pub pulsing: bool,
}

pub(super) struct AppSocketSpec<'a> {
    pub entry: &'a AppRoutingEntry<'a>,
    pub stream: &'a AudioStream,
    pub direction: AudioStreamDirection,
    pub is_selected: bool,
    pub now: Instant,
}

pub(super) fn device_socket_control(state: &SettingsState, spec: DeviceSocketSpec<'_>) -> El {
    let look = &state.look;
    let device_id = spec.device_id;
    let direction = direction_for_device(spec.is_input);
    let socket_key = device_socket_element_key(device_id);
    let target = resolve_device_socket_target(state, spec.entries, device_id, direction);
    let dragging = is_socket_dragging_from(state, &socket_key);
    let ring_size = if spec.pulsing {
        SOCKET_RING_SIZE + 4.0
    } else if dragging {
        SOCKET_RING_SIZE + 3.0
    } else {
        SOCKET_RING_SIZE
    };
    let dot = socket_dot(look, ring_size, spec.highlighted || dragging);
    let half = -(SOCKET_HIT_SIZE * 0.5);
    let (left, right) = if spec.is_input {
        (None, Some(half))
    } else {
        (Some(half), None)
    };
    let base = row()
        .key(socket_key)
        .pin(
            left,
            Some(DEVICE_SOCKET_CENTER_Y - SOCKET_HIT_SIZE * 0.5),
            right,
            None,
        )
        .size(SOCKET_HIT_SIZE, SOCKET_HIT_SIZE)
        .items_center()
        .justify_center()
        .radius(999.0)
        .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            let center = [rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5];
            if !s
                .audio_routing
                .geometry
                .record_device_socket(device_id, center)
            {
                tx.live_only();
            }
        })
        .child(dot);

    let a11y_label = if let Some((entry, _stream)) = target {
        let connected_count =
            count_connected_device_entries(state, spec.entries, device_id, direction);
        device_socket_a11y_label(
            &spec.device_label,
            direction,
            &entry.app_name,
            connected_count,
        )
    } else if dragging && let Some(drag) = state.audio_routing.drag.as_ref() {
        device_socket_a11y_label(&spec.device_label, direction, &drag.app_label, 1)
    } else {
        return base.a11y_hidden();
    };
    base.role("button")
        .label(a11y_label)
        .focusable(true)
        .focus_ring(2.0, -2.0, look.kit.c.border_focus)
        .cursor(Cursor::Grab)
        .on_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            handle_device_socket_key(s, ev, tx, device_id, direction)
        })
        .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
            drive_socket_drag(s, d, tx, |state| {
                resolve_device_drag_meta(state, device_id, direction)
            });
        })
}

pub(super) fn app_socket_control(state: &SettingsState, spec: AppSocketSpec<'_>) -> El {
    let look = &state.look;
    let stream_id = spec.stream.id;
    let direction = spec.direction;
    let socket_key = socket_element_key(stream_id, direction);
    let a11y_label = socket_a11y_label(state, &spec.entry.app_name, stream_id, direction);
    let (highlighted, enlarged) = socket_visual_flags(state, &spec);
    let ring_size = if enlarged {
        SOCKET_RING_SIZE + 3.0
    } else {
        SOCKET_RING_SIZE
    };
    let dot = socket_dot(look, ring_size, highlighted);

    let half = -(SOCKET_HIT_SIZE * 0.5);
    let (left, right) = match direction {
        AudioStreamDirection::Record => (Some(half), None),
        AudioStreamDirection::Playback => (None, Some(half)),
    };
    let drag_ctx = SocketDragMeta {
        stream_id,
        direction,
        entry_id: spec.entry.entry_id.clone(),
        app_label: spec.entry.app_name.clone(),
        socket_key: socket_key.clone(),
    };
    let key_ctx = (spec.entry.entry_id.clone(), socket_key.clone());

    row()
        .key(socket_key)
        .role("button")
        .label(a11y_label)
        .pin(left, Some(28.0), right, None)
        .size(SOCKET_HIT_SIZE, SOCKET_HIT_SIZE)
        .items_center()
        .justify_center()
        .radius(999.0)
        .focusable(true)
        .focus_ring(2.0, -2.0, look.kit.c.border_focus)
        .cursor(Cursor::Grab)
        .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            let center = [rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5];
            if !s
                .audio_routing
                .geometry
                .record_app_socket(stream_id, direction, center)
            {
                tx.live_only();
            }
        })
        .on_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            handle_socket_key(s, ev, tx, (&key_ctx.0, &key_ctx.1, stream_id, direction))
        })
        .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
            drive_socket_drag(s, d, tx, |_| Some(drag_ctx.clone()));
        })
        .child(dot)
}

fn socket_dot(look: &KylverLook, ring_size: f32, highlighted: bool) -> El {
    let (fill, stroke, bw) = socket_colors(look, highlighted);
    el().size(ring_size, ring_size)
        .radius(999.0)
        .fill(fill)
        .border(bw, stroke)
        .a11y_hidden()
}

fn socket_colors(look: &KylverLook, highlighted: bool) -> (rune::Color, rune::Color, f32) {
    let core = look.transparency.opaque(look.kit.c.bg_base);
    if highlighted {
        (core, look.kit.c.bg_accent, 3.0)
    } else {
        (
            core,
            crate::controls::readable_accent_ink(
                look,
                core,
                rune::Color::TRANSPARENT,
                look.kit.c.text_muted,
            ),
            2.0,
        )
    }
}

fn direction_for_device(is_input: bool) -> AudioStreamDirection {
    if is_input {
        AudioStreamDirection::Record
    } else {
        AudioStreamDirection::Playback
    }
}

fn socket_element_key(stream_id: u32, direction: AudioStreamDirection) -> String {
    app_socket_element_key(stream_id, direction)
}

fn socket_a11y_label(
    state: &SettingsState,
    app_name: &str,
    stream_id: u32,
    direction: AudioStreamDirection,
) -> String {
    let current = crate::state::audio_routing::route_label(&state.audio, stream_id);
    match direction {
        AudioStreamDirection::Record => format!("{app_name} input socket, connected to {current}"),
        AudioStreamDirection::Playback => {
            format!("{app_name} output socket, connected to {current}")
        }
    }
}

fn device_socket_a11y_label(
    device_label: &str,
    direction: AudioStreamDirection,
    target_app_name: &str,
    connected_count: usize,
) -> String {
    let kind = match direction {
        AudioStreamDirection::Record => "input socket",
        AudioStreamDirection::Playback => "output socket",
    };
    if connected_count > 1 {
        format!("{device_label} {kind}, {connected_count} connected, {target_app_name}")
    } else {
        format!("{device_label} {kind}, connected to {target_app_name}")
    }
}

fn is_socket_dragging_from(state: &SettingsState, socket_key: &str) -> bool {
    state
        .audio_routing
        .drag
        .as_ref()
        .is_some_and(|d| d.source_socket_key == socket_key)
}

fn socket_visual_flags(state: &SettingsState, spec: &AppSocketSpec<'_>) -> (bool, bool) {
    let reduced_motion = !state.theme_snapshot.tokens.motion.animations_enabled;
    let pulsing = !reduced_motion
        && state
            .audio_routing
            .active_pulse(spec.now)
            .is_some_and(|p| p.stream_id == spec.stream.id && p.direction == spec.direction);
    let dragging = state
        .audio_routing
        .drag
        .as_ref()
        .is_some_and(|d| d.stream.node_id == spec.stream.id && d.direction == spec.direction);
    (spec.is_selected || dragging || pulsing, pulsing || dragging)
}

fn connected_entry_stream<'a>(
    state: &SettingsState,
    entry: &'a AppRoutingEntry<'a>,
    device_id: u32,
    direction: AudioStreamDirection,
) -> Option<(&'a AppRoutingEntry<'a>, &'a AudioStream)> {
    let stream = match direction {
        AudioStreamDirection::Record => entry.record_stream?,
        AudioStreamDirection::Playback => entry.playback_stream?,
    };
    (state.audio.stream_route(stream.id).direct_device_id() == Some(device_id))
        .then_some((entry, stream))
}

pub(super) fn resolve_device_socket_target<'a>(
    state: &SettingsState,
    entries: &'a [AppRoutingEntry<'a>],
    device_id: u32,
    direction: AudioStreamDirection,
) -> Option<(&'a AppRoutingEntry<'a>, &'a AudioStream)> {
    resolve_selected_entry(state, entries)
        .and_then(|entry| connected_entry_stream(state, entry, device_id, direction))
        .or_else(|| {
            entries
                .iter()
                .find_map(|entry| connected_entry_stream(state, entry, device_id, direction))
        })
}

fn count_connected_device_entries(
    state: &SettingsState,
    entries: &[AppRoutingEntry<'_>],
    device_id: u32,
    direction: AudioStreamDirection,
) -> usize {
    entries
        .iter()
        .filter(|entry| connected_entry_stream(state, entry, device_id, direction).is_some())
        .count()
}

fn resolve_device_drag_meta(
    s: &SettingsState,
    device_id: u32,
    direction: AudioStreamDirection,
) -> Option<SocketDragMeta> {
    let entries = build_ordered_app_entries(&s.audio, &s.audio_routing.order);
    let (entry, stream) = resolve_device_socket_target(s, &entries, device_id, direction)?;
    Some(SocketDragMeta {
        stream_id: stream.id,
        direction,
        entry_id: entry.entry_id.clone(),
        app_label: entry.app_name.clone(),
        socket_key: device_socket_element_key(device_id),
    })
}

fn is_socket_activate_key(key: &Key) -> bool {
    *key == Key::Enter || *key == Key::Text(" ".to_owned())
}

fn activate_socket_keyboard_wire(
    s: &mut SettingsState,
    tx: &mut Tx,
    entry_id: &str,
    socket_key: &str,
    stream_id: u32,
    direction: AudioStreamDirection,
) -> bool {
    s.audio_routing.selected_entry_id = Some(entry_id.to_owned());
    s.audio_routing.selected_direction = Some(direction);
    if !can_start_wire_drag(s, stream_id) {
        return false;
    }
    let current_id = s.audio.stream_route(stream_id).direct_device_id();
    let devices = match direction {
        AudioStreamDirection::Playback => &s.audio.sinks,
        AudioStreamDirection::Record => &s.audio.sources,
    };
    let Some(first_alt) = devices.iter().find(|d| Some(d.id) != current_id) else {
        return false;
    };
    s.audio_routing.keyboard_wire_origin = Some(KeyboardWireOrigin {
        socket_key: socket_key.to_owned(),
        stream_id,
        direction,
        focused_index: 0,
    });
    tx.focus_when_shown(format!("audio-use-device-{}", first_alt.id), true);
    true
}

fn handle_socket_key(
    s: &mut SettingsState,
    ev: &KeyEvent,
    tx: &mut Tx,
    ctx: (&str, &str, u32, AudioStreamDirection),
) -> bool {
    let (entry_id, socket_key, stream_id, direction) = ctx;
    if !is_socket_activate_key(&ev.key) {
        return false;
    }
    activate_socket_keyboard_wire(s, tx, entry_id, socket_key, stream_id, direction)
}

fn handle_device_socket_key(
    s: &mut SettingsState,
    ev: &KeyEvent,
    tx: &mut Tx,
    device_id: u32,
    direction: AudioStreamDirection,
) -> bool {
    if !is_socket_activate_key(&ev.key) {
        return false;
    }
    let Some(meta) = resolve_device_drag_meta(s, device_id, direction) else {
        return false;
    };
    activate_socket_keyboard_wire(
        s,
        tx,
        &meta.entry_id,
        &meta.socket_key,
        meta.stream_id,
        direction,
    )
}

#[derive(Clone)]
struct SocketDragMeta {
    stream_id: u32,
    direction: AudioStreamDirection,
    entry_id: String,
    app_label: String,
    socket_key: String,
}

fn can_start_wire_drag(s: &SettingsState, stream_id: u32) -> bool {
    s.audio.routing.capabilities.stream_routing
        && !s.audio_routing.has_pending_move(stream_id)
        && !s.audio.stream_route(stream_id).is_read_only()
}

fn drive_socket_drag(
    s: &mut SettingsState,
    d: &Drag,
    tx: &mut Tx,
    resolve_meta: impl FnOnce(&SettingsState) -> Option<SocketDragMeta>,
) {
    let pointer = d.window_point();
    match d.phase {
        Phase::Down => {
            if let Some(meta) = resolve_meta(s) {
                begin_socket_drag(s, pointer, &meta);
            }
        }
        Phase::Move => {
            if !s.audio_routing.update_drag_pointer(pointer, &s.audio) {
                tx.live_only();
            }
        }
        Phase::Up => finish_socket_drag(s, d, pointer, tx),
    }
}

fn begin_socket_drag(s: &mut SettingsState, pointer: [f32; 2], meta: &SocketDragMeta) {
    s.audio_routing.selected_entry_id = Some(meta.entry_id.clone());
    s.audio_routing.selected_direction = Some(meta.direction);
    s.audio_routing.keyboard_wire_origin = None;
    if !can_start_wire_drag(s, meta.stream_id) {
        return;
    }
    let Some(handle) = s.audio.stream_handle(meta.stream_id) else {
        return;
    };
    s.audio_routing.drag = Some(ActiveAudioWireDrag {
        stream: handle,
        direction: meta.direction,
        entry_id: meta.entry_id.clone(),
        app_label: meta.app_label.clone(),
        source_socket_key: meta.socket_key.clone(),
        current_device_id: s.audio.stream_route(meta.stream_id).direct_device_id(),
        start_window: pointer,
        pointer_window: pointer,
        dragging: false,
        snapped_device_id: None,
    });
}

fn finish_socket_drag(s: &mut SettingsState, d: &Drag, pointer: [f32; 2], tx: &mut Tx) {
    let Some(drag) = s.audio_routing.drag.take() else {
        return;
    };
    if d.cancelled() || !drag.dragging {
        if d.cancelled() {
            let focus_key = if let Some(device_id) =
                parse_device_socket_key(&drag.source_socket_key)
                && resolve_device_drag_meta(s, device_id, drag.direction).is_none()
            {
                socket_element_key(drag.stream.node_id, drag.direction)
            } else {
                drag.source_socket_key
            };
            tx.focus(focus_key, true);
        }
        return;
    }
    let compatible = crate::state::audio_routing::compatible_device_ids(&s.audio, drag.direction);
    if let Some(target_device_id) =
        s.audio_routing
            .geometry
            .resolve_snap_target(pointer, &compatible, drag.current_device_id)
    {
        s.audio_move_stream(AudioMoveIntent {
            stream_id: drag.stream.node_id,
            direction: drag.direction,
            target_device_id,
        });
    }
}

#[cfg(test)]
mod tests;
