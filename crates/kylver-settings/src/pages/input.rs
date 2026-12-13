//! Input page — keyboard XKB layouts & repeat, mouse pointer profile, touchpad gestures, and
//! XCursor theme/size.

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_tokens::{
    AccelProfile, ClickMethod, DEFAULT_ACCEL_SPEED, DEFAULT_CURSOR_SIZE, DEFAULT_REPEAT_DELAY_MS,
    DEFAULT_REPEAT_RATE, InputConfig, KeyboardConfig, ScrollMethod,
};
use rune::{El, Tx, col, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, Range, RowSpec,
    action_button, badge_pill, body_font, choice_menu, group_card, icon_button,
    keyed_slider_control, option_row, row_desc_font, row_title_font, section_heading,
    segmented_toggles, segmented_toggles_owned, switch_row,
};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Input page.
pub const SEARCH_KEYWORDS: &str = "input keyboard layouts xkb variant caps lock escape ctrl swap layout switch shortcut compose repeat delay rate ms hz mouse pointer acceleration speed flat adaptive natural scroll natural scrolling left handed middle click emulation touchpad tap drag clickfinger button areas scroll two-finger edge dwt disable while typing cursor theme size px reset input.toml";

const REPEAT_DELAY_MIN_MS: i32 = 150;
const REPEAT_DELAY_MAX_MS: i32 = 1000;
const REPEAT_RATE_MIN_HZ: i32 = 5;
const REPEAT_RATE_MAX_HZ: i32 = 80;
const CURSOR_SIZE_STOPS: &[u32] = &[16, 20, 24, 32, 48];

/// Common XKB keyboard layouts offered in the `"+ Add Keyboard Layout"` picker.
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

const CAPS_LOCK_TOKENS: &[&str] = &["caps:escape", "ctrl:nocaps", "ctrl:swapcaps"];

const LAYOUT_SWITCH_OPTIONS: &[(&str, Option<&str>)] = &[
    ("None", None),
    ("Alt+Shift", Some("grp:alt_shift_toggle")),
    ("Super+Space", Some("grp:win_space_toggle")),
    ("Caps Lock", Some("grp:caps_toggle")),
];

const LAYOUT_SWITCH_TOKENS: &[&str] = &[
    "grp:alt_shift_toggle",
    "grp:win_space_toggle",
    "grp:caps_toggle",
];

const COMPOSE_KEY_OPTIONS: &[(&str, Option<&str>)] = &[
    ("None", None),
    ("Right Alt", Some("compose:ralt")),
    ("Right Ctrl", Some("compose:rctrl")),
    ("Menu", Some("compose:menu")),
];

const COMPOSE_KEY_TOKENS: &[&str] = &["compose:ralt", "compose:rctrl", "compose:menu"];

/// Ordered XKB layout code + optional variant slot parsed from `KeyboardConfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct XkbLayoutSlot {
    code: String,
    variant: String,
}

/// Returns `true` if `needle` (already lowercased) matches any setting, active layout, cursor
/// theme, or connected input device on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    let cfg = &state.input_config.config;
    if keyboard_dynamic_matches(state, needle) {
        return true;
    }
    if cursor_dynamic_matches(state, needle) {
        return true;
    }
    if cfg.keyboard.options.to_ascii_lowercase().contains(needle) {
        return true;
    }
    state.input_config.connected_devices.iter().any(|d| {
        d.name.to_ascii_lowercase().contains(needle) || d.kind.to_ascii_lowercase().contains(needle)
    })
}

fn keyboard_dynamic_matches(state: &SettingsState, needle: &str) -> bool {
    let kb = &state.input_config.config.keyboard;
    if kb.layout.to_ascii_lowercase().contains(needle)
        || kb.variant.to_ascii_lowercase().contains(needle)
        || kb.options.to_ascii_lowercase().contains(needle)
    {
        return true;
    }
    for slot in parse_xkb_layouts(&kb.layout, &kb.variant) {
        if format_xkb_layout_label(&slot.code)
            .to_ascii_lowercase()
            .contains(needle)
            || variant_display_label(&slot.code, &slot.variant)
                .to_ascii_lowercase()
                .contains(needle)
        {
            return true;
        }
    }
    state.input_config.connected_devices.iter().any(|d| {
        d.kind.eq_ignore_ascii_case("keyboard") && d.name.to_ascii_lowercase().contains(needle)
    })
}

fn mouse_dynamic_matches(state: &SettingsState, needle: &str) -> bool {
    state.input_config.connected_devices.iter().any(|d| {
        (d.kind.eq_ignore_ascii_case("pointer") || d.kind.eq_ignore_ascii_case("mouse"))
            && d.name.to_ascii_lowercase().contains(needle)
    })
}

fn touchpad_dynamic_matches(state: &SettingsState, needle: &str) -> bool {
    state.input_config.connected_devices.iter().any(|d| {
        d.kind.eq_ignore_ascii_case("touchpad") && d.name.to_ascii_lowercase().contains(needle)
    })
}

fn cursor_dynamic_matches(state: &SettingsState, needle: &str) -> bool {
    let cfg = &state.input_config.config;
    cfg.cursor
        .theme
        .as_deref()
        .is_some_and(|t| t.to_ascii_lowercase().contains(needle))
        || state
            .input_config
            .available_cursor_themes
            .iter()
            .any(|t| t.to_ascii_lowercase().contains(needle))
}

/// Builds all visible Input page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    let keyboard_cards = keyboard_section(state, look, &needle, &matches, menu_layer);
    if !keyboard_cards.is_empty() {
        out.push(section_heading(look, "KEYBOARD LAYOUTS & REPEAT", first));
        first = false;
        for (idx, card) in keyboard_cards.into_iter().enumerate() {
            if idx > 0 {
                out.push(col().w_full().pt(look.space.md).child(card));
            } else {
                out.push(card);
            }
        }
    }

    if let Some(card) = mouse_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "MOUSE", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = touchpad_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "TOUCHPAD", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = cursor_section(state, look, &needle, &matches, menu_layer) {
        out.push(section_heading(look, "CURSOR", first));
        first = false;
        out.push(card);
    }

    if matches("input reset defaults restore edit input.toml config file editor") {
        let is_default = state.input_config.config == InputConfig::default();
        out.push(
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
                )),
        );
    }

    let _ = first;
    out
}

fn keyboard_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let mut cards = Vec::new();
    let kb_device_match = !needle.is_empty() && keyboard_dynamic_matches(state, needle);

    if let Some(layouts_card) =
        xkb_layouts_card(state, look, needle, matches, kb_device_match, menu_layer)
    {
        cards.push(layouts_card);
    }

    if let Some(options_repeat_card) =
        xkb_options_and_repeat_card(state, look, matches, kb_device_match, menu_layer)
    {
        cards.push(options_repeat_card);
    }

    cards
}

fn xkb_layouts_card(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
    kb_device_match: bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let layout_section_match = matches("input keyboard layouts xkb variant add reorder remove")
        || kb_device_match
        || (!needle.is_empty()
            && COMMON_XKB_LAYOUTS.iter().any(|(code, name)| {
                code.contains(needle) || name.to_ascii_lowercase().contains(needle)
            }));
    if !layout_section_match {
        return None;
    }

    let kb = &state.input_config.config.keyboard;
    let slots = parse_xkb_layouts(&kb.layout, &kb.variant);
    let total = slots.len();
    let c = &look.kit.c;

    let add_options: Vec<ChoiceOption> = COMMON_XKB_LAYOUTS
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
        .collect();

    let add_control = if add_options.is_empty() {
        badge_pill(look, "All added", BadgeTone::Muted)
    } else {
        choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("input-xkb-add-layout"),
                title: Cow::Borrowed("Add Keyboard Layout"),
                current: "+ Add Keyboard Layout".to_owned(),
                disabled: false,
                options: add_options,
            },
            menu_layer,
        )
    };

    let count_text = if total == 1 {
        "1 layout".to_owned()
    } else {
        format!("{total} layouts")
    };

    let mut rows: Vec<Option<El>> = Vec::with_capacity(total + 1);
    rows.push(Some(
        row()
            .key("input-xkb-layouts-header")
            .w_full()
            .px(18.0)
            .py(12.0)
            .gap(look.space.md)
            .items_center()
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        row()
                            .gap(look.space.sm)
                            .items_center()
                            .child(
                                text("Keyboard Layouts")
                                    .font(row_title_font(look))
                                    .color(c.text_base),
                            )
                            .child(badge_pill(look, count_text, BadgeTone::Muted)),
                    )
                    .child(
                        text("Ordered XKB layouts applied to the compositor seat.")
                            .font(row_desc_font(look))
                            .color(c.text_muted),
                    ),
            )
            .child(add_control),
    ));

    let active_idx = state.input_config.active_layout_index as usize;
    for (idx, slot) in slots.iter().enumerate() {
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

        let up_btn = icon_button(
            look,
            format!("input-xkb-up-{idx}"),
            format!("Move {layout_label} up"),
            IconName::ChevronUp,
            idx == 0,
            move |s, _| {
                s.update_input_config(|cfg| {
                    move_xkb_layout(&mut cfg.keyboard, idx, -1);
                });
            },
        );

        let down_btn = icon_button(
            look,
            format!("input-xkb-down-{idx}"),
            format!("Move {layout_label} down"),
            IconName::ChevronDown,
            idx + 1 >= total,
            move |s, _| {
                s.update_input_config(|cfg| {
                    move_xkb_layout(&mut cfg.keyboard, idx, 1);
                });
            },
        );

        let remove_btn = icon_button(
            look,
            format!("input-xkb-remove-{idx}"),
            format!("Remove {layout_label}"),
            IconName::Trash,
            total <= 1,
            move |s, _| {
                s.update_input_config(|cfg| {
                    remove_xkb_layout(&mut cfg.keyboard, idx);
                });
            },
        );

        let icon_color = if idx == active_idx {
            c.icon_accent
        } else {
            c.icon_muted
        };

        let mut label_cluster = row()
            .grow(1.0)
            .min_w(0.0)
            .gap(look.space.sm)
            .items_center()
            .child(look.icon_el(IconName::Keyboard, 15.0, icon_color))
            .child(
                text(layout_label)
                    .font(body_font(look))
                    .color(c.text_base)
                    .truncate(),
            );

        if !slot.variant.is_empty() {
            label_cluster = label_cluster.child(badge_pill(look, &slot.variant, BadgeTone::Accent));
        }

        let controls = row()
            .gap(6.0)
            .items_center()
            .child(variant_menu)
            .child(up_btn)
            .child(down_btn)
            .child(remove_btn);

        rows.push(Some(
            row()
                .key(format!("input-xkb-layout-{idx}-{}", slot.code))
                .w_full()
                .px(18.0)
                .py(10.0)
                .gap(look.space.md)
                .items_center()
                .child(label_cluster)
                .child(controls),
        ));
    }

    group_card(look, rows)
}

fn xkb_options_and_repeat_card(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
    kb_device_match: bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let kb = &state.input_config.config.keyboard;
    let mut rows: Vec<Option<El>> = Vec::new();

    if kb_device_match
        || matches("input keyboard xkb options caps lock behavior escape ctrl swap nocaps")
    {
        let current_tok = active_xkb_option(&kb.options, CAPS_LOCK_TOKENS);
        let current_label = option_label_for_token(CAPS_LOCK_OPTIONS, current_tok);
        let options = CAPS_LOCK_OPTIONS
            .iter()
            .map(|&(label, token)| {
                ChoiceOption::new(label, current_tok == token, move |s, _| {
                    s.update_input_config(|cfg| {
                        cfg.keyboard.options = replace_xkb_option_group(
                            &cfg.keyboard.options,
                            CAPS_LOCK_TOKENS,
                            token,
                        );
                    });
                })
            })
            .collect();
        let picker = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("input-xkb-caps-lock"),
                title: Cow::Borrowed("Caps Lock Behavior"),
                current: current_label.to_owned(),
                disabled: false,
                options,
            },
            menu_layer,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-xkb-caps-lock",
                "Caps Lock Behavior",
                "Remap Caps Lock to Escape, Ctrl, or swap it with Left Ctrl.",
            )
            .overridden(current_tok.is_some()),
            picker,
        )));
    }

    if kb_device_match
        || matches(
            "input keyboard xkb options layout switch shortcut toggle alt+shift super+space caps lock",
        )
    {
        let current_tok = active_xkb_option(&kb.options, LAYOUT_SWITCH_TOKENS);
        let current_label = option_label_for_token(LAYOUT_SWITCH_OPTIONS, current_tok);
        let options = LAYOUT_SWITCH_OPTIONS
            .iter()
            .map(|&(label, token)| {
                ChoiceOption::new(label, current_tok == token, move |s, _| {
                    s.update_input_config(|cfg| {
                        cfg.keyboard.options = replace_xkb_option_group(
                            &cfg.keyboard.options,
                            LAYOUT_SWITCH_TOKENS,
                            token,
                        );
                    });
                })
            })
            .collect();
        let picker = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("input-xkb-layout-switch"),
                title: Cow::Borrowed("Layout Switch Shortcut"),
                current: current_label.to_owned(),
                disabled: false,
                options,
            },
            menu_layer,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-xkb-layout-switch",
                "Layout Switch Shortcut",
                "Key combination used to cycle between configured keyboard layouts.",
            )
            .overridden(current_tok.is_some()),
            picker,
        )));
    }

    if kb_device_match
        || matches("input keyboard xkb options compose key right alt right ctrl menu multi_key")
    {
        let current_tok = active_xkb_option(&kb.options, COMPOSE_KEY_TOKENS);
        let current_label = option_label_for_token(COMPOSE_KEY_OPTIONS, current_tok);
        let options = COMPOSE_KEY_OPTIONS
            .iter()
            .map(|&(label, token)| {
                ChoiceOption::new(label, current_tok == token, move |s, _| {
                    s.update_input_config(|cfg| {
                        cfg.keyboard.options = replace_xkb_option_group(
                            &cfg.keyboard.options,
                            COMPOSE_KEY_TOKENS,
                            token,
                        );
                    });
                })
            })
            .collect();
        let picker = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("input-xkb-compose-key"),
                title: Cow::Borrowed("Compose Key"),
                current: current_label.to_owned(),
                disabled: false,
                options,
            },
            menu_layer,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-xkb-compose-key",
                "Compose Key",
                "Key used to enter accented characters and typographic symbols.",
            )
            .overridden(current_tok.is_some()),
            picker,
        )));
    }

    if kb_device_match || matches("input keyboard repeat delay ms hold timing") {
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
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-keyboard-repeat-delay",
                "Repeat Delay",
                "Time a key must be held before repeating begins (150–1000 ms, default 250 ms).",
            )
            .overridden(kb.repeat_delay != DEFAULT_REPEAT_DELAY_MS),
            control,
        )));
    }

    if kb_device_match || matches("input keyboard repeat rate hz speed characters per second") {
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
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-keyboard-repeat-rate",
                "Repeat Rate",
                "Key repeat frequency while a key is held down (5–80 Hz, default 35 Hz).",
            )
            .overridden(kb.repeat_rate != DEFAULT_REPEAT_RATE),
            control,
        )));
    }

    group_card(look, rows)
}

fn mouse_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let pointer = &state.input_config.config.pointer;
    let device_match = !needle.is_empty() && mouse_dynamic_matches(state, needle);
    let mut rows: Vec<Option<El>> = Vec::new();

    if device_match || matches("input mouse pointer acceleration speed sensitivity") {
        let control = keyed_slider_control(
            state,
            look,
            "input-mouse-accel-speed".to_owned(),
            "Pointer Acceleration Speed".to_owned(),
            pointer.accel_speed,
            Range::new(-1.0, 1.0, 0.05).page(0.25),
            "",
            |s, val, _| {
                let speed = snap_zero_speed(val);
                s.update_input_config(|cfg| cfg.pointer.accel_speed = speed);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-mouse-accel-speed",
                "Pointer Acceleration Speed",
                "Adjust external mouse pointer speed from -1.00 (slowest) to +1.00 (fastest), snapping at 0.00.",
            )
            .overridden((pointer.accel_speed - DEFAULT_ACCEL_SPEED).abs() > 1e-4),
            control,
        )));
    }

    if device_match || matches("input mouse pointer acceleration profile adaptive flat raw linear")
    {
        let current = pointer.accel_profile;
        let control = segmented_toggles(
            look,
            "input-mouse-accel-profile",
            vec![
                (
                    "Adaptive",
                    current == AccelProfile::Adaptive,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_input_config(|cfg| {
                            cfg.pointer.accel_profile = AccelProfile::Adaptive;
                        });
                    }) as PickHandler,
                ),
                (
                    "Flat",
                    current == AccelProfile::Flat,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_input_config(|cfg| {
                            cfg.pointer.accel_profile = AccelProfile::Flat;
                        });
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-mouse-accel-profile",
                "Acceleration Profile",
                "Adaptive scales pointer speed with velocity; Flat applies 1:1 linear motion.",
            )
            .overridden(current != AccelProfile::Adaptive),
            control,
        )));
    }

    if device_match || matches("input mouse natural scroll natural scrolling invert wheel") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "input-mouse-natural-scroll",
                "Natural Scrolling",
                "Invert mouse wheel scrolling so content moves in the same direction as the wheel.",
            )
            .overridden(pointer.natural_scroll),
            pointer.natural_scroll,
            |s, enabled, _| {
                s.update_input_config(|cfg| cfg.pointer.natural_scroll = enabled);
            },
        )));
    }

    if device_match || matches("input mouse left handed mode swap primary buttons") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "input-mouse-left-handed",
                "Left-Handed Mode",
                "Swap primary left and secondary right mouse buttons.",
            )
            .overridden(pointer.left_handed),
            pointer.left_handed,
            |s, enabled, _| {
                s.update_input_config(|cfg| cfg.pointer.left_handed = enabled);
            },
        )));
    }

    if device_match || matches("input mouse middle click emulation button") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "input-mouse-middle-emulation",
                "Middle Click Emulation",
                "Press left and right buttons simultaneously to trigger a middle click.",
            )
            .overridden(pointer.middle_emulation),
            pointer.middle_emulation,
            |s, enabled, _| {
                s.update_input_config(|cfg| cfg.pointer.middle_emulation = enabled);
            },
        )));
    }

    group_card(look, rows)
}

fn touchpad_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let tp = &state.input_config.config.touchpad;
    let device_match = !needle.is_empty() && touchpad_dynamic_matches(state, needle);
    let mut rows: Vec<Option<El>> = Vec::new();

    if device_match || matches("input touchpad tap to click") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "input-touchpad-tap",
                "Tap-to-Click",
                "Tap the touchpad with one, two, or three fingers to click.",
            )
            .overridden(!tp.tap),
            tp.tap,
            |s, enabled, _| {
                s.update_input_config(|cfg| cfg.touchpad.tap = enabled);
            },
        )));
    }

    if device_match || matches("input touchpad tap and drag gesture") {
        let disabled = !tp.tap;
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "input-touchpad-tap-and-drag",
                "Tap-and-Drag",
                "Double-tap and hold to drag windows, sliders, or selections.",
            )
            .indented()
            .disabled(disabled)
            .overridden(tp.tap && !tp.tap_and_drag),
            tp.tap && tp.tap_and_drag,
            |s, enabled, _| {
                s.update_input_config(|cfg| cfg.touchpad.tap_and_drag = enabled);
            },
        )));
    }

    if device_match || matches("input touchpad natural scroll natural scrolling invert") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "input-touchpad-natural-scroll",
                "Natural Scrolling",
                "Scroll content in the same direction as finger movement.",
            )
            .overridden(!tp.natural_scroll),
            tp.natural_scroll,
            |s, enabled, _| {
                s.update_input_config(|cfg| cfg.touchpad.natural_scroll = enabled);
            },
        )));
    }

    if device_match || matches("input touchpad click method clickfinger button areas clickpad") {
        let current = tp.click_method;
        let control = segmented_toggles(
            look,
            "input-touchpad-click-method",
            vec![
                (
                    "Clickfinger",
                    current == ClickMethod::Clickfinger,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_input_config(|cfg| {
                            cfg.touchpad.click_method = ClickMethod::Clickfinger;
                        });
                    }) as PickHandler,
                ),
                (
                    "Button Areas",
                    current == ClickMethod::ButtonAreas,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_input_config(|cfg| {
                            cfg.touchpad.click_method = ClickMethod::ButtonAreas;
                        });
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-touchpad-click-method",
                "Click Method",
                "Clickfinger uses finger count anywhere; Button Areas maps bottom corners.",
            )
            .overridden(current != ClickMethod::Clickfinger),
            control,
        )));
    }

    if device_match || matches("input touchpad scroll method two-finger edge") {
        let current = tp.scroll_method;
        let control = segmented_toggles(
            look,
            "input-touchpad-scroll-method",
            vec![
                (
                    "Two-Finger",
                    current == ScrollMethod::TwoFinger,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_input_config(|cfg| {
                            cfg.touchpad.scroll_method = ScrollMethod::TwoFinger;
                        });
                    }) as PickHandler,
                ),
                (
                    "Edge",
                    current == ScrollMethod::Edge,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.update_input_config(|cfg| {
                            cfg.touchpad.scroll_method = ScrollMethod::Edge;
                        });
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-touchpad-scroll-method",
                "Scroll Method",
                "Choose between two-finger drag scrolling or single-finger right-edge scrolling.",
            )
            .overridden(current != ScrollMethod::TwoFinger),
            control,
        )));
    }

    if device_match || matches("input touchpad dwt disable while typing palm rejection") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "input-touchpad-dwt",
                "Disable While Typing",
                "Temporarily ignore accidental touchpad input while typing on the keyboard.",
            )
            .overridden(!tp.dwt),
            tp.dwt,
            |s, enabled, _| {
                s.update_input_config(|cfg| cfg.touchpad.dwt = enabled);
            },
        )));
    }

    if device_match || matches("input touchpad speed pointer acceleration sensitivity") {
        let control = keyed_slider_control(
            state,
            look,
            "input-touchpad-accel-speed".to_owned(),
            "Touchpad Speed".to_owned(),
            tp.accel_speed,
            Range::new(-1.0, 1.0, 0.05).page(0.25),
            "",
            |s, val, _| {
                let speed = snap_zero_speed(val);
                s.update_input_config(|cfg| cfg.touchpad.accel_speed = speed);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-touchpad-accel-speed",
                "Touchpad Speed",
                "Adjust touchpad pointer speed from -1.00 to +1.00, snapping at 0.00.",
            )
            .overridden((tp.accel_speed - DEFAULT_ACCEL_SPEED).abs() > 1e-4),
            control,
        )));
    }

    group_card(look, rows)
}

fn cursor_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let cursor = &state.input_config.config.cursor;
    let theme_dynamic = !needle.is_empty() && cursor_dynamic_matches(state, needle);
    let mut rows: Vec<Option<El>> = Vec::new();

    if theme_dynamic || matches("input cursor theme xcursor pointer icon") {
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
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-cursor-theme",
                "Cursor Theme",
                "Installed XCursor theme discovered from XDG icon directories.",
            )
            .overridden(current_theme.is_some()),
            picker,
        )));
    }

    if matches("input cursor size px pixels pointer scale") {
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
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "input-cursor-size",
                "Cursor Size",
                "Pointer logical size in pixels (default 24 px).",
            )
            .overridden(cursor.size.is_some_and(|s| s != DEFAULT_CURSOR_SIZE)),
            strip,
        )));
    }

    group_card(look, rows)
}

fn parse_xkb_layouts(layout: &str, variant: &str) -> Vec<XkbLayoutSlot> {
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

fn add_xkb_layout(kb: &mut KeyboardConfig, code: &str) -> bool {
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

fn format_xkb_layout_label(code: &str) -> String {
    let lower = code.trim().to_ascii_lowercase();
    if let Some(&(_, name)) = COMMON_XKB_LAYOUTS.iter().find(|&&(c, _)| c == lower) {
        format!("{lower} \u{2014} {name}")
    } else {
        code.trim().to_owned()
    }
}

fn variants_for_layout(code: &str) -> &'static [(&'static str, &'static str)] {
    match code.trim().to_ascii_lowercase().as_str() {
        "us" => &[
            ("", "Default"),
            ("intl", "International (intl)"),
            ("altgr-intl", "AltGr International"),
            ("dvorak", "Dvorak"),
            ("colemak", "Colemak"),
            ("colemak_dh", "Colemak-DH"),
            ("workman", "Workman"),
            ("mac", "Macintosh"),
        ],
        "gb" => &[
            ("", "Default"),
            ("extd", "Extended (WinKeys)"),
            ("dvorak", "Dvorak"),
            ("colemak", "Colemak"),
            ("mac", "Macintosh"),
        ],
        "de" => &[
            ("", "Default"),
            ("nodeadkeys", "No dead keys"),
            ("neo", "Neo 2"),
            ("qwerty", "QWERTY"),
            ("mac", "Macintosh"),
        ],
        "fr" => &[
            ("", "Default"),
            ("oss", "Alternative (OSS)"),
            ("latin9", "Latin-9"),
            ("bepo", "B\u{00c9}PO"),
            ("nodeadkeys", "No dead keys"),
            ("mac", "Macintosh"),
        ],
        "es" => &[
            ("", "Default"),
            ("nodeadkeys", "No dead keys"),
            ("deadtilde", "Dead tilde"),
            ("dvorak", "Dvorak"),
            ("mac", "Macintosh"),
        ],
        "it" => &[
            ("", "Default"),
            ("nodeadkeys", "No dead keys"),
            ("us", "US"),
            ("mac", "Macintosh"),
        ],
        "pt" => &[
            ("", "Default"),
            ("nodeadkeys", "No dead keys"),
            ("mac", "Macintosh"),
        ],
        "pl" => &[
            ("", "Default"),
            ("qwertz", "QWERTZ"),
            ("dvorak", "Dvorak"),
            ("colemak", "Colemak"),
        ],
        "ru" => &[
            ("", "Default"),
            ("phonetic", "Phonetic"),
            ("typewriter", "Typewriter"),
            ("mac", "Macintosh"),
        ],
        "jp" => &[
            ("", "Default"),
            ("kana", "Kana"),
            ("OADG109A", "OADG 109A"),
            ("mac", "Macintosh"),
        ],
        "kr" => &[("", "Default"), ("kr104", "101/104-key Compatible")],
        "se" => &[
            ("", "Default"),
            ("nodeadkeys", "No dead keys"),
            ("svdvorak", "Svdvorak"),
            ("mac", "Macintosh"),
        ],
        "no" | "dk" => &[
            ("", "Default"),
            ("nodeadkeys", "No dead keys"),
            ("dvorak", "Dvorak"),
            ("mac", "Macintosh"),
        ],
        "fi" => &[
            ("", "Default"),
            ("classic", "Classic"),
            ("nodeadkeys", "No dead keys"),
            ("mac", "Macintosh"),
        ],
        "nl" => &[("", "Default"), ("std", "Standard"), ("mac", "Macintosh")],
        "ch" => &[
            ("", "Default"),
            ("de_nodeadkeys", "German (no dead keys)"),
            ("fr", "French"),
            ("fr_nodeadkeys", "French (no dead keys)"),
            ("de_mac", "German (Mac)"),
            ("fr_mac", "French (Mac)"),
        ],
        "ca" => &[
            ("", "Default"),
            ("fr", "French"),
            ("multix", "Multilingual"),
            ("eng", "English"),
        ],
        "br" => &[
            ("", "Default"),
            ("nodeadkeys", "No dead keys"),
            ("nativo", "Nativo"),
            ("dvorak", "Dvorak"),
        ],
        "in" => &[
            ("", "Default"),
            ("eng", "English (India)"),
            ("bolnagri", "Hindi (Bolnagri)"),
            ("tam", "Tamil"),
        ],
        "tr" => &[("", "Default"), ("f", "F"), ("alt", "Alt-Q")],
        "ua" => &[
            ("", "Default"),
            ("phonetic", "Phonetic"),
            ("typewriter", "Typewriter"),
            ("homophonic", "Homophonic"),
        ],
        "cz" => &[
            ("", "Default"),
            ("bksl", "With <\\|> key"),
            ("qwerty", "QWERTY"),
            ("ucw", "UCW"),
        ],
        "gr" => &[
            ("", "Default"),
            ("extended", "Extended"),
            ("polytonic", "Polytonic"),
            ("simple", "Simple"),
        ],
        _ => &[
            ("", "Default"),
            ("nodeadkeys", "No dead keys"),
            ("intl", "International (intl)"),
            ("dvorak", "Dvorak"),
            ("colemak", "Colemak"),
            ("mac", "Macintosh"),
        ],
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

fn replace_xkb_option_group(raw: &str, group_tokens: &[&str], selected: Option<&str>) -> String {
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
        if let Some(pos) = inserted_at {
            result.insert(pos, next_tok.to_owned());
        } else {
            result.push(next_tok.to_owned());
        }
    }

    result.join(",")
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

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::SettingsPage;
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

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
}
