// SPDX-License-Identifier: MIT

use kylver_services::{AudioDevice, AudioStream};

use crate::pages::linked;
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult};
use crate::state::{SettingsPage, SettingsState};

pub const SEARCH_KEYWORDS: &str = "audio sound volume mute unmute speaker headphones output sink microphone mic input source gain meter level dbfs pipewire wireplumber mixer stream streams playback recording test chime notification notifications system bell visual both off route routing graph";

pub(super) const UNAVAILABLE_META: SearchMeta = SearchMeta::new(
    "audio-pipewire-unavailable",
    "PipeWire / WirePlumber service is unavailable",
    "Start PipeWire and WirePlumber to manage output devices, microphone levels, and per-application streams.",
    "audio sound volume mute unmute speaker headphones output sink microphone mic input source gain meter level dbfs pipewire wireplumber mixer stream streams playback recording test unavailable retry service",
);
pub(super) const DEFAULT_OUTPUT_META: SearchMeta = SearchMeta::new(
    "audio-default-output",
    "Default output",
    "Select the default output device for system audio.",
    "audio sound output sink default speaker headphones device port profile pipewire wireplumber",
);
pub(super) const OUTPUT_VOLUME_META: SearchMeta = SearchMeta::new(
    "audio-output-volume",
    "Output volume",
    "Adjust output volume (0\u{2013}150%, 100% nominal). Saved volume stays visible while muted.",
    "audio sound output sink master volume saved volume mute unmute speaker headphones level percent overdrive amplified",
);
pub(super) const TEST_SOUND_META: SearchMeta = SearchMeta::new(
    "audio-test-sound",
    "Test sound",
    "Play a brief test sound on the active output device.",
    "audio sound output test sound output chime tone speaker headphones play",
);
pub(super) const DEFAULT_INPUT_META: SearchMeta = SearchMeta::new(
    "audio-default-input",
    "Default input",
    "Select the default microphone for capture and calls.",
    "audio sound input source default microphone mic device port profile pipewire wireplumber",
);
pub(super) const INPUT_VOLUME_META: SearchMeta = SearchMeta::new(
    "audio-input-volume",
    "Input volume",
    "Adjust microphone input gain (0\u{2013}150%, 100% nominal).",
    "audio sound input source microphone mic volume saved gain mute unmute level percent overdrive boosted",
);
pub(super) const MIC_METER_META: SearchMeta = SearchMeta::new(
    "audio-mic-meter-row",
    "Live microphone peak",
    "Live signal from the active microphone; input volume controls gain.",
    "audio sound input microphone mic live meter level dbfs peak recording capture signal",
);
pub(super) const MIXER_EMPTY_DESC: &str =
    "No applications are currently playing or recording audio.";
pub(super) const MIXER_META: SearchMeta = SearchMeta::new(
    "audio-mixer-empty",
    "Application routing",
    "Route playback and recording streams to specific devices.",
    "audio sound volume mute unmute mixer application app stream streams playback recording pipewire wireplumber route routing graph list",
);
pub(super) const NOTIFICATION_SOUND_META: SearchMeta = SearchMeta::new(
    "audio-notification-sound",
    "Notification chime",
    "Managed in Notifications. Play a subtle system alert chime when audible notifications arrive.",
    "audio sound chime notification notifications alert playback system",
);
pub(super) const SYSTEM_BELL_META: SearchMeta = SearchMeta::new(
    "audio-system-bell-mode",
    "System Bell",
    "Choose audible, visual, or combined feedback for terminal and compositor bell events.",
    "audio sound system bell visual both off terminal alert feedback",
);

const AVAILABLE_METAS: &[SearchMeta] = &[
    DEFAULT_OUTPUT_META,
    OUTPUT_VOLUME_META,
    TEST_SOUND_META,
    DEFAULT_INPUT_META,
    INPUT_VOLUME_META,
    MIC_METER_META,
];
const SYSTEM_METAS: &[SearchMeta] = &[NOTIFICATION_SOUND_META, SYSTEM_BELL_META];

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
        scroll_key: "audio-test-sound-btn".to_owned(),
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
            title: "Notification Chime Sound".to_owned(),
            current_value: label.to_owned(),
            scroll_key: format!("settings-row-{}", NOTIFICATION_SOUND_META.id),
            focus_key: "audio-open-notification-sound".to_owned(),
        }));
    }
    if SYSTEM_BELL_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: SYSTEM_BELL_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio \u{00B7} System Sounds".into(),
            title: SYSTEM_BELL_META.label.to_owned(),
            current_value: format!("{:?}", state.shell_config.audio.system_bell_mode),
            scroll_key: format!("settings-row-{}", SYSTEM_BELL_META.id),
            focus_key: "audio-system-bell-mode-0".to_owned(),
        }));
    }
    if !state.audio.available {
        hits.extend(audio_unavailable_hit(query));
        return hits;
    }
    collect_available_hits(state, query, &mut hits);
    hits
}

fn collect_available_hits(
    state: &SettingsState,
    query: &SearchQuery,
    hits: &mut Vec<SearchResult>,
) {
    collect_device_hits(state, query, hits);
    collect_volume_hits(state, query, hits);
    collect_tool_hits(state, query, hits);
}

fn collect_device_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    if DEFAULT_OUTPUT_META.matches(query) {
        let def = state.audio.default_sink();
        let focus_key = def
            .map(|d| format!("audio-output-volume-{}-slider", d.id))
            .unwrap_or_else(|| "audio-view-devices".to_owned());
        hits.push(SearchResult::from_spec(HitSpec {
            id: DEFAULT_OUTPUT_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio \u{00B7} Devices".into(),
            title: DEFAULT_OUTPUT_META.label.to_owned(),
            current_value: def
                .map(super::model::device_display_label)
                .unwrap_or_else(|| "None".to_owned()),
            scroll_key: "audio-card-output".to_owned(),
            focus_key,
        }));
    }
    if DEFAULT_INPUT_META.matches(query) {
        let def = state.audio.default_source();
        let focus_key = def
            .map(|d| format!("audio-input-volume-{}-slider", d.id))
            .unwrap_or_else(|| "audio-view-devices".to_owned());
        hits.push(SearchResult::from_spec(HitSpec {
            id: DEFAULT_INPUT_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio \u{00B7} Devices".into(),
            title: DEFAULT_INPUT_META.label.to_owned(),
            current_value: def
                .map(super::model::device_display_label)
                .unwrap_or_else(|| "None".to_owned()),
            scroll_key: "audio-card-input".to_owned(),
            focus_key,
        }));
    }
}

fn collect_volume_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    if OUTPUT_VOLUME_META.matches(query) {
        let def = state.audio.default_sink();
        hits.push(SearchResult::from_spec(HitSpec {
            id: OUTPUT_VOLUME_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio \u{00B7} Devices".into(),
            title: OUTPUT_VOLUME_META.label.to_owned(),
            current_value: def
                .map(|d| format!("{}%", d.volume_pct))
                .unwrap_or_else(|| "None".to_owned()),
            scroll_key: "audio-card-output".to_owned(),
            focus_key: def
                .map(|d| format!("audio-output-volume-{}-slider", d.id))
                .unwrap_or_else(|| "audio-view-devices".to_owned()),
        }));
    }
    if INPUT_VOLUME_META.matches(query) {
        let def = state.audio.default_source();
        hits.push(SearchResult::from_spec(HitSpec {
            id: INPUT_VOLUME_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio \u{00B7} Devices".into(),
            title: INPUT_VOLUME_META.label.to_owned(),
            current_value: def
                .map(|d| format!("{}%", d.volume_pct))
                .unwrap_or_else(|| "None".to_owned()),
            scroll_key: "audio-card-input".to_owned(),
            focus_key: def
                .map(|d| format!("audio-input-volume-{}-slider", d.id))
                .unwrap_or_else(|| "audio-view-devices".to_owned()),
        }));
    }
}

fn collect_tool_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    if MIC_METER_META.matches(query) {
        let value = if state.audio.mic_peak.active {
            "Active"
        } else {
            "Idle"
        };
        let focus_key = state
            .audio
            .default_source()
            .map(|d| format!("audio-input-volume-{}-slider", d.id))
            .unwrap_or_default();
        hits.push(SearchResult::from_spec(HitSpec {
            id: MIC_METER_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio \u{00B7} Input".into(),
            title: MIC_METER_META.label.to_owned(),
            current_value: value.to_owned(),
            scroll_key: "audio-mic-meter".to_owned(),
            focus_key,
        }));
    }
    if TEST_SOUND_META.matches(query) {
        hits.push(test_sound_hit(state));
    }
    if mixer_matches(state, query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: MIXER_META.id.to_owned(),
            page: SettingsPage::Audio,
            destination: "Audio \u{00B7} Application routing".into(),
            title: MIXER_META.label.to_owned(),
            current_value: format!("{} streams", state.audio.streams.len()),
            scroll_key: "audio-routing-header".to_owned(),
            focus_key: "audio-view-list".to_owned(),
        }));
    }
}

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

pub(super) fn mixer_matches(state: &SettingsState, query: &SearchQuery) -> bool {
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
