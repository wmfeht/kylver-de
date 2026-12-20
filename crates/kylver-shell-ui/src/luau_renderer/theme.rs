// SPDX-License-Identifier: MIT

//! Semantic colors, icon aliases and font families.

use kylver_kit::fonts::active_nerd_font_family;
use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use rune::{Color, Family};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Resolves a semantic color token (e.g. `"accent"`, `"bar.bg"`, `"text.muted"`) or `#rrggbb[aa]`
/// hex string into a linear-light [`rune::Color`].
#[must_use]
pub fn resolve_color(token: &str, look: &KylverLook) -> Color {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return look.text_base;
    }
    if trimmed.starts_with('#')
        && let Some(parsed) = parse_hex_color(trimmed)
    {
        return parsed;
    }

    let c = &look.kit.c;
    match trimmed.to_ascii_lowercase().as_str() {
        "transparent" | "none" => Color::TRANSPARENT,
        "white" => Color::WHITE,
        "black" => Color::BLACK,
        "bg" | "bg.base" | "surface.base" => c.bg_base,
        "surface.opaque" => look.transparency.opaque(look.bg_base),
        "surface.deep" | "bg.deep" => Color {
            r: (look.bg_base.r * 0.72).clamp(0.0, 1.0),
            g: (look.bg_base.g * 0.72).clamp(0.0, 1.0),
            b: (look.bg_base.b * 0.72).clamp(0.0, 1.0),
            a: c.bg_base.a,
        },
        "bg.raised" | "surface.raised" => c.surface_raised,
        "bar.bg" | "surface.bar" => look.bg_bar,
        "bar.fg" | "popup.fg" => look.text_strong,
        "bg.elevated" | "surface.elevated" | "card.bg" => c.layer_02,
        "popup.bg" | "panel.bg" | "surface.overlay" | "overlay.bg" => {
            look.transparency.panel_fill(look.bg_overlay)
        }
        "scrim" | "surface.scrim" => look.bg_scrim,
        "muted.bg" | "fill.muted" => look.fill.muted,
        "highlight" | "fill.highlight" => look.fill.highlight,
        "hover" | "bg.hover" => c.hover,
        "pressed" | "bg.pressed" => c.pressed,
        "accent" | "surface.accent" | "bg.accent" => look.accent,
        "accent.bg" | "accent.subtle" | "accent.muted" => look.kit.alpha(look.accent, 0.16),
        "accent.fg" | "text.accent" => look.text_accent,
        "border" | "border.base" | "popup.border" => look.border_base,
        "border.subtle" | "border.muted" => look.border_subtle,
        "border.strong" => c.border_strong,
        "border.accent" => look.border_accent,
        "border.danger" => look.border_danger,
        "text" | "text.base" | "fg" | "foreground" => look.text_base,
        "text.strong" | "text.primary" => look.text_strong,
        "text.muted" | "text.secondary" | "muted" => look.text_muted,
        "text.weak" | "text.subtle" => c.text_weak,
        "text.faint" | "text.disabled" => c.text_faint,
        "text.inverse" => c.text_inverse,
        "danger" | "error" | "text.danger" | "status.danger" | "red" => look.text_danger,
        "danger.bg" | "status.danger.bg" => look.kit.alpha(look.text_danger, 0.18),
        "warning" | "warn" | "text.warning" | "status.warning" | "urgent" | "yellow" => {
            look.text_warning
        }
        "warning.bg" | "status.warning.bg" | "urgent.bg" => look.kit.alpha(look.text_warning, 0.18),
        "success" | "ok" | "text.success" | "status.success" | "green" => look.text_success,
        "success.bg" | "status.success.bg" => look.kit.alpha(look.text_success, 0.18),
        _ => look.text_base,
    }
}

/// Parses `#rgb`, `#rgba`, `#rrggbb`, or `#rrggbbaa` hex strings into a [`rune::Color`].
#[must_use]
pub fn parse_hex_color(raw: &str) -> Option<Color> {
    let hex = raw.trim().strip_prefix('#')?;
    if !hex.is_ascii() {
        return None;
    }
    let (r, g, b, a) = match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            (r, g, b, 255)
        }
        4 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
            (r, g, b, a)
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            (r, g, b, 255)
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            (r, g, b, a)
        }
        _ => return None,
    };
    Some(Color {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: f32::from(a) / 255.0,
    })
}

/// Resolves a named icon string (canonical [`IconName`] IDs plus common Lucide/shell aliases) to
/// a bundled [`IconName`].
#[must_use]
pub fn resolve_named_icon(name: &str) -> Option<IconName> {
    if let Some(exact) = IconName::from_id(name) {
        return Some(exact);
    }
    let normalized = name.trim().to_ascii_lowercase().replace('_', "-");
    match normalized.as_str() {
        "audio" | "speaker" | "volume" | "volume-2" | "volume-high" => Some(IconName::Volume),
        "volume-1" => Some(IconName::VolumeLow),
        "volume-x" | "mute" | "muted" => Some(IconName::VolumeMute),
        "mic" | "microphone" => Some(IconName::Mic),
        "mic-off" => Some(IconName::MicOff),
        "network" => Some(IconName::Network),
        "wifi" => Some(IconName::Wifi),
        "wifi-off" | "offline" => Some(IconName::WifiOff),
        "ethernet" | "wired" => Some(IconName::Ethernet),
        "bluetooth" => Some(IconName::Bluetooth),
        "bluetooth-off" => Some(IconName::BluetoothOff),
        "battery" | "battery-full" => Some(IconName::Battery),
        "battery-low" => Some(IconName::BatteryLow),
        "battery-charging" => Some(IconName::BatteryCharging),
        "notifications" | "notification" => Some(IconName::Bell),
        "dnd" | "do-not-disturb" => Some(IconName::BellOff),
        "close" | "x" | "dismiss" => Some(IconName::Close),
        "check" | "done" => Some(IconName::Check),
        "plus" | "add" => Some(IconName::Plus),
        "trash" | "delete" => Some(IconName::Trash),
        "play" => Some(IconName::Play),
        "pause" => Some(IconName::Pause),
        "next" | "skip-forward" => Some(IconName::SkipForward),
        "previous" | "prev" | "skip-back" => Some(IconName::SkipBack),
        "power" | "shutdown" => Some(IconName::Power),
        "lock" => Some(IconName::Lock),
        "clipboard" => Some(IconName::Clipboard),
        "copy" => Some(IconName::Copy),
        "moon" | "dark" => Some(IconName::Moon),
        "refresh" | "reload" => Some(IconName::Refresh),
        "alert-triangle" | "warn" => Some(IconName::Warning),
        _ => None,
    }
}

/// Upper bound on distinct custom font-family names interned by [`resolve_font_family`].
const MAX_INTERNED_FONT_FAMILIES: usize = 128;

fn intern_font_family(name: &str, fallback: &'static str) -> &'static str {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return fallback;
    }
    if trimmed.eq_ignore_ascii_case(kylver_kit::fonts::DEFAULT_UI_FONT_FAMILY) {
        return kylver_kit::fonts::DEFAULT_UI_FONT_FAMILY;
    }
    if trimmed.eq_ignore_ascii_case(kylver_kit::fonts::DEFAULT_MONO_FONT_FAMILY) {
        return kylver_kit::fonts::DEFAULT_MONO_FONT_FAMILY;
    }
    let nerd = active_nerd_font_family();
    if trimmed.eq_ignore_ascii_case(nerd) {
        return nerd;
    }
    static CACHE: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&interned) = guard.get(trimmed) {
        return interned;
    }
    if guard.len() >= MAX_INTERNED_FONT_FAMILIES {
        return fallback;
    }
    let leaked: &'static str = Box::leak(trimmed.to_owned().into_boxed_str());
    guard.insert(trimmed.to_owned(), leaked);
    leaked
}

/// Resolves an optional font family hint (`"mono"`, `"sans"`, `"nerd"`, or explicit family name)
/// into a static family string suitable for [`rune::Family::Named`], inheriting the user's
/// configured [`kylver_kit::look::Families`] from `look`.
#[must_use]
pub fn resolve_font_family(hint: Option<&str>, look: &KylverLook) -> &'static str {
    let trimmed = hint.map(str::trim).filter(|s| !s.is_empty());
    match trimmed.map(str::to_ascii_lowercase).as_deref() {
        None | Some("sans" | "sans-serif" | "ui" | "default" | "body") => intern_font_family(
            &look.families.sans,
            kylver_kit::fonts::DEFAULT_UI_FONT_FAMILY,
        ),
        Some("mono" | "monospace" | "code") => intern_font_family(
            &look.families.mono,
            kylver_kit::fonts::DEFAULT_MONO_FONT_FAMILY,
        ),
        Some("nerd" | "icon" | "icons") => active_nerd_font_family(),
        Some(_) => {
            let explicit = trimmed.unwrap_or_default();
            let fallback = intern_font_family(
                &look.families.sans,
                kylver_kit::fonts::DEFAULT_UI_FONT_FAMILY,
            );
            intern_font_family(explicit, fallback)
        }
    }
}

/// Resolves an optional font family hint into a [`rune::Family`], using [`Family::Sans`] and
/// [`Family::Mono`] for semantic UI/mono text so Rune's runtime family stacks (configured from
/// `look.families` plus Nerd Font PUA fallback) apply and live-update seamlessly.
#[must_use]
pub(super) fn resolve_rune_family(hint: Option<&str>, look: &KylverLook) -> Family {
    let trimmed = hint.map(str::trim).filter(|s| !s.is_empty());
    match trimmed.map(str::to_ascii_lowercase).as_deref() {
        None | Some("sans" | "sans-serif" | "ui" | "default" | "body") => Family::Sans,
        Some("mono" | "monospace" | "code") => Family::Mono,
        Some("nerd" | "icon" | "icons") => Family::Named(active_nerd_font_family()),
        Some(_) => Family::Named(resolve_font_family(trimmed, look)),
    }
}
