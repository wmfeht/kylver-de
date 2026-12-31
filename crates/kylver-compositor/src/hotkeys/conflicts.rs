// SPDX-License-Identifier: MIT

use kylver_luau::WorkflowRegistry;
use kylver_tokens::KeyboardConfig;

use super::trigger::{HotkeyModifiers, HotkeyTrigger, parse_trigger_string_with_mod_mode};

fn parse_layout_switch_option(option: &str) -> Option<HotkeyTrigger> {
    let raw = match option.trim() {
        "grp:win_space_toggle" => "LOGO+space",
        "grp:alt_shift_toggle" => "ALT+Shift_L",
        "grp:ctrl_shift_toggle" => "CTRL+Shift_L",
        "grp:alt_space_toggle" => "ALT+space",
        "grp:ctrl_space_toggle" => "CTRL+space",
        "grp:caps_toggle" => "Caps_Lock",
        _ => return None,
    };
    parse_trigger_string_with_mod_mode(raw, false).ok()
}

fn layout_switch_conflict(keyboard: &KeyboardConfig, target: &HotkeyTrigger) -> bool {
    let layout_count = keyboard
        .layout
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .count();
    if layout_count < 2 {
        return false;
    }
    keyboard
        .options
        .split(',')
        .filter_map(parse_layout_switch_option)
        .any(|switch_trigger| switch_trigger == *target)
}

#[must_use]
pub fn trigger_conflicts_with_compositor(
    registry: &WorkflowRegistry,
    active_layout: &str,
    keyboard: &KeyboardConfig,
    nested_alt_mod: bool,
    target: &HotkeyTrigger,
) -> bool {
    if !matches!(target, HotkeyTrigger::Key { .. }) {
        return false;
    }
    if layout_switch_conflict(keyboard, target) {
        return true;
    }
    let bindings = registry.active_bindings(active_layout);
    for binding in bindings {
        if let Ok(parsed) = parse_trigger_string_with_mod_mode(&binding.chord, nested_alt_mod)
            && triggers_equivalent(&parsed, target)
        {
            return true;
        }
    }
    false
}

const fn triggers_equivalent(left: &HotkeyTrigger, right: &HotkeyTrigger) -> bool {
    match (left, right) {
        (
            HotkeyTrigger::Key {
                modifiers: lm,
                keysym: ls,
            },
            HotkeyTrigger::Key {
                modifiers: rm,
                keysym: rs,
            },
        ) => *ls == *rs && mods_eq(*lm, *rm),
        (
            HotkeyTrigger::Button {
                modifiers: lm,
                button: lb,
            },
            HotkeyTrigger::Button {
                modifiers: rm,
                button: rb,
            },
        ) => *lb == *rb && mods_eq(*lm, *rm),
        _ => false,
    }
}

const fn mods_eq(a: HotkeyModifiers, b: HotkeyModifiers) -> bool {
    a.shift == b.shift && a.ctrl == b.ctrl && a.alt == b.alt && a.super_key == b.super_key
}
