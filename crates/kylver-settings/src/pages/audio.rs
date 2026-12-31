// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_services::SystemBellMode;
use rune::{Cursor, El, col, row, text};

use crate::controls::{
    BadgeTone, DISABLED_OPACITY, PickHandler, SegmentChoice, action_button, badge_pill,
    control_border, group_card, option_row, readable_body_ink, row_desc_font, row_title_font,
    section_heading, segmented_toggles, shell_disabled_banner, small_medium_font,
};
use crate::pages::linked::{self, trailing_icon_link_button};
use crate::search::SearchQuery;
use crate::state::{AudioViewMode, SettingRowLink, SettingsPage, SettingsState};

mod cables;
mod controls;
mod devices;
mod graph;
mod list;
mod model;
mod search;
mod summary;

pub use search::{SEARCH_KEYWORDS, matches_query, matches_search, search_hits};

use self::controls::{
    AUDIO_CONTROL_GAP, AudioLayout, AudioRowSpec, audio_row, plain_status_label, warning_ink,
};
pub(crate) use self::model::app_order_keys;
use self::model::{AppRoutingEntry, build_ordered_app_entries};
use self::search::{NOTIFICATION_SOUND_META, SYSTEM_BELL_META, UNAVAILABLE_META};

const SYSTEM_BELL_OPTIONS: &[(&str, SystemBellMode)] = &[
    ("Sound", SystemBellMode::Sound),
    ("Visual", SystemBellMode::Visual),
    ("Both", SystemBellMode::Both),
    ("Off", SystemBellMode::Off),
];

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    build_with_layout(state, menu_layer, false, f32::INFINITY)
}

#[must_use]
pub fn build_with_layout(
    state: &SettingsState,
    menu_layer: &mut Vec<El>,
    compact: bool,
    content_width: f32,
) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    let layout = AudioLayout::for_viewport(compact, content_width);

    if !query.is_empty() && !matches_query(state, &query) {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut first = true;

    if state.audio.available {
        if let Some(msg) = state.shell_disabled_message() {
            out.push(shell_disabled_banner(
                look,
                "audio-shell-disabled-banner",
                msg,
            ));
        }
        out.extend(build_available_routing_sections(
            state,
            menu_layer,
            layout,
            content_width,
        ));
        first = false;
    } else if let Some(msg) = state.shell_disabled_message() {
        if query.is_empty() || UNAVAILABLE_META.matches(&query) {
            out.push(section_heading(look, "AUDIO SERVICE", first).key("audio-heading-service"));
            first = false;
            out.push(shell_disabled_banner(
                look,
                "audio-shell-disabled-banner",
                msg,
            ));
        }
    } else if let Some(card) = unavailable_section(look, &query) {
        out.push(section_heading(look, "AUDIO SERVICE", first).key("audio-heading-service"));
        first = false;
        out.push(card.key("audio-card-service"));
    }

    if let Some(card) = system_sounds_section(state, look, &query, layout) {
        out.push(section_heading(look, "SYSTEM SOUNDS", first).key("audio-heading-system"));
        out.push(card.key("audio-card-system"));
    }

    out
}

fn build_available_routing_sections(
    state: &SettingsState,
    menu_layer: &mut Vec<El>,
    layout: AudioLayout,
    content_width: f32,
) -> Vec<El> {
    let mut out = Vec::new();
    let entries = build_ordered_app_entries(&state.audio, &state.audio_routing.order);
    let safe_width = if content_width.is_finite() {
        content_width
    } else {
        1024.0
    };
    let routing_capable =
        state.audio.routing.capabilities.stream_routing || state.audio.routing.has_link_topology;
    let active_view =
        state
            .audio_routing
            .effective_view(safe_width, entries.len(), routing_capable);
    let selected = resolve_selected_entry(state, &entries);

    out.push(routing_header(state, active_view, &entries, safe_width));

    if !state.audio.routing.capabilities.stream_routing
        && let Some(reason) = &state.audio.routing.capabilities.unavailable_reason
    {
        out.push(routing_limitation_banner(&state.look, reason));
    }

    match active_view {
        AudioViewMode::Graph => {
            out.push(graph::build_graph_view(state, &entries, selected));
            out.push(summary::summary_footer(state, &entries, selected));
        }
        AudioViewMode::List => {
            out.extend(list::build_list_view(state, &entries, menu_layer, layout));
            if !entries.is_empty() {
                out.push(summary::summary_footer(state, &entries, selected));
            }
        }
        AudioViewMode::Devices => {
            out.extend(devices::build_devices_view(state));
        }
    }
    out
}

pub(in crate::pages::audio) fn resolve_selected_entry<'a>(
    state: &SettingsState,
    entries: &'a [AppRoutingEntry<'a>],
) -> Option<&'a AppRoutingEntry<'a>> {
    if let Some(id) = state.audio_routing.selected_entry_id.as_deref()
        && let Some(found) = entries.iter().find(|e| e.entry_id == id)
    {
        return Some(found);
    }
    None
}

fn routing_header(
    state: &SettingsState,
    active_view: AudioViewMode,
    entries: &[AppRoutingEntry<'_>],
    content_width: f32,
) -> El {
    let look = &state.look;
    let (title, subtitle) = match active_view {
        AudioViewMode::Graph if entries.is_empty() => (
            "Application routing",
            "You can still adjust devices and test your speakers.",
        ),
        AudioViewMode::Graph => (
            "Application routing",
            "Select an app, then choose its input or output.",
        ),
        AudioViewMode::List => ("Application routing", "Choose a device for each stream."),
        AudioViewMode::Devices => (
            "Audio devices",
            "Choose default devices for apps without a saved route.",
        ),
    };
    let graph_fits = content_width >= crate::state::GRAPH_MIN_CONTENT_WIDTH;
    let switcher = view_switcher(look, active_view, graph_fits);

    row()
        .key("audio-routing-header")
        .w_full()
        .pb(12.0)
        .items_center()
        .justify_between()
        .gap(16.0)
        .flex_wrap()
        .child(
            col()
                .grow(1.0)
                .min_w(180.0)
                .gap(2.0)
                .child(
                    text(title)
                        .font(row_title_font(look))
                        .color(look.kit.c.text_base),
                )
                .child(
                    text(subtitle)
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted),
                ),
        )
        .child(switcher)
}

struct SwitcherTab {
    key: &'static str,
    label: &'static str,
    mode: AudioViewMode,
    active: bool,
    disabled: bool,
}

fn switcher_btn(look: &KylverLook, tab: SwitcherTab) -> El {
    let c = &look.kit.c;
    let (fill, border, ink, hover) = if tab.disabled {
        (
            c.surface_disabled,
            c.border_disabled,
            c.text_muted,
            c.surface_disabled,
        )
    } else if tab.active {
        let on_accent = readable_body_ink(look, c.bg_base, c.bg_accent, c.text_strong);
        (c.bg_accent, c.bg_accent, on_accent, c.bg_accent)
    } else {
        (look.fill.muted, control_border(look), c.text_base, c.hover)
    };
    let mode = tab.mode;
    let btn = row()
        .key(tab.key)
        .role("button")
        .label(tab.label)
        .checked(tab.active)
        .min_h(30.0)
        .px(12.0)
        .py(5.0)
        .center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(!tab.disabled)
        .disabled(tab.disabled)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(
            text(tab.label)
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        );
    if tab.disabled {
        btn.layer_opacity(DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(hover)
            .press(c.pressed)
            .press_on_return()
            .on_press(move |s: &mut SettingsState| s.audio_select_view(mode))
    }
}

fn view_switcher(look: &KylverLook, active: AudioViewMode, graph_fits: bool) -> El {
    row()
        .key("audio-view-switcher")
        .gap(6.0)
        .items_center()
        .child(switcher_btn(
            look,
            SwitcherTab {
                key: "audio-view-graph",
                label: "Graph",
                mode: AudioViewMode::Graph,
                active: active == AudioViewMode::Graph,
                disabled: !graph_fits,
            },
        ))
        .child(switcher_btn(
            look,
            SwitcherTab {
                key: "audio-view-list",
                label: "List",
                mode: AudioViewMode::List,
                active: active == AudioViewMode::List,
                disabled: false,
            },
        ))
        .child(switcher_btn(
            look,
            SwitcherTab {
                key: "audio-view-devices",
                label: "Devices",
                mode: AudioViewMode::Devices,
                active: active == AudioViewMode::Devices,
                disabled: false,
            },
        ))
}

fn routing_limitation_banner(look: &KylverLook, reason: &str) -> El {
    group_card(
        look,
        vec![Some(
            row()
                .key("audio-routing-limitation")
                .w_full()
                .px(16.0)
                .py(10.0)
                .gap(10.0)
                .items_center()
                .child(badge_pill(look, "Read-only routing", BadgeTone::Muted))
                .child(
                    text(reason.to_owned())
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted)
                        .wrap(),
                ),
        )],
    )
    .unwrap_or_else(rune::el)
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

fn notification_chime_row(state: &SettingsState, look: &KylverLook, layout: AudioLayout) -> El {
    let (label, tone) = linked::notification_chime_effective(state);
    let description = if state.shell_config.notifications.sound_enabled
        && state.diagnostics.notifications_status.dnd
    {
        "Do Not Disturb is active."
    } else {
        ""
    };
    let status_color = match tone {
        BadgeTone::Accent => look.kit.c.text_accent,
        BadgeTone::Warning => warning_ink(look),
        _ => look.kit.c.text_muted,
    };
    let target = SettingRowLink {
        page: SettingsPage::Notifications,
        scroll_key: "settings-row-notifications-sound-enabled",
        focus_key: "settings-switch-notifications-sound-enabled",
    };
    let control = row()
        .gap(AUDIO_CONTROL_GAP)
        .flex_wrap()
        .max_w_full()
        .items_center()
        .child(plain_status_label(look, label, status_color))
        .child(trailing_icon_link_button(
            look,
            "audio-open-notification-sound".to_owned(),
            "Open in Notifications",
            move |s, tx| s.open_setting_row(target, tx),
        ));
    audio_row(
        look,
        AudioRowSpec {
            key: NOTIFICATION_SOUND_META.id,
            title: NOTIFICATION_SOUND_META.label.to_owned(),
            description,
            leading_icon: None,
            title_color: None,
            disabled: false,
            compact: layout.compact,
        },
        control,
    )
}

fn system_sounds_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    layout: AudioLayout,
) -> Option<El> {
    let mut rows: Vec<Option<El>> = Vec::new();
    if NOTIFICATION_SOUND_META.matches(query) {
        rows.push(Some(notification_chime_row(state, look, layout)));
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

#[cfg(test)]
mod tests;
