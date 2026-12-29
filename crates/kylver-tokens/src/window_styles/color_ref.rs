// SPDX-License-Identifier: MIT

use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::color::Rgba;
use crate::tokens::SemanticTokens;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleColorGroup {
    Border,
    Surface,
    Text,
}

impl StyleColorGroup {
    pub const ALL: [Self; 3] = [Self::Border, Self::Surface, Self::Text];

    #[must_use]
    pub const fn heading(self) -> &'static str {
        match self {
            Self::Border => "BORDER",
            Self::Surface => "SURFACE",
            Self::Text => "TEXT",
        }
    }

    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Border => "Border",
            Self::Surface => "Surface",
            Self::Text => "Text",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StyleColorTokenEntry {
    pub key: &'static str,
    pub group: StyleColorGroup,
    pub short_name: &'static str,
}

pub const WINDOW_STYLE_COLOR_TOKENS: &[StyleColorTokenEntry] = &[
    StyleColorTokenEntry {
        key: "border.subtle",
        group: StyleColorGroup::Border,
        short_name: "Subtle",
    },
    StyleColorTokenEntry {
        key: "border.base",
        group: StyleColorGroup::Border,
        short_name: "Base",
    },
    StyleColorTokenEntry {
        key: "border.accent",
        group: StyleColorGroup::Border,
        short_name: "Accent",
    },
    StyleColorTokenEntry {
        key: "border.danger",
        group: StyleColorGroup::Border,
        short_name: "Danger",
    },
    StyleColorTokenEntry {
        key: "surface.elevated",
        group: StyleColorGroup::Surface,
        short_name: "Elevated",
    },
    StyleColorTokenEntry {
        key: "surface.accent",
        group: StyleColorGroup::Surface,
        short_name: "Accent",
    },
    StyleColorTokenEntry {
        key: "text.muted",
        group: StyleColorGroup::Text,
        short_name: "Muted",
    },
    StyleColorTokenEntry {
        key: "text.success",
        group: StyleColorGroup::Text,
        short_name: "Success",
    },
    StyleColorTokenEntry {
        key: "text.warning",
        group: StyleColorGroup::Text,
        short_name: "Warning",
    },
];

pub const BAR_BG_COLOR_TOKENS: &[StyleColorTokenEntry] = &[
    StyleColorTokenEntry {
        key: "surface.base",
        group: StyleColorGroup::Surface,
        short_name: "Base",
    },
    StyleColorTokenEntry {
        key: "surface.raised",
        group: StyleColorGroup::Surface,
        short_name: "Raised",
    },
    StyleColorTokenEntry {
        key: "surface.elevated",
        group: StyleColorGroup::Surface,
        short_name: "Elevated",
    },
    StyleColorTokenEntry {
        key: "surface.overlay",
        group: StyleColorGroup::Surface,
        short_name: "Overlay",
    },
    StyleColorTokenEntry {
        key: "surface.accent",
        group: StyleColorGroup::Surface,
        short_name: "Accent",
    },
    StyleColorTokenEntry {
        key: "border.subtle",
        group: StyleColorGroup::Border,
        short_name: "Subtle",
    },
    StyleColorTokenEntry {
        key: "border.base",
        group: StyleColorGroup::Border,
        short_name: "Base",
    },
    StyleColorTokenEntry {
        key: "border.accent",
        group: StyleColorGroup::Border,
        short_name: "Accent",
    },
    StyleColorTokenEntry {
        key: "border.danger",
        group: StyleColorGroup::Border,
        short_name: "Danger",
    },
    StyleColorTokenEntry {
        key: "text.muted",
        group: StyleColorGroup::Text,
        short_name: "Muted",
    },
    StyleColorTokenEntry {
        key: "text.success",
        group: StyleColorGroup::Text,
        short_name: "Success",
    },
    StyleColorTokenEntry {
        key: "text.warning",
        group: StyleColorGroup::Text,
        short_name: "Warning",
    },
];

#[derive(Debug, Clone, PartialEq)]
pub enum StyleColorRef {
    Token(String),
    Hex(Rgba),
}

impl Default for StyleColorRef {
    fn default() -> Self {
        Self::token("border.subtle")
    }
}

impl StyleColorRef {
    #[must_use]
    pub fn token(name: impl Into<String>) -> Self {
        Self::Token(name.into().trim().to_owned())
    }

    #[must_use]
    pub const fn hex_rgb(r: u8, g: u8, b: u8) -> Self {
        Self::Hex(Rgba::from_rgb8(r, g, b))
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        match self {
            Self::Token(name) => Self::Token(name.trim().to_owned()),
            Self::Hex(rgba) => Self::Hex(Rgba {
                r: rgba.r,
                g: rgba.g,
                b: rgba.b,
                a: 1.0,
            }),
        }
    }

    #[must_use]
    pub fn display_label(&self) -> String {
        match self {
            Self::Token(name) => token_display_label(name),
            Self::Hex(rgba) => rgba.to_hex_rgb().to_ascii_uppercase(),
        }
    }

    #[must_use]
    pub fn short_label(&self) -> String {
        match self {
            Self::Token(name) => WINDOW_STYLE_COLOR_TOKENS
                .iter()
                .chain(BAR_BG_COLOR_TOKENS.iter())
                .find(|entry| entry.key == name)
                .map_or_else(|| name.clone(), |entry| entry.short_name.to_owned()),
            Self::Hex(rgba) => rgba.to_hex_rgb().to_ascii_uppercase(),
        }
    }

    #[must_use]
    pub fn token_name(&self) -> Option<&str> {
        match self {
            Self::Token(name) => Some(name.as_str()),
            Self::Hex(_) => None,
        }
    }
}

#[must_use]
pub fn token_display_label(key: &str) -> String {
    if let Some(entry) = WINDOW_STYLE_COLOR_TOKENS
        .iter()
        .chain(BAR_BG_COLOR_TOKENS.iter())
        .find(|e| e.key == key)
    {
        return format!("{} · {}", entry.group.prefix(), entry.short_name);
    }
    if let Some((group, name)) = key.split_once('.') {
        return format!("{} · {}", capitalize(group), capitalize(name));
    }
    key.to_owned()
}

fn capitalize(raw: &str) -> String {
    let mut chars = raw.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

#[must_use]
pub fn resolve_token_color(key: &str, tokens: &SemanticTokens) -> Option<Rgba> {
    match key.trim() {
        "surface.base" => Some(tokens.surface.base),
        "surface.raised" => Some(tokens.surface.raised),
        "surface.bar" => Some(tokens.surface.bar),
        "surface.elevated" => Some(tokens.surface.elevated),
        "surface.overlay" => Some(tokens.surface.overlay),
        "surface.accent" => Some(tokens.surface.accent),
        "surface.scrim" => Some(tokens.surface.scrim),
        "border.subtle" => Some(tokens.border.subtle),
        "border.base" => Some(tokens.border.base),
        "border.accent" => Some(tokens.border.accent),
        "border.danger" => Some(tokens.border.danger),
        "text.strong" => Some(tokens.text.strong),
        "text.base" => Some(tokens.text.base),
        "text.muted" => Some(tokens.text.muted),
        "text.accent" => Some(tokens.text.accent),
        "text.danger" => Some(tokens.text.danger),
        "text.warning" => Some(tokens.text.warning),
        "text.success" => Some(tokens.text.success),
        _ => None,
    }
}

#[must_use]
pub fn resolve_bar_background_color(tokens: &SemanticTokens) -> Option<Rgba> {
    let color_ref = tokens.bar_background_color.as_ref()?;
    let fallback = StyleColorRef::token("surface.bar");
    Some(resolve_style_color(color_ref, tokens, &fallback).color)
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedStyleColor {
    pub color: Rgba,
    pub missing_token: Option<String>,
}

#[must_use]
pub fn resolve_style_color(
    color_ref: &StyleColorRef,
    tokens: &SemanticTokens,
    fallback: &StyleColorRef,
) -> ResolvedStyleColor {
    match color_ref {
        StyleColorRef::Hex(rgba) => ResolvedStyleColor {
            color: Rgba {
                r: rgba.r,
                g: rgba.g,
                b: rgba.b,
                a: 1.0,
            },
            missing_token: None,
        },
        StyleColorRef::Token(key) => {
            if let Some(color) = resolve_token_color(key, tokens) {
                ResolvedStyleColor {
                    color: Rgba {
                        r: color.r,
                        g: color.g,
                        b: color.b,
                        a: 1.0,
                    },
                    missing_token: None,
                }
            } else {
                let fallback_rgba = match fallback {
                    StyleColorRef::Hex(rgba) => Rgba {
                        r: rgba.r,
                        g: rgba.g,
                        b: rgba.b,
                        a: 1.0,
                    },
                    StyleColorRef::Token(fb_key) => resolve_token_color(fb_key, tokens)
                        .map(|c| Rgba {
                            r: c.r,
                            g: c.g,
                            b: c.b,
                            a: 1.0,
                        })
                        .unwrap_or(tokens.border.subtle),
                };
                ResolvedStyleColor {
                    color: fallback_rgba,
                    missing_token: Some(key.clone()),
                }
            }
        }
    }
}

impl Serialize for StyleColorRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Hex(rgba) => serializer.serialize_str(&rgba.to_hex_rgb().to_ascii_uppercase()),
            Self::Token(name) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("token", name)?;
                map.end()
            }
        }
    }
}

fn parse_opaque_hex<E: de::Error>(raw: &str) -> Result<StyleColorRef, E> {
    let rgba = Rgba::from_hex(raw.trim()).map_err(E::custom)?;
    Ok(StyleColorRef::Hex(Rgba {
        r: rgba.r,
        g: rgba.g,
        b: rgba.b,
        a: 1.0,
    }))
}

fn parse_color_ref_str<E: de::Error>(value: &str) -> Result<StyleColorRef, E> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(E::custom("color reference cannot be empty"));
    }
    if trimmed.starts_with('#') {
        return parse_opaque_hex(trimmed);
    }
    Ok(StyleColorRef::Token(trimmed.to_owned()))
}

fn finish_color_ref_map<E: de::Error>(
    token: Option<String>,
    hex: Option<String>,
) -> Result<StyleColorRef, E> {
    if let Some(name) = token {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(E::custom("token name cannot be empty"));
        }
        return Ok(StyleColorRef::Token(trimmed.to_owned()));
    }
    if let Some(raw) = hex {
        return parse_opaque_hex(&raw);
    }
    Err(E::custom("expected { token = \"...\" }"))
}

struct StyleColorVisitor;

impl<'de> Visitor<'de> for StyleColorVisitor {
    type Value = StyleColorRef;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a hex color string like \"#C5A3FF\" or a { token = \"border.accent\" } table")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        parse_color_ref_str(value)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut token: Option<String> = None;
        let mut hex: Option<String> = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "token" => token = Some(map.next_value()?),
                "hex" | "color" => hex = Some(map.next_value()?),
                _ => {
                    let _: de::IgnoredAny = map.next_value()?;
                }
            }
        }
        finish_color_ref_map(token, hex)
    }
}

impl<'de> Deserialize<'de> for StyleColorRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StyleColorVisitor)
    }
}
