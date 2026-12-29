// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_services::pipewire::{VOLUME_MAX, clamp_volume, volume_to_percent};
use kylver_services::{AudioDevice, AudioStream, AudioStreamDirection};
use rune::{Color, Cursor, El, col, el, row, text, text_input};

use crate::controls::{
    ChoiceOption, ChoiceSpec, PlainSliderSpec, Range, action_button, card_surface,
    choice_menu_sized, compact_font, composite_srgb_over, control_border, group_card,
    keyed_plain_slider, readable_body_ink, row_desc_font, row_title_font, section_heading_font,
    small_medium_font,
};
use crate::state::{AudioMoveIntent, SettingsState};

use super::controls::{
    AUDIO_CONTROL_GAP, AUDIO_READOUT_WIDTH, AudioLayout, MuteToggleSpec, app_monogram_badge,
    mute_toggle_button,
};
use super::model::{
    AppRoutingEntry, device_display_label, device_option_label, distinct_app_count,
};

const FILTER_INPUT_KEY: &str = "audio-routing-filter";

struct DirectionCellSpec<'a> {
    stream: Option<&'a AudioStream>,
    direction: AudioStreamDirection,
    absent_label: &'static str,
}

pub(super) fn build_list_view(
    state: &SettingsState,
    entries: &[AppRoutingEntry<'_>],
    menu_layer: &mut Vec<El>,
    layout: AudioLayout,
) -> Vec<El> {
    let look = &state.look;
    let query = state.audio_routing.filter_query.text.as_str();
    let filtered: Vec<&AppRoutingEntry<'_>> =
        entries.iter().filter(|e| e.matches_filter(query)).collect();

    let mut out = Vec::new();
    out.push(filter_toolbar(state, entries, filtered.len()));

    if entries.is_empty() {
        out.push(empty_streams_card(look));
        return out;
    }
    if filtered.is_empty() {
        out.push(no_filter_matches_card(look, query));
        return out;
    }

    if !layout.compact {
        out.push(column_header_row(look));
    }

    let rows: Vec<Option<El>> = filtered
        .into_iter()
        .map(|entry| Some(list_entry_row(state, entry, menu_layer, layout)))
        .collect();
    if let Some(card) = group_card(look, rows) {
        out.push(card.key("audio-card-mixer"));
    }
    out
}

fn filter_toolbar(
    state: &SettingsState,
    entries: &[AppRoutingEntry<'_>],
    visible_count: usize,
) -> El {
    let look = &state.look;
    let total_streams = state.audio.streams.len();
    let app_count = distinct_app_count(entries);
    let count_text = if state.audio_routing.filter_query.text.trim().is_empty() {
        format!("{total_streams} streams in {app_count} apps")
    } else {
        format!("Showing {visible_count} of {} rows", entries.len())
    };

    let c = &look.kit.c;
    let input = text_input(&state.audio_routing.filter_query, compact_font(look))
        .single_line()
        .key(FILTER_INPUT_KEY)
        .label("Filter apps or streams")
        .placeholder("Filter apps or streams", c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, look.kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut SettingsState| &mut s.audio_routing.filter_query);

    let field = row()
        .w(280.0)
        .max_w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(card_surface(look))
        .border(1.0, control_border(look))
        .child(look.icon_el(IconName::Search, 14.0, c.text_muted))
        .child(input);

    let mut right = row().gap(8.0).items_center().child(
        text(count_text)
            .key("audio-list-count")
            .font(row_desc_font(look))
            .color(c.text_muted),
    );
    if !state.audio_routing.filter_query.text.trim().is_empty() {
        right = right.child(action_button(
            look,
            "audio-clear-filter-btn".to_owned(),
            "Clear filter",
            None,
            false,
            false,
            |s, _| {
                s.audio_routing.filter_query.clear();
            },
        ));
    }

    row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(12.0)
        .flex_wrap()
        .child(field)
        .child(right)
}

fn column_header_label(look: &KylverLook, title: &str) -> El {
    text(title.to_owned())
        .font(section_heading_font(look))
        .color(look.kit.c.text_muted)
}

fn column_header_row(look: &KylverLook) -> El {
    row()
        .w_full()
        .px(19.0)
        .pt(6.0)
        .pb(2.0)
        .gap(14.0)
        .items_center()
        .child(
            row()
                .grow(1.0)
                .min_w(160.0)
                .child(column_header_label(look, "APP / STREAM")),
        )
        .child(row().w(168.0).child(column_header_label(look, "INPUT")))
        .child(row().w(168.0).child(column_header_label(look, "OUTPUT")))
        .child(row().w(228.0).child(column_header_label(look, "VOLUME")))
}

fn empty_streams_card(look: &KylverLook) -> El {
    group_card(
        look,
        vec![Some(
            col()
                .key("audio-mixer-empty")
                .w_full()
                .px(18.0)
                .py(28.0)
                .items_center()
                .gap(6.0)
                .child(
                    text("No active apps")
                        .font(row_title_font(look))
                        .color(look.kit.c.text_base),
                )
                .child(
                    text("Apps appear here when they play or record audio.")
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted),
                ),
        )],
    )
    .unwrap_or_else(el)
}

fn no_filter_matches_card(look: &KylverLook, query: &str) -> El {
    let clear = action_button(
        look,
        "audio-filter-empty-clear".to_owned(),
        "Clear filter",
        None,
        false,
        false,
        |s, _| s.audio_routing.filter_query.clear(),
    );
    group_card(
        look,
        vec![Some(
            col()
                .key("audio-filter-no-matches")
                .w_full()
                .px(18.0)
                .py(24.0)
                .items_center()
                .gap(8.0)
                .child(
                    text(format!("No streams match \"{}\"", query.trim()))
                        .font(row_title_font(look))
                        .color(look.kit.c.text_base),
                )
                .child(clear),
        )],
    )
    .unwrap_or_else(el)
}

fn selected_row_palette(look: &KylverLook, is_selected: bool) -> (Color, Color, Color) {
    if !is_selected {
        return (
            Color::TRANSPARENT,
            look.kit.c.text_muted,
            Color::TRANSPARENT,
        );
    }
    let bg = look.kit.alpha(look.kit.c.bg_accent, 0.12);
    let surface = composite_srgb_over(bg, card_surface(look));
    let muted_ink = readable_body_ink(look, surface, Color::TRANSPARENT, look.kit.c.text_muted);
    (bg, muted_ink, look.kit.c.bg_accent)
}

fn list_entry_row(
    state: &SettingsState,
    entry: &AppRoutingEntry<'_>,
    menu_layer: &mut Vec<El>,
    layout: AudioLayout,
) -> El {
    let look = &state.look;
    let is_selected =
        state.audio_routing.selected_entry_id.as_deref() == Some(entry.entry_id.as_str());
    let (bg, muted_ink, stripe_color) = selected_row_palette(look, is_selected);

    let input_cell = direction_cell(
        state,
        DirectionCellSpec {
            stream: entry.record_stream,
            direction: AudioStreamDirection::Record,
            absent_label: "Playback only",
        },
        muted_ink,
        menu_layer,
    );
    let output_cell = direction_cell(
        state,
        DirectionCellSpec {
            stream: entry.playback_stream,
            direction: AudioStreamDirection::Playback,
            absent_label: "Capture only",
        },
        muted_ink,
        menu_layer,
    );

    let (primary_stream, _) = entry.primary_stream(None);
    let row_backdrop = is_selected.then_some(bg);
    let main_line = row()
        .w_full()
        .gap(14.0)
        .items_center()
        .flex_wrap()
        .child(list_entry_identity(look, entry, muted_ink, bg))
        .child(input_cell)
        .child(output_cell)
        .child(stream_volume_cell(
            state,
            primary_stream,
            layout,
            row_backdrop,
        ));

    let mut content = col().w_full().gap(8.0).child(main_line);
    if let (Some(rec), Some(_)) = (entry.record_stream, entry.playback_stream) {
        content = content.child(capture_sub_row(
            state,
            rec,
            layout,
            (muted_ink, row_backdrop),
        ));
    }

    row()
        .key(format!("audio-list-row-{}", entry.entry_id))
        .w_full()
        .fill(bg)
        .child(el().w(3.0).h_full().fill(stripe_color).a11y_hidden())
        .child(row().grow(1.0).pl(15.0).pr(18.0).py(12.0).child(content))
}

fn list_entry_identity(
    look: &KylverLook,
    entry: &AppRoutingEntry<'_>,
    muted_ink: Color,
    row_bg: Color,
) -> El {
    let entry_id = entry.entry_id.clone();
    row()
        .grow(1.0)
        .min_w(160.0)
        .gap(10.0)
        .items_center()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut SettingsState| {
            s.audio_routing.selected_entry_id = Some(entry_id.clone());
            s.audio_routing.selected_direction = None;
            s.audio_routing.keyboard_wire_origin = None;
        })
        .child(app_monogram_badge(
            look,
            &entry.app_name,
            entry.app_icon(),
            row_bg,
        ))
        .child(
            col()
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
                    text(entry.purpose.clone())
                        .font(row_desc_font(look))
                        .color(muted_ink)
                        .truncate(),
                ),
        )
}

fn capture_sub_row(
    state: &SettingsState,
    rec: &AudioStream,
    layout: AudioLayout,
    colors: (Color, Option<Color>),
) -> El {
    let look = &state.look;
    let (label_ink, backdrop) = colors;
    row()
        .w_full()
        .pl(26.0)
        .items_center()
        .justify_between()
        .gap(12.0)
        .child(
            text("Capture stream gain")
                .font(small_medium_font(look))
                .color(label_ink),
        )
        .child(stream_volume_cell(state, rec, layout, backdrop))
}

fn direction_cell(
    state: &SettingsState,
    spec: DirectionCellSpec<'_>,
    muted_ink: Color,
    menu_layer: &mut Vec<El>,
) -> El {
    let look = &state.look;
    let Some(stream) = spec.stream else {
        return row().w(168.0).items_center().child(
            text(spec.absent_label)
                .font(row_desc_font(look))
                .color(muted_ink),
        );
    };
    let devices: &[AudioDevice] = match spec.direction {
        AudioStreamDirection::Playback => &state.audio.sinks,
        AudioStreamDirection::Record => &state.audio.sources,
    };
    let stream_id = stream.id;
    let pending = state.audio_routing.pending_moves.get(&stream_id);
    let current_label = pending.map_or_else(
        || crate::state::audio_routing::route_label(&state.audio, stream_id),
        |p| format!("Connecting to {}\u{2026}", p.to_label),
    );
    let disabled = is_direction_picker_disabled(state, stream_id, devices.is_empty());
    let options = build_device_choice_options(state, stream_id, spec.direction, devices);
    let dir_tag = match spec.direction {
        AudioStreamDirection::Playback => "output",
        AudioStreamDirection::Record => "input",
    };
    let menu = choice_menu_sized(
        state,
        ChoiceSpec {
            id: Cow::Owned(format!("audio-list-{dir_tag}-{stream_id}")),
            title: Cow::Owned(format!("Select {dir_tag} for {}", stream.description)),
            current: current_label,
            disabled,
            options,
        },
        168.0,
        menu_layer,
    );
    row().w(168.0).items_center().child(menu)
}

fn is_direction_picker_disabled(
    state: &SettingsState,
    stream_id: u32,
    devices_empty: bool,
) -> bool {
    !state.audio.routing.capabilities.stream_routing
        || state.audio_routing.has_pending_move(stream_id)
        || state.audio.stream_route(stream_id).is_read_only()
        || devices_empty
}

fn build_device_choice_options(
    state: &SettingsState,
    stream_id: u32,
    direction: AudioStreamDirection,
    devices: &[AudioDevice],
) -> Vec<ChoiceOption> {
    let current_id = state.audio.stream_route(stream_id).direct_device_id();
    let labels: Vec<String> = devices.iter().map(device_display_label).collect();
    devices
        .iter()
        .enumerate()
        .map(|(idx, dev)| {
            let duplicate = labels
                .iter()
                .enumerate()
                .any(|(i, other)| i != idx && other.eq_ignore_ascii_case(&labels[idx]));
            let label = device_option_label(dev, duplicate);
            let target_id = dev.id;
            ChoiceOption::new(label, current_id == Some(target_id), move |s, _| {
                s.audio_move_stream(AudioMoveIntent {
                    stream_id,
                    direction,
                    target_device_id: target_id,
                });
            })
        })
        .collect()
}

fn stream_volume_cell(
    state: &SettingsState,
    stream: &AudioStream,
    layout: AudioLayout,
    backdrop: Option<Color>,
) -> El {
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
            track_width: layout.slider_width.min(130.0),
            readout_width: AUDIO_READOUT_WIDTH,
            gap: AUDIO_CONTROL_GAP,
            mark_value: Some(100.0),
            snap_to_mark: true,
            backdrop,
        },
        move |s, val, _| {
            s.audio_set_stream_volume(stream_id, clamp_volume(val / 100.0));
        },
    );
    row()
        .w(228.0)
        .gap(8.0)
        .items_center()
        .justify_between()
        .child(mute_btn)
        .child(slider)
}
