// SPDX-License-Identifier: MIT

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
    option_row, row_desc_font, section_heading, segmented_toggles,
};
use crate::pages::linked::{self, LinkTarget, SummaryBadge};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult};
use crate::state::{SettingRowLink, SettingsPage, SettingsState};

/// Searchable keywords for global settings search across the Audio page.
pub const SEARCH_KEYWORDS: &str = "audio sound volume mute unmute speaker headphones output sink microphone mic input source gain meter level dbfs pipewire wireplumber mixer stream streams playback recording test chime notification notifications system bell visual both off";

const UNAVAILABLE_META: SearchMeta = SearchMeta::new(
    "audio-pipewire-unavailable",
    "PipeWire / WirePlumber service is unavailable",
    "Start PipeWire and WirePlumber to manage output devices, microphone levels, and per-application streams.",
    "audio sound volume mute unmute speaker headphones output sink microphone mic input source gain meter level dbfs pipewire wireplumber mixer stream streams playback recording test unavailable retry service",
);
const DEFAULT_OUTPUT_META: SearchMeta = SearchMeta::new(
    "audio-default-output",
    "Default Output",
    "Select the default output device for system audio.",
    "audio sound output sink default speaker headphones device port profile pipewire wireplumber",
);
const OUTPUT_VOLUME_META: SearchMeta = SearchMeta::new(
    "audio-output-volume",
    "Master Volume",
    "Adjust master output level (0\u{2013}150%, 100% nominal).",
    "audio sound output sink master volume mute unmute speaker headphones level percent overdrive amplified",
);
const TEST_SOUND_META: SearchMeta = SearchMeta::new(
    "audio-test-sound",
    "Test Output",
    "Play a brief test sound on the active output device.",
    "audio sound output test sound chime tone speaker headphones play",
);
const DEFAULT_INPUT_META: SearchMeta = SearchMeta::new(
    "audio-default-input",
    "Default Input",
    "Select the default microphone for capture and calls.",
    "audio sound input source default microphone mic device port profile pipewire wireplumber",
);
const INPUT_VOLUME_META: SearchMeta = SearchMeta::new(
    "audio-input-volume",
    "Input Volume",
    "Adjust microphone input gain (0\u{2013}150%, 100% nominal).",
    "audio sound input source microphone mic volume gain mute unmute level percent overdrive boosted",
);
const MIC_METER_META: SearchMeta = SearchMeta::new(
    "audio-mic-meter-row",
    "Input Level",
    "Live microphone peak meter (-45 to -15 dBFS) while an application captures audio.",
    "audio sound input microphone mic live meter level dbfs peak recording capture",
);
const MIXER_EMPTY_DESC: &str = "No applications are currently playing or recording audio.";
const MIXER_META: SearchMeta = SearchMeta::new(
    "audio-mixer-empty",
    "Application Mixer",
    "",
    "audio sound volume mute unmute mixer application app stream streams playback recording pipewire wireplumber",
);
const NOTIFICATION_SOUND_META: SearchMeta = SearchMeta::new(
    "audio-notification-sound",
    "Notification Chime Sound",
    "Managed in Notifications. Play a subtle system alert chime when audible notifications arrive.",
    "audio sound chime notification notifications alert playback system",
);
const SYSTEM_BELL_META: SearchMeta = SearchMeta::new(
    "audio-system-bell-mode",
    "System Bell",
    "Choose audible, visual, or combined feedback for terminal and compositor bell events.",
    "audio sound system bell visual both off terminal alert feedback",
);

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

fn audio_unavailable_hit(query: &SearchQuery) -> Vec<SearchResult> {
    if !UNAVAILABLE_META.matches(query) {
        return Vec::new();
    }
    vec![
        SearchResult::from_spec(HitSpec {
            id: UNAVAILABLE_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio".into(),
            title: UNAVAILABLE_META.label.to_owned(),
            current_value: "Unavailable".to_owned(),
            scroll_key: "settings-row-audio-pipewire-unavailable".to_owned(),
            focus_key: "audio-retry-btn".to_owned(),
        })
        .with_unavailable(UNAVAILABLE_META.description),
    ]
}

fn test_sound_hit(state: &SettingsState) -> SearchResult {
    let has_sinks = !state.audio.sinks.is_empty();
    let (value, focus_key) = if has_sinks {
        ("Action", "audio-test-sound-btn".to_owned())
    } else {
        ("No Output", String::new())
    };
    let mut item = SearchResult::from_spec(HitSpec {
        id: TEST_SOUND_META.id.to_owned(),
        page: SettingsPage::Audio,
        destination: "Audio \u{00B7} Output".into(),
        title: TEST_SOUND_META.label.to_owned(),
        current_value: value.to_owned(),
        scroll_key: format!("settings-row-{}", TEST_SOUND_META.id),
        focus_key,
    });
    if !has_sinks {
        item = item.with_unavailable("Connect or enable an output device to play a test sound.");
    }
    item
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    if NOTIFICATION_SOUND_META.matches(query) {
        let (label, _) = linked::notification_chime_effective(state);
        hits.push(SearchResult::from_spec(HitSpec {
            id: NOTIFICATION_SOUND_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio \u{00B7} System Sounds".into(),
            title: NOTIFICATION_SOUND_META.label.to_owned(),
            current_value: label.to_owned(),
            scroll_key: format!("settings-row-{}", NOTIFICATION_SOUND_META.id),
            focus_key: "audio-open-notification-sound".to_owned(),
        }));
    }
    if !state.audio.available {
        hits.extend(audio_unavailable_hit(query));
        return hits;
    }
    if MIC_METER_META.matches(query) {
        let value = if state.audio.mic_peak.active {
            "Active"
        } else {
            "Idle"
        };
        hits.push(SearchResult::from_spec(HitSpec {
            id: MIC_METER_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio \u{00B7} Input".into(),
            title: MIC_METER_META.label.to_owned(),
            current_value: value.to_owned(),
            scroll_key: format!("settings-row-{}", MIC_METER_META.id),
            focus_key: String::new(),
        }));
    }
    if TEST_SOUND_META.matches(query) {
        hits.push(test_sound_hit(state));
    }
    hits
}

/// Returns `true` if `needle` (already lowercased) matches any setting, audio device, stream, or
/// active microphone recorder on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

const AVAILABLE_METAS: &[SearchMeta] = &[
    DEFAULT_OUTPUT_META,
    OUTPUT_VOLUME_META,
    TEST_SOUND_META,
    DEFAULT_INPUT_META,
    INPUT_VOLUME_META,
    MIC_METER_META,
];
const SYSTEM_METAS: &[SearchMeta] = &[NOTIFICATION_SOUND_META, SYSTEM_BELL_META];

fn mixer_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    if state.audio.streams.is_empty() {
        MIXER_META.matches_with(query, &[MIXER_EMPTY_DESC])
    } else {
        MIXER_META.matches(query)
    }
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || SYSTEM_METAS.iter().any(|meta| meta.matches(query)) {
        return true;
    }
    if !state.audio.available {
        return UNAVAILABLE_META.matches(query);
    }
    AVAILABLE_METAS.iter().any(|meta| meta.matches(query))
        || mixer_matches(state, query)
        || dynamic_matches(state, query)
}

fn dynamic_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state
        .audio
        .sinks
        .iter()
        .chain(state.audio.sources.iter())
        .any(|d| device_matches(d, query))
        || state.audio.streams.iter().any(|s| stream_matches(s, query))
        || mic_recorder_matches(state, query)
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let mut first = true;

    if state.audio.available {
        if let Some(card) = DeviceKind::Output.section(state, &query, menu_layer) {
            out.push(section_heading(look, "OUTPUT DEVICE", first).key("audio-heading-output"));
            first = false;
            out.push(card.key("audio-card-output"));
        }

        if let Some(card) = DeviceKind::Input.section(state, &query, menu_layer) {
            out.push(
                section_heading(look, "INPUT DEVICE & LIVE METER", first)
                    .key("audio-heading-input"),
            );
            first = false;
            out.push(card.key("audio-card-input"));
        }

        if let Some(card) = application_mixer_section(state, look, &query) {
            out.push(section_heading(look, "APPLICATION MIXER", first).key("audio-heading-mixer"));
            first = false;
            out.push(card.key("audio-card-mixer"));
        }
    } else if let Some(card) = unavailable_section(look, &query) {
        out.push(section_heading(look, "AUDIO SERVICE", first).key("audio-heading-service"));
        first = false;
        out.push(card.key("audio-card-service"));
    }

    if let Some(card) = system_sounds_section(state, look, &query) {
        out.push(
            section_heading(look, "SYSTEM & NOTIFICATION SOUNDS", first)
                .key("audio-heading-system"),
        );
        out.push(card.key("audio-card-system"));
    }

    out
}

fn unavailable_section(look: &KylverLook, query: &SearchQuery) -> Option<El> {
    if !UNAVAILABLE_META.matches(query) {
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
        vec![Some(option_row(look, UNAVAILABLE_META.row_spec(), control))],
    )
}

#[derive(Clone, Copy)]
enum DeviceKind {
    Output,
    Input,
}

impl DeviceKind {
    fn devices(self, state: &SettingsState) -> &[AudioDevice] {
        match self {
            Self::Output => &state.audio.sinks,
            Self::Input => &state.audio.sources,
        }
    }

    fn search_hits(self, state: &SettingsState, query: &SearchQuery) -> (bool, bool) {
        let devices = self.devices(state);
        let device_match =
            !query.is_empty() && devices.iter().any(|dev| device_matches(dev, query));
        let recorder_match = match self {
            Self::Input => !query.is_empty() && mic_recorder_matches(state, query),
            Self::Output => false,
        };
        (device_match, recorder_match)
    }

    fn section(
        self,
        state: &SettingsState,
        query: &SearchQuery,
        menu_layer: &mut Vec<El>,
    ) -> Option<El> {
        let (device_match, recorder_match) = self.search_hits(state, query);
        let active = self.active_device(state);
        let (default_meta, volume_meta) = self.metas();
        let mut rows = Vec::new();
        if device_match || default_meta.matches(query) {
            rows.push(Some(self.default_row(state, active, menu_layer)));
        }
        if device_match || volume_meta.matches(query) {
            rows.push(Some(self.volume_row(state, active)));
        }
        if let Some(row) = self.monitor_row(state, query, recorder_match) {
            rows.push(Some(row));
        }
        group_card(&state.look, rows)
    }

    fn active_device(self, state: &SettingsState) -> Option<&AudioDevice> {
        match self {
            Self::Output => state.audio.default_sink(),
            Self::Input => state.audio.default_source(),
        }
        .or_else(|| self.devices(state).first())
    }

    const fn metas(self) -> (SearchMeta, SearchMeta) {
        match self {
            Self::Output => (DEFAULT_OUTPUT_META, OUTPUT_VOLUME_META),
            Self::Input => (DEFAULT_INPUT_META, INPUT_VOLUME_META),
        }
    }

    fn monitor_row(
        self,
        state: &SettingsState,
        query: &SearchQuery,
        recorder_match: bool,
    ) -> Option<El> {
        match self {
            Self::Output if TEST_SOUND_META.matches(query) => Some(test_sound_row(state)),
            Self::Input if recorder_match || MIC_METER_META.matches(query) => {
                Some(mic_meter_row(state))
            }
            _ => None,
        }
    }
    fn default_row(
        self,
        state: &SettingsState,
        active: Option<&AudioDevice>,
        menu_layer: &mut Vec<El>,
    ) -> El {
        let devices = self.devices(state);
        let (id, title, direction, hint) = match self {
            Self::Output => (
                "audio-default-output",
                "Default Output",
                "output",
                "Select the default output device for system audio.",
            ),
            Self::Input => (
                "audio-default-input",
                "Default Input",
                "input",
                "Select the default microphone for capture and calls.",
            ),
        };
        let current = active
            .map(device_display_label)
            .unwrap_or_else(|| format!("No {direction} devices"));
        let subtitle = active
            .map(|dev| format_device_subtitle(dev, hint))
            .unwrap_or_else(|| format!("No {direction} devices detected by PipeWire."));
        let options = build_device_options(
            devices,
            active.map(|dev| dev.id),
            match self {
                Self::Output => SettingsState::audio_set_default_sink,
                Self::Input => SettingsState::audio_set_default_source,
            },
        );
        let disabled = devices.is_empty();
        let menu = choice_menu(
            state,
            &state.look,
            ChoiceSpec {
                id: Cow::Borrowed(id),
                title: Cow::Borrowed(title),
                current,
                disabled,
                options,
            },
            menu_layer,
        );
        option_row(
            &state.look,
            RowSpec::new(id, title, &subtitle).disabled(disabled),
            menu,
        )
    }

    fn volume_row(self, state: &SettingsState, active: Option<&AudioDevice>) -> El {
        let look = &state.look;
        let (id, title) = match self {
            Self::Output => ("audio-output-volume", "Master Volume"),
            Self::Input => ("audio-input-volume", "Input Volume"),
        };
        let Some(device) = active else {
            let (hint, badge) = match self {
                Self::Output => (
                    "Connect or enable an output device to adjust master volume.",
                    "No Output",
                ),
                Self::Input => (
                    "Connect or enable a microphone to adjust input gain.",
                    "No Input",
                ),
            };
            return option_row(
                look,
                RowSpec::new(id, title, hint).disabled(true),
                badge_pill(look, badge, BadgeTone::Muted),
            );
        };
        let device_id = device.id;
        let pct = device_volume_percent(device);
        let mute_btn = self.mute_button(look, device);
        let slider_title = match self {
            Self::Output => "Master Output Volume",
            Self::Input => "Input Volume",
        };
        let slider = keyed_slider_control(
            state,
            look,
            format!("{id}-{device_id}"),
            slider_title.to_owned(),
            pct,
            volume_slider_range(),
            "%",
            move |s, val, _| {
                s.audio_set_volume(device_id, volume_linear_from_percent(val));
            },
        );
        let subtitle = self.volume_subtitle(device.muted, pct);
        let control = row()
            .gap(look.space.sm)
            .items_center()
            .child(mute_btn)
            .child(slider);
        option_row(look, RowSpec::new(id, title, subtitle), control)
    }

    fn mute_button(self, look: &KylverLook, device: &AudioDevice) -> El {
        let id = device.id;
        let muted = device.muted;
        let (key, label, icon) = match self {
            Self::Output => (
                format!("audio-output-mute-{id}"),
                if muted {
                    "Unmute output"
                } else {
                    "Mute output"
                },
                output_volume_icon(muted, device.volume),
            ),
            Self::Input => (
                format!("audio-input-mute-{id}"),
                if muted {
                    "Unmute microphone"
                } else {
                    "Mute microphone"
                },
                input_mute_icon(muted),
            ),
        };
        icon_button(look, key, label, icon, false, move |s, _| {
            let live_muted = self
                .devices(s)
                .iter()
                .find(|d| d.id == id)
                .map_or(muted, |d| d.muted);
            s.audio_set_muted(id, !live_muted);
        })
    }

    fn volume_subtitle(self, muted: bool, pct: f64) -> &'static str {
        match self {
            Self::Output => {
                if muted {
                    "Muted \u{00B7} Adjust master output level (0\u{2013}150%, 100% nominal)."
                } else if pct > 100.0 {
                    "Amplified above 100% nominal output level (0\u{2013}150%)."
                } else {
                    "Adjust master output level (0\u{2013}150%, 100% nominal)."
                }
            }
            Self::Input => {
                if muted {
                    "Muted \u{00B7} Adjust microphone input gain (0\u{2013}150%, 100% nominal)."
                } else if pct > 100.0 {
                    "Boosted above 100% nominal microphone gain (0\u{2013}150%)."
                } else {
                    "Adjust microphone input gain (0\u{2013}150%, 100% nominal)."
                }
            }
        }
    }
}

fn test_sound_row(state: &SettingsState) -> El {
    let look = &state.look;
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
    option_row(
        look,
        TEST_SOUND_META.row_spec().disabled(disabled),
        test_btn,
    )
}

fn mic_meter_row(state: &SettingsState) -> El {
    let look = &state.look;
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

    option_row(look, MIC_METER_META.row_spec(), meter_control)
}

fn application_mixer_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let playback = state.audio.playback_streams();
    let record = state.audio.record_streams();
    let all_streams: Vec<&AudioStream> = playback.into_iter().chain(record).collect();

    let static_match = mixer_matches(state, query);
    let matching_streams: Vec<&AudioStream> = all_streams
        .iter()
        .copied()
        .filter(|stream| static_match || stream_matches(stream, query))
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
                        text(MIXER_EMPTY_DESC)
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
    query: &SearchQuery,
) -> Option<El> {
    let mut rows: Vec<Option<El>> = Vec::new();

    if NOTIFICATION_SOUND_META.matches(query) {
        let (label, tone) = linked::notification_chime_effective(state);
        let mut spec = NOTIFICATION_SOUND_META.row_spec();
        if state.shell_config.notifications.sound_enabled
            && state.diagnostics.notifications_status.dnd
        {
            spec.description = "Managed in Notifications. Do Not Disturb is active.";
        }
        rows.push(Some(linked::summary_row(
            look,
            spec,
            SummaryBadge::new(label, tone),
            LinkTarget {
                row: SettingRowLink {
                    page: SettingsPage::Notifications,
                    scroll_key: "settings-row-notifications-sound-enabled",
                    focus_key: "settings-switch-notifications-sound-enabled",
                },
                button_key: "audio-open-notification-sound",
                button_label: "Open in Notifications",
            },
        )));
    }

    if SYSTEM_BELL_META.matches(query) {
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
            SYSTEM_BELL_META
                .row_spec()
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

fn device_matches(device: &AudioDevice, query: &SearchQuery) -> bool {
    query.matches_fields(&[
        &device.description,
        &device.name,
        device.active_port.as_deref().unwrap_or(""),
        device.profile.as_deref().unwrap_or(""),
    ])
}

fn stream_matches(stream: &AudioStream, query: &SearchQuery) -> bool {
    query.matches_fields(&[
        stream.app_name.as_deref().unwrap_or(""),
        &stream.description,
        &stream.name,
    ])
}

fn mic_recorder_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state
        .audio
        .mic_peak
        .recorder_app
        .as_deref()
        .is_some_and(|app| query.matches_text(app))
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
    fn dbfs_rounds_and_clamps_non_finite_values() {
        assert_eq!(format_dbfs(-24.0), "-24 dB");
        assert_eq!(format_dbfs(-24.4), "-24 dB");
        assert_eq!(format_dbfs(-0.1), "0 dB");
        assert_eq!(format_dbfs(12.0), "0 dB");
        assert_eq!(format_dbfs(-140.0), "-96 dB");
        assert_eq!(format_dbfs(f64::NAN), "-96 dB");
        assert_eq!(format_dbfs(f64::INFINITY), "-96 dB");
        assert_eq!(format_dbfs(f64::NEG_INFINITY), "-96 dB");
    }
    #[test]
    fn recorder_badge_handles_idle_and_named_recorders() {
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
    }
    #[test]
    fn unnamed_recorder_uses_stream_when_available() {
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
    }
    #[test]
    fn recorder_badge_handles_non_finite_and_peaking_levels() {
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
    fn device_label_formatting() {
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
    }

    #[test]
    fn stream_label_formatting() {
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

        check_stream_mutations(&mut state, host.as_ref());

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

    fn check_stream_mutations(state: &mut SettingsState, host: &dyn KylverSettingsHost) {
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
    fn empty_mixer_copy_only_matches_when_streams_are_empty() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Audio);
        assert!(!state.audio.streams.is_empty());

        assert!(!matches_search(&state, "No applications"));
        state.search_query.replace_text("No applications");
        let mut menu_layer = Vec::new();
        assert!(build(&state, &mut menu_layer).is_empty());

        state.audio.streams.clear();
        assert!(matches_search(&state, "No applications"));
        assert!(!build(&state, &mut menu_layer).is_empty());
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

    #[test]
    fn test_sound_hit_clears_focus_when_no_output_sinks() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Audio);
        state.audio.available = true;
        assert!(!state.audio.sinks.is_empty());

        let with_sink = search_hits(&state, &SearchQuery::parse("test sound"))
            .into_iter()
            .find(|r| r.id == TEST_SOUND_META.id)
            .expect("missing test sound hit with sink");
        assert_eq!(with_sink.focus_key, "audio-test-sound-btn");
        assert!(with_sink.unavailable.is_none());

        state.audio.sinks.clear();
        let no_sink = search_hits(&state, &SearchQuery::parse("test sound"))
            .into_iter()
            .find(|r| r.id == TEST_SOUND_META.id)
            .expect("missing test sound hit without sink");
        assert!(no_sink.focus_key.is_empty());
        assert_eq!(no_sink.current_value, "No Output");
        assert!(no_sink.unavailable.is_some());
    }
}
