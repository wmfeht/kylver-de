// SPDX-License-Identifier: MIT

use kylver_services::{
    DEFAULT_CLIPBOARD_DECODE_MAX_PX, DEFAULT_CLIPBOARD_MAX_VISIBLE, DEFAULT_EMOJI_COLUMNS,
    DEFAULT_EMOJI_MAX_RECENTS, MAX_CLIPBOARD_DECODE_MAX_PX, MAX_CLIPBOARD_MAX_VISIBLE,
    MAX_EMOJI_COLUMNS, MAX_EMOJI_MAX_RECENTS, MIN_CLIPBOARD_DECODE_MAX_PX,
    MIN_CLIPBOARD_MAX_VISIBLE, MIN_EMOJI_COLUMNS, MIN_EMOJI_MAX_RECENTS,
};
use rune::El;

use crate::controls::{Range, group_card, keyed_slider_control, option_row};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult};
use crate::state::{SettingsPage, SettingsState};

const CLIPBOARD_MAX_VISIBLE_META: SearchMeta = SearchMeta::new(
    "input-clipboard-max-visible",
    "Maximum visible entries",
    "Maximum number of clipboard history entries rendered in the modal window.",
    "clipboard history max visible entries limit count",
);
const CLIPBOARD_DECODE_PX_META: SearchMeta = SearchMeta::new(
    "input-clipboard-decode-max-px",
    "Preview decode size",
    "Maximum pixel dimension used when decoding image previews in the detail pane.",
    "clipboard history preview decode size image thumbnail px",
);
const EMOJI_COLUMNS_META: SearchMeta = SearchMeta::new(
    "input-emoji-columns",
    "Grid columns",
    "Number of emoji columns displayed per row in the picker grid.",
    "emoji picker grid columns layout",
);
const EMOJI_MAX_RECENTS_META: SearchMeta = SearchMeta::new(
    "input-emoji-max-recents",
    "Recent history size",
    "Maximum number of recently used emojis remembered across sessions.",
    "emoji picker recent history size max recents",
);

const METAS: &[SearchMeta] = &[
    CLIPBOARD_MAX_VISIBLE_META,
    CLIPBOARD_DECODE_PX_META,
    EMOJI_COLUMNS_META,
    EMOJI_MAX_RECENTS_META,
];

#[must_use]
pub(super) fn matches_query(query: &SearchQuery) -> bool {
    METAS.iter().any(|meta| meta.matches(query))
}

pub(super) fn push_search_hits(
    state: &SettingsState,
    query: &SearchQuery,
    hits: &mut Vec<SearchResult>,
) {
    let clip = &state.shell_config.clipboard;
    let emoji = &state.shell_config.emoji;
    let items = [
        (
            CLIPBOARD_MAX_VISIBLE_META,
            "Input \u{00B7} Clipboard History",
            clip.max_visible.to_string(),
            "input-clipboard-max-visible-slider",
        ),
        (
            CLIPBOARD_DECODE_PX_META,
            "Input \u{00B7} Clipboard History",
            format!("{} px", clip.decode_max_px),
            "input-clipboard-decode-max-px-slider",
        ),
        (
            EMOJI_COLUMNS_META,
            "Input \u{00B7} Emoji Picker",
            emoji.columns.to_string(),
            "input-emoji-columns-slider",
        ),
        (
            EMOJI_MAX_RECENTS_META,
            "Input \u{00B7} Emoji Picker",
            emoji.max_recents.to_string(),
            "input-emoji-max-recents-slider",
        ),
    ];
    for (meta, dest, current_value, focus_key) in items {
        if meta.matches(query) {
            hits.push(SearchResult::from_spec(HitSpec {
                id: meta.id.to_owned(),
                page: SettingsPage::Input,
                destination: dest.into(),
                title: meta.label.to_owned(),
                current_value,
                scroll_key: format!("settings-row-{}", meta.id),
                focus_key: focus_key.to_owned(),
            }));
        }
    }
}

pub(super) fn clipboard_section(state: &SettingsState, query: &SearchQuery) -> Option<El> {
    let look = &state.look;
    let cfg = &state.shell_config.clipboard;
    let mut rows = Vec::new();
    if CLIPBOARD_MAX_VISIBLE_META.matches(query) {
        let value = cfg.max_visible;
        let control = keyed_slider_control(
            state,
            look,
            CLIPBOARD_MAX_VISIBLE_META.id.to_owned(),
            CLIPBOARD_MAX_VISIBLE_META.label.to_owned(),
            f64::from(value),
            Range::new(
                f64::from(MIN_CLIPBOARD_MAX_VISIBLE),
                f64::from(MAX_CLIPBOARD_MAX_VISIBLE),
                10.0,
            )
            .page(20.0),
            "",
            |s, val, _| {
                let next = (val.round() as u32)
                    .clamp(MIN_CLIPBOARD_MAX_VISIBLE, MAX_CLIPBOARD_MAX_VISIBLE);
                s.update_shell_config(|c| c.clipboard.max_visible = next);
            },
        );
        rows.push(Some(option_row(
            look,
            CLIPBOARD_MAX_VISIBLE_META
                .row_spec()
                .overridden(value != DEFAULT_CLIPBOARD_MAX_VISIBLE),
            control,
        )));
    }
    if CLIPBOARD_DECODE_PX_META.matches(query) {
        let value = cfg.decode_max_px;
        let control = keyed_slider_control(
            state,
            look,
            CLIPBOARD_DECODE_PX_META.id.to_owned(),
            CLIPBOARD_DECODE_PX_META.label.to_owned(),
            f64::from(value),
            Range::new(
                f64::from(MIN_CLIPBOARD_DECODE_MAX_PX),
                f64::from(MAX_CLIPBOARD_DECODE_MAX_PX),
                32.0,
            )
            .page(64.0),
            " px",
            |s, val, _| {
                let next = (val.round() as u32)
                    .clamp(MIN_CLIPBOARD_DECODE_MAX_PX, MAX_CLIPBOARD_DECODE_MAX_PX);
                s.update_shell_config(|c| c.clipboard.decode_max_px = next);
            },
        );
        rows.push(Some(option_row(
            look,
            CLIPBOARD_DECODE_PX_META
                .row_spec()
                .overridden(value != DEFAULT_CLIPBOARD_DECODE_MAX_PX),
            control,
        )));
    }
    group_card(look, rows)
}

pub(super) fn emoji_section(state: &SettingsState, query: &SearchQuery) -> Option<El> {
    let look = &state.look;
    let cfg = &state.shell_config.emoji;
    let mut rows = Vec::new();
    if EMOJI_COLUMNS_META.matches(query) {
        let value = cfg.columns;
        let control = keyed_slider_control(
            state,
            look,
            EMOJI_COLUMNS_META.id.to_owned(),
            EMOJI_COLUMNS_META.label.to_owned(),
            f64::from(value),
            Range::new(
                f64::from(MIN_EMOJI_COLUMNS),
                f64::from(MAX_EMOJI_COLUMNS),
                1.0,
            )
            .page(2.0),
            "",
            |s, val, _| {
                let next = (val.round() as u32).clamp(MIN_EMOJI_COLUMNS, MAX_EMOJI_COLUMNS);
                s.update_shell_config(|c| c.emoji.columns = next);
            },
        );
        rows.push(Some(option_row(
            look,
            EMOJI_COLUMNS_META
                .row_spec()
                .overridden(value != DEFAULT_EMOJI_COLUMNS),
            control,
        )));
    }
    if EMOJI_MAX_RECENTS_META.matches(query) {
        let value = cfg.max_recents;
        let control = keyed_slider_control(
            state,
            look,
            EMOJI_MAX_RECENTS_META.id.to_owned(),
            EMOJI_MAX_RECENTS_META.label.to_owned(),
            f64::from(value),
            Range::new(
                f64::from(MIN_EMOJI_MAX_RECENTS),
                f64::from(MAX_EMOJI_MAX_RECENTS),
                4.0,
            )
            .page(8.0),
            "",
            |s, val, _| {
                let next = (val.round() as u32).clamp(MIN_EMOJI_MAX_RECENTS, MAX_EMOJI_MAX_RECENTS);
                s.update_shell_config(|c| c.emoji.max_recents = next);
            },
        );
        rows.push(Some(option_row(
            look,
            EMOJI_MAX_RECENTS_META
                .row_spec()
                .overridden(value != DEFAULT_EMOJI_MAX_RECENTS),
            control,
        )));
    }
    group_card(look, rows)
}
