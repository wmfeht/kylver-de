// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::fcitx5::is_ime_name;
use rune::{El, col, el, row, text};

use super::keyboard::{parse_xkb_layouts, xkb_layout_name};
use super::muted_readable_ink;
use crate::controls::{
    card_surface, panel_border, readable_body_ink, row_desc_font, row_title_font,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const CURRENT_INPUT_META: SearchMeta = SearchMeta::new(
    "input-current",
    "Current Input",
    "Active input method and underlying XKB keyboard layout.",
    "current input method active underlying xkb layout ime fcitx5",
);

pub(super) fn format_input_method_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "mozc" => "Mozc".to_owned(),
        "anthy" => "Anthy".to_owned(),
        "kkc" => "KKC".to_owned(),
        "skk" => "SKK".to_owned(),
        "hangul" => "Hangul".to_owned(),
        "pinyin" => "Pinyin".to_owned(),
        "libpinyin" => "LibPinyin".to_owned(),
        "rime" => "Rime".to_owned(),
        "shuangpin" => "Shuangpin".to_owned(),
        "wubi" | "wbx" => "Wubi".to_owned(),
        "chewing" => "Chewing".to_owned(),
        "bopomofo" => "Bopomofo".to_owned(),
        "cangjie5" => "Cangjie5".to_owned(),
        "cangjie" => "Cangjie".to_owned(),
        "cangjie3" => "Cangjie3".to_owned(),
        "quick5" => "Quick5".to_owned(),
        "quick3" => "Quick3".to_owned(),
        _ => trimmed.to_owned(),
    }
}

pub(super) fn distinct_input_method(raw: Option<&str>) -> Option<String> {
    raw.filter(|name| is_ime_name(name))
        .map(format_input_method_name)
        .filter(|name| !name.is_empty())
}

pub(super) fn format_xkb_layout_summary(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return "us".to_owned();
    }
    let lower = trimmed.to_ascii_lowercase();
    let name = xkb_layout_name(&lower);
    let paren_code = format!("({lower})");
    if name.eq_ignore_ascii_case(&lower) || name.to_ascii_lowercase().contains(&paren_code) {
        name.to_owned()
    } else {
        format!("{name} ({lower})")
    }
}

pub(super) fn active_layout_slot_index(total_slots: usize, raw_index: u32) -> usize {
    if total_slots == 0 {
        return 0;
    }
    (raw_index as usize).min(total_slots - 1)
}

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || CURRENT_INPUT_META.matches(query) {
        return true;
    }
    if let Some(im_raw) = state.input_config.active_input_method.as_deref() {
        let im_label = format_input_method_name(im_raw);
        if query.matches_fields(&[im_raw, &im_label]) {
            return true;
        }
    }
    let kb = &state.input_config.config.keyboard;
    let slots = parse_xkb_layouts(&kb.layout, &kb.variant);
    let active_idx = active_layout_slot_index(slots.len(), state.input_config.active_layout_index);
    let summary = format_xkb_layout_summary(&slots[active_idx].code);
    query.matches_text(&summary)
}

struct SummarySpec<'a> {
    key: &'static str,
    icon: IconName,
    title: String,
    subtitle: &'a str,
}

fn summary_block(look: &KylverLook, spec: SummarySpec<'_>) -> El {
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    let title_ink = readable_body_ink(look, card_bg, card_bg, c.text_strong);
    let sub_ink = muted_readable_ink(look, card_bg, c.text_muted);

    row()
        .key(spec.key)
        .min_w(0.0)
        .gap(look.space.md)
        .items_center()
        .child(look.icon_el(spec.icon, 18.0, c.icon_accent))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(spec.title)
                        .font(row_title_font(look))
                        .color(title_ink)
                        .wrap(),
                )
                .child(
                    text(spec.subtitle)
                        .font(row_desc_font(look))
                        .color(sub_ink)
                        .wrap(),
                ),
        )
}

fn dual_summary_layout(im_block: El, xkb_block: El, border: rune::Color, compact: bool) -> El {
    if compact {
        col()
            .w_full()
            .min_w(0.0)
            .child(im_block.w_full().px(18.0).py(14.0))
            .child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], border)
                    .child(xkb_block.w_full().px(18.0).py(14.0)),
            )
    } else {
        row()
            .w_full()
            .min_w(0.0)
            .items_stretch()
            .py(16.0)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .flex_basis(0.0)
                    .justify_center()
                    .child(im_block.w_full().px(18.0)),
            )
            .child(el().w(1.0).fill(border).a11y_hidden())
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .flex_basis(0.0)
                    .justify_center()
                    .child(xkb_block.w_full().px(18.0)),
            )
    }
}

pub(super) fn current_input_card(state: &SettingsState, compact: bool) -> El {
    let look = &state.look;
    let border = panel_border(look);
    let kb = &state.input_config.config.keyboard;
    let slots = parse_xkb_layouts(&kb.layout, &kb.variant);
    let active_idx = active_layout_slot_index(slots.len(), state.input_config.active_layout_index);
    let xkb_summary = format_xkb_layout_summary(&slots[active_idx].code);
    let card_base = col()
        .key("input-current-card")
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, border);

    let Some(im_name) = distinct_input_method(state.input_config.active_input_method.as_deref())
    else {
        let single = summary_block(
            look,
            SummarySpec {
                key: "input-current-single",
                icon: IconName::Keyboard,
                title: xkb_summary,
                subtitle: "Active keyboard layout",
            },
        );
        return card_base.child(single.w_full().px(18.0).py(16.0));
    };

    let im_block = summary_block(
        look,
        SummarySpec {
            key: "input-current-im",
            icon: IconName::Globe,
            title: im_name,
            subtitle: "Active input method",
        },
    );
    let xkb_block = summary_block(
        look,
        SummarySpec {
            key: "input-current-xkb",
            icon: IconName::Keyboard,
            title: xkb_summary,
            subtitle: "Underlying XKB layout",
        },
    );
    card_base.child(dual_summary_layout(im_block, xkb_block, border, compact))
}

#[cfg(test)]
mod tests {
    use super::format_xkb_layout_summary;

    #[test]
    fn xkb_layout_summary_omits_duplicate_parenthetical_code() {
        assert_eq!(format_xkb_layout_summary("us"), "English (US)");
        assert_eq!(format_xkb_layout_summary("US"), "English (US)");
        assert_eq!(format_xkb_layout_summary("  us  "), "English (US)");
        assert_eq!(format_xkb_layout_summary("de"), "German (de)");
        assert_eq!(format_xkb_layout_summary("fr"), "French (fr)");
        assert_eq!(format_xkb_layout_summary("gb"), "English (UK) (gb)");
        assert_eq!(format_xkb_layout_summary(""), "us");
        assert_eq!(format_xkb_layout_summary("XX"), "xx");
    }
}
