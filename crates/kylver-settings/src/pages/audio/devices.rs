// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::pipewire::{DBFS_SILENCE, VOLUME_MAX, clamp_volume, volume_to_percent};
use kylver_services::{AudioDevice, AudioStreamDirection};
use rune::{Color, El, col, el, row, text};

use crate::controls::{
    LevelMeterSpec, PlainSliderSpec, Range, action_button, card_surface, compact_font,
    control_border, group_card, keyed_plain_slider, level_meter_bar_sized, readable_status_ink,
    row_desc_font, row_title_font, section_heading, small_medium_font,
};
use crate::state::SettingsState;

use super::controls::{
    AUDIO_CONTROL_GAP, AUDIO_READOUT_WIDTH, MuteToggleSpec, danger_ink, device_mute_icon,
    meter_readout, mic_meter_key, mute_toggle_button, warning_ink,
};
use super::model::{
    device_display_label, disconnected_saved_devices, format_device_subtitle, mic_peak_source_id,
};

const VOLUME_PERCENT_MIN: f64 = 0.0;
const VOLUME_PERCENT_MAX: f64 = VOLUME_MAX * 100.0;
const MIC_CLIP_NORMALIZED: f32 = 0.99;
const MIC_CLIP_DBFS: f64 = -1.0;
const HEADPHONE_HINTS: &[&str] = &["headphone", "headset", "phones", "hd "];

#[derive(Clone, Copy)]
struct DeviceRowCtx<'a> {
    state: &'a SettingsState,
    is_input: bool,
    active_peak_src: Option<u32>,
}

pub(super) fn build_devices_view(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let active_peak_src = mic_peak_source_id(&state.audio);
    let mut out = Vec::new();

    let in_ctx = DeviceRowCtx {
        state,
        is_input: true,
        active_peak_src,
    };
    out.push(section_heading(look, "AUDIO INPUTS", true).key("audio-heading-input"));
    out.push(device_list_card(in_ctx).key("audio-card-input"));

    let out_ctx = DeviceRowCtx {
        is_input: false,
        ..in_ctx
    };
    out.push(section_heading(look, "AUDIO OUTPUTS", false).key("audio-heading-output"));
    out.push(device_list_card(out_ctx).key("audio-card-output"));

    let disconnected = disconnected_saved_devices(&state.audio);
    if !disconnected.is_empty() {
        out.push(section_heading(
            look,
            "SAVED ROUTES FOR DISCONNECTED DEVICES",
            false,
        ));
        out.push(disconnected_routes_card(look, &disconnected));
    }

    out
}

fn device_list_card(ctx: DeviceRowCtx<'_>) -> El {
    let look = &ctx.state.look;
    let devices = if ctx.is_input {
        &ctx.state.audio.sources
    } else {
        &ctx.state.audio.sinks
    };
    if devices.is_empty() {
        let msg = if ctx.is_input {
            "No audio input devices detected by PipeWire."
        } else {
            "No audio output devices detected by PipeWire."
        };
        return group_card(
            look,
            vec![Some(
                row().w_full().px(18.0).py(16.0).child(
                    text(msg)
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted),
                ),
            )],
        )
        .unwrap_or_else(el);
    }

    let rows: Vec<Option<El>> = devices
        .iter()
        .map(|dev| Some(device_card_row(ctx, dev)))
        .collect();
    group_card(look, rows).unwrap_or_else(el)
}

fn device_card_row(ctx: DeviceRowCtx<'_>, device: &AudioDevice) -> El {
    col()
        .key(format!("audio-device-row-{}", device.id))
        .w_full()
        .px(18.0)
        .py(14.0)
        .gap(10.0)
        .child(device_top_line(ctx, device))
        .child(device_meta_line(ctx.state, device, ctx.is_input))
}

fn device_top_line(ctx: DeviceRowCtx<'_>, device: &AudioDevice) -> El {
    let look = &ctx.state.look;
    let identity = row()
        .min_w(160.0)
        .grow(1.0)
        .gap(10.0)
        .items_center()
        .child(look.icon_el(
            device_icon(device, ctx.is_input),
            16.0,
            look.kit.c.text_muted,
        ))
        .child(
            col()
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
        );

    let level_ctrl = device_level_control(ctx, device);
    let middle_ctrl = if ctx.is_input {
        input_meter_or_muted(ctx, device)
    } else {
        output_test_control(ctx.state, device)
    };
    let default_ctrl = default_toggle_control(look, device, ctx.is_input);

    row()
        .w_full()
        .gap(14.0)
        .items_center()
        .flex_wrap()
        .child(identity)
        .child(level_ctrl)
        .child(middle_ctrl)
        .child(default_ctrl)
}

fn device_level_control(ctx: DeviceRowCtx<'_>, device: &AudioDevice) -> El {
    let look = &ctx.state.look;
    let dev_id = device.id;
    let fallback_muted = device.muted;
    let mute_icon = device_mute_icon(ctx.is_input, device.muted);
    let mute_key = if ctx.is_input {
        format!("audio-input-mute-{dev_id}")
    } else {
        format!("audio-output-mute-{dev_id}")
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
            icon: mute_icon,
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

    let slider_key = if ctx.is_input {
        format!("audio-input-volume-{dev_id}")
    } else {
        format!("audio-output-volume-{dev_id}")
    };
    let slider = keyed_plain_slider(
        ctx.state,
        look,
        PlainSliderSpec {
            key: slider_key,
            label: format!("{} volume", device_display_label(device)),
            value: f64::from(volume_to_percent(device.volume)),
            range: Range::new(VOLUME_PERCENT_MIN, VOLUME_PERCENT_MAX, 1.0).page(10.0),
            unit: "%",
            track_width: 140.0,
            readout_width: AUDIO_READOUT_WIDTH,
            gap: AUDIO_CONTROL_GAP,
            mark_value: Some(100.0),
            snap_to_mark: true,
            backdrop: None,
        },
        move |s, val, _| {
            s.audio_set_volume(dev_id, clamp_volume(val / 100.0));
        },
    );

    row()
        .w(240.0)
        .gap(8.0)
        .items_center()
        .child(mute_btn)
        .child(slider)
}

fn input_meter_or_muted(ctx: DeviceRowCtx<'_>, device: &AudioDevice) -> El {
    let look = &ctx.state.look;
    let owns_peak = ctx.active_peak_src == Some(device.id);
    if device.muted && !owns_peak {
        let warn = warning_ink(look);
        return row()
            .w(232.0)
            .justify_end()
            .gap(6.0)
            .items_center()
            .child(look.icon_el(IconName::MicOff, 13.0, warn))
            .child(
                text(format!(
                    "Muted \u{00B7} {}% saved",
                    volume_to_percent(device.volume)
                ))
                .font(small_medium_font(look))
                .color(warn),
            );
    }
    let (active, normalized, readout, readout_color) = resolve_input_meter(ctx.state, owns_peak);
    let meter_key = mic_meter_key(ctx.active_peak_src, device);
    let readout_key = if meter_key == "audio-mic-meter" {
        "audio-mic-meter-readout".to_owned()
    } else {
        format!("audio-mic-meter-readout-{}", device.id)
    };
    row()
        .w(232.0)
        .justify_end()
        .gap(8.0)
        .items_center()
        .child(level_meter_bar_sized(
            look,
            meter_key,
            LevelMeterSpec {
                normalized,
                active,
                width: 156.0,
            },
        ))
        .child(meter_readout(look, readout_key, readout, readout_color))
}

fn resolve_input_meter(state: &SettingsState, owns_peak: bool) -> (bool, f32, String, Color) {
    let look = &state.look;
    let mic_peak = &state.audio.mic_peak;
    let active = owns_peak && mic_peak.active;
    let normalized = if active && mic_peak.normalized.is_finite() {
        (mic_peak.normalized as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if !active {
        return (false, 0.0, "Idle".to_owned(), look.kit.c.text_muted);
    }
    let clipping = normalized >= MIC_CLIP_NORMALIZED || mic_peak.dbfs >= MIC_CLIP_DBFS;
    let color = if clipping {
        danger_ink(look)
    } else {
        look.kit.c.text_base
    };
    (true, normalized, format_dbfs(mic_peak.dbfs), color)
}

fn output_test_control(state: &SettingsState, device: &AudioDevice) -> El {
    let look = &state.look;
    let dev_id = device.id;
    let can_target = state.audio.routing.capabilities.targeted_test_sound;
    let key = if device.is_default {
        "audio-test-sound-btn".to_owned()
    } else {
        format!("audio-test-sound-{dev_id}")
    };
    let disabled = !can_target && !device.is_default;
    let btn = action_button(
        look,
        key,
        "Test sound",
        Some(IconName::Play),
        false,
        disabled,
        move |s, _| {
            if can_target {
                s.audio_test_sound_device(dev_id);
            } else {
                s.audio_test_sound();
            }
        },
    );
    row().w(232.0).justify_end().items_center().child(btn)
}

fn default_toggle_control(look: &KylverLook, device: &AudioDevice, is_input: bool) -> El {
    if device.is_default {
        let label = if is_input {
            "Default input"
        } else {
            "Default output"
        };
        let accent = readable_status_ink(look, card_surface(look), look.kit.c.text_accent);
        return row()
            .w(128.0)
            .justify_end()
            .gap(6.0)
            .items_center()
            .child(look.icon_el(IconName::Check, 14.0, accent))
            .child(text(label).font(small_medium_font(look)).color(accent));
    }
    let dev_id = device.id;
    let key = if is_input {
        format!("audio-set-default-source-{dev_id}")
    } else {
        format!("audio-set-default-sink-{dev_id}")
    };
    let btn = action_button(
        look,
        key,
        "Set as default",
        None,
        false,
        false,
        move |s, _| {
            if is_input {
                s.audio_set_default_source(dev_id);
            } else {
                s.audio_set_default_sink(dev_id);
            }
        },
    );
    row().w(128.0).justify_end().items_center().child(btn)
}

fn device_meta_line(state: &SettingsState, device: &AudioDevice, is_input: bool) -> El {
    let look = &state.look;
    let dir = if is_input {
        AudioStreamDirection::Record
    } else {
        AudioStreamDirection::Playback
    };
    let connected = state.audio.connected_apps_for_device(device.id, dir);
    let users_text = if connected.is_empty() {
        "No active streams".to_owned()
    } else {
        connected.join(", ")
    };

    let mut fields = row().gap(16.0).items_center().flex_wrap();
    if let Some(profile) = device
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        fields = fields.child(readonly_meta_chip(look, "Profile", profile, Some(220.0)));
    }
    if let Some(port) = device
        .active_port
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        fields = fields.child(readonly_meta_chip(look, "Port", port, None));
    }

    row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(12.0)
        .flex_wrap()
        .child(fields)
        .child(
            text(users_text)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted),
        )
}

fn readonly_meta_chip(look: &KylverLook, label: &str, value: &str, min_width: Option<f32>) -> El {
    let chip = row()
        .gap(6.0)
        .items_center()
        .child(
            text(label)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted),
        )
        .child(
            row()
                .px(10.0)
                .py(4.0)
                .radius(look.round(6.0))
                .fill(look.fill.muted)
                .border(1.0, control_border(look))
                .child(
                    text(value.to_owned())
                        .font(compact_font(look))
                        .color(look.kit.c.text_base),
                ),
        );
    match min_width {
        Some(w) => chip.min_w(w),
        None => chip,
    }
}

fn disconnected_routes_card(look: &KylverLook, items: &[(String, String, usize)]) -> El {
    let rows: Vec<Option<El>> = items
        .iter()
        .map(|(device_key, label, count)| {
            let key_owned = device_key.clone();
            let subtitle = if *count == 1 {
                "1 saved app route".to_owned()
            } else {
                format!("{count} saved app routes")
            };
            let btn = action_button(
                look,
                format!("audio-forget-device-{device_key}"),
                "Forget",
                None,
                false,
                false,
                move |s, _| s.audio_forget_device_routes(&key_owned),
            );
            Some(
                row()
                    .w_full()
                    .px(18.0)
                    .py(12.0)
                    .items_center()
                    .justify_between()
                    .gap(12.0)
                    .child(
                        col()
                            .gap(2.0)
                            .child(
                                text(label.clone())
                                    .font(row_title_font(look))
                                    .color(look.kit.c.text_base),
                            )
                            .child(
                                text(subtitle)
                                    .font(row_desc_font(look))
                                    .color(look.kit.c.text_muted),
                            ),
                    )
                    .child(btn),
            )
        })
        .collect();
    group_card(look, rows).unwrap_or_else(el)
}

pub(super) fn device_icon(device: &AudioDevice, is_input: bool) -> IconName {
    if is_input {
        return IconName::Mic;
    }
    let hay = format!(
        "{} {}",
        device.description.to_ascii_lowercase(),
        device
            .active_port
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase()
    );
    if HEADPHONE_HINTS.iter().any(|hint| hay.contains(hint)) {
        IconName::Headphones
    } else {
        IconName::Volume
    }
}

pub(super) fn format_dbfs(dbfs: f64) -> String {
    let clamped = if dbfs.is_finite() {
        dbfs.clamp(DBFS_SILENCE, 0.0)
    } else {
        DBFS_SILENCE
    };
    format!("{} dB", clamped.round() as i32)
}
