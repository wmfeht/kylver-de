// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_tokens::{
    AccelProfile, ClickMethod, DEFAULT_ACCEL_SPEED, DEFAULT_CURSOR_SIZE, DEFAULT_REPEAT_DELAY_MS,
    DEFAULT_REPEAT_RATE, InputConfig, KeyboardConfig, ScrollMethod,
};
use rune::{Color, El, Tx, col, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, Range, RowSpec,
    action_button, badge_pill, body_font, card_surface, choice_menu, focus_parent_if_collapsed,
    group_card, keyed_slider_control, mix_srgb, option_row, readable_body_ink, row_desc_font,
    row_title_font, section_heading, segmented_toggles, segmented_toggles_owned, switch_control,
    switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
use crate::state::{SettingsPage, SettingsState};

mod current_input;
mod keyboard;
mod pickers;
pub(crate) use keyboard::replace_xkb_option_group;
pub const SEARCH_KEYWORDS: &str = "input keyboard layouts xkb variant caps lock escape ctrl swap layout switch shortcut compose repeat delay rate ms hz mouse pointer acceleration speed flat adaptive natural scroll natural scrolling left handed middle click emulation touchpad tap drag clickfinger button areas scroll two-finger edge dwt disable while typing cursor theme size px clipboard history maximum visible entries preview decode size emoji picker grid columns recent history size reset input.toml";

const CURSOR_SIZE_STOPS: &[u32] = &[16, 20, 24, 32, 48];

const MOUSE_SPEED_META: SearchMeta = SearchMeta::new(
    "input-mouse-accel-speed",
    "Pointer Acceleration Speed",
    "Adjust external mouse pointer speed from -1.00 (slowest) to +1.00 (fastest), snapping at 0.00.",
    "input mouse pointer acceleration speed sensitivity",
);
const MOUSE_PROFILE_META: SearchMeta = SearchMeta::new(
    "input-mouse-accel-profile",
    "Pointer Acceleration Profile",
    "Adaptive or flat raw linear acceleration profile.",
    "input mouse pointer acceleration profile adaptive flat raw linear",
);
const MOUSE_NATURAL_META: SearchMeta = SearchMeta::new(
    "input-mouse-natural-scroll",
    "Natural Scrolling",
    "Invert mouse wheel scrolling so content moves in the same direction as the wheel.",
    "input mouse natural scroll natural scrolling invert wheel",
);
const MOUSE_LEFT_HANDED_META: SearchMeta = SearchMeta::new(
    "input-mouse-left-handed",
    "Left-Handed Mode",
    "Swap primary left and secondary right mouse buttons.",
    "input mouse left handed mode swap primary buttons",
);
const MOUSE_MIDDLE_META: SearchMeta = SearchMeta::new(
    "input-mouse-middle-emulation",
    "Middle Click Emulation",
    "Press left and right buttons simultaneously to trigger a middle click.",
    "input mouse middle click emulation button",
);
const TOUCHPAD_TAP_META: SearchMeta = SearchMeta::new(
    "input-touchpad-tap",
    "Tap-to-Click",
    "Tap with one, two or three fingers to click.",
    "input touchpad tap to click",
);
const TOUCHPAD_DRAG_META: SearchMeta = SearchMeta::new(
    "input-touchpad-drag",
    "Tap-and-Drag",
    "Turn on Tap-to-Click to drag with a double-tap and hold.",
    "input touchpad tap and drag gesture",
);
const TOUCHPAD_NATURAL_META: SearchMeta = SearchMeta::new(
    "input-touchpad-natural-scroll",
    "Natural scrolling",
    "Content moves in the same direction as your fingers.",
    "input touchpad natural scroll natural scrolling invert",
);
const TOUCHPAD_CLICK_META: SearchMeta = SearchMeta::new(
    "input-touchpad-click-method",
    "Click method",
    "Choose clickfinger or button areas for clickpad clicks.",
    "input touchpad click method clickfinger button areas clickpad",
);
const TOUCHPAD_SCROLL_META: SearchMeta = SearchMeta::new(
    "input-touchpad-scroll-method",
    "Scroll Method",
    "Choose between two-finger drag scrolling or single-finger right-edge scrolling.",
    "input touchpad scroll method two-finger edge",
);
const TOUCHPAD_DWT_META: SearchMeta = SearchMeta::new(
    "input-touchpad-dwt",
    "Disable While Typing",
    "Temporarily ignore accidental touchpad input while typing on the keyboard.",
    "input touchpad dwt disable while typing palm rejection",
);
const TOUCHPAD_SPEED_META: SearchMeta = SearchMeta::new(
    "input-touchpad-accel-speed",
    "Touchpad Speed",
    "Adjust touchpad pointer speed from -1.00 to +1.00, snapping at 0.00.",
    "input touchpad speed pointer acceleration sensitivity",
);
const CURSOR_THEME_META: SearchMeta = SearchMeta::new(
    "input-cursor-theme",
    "Cursor Theme",
    "Xcursor pointer theme and icon style.",
    "input cursor theme xcursor pointer icon",
);
const CURSOR_SIZE_META: SearchMeta = SearchMeta::new(
    "input-cursor-size",
    "Cursor Size",
    "Cursor pointer scale in pixels.",
    "input cursor size px pixels pointer scale",
);
const INPUT_FOOTER_META: SearchMeta = SearchMeta::new(
    "input-footer",
    "Reset input defaults",
    "Reset input.toml defaults or open input.toml in editor.",
    "input reset defaults restore edit input.toml config file editor",
);

const STATIC_METAS: &[SearchMeta] = &[
    MOUSE_SPEED_META,
    MOUSE_PROFILE_META,
    MOUSE_NATURAL_META,
    MOUSE_LEFT_HANDED_META,
    MOUSE_MIDDLE_META,
    TOUCHPAD_TAP_META,
    TOUCHPAD_DRAG_META,
    TOUCHPAD_NATURAL_META,
    TOUCHPAD_CLICK_META,
    TOUCHPAD_SCROLL_META,
    TOUCHPAD_DWT_META,
    TOUCHPAD_SPEED_META,
    CURSOR_THEME_META,
    CURSOR_SIZE_META,
    INPUT_FOOTER_META,
];

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || keyboard::matches_query(state, query) {
        return true;
    }
    if STATIC_METAS.iter().any(|meta| meta.matches(query)) || pickers::matches_query(query) {
        return true;
    }
    dynamic_matches(state, query)
}

fn dynamic_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    mouse_dynamic_matches(state, query)
        || touchpad_dynamic_matches(state, query)
        || keyboard::keyboard_dynamic_matches(state, query)
        || cursor_dynamic_matches(state, query)
}

fn mouse_dynamic_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state.input_config.connected_devices.iter().any(|d| {
        (d.kind.eq_ignore_ascii_case("pointer") || d.kind.eq_ignore_ascii_case("mouse"))
            && query.matches_fields(&[&d.name, &d.kind])
    })
}

fn touchpad_dynamic_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state.input_config.connected_devices.iter().any(|d| {
        d.kind.eq_ignore_ascii_case("touchpad") && query.matches_fields(&[&d.name, &d.kind])
    })
}

fn cursor_dynamic_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    let cfg = &state.input_config.config;
    cfg.cursor
        .theme
        .as_deref()
        .is_some_and(|t| query.matches_text(t))
        || state
            .input_config
            .available_cursor_themes
            .iter()
            .any(|t| query.matches_text(t))
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    build_with_layout(state, menu_layer, state.nav.rail.compact)
}

#[must_use]
pub fn build_with_layout(
    state: &SettingsState,
    menu_layer: &mut Vec<El>,
    compact: bool,
) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let mut first = true;

    if current_input::matches_query(state, &query) {
        out.push(section_heading(look, "CURRENT INPUT", first));
        first = false;
        out.push(current_input::current_input_card(state, compact));
    }

    if let Some((header, card)) = keyboard::layouts_section(state, &query, first, menu_layer) {
        out.push(header);
        first = false;
        out.push(card);
    }

    if let Some(card) = touchpad_section(state, &query) {
        out.push(section_heading(look, "TOUCHPAD", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = keyboard::options_and_repeat_card(state, &query, menu_layer) {
        out.push(section_heading(look, "KEYBOARD OPTIONS & REPEAT", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = mouse_section(state, &query) {
        out.push(section_heading(look, "MOUSE", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = cursor_section(state, &query, menu_layer) {
        out.push(section_heading(look, "CURSOR", first));
        first = false;
        out.push(card);
    }

    push_picker_sections(state, &query, &mut out, &mut first);

    if INPUT_FOOTER_META.matches(&query) {
        out.push(footer(state));
    }
    out
}

fn push_picker_sections(
    state: &SettingsState,
    query: &SearchQuery,
    out: &mut Vec<El>,
    first: &mut bool,
) {
    let look = &state.look;
    for (title, section) in [
        (
            "CLIPBOARD HISTORY",
            pickers::clipboard_section(state, query),
        ),
        ("EMOJI PICKER", pickers::emoji_section(state, query)),
    ] {
        if let Some(card) = section {
            out.push(section_heading(look, title, *first));
            *first = false;
            out.push(card);
        }
    }
}

fn footer(state: &SettingsState) -> El {
    let look = &state.look;
    let is_default = state.input_config.config == InputConfig::default();
    row()
        .key("input-footer-actions")
        .w_full()
        .pt(look.space.lg)
        .gap(look.space.sm)
        .justify_end()
        .items_center()
        .child(action_button(
            look,
            "input-edit-toml".to_owned(),
            "Edit input.toml",
            Some(IconName::ExternalLink),
            false,
            false,
            |s, _| s.open_input_config_in_editor(),
        ))
        .child(action_button(
            look,
            "input-reset-defaults".to_owned(),
            "Reset Input Defaults",
            Some(IconName::Refresh),
            false,
            is_default,
            |s, _| s.reset_input_defaults(),
        ))
}

fn speed_row(
    state: &SettingsState,
    spec: RowSpec<'static>,
    speed: f64,
    set: fn(&mut InputConfig, f64),
) -> El {
    let look = &state.look;
    let control = keyed_slider_control(
        state,
        look,
        spec.key.to_owned(),
        spec.title.to_owned(),
        speed,
        Range::new(-1.0, 1.0, 0.05).page(0.25),
        "",
        move |s, val, _| {
            let speed = snap_zero_speed(val);
            s.update_input_config(|cfg| set(cfg, speed));
        },
    );
    option_row(
        look,
        spec.overridden((speed - DEFAULT_ACCEL_SPEED).abs() > 1e-4),
        control,
    )
}

fn input_switch(
    look: &KylverLook,
    spec: RowSpec<'_>,
    value: bool,
    set: fn(&mut InputConfig, bool),
) -> El {
    switch_row(look, spec, value, move |s, enabled, _| {
        s.update_input_config(|cfg| set(cfg, enabled))
    })
}

fn input_choice<T: Copy + Eq + 'static>(
    label: &'static str,
    current: T,
    value: T,
    set: fn(&mut InputConfig, T),
) -> crate::controls::SegmentChoice {
    (
        label,
        current == value,
        Rc::new(move |s, _| s.update_input_config(|cfg| set(cfg, value))),
    )
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    push_touchpad_tap_drag_hits(state, query, &mut hits);
    push_other_input_hits(state, query, &mut hits);
    pickers::push_search_hits(state, query, &mut hits);
    hits
}

fn push_touchpad_tap_drag_hits(
    state: &SettingsState,
    query: &SearchQuery,
    hits: &mut Vec<SearchResult>,
) {
    let device_match = touchpad_dynamic_matches(state, query);
    let tp = &state.input_config.config.touchpad;
    if device_match || TOUCHPAD_TAP_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: TOUCHPAD_TAP_META.id.to_owned(),
            page: SettingsPage::Input,
            destination: "Input \u{00B7} Touchpad".into(),
            title: TOUCHPAD_TAP_META.label.to_owned(),
            current_value: on_off(tp.tap).to_owned(),
            scroll_key: "settings-row-input-touchpad-tap".to_owned(),
            focus_key: "settings-switch-input-touchpad-tap".to_owned(),
        }));
    }
    if device_match || TOUCHPAD_DRAG_META.matches(query) {
        let value = if tp.tap {
            on_off(tp.tap_and_drag)
        } else {
            "Off (Blocked)"
        };
        hits.push(
            SearchResult::from_spec(HitSpec {
                id: "input-touchpad-tap-and-drag".to_owned(),
                page: SettingsPage::Input,
                destination: "Input \u{00B7} Touchpad".into(),
                title: TOUCHPAD_DRAG_META.label.to_owned(),
                current_value: value.to_owned(),
                scroll_key: "settings-row-input-touchpad-tap-and-drag".to_owned(),
                focus_key: "settings-switch-input-touchpad-tap-and-drag".to_owned(),
            })
            .with_parent(ParentDependency {
                label: "Tap-to-Click",
                satisfied: tp.tap,
                state_label: on_off(tp.tap).into(),
                reason: "Turn on Tap-to-Click to enable Tap-and-Drag.".into(),
                scroll_key: "settings-row-input-touchpad-tap".to_owned(),
                focus_key: "settings-switch-input-touchpad-tap".to_owned(),
            }),
        );
    }
}

fn input_hit(meta: SearchMeta, dest: &'static str, value: String, focus: &str) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::Input,
        destination: dest.into(),
        title: meta.label.to_owned(),
        current_value: value,
        scroll_key: format!("settings-row-{}", meta.id),
        focus_key: focus.to_owned(),
    })
}

fn cursor_size_focus_key(size_px: u32) -> String {
    let idx = CURSOR_SIZE_STOPS
        .iter()
        .position(|&s| s == size_px)
        .unwrap_or(0);
    format!("input-cursor-size-{idx}")
}

fn push_cursor_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    let cur = &state.input_config.config.cursor;
    if cursor_dynamic_matches(state, query) || CURSOR_THEME_META.matches(query) {
        let theme = cur
            .theme
            .clone()
            .unwrap_or_else(|| "System Default".to_owned());
        hits.push(input_hit(
            CURSOR_THEME_META,
            "Input \u{00B7} Cursor",
            theme,
            "settings-choice-input-cursor-theme-toggle",
        ));
    }
    if CURSOR_SIZE_META.matches(query) {
        let current_size = cur.size.unwrap_or(DEFAULT_CURSOR_SIZE);
        hits.push(input_hit(
            CURSOR_SIZE_META,
            "Input \u{00B7} Cursor",
            format!("{current_size} px"),
            &cursor_size_focus_key(current_size),
        ));
    }
}

fn push_other_input_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    let mouse_dev = mouse_dynamic_matches(state, query);
    let tp_dev = touchpad_dynamic_matches(state, query);
    let ptr = &state.input_config.config.pointer;
    let tp = &state.input_config.config.touchpad;
    let candidates = [
        (
            mouse_dev,
            MOUSE_SPEED_META,
            "Input \u{00B7} Mouse",
            format!("{:.2}", ptr.accel_speed),
            "input-mouse-accel-speed-slider",
        ),
        (
            mouse_dev,
            MOUSE_NATURAL_META,
            "Input \u{00B7} Mouse",
            on_off(ptr.natural_scroll).to_owned(),
            "settings-switch-input-mouse-natural-scroll",
        ),
        (
            tp_dev,
            TOUCHPAD_NATURAL_META,
            "Input \u{00B7} Touchpad",
            on_off(tp.natural_scroll).to_owned(),
            "settings-switch-input-touchpad-natural-scroll",
        ),
        (
            tp_dev,
            TOUCHPAD_DWT_META,
            "Input \u{00B7} Touchpad",
            on_off(tp.dwt).to_owned(),
            "settings-switch-input-touchpad-dwt",
        ),
        (
            tp_dev,
            TOUCHPAD_SPEED_META,
            "Input \u{00B7} Touchpad",
            format!("{:.2}", tp.accel_speed),
            "input-touchpad-accel-speed-slider",
        ),
    ];
    for (extra, meta, dest, value, focus) in candidates {
        if extra || meta.matches(query) {
            hits.push(input_hit(meta, dest, value, focus));
        }
    }
    push_cursor_hits(state, query, hits);
}

fn mouse_section(state: &SettingsState, query: &SearchQuery) -> Option<El> {
    let device_match = !query.is_empty() && mouse_dynamic_matches(state, query);
    let look = &state.look;
    let rows = vec![
        (device_match || MOUSE_SPEED_META.matches(query)).then(|| mouse_speed(state)),
        (device_match || MOUSE_PROFILE_META.matches(query)).then(|| mouse_profile(state)),
        (device_match || MOUSE_NATURAL_META.matches(query)).then(|| {
            let value = state.input_config.config.pointer.natural_scroll;
            input_switch(
                look,
                MOUSE_NATURAL_META.row_spec().overridden(value),
                value,
                |cfg, v| cfg.pointer.natural_scroll = v,
            )
        }),
        (device_match || MOUSE_LEFT_HANDED_META.matches(query)).then(|| {
            let value = state.input_config.config.pointer.left_handed;
            input_switch(
                look,
                MOUSE_LEFT_HANDED_META.row_spec().overridden(value),
                value,
                |cfg, v| cfg.pointer.left_handed = v,
            )
        }),
        (device_match || MOUSE_MIDDLE_META.matches(query)).then(|| {
            let value = state.input_config.config.pointer.middle_emulation;
            input_switch(
                look,
                MOUSE_MIDDLE_META.row_spec().overridden(value),
                value,
                |cfg, v| cfg.pointer.middle_emulation = v,
            )
        }),
    ];
    group_card(look, rows)
}

fn mouse_speed(state: &SettingsState) -> El {
    let spec = RowSpec::new(
        "input-mouse-accel-speed",
        "Pointer Acceleration Speed",
        "Adjust external mouse pointer speed from -1.00 (slowest) to +1.00 (fastest), snapping at 0.00.",
    );
    speed_row(
        state,
        spec,
        state.input_config.config.pointer.accel_speed,
        |cfg, v| cfg.pointer.accel_speed = v,
    )
}

fn mouse_profile(state: &SettingsState) -> El {
    let look = &state.look;
    let pointer = &state.input_config.config.pointer;
    let current = pointer.accel_profile;
    let set = |cfg: &mut InputConfig, v| cfg.pointer.accel_profile = v;
    let control = segmented_toggles(
        look,
        "input-mouse-accel-profile",
        vec![
            input_choice("Adaptive", current, AccelProfile::Adaptive, set),
            input_choice("Flat", current, AccelProfile::Flat, set),
        ],
    );
    option_row(
        look,
        RowSpec::new(
            "input-mouse-accel-profile",
            "Acceleration Profile",
            "Adaptive scales pointer speed with velocity; Flat applies 1:1 linear motion.",
        )
        .overridden(current != AccelProfile::Adaptive),
        control,
    )
}

const TOUCHPAD_METAS: &[SearchMeta] = &[
    TOUCHPAD_TAP_META,
    TOUCHPAD_DRAG_META,
    TOUCHPAD_NATURAL_META,
    TOUCHPAD_CLICK_META,
    TOUCHPAD_SCROLL_META,
    TOUCHPAD_DWT_META,
    TOUCHPAD_SPEED_META,
];

fn touchpad_section(state: &SettingsState, query: &SearchQuery) -> Option<El> {
    let device_match = !query.is_empty() && touchpad_dynamic_matches(state, query);
    let drag_matches = device_match || TOUCHPAD_DRAG_META.matches(query);
    let rows = TOUCHPAD_METAS
        .iter()
        .filter(|meta| {
            device_match || meta.matches(query) || (meta.id == TOUCHPAD_TAP_META.id && drag_matches)
        })
        .map(|meta| Some(build_touchpad_row(state, meta.id)))
        .collect();
    group_card(&state.look, rows)
}

fn build_touchpad_row(state: &SettingsState, id: &str) -> El {
    let look = &state.look;
    let tp = &state.input_config.config.touchpad;
    match id {
        "input-touchpad-tap" => {
            switch_row(look, TOUCHPAD_TAP_META.row_spec(), tp.tap, |s, on, tx| {
                s.update_input_config(|cfg| cfg.touchpad.tap = on);
                if !on {
                    let _ = focus_parent_if_collapsed(
                        tx,
                        "settings-switch-input-touchpad-tap",
                        &["settings-switch-input-touchpad-tap-and-drag"],
                    );
                }
            })
        }
        "input-touchpad-drag" => tap_drag(state),
        "input-touchpad-natural-scroll" => input_switch(
            look,
            TOUCHPAD_NATURAL_META.row_spec(),
            tp.natural_scroll,
            |cfg, v| cfg.touchpad.natural_scroll = v,
        ),
        "input-touchpad-click-method" => click_method(state),
        "input-touchpad-scroll-method" => scroll_method(state),
        "input-touchpad-dwt" => input_switch(
            look,
            TOUCHPAD_DWT_META.row_spec().overridden(!tp.dwt),
            tp.dwt,
            |cfg, v| cfg.touchpad.dwt = v,
        ),
        _ => touchpad_speed_row(state),
    }
}

fn touchpad_speed_row(state: &SettingsState) -> El {
    speed_row(
        state,
        TOUCHPAD_SPEED_META.row_spec(),
        state.input_config.config.touchpad.accel_speed,
        |cfg, v| cfg.touchpad.accel_speed = v,
    )
}

const MUTED_TARGET_CONTRAST: f32 = 4.75;

fn clamp_unit(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

fn composite_srgb_over(fg: Color, bg: Color) -> Color {
    let a = clamp_unit(fg.a, 1.0);
    let blend = |f: f32, b: f32| {
        let out_srgb = rune::color::srgb_encode(clamp_unit(f, 0.0)) * a
            + rune::color::srgb_encode(clamp_unit(b, 0.0)) * (1.0 - a);
        rune::color::srgb_decode(out_srgb)
    };
    Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

fn linear_contrast_ratio(a: Color, b: Color) -> f32 {
    let lum = |c: Color| {
        0.2126 * clamp_unit(c.r, 0.0)
            + 0.7152 * clamp_unit(c.g, 0.0)
            + 0.0722 * clamp_unit(c.b, 0.0)
    };
    let l1 = lum(a);
    let l2 = lum(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

pub(super) fn muted_readable_ink(look: &KylverLook, card_bg: Color, preferred: Color) -> Color {
    let c = &look.kit.c;
    let base_surface = look.transparency.opaque(c.bg_base);
    let surface = composite_srgb_over(card_bg, base_surface);
    let contrast_of = |fg: Color| linear_contrast_ratio(composite_srgb_over(fg, surface), surface);

    if contrast_of(preferred) >= MUTED_TARGET_CONTRAST {
        return preferred;
    }

    for step in 1..=255u8 {
        let t = f32::from(step) / 255.0;
        let candidate = mix_srgb(preferred, c.text_strong, t);
        if contrast_of(candidate) >= MUTED_TARGET_CONTRAST {
            return candidate;
        }
    }

    readable_body_ink(look, card_bg, card_bg, c.text_strong)
}

fn tap_drag(state: &SettingsState) -> El {
    let look = &state.look;
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    let tp = &state.input_config.config.touchpad;
    let disabled = !tp.tap;
    let description = if disabled {
        "Turn on Tap-to-Click to drag with a double-tap and hold."
    } else {
        "Double-tap and hold to drag windows, sliders, or selections."
    };
    let (title_ink, desc_ink) = if disabled {
        (
            muted_readable_ink(look, card_bg, mix_srgb(c.text_muted, c.text_base, 0.18)),
            muted_readable_ink(look, card_bg, c.text_muted),
        )
    } else {
        (
            readable_body_ink(look, card_bg, card_bg, c.text_base),
            muted_readable_ink(look, card_bg, c.text_muted),
        )
    };

    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(220.0)
        .gap(3.0)
        .child(
            text("Tap-and-Drag")
                .key("settings-row-title-input-touchpad-tap-and-drag")
                .font(row_title_font(look))
                .color(title_ink)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(description)
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );

    let toggle = switch_control(
        look,
        "settings-switch-input-touchpad-tap-and-drag".to_owned(),
        "Tap-and-Drag",
        tp.tap && tp.tap_and_drag,
        disabled,
        |s, enabled, _| {
            s.update_input_config(|cfg| cfg.touchpad.tap_and_drag = enabled);
        },
    );

    row()
        .key("settings-row-input-touchpad-tap-and-drag")
        .w_full()
        .min_w(0.0)
        .pl(36.0)
        .pr(18.0)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, look.space.xl)
        .items_center()
        .child(copy)
        .child(toggle)
}

fn click_method(state: &SettingsState) -> El {
    let look = &state.look;
    let tp = &state.input_config.config.touchpad;
    let current = tp.click_method;
    let set = |cfg: &mut InputConfig, v| cfg.touchpad.click_method = v;
    let control = segmented_toggles(
        look,
        "input-touchpad-click-method",
        vec![
            input_choice("Clickfinger", current, ClickMethod::Clickfinger, set),
            input_choice("Button Areas", current, ClickMethod::ButtonAreas, set),
        ],
    );
    option_row(
        look,
        RowSpec::new("input-touchpad-click-method", "Click method", ""),
        control,
    )
}

fn scroll_method(state: &SettingsState) -> El {
    let look = &state.look;
    let tp = &state.input_config.config.touchpad;
    let current = tp.scroll_method;
    let set = |cfg: &mut InputConfig, v| cfg.touchpad.scroll_method = v;
    let control = segmented_toggles(
        look,
        "input-touchpad-scroll-method",
        vec![
            input_choice("Two-Finger", current, ScrollMethod::TwoFinger, set),
            input_choice("Edge", current, ScrollMethod::Edge, set),
        ],
    );
    option_row(
        look,
        RowSpec::new(
            "input-touchpad-scroll-method",
            "Scroll Method",
            "Choose between two-finger drag scrolling or single-finger right-edge scrolling.",
        )
        .overridden(current != ScrollMethod::TwoFinger),
        control,
    )
}

fn cursor_section(
    state: &SettingsState,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let theme_dynamic = !query.is_empty() && cursor_dynamic_matches(state, query);
    let mut rows: Vec<Option<El>> = Vec::new();
    let look = &state.look;
    if theme_dynamic || CURSOR_THEME_META.matches(query) {
        rows.push(Some(cursor_theme(state, menu_layer)));
    }
    if CURSOR_SIZE_META.matches(query) {
        rows.push(Some(cursor_size(state)));
    }
    group_card(look, rows)
}

fn cursor_theme(state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let cursor = &state.input_config.config.cursor;
    let current_theme = cursor.theme.as_deref();
    let current_label = current_theme.unwrap_or("System Default").to_owned();
    let theme_names =
        collect_cursor_theme_names(&state.input_config.available_cursor_themes, current_theme);

    let mut options = Vec::with_capacity(theme_names.len() + 1);
    options.push(ChoiceOption::new(
        "System Default",
        current_theme.is_none(),
        |s, _| {
            s.update_input_config(|cfg| cfg.cursor.theme = None);
        },
    ));
    for name in theme_names {
        let selected = current_theme == Some(name.as_str());
        let target = name.clone();
        options.push(ChoiceOption::new(name, selected, move |s, _| {
            let chosen = target.clone();
            s.update_input_config(|cfg| cfg.cursor.theme = Some(chosen));
        }));
    }

    let picker = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("input-cursor-theme"),
            title: Cow::Borrowed("Cursor Theme"),
            current: current_label,
            disabled: false,
            options,
        },
        menu_layer,
    );
    option_row(
        look,
        RowSpec::new(
            "input-cursor-theme",
            "Cursor Theme",
            "Installed XCursor theme discovered from XDG icon directories.",
        )
        .overridden(current_theme.is_some()),
        picker,
    )
}

fn cursor_size(state: &SettingsState) -> El {
    let look = &state.look;
    let cursor = &state.input_config.config.cursor;
    let current_size = cursor.size.unwrap_or(DEFAULT_CURSOR_SIZE);
    let choices: Vec<OwnedSegmentChoice> = CURSOR_SIZE_STOPS
        .iter()
        .map(|&size| {
            (
                format!("{size} px"),
                current_size == size,
                Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                    s.update_input_config(|cfg| cfg.cursor.size = Some(size));
                }) as PickHandler,
            )
        })
        .collect();
    let strip = segmented_toggles_owned(look, "input-cursor-size", choices);
    option_row(
        look,
        RowSpec::new(
            "input-cursor-size",
            "Cursor Size",
            "Pointer logical size in pixels (default 24 px).",
        )
        .overridden(cursor.size.is_some_and(|s| s != DEFAULT_CURSOR_SIZE)),
        strip,
    )
}

fn collect_cursor_theme_names(available: &[String], current: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(available.len() + 1);
    for name in available {
        let trimmed = name.trim();
        if !trimmed.is_empty() && !out.iter().any(|seen| seen == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    if let Some(cur) = current.map(str::trim).filter(|s| !s.is_empty())
        && !out.iter().any(|seen| seen == cur)
    {
        out.push(cur.to_owned());
    }
    out
}

fn snap_zero_speed(value: f64) -> f64 {
    if !value.is_finite() {
        return DEFAULT_ACCEL_SPEED;
    }
    let clamped = value.clamp(-1.0, 1.0);
    if clamped.abs() < 0.025 {
        0.0
    } else {
        (clamped * 20.0).round() / 20.0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::keyboard::{CAPS_LOCK_TOKENS, add_xkb_layout, replace_xkb_option_group};
    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::SettingsPage;
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn mouse_touchpad_cursor_and_footer_mutations_persist_through_host() {
        let host = Arc::new(InMemorySettingsHost::new());
        let host_dyn: Arc<dyn KylverSettingsHost> = host.clone();
        let mut state = SettingsState::new(host_dyn, SettingsPage::Input);

        // Mutate keyboard, mouse, touchpad, and cursor settings via SettingsState.
        state.update_input_config(|cfg| {
            add_xkb_layout(&mut cfg.keyboard, "fr");
            cfg.keyboard.options = replace_xkb_option_group(
                "terminate:ctrl_alt_bksp,grp:win_space_toggle",
                CAPS_LOCK_TOKENS,
                Some("ctrl:nocaps"),
            );
            cfg.keyboard.repeat_delay = 325;
            cfg.keyboard.repeat_rate = 50;

            cfg.pointer.accel_speed = snap_zero_speed(-0.35);
            cfg.pointer.accel_profile = AccelProfile::Flat;
            cfg.pointer.natural_scroll = true;
            cfg.pointer.left_handed = true;
            cfg.pointer.middle_emulation = true;

            cfg.touchpad.tap = false;
            cfg.touchpad.tap_and_drag = false;
            cfg.touchpad.natural_scroll = false;
            cfg.touchpad.click_method = ClickMethod::ButtonAreas;
            cfg.touchpad.scroll_method = ScrollMethod::Edge;
            cfg.touchpad.dwt = false;
            cfg.touchpad.accel_speed = snap_zero_speed(0.01);

            cfg.cursor.theme = Some("Custom-Nord-Cursors".to_owned());
            cfg.cursor.size = Some(32);
        });

        let saved = host.load_input_config().config;
        assert_eq!(saved.keyboard.layout, "us,de,fr");
        assert_eq!(
            saved.keyboard.options,
            "terminate:ctrl_alt_bksp,grp:win_space_toggle,ctrl:nocaps"
        );
        assert_eq!(saved.keyboard.repeat_delay, 325);
        assert_eq!(saved.keyboard.repeat_rate, 50);

        assert!((saved.pointer.accel_speed - (-0.35)).abs() < 1e-6);
        assert_eq!(saved.pointer.accel_profile, AccelProfile::Flat);
        assert!(saved.pointer.natural_scroll);
        assert!(saved.pointer.left_handed);
        assert!(saved.pointer.middle_emulation);

        assert!(!saved.touchpad.tap);
        assert!(!saved.touchpad.tap_and_drag);
        assert!(!saved.touchpad.natural_scroll);
        assert_eq!(saved.touchpad.click_method, ClickMethod::ButtonAreas);
        assert_eq!(saved.touchpad.scroll_method, ScrollMethod::Edge);
        assert!(!saved.touchpad.dwt);
        assert!((saved.touchpad.accel_speed - 0.0).abs() < 1e-6);

        assert_eq!(saved.cursor.theme.as_deref(), Some("Custom-Nord-Cursors"));
        assert_eq!(saved.cursor.size, Some(32));

        // Custom cursor theme is always included in the dropdown theme list.
        let themes = collect_cursor_theme_names(
            &state.input_config.available_cursor_themes,
            saved.cursor.theme.as_deref(),
        );
        assert!(themes.iter().any(|t| t == "Custom-Nord-Cursors"));
        assert!(themes.iter().any(|t| t == "Adwaita"));

        // Editor handoff records opening input.toml.
        state.open_input_config_in_editor();
        assert!(
            host.recorded_editor_opens().iter().any(|target| {
                matches!(target, kylver_services::EditorTarget::File(path) if path.ends_with("input.toml"))
            }),
            "expected editor handoff to record input.toml"
        );

        // Reset restores defaults cleanly.
        state.reset_input_defaults();
        assert_eq!(host.load_input_config().config, InputConfig::default());
        assert_eq!(state.input_config.config, InputConfig::default());
    }

    #[test]
    fn cross_page_search_filtering_covers_input_keywords_and_dynamic_values() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Input);

        for needle in [
            "xkb",
            "repeat",
            "flat",
            "adaptive",
            "tap",
            "dwt",
            "natural scroll",
            "cursor",
            "compose",
            "caps lock",
            "bibata",
            "german",
            "logitech",
        ] {
            assert!(
                matches_search(&state, needle),
                "expected Input page matches_search to match `{needle}`"
            );
            state.search_query.replace_text(needle.to_owned());
            let mut menu_layer = Vec::new();
            let elements = build(&state, &mut menu_layer);
            assert!(
                !elements.is_empty(),
                "expected Input page build() to render matching sections for `{needle}`"
            );
        }

        // Unrelated search returns false and renders zero sections.
        assert!(!matches_search(&state, "zzzz-no-such-setting-999"));
        state
            .search_query
            .replace_text("zzzz-no-such-setting-999".to_owned());
        let mut menu_layer = Vec::new();
        assert!(build(&state, &mut menu_layer).is_empty());
    }

    fn test_device(name: &str, kind: &str) -> kylver_protocol::ipc::InputDeviceSummary {
        kylver_protocol::ipc::InputDeviceSummary {
            sysname: String::new(),
            name: name.to_owned(),
            kind: kind.to_owned(),
            vendor_id: 0,
            product_id: 0,
            tap_supported: false,
            natural_scroll_supported: false,
            mapped_output: None,
        }
    }

    #[test]
    fn search_matches_device_kind_and_name_consistently() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Input);
        state.input_config.connected_devices = vec![
            test_device("Synaptics TM3276", "touchpad"),
            test_device("Logitech MX Master", "mouse"),
            test_device("Keychron Q1", "keyboard"),
            test_device("Wacom Intuos", "tablet"),
        ];

        for (needle, expected) in [
            ("touchpad Synaptics", true),
            ("mouse Logitech", true),
            ("keyboard Keychron", true),
            ("touchpad snapping 1.00", true),
            ("tablet Wacom", false),
        ] {
            let matched = matches_search(&state, needle);
            state.search_query.replace_text(needle.to_owned());
            let rendered = build(&state, &mut Vec::new());
            assert_eq!(
                matched, expected,
                "expected matches_search(`{needle}`) == {expected}"
            );
            assert_eq!(
                matched,
                !rendered.is_empty(),
                "sidebar match and build() diverged for `{needle}`"
            );
        }
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_input_page_with_font_smoothing_off() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Input);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for Input page");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let meta = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step initial Input page frame")
            .expect("initial frame must emit FrameMeta");
        assert!(
            meta.instance_count > 20,
            "expected rich Input page render with >20 instances, got {}",
            meta.instance_count
        );

        // Open a choice_menu popover on the Input page and re-render cleanly without panics.
        rt.update_state(|s, _tx| {
            s.open_choice = Some("input-xkb-add-layout".to_owned());
            true
        });
        let popover_meta = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step Input page frame with open choice_menu")
            .expect("popover frame must emit FrameMeta");
        assert!(popover_meta.instance_count > meta.instance_count);
    }

    #[test]
    fn muted_readable_ink_keeps_subtitle_and_disabled_hierarchy_on_arctic_dusk() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Input);
        let look = &state.look;
        let c = &look.kit.c;
        let card_bg = card_surface(look);
        let surface = composite_srgb_over(card_bg, look.transparency.opaque(c.bg_base));
        let ratio = |fg: Color| linear_contrast_ratio(composite_srgb_over(fg, surface), surface);

        let sub_ink = muted_readable_ink(look, card_bg, c.text_muted);
        let sub_cr = ratio(sub_ink);
        let title_cr = ratio(c.text_strong);
        let enabled_row_title_cr = ratio(c.text_base);
        let warn_cr = ratio(c.warning.fg);
        assert!(
            (4.5..=5.5).contains(&sub_cr),
            "expected muted subtitle contrast in 4.5..=5.5, got {sub_cr:.2}"
        );
        assert!(sub_cr < warn_cr && warn_cr < title_cr);

        let disabled_title_ink =
            muted_readable_ink(look, card_bg, mix_srgb(c.text_muted, c.text_base, 0.18));
        let disabled_title_cr = ratio(disabled_title_ink);
        assert!(disabled_title_cr >= 4.5);
        assert!(disabled_title_cr < enabled_row_title_cr);
        assert!(sub_cr <= disabled_title_cr);

        let low_muted = Color::srgb(0x737a84);
        let adjusted = muted_readable_ink(look, card_bg, low_muted);
        let adjusted_cr = ratio(adjusted);
        assert!(adjusted_cr >= 4.75);
        assert!(adjusted_cr < title_cr);
    }
}
