// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

pub const EMOJI_ICON_PREFIX: &str = "emoji:";
pub const MAX_EMOJI_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppColorPreset {
    Red,
    Orange,
    Gold,
    Green,
    Teal,
    Blue,
    Purple,
    Gray,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PresetMeta {
    pub name: &'static str,
    pub slug: &'static str,
    pub hex: &'static str,
}

impl AppColorPreset {
    pub const ALL: [Self; 8] = [
        Self::Red,
        Self::Orange,
        Self::Gold,
        Self::Green,
        Self::Teal,
        Self::Blue,
        Self::Purple,
        Self::Gray,
    ];

    const fn meta(self) -> PresetMeta {
        match self {
            Self::Red => PresetMeta {
                name: "Red",
                slug: "red",
                hex: "#e5484d",
            },
            Self::Orange => PresetMeta {
                name: "Orange",
                slug: "orange",
                hex: "#f76b15",
            },
            Self::Gold => PresetMeta {
                name: "Gold",
                slug: "gold",
                hex: "#e5a50a",
            },
            Self::Green => PresetMeta {
                name: "Green",
                slug: "green",
                hex: "#30a46c",
            },
            Self::Teal => PresetMeta {
                name: "Teal",
                slug: "teal",
                hex: "#14b8a6",
            },
            Self::Blue => PresetMeta {
                name: "Blue",
                slug: "blue",
                hex: "#0090ff",
            },
            Self::Purple => PresetMeta {
                name: "Purple",
                slug: "purple",
                hex: "#8e4ec6",
            },
            Self::Gray => PresetMeta {
                name: "Gray",
                slug: "gray",
                hex: "#8b949e",
            },
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        self.meta().name
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        self.meta().slug
    }

    #[must_use]
    pub const fn hex(self) -> &'static str {
        self.meta().hex
    }

    #[must_use]
    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "red" => Some(Self::Red),
            "orange" => Some(Self::Orange),
            "gold" | "yellow" => Some(Self::Gold),
            "green" => Some(Self::Green),
            "teal" => Some(Self::Teal),
            "blue" => Some(Self::Blue),
            "purple" => Some(Self::Purple),
            "gray" | "grey" => Some(Self::Gray),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AppColorValue {
    Preset(AppColorPreset),
    Custom(String),
}

impl AppColorValue {
    #[must_use]
    pub fn hex(&self) -> &str {
        match self {
            Self::Preset(preset) => preset.hex(),
            Self::Custom(hex) => hex.as_str(),
        }
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Preset(preset) => preset.name().to_owned(),
            Self::Custom(hex) => format!("Custom ({hex})"),
        }
    }

    #[must_use]
    pub fn to_rgb(&self) -> [u8; 3] {
        parse_hex_rgb_bytes(self.hex()).unwrap_or([0xe5, 0xa5, 0x0a])
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if let Some(preset) = AppColorPreset::from_name(trimmed) {
            return Some(Self::Preset(preset));
        }
        normalize_hex_rgb(trimmed).map(Self::Custom)
    }

    #[must_use]
    pub fn to_stored_string(&self) -> String {
        match self {
            Self::Preset(preset) => preset.slug().to_owned(),
            Self::Custom(hex) => hex.to_ascii_lowercase(),
        }
    }
}

#[must_use]
pub fn normalize_hex_rgb(raw: &str) -> Option<String> {
    let hex = raw.trim().strip_prefix('#')?;
    let valid_len = hex.len() == 6;
    let all_hex = hex.bytes().all(|b| b.is_ascii_hexdigit());
    (valid_len && all_hex).then(|| format!("#{}", hex.to_ascii_lowercase()))
}

#[must_use]
pub fn parse_hex_rgb_bytes(raw: &str) -> Option<[u8; 3]> {
    let normalized = normalize_hex_rgb(raw)?;
    let r = u8::from_str_radix(&normalized[1..3], 16).ok()?;
    let g = u8::from_str_radix(&normalized[3..5], 16).ok()?;
    let b = u8::from_str_radix(&normalized[5..7], 16).ok()?;
    Some([r, g, b])
}

#[must_use]
pub fn format_hex_rgb([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AppIconOverride {
    Glyph(String),
    Emoji(String),
}

pub(super) const fn is_disallowed_control_or_linebreak(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}')
}

impl AppIconOverride {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(is_disallowed_control_or_linebreak) {
            return None;
        }
        if let Some(emoji) = trimmed.strip_prefix(EMOJI_ICON_PREFIX) {
            return valid_emoji(emoji).then(|| Self::Emoji(emoji.to_owned()));
        }
        Some(Self::Glyph(trimmed.to_ascii_lowercase().replace('_', "-")))
    }

    #[must_use]
    pub fn to_stored_string(&self) -> String {
        match self {
            Self::Glyph(id) => id.clone(),
            Self::Emoji(emoji) => format!("{EMOJI_ICON_PREFIX}{emoji}"),
        }
    }

    #[must_use]
    pub fn emoji(&self) -> Option<&str> {
        match self {
            Self::Emoji(emoji) => Some(emoji.as_str()),
            Self::Glyph(_) => None,
        }
    }

    #[must_use]
    pub fn glyph(&self) -> Option<&str> {
        match self {
            Self::Glyph(id) => Some(id.as_str()),
            Self::Emoji(_) => None,
        }
    }
}

#[must_use]
pub fn custom_emoji_from_icon(raw: &str) -> Option<&str> {
    let emoji = raw.strip_prefix(EMOJI_ICON_PREFIX)?;
    valid_emoji(emoji).then_some(emoji)
}

fn valid_emoji(emoji: &str) -> bool {
    !emoji.is_empty()
        && emoji.len() <= MAX_EMOJI_BYTES
        && !emoji.chars().any(is_disallowed_control_or_linebreak)
        && !emoji.chars().all(char::is_whitespace)
}

pub fn validate_display_name(raw: &str) -> Result<Option<String>, &'static str> {
    if raw.chars().any(is_disallowed_control_or_linebreak) {
        return Err("Display name cannot contain line breaks or control characters");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_owned()))
    }
}

#[must_use]
pub fn normalize_display_name(raw: Option<&str>) -> Option<String> {
    raw.and_then(|s| validate_display_name(s).ok().flatten())
}
