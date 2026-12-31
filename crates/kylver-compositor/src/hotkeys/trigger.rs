// SPDX-License-Identifier: MIT

use smithay::input::keyboard::{Keysym, ModifiersState, xkb};

use kylver_protocol::wayland::server::{
    kylver_portal_hotkey_session_v1::DenyReason as PortalDenyReason,
    xx_hotkey_v1::DenyReason as XxDenyReason,
};

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const BTN_SIDE: u32 = 0x113;
pub const BTN_EXTRA: u32 = 0x114;
pub const BTN_FORWARD: u32 = 0x115;
pub const BTN_BACK: u32 = 0x116;
pub const BTN_TASK: u32 = 0x117;

pub const MOD_SHIFT_BIT: u32 = 1 << 0;
pub const MOD_CTRL_BIT: u32 = 1 << 1;
pub const MOD_ALT_BIT: u32 = 1 << 2;
pub const MOD_SUPER_BIT: u32 = 1 << 3;
const KNOWN_MOD_BITS: u32 = MOD_SHIFT_BIT | MOD_CTRL_BIT | MOD_ALT_BIT | MOD_SUPER_BIT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyDenyReason {
    NotPermitted,
    AlreadyBound,
    Revoked,
    InvalidTrigger,
    LimitExceeded,
}

impl HotkeyDenyReason {
    #[must_use]
    pub const fn to_xx_wire(self) -> XxDenyReason {
        match self {
            Self::NotPermitted => XxDenyReason::NotPermitted,
            Self::AlreadyBound => XxDenyReason::AlreadyBound,
            Self::Revoked => XxDenyReason::Revoked,
            Self::InvalidTrigger | Self::LimitExceeded => XxDenyReason::Unknown,
        }
    }

    #[must_use]
    pub const fn to_portal_wire(self) -> PortalDenyReason {
        match self {
            Self::NotPermitted => PortalDenyReason::NotPermitted,
            Self::AlreadyBound => PortalDenyReason::AlreadyBound,
            Self::Revoked => PortalDenyReason::Revoked,
            Self::InvalidTrigger => PortalDenyReason::InvalidTrigger,
            Self::LimitExceeded => PortalDenyReason::LimitExceeded,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HotkeyModifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

impl HotkeyModifiers {
    #[must_use]
    pub const fn from_modifiers_state(mods: &ModifiersState) -> Self {
        Self {
            shift: mods.shift,
            ctrl: mods.ctrl,
            alt: mods.alt,
            super_key: mods.logo,
        }
    }

    #[must_use]
    pub const fn from_wire_bits(bits: u32) -> Option<Self> {
        if (bits & !KNOWN_MOD_BITS) != 0 {
            return None;
        }
        Some(Self {
            shift: (bits & MOD_SHIFT_BIT) != 0,
            ctrl: (bits & MOD_CTRL_BIT) != 0,
            alt: (bits & MOD_ALT_BIT) != 0,
            super_key: (bits & MOD_SUPER_BIT) != 0,
        })
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.shift && !self.ctrl && !self.alt && !self.super_key
    }

    #[must_use]
    pub const fn has_command_mod(self) -> bool {
        self.ctrl || self.alt || self.super_key
    }

    #[must_use]
    pub const fn without_self_for_keysym(mut self, keysym: u32) -> Self {
        if matches!(
            keysym,
            xkb::keysyms::KEY_Shift_L | xkb::keysyms::KEY_Shift_R
        ) {
            self.shift = false;
        } else if matches!(
            keysym,
            xkb::keysyms::KEY_Control_L | xkb::keysyms::KEY_Control_R
        ) {
            self.ctrl = false;
        } else if matches!(
            keysym,
            xkb::keysyms::KEY_Alt_L
                | xkb::keysyms::KEY_Alt_R
                | xkb::keysyms::KEY_Meta_L
                | xkb::keysyms::KEY_Meta_R
        ) {
            self.alt = false;
        } else if matches!(
            keysym,
            xkb::keysyms::KEY_Super_L
                | xkb::keysyms::KEY_Super_R
                | xkb::keysyms::KEY_Hyper_L
                | xkb::keysyms::KEY_Hyper_R
        ) {
            self.super_key = false;
        }
        self
    }

    fn push_labels(self, out: &mut Vec<&'static str>) {
        if self.ctrl {
            out.push("CTRL");
        }
        if self.alt {
            out.push("ALT");
        }
        if self.shift {
            out.push("SHIFT");
        }
        if self.super_key {
            out.push("LOGO");
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyTrigger {
    Key {
        modifiers: HotkeyModifiers,
        keysym: u32,
    },
    Button {
        modifiers: HotkeyModifiers,
        button: u32,
    },
}

impl HotkeyTrigger {
    #[must_use]
    pub const fn canonical_key(modifiers: HotkeyModifiers, keysym: u32) -> Self {
        let normalized_sym = normalize_keysym(keysym);
        let normalized_mods = if is_modifier_keysym(normalized_sym) {
            modifiers.without_self_for_keysym(normalized_sym)
        } else {
            modifiers
        };
        Self::Key {
            modifiers: normalized_mods,
            keysym: normalized_sym,
        }
    }

    #[must_use]
    pub const fn canonical_button(modifiers: HotkeyModifiers, button: u32) -> Self {
        Self::Button { modifiers, button }
    }

    #[must_use]
    pub const fn is_lone_modifier_tap(self) -> bool {
        matches!(
            self,
            Self::Key { modifiers, keysym }
                if is_modifier_keysym(keysym) && modifiers.without_self_for_keysym(keysym).is_empty()
        )
    }

    #[must_use]
    pub const fn is_button(self) -> bool {
        matches!(self, Self::Button { .. })
    }

    #[must_use]
    pub fn format_canonical(self) -> String {
        let mut parts = Vec::with_capacity(5);
        match self {
            Self::Key { modifiers, keysym } => {
                modifiers.push_labels(&mut parts);
                let name = xkb::keysym_get_name(Keysym::new(keysym));
                if name.is_empty() {
                    parts.push("NoSymbol");
                    return parts.join("+");
                }
                let mut out = parts.join("+");
                if !out.is_empty() {
                    out.push('+');
                }
                out.push_str(&name);
                out
            }
            Self::Button { modifiers, button } => {
                modifiers.push_labels(&mut parts);
                if let Some(btn_name) = button_name(button) {
                    parts.push(btn_name);
                    return parts.join("+");
                }
                let mut out = parts.join("+");
                if !out.is_empty() {
                    out.push('+');
                }
                out.push_str(&format!("BTN_{button:#x}"));
                out
            }
        }
    }
}

#[must_use]
pub const fn normalize_keysym(keysym: u32) -> u32 {
    if keysym >= b'A' as u32 && keysym <= b'Z' as u32 {
        keysym + 32
    } else if keysym == xkb::keysyms::KEY_ISO_Left_Tab {
        xkb::keysyms::KEY_Tab
    } else {
        keysym
    }
}

#[must_use]
pub const fn is_primary_mouse_button(button: u32) -> bool {
    matches!(button, BTN_LEFT | BTN_RIGHT | BTN_MIDDLE)
}

#[must_use]
pub const fn is_auxiliary_mouse_button(button: u32) -> bool {
    matches!(
        button,
        BTN_SIDE | BTN_EXTRA | BTN_FORWARD | BTN_BACK | BTN_TASK
    )
}

#[must_use]
pub const fn is_modifier_keysym(keysym: u32) -> bool {
    matches!(
        keysym,
        xkb::keysyms::KEY_Shift_L
            | xkb::keysyms::KEY_Shift_R
            | xkb::keysyms::KEY_Control_L
            | xkb::keysyms::KEY_Control_R
            | xkb::keysyms::KEY_Alt_L
            | xkb::keysyms::KEY_Alt_R
            | xkb::keysyms::KEY_Meta_L
            | xkb::keysyms::KEY_Meta_R
            | xkb::keysyms::KEY_Super_L
            | xkb::keysyms::KEY_Super_R
            | xkb::keysyms::KEY_Hyper_L
            | xkb::keysyms::KEY_Hyper_R
    )
}

#[must_use]
pub const fn is_dead_keysym(keysym: u32) -> bool {
    matches!(keysym, 0xfe50..=0xfe9f)
}

#[must_use]
pub const fn is_keypad_keysym(keysym: u32) -> bool {
    matches!(keysym, 0xff80..=0xffb9)
}

#[must_use]
pub fn is_functional_keysym(keysym: u32) -> bool {
    let is_fn_key = matches!(keysym, 0xffbe..=0xffd5); // F1..=F24
    let is_nav = matches!(
        keysym,
        xkb::keysyms::KEY_Escape
            | xkb::keysyms::KEY_Home
            | xkb::keysyms::KEY_End
            | xkb::keysyms::KEY_Prior
            | xkb::keysyms::KEY_Next
            | xkb::keysyms::KEY_Left
            | xkb::keysyms::KEY_Up
            | xkb::keysyms::KEY_Right
            | xkb::keysyms::KEY_Down
            | xkb::keysyms::KEY_Insert
            | xkb::keysyms::KEY_Delete
            | xkb::keysyms::KEY_Print
            | xkb::keysyms::KEY_Pause
            | xkb::keysyms::KEY_Break
            | xkb::keysyms::KEY_Menu
            | xkb::keysyms::KEY_Sys_Req
    );
    let is_xf86 = matches!(keysym, 0x1008_0001..=0x1008_ffff)
        || xkb::keysym_get_name(Keysym::new(keysym))
            .as_bytes()
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"xf86"));
    is_fn_key || is_nav || is_xf86
}

pub fn check_safe_trigger(trigger: HotkeyTrigger) -> Result<(), (HotkeyDenyReason, &'static str)> {
    match trigger {
        HotkeyTrigger::Button { button, .. } => {
            if is_primary_mouse_button(button) {
                Err((
                    HotkeyDenyReason::NotPermitted,
                    "primary mouse buttons (LEFT/RIGHT/MIDDLE) cannot be bound globally",
                ))
            } else if is_auxiliary_mouse_button(button) {
                Ok(())
            } else {
                Err((
                    HotkeyDenyReason::NotPermitted,
                    "only auxiliary mouse buttons (BTN_SIDE/BTN_EXTRA/BTN_FORWARD/BTN_BACK/BTN_TASK) are permitted",
                ))
            }
        }
        HotkeyTrigger::Key { modifiers, keysym } => {
            if keysym == xkb::keysyms::KEY_NoSymbol || keysym == 0 {
                return Err((
                    HotkeyDenyReason::InvalidTrigger,
                    "keysym must not be empty or NoSymbol",
                ));
            }
            if is_dead_keysym(keysym) {
                return Err((
                    HotkeyDenyReason::NotPermitted,
                    "dead keys cannot be bound globally",
                ));
            }
            if trigger.is_lone_modifier_tap()
                || modifiers.has_command_mod()
                || is_keypad_keysym(keysym)
                || is_functional_keysym(keysym)
            {
                Ok(())
            } else {
                Err((
                    HotkeyDenyReason::NotPermitted,
                    "key trigger requires Ctrl, Alt, or Super unless it is a lone modifier, keypad, function, media, or navigation key",
                ))
            }
        }
    }
}

#[must_use]
pub const fn button_name(button: u32) -> Option<&'static str> {
    match button {
        BTN_LEFT => Some("BTN_LEFT"),
        BTN_RIGHT => Some("BTN_RIGHT"),
        BTN_MIDDLE => Some("BTN_MIDDLE"),
        BTN_SIDE => Some("BTN_SIDE"),
        BTN_EXTRA => Some("BTN_EXTRA"),
        BTN_FORWARD => Some("BTN_FORWARD"),
        BTN_BACK => Some("BTN_BACK"),
        BTN_TASK => Some("BTN_TASK"),
        _ => None,
    }
}

#[must_use]
pub fn parse_button_token(token: &str) -> Option<u32> {
    match token.trim().to_ascii_uppercase().as_str() {
        "BTN_LEFT" | "MOUSE1" | "BUTTON1" => Some(BTN_LEFT),
        "BTN_RIGHT" | "MOUSE2" | "BUTTON3" => Some(BTN_RIGHT),
        "BTN_MIDDLE" | "MOUSE3" | "BUTTON2" => Some(BTN_MIDDLE),
        "BTN_SIDE" | "MOUSE4" | "BUTTON8" => Some(BTN_SIDE),
        "BTN_EXTRA" | "MOUSE5" | "BUTTON9" => Some(BTN_EXTRA),
        "BTN_FORWARD" => Some(BTN_FORWARD),
        "BTN_BACK" => Some(BTN_BACK),
        "BTN_TASK" => Some(BTN_TASK),
        _ => None,
    }
}

fn parse_modifier_token(token: &str, mods: &mut HotkeyModifiers, nested_alt_mod: bool) -> bool {
    match token.to_ascii_uppercase().as_str() {
        "CTRL" | "CONTROL" => mods.ctrl = true,
        "ALT" => mods.alt = true,
        "SHIFT" => mods.shift = true,
        "LOGO" | "SUPER" | "META" => mods.super_key = true,
        "MOD" => {
            if nested_alt_mod {
                mods.alt = true;
            } else {
                mods.super_key = true;
            }
        }
        _ => return false,
    }
    true
}

fn keysym_from_token(token: &str) -> Option<u32> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = match trimmed.to_ascii_lowercase().as_str() {
        "esc" => "Escape",
        "enter" => "Return",
        "pgup" | "pageup" | "page_up" => "Prior",
        "pgdn" | "pagedown" | "page_down" => "Next",
        "del" => "Delete",
        "ins" => "Insert",
        "space" => "space",
        "plus" => "plus",
        "minus" => "minus",
        _ => trimmed,
    };
    let exact = xkb::keysym_from_name(normalized, xkb::KEYSYM_NO_FLAGS);
    if exact.raw() != xkb::keysyms::KEY_NoSymbol {
        return Some(exact.raw());
    }
    let folded = xkb::keysym_from_name(normalized, xkb::KEYSYM_CASE_INSENSITIVE);
    (folded.raw() != xkb::keysyms::KEY_NoSymbol).then_some(folded.raw())
}

fn lone_modifier_keysym(token: &str) -> Option<u32> {
    match token.to_ascii_uppercase().as_str() {
        "SHIFT" | "SHIFT_L" => Some(xkb::keysyms::KEY_Shift_L),
        "SHIFT_R" => Some(xkb::keysyms::KEY_Shift_R),
        "CTRL" | "CONTROL" | "CONTROL_L" => Some(xkb::keysyms::KEY_Control_L),
        "CONTROL_R" => Some(xkb::keysyms::KEY_Control_R),
        "ALT" | "ALT_L" => Some(xkb::keysyms::KEY_Alt_L),
        "ALT_R" => Some(xkb::keysyms::KEY_Alt_R),
        "SUPER" | "LOGO" | "SUPER_L" => Some(xkb::keysyms::KEY_Super_L),
        "SUPER_R" => Some(xkb::keysyms::KEY_Super_R),
        "META_L" => Some(xkb::keysyms::KEY_Meta_L),
        "META_R" => Some(xkb::keysyms::KEY_Meta_R),
        _ => None,
    }
}

pub fn parse_trigger_string(raw: &str) -> Result<HotkeyTrigger, String> {
    parse_trigger_string_with_mod_mode(raw, false)
}

pub fn parse_trigger_string_with_mod_mode(
    raw: &str,
    nested_alt_mod: bool,
) -> Result<HotkeyTrigger, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("trigger string is empty".to_owned());
    }
    let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    if parts.iter().any(|part| part.is_empty()) {
        return Err(format!("malformed `+` separator in trigger `{trimmed}`"));
    }
    let (key_token, mod_tokens) = parts
        .split_last()
        .ok_or_else(|| "trigger string is empty".to_owned())?;
    let mut modifiers = HotkeyModifiers::default();
    for token in mod_tokens {
        if !parse_modifier_token(token, &mut modifiers, nested_alt_mod) {
            return Err(format!("unknown modifier `{token}` in trigger `{trimmed}`"));
        }
    }
    if let Some(button) = parse_button_token(key_token) {
        return Ok(HotkeyTrigger::canonical_button(modifiers, button));
    }
    if mod_tokens.is_empty()
        && let Some(mod_sym) = lone_modifier_keysym(key_token)
    {
        return Ok(HotkeyTrigger::canonical_key(
            HotkeyModifiers::default(),
            mod_sym,
        ));
    }
    if let Some(keysym) = keysym_from_token(key_token) {
        return Ok(HotkeyTrigger::canonical_key(modifiers, keysym));
    }
    Err(format!(
        "unknown key or button `{key_token}` in trigger `{trimmed}`"
    ))
}
