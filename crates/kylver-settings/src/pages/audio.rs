//! Audio Mixer page — output & input devices, live microphone level meter, per-application
//! PipeWire mixer, and system/notification sounds.

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_services::pipewire::{DBFS_SILENCE, VOLUME_MAX, clamp_volume, volume_to_percent};
use kylver_services::{
    AudioDevice, AudioStream, AudioStreamDirection, MicPeakSnapshot, SystemBellMode,
};
use rune::{El, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, PickHandler, Range, RowSpec, SegmentChoice, action_button,
    badge_pill, choice_menu, group_card, icon_button, keyed_slider_control, level_meter_bar,
    option_row, row_desc_font, section_heading, segmented_toggles, switch_row,
};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Audio page.
pub const SEARCH_KEYWORDS: &str = "audio sound volume mute unmute speaker headphones output sink microphone mic input source gain meter level dbfs pipewire wireplumber mixer stream streams playback recording test chime notification notifications system bell visual both off";

const VOLUME_PERCENT_MIN: f64 = 0.0;
const VOLUME_PERCENT_MAX: f64 = VOLUME_MAX * 100.0;
const VOLUME_PERCENT_STEP: f64 = 1.0;
const VOLUME_PERCENT_PAGE: f64 = 10.0;
const VOLUME_LOW_THRESHOLD_PCT: u16 = 50;

const SYSTEM_BELL_OPTIONS: &[(&str, SystemBellMode)] = &[
    ("Sound", SystemBellMode::Sound),
    ("Visual", SystemBellMode::Visual),
    ("Both", SystemBellMode::Both),
    ("Off", SystemBellMode::Off),
];

/// Returns `true` if `needle` (already lowercased) matches any setting, audio device, stream, or
/// active microphone recorder on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    if !state.audio.available {
        return false;
    }
    state
        .audio
        .sinks
        .iter()
        .chain(state.audio.sources.iter())
        .any(|d| device_matches(d, needle))
        || state
            .audio
            .streams
            .iter()
            .any(|s| stream_matches(s, needle))
        || mic_recorder_matches(state, needle)
}

/// Builds visible Audio page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if state.audio.available {
        if let Some(card) = output_device_section(state, look, &needle, &matches, menu_layer) {
            out.push(section_heading(look, "OUTPUT DEVICE", first).key("audio-heading-output"));
            first = false;
            out.push(card.key("audio-card-output"));
        }

        if let Some(card) = input_device_section(state, look, &needle, &matches, menu_layer) {
            out.push(
                section_heading(look, "INPUT DEVICE & LIVE METER", first)
                    .key("audio-heading-input"),
            );
            first = false;
            out.push(card.key("audio-card-input"));
        }

        if let Some(card) = application_mixer_section(state, look, &needle, &matches) {
            out.push(section_heading(look, "APPLICATION MIXER", first).key("audio-heading-mixer"));
            first = false;
            out.push(card.key("audio-card-mixer"));
        }
    } else if let Some(card) = unavailable_section(look, &matches) {
        out.push(section_heading(look, "AUDIO SERVICE", first).key("audio-heading-service"));
        first = false;
        out.push(card.key("audio-card-service"));
    }

    if let Some(card) = system_sounds_section(state, look, &matches) {
        out.push(
            section_heading(look, "SYSTEM & NOTIFICATION SOUNDS", first)
                .key("audio-heading-system"),
        );
        out.push(card.key("audio-card-system"));
    }

    out
}

fn unavailable_section(look: &KylverLook, matches: &impl Fn(&str) -> bool) -> Option<El> {
    if !matches(
        "audio sound volume mute unmute speaker headphones output sink microphone mic input source gain meter level dbfs pipewire wireplumber mixer stream streams playback recording test unavailable retry service",
    ) {
        return None;
    }

    let retry = action_button(
        look,
        "audio-retry-btn".to_owned(),
        "Retry",
        Some(IconName::Refresh),
        false,
        false,
        |s, _| s.refresh_audio(),
    );

    let control = row()
        .gap(look.space.sm)
        .items_center()
        .child(badge_pill(look, "Unavailable", BadgeTone::Danger))
        .child(retry);

    group_card(
        look,
        vec![Some(option_row(
            look,
            RowSpec::new(
                "audio-pipewire-unavailable",
                "PipeWire / WirePlumber service is unavailable",
                "Start PipeWire and WirePlumber to manage output devices, microphone levels, and per-application streams.",
            ),
            control,
        ))],
    )
}

fn output_device_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let device_match = !needle.is_empty()
        && state
            .audio
            .sinks
            .iter()
            .any(|sink| device_matches(sink, needle));
    let active_sink = state
        .audio
        .default_sink()
        .or_else(|| state.audio.sinks.first());
    let mut rows: Vec<Option<El>> = Vec::new();

    if device_match
        || matches(
            "audio sound output sink default speaker headphones device port profile pipewire wireplumber",
        )
    {
        let current_label = active_sink
            .map(device_display_label)
            .unwrap_or_else(|| "No output devices".to_owned());
        let subtitle = active_sink
            .map(|sink| {
                format_device_subtitle(sink, "Select the default output device for system audio.")
            })
            .unwrap_or_else(|| "No output devices detected by PipeWire.".to_owned());
        let selected_id = active_sink.map(|sink| sink.id);
        let options = build_device_options(&state.audio.sinks, selected_id, |s, id| {
            s.audio_set_default_sink(id);
        });

        let menu = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("audio-default-output"),
                title: Cow::Borrowed("Default Output"),
                current: current_label,
                disabled: state.audio.sinks.is_empty(),
                options,
            },
            menu_layer,
        );

        rows.push(Some(option_row(
            look,
            RowSpec::new("audio-default-output", "Default Output", &subtitle)
                .disabled(state.audio.sinks.is_empty()),
            menu,
        )));
    }

    if device_match
        || matches(
            "audio sound output sink master volume mute unmute speaker headphones level percent overdrive",
        )
    {
        if let Some(sink) = active_sink {
            let sink_id = sink.id;
            let fallback_muted = sink.muted;
            let pct = device_volume_percent(sink);
            let mute_icon = output_volume_icon(sink.muted, sink.volume);
            let mute_label = if sink.muted {
                "Unmute output"
            } else {
                "Mute output"
            };
            let mute_btn = icon_button(
                look,
                format!("audio-output-mute-{sink_id}"),
                mute_label,
                mute_icon,
                false,
                move |s, _| {
                    let live_muted = s
                        .audio
                        .sinks
                        .iter()
                        .find(|d| d.id == sink_id)
                        .map_or(fallback_muted, |d| d.muted);
                    s.audio_set_muted(sink_id, !live_muted);
                },
            );
            let slider = keyed_slider_control(
                state,
                look,
                format!("audio-output-volume-{sink_id}"),
                "Master Output Volume".to_owned(),
                pct,
                volume_slider_range(),
                "%",
                move |s, val, _| {
                    s.audio_set_volume(sink_id, volume_linear_from_percent(val));
                },
            );
            let subtitle = if sink.muted {
                "Muted \u{00B7} Adjust master output level (0\u{2013}150%, 100% nominal)."
            } else if pct > 100.0 {
                "Amplified above 100% nominal output level (0\u{2013}150%)."
            } else {
                "Adjust master output level (0\u{2013}150%, 100% nominal)."
            };
            let control = row()
                .gap(look.space.sm)
                .items_center()
                .child(mute_btn)
                .child(slider);
            rows.push(Some(option_row(
                look,
                RowSpec::new("audio-output-volume", "Master Volume", subtitle),
                control,
            )));
        } else {
            rows.push(Some(option_row(
                look,
                RowSpec::new(
                    "audio-output-volume",
                    "Master Volume",
                    "Connect or enable an output device to adjust master volume.",
                )
                .disabled(true),
                badge_pill(look, "No Output", BadgeTone::Muted),
            )));
        }
    }

    if device_match || matches("audio sound output test chime tone speaker headphones play") {
        let disabled = state.audio.sinks.is_empty();
        let test_btn = action_button(
            look,
            "audio-test-sound-btn".to_owned(),
            "Test Sound",
            Some(IconName::Play),
            false,
            disabled,
            |s, _| s.audio_test_sound(),
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "audio-test-sound",
                "Test Output",
                "Play a brief test sound on the active output device.",
            )
            .disabled(disabled),
            test_btn,
        )));
    }

    group_card(look, rows)
}

fn input_device_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let device_match = !needle.is_empty()
        && state
            .audio
            .sources
            .iter()
            .any(|src| device_matches(src, needle));
    let recorder_match = !needle.is_empty() && mic_recorder_matches(state, needle);
    let active_source = state
        .audio
        .default_source()
        .or_else(|| state.audio.sources.first());
    let mut rows: Vec<Option<El>> = Vec::new();

    if device_match
        || matches(
            "audio sound input source default microphone mic device port profile pipewire wireplumber",
        )
    {
        let current_label = active_source
            .map(device_display_label)
            .unwrap_or_else(|| "No input devices".to_owned());
        let subtitle = active_source
            .map(|src| {
                format_device_subtitle(src, "Select the default microphone for capture and calls.")
            })
            .unwrap_or_else(|| "No input devices detected by PipeWire.".to_owned());
        let selected_id = active_source.map(|src| src.id);
        let options = build_device_options(&state.audio.sources, selected_id, |s, id| {
            s.audio_set_default_source(id);
        });

        let menu = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("audio-default-input"),
                title: Cow::Borrowed("Default Input"),
                current: current_label,
                disabled: state.audio.sources.is_empty(),
                options,
            },
            menu_layer,
        );

        rows.push(Some(option_row(
            look,
            RowSpec::new("audio-default-input", "Default Input", &subtitle)
                .disabled(state.audio.sources.is_empty()),
            menu,
        )));
    }

    if device_match
        || matches(
            "audio sound input source microphone mic volume gain mute unmute level percent overdrive",
        )
    {
        if let Some(source) = active_source {
            let source_id = source.id;
            let fallback_muted = source.muted;
            let pct = device_volume_percent(source);
            let mute_icon = input_mute_icon(source.muted);
            let mute_label = if source.muted {
                "Unmute microphone"
            } else {
                "Mute microphone"
            };
            let mute_btn = icon_button(
                look,
                format!("audio-input-mute-{source_id}"),
                mute_label,
                mute_icon,
                false,
                move |s, _| {
                    let live_muted = s
                        .audio
                        .sources
                        .iter()
                        .find(|d| d.id == source_id)
                        .map_or(fallback_muted, |d| d.muted);
                    s.audio_set_muted(source_id, !live_muted);
                },
            );
            let slider = keyed_slider_control(
                state,
                look,
                format!("audio-input-volume-{source_id}"),
                "Input Volume".to_owned(),
                pct,
                volume_slider_range(),
                "%",
                move |s, val, _| {
                    s.audio_set_volume(source_id, volume_linear_from_percent(val));
                },
            );
            let subtitle = if source.muted {
                "Muted \u{00B7} Adjust microphone input gain (0\u{2013}150%, 100% nominal)."
            } else if pct > 100.0 {
                "Boosted above 100% nominal microphone gain (0\u{2013}150%)."
            } else {
                "Adjust microphone input gain (0\u{2013}150%, 100% nominal)."
            };
            let control = row()
                .gap(look.space.sm)
                .items_center()
                .child(mute_btn)
                .child(slider);
            rows.push(Some(option_row(
                look,
                RowSpec::new("audio-input-volume", "Input Volume", subtitle),
                control,
            )));
        } else {
            rows.push(Some(option_row(
                look,
                RowSpec::new(
                    "audio-input-volume",
                    "Input Volume",
                    "Connect or enable a microphone to adjust input gain.",
                )
                .disabled(true),
                badge_pill(look, "No Input", BadgeTone::Muted),
            )));
        }
    }

    if device_match
        || recorder_match
        || matches("audio sound input microphone mic live meter level dbfs peak recording capture")
    {
        let record_streams = state.audio.record_streams();
        let normalized = mic_meter_normalized(&state.audio.mic_peak);
        let active = state.audio.mic_peak.active;
        let badge_text = format_mic_meter_badge(&state.audio.mic_peak, &record_streams);
        let badge_tone = mic_meter_badge_tone(&state.audio.mic_peak);

        let meter_control = row()
            .gap(look.space.md)
            .items_center()
            .child(level_meter_bar(look, "audio-mic-meter", normalized, active))
            .child(badge_pill(look, badge_text, badge_tone));

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "audio-mic-meter-row",
                "Input Level",
                "Live microphone peak meter (-45 to -15 dBFS) while an application captures audio.",
            ),
            meter_control,
        )));
    }

    group_card(look, rows)
}

fn application_mixer_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let playback = state.audio.playback_streams();
    let record = state.audio.record_streams();
    let all_streams: Vec<&AudioStream> = playback.into_iter().chain(record).collect();

    let static_match = matches(
        "audio sound volume mute unmute mixer application app stream streams playback recording pipewire wireplumber",
    );
    let matching_streams: Vec<&AudioStream> = all_streams
        .iter()
        .copied()
        .filter(|stream| static_match || stream_matches(stream, needle))
        .collect();

    if !static_match && matching_streams.is_empty() {
        return None;
    }

    if all_streams.is_empty() {
        return group_card(
            look,
            vec![Some(
                row()
                    .key("audio-mixer-empty")
                    .w_full()
                    .px(18.0)
                    .py(14.0)
                    .child(
                        text("No applications are currently playing or recording audio.")
                            .font(row_desc_font(look))
                            .color(look.kit.c.text_muted),
                    ),
            )],
        );
    }

    let rows: Vec<Option<El>> = matching_streams
        .into_iter()
        .map(|stream| Some(build_stream_row(state, look, stream)))
        .collect();

    group_card(look, rows)
}

fn build_stream_row(state: &SettingsState, look: &KylverLook, stream: &AudioStream) -> El {
    let stream_id = stream.id;
    let row_key = format!("audio-stream-{stream_id}");
    let (title, subtitle) = format_stream_labels(stream);

    let (dir_label, dir_tone) = match stream.direction {
        AudioStreamDirection::Playback => (
            "Playback",
            if stream.muted {
                BadgeTone::Muted
            } else {
                BadgeTone::Accent
            },
        ),
        AudioStreamDirection::Record => (
            "Recording",
            if stream.muted {
                BadgeTone::Muted
            } else {
                BadgeTone::Danger
            },
        ),
    };

    let mute_icon = match stream.direction {
        AudioStreamDirection::Playback => output_volume_icon(stream.muted, stream.volume),
        AudioStreamDirection::Record => input_mute_icon(stream.muted),
    };
    let fallback_muted = stream.muted;
    let mute_label = if stream.muted {
        format!("Unmute {title}")
    } else {
        format!("Mute {title}")
    };

    let mute_btn = icon_button(
        look,
        format!("audio-stream-{stream_id}-mute"),
        mute_label,
        mute_icon,
        false,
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

    let pct = f64::from(volume_to_percent(stream.volume));
    let slider = keyed_slider_control(
        state,
        look,
        format!("audio-stream-{stream_id}-volume"),
        format!("{title} volume"),
        pct,
        volume_slider_range(),
        "%",
        move |s, val, _| {
            s.audio_set_stream_volume(stream_id, volume_linear_from_percent(val));
        },
    );

    let control = row()
        .gap(look.space.sm)
        .items_center()
        .child(badge_pill(look, dir_label, dir_tone))
        .child(mute_btn)
        .child(slider);

    option_row(look, RowSpec::new(&row_key, &title, &subtitle), control)
}

fn system_sounds_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows: Vec<Option<El>> = Vec::new();

    if matches("audio sound chime notification notifications alert playback system") {
        let sound_enabled = state.shell_config.notifications.sound_enabled;
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "audio-notification-sound",
                "Notification Chime Sound",
                "Play a subtle system alert chime when audible notifications arrive.",
            )
            .overridden(sound_enabled),
            sound_enabled,
            |s, on, _| {
                let mut next = s.shell_config.notifications.clone();
                next.sound_enabled = on;
                s.set_notifications_config(next);
            },
        )));
    }

    if matches("audio sound system bell visual both off terminal alert feedback") {
        let current_mode = state.shell_config.audio.system_bell_mode;
        let choices: Vec<SegmentChoice> = SYSTEM_BELL_OPTIONS
            .iter()
            .map(|&(label, mode)| {
                let handler: PickHandler = Rc::new(move |s: &mut SettingsState, _| {
                    s.update_shell_config(move |cfg| cfg.audio.system_bell_mode = mode);
                });
                (label, current_mode == mode, handler)
            })
            .collect();

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "audio-system-bell-mode",
                "System Bell",
                "Choose audible, visual, or combined feedback for terminal and compositor bell events.",
            )
            .overridden(current_mode != SystemBellMode::default()),
            segmented_toggles(look, "audio-system-bell-mode", choices),
        )));
    }

    group_card(look, rows)
}

fn build_device_options(
    devices: &[AudioDevice],
    selected_id: Option<u32>,
    on_select: fn(&mut SettingsState, u32),
) -> Vec<ChoiceOption> {
    let labels: Vec<String> = devices.iter().map(device_display_label).collect();
    devices
        .iter()
        .enumerate()
        .map(|(idx, dev)| {
            let duplicate = labels.iter().enumerate().any(|(other_idx, other)| {
                other_idx != idx && other.eq_ignore_ascii_case(&labels[idx])
            });
            let label = device_option_label(dev, duplicate);
            let dev_id = dev.id;
            let selected = selected_id == Some(dev_id);
            ChoiceOption::new(label, selected, move |s, _| {
                on_select(s, dev_id);
            })
        })
        .collect()
}

fn volume_slider_range() -> Range {
    Range::new(VOLUME_PERCENT_MIN, VOLUME_PERCENT_MAX, VOLUME_PERCENT_STEP)
        .page(VOLUME_PERCENT_PAGE)
}

fn clamp_volume_percent(pct: f64) -> f64 {
    if !pct.is_finite() {
        return VOLUME_PERCENT_MIN;
    }
    pct.clamp(VOLUME_PERCENT_MIN, VOLUME_PERCENT_MAX).round()
}

fn volume_linear_from_percent(pct: f64) -> f64 {
    clamp_volume(clamp_volume_percent(pct) / 100.0)
}

fn device_volume_percent(device: &AudioDevice) -> f64 {
    f64::from(volume_to_percent(device.volume))
}

fn output_volume_icon(muted: bool, volume: f64) -> IconName {
    let pct = volume_to_percent(volume);
    if muted || pct == 0 {
        IconName::VolumeMute
    } else if pct <= VOLUME_LOW_THRESHOLD_PCT {
        IconName::VolumeLow
    } else {
        IconName::Volume
    }
}

const fn input_mute_icon(muted: bool) -> IconName {
    if muted {
        IconName::MicOff
    } else {
        IconName::Mic
    }
}

fn format_dbfs(dbfs: f64) -> String {
    let clamped = if dbfs.is_finite() {
        dbfs.clamp(DBFS_SILENCE, 0.0)
    } else {
        DBFS_SILENCE
    };
    let rounded = clamped.round() as i32;
    format!("{rounded} dB")
}

fn mic_meter_normalized(mic_peak: &MicPeakSnapshot) -> f32 {
    if mic_peak.active && mic_peak.normalized.is_finite() {
        (mic_peak.normalized as f32).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn resolve_recorder_name<'a>(
    mic_peak: &'a MicPeakSnapshot,
    record_streams: &[&'a AudioStream],
) -> Option<&'a str> {
    if let Some(app) = mic_peak
        .recorder_app
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(app);
    }

    let stream_label = |stream: &'a AudioStream| -> Option<&'a str> {
        stream
            .app_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let desc = stream.description.trim();
                (!desc.is_empty()).then_some(desc)
            })
    };

    if let Some(node_id) = mic_peak.node_id
        && let Some(found) = record_streams
            .iter()
            .copied()
            .find(|s| s.id == node_id)
            .and_then(stream_label)
    {
        return Some(found);
    }

    record_streams.iter().copied().find_map(stream_label)
}

fn format_mic_meter_badge(mic_peak: &MicPeakSnapshot, record_streams: &[&AudioStream]) -> String {
    if !mic_peak.active {
        return "Idle".to_owned();
    }
    let dbfs = format_dbfs(mic_peak.dbfs);
    match resolve_recorder_name(mic_peak, record_streams) {
        Some(recorder) => format!("{recorder} \u{00B7} {dbfs}"),
        None => dbfs,
    }
}

fn mic_meter_badge_tone(mic_peak: &MicPeakSnapshot) -> BadgeTone {
    if !mic_peak.active {
        BadgeTone::Muted
    } else if mic_meter_normalized(mic_peak) > 0.90 {
        BadgeTone::Danger
    } else {
        BadgeTone::Accent
    }
}

fn device_display_label(device: &AudioDevice) -> String {
    let desc = device.description.trim();
    if !desc.is_empty() {
        return desc.to_owned();
    }
    let name = device.name.trim();
    if !name.is_empty() {
        return name.to_owned();
    }
    format!("Audio Device {}", device.id)
}

fn device_option_label(device: &AudioDevice, duplicate_desc: bool) -> String {
    let base = device_display_label(device);
    if !duplicate_desc {
        return base;
    }
    if let Some(port) = device
        .active_port
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(&base))
    {
        return format!("{base} ({port})");
    }
    let name = device.name.trim();
    if !name.is_empty() && !name.eq_ignore_ascii_case(&base) {
        return format!("{base} ({name})");
    }
    format!("{base} (#{})", device.id)
}

fn format_device_subtitle(device: &AudioDevice, fallback: &str) -> String {
    let port = device
        .active_port
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let profile = device
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (port, profile) {
        (Some(p), Some(prof)) if !p.eq_ignore_ascii_case(prof) => {
            format!("{p} \u{00B7} {prof}")
        }
        (Some(p), _) => p.to_owned(),
        (None, Some(prof)) => prof.to_owned(),
        (None, None) => fallback.to_owned(),
    }
}

fn format_stream_labels(stream: &AudioStream) -> (String, String) {
    let app = stream
        .app_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let desc = {
        let trimmed = stream.description.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    let name = {
        let trimmed = stream.name.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    };

    let title = app
        .or(desc)
        .or(name)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Stream {}", stream.id));

    let distinct_desc = desc.filter(|d| !d.eq_ignore_ascii_case(&title));
    let subtitle = match (distinct_desc, stream.muted) {
        (Some(d), true) => format!("{d} \u{00B7} Muted"),
        (Some(d), false) => d.to_owned(),
        (None, true) => "Muted".to_owned(),
        (None, false) => String::new(),
    };

    (title, subtitle)
}

fn device_matches(device: &AudioDevice, needle: &str) -> bool {
    device.description.to_ascii_lowercase().contains(needle)
        || device.name.to_ascii_lowercase().contains(needle)
        || device
            .active_port
            .as_deref()
            .is_some_and(|p| p.to_ascii_lowercase().contains(needle))
        || device
            .profile
            .as_deref()
            .is_some_and(|p| p.to_ascii_lowercase().contains(needle))
}

fn stream_matches(stream: &AudioStream, needle: &str) -> bool {
    stream
        .app_name
        .as_deref()
        .is_some_and(|a| a.to_ascii_lowercase().contains(needle))
        || stream.description.to_ascii_lowercase().contains(needle)
        || stream.name.to_ascii_lowercase().contains(needle)
}

fn mic_recorder_matches(state: &SettingsState, needle: &str) -> bool {
    state
        .audio
        .mic_peak
        .recorder_app
        .as_deref()
        .is_some_and(|app| app.to_ascii_lowercase().contains(needle))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::SettingsPage;
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn volume_icon_selection_and_percent_clamping() {
        // Muted always selects VolumeMute regardless of underlying linear level.
        assert_eq!(output_volume_icon(true, 0.0), IconName::VolumeMute);
        assert_eq!(output_volume_icon(true, 0.5), IconName::VolumeMute);
        assert_eq!(output_volume_icon(true, 1.0), IconName::VolumeMute);
        assert_eq!(output_volume_icon(true, 1.5), IconName::VolumeMute);

        // Zero or non-finite linear volume selects VolumeMute even when unmuted.
        assert_eq!(output_volume_icon(false, 0.0), IconName::VolumeMute);
        assert_eq!(output_volume_icon(false, -0.25), IconName::VolumeMute);
        assert_eq!(output_volume_icon(false, f64::NAN), IconName::VolumeMute);

        // Low volume (1%..=50%) selects VolumeLow.
        assert_eq!(output_volume_icon(false, 0.01), IconName::VolumeLow);
        assert_eq!(output_volume_icon(false, 0.25), IconName::VolumeLow);
        assert_eq!(output_volume_icon(false, 0.50), IconName::VolumeLow);

        // Normal & overdriven volume (>50%..=150%) selects Volume.
        assert_eq!(output_volume_icon(false, 0.51), IconName::Volume);
        assert_eq!(output_volume_icon(false, 1.0), IconName::Volume);
        assert_eq!(output_volume_icon(false, VOLUME_MAX), IconName::Volume);
        assert_eq!(output_volume_icon(false, 2.5), IconName::Volume);

        // Input mic mute icon selection.
        assert_eq!(input_mute_icon(true), IconName::MicOff);
        assert_eq!(input_mute_icon(false), IconName::Mic);

        // Volume percent clamping (0..=150) & linear conversion (0.0..=1.5).
        assert_eq!(clamp_volume_percent(-15.0), 0.0);
        assert_eq!(clamp_volume_percent(0.0), 0.0);
        assert_eq!(clamp_volume_percent(65.4), 65.0);
        assert_eq!(clamp_volume_percent(100.0), 100.0);
        assert_eq!(clamp_volume_percent(150.0), 150.0);
        assert_eq!(clamp_volume_percent(220.0), 150.0);
        assert_eq!(clamp_volume_percent(f64::NAN), 0.0);
        assert_eq!(clamp_volume_percent(f64::INFINITY), 0.0);
        assert_eq!(clamp_volume_percent(f64::NEG_INFINITY), 0.0);

        assert!((volume_linear_from_percent(100.0) - 1.0).abs() < 1e-9);
        assert!((volume_linear_from_percent(150.0) - VOLUME_MAX).abs() < 1e-9);
        assert!((volume_linear_from_percent(300.0) - VOLUME_MAX).abs() < 1e-9);
        assert!((volume_linear_from_percent(f64::NAN) - 0.0).abs() < 1e-9);
    }

    #[test]
    fn dbfs_and_recorder_badge_formatting_handles_active_idle_and_non_finite() {
        assert_eq!(format_dbfs(-24.0), "-24 dB");
        assert_eq!(format_dbfs(-24.4), "-24 dB");
        assert_eq!(format_dbfs(-0.1), "0 dB");
        assert_eq!(format_dbfs(12.0), "0 dB");
        assert_eq!(format_dbfs(-140.0), "-96 dB");
        assert_eq!(format_dbfs(f64::NAN), "-96 dB");
        assert_eq!(format_dbfs(f64::INFINITY), "-96 dB");
        assert_eq!(format_dbfs(f64::NEG_INFINITY), "-96 dB");

        let idle = MicPeakSnapshot::default();
        assert_eq!(format_mic_meter_badge(&idle, &[]), "Idle");
        assert_eq!(mic_meter_badge_tone(&idle), BadgeTone::Muted);
        assert_eq!(mic_meter_normalized(&idle), 0.0);

        let active_named = MicPeakSnapshot {
            active: true,
            dbfs: -24.0,
            normalized: 0.7,
            node_id: Some(71),
            recorder_app: Some("OBS Studio".to_owned()),
        };
        assert_eq!(
            format_mic_meter_badge(&active_named, &[]),
            "OBS Studio \u{00B7} -24 dB"
        );
        assert_eq!(mic_meter_badge_tone(&active_named), BadgeTone::Accent);

        let active_unnamed = MicPeakSnapshot {
            active: true,
            dbfs: -24.0,
            normalized: 0.65,
            node_id: None,
            recorder_app: None,
        };
        assert_eq!(format_mic_meter_badge(&active_unnamed, &[]), "-24 dB");

        let discord_stream = AudioStream {
            id: 88,
            name: "discord-capture".to_owned(),
            description: "Discord Voice".to_owned(),
            app_name: Some("Discord".to_owned()),
            sec_pid: None,
            direction: AudioStreamDirection::Record,
            volume: 1.0,
            volume_pct: 100,
            muted: false,
            state: "running".to_owned(),
        };
        assert_eq!(
            format_mic_meter_badge(&active_unnamed, &[&discord_stream]),
            "Discord \u{00B7} -24 dB"
        );

        let active_nan = MicPeakSnapshot {
            active: true,
            dbfs: f64::NAN,
            normalized: f64::INFINITY,
            node_id: None,
            recorder_app: None,
        };
        assert_eq!(format_mic_meter_badge(&active_nan, &[]), "-96 dB");
        assert_eq!(mic_meter_normalized(&active_nan), 0.0);

        let active_peaking = MicPeakSnapshot {
            active: true,
            dbfs: -12.0,
            normalized: 0.96,
            node_id: None,
            recorder_app: None,
        };
        assert_eq!(mic_meter_badge_tone(&active_peaking), BadgeTone::Danger);
    }

    #[test]
    fn device_and_stream_label_formatting() {
        let dev = AudioDevice {
            id: 42,
            name: "alsa_output.pci".to_owned(),
            description: "Built-in Speakers".to_owned(),
            volume: 0.65,
            volume_pct: 65,
            muted: false,
            is_default: true,
            active_port: Some("Speakers".to_owned()),
            profile: Some("Analog Stereo Duplex".to_owned()),
            state: "running".to_owned(),
        };
        assert_eq!(
            format_device_subtitle(&dev, "fallback"),
            "Speakers \u{00B7} Analog Stereo Duplex"
        );

        let mut dev_same = dev.clone();
        dev_same.profile = Some("speakers".to_owned());
        assert_eq!(format_device_subtitle(&dev_same, "fallback"), "Speakers");

        let mut dev_none = dev;
        dev_none.active_port = None;
        dev_none.profile = None;
        assert_eq!(format_device_subtitle(&dev_none, "fallback"), "fallback");

        let firefox = AudioStream {
            id: 61,
            name: "firefox-playback".to_owned(),
            description: "YouTube — Kylver Demo".to_owned(),
            app_name: Some("Firefox".to_owned()),
            sec_pid: None,
            direction: AudioStreamDirection::Playback,
            volume: 1.0,
            volume_pct: 100,
            muted: false,
            state: "running".to_owned(),
        };
        assert_eq!(
            format_stream_labels(&firefox),
            ("Firefox".to_owned(), "YouTube — Kylver Demo".to_owned())
        );

        let mut firefox_muted = firefox;
        firefox_muted.muted = true;
        assert_eq!(
            format_stream_labels(&firefox_muted),
            (
                "Firefox".to_owned(),
                "YouTube — Kylver Demo \u{00B7} Muted".to_owned()
            )
        );

        let spotify = AudioStream {
            id: 62,
            name: "spotify-playback".to_owned(),
            description: "Spotify".to_owned(),
            app_name: Some("Spotify".to_owned()),
            sec_pid: None,
            direction: AudioStreamDirection::Playback,
            volume: 0.70,
            volume_pct: 70,
            muted: false,
            state: "running".to_owned(),
        };
        assert_eq!(
            format_stream_labels(&spotify),
            ("Spotify".to_owned(), String::new())
        );

        let mut spotify_muted = spotify;
        spotify_muted.muted = true;
        assert_eq!(
            format_stream_labels(&spotify_muted),
            ("Spotify".to_owned(), "Muted".to_owned())
        );
    }

    #[test]
    fn audio_mutations_and_sound_preferences_persist_via_in_memory_host() {
        let raw_host = Arc::new(InMemorySettingsHost::new());
        let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
        let mut state = SettingsState::new(host.clone(), SettingsPage::Audio);

        // Switch default sink and source.
        state.audio_set_default_sink(43);
        assert_eq!(state.audio.default_sink_id, Some(43));
        assert_eq!(host.load_audio().default_sink_id, Some(43));

        state.audio_set_default_source(53);
        assert_eq!(state.audio.default_source_id, Some(53));
        assert_eq!(host.load_audio().default_source_id, Some(53));

        // Master output volume & mute mutations (including >100% overdrive up to 150%).
        state.audio_set_volume(43, volume_linear_from_percent(125.0));
        state.audio_set_muted(43, true);
        let sink = state
            .audio
            .sinks
            .iter()
            .find(|s| s.id == 43)
            .expect("sink 43 present");
        assert_eq!(sink.volume_pct, 125);
        assert!(sink.muted);

        state.audio_set_muted(43, false);
        assert!(
            !host
                .load_audio()
                .sinks
                .iter()
                .find(|s| s.id == 43)
                .expect("sink 43 persisted")
                .muted
        );

        // Input source volume & mute mutations.
        state.audio_set_volume(53, volume_linear_from_percent(85.0));
        state.audio_set_muted(53, false);
        let src = host
            .load_audio()
            .sources
            .into_iter()
            .find(|s| s.id == 53)
            .expect("source 53 persisted");
        assert_eq!(src.volume_pct, 85);
        assert!(!src.muted);

        // Per-stream volume & mute mutations (playback + capture).
        state.audio_set_stream_volume(61, volume_linear_from_percent(40.0));
        state.audio_set_stream_muted(61, true);
        state.audio_set_stream_muted(71, true);
        let audio_after = host.load_audio();
        let playback_stream = audio_after
            .streams
            .iter()
            .find(|st| st.id == 61)
            .expect("playback stream 61 persisted");
        assert_eq!(playback_stream.volume_pct, 40);
        assert!(playback_stream.muted);
        let record_stream = audio_after
            .streams
            .iter()
            .find(|st| st.id == 71)
            .expect("record stream 71 persisted");
        assert!(record_stream.muted);

        // Test sound dispatches cleanly.
        assert_eq!(raw_host.audio_test_sounds(), 0);
        state.audio_test_sound();
        assert_eq!(raw_host.audio_test_sounds(), 1);
        assert!(state.save_error.is_none());

        // Notification chime sound persistence via shell.toml.
        assert!(!state.shell_config.notifications.sound_enabled);
        let mut next_notif = state.shell_config.notifications.clone();
        next_notif.sound_enabled = true;
        state.set_notifications_config(next_notif);
        assert!(state.shell_config.notifications.sound_enabled);
        assert!(host.shell_config().notifications.sound_enabled);

        // System bell mode persistence via shell.toml [audio].
        assert_eq!(
            state.shell_config.audio.system_bell_mode,
            SystemBellMode::Sound
        );
        for mode in [
            SystemBellMode::Visual,
            SystemBellMode::Both,
            SystemBellMode::Off,
            SystemBellMode::Sound,
        ] {
            state.update_shell_config(|cfg| cfg.audio.system_bell_mode = mode);
            assert_eq!(state.shell_config.audio.system_bell_mode, mode);
            assert_eq!(host.shell_config().audio.system_bell_mode, mode);
        }
    }

    #[test]
    fn search_matches_keywords_and_dynamic_audio_entities() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Audio);

        for needle in [
            "audio",
            "sound",
            "volume",
            "mute",
            "speaker",
            "output",
            "microphone",
            "mic",
            "input",
            "meter",
            "mixer",
            "stream",
            "pipewire",
            "bell",
            "chime",
            "notification",
            "sony",
            "shure",
            "spotify",
            "youtube",
            "obs",
            "duplex",
        ] {
            assert!(
                matches_search(&state, needle),
                "expected Audio page matches_search to match `{needle}`"
            );
            state.search_query.replace_text(needle.to_owned());
            let mut menu_layer = Vec::new();
            let elements = build(&state, &mut menu_layer);
            assert!(
                !elements.is_empty(),
                "expected Audio page build() to render matching sections for `{needle}`"
            );
        }

        // Unrelated search returns false and renders zero sections.
        assert!(!matches_search(&state, "zzzz-no-such-audio-setting"));
        state
            .search_query
            .replace_text("zzzz-no-such-audio-setting".to_owned());
        let mut menu_layer = Vec::new();
        assert!(build(&state, &mut menu_layer).is_empty());

        // Unavailable state still matches system/notification sound & service keywords.
        state.audio.available = false;
        for needle in ["pipewire", "bell", "chime", "notification"] {
            assert!(matches_search(&state, needle));
            state.search_query.replace_text(needle.to_owned());
            let mut layer = Vec::new();
            assert!(!build(&state, &mut layer).is_empty());
        }
        assert!(!matches_search(&state, "spotify"));
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_active_empty_and_unavailable_states() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Audio);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for Audio page");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        // 1. Rich state: active playback + capture streams + active mic peak meter.
        let active_meta = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step active Audio page frame")
            .expect("active frame must emit FrameMeta");
        assert!(
            active_meta.instance_count > 20,
            "expected rich active Audio render with >20 instances, got {}",
            active_meta.instance_count
        );

        // Open Default Output choice menu popover and verify clean render.
        rt.update_state(|s, _tx| {
            s.open_choice = Some("audio-default-output".to_owned());
            true
        });
        let popover_meta = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step Audio page frame with output popover")
            .expect("popover frame must emit FrameMeta");
        assert!(popover_meta.instance_count > active_meta.instance_count);

        // 2. Empty-streams + idle mic meter state (and empty devices graceful state).
        rt.update_state(|s, _tx| {
            s.open_choice = None;
            s.audio.streams.clear();
            s.audio.mic_peak = MicPeakSnapshot::default();
            true
        });
        let empty_streams_meta = rt
            .step_frame(0.032, PanelGlassSpec::default())
            .expect("step empty-streams Audio page frame")
            .expect("empty-streams frame must emit FrameMeta");
        assert!(
            empty_streams_meta.instance_count > 20,
            "expected empty-streams Audio render with >20 instances, got {}",
            empty_streams_meta.instance_count
        );

        rt.update_state(|s, _tx| {
            s.audio.sinks.clear();
            s.audio.sources.clear();
            s.audio.default_sink_id = None;
            s.audio.default_source_id = None;
            true
        });
        let empty_devices_meta = rt
            .step_frame(0.048, PanelGlassSpec::default())
            .expect("step empty-devices Audio page frame")
            .expect("empty-devices frame must emit FrameMeta");
        assert!(empty_devices_meta.instance_count > 20);

        // 3. PipeWire-unavailable state (unavailable card + System & Notification Sounds).
        rt.update_state(|s, _tx| {
            s.audio.available = false;
            true
        });
        let unavailable_meta = rt
            .step_frame(0.064, PanelGlassSpec::default())
            .expect("step PipeWire-unavailable Audio page frame")
            .expect("unavailable frame must emit FrameMeta");
        assert!(
            unavailable_meta.instance_count > 20,
            "expected PipeWire-unavailable Audio render with >20 instances, got {}",
            unavailable_meta.instance_count
        );
    }
}
