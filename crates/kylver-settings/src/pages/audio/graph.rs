// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_kit::{IconName, KylverLook};
use kylver_services::pipewire::{VOLUME_MAX, clamp_volume, volume_to_percent};
use kylver_services::{AudioDevice, AudioStream, AudioStreamDirection};
use rune::{Color, Cursor, El, Tx, col, el, row, text};

use crate::controls::{
    LevelMeterSpec, PlainSliderSpec, Range, action_button, card_surface, composite_srgb_over,
    control_border, keyed_plain_slider, level_meter_bar_sized, panel_border, readable_body_ink,
    readable_status_ink, row_desc_font, row_title_font, section_heading, small_medium_font,
};
use crate::state::{AudioMoveIntent, AudioViewMode, SettingsState};

use super::cables::{CableScene, graph_background_and_cables};
use super::controls::{
    AUDIO_CONTROL_GAP, AUDIO_READOUT_WIDTH, MuteToggleSpec, app_monogram_badge, danger_ink,
    device_mute_icon, mic_meter_key, mute_toggle_button, warning_ink,
};
use super::devices::{device_icon, format_dbfs};
use super::model::{
    AppRoutingEntry, device_display_label, format_device_subtitle, mic_peak_source_id,
};

mod sockets;
use sockets::{AppSocketSpec, DeviceSocketSpec, app_socket_control, device_socket_control};

const GRAPH_LANE_GAP: f32 = 64.0;

#[derive(Clone, Copy)]
struct GraphCtx<'a> {
    state: &'a SettingsState,
    entries: &'a [AppRoutingEntry<'a>],
    selected: Option<&'a AppRoutingEntry<'a>>,
    active_peak_src: Option<u32>,
    now: Instant,
}

struct DeviceCardVisualState {
    connected_to_selected: bool,
    drag_valid: bool,
    drag_snapped: bool,
    pending_target: bool,
    pulsing: bool,
}

impl DeviceCardVisualState {
    const fn is_accent_border(&self) -> bool {
        self.drag_snapped || self.pulsing
    }

    const fn is_soft_accent(&self) -> bool {
        self.connected_to_selected || self.drag_valid || self.pending_target
    }

    const fn is_socket_highlighted(&self) -> bool {
        self.connected_to_selected || self.drag_snapped || self.pulsing
    }
}

pub(super) fn build_graph_view(
    state: &SettingsState,
    entries: &[AppRoutingEntry<'_>],
    selected: Option<&AppRoutingEntry<'_>>,
) -> El {
    let look = &state.look;
    let canvas_bg = look.transparency.opaque(look.kit.c.bg_base);
    let r = look.round(12.0);
    let ctx = GraphCtx {
        state,
        entries,
        selected,
        active_peak_src: mic_peak_source_id(&state.audio),
        now: Instant::now(),
    };

    let cables_layer = graph_background_and_cables(
        look,
        &CableScene {
            snapshot: &state.audio,
            entries,
            selected_entry_id: selected.map(|e| e.entry_id.as_str()),
            geometry: &state.audio_routing.geometry,
            drag: state.audio_routing.drag.as_ref(),
            pending: &state.audio_routing.pending_moves,
            canvas_bg,
        },
    );

    let columns = row()
        .w_full()
        .px(20.0)
        .py(18.0)
        .gap(GRAPH_LANE_GAP)
        .justify_between()
        .items_start()
        .child(device_column(ctx, &state.audio.sources, true))
        .child(apps_column(ctx, entries))
        .child(device_column(ctx, &state.audio.sinks, false));

    el().key("audio-routing-graph")
        .role("region")
        .label("Audio routing graph")
        .w_full()
        .radius(r)
        .clip_rounded(r)
        .fill(canvas_bg)
        .border(1.0, panel_border(look))
        .on_layout_tx(|s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            let (changed, reflow_changed) = s.audio_routing.geometry.record_canvas_rect(rect);
            if reflow_changed && let Some(socket_key) = s.audio_routing.cancel_drag() {
                tx.focus(socket_key, true);
            }
            if !changed {
                tx.live_only();
            }
        })
        .child(cables_layer)
        .child(columns)
}

fn device_column(ctx: GraphCtx<'_>, devices: &[AudioDevice], is_input: bool) -> El {
    let look = &ctx.state.look;
    let heading = if is_input {
        format!("AUDIO INPUTS  {}", devices.len())
    } else {
        format!("AUDIO OUTPUTS  {}", devices.len())
    };
    let mut column = col()
        .grow(1.0)
        .min_w(210.0)
        .max_w(336.0)
        .gap(14.0)
        .child(section_heading(look, &heading, true));

    if devices.is_empty() {
        let msg = if is_input {
            "No inputs detected"
        } else {
            "No outputs detected"
        };
        return column.child(
            row()
                .w_full()
                .px(16.0)
                .py(16.0)
                .radius(look.round(8.0))
                .fill(card_surface(look))
                .border(1.0, panel_border(look))
                .child(
                    text(msg)
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted),
                ),
        );
    }

    for dev in devices {
        column = column.child(graph_device_card(ctx, dev, is_input));
    }
    column
}

fn apps_column(ctx: GraphCtx<'_>, entries: &[AppRoutingEntry<'_>]) -> El {
    let look = &ctx.state.look;
    let mut column = col()
        .grow(1.0)
        .min_w(210.0)
        .max_w(312.0)
        .gap(12.0)
        .child(section_heading(
            look,
            &format!("APPLICATIONS  {}", entries.len()),
            true,
        ));

    if entries.is_empty() {
        return column.child(
            col()
                .key("audio-mixer-empty")
                .w_full()
                .py(56.0)
                .px(16.0)
                .items_center()
                .gap(8.0)
                .child(look.icon_el(IconName::Volume, 24.0, look.kit.c.text_muted))
                .child(
                    text("No active apps")
                        .font(row_title_font(look))
                        .color(look.kit.c.text_base),
                )
                .child(
                    text("Apps appear here when they play or record audio.")
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted)
                        .wrap(),
                ),
        );
    }

    for entry in entries {
        let is_selected = ctx.selected.is_some_and(|s| s.entry_id == entry.entry_id);
        column = column.child(graph_app_card(ctx, entry, is_selected));
    }
    column
}

fn evaluate_device_visual(
    ctx: GraphCtx<'_>,
    device_id: u32,
    is_input: bool,
) -> DeviceCardVisualState {
    let state = ctx.state;
    let dir = if is_input {
        AudioStreamDirection::Record
    } else {
        AudioStreamDirection::Playback
    };
    let selected_stream = ctx.selected.and_then(|e| {
        if is_input {
            e.record_stream
        } else {
            e.playback_stream
        }
    });
    let connected_to_selected = selected_stream
        .is_some_and(|s| state.audio.stream_route(s.id).direct_device_id() == Some(device_id));
    let drag_active = state
        .audio_routing
        .drag
        .as_ref()
        .filter(|d| d.dragging && d.direction == dir);
    let drag_valid = drag_active.is_some_and(|d| d.current_device_id != Some(device_id));
    let drag_snapped = drag_active.is_some_and(|d| d.snapped_device_id == Some(device_id));
    let pending_target = state
        .audio_routing
        .pending_moves
        .values()
        .any(|p| p.direction == dir && p.to_device.node_id == device_id);
    let animations_on = state.theme_snapshot.tokens.motion.animations_enabled;
    let pulsing = animations_on
        && state
            .audio_routing
            .active_pulse(ctx.now)
            .is_some_and(|p| p.device_id == device_id);
    DeviceCardVisualState {
        connected_to_selected,
        drag_valid,
        drag_snapped,
        pending_target,
        pulsing,
    }
}

fn device_border(look: &KylverLook, vis: &DeviceCardVisualState) -> (f32, Color) {
    if vis.is_accent_border() {
        (2.0, look.kit.c.bg_accent)
    } else if vis.is_soft_accent() {
        (1.0, look.kit.alpha(look.kit.c.bg_accent, 0.72))
    } else {
        (1.0, control_border(look))
    }
}

fn graph_device_card(ctx: GraphCtx<'_>, device: &AudioDevice, is_input: bool) -> El {
    let look = &ctx.state.look;
    let vis = evaluate_device_visual(ctx, device.id, is_input);
    let (border_w, border_color) = device_border(look, &vis);
    let mid_row = if is_input {
        device_card_input_meter(ctx, device)
    } else {
        device_card_output_meta(ctx.state, device)
    };
    let dev_id = device.id;
    let card_body = col()
        .key(format!("audio-graph-device-{dev_id}"))
        .w_full()
        .px(14.0)
        .py(14.0)
        .gap(10.0)
        .radius(look.round(9.0))
        .fill(card_surface(look))
        .border(border_w, border_color)
        .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            s.audio_routing.geometry.record_device_card(dev_id, rect);
            tx.live_only();
        })
        .child(device_card_header(look, device, is_input))
        .child(device_card_slider(ctx.state, device, is_input))
        .child(mid_row)
        .child(device_card_footer(ctx, device, is_input, &vis));

    let socket = device_socket_control(
        ctx.state,
        DeviceSocketSpec {
            device_id: dev_id,
            device_label: device_display_label(device),
            entries: ctx.entries,
            is_input,
            highlighted: vis.is_socket_highlighted(),
            pulsing: vis.pulsing,
        },
    );
    el().w_full().child(card_body).child(socket)
}

fn device_card_header(look: &KylverLook, device: &AudioDevice, is_input: bool) -> El {
    row()
        .w_full()
        .gap(10.0)
        .items_center()
        .child(look.icon_el(device_icon(device, is_input), 16.0, look.kit.c.text_muted))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(device_display_label(device))
                        .font(row_title_font(look))
                        .color(look.kit.c.text_base)
                        .truncate(),
                )
                .child(
                    text(format_device_subtitle(device, ""))
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted)
                        .truncate(),
                ),
        )
}

fn device_card_slider(state: &SettingsState, device: &AudioDevice, is_input: bool) -> El {
    let look = &state.look;
    let dev_id = device.id;
    let fallback_muted = device.muted;
    let icon = device_mute_icon(is_input, device.muted);
    let (mute_key, slider_key) = if is_input {
        (
            format!("audio-input-mute-{dev_id}"),
            format!("audio-input-volume-{dev_id}"),
        )
    } else {
        (
            format!("audio-output-mute-{dev_id}"),
            format!("audio-output-volume-{dev_id}"),
        )
    };
    let mute_label = if device.muted {
        format!("Unmute {}", device_display_label(device))
    } else {
        format!("Mute {}", device_display_label(device))
    };
    let mute_btn = mute_toggle_button(
        look,
        MuteToggleSpec {
            key: mute_key,
            label: mute_label,
            icon,
            muted: device.muted,
        },
        move |s, _| {
            let live_muted = s
                .audio
                .sinks
                .iter()
                .chain(&s.audio.sources)
                .find(|d| d.id == dev_id)
                .map_or(fallback_muted, |d| d.muted);
            s.audio_set_muted(dev_id, !live_muted);
        },
    );
    let slider = keyed_plain_slider(
        state,
        look,
        PlainSliderSpec {
            key: slider_key,
            label: format!("{} volume", device_display_label(device)),
            value: f64::from(volume_to_percent(device.volume)),
            range: Range::new(0.0, VOLUME_MAX * 100.0, 1.0).page(10.0),
            unit: "%",
            track_width: 184.0,
            readout_width: AUDIO_READOUT_WIDTH - 10.0,
            gap: AUDIO_CONTROL_GAP - 4.0,
            mark_value: Some(100.0),
            snap_to_mark: true,
            backdrop: None,
        },
        move |s, val, _| {
            s.audio_set_volume(dev_id, clamp_volume(val / 100.0));
        },
    );
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(mute_btn)
        .child(slider)
}

fn input_meter_visual(
    state: &SettingsState,
    device: &AudioDevice,
    owns_peak: bool,
) -> (bool, f32, String, Color) {
    let look = &state.look;
    if device.muted {
        return (false, 0.0, "Muted".to_owned(), warning_ink(look));
    }
    let mic_peak = &state.audio.mic_peak;
    let active = owns_peak && mic_peak.active;
    let normalized = if active && mic_peak.normalized.is_finite() {
        (mic_peak.normalized as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if active {
        let clipping = normalized >= 0.99 || mic_peak.dbfs >= -1.0;
        let color = if clipping {
            danger_ink(look)
        } else {
            look.kit.c.text_base
        };
        return (true, normalized, format_dbfs(mic_peak.dbfs), color);
    }
    (false, 0.0, "Idle".to_owned(), look.kit.c.text_muted)
}

fn device_card_input_meter(ctx: GraphCtx<'_>, device: &AudioDevice) -> El {
    let look = &ctx.state.look;
    let owns_peak = ctx.active_peak_src == Some(device.id);
    let (active, normalized, readout, readout_color) =
        input_meter_visual(ctx.state, device, owns_peak);
    let meter_key = mic_meter_key(ctx.active_peak_src, device);
    row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(level_meter_bar_sized(
            look,
            meter_key,
            LevelMeterSpec {
                normalized,
                active,
                width: 210.0,
            },
        ))
        .child(text(readout).font(row_desc_font(look)).color(readout_color))
}

fn device_card_output_meta(state: &SettingsState, device: &AudioDevice) -> El {
    let look = &state.look;
    let count = state
        .audio
        .connected_apps_for_device(device.id, AudioStreamDirection::Playback)
        .len();
    let count_label = if count == 1 {
        "1 app".to_owned()
    } else {
        format!("{count} apps")
    };
    let dev_id = device.id;
    let can_target = state.audio.routing.capabilities.targeted_test_sound;

    let mut out = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            text(count_label)
                .key(format!("audio-output-count-{dev_id}"))
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted),
        );
    if can_target || device.is_default {
        out = out.child(output_test_link(look, device, can_target));
    }
    out
}

fn output_test_link(look: &KylverLook, device: &AudioDevice, can_target: bool) -> El {
    let dev_id = device.id;
    let test_key = if device.is_default {
        "audio-test-sound-btn".to_owned()
    } else {
        format!("audio-test-sound-{dev_id}")
    };
    let accent = readable_status_ink(look, card_surface(look), look.kit.c.text_accent);
    row()
        .key(test_key)
        .role("button")
        .label(format!("Test sound on {}", device_display_label(device)))
        .px(6.0)
        .py(2.0)
        .radius(look.round(4.0))
        .hover(look.kit.c.hover)
        .focusable(true)
        .focus_ring(2.0, -2.0, look.kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            if can_target {
                s.audio_test_sound_device(dev_id);
            } else {
                s.audio_test_sound();
            }
        })
        .child(
            text("Test sound")
                .font(small_medium_font(look))
                .color(accent),
        )
}

fn device_card_footer(
    ctx: GraphCtx<'_>,
    device: &AudioDevice,
    is_input: bool,
    vis: &DeviceCardVisualState,
) -> El {
    let look = &ctx.state.look;
    let (left_label, left_color) = if device.is_default {
        ("Default", look.kit.c.text_muted)
    } else if device.muted && !is_input {
        ("Muted", warning_ink(look))
    } else {
        ("Available", look.kit.c.text_muted)
    };
    row()
        .w_full()
        .min_h(30.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(text(left_label).font(row_desc_font(look)).color(left_color))
        .child(device_card_action(ctx, device, is_input, vis))
}

fn device_card_action(
    ctx: GraphCtx<'_>,
    device: &AudioDevice,
    is_input: bool,
    vis: &DeviceCardVisualState,
) -> El {
    if let Some(status_el) = transient_device_action(&ctx.state.look, device.id, vis) {
        return status_el;
    }
    let Some(entry) = ctx.selected else {
        return action_button(
            &ctx.state.look,
            format!("audio-device-settings-{}", device.id),
            "Settings",
            None,
            false,
            false,
            |s, _| s.audio_select_view(AudioViewMode::Devices),
        );
    };
    use_for_app_action(ctx.state, device, is_input, entry)
}

fn transient_device_action(
    look: &KylverLook,
    device_id: u32,
    vis: &DeviceCardVisualState,
) -> Option<El> {
    let accent = readable_status_ink(look, card_surface(look), look.kit.c.text_accent);
    if vis.pending_target {
        return Some(action_button(
            look,
            format!("audio-connecting-{device_id}"),
            "Connecting\u{2026}",
            None,
            false,
            true,
            |_, _| {},
        ));
    }
    if vis.drag_snapped {
        return Some(
            text("Release to connect")
                .key(format!("audio-drop-release-{device_id}"))
                .font(small_medium_font(look))
                .color(accent),
        );
    }
    if vis.drag_valid {
        return Some(
            text("Drop here")
                .key(format!("audio-drop-hint-{device_id}"))
                .font(small_medium_font(look))
                .color(accent),
        );
    }
    if vis.connected_to_selected {
        return Some(
            row()
                .key(format!("audio-connected-{device_id}"))
                .gap(4.0)
                .items_center()
                .child(look.icon_el(IconName::Check, 13.0, accent))
                .child(
                    text("Connected")
                        .font(small_medium_font(look))
                        .color(accent),
                ),
        );
    }
    None
}

fn use_for_app_action(
    state: &SettingsState,
    device: &AudioDevice,
    is_input: bool,
    entry: &AppRoutingEntry<'_>,
) -> El {
    let look = &state.look;
    let (stream, direction, absent_msg) = if is_input {
        (
            entry.record_stream,
            AudioStreamDirection::Record,
            "Playback only",
        )
    } else {
        (
            entry.playback_stream,
            AudioStreamDirection::Playback,
            "Capture only",
        )
    };
    let Some(stream) = stream else {
        return text(absent_msg)
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted);
    };
    let stream_id = stream.id;
    let dev_id = device.id;
    let disabled = !state.audio.routing.capabilities.stream_routing
        || state.audio_routing.has_pending_move(stream_id)
        || state.audio.stream_route(stream_id).is_read_only();
    let btn_label = format!("Use for {}", entry.app_name);
    let a11y_label = format!(
        "Use {} for {} ({})",
        device_display_label(device),
        entry.app_name,
        entry.purpose
    );
    action_button(
        look,
        format!("audio-use-device-{dev_id}"),
        &btn_label,
        None,
        false,
        disabled,
        move |s, _| {
            s.audio_routing.keyboard_wire_origin = None;
            s.audio_move_stream(AudioMoveIntent {
                stream_id,
                direction,
                target_device_id: dev_id,
            });
        },
    )
    .label(a11y_label)
    .on_key(|s: &mut SettingsState, ev: &rune::KeyEvent, tx: &mut Tx| {
        !tx.key_repeat() && s.step_keyboard_wire_focus(&ev.key, tx)
    })
}

fn graph_app_card(ctx: GraphCtx<'_>, entry: &AppRoutingEntry<'_>, is_selected: bool) -> El {
    let state = ctx.state;
    let look = &state.look;
    let selected_dir = is_selected
        .then_some(state.audio_routing.selected_direction)
        .flatten();
    let (active_stream, dir_label) = entry.primary_stream(selected_dir);
    let subtitle = app_card_subtitle(entry, is_selected, dir_label);

    let entry_id_press = entry.entry_id.clone();
    let card_fill = app_card_fill(look, is_selected);
    let card = col()
        .key(format!("audio-graph-app-{}", entry.entry_id))
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .radius(look.round(9.0))
        .fill(card_fill)
        .border(
            if is_selected { 1.5 } else { 1.0 },
            app_card_border(look, is_selected),
        )
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut SettingsState| {
            s.audio_routing.selected_entry_id = Some(entry_id_press.clone());
            s.audio_routing.selected_direction = None;
            s.audio_routing.keyboard_wire_origin = None;
        })
        .child(app_card_header(look, entry, subtitle, card_fill))
        .child(app_card_level_row(
            state,
            active_stream,
            is_selected.then_some(card_fill),
        ));

    let mut wrapper = el().w_full().child(card);
    if let Some(rec) = entry.record_stream {
        wrapper = wrapper.child(app_socket_control(
            state,
            AppSocketSpec {
                entry,
                stream: rec,
                direction: AudioStreamDirection::Record,
                is_selected,
                now: ctx.now,
            },
        ));
    }
    if let Some(play) = entry.playback_stream {
        wrapper = wrapper.child(app_socket_control(
            state,
            AppSocketSpec {
                entry,
                stream: play,
                direction: AudioStreamDirection::Playback,
                is_selected,
                now: ctx.now,
            },
        ));
    }
    wrapper
}

fn app_card_subtitle(entry: &AppRoutingEntry<'_>, is_selected: bool, dir_label: &str) -> String {
    let dual = entry.record_stream.is_some() && entry.playback_stream.is_some();
    if dual && is_selected {
        format!("{} \u{00B7} {dir_label}", entry.purpose)
    } else {
        entry.purpose.clone()
    }
}

fn app_card_fill(look: &KylverLook, is_selected: bool) -> Color {
    if is_selected {
        look.kit.alpha(look.kit.c.bg_accent, 0.14)
    } else {
        card_surface(look)
    }
}

fn app_card_border(look: &KylverLook, is_selected: bool) -> Color {
    if is_selected {
        look.kit.c.bg_accent
    } else {
        control_border(look)
    }
}

fn app_card_header(
    look: &KylverLook,
    entry: &AppRoutingEntry<'_>,
    subtitle: String,
    card_fill: Color,
) -> El {
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let surface = composite_srgb_over(card_fill, base_bg);
    let subtitle_ink = readable_body_ink(look, surface, Color::TRANSPARENT, look.kit.c.text_muted);
    row()
        .w_full()
        .gap(10.0)
        .items_center()
        .child(app_monogram_badge(
            look,
            &entry.app_name,
            entry.app_icon(),
            card_fill,
        ))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(entry.app_name.clone())
                        .font(row_title_font(look))
                        .color(look.kit.c.text_base)
                        .truncate(),
                )
                .child(
                    text(subtitle)
                        .font(row_desc_font(look))
                        .color(subtitle_ink)
                        .truncate(),
                ),
        )
}

fn app_card_level_row(state: &SettingsState, stream: &AudioStream, backdrop: Option<Color>) -> El {
    let look = &state.look;
    let stream_id = stream.id;
    let fallback_muted = stream.muted;
    let icon = match (stream.direction, stream.muted) {
        (AudioStreamDirection::Record, true) => IconName::MicOff,
        (AudioStreamDirection::Record, false) => IconName::Mic,
        (AudioStreamDirection::Playback, true) => IconName::VolumeMute,
        (AudioStreamDirection::Playback, false) => IconName::Volume,
    };
    let mute_btn = mute_toggle_button(
        look,
        MuteToggleSpec {
            key: format!("audio-stream-{stream_id}-mute"),
            label: if stream.muted {
                format!("Unmute {}", stream.description)
            } else {
                format!("Mute {}", stream.description)
            },
            icon,
            muted: stream.muted,
        },
        move |s, _| {
            let live_muted = s
                .audio
                .streams
                .iter()
                .find(|st| st.id == stream_id)
                .map_or(fallback_muted, |st| st.muted);
            s.audio_set_stream_muted(stream_id, !live_muted);
        },
    );
    let slider = keyed_plain_slider(
        state,
        look,
        PlainSliderSpec {
            key: format!("audio-stream-{stream_id}-volume"),
            label: format!("{} volume", stream.description),
            value: f64::from(volume_to_percent(stream.volume)),
            range: Range::new(0.0, VOLUME_MAX * 100.0, 1.0).page(10.0),
            unit: "%",
            track_width: 172.0,
            readout_width: AUDIO_READOUT_WIDTH - 10.0,
            gap: AUDIO_CONTROL_GAP - 4.0,
            mark_value: Some(100.0),
            snap_to_mark: true,
            backdrop,
        },
        move |s, val, _| {
            s.audio_set_stream_volume(stream_id, clamp_volume(val / 100.0));
        },
    );
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(mute_btn)
        .child(slider)
}
