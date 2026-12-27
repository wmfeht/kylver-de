// SPDX-License-Identifier: MIT

use rune::{Color, Cursor, ScrollSpec, el};
use rune_kit::{Placement, popover};

use super::current_input::active_layout_slot_index;
use super::muted_readable_ink;
use super::*;
use crate::controls::{
    card_surface, control_border, mono_font, panel_border, readable_body_ink, section_heading_font,
    small_medium_font,
};
use crate::shortcut_conflicts::{
    LAYOUT_SWITCH_CONFLICT_ID, LAYOUT_SWITCH_OPTIONS, LAYOUT_SWITCH_TOKENS,
    active_layout_switch_option, layout_switch_conflicts, layout_switch_label, xkb_layout_count,
};

const REPEAT_DELAY_MIN_MS: i32 = 150;
const REPEAT_DELAY_MAX_MS: i32 = 1000;
const REPEAT_RATE_MIN_HZ: i32 = 5;
const REPEAT_RATE_MAX_HZ: i32 = 80;

const COMMON_XKB_LAYOUTS: &[(&str, &str)] = &[
    ("us", "English (US)"),
    ("gb", "English (UK)"),
    ("de", "German"),
    ("fr", "French"),
    ("es", "Spanish"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("pl", "Polish"),
    ("ru", "Russian"),
    ("jp", "Japanese"),
    ("kr", "Korean"),
    ("se", "Swedish"),
    ("no", "Norwegian"),
    ("dk", "Danish"),
    ("fi", "Finnish"),
    ("nl", "Dutch"),
    ("ch", "Swiss"),
    ("ca", "Canadian"),
    ("br", "Portuguese (Brazil)"),
    ("in", "Indian"),
    ("tr", "Turkish"),
    ("ua", "Ukrainian"),
    ("cz", "Czech"),
    ("gr", "Greek"),
];

const CAPS_LOCK_OPTIONS: &[(&str, Option<&str>)] = &[
    ("Default", None),
    ("Escape", Some("caps:escape")),
    ("Ctrl", Some("ctrl:nocaps")),
    ("Swap Ctrl & Caps", Some("ctrl:swapcaps")),
];

pub(super) const CAPS_LOCK_TOKENS: &[&str] = &["caps:escape", "ctrl:nocaps", "ctrl:swapcaps"];

const COMPOSE_KEY_OPTIONS: &[(&str, Option<&str>)] = &[
    ("None", None),
    ("Right Alt", Some("compose:ralt")),
    ("Right Ctrl", Some("compose:rctrl")),
    ("Menu", Some("compose:menu")),
];

const COMPOSE_KEY_TOKENS: &[&str] = &["compose:ralt", "compose:rctrl", "compose:menu"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct XkbLayoutSlot {
    pub(super) code: String,
    pub(super) variant: String,
}

const LAYOUTS_META: SearchMeta = SearchMeta::new(
    "input-keyboard-layouts",
    "Keyboard Layouts",
    "Configure ordered XKB layouts, variants, and add/remove/reorder.",
    "input keyboard layouts xkb variant add reorder remove",
);
const REPEAT_DELAY_META: SearchMeta = SearchMeta::new(
    "input-keyboard-repeat-delay",
    "Repeat Delay",
    "Key repeat hold delay in milliseconds.",
    "input keyboard repeat delay ms hold timing",
);
const REPEAT_RATE_META: SearchMeta = SearchMeta::new(
    "input-keyboard-repeat-rate",
    "Repeat Rate",
    "Key repeat rate in Hz (characters per second).",
    "input keyboard repeat rate hz speed characters per second",
);

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    let kb = &state.input_config.config.keyboard;
    let show_layout_switch = layout_switch_row_visible(kb);
    super::current_input::matches_query(state, query)
        || layout_matches(query, false)
        || GROUPS
            .iter()
            .filter(|g| g.id != LAYOUT_SWITCH_CONFLICT_ID || show_layout_switch)
            .any(|g| query.matches_fields(&[g.title, g.description, g.keywords]))
        || REPEAT_DELAY_META.matches(query)
        || REPEAT_RATE_META.matches(query)
        || keyboard_dynamic_matches(state, query)
}

fn layout_switch_row_visible(kb: &KeyboardConfig) -> bool {
    xkb_layout_count(&kb.layout) > 1 || active_layout_switch_option(&kb.options).is_some()
}

pub(super) fn keyboard_dynamic_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    let kb = &state.input_config.config.keyboard;
    if query.matches_fields(&[&kb.layout, &kb.variant, &kb.options]) {
        return true;
    }
    for slot in parse_xkb_layouts(&kb.layout, &kb.variant) {
        let layout_label = format_xkb_layout_label(&slot.code);
        let variant_label = variant_display_label(&slot.code, &slot.variant);
        if query.matches_fields(&[&slot.code, &slot.variant, &layout_label, &variant_label]) {
            return true;
        }
    }
    state.input_config.connected_devices.iter().any(|d| {
        d.kind.eq_ignore_ascii_case("keyboard") && query.matches_fields(&[&d.name, &d.kind])
    })
}

fn matching_layout_switch_group(
    kb: &KeyboardConfig,
    kb_device_match: bool,
    query: &SearchQuery,
) -> Option<&'static OptionGroup> {
    if !layout_switch_row_visible(kb) {
        return None;
    }
    GROUPS
        .iter()
        .find(|g| g.id == LAYOUT_SWITCH_CONFLICT_ID)
        .filter(|g| group_visible(g, true, kb_device_match, query))
}

pub(super) fn layouts_section(
    state: &SettingsState,
    query: &SearchQuery,
    first: bool,
    menu_layer: &mut Vec<El>,
) -> Option<(El, El)> {
    let kb = &state.input_config.config.keyboard;
    let kb_device_match = !query.is_empty() && keyboard_dynamic_matches(state, query);
    let show_layouts = layout_matches(query, kb_device_match);
    let switch_group = matching_layout_switch_group(kb, kb_device_match, query);

    if !show_layouts && switch_group.is_none() {
        return None;
    }

    let slots = parse_xkb_layouts(&kb.layout, &kb.variant);
    let mut rows: Vec<Option<El>> = Vec::with_capacity(slots.len() + 1);
    if show_layouts {
        for idx in 0..slots.len() {
            rows.push(Some(layout_row(state, &slots, idx, menu_layer)));
        }
    }
    if let Some(group) = switch_group {
        rows.push(Some(layout_switch_row(state, group, menu_layer)));
    }
    let card = group_card(&state.look, rows)?;
    let add_control = add_layout_menu(state, &slots, menu_layer);
    let header = layout_header(&state.look, first, add_control);
    Some((header, card))
}

fn layout_matches(query: &SearchQuery, kb_device_match: bool) -> bool {
    LAYOUTS_META.matches(query) || kb_device_match || common_layout_matches(query)
}

fn common_layout_matches(query: &SearchQuery) -> bool {
    !query.is_empty()
        && COMMON_XKB_LAYOUTS
            .iter()
            .any(|(code, name)| query.matches_fields(&[code, name]))
}

const ADD_LAYOUT_ID: &str = "input-xkb-add-layout";
const ADD_LAYOUT_TOGGLE_KEY: &str = "settings-choice-input-xkb-add-layout-toggle";

fn add_layout_options(slots: &[XkbLayoutSlot]) -> Vec<ChoiceOption> {
    COMMON_XKB_LAYOUTS
        .iter()
        .filter(|(code, _)| {
            !slots
                .iter()
                .any(|slot| slot.code.eq_ignore_ascii_case(code) && slot.variant.is_empty())
        })
        .map(|&(code, name)| {
            ChoiceOption::new(format!("{code} \u{2014} {name}"), false, move |s, _| {
                s.update_input_config(|cfg| {
                    add_xkb_layout(&mut cfg.keyboard, code);
                });
            })
        })
        .collect()
}

fn recessed_fill(look: &KylverLook) -> Color {
    Color {
        a: 1.0,
        ..look.bg_bar
    }
}

fn add_layout_trigger(look: &KylverLook, is_open: bool) -> El {
    let c = &look.kit.c;
    let (fill, border, ink) = if is_open {
        (look.fill.highlight, c.border_active, c.text_accent)
    } else {
        let base_fill = recessed_fill(look);
        let text_ink = readable_body_ink(look, look.bg_base, base_fill, c.text_strong);
        (base_fill, control_border(look), text_ink)
    };
    row()
        .key(ADD_LAYOUT_TOGGLE_KEY)
        .role("button")
        .label("Add layout")
        .checked(is_open)
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .focus_ring(2.0, -2.0, c.border_focus)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(c.hover)
        .press(look.fill.highlight)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            s.close_font_pickers();
            s.startup_app_picker.close();
            s.open_choice = if s.open_choice.as_deref() == Some(ADD_LAYOUT_ID) {
                None
            } else {
                Some(ADD_LAYOUT_ID.to_owned())
            };
        })
        .child(look.icon_el(IconName::Plus, 13.0, ink))
        .child(
            text("Add layout")
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
}

fn add_layout_menu(state: &SettingsState, slots: &[XkbLayoutSlot], menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let add_options = add_layout_options(slots);
    if add_options.is_empty() {
        return badge_pill(look, "All added", BadgeTone::Muted);
    }
    let is_open = state.open_choice.as_deref() == Some(ADD_LAYOUT_ID);
    let trigger = add_layout_trigger(look, is_open);
    if is_open {
        menu_layer.push(add_layout_popover(look, add_options));
    }
    trigger
}

fn add_layout_option_row(look: &KylverLook, idx: usize, opt: ChoiceOption) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let on_pick = opt.on_pick;
    row()
        .key(format!("settings-choice-input-xkb-add-layout-opt-{idx}"))
        .role("menuitemradio")
        .label(opt.label.clone())
        .checked(opt.selected)
        .w_full()
        .min_h(28.0)
        .px(look.space.sm)
        .py(look.space.xs)
        .gap(10.0)
        .items_center()
        .radius(kit.radius.sm)
        .hover(c.hover)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_choice = None;
            on_pick(s, tx);
            tx.return_focus(ADD_LAYOUT_TOGGLE_KEY.to_owned(), true);
        })
        .child(
            text(opt.label)
                .font(body_font(look))
                .color(c.text_base)
                .grow(1.0)
                .a11y_hidden(),
        )
}

fn add_layout_popover(look: &KylverLook, options: Vec<ChoiceOption>) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let rows: Vec<El> = options
        .into_iter()
        .enumerate()
        .map(|(idx, opt)| add_layout_option_row(look, idx, opt))
        .collect();
    let body = col()
        .key("settings-choice-input-xkb-add-layout-menu")
        .role("menu")
        .label("Add Keyboard Layout")
        .min_w(196.0)
        .max_h(280.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .modal_tx(true, move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_choice = None;
            tx.focus(ADD_LAYOUT_TOGGLE_KEY.to_owned(), true);
        })
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(look.space.xs)
                .gap(look.space.xxs)
                .children(rows),
        );
    let opaque_fill = Color {
        a: 1.0,
        ..look.transparency.opaque(c.surface_raised)
    };
    let border = if look.transparency.enabled {
        look.transparency
            .frosted_border(kit.alpha(c.std_border, 0.5))
    } else {
        c.border_base
    };
    let surface = popover::raised(kit, body, kit.radius.md)
        .fill(opaque_fill)
        .border(1.0, border);
    popover::anchored(
        kit,
        surface,
        ADD_LAYOUT_TOGGLE_KEY,
        Placement::BottomEnd,
        look.space.xs,
    )
}

fn layout_header(look: &KylverLook, first: bool, add_control: El) -> El {
    let heading = text("KEYBOARD LAYOUTS")
        .font(section_heading_font(look))
        .color(look.kit.c.text_muted);

    row()
        .key("input-xkb-layouts-header")
        .w_full()
        .min_w(0.0)
        .px(4.0)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(10.0)
        .flex_wrap()
        .gaps(8.0, look.space.md)
        .justify_between()
        .items_center()
        .child(heading)
        .child(add_control)
}

fn layout_row(
    state: &SettingsState,
    slots: &[XkbLayoutSlot],
    idx: usize,
    menu_layer: &mut Vec<El>,
) -> El {
    let slot = &slots[idx];
    let look = &state.look;
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    let active_idx = active_layout_slot_index(slots.len(), state.input_config.active_layout_index);
    let is_active = idx == active_idx;
    let layout_name = xkb_layout_name(&slot.code);
    let layout_label = format_xkb_layout_label(&slot.code);
    let variant_label = variant_display_label(&slot.code, &slot.variant);
    let variant_options = build_variant_options(&slot.code, &slot.variant, idx);

    let variant_menu = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Owned(format!("input-xkb-variant-{idx}")),
            title: Cow::Owned(format!("Variant for {layout_label}")),
            current: variant_label,
            disabled: false,
            options: variant_options,
        },
        menu_layer,
    );

    let [up_btn, down_btn, remove_btn] = layout_actions(look, &layout_label, idx, slots.len());
    let label_cluster = layout_row_label(look, &slot.code, layout_name, &slot.variant);

    let mut controls = row()
        .gap(6.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center();

    if is_active {
        let active_ink = readable_body_ink(look, card_bg, card_bg, c.text_accent);
        controls = controls.child(
            row()
                .key("input-xkb-active-layout-badge")
                .gap(4.0)
                .pr(6.0)
                .items_center()
                .child(look.icon_el(IconName::Check, 13.0, active_ink))
                .child(
                    text("Active layout")
                        .font(small_medium_font(look))
                        .color(active_ink),
                ),
        );
    }

    controls = controls
        .child(variant_menu)
        .child(up_btn)
        .child(down_btn)
        .child(remove_btn);

    row()
        .key(format!("input-xkb-layout-{idx}-{}", slot.code))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(8.0, look.space.md)
        .items_center()
        .child(label_cluster)
        .child(controls)
}

fn layout_row_label(look: &KylverLook, code: &str, name: &str, variant: &str) -> El {
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    let chip_fill = recessed_fill(look);
    let code_ink = readable_body_ink(look, card_bg, chip_fill, c.text_base);
    let title_ink = readable_body_ink(look, card_bg, card_bg, c.text_strong);
    let code_chip = row()
        .min_w(32.0)
        .px(8.0)
        .py(4.0)
        .center()
        .radius(look.round(5.0))
        .fill(chip_fill)
        .border(1.0, panel_border(look))
        .child(
            text(code.trim().to_ascii_lowercase())
                .font(mono_font(look))
                .color(code_ink),
        );

    let mut cluster = row()
        .grow(1.0)
        .shrink()
        .min_w(160.0)
        .gap(look.space.md)
        .items_center()
        .child(code_chip)
        .child(
            text(name.to_owned())
                .font(row_title_font(look))
                .color(title_ink)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );

    if !variant.is_empty() {
        cluster = cluster.child(badge_pill(look, variant, BadgeTone::Accent));
    }
    cluster
}

struct LayoutActionSpec {
    key: String,
    label: String,
    icon_name: IconName,
    disabled: bool,
}

fn layout_action_button(
    look: &KylverLook,
    spec: LayoutActionSpec,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    let ink = if spec.disabled {
        c.text_weak
    } else {
        muted_readable_ink(look, card_bg, c.text_muted)
    };
    let btn = el()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .size(28.0, 28.0)
        .center()
        .radius(look.round(6.0))
        .fill(Color::TRANSPARENT)
        .focusable(!spec.disabled)
        .disabled(spec.disabled)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(look.icon_el(spec.icon_name, 14.0, ink));

    if spec.disabled {
        btn.layer_opacity(crate::controls::DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(c.hover)
            .press(c.pressed)
            .press_on_return()
            .on_press(on_press)
    }
}

fn layout_actions(look: &KylverLook, layout_label: &str, idx: usize, total: usize) -> [El; 3] {
    let up_btn = layout_action_button(
        look,
        LayoutActionSpec {
            key: format!("input-xkb-up-{idx}"),
            label: format!("Move {layout_label} up"),
            icon_name: IconName::ArrowUp,
            disabled: idx == 0,
        },
        move |s, _| {
            s.update_input_config(|cfg| {
                move_xkb_layout(&mut cfg.keyboard, idx, -1);
            });
        },
    );

    let down_btn = layout_action_button(
        look,
        LayoutActionSpec {
            key: format!("input-xkb-down-{idx}"),
            label: format!("Move {layout_label} down"),
            icon_name: IconName::ArrowDown,
            disabled: idx + 1 >= total,
        },
        move |s, _| {
            s.update_input_config(|cfg| {
                move_xkb_layout(&mut cfg.keyboard, idx, 1);
            });
        },
    );

    let remove_btn = layout_action_button(
        look,
        LayoutActionSpec {
            key: format!("input-xkb-remove-{idx}"),
            label: format!("Remove {layout_label}"),
            icon_name: IconName::Trash,
            disabled: total <= 1,
        },
        move |s, _| {
            s.update_input_config(|cfg| {
                remove_xkb_layout(&mut cfg.keyboard, idx);
            });
        },
    );

    [up_btn, down_btn, remove_btn]
}

struct OptionGroup {
    id: &'static str,
    title: &'static str,
    description: &'static str,
    keywords: &'static str,
    tokens: &'static [&'static str],
    choices: &'static [(&'static str, Option<&'static str>)],
}
const GROUPS: &[OptionGroup] = &[
    OptionGroup {
        id: "input-xkb-caps-lock",
        title: "Caps Lock Behavior",
        description: "Remap Caps Lock to Escape, Ctrl, or swap it with Left Ctrl.",
        keywords: "input keyboard xkb options caps lock behavior escape ctrl swap nocaps",
        tokens: CAPS_LOCK_TOKENS,
        choices: CAPS_LOCK_OPTIONS,
    },
    OptionGroup {
        id: LAYOUT_SWITCH_CONFLICT_ID,
        title: "Layout switch shortcut",
        description: "Key combination to cycle between keyboard layouts. Mod matches Super in desktop shortcuts.",
        keywords: "input keyboard xkb options layout switch shortcut toggle alt+shift alt + shift mod+space mod + space super+space caps lock",
        tokens: LAYOUT_SWITCH_TOKENS,
        choices: LAYOUT_SWITCH_OPTIONS,
    },
    OptionGroup {
        id: "input-xkb-compose-key",
        title: "Compose Key",
        description: "Key used to enter accented characters and typographic symbols.",
        keywords: "input keyboard xkb options compose key right alt right ctrl menu multi_key",
        tokens: COMPOSE_KEY_TOKENS,
        choices: COMPOSE_KEY_OPTIONS,
    },
];
fn group_visible(
    group: &OptionGroup,
    show_layout_switch: bool,
    kb_device_match: bool,
    query: &SearchQuery,
) -> bool {
    if group.id == LAYOUT_SWITCH_CONFLICT_ID && !show_layout_switch {
        return false;
    }
    kb_device_match || query.matches_fields(&[group.title, group.description, group.keywords])
}

pub(super) fn options_and_repeat_card(
    state: &SettingsState,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let kb_device_match = !query.is_empty() && keyboard_dynamic_matches(state, query);
    let mut rows = Vec::new();
    for group in GROUPS.iter().filter(|g| {
        g.id != LAYOUT_SWITCH_CONFLICT_ID && group_visible(g, false, kb_device_match, query)
    }) {
        rows.push(Some(option_picker(state, group, menu_layer)));
    }
    if kb_device_match || REPEAT_DELAY_META.matches(query) {
        rows.push(Some(repeat_delay(state)));
    }
    if kb_device_match || REPEAT_RATE_META.matches(query) {
        rows.push(Some(repeat_rate(state)));
    }
    group_card(&state.look, rows)
}

fn layout_switch_row(
    state: &SettingsState,
    group: &'static OptionGroup,
    menu_layer: &mut Vec<El>,
) -> El {
    let kb = &state.input_config.config.keyboard;
    if xkb_layout_count(&kb.layout) <= 1 {
        return inactive_layout_switch_row(state, group);
    }
    let look = &state.look;
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    let current_tok = active_layout_switch_option(&kb.options);
    let picker = build_option_choice_menu(state, group, current_tok, menu_layer);
    let conflicts = layout_switch_conflicts(&state.keybinds, kb);
    if conflicts.is_empty() {
        return option_row(
            look,
            RowSpec::new(group.id, group.title, group.description),
            picker,
        );
    }

    let mod_is_super = current_tok == Some("grp:win_space_toggle");
    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(220.0)
        .gap(3.0)
        .child(
            text(group.title.to_owned())
                .key(format!("settings-row-title-{}", group.id))
                .font(row_title_font(look))
                .color(readable_body_ink(look, card_bg, card_bg, c.text_strong))
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(layout_switch_conflict_line(look, &conflicts, mod_is_super));

    row()
        .key(format!("settings-row-{}", group.id))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, look.space.xl)
        .items_center()
        .child(copy)
        .child(picker)
}

fn inactive_layout_switch_row(state: &SettingsState, group: &'static OptionGroup) -> El {
    let look = &state.look;
    let kb = &state.input_config.config.keyboard;
    let saved_label = layout_switch_label(active_layout_switch_option(&kb.options));
    let desc = format!(
        "Saved shortcut {saved_label} is inactive with only one keyboard layout. Add another layout to enable switching, or clear it."
    );
    let controls = row()
        .gap(8.0)
        .flex_wrap()
        .items_center()
        .child(
            badge_pill(look, "Inactive (1 layout)", BadgeTone::Warning)
                .key("input-xkb-layout-switch-inactive-badge"),
        )
        .child(action_button(
            look,
            "input-xkb-layout-switch-clear".to_owned(),
            "Clear",
            Some(IconName::Close),
            false,
            false,
            |s, _| s.clear_layout_switch_shortcut(),
        ));
    option_row(
        look,
        RowSpec::new(group.id, group.title, &desc).overridden(true),
        controls,
    )
}

fn layout_switch_conflict_line(
    look: &KylverLook,
    conflicts: &[crate::shortcut_conflicts::LayoutSwitchConflict],
    mod_is_super: bool,
) -> El {
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    let warn_ink = readable_body_ink(look, card_bg, card_bg, c.warning.fg);
    let muted_ink = muted_readable_ink(look, card_bg, c.text_muted);
    let mut line = row()
        .key("input-xkb-layout-switch-conflicts")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(4.0, 4.0)
        .items_center()
        .child(look.icon_el(IconName::Warning, 13.0, warn_ink))
        .child(
            text("Conflicts with")
                .font(row_desc_font(look))
                .color(warn_ink),
        );
    for (idx, conflict) in conflicts.iter().enumerate() {
        if idx > 0 {
            line = line.child(text(",").font(row_desc_font(look)).color(warn_ink));
        }
        let target_id = conflict.id.clone();
        let link_label = if conflict.via_alias {
            format!("{} (alias)", conflict.label)
        } else {
            conflict.label.clone()
        };
        line = line.child(
            row()
                .key(format!("input-layout-switch-conflict-{}", conflict.id))
                .role("link")
                .label(link_label.clone())
                .px(2.0)
                .radius(look.round(4.0))
                .hover(c.hover)
                .press(c.pressed)
                .focusable(true)
                .focus_ring(2.0, -2.0, c.border_focus)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
                    s.open_keybind_action(&target_id, tx);
                })
                .child(
                    text(link_label)
                        .font(row_desc_font(look))
                        .color(warn_ink)
                        .a11y_hidden(),
                ),
        );
    }
    if mod_is_super {
        line = line.child(
            text("\u{00B7} Mod is Super")
                .font(row_desc_font(look))
                .color(muted_ink),
        );
    }
    line
}

fn build_option_choice_menu(
    state: &SettingsState,
    group: &'static OptionGroup,
    current_tok: Option<&str>,
    menu_layer: &mut Vec<El>,
) -> El {
    let look = &state.look;
    let current_label = option_label_for_token(group.choices, current_tok);
    let options = group
        .choices
        .iter()
        .map(|&(label, token)| {
            ChoiceOption::new(label, current_tok == token, move |s, _| {
                s.update_input_config(|cfg| {
                    cfg.keyboard.options =
                        replace_xkb_option_group(&cfg.keyboard.options, group.tokens, token);
                });
            })
        })
        .collect();
    choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed(group.id),
            title: Cow::Borrowed(group.title),
            current: current_label.to_owned(),
            disabled: false,
            options,
        },
        menu_layer,
    )
}

fn option_picker(
    state: &SettingsState,
    group: &'static OptionGroup,
    menu_layer: &mut Vec<El>,
) -> El {
    let kb = &state.input_config.config.keyboard;
    let current_tok = active_xkb_option(&kb.options, group.tokens);
    let picker = build_option_choice_menu(state, group, current_tok, menu_layer);
    option_row(
        &state.look,
        RowSpec::new(group.id, group.title, group.description).overridden(current_tok.is_some()),
        picker,
    )
}

fn repeat_delay(state: &SettingsState) -> El {
    let look = &state.look;
    let kb = &state.input_config.config.keyboard;
    let control = keyed_slider_control(
        state,
        look,
        "input-keyboard-repeat-delay".to_owned(),
        "Repeat Delay".to_owned(),
        f64::from(kb.repeat_delay),
        Range::new(
            f64::from(REPEAT_DELAY_MIN_MS),
            f64::from(REPEAT_DELAY_MAX_MS),
            25.0,
        )
        .page(100.0),
        " ms",
        |s, val, _| {
            let delay = (val.round() as i32).clamp(REPEAT_DELAY_MIN_MS, REPEAT_DELAY_MAX_MS);
            s.update_input_config(|cfg| cfg.keyboard.repeat_delay = delay);
        },
    );
    option_row(
        look,
        RowSpec::new(
            "input-keyboard-repeat-delay",
            "Repeat Delay",
            "Time a key must be held before repeating begins (150–1000 ms, default 250 ms).",
        )
        .overridden(kb.repeat_delay != DEFAULT_REPEAT_DELAY_MS),
        control,
    )
}

fn repeat_rate(state: &SettingsState) -> El {
    let look = &state.look;
    let kb = &state.input_config.config.keyboard;
    let control = keyed_slider_control(
        state,
        look,
        "input-keyboard-repeat-rate".to_owned(),
        "Repeat Rate".to_owned(),
        f64::from(kb.repeat_rate),
        Range::new(
            f64::from(REPEAT_RATE_MIN_HZ),
            f64::from(REPEAT_RATE_MAX_HZ),
            1.0,
        )
        .page(10.0),
        " Hz",
        |s, val, _| {
            let rate = (val.round() as i32).clamp(REPEAT_RATE_MIN_HZ, REPEAT_RATE_MAX_HZ);
            s.update_input_config(|cfg| cfg.keyboard.repeat_rate = rate);
        },
    );
    option_row(
        look,
        RowSpec::new(
            "input-keyboard-repeat-rate",
            "Repeat Rate",
            "Key repeat frequency while a key is held down (5–80 Hz, default 35 Hz).",
        )
        .overridden(kb.repeat_rate != DEFAULT_REPEAT_RATE),
        control,
    )
}

pub(super) fn parse_xkb_layouts(layout: &str, variant: &str) -> Vec<XkbLayoutSlot> {
    let codes: Vec<String> = layout
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let codes = if codes.is_empty() {
        vec!["us".to_owned()]
    } else {
        codes
    };
    let variants: Vec<&str> = variant.split(',').map(str::trim).collect();
    codes
        .into_iter()
        .enumerate()
        .map(|(idx, code)| XkbLayoutSlot {
            code,
            variant: variants.get(idx).copied().unwrap_or_default().to_owned(),
        })
        .collect()
}

fn write_xkb_layouts(kb: &mut KeyboardConfig, slots: &[XkbLayoutSlot]) {
    if slots.is_empty() {
        kb.layout = "us".to_owned();
        kb.variant.clear();
        return;
    }
    kb.layout = slots
        .iter()
        .map(|s| s.code.as_str())
        .collect::<Vec<_>>()
        .join(",");
    if slots.iter().all(|s| s.variant.is_empty()) {
        kb.variant.clear();
    } else {
        kb.variant = slots
            .iter()
            .map(|s| s.variant.as_str())
            .collect::<Vec<_>>()
            .join(",");
    }
}

pub(super) fn add_xkb_layout(kb: &mut KeyboardConfig, code: &str) -> bool {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut slots = parse_xkb_layouts(&kb.layout, &kb.variant);
    if slots
        .iter()
        .any(|s| s.code.eq_ignore_ascii_case(trimmed) && s.variant.is_empty())
    {
        return false;
    }
    slots.push(XkbLayoutSlot {
        code: trimmed.to_owned(),
        variant: String::new(),
    });
    write_xkb_layouts(kb, &slots);
    true
}

fn move_xkb_layout(kb: &mut KeyboardConfig, idx: usize, delta: isize) -> bool {
    let mut slots = parse_xkb_layouts(&kb.layout, &kb.variant);
    if idx >= slots.len() {
        return false;
    }
    let Ok(target) = usize::try_from(idx as isize + delta) else {
        return false;
    };
    if target >= slots.len() || target == idx {
        return false;
    }
    slots.swap(idx, target);
    write_xkb_layouts(kb, &slots);
    true
}

fn set_xkb_layout_variant(kb: &mut KeyboardConfig, idx: usize, variant: &str) -> bool {
    let mut slots = parse_xkb_layouts(&kb.layout, &kb.variant);
    let Some(slot) = slots.get_mut(idx) else {
        return false;
    };
    let next = variant.trim().to_owned();
    if slot.variant == next {
        return false;
    }
    slot.variant = next;
    write_xkb_layouts(kb, &slots);
    true
}

fn remove_xkb_layout(kb: &mut KeyboardConfig, idx: usize) -> bool {
    let mut slots = parse_xkb_layouts(&kb.layout, &kb.variant);
    if slots.len() <= 1 || idx >= slots.len() {
        return false;
    }
    slots.remove(idx);
    write_xkb_layouts(kb, &slots);
    true
}

pub(super) fn xkb_layout_name(code: &str) -> &str {
    let trimmed = code.trim();
    COMMON_XKB_LAYOUTS
        .iter()
        .find(|&&(c, _)| c.eq_ignore_ascii_case(trimmed))
        .map_or(trimmed, |&(_, name)| name)
}

fn format_xkb_layout_label(code: &str) -> String {
    let lower = code.trim().to_ascii_lowercase();
    if let Some(&(_, name)) = COMMON_XKB_LAYOUTS.iter().find(|&&(c, _)| c == lower) {
        format!("{lower} \u{2014} {name}")
    } else {
        code.trim().to_owned()
    }
}

const US_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("intl", "International (intl)"),
    ("altgr-intl", "AltGr International"),
    ("dvorak", "Dvorak"),
    ("colemak", "Colemak"),
    ("colemak_dh", "Colemak-DH"),
    ("workman", "Workman"),
    ("mac", "Macintosh"),
];
const GB_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("extd", "Extended (WinKeys)"),
    ("dvorak", "Dvorak"),
    ("colemak", "Colemak"),
    ("mac", "Macintosh"),
];
const DE_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("nodeadkeys", "No dead keys"),
    ("neo", "Neo 2"),
    ("qwerty", "QWERTY"),
    ("mac", "Macintosh"),
];
const FR_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("oss", "Alternative (OSS)"),
    ("latin9", "Latin-9"),
    ("bepo", "B\u{00c9}PO"),
    ("nodeadkeys", "No dead keys"),
    ("mac", "Macintosh"),
];
const ES_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("nodeadkeys", "No dead keys"),
    ("deadtilde", "Dead tilde"),
    ("dvorak", "Dvorak"),
    ("mac", "Macintosh"),
];
const IT_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("nodeadkeys", "No dead keys"),
    ("us", "US"),
    ("mac", "Macintosh"),
];
const PT_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("nodeadkeys", "No dead keys"),
    ("mac", "Macintosh"),
];
const PL_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("qwertz", "QWERTZ"),
    ("dvorak", "Dvorak"),
    ("colemak", "Colemak"),
];
const RU_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("phonetic", "Phonetic"),
    ("typewriter", "Typewriter"),
    ("mac", "Macintosh"),
];
const JP_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("kana", "Kana"),
    ("OADG109A", "OADG 109A"),
    ("mac", "Macintosh"),
];
const KR_VARIANTS: &[(&str, &str)] = &[("", "Default"), ("kr104", "101/104-key Compatible")];
const SE_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("nodeadkeys", "No dead keys"),
    ("svdvorak", "Svdvorak"),
    ("mac", "Macintosh"),
];
const NO_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("nodeadkeys", "No dead keys"),
    ("dvorak", "Dvorak"),
    ("mac", "Macintosh"),
];
const FI_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("classic", "Classic"),
    ("nodeadkeys", "No dead keys"),
    ("mac", "Macintosh"),
];
const NL_VARIANTS: &[(&str, &str)] = &[("", "Default"), ("std", "Standard"), ("mac", "Macintosh")];
const CH_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("de_nodeadkeys", "German (no dead keys)"),
    ("fr", "French"),
    ("fr_nodeadkeys", "French (no dead keys)"),
    ("de_mac", "German (Mac)"),
    ("fr_mac", "French (Mac)"),
];
const CA_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("fr", "French"),
    ("multix", "Multilingual"),
    ("eng", "English"),
];
const BR_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("nodeadkeys", "No dead keys"),
    ("nativo", "Nativo"),
    ("dvorak", "Dvorak"),
];
const IN_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("eng", "English (India)"),
    ("bolnagri", "Hindi (Bolnagri)"),
    ("tam", "Tamil"),
];
const TR_VARIANTS: &[(&str, &str)] = &[("", "Default"), ("f", "F"), ("alt", "Alt-Q")];
const UA_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("phonetic", "Phonetic"),
    ("typewriter", "Typewriter"),
    ("homophonic", "Homophonic"),
];
const CZ_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("bksl", "With <\\|> key"),
    ("qwerty", "QWERTY"),
    ("ucw", "UCW"),
];
const GR_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("extended", "Extended"),
    ("polytonic", "Polytonic"),
    ("simple", "Simple"),
];
const FALLBACK_VARIANTS: &[(&str, &str)] = &[
    ("", "Default"),
    ("nodeadkeys", "No dead keys"),
    ("intl", "International (intl)"),
    ("dvorak", "Dvorak"),
    ("colemak", "Colemak"),
    ("mac", "Macintosh"),
];
fn variants_for_layout(code: &str) -> &'static [(&'static str, &'static str)] {
    match code.trim().to_ascii_lowercase().as_str() {
        "us" => US_VARIANTS,
        "gb" => GB_VARIANTS,
        "de" => DE_VARIANTS,
        "fr" => FR_VARIANTS,
        "es" => ES_VARIANTS,
        "it" => IT_VARIANTS,
        "pt" => PT_VARIANTS,
        "pl" => PL_VARIANTS,
        "ru" => RU_VARIANTS,
        "jp" => JP_VARIANTS,
        "kr" => KR_VARIANTS,
        "se" => SE_VARIANTS,
        "no" | "dk" => NO_VARIANTS,
        "fi" => FI_VARIANTS,
        "nl" => NL_VARIANTS,
        "ch" => CH_VARIANTS,
        "ca" => CA_VARIANTS,
        "br" => BR_VARIANTS,
        "in" => IN_VARIANTS,
        "tr" => TR_VARIANTS,
        "ua" => UA_VARIANTS,
        "cz" => CZ_VARIANTS,
        "gr" => GR_VARIANTS,
        _ => FALLBACK_VARIANTS,
    }
}

fn variant_display_label(code: &str, variant: &str) -> String {
    let trimmed = variant.trim();
    if trimmed.is_empty() {
        return "Default".to_owned();
    }
    if let Some(&(_, label)) = variants_for_layout(code)
        .iter()
        .find(|&&(v, _)| v == trimmed)
    {
        label.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn build_variant_options(code: &str, current_variant: &str, slot_idx: usize) -> Vec<ChoiceOption> {
    let presets = variants_for_layout(code);
    let trimmed = current_variant.trim();
    let mut options: Vec<ChoiceOption> = presets
        .iter()
        .map(|&(var_code, label)| {
            let selected = var_code == trimmed;
            ChoiceOption::new(label, selected, move |s, _| {
                s.update_input_config(|cfg| {
                    set_xkb_layout_variant(&mut cfg.keyboard, slot_idx, var_code);
                });
            })
        })
        .collect();

    if !trimmed.is_empty() && !presets.iter().any(|&(v, _)| v == trimmed) {
        let custom = trimmed.to_owned();
        let custom_label = format!("{custom} (custom)");
        options.push(ChoiceOption::new(custom_label, true, move |s, _| {
            let next = custom.clone();
            s.update_input_config(|cfg| {
                set_xkb_layout_variant(&mut cfg.keyboard, slot_idx, &next);
            });
        }));
    }

    options
}

fn parse_xkb_options(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn active_xkb_option<'a>(raw: &str, group_tokens: &'a [&'a str]) -> Option<&'a str> {
    parse_xkb_options(raw)
        .into_iter()
        .rev()
        .find_map(|tok| group_tokens.iter().copied().find(|&g| g == tok))
}

fn option_label_for_token<'a>(
    options: &'a [(&'a str, Option<&'a str>)],
    token: Option<&str>,
) -> &'a str {
    options
        .iter()
        .find_map(|&(label, opt)| (opt == token).then_some(label))
        .unwrap_or("Default")
}

pub(crate) fn replace_xkb_option_group(
    raw: &str,
    group_tokens: &[&str],
    selected: Option<&str>,
) -> String {
    let existing = parse_xkb_options(raw);
    let mut result = Vec::with_capacity(existing.len() + 1);
    let mut inserted_at: Option<usize> = None;

    for tok in existing {
        if group_tokens.iter().any(|&g| g == tok) {
            if inserted_at.is_none() {
                inserted_at = Some(result.len());
            }
            continue;
        }
        if !result.iter().any(|kept| kept == &tok) {
            result.push(tok);
        }
    }

    if let Some(next_tok) = selected.map(str::trim).filter(|s| !s.is_empty())
        && !result.iter().any(|kept| kept == next_tok)
    {
        let pos = inserted_at.unwrap_or(result.len());
        result.insert(pos, next_tok.to_owned());
    }

    result.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xkb_layout_add_reorder_variant_remove_and_preserve_custom_variant() {
        let mut kb = KeyboardConfig::default();
        assert_eq!(kb.layout, "us");
        assert_eq!(kb.variant, "");

        // Duplicate default-variant layout is rejected.
        assert!(!add_xkb_layout(&mut kb, "us"));
        assert_eq!(kb.layout, "us");

        // Adding German & Japanese appends cleanly.
        assert!(add_xkb_layout(&mut kb, "de"));
        assert!(add_xkb_layout(&mut kb, "jp"));
        assert_eq!(kb.layout, "us,de,jp");
        assert_eq!(kb.variant, "");

        // Setting variant on slot 1 (de) aligns commas cleanly.
        assert!(set_xkb_layout_variant(&mut kb, 1, "nodeadkeys"));
        assert_eq!(kb.variant, ",nodeadkeys,");

        // Setting a custom variant on slot 0 (us) is preserved in the menu options.
        assert!(set_xkb_layout_variant(&mut kb, 0, "my_custom_dvorak"));
        assert_eq!(kb.variant, "my_custom_dvorak,nodeadkeys,");
        let variant_opts = build_variant_options("us", "my_custom_dvorak", 0);
        assert!(
            variant_opts
                .iter()
                .any(|o| o.label == "my_custom_dvorak (custom)" && o.selected),
            "custom variant must be preserved and selected in dropdown options"
        );

        // Adding another `us` (default variant) is allowed when existing `us` has a non-empty variant.
        assert!(add_xkb_layout(&mut kb, "us"));
        assert_eq!(kb.layout, "us,de,jp,us");
        assert_eq!(kb.variant, "my_custom_dvorak,nodeadkeys,,");

        // Reordering moves both layout code and its paired variant together.
        assert!(!move_xkb_layout(&mut kb, 0, -1));
        assert!(move_xkb_layout(&mut kb, 1, -1));
        assert_eq!(kb.layout, "de,us,jp,us");
        assert_eq!(kb.variant, "nodeadkeys,my_custom_dvorak,,");

        // Removing layouts keeps remaining variants aligned and never removes the last layout.
        assert!(remove_xkb_layout(&mut kb, 0));
        assert_eq!(kb.layout, "us,jp,us");
        assert_eq!(kb.variant, "my_custom_dvorak,,");
        assert!(remove_xkb_layout(&mut kb, 0));
        assert_eq!(kb.layout, "jp,us");
        assert_eq!(kb.variant, "");
        assert!(remove_xkb_layout(&mut kb, 1));
        assert_eq!(kb.layout, "jp");
        assert!(!remove_xkb_layout(&mut kb, 0));
        assert_eq!(kb.layout, "jp");
    }

    #[test]
    fn xkb_options_token_replacement_preserves_unrelated_custom_options() {
        let initial = "terminate:ctrl_alt_bksp,grp:win_space_toggle,lv3:ralt_switch";

        // Setting Caps Lock appends without touching unrelated tokens or layout switch.
        let step1 = replace_xkb_option_group(initial, CAPS_LOCK_TOKENS, Some("caps:escape"));
        assert_eq!(
            step1,
            "terminate:ctrl_alt_bksp,grp:win_space_toggle,lv3:ralt_switch,caps:escape"
        );
        assert_eq!(
            active_xkb_option(&step1, CAPS_LOCK_TOKENS),
            Some("caps:escape")
        );
        assert_eq!(
            active_xkb_option(&step1, LAYOUT_SWITCH_TOKENS),
            Some("grp:win_space_toggle")
        );

        // Swapping Caps Lock replaces in-place without duplicating or dropping unrelated tokens.
        let step2 = replace_xkb_option_group(&step1, CAPS_LOCK_TOKENS, Some("ctrl:swapcaps"));
        assert_eq!(
            step2,
            "terminate:ctrl_alt_bksp,grp:win_space_toggle,lv3:ralt_switch,ctrl:swapcaps"
        );

        // Changing Compose Key appends cleanly.
        let step3 = replace_xkb_option_group(&step2, COMPOSE_KEY_TOKENS, Some("compose:ralt"));
        assert_eq!(
            step3,
            "terminate:ctrl_alt_bksp,grp:win_space_toggle,lv3:ralt_switch,ctrl:swapcaps,compose:ralt"
        );

        // Clearing Layout Switch & Caps Lock leaves unrelated custom options intact.
        let step4 = replace_xkb_option_group(&step3, LAYOUT_SWITCH_TOKENS, None);
        let step5 = replace_xkb_option_group(&step4, CAPS_LOCK_TOKENS, None);
        assert_eq!(
            step5,
            "terminate:ctrl_alt_bksp,lv3:ralt_switch,compose:ralt"
        );
    }
}
