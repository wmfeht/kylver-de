// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_kit::KylverLook;
use kylver_services::{AudioStream, AudioStreamDirection};
use rune::{Cursor, Drag, El, Key, KeyEvent, Phase, Tx, el, row};

use crate::state::{ActiveAudioWireDrag, AudioMoveIntent, KeyboardWireOrigin, SettingsState};

use super::super::model::AppRoutingEntry;

const SOCKET_HIT_SIZE: f32 = 24.0;
const SOCKET_RING_SIZE: f32 = 10.0;

pub(super) struct DeviceSocketSpec {
    pub device_id: u32,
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

pub(super) fn device_socket_marker(look: &KylverLook, spec: DeviceSocketSpec) -> El {
    let ring_size = if spec.pulsing {
        SOCKET_RING_SIZE + 4.0
    } else {
        SOCKET_RING_SIZE
    };
    let (fill, stroke, bw) = socket_colors(look, spec.highlighted);
    let device_id = spec.device_id;
    let half = -(ring_size * 0.5);
    let (left, right) = if spec.is_input {
        (None, Some(half))
    } else {
        (Some(half), None)
    };
    el().key(format!("audio-device-socket-{device_id}"))
        .pin(left, Some(44.0), right, None)
        .size(ring_size, ring_size)
        .radius(999.0)
        .fill(fill)
        .border(bw, stroke)
        .a11y_hidden()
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
    let (fill, stroke, bw) = socket_colors(look, highlighted);
    let dot = el()
        .size(ring_size, ring_size)
        .radius(999.0)
        .fill(fill)
        .border(bw, stroke)
        .a11y_hidden();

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
            handle_socket_drag(s, d, tx, &drag_ctx);
        })
        .child(dot)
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

fn socket_element_key(stream_id: u32, direction: AudioStreamDirection) -> String {
    let dir_tag = match direction {
        AudioStreamDirection::Record => "in",
        AudioStreamDirection::Playback => "out",
    };
    format!("audio-socket-{dir_tag}-{stream_id}")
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

fn handle_socket_key(
    s: &mut SettingsState,
    ev: &KeyEvent,
    tx: &mut Tx,
    ctx: (&str, &str, u32, AudioStreamDirection),
) -> bool {
    let (entry_id, socket_key, stream_id, direction) = ctx;
    if ev.key != Key::Enter && ev.key != Key::Text(" ".to_owned()) {
        return false;
    }
    s.audio_routing.selected_entry_id = Some(entry_id.to_owned());
    s.audio_routing.selected_direction = Some(direction);
    s.audio_routing.keyboard_wire_origin = Some(KeyboardWireOrigin {
        socket_key: socket_key.to_owned(),
        stream_id,
        direction,
        focused_index: 0,
    });
    let current_id = s.audio.stream_route(stream_id).direct_device_id();
    let devices = match direction {
        AudioStreamDirection::Playback => &s.audio.sinks,
        AudioStreamDirection::Record => &s.audio.sources,
    };
    if let Some(first_alt) = devices.iter().find(|d| Some(d.id) != current_id) {
        tx.focus_when_shown(format!("audio-use-device-{}", first_alt.id), true);
    }
    true
}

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

fn handle_socket_drag(s: &mut SettingsState, d: &Drag, tx: &mut Tx, meta: &SocketDragMeta) {
    let pointer = d.window_point();
    match d.phase {
        Phase::Down => begin_socket_drag(s, pointer, meta),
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
            tx.focus(drag.source_socket_key, true);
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
