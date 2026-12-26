// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use kylver_tokens::SemanticTokens;
use rune::text::RichLayoutOptions;
use rune::{Family, TextStyle};

pub const TOOLTIP_PAD_X: f32 = 10.0;
pub const TOOLTIP_PAD_Y: f32 = 7.0;
pub const TOOLTIP_BORDER_WIDTH: f32 = 1.0;
pub const TOOLTIP_FONT_SIZE: f32 = 11.0;
pub const TOOLTIP_LINE_HEIGHT: f32 = 14.0;
pub const TOOLTIP_MIN_WIDTH: f32 = 36.0;
pub const TOOLTIP_MAX_WIDTH: f32 = 360.0;
pub const TOOLTIP_MIN_HEIGHT: f32 = 22.0;
pub const TOOLTIP_MAX_HEIGHT: f32 = 240.0;
const TOOLTIP_WRAP_SLACK_PX: f32 = 2.0;
const MAX_INTERNED_TOOLTIP_FONT_FAMILIES: usize = 64;
const DEFAULT_TOOLTIP_FONT_FAMILY: &str = "Inter";

#[must_use]
pub fn clamp_tooltip_font_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 2.5)
    } else {
        1.0
    }
}

#[must_use]
pub fn normalize_tooltip_text(raw: &str) -> String {
    let unified = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = unified.split('\n').map(str::trim).collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn custom_font_family(family: &str) -> Option<&str> {
    let trimmed = family.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(DEFAULT_TOOLTIP_FONT_FAMILY) {
        return None;
    }
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed)
}

pub(super) fn sanitize_tooltip_font_family(family: Option<&str>) -> Option<String> {
    family.and_then(custom_font_family).map(str::to_owned)
}

fn intern_tooltip_font_family(family: &str) -> Option<&'static str> {
    let trimmed = custom_font_family(family)?;
    static CACHE: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&interned) = guard.get(trimmed) {
        return Some(interned);
    }
    if guard.len() >= MAX_INTERNED_TOOLTIP_FONT_FAMILIES {
        return None;
    }
    let leaked: &'static str = Box::leak(trimmed.to_owned().into_boxed_str());
    guard.insert(trimmed.to_owned(), leaked);
    Some(leaked)
}

#[must_use]
pub fn tooltip_text_style(font_scale: f32, font_family: Option<&str>) -> TextStyle {
    let scale = clamp_tooltip_font_scale(font_scale);
    let family = font_family
        .and_then(intern_tooltip_font_family)
        .unwrap_or(DEFAULT_TOOLTIP_FONT_FAMILY);
    TextStyle::new(TOOLTIP_FONT_SIZE * scale, 400.0)
        .lh(TOOLTIP_LINE_HEIGHT * scale)
        .family(Family::Named(family))
}

#[derive(Clone, Debug, PartialEq)]
pub struct TooltipStyle {
    pub border_width: f32,
    pub corner_radius: f32,
    pub font_scale: f32,
    pub font_family: Option<String>,
}

impl Default for TooltipStyle {
    fn default() -> Self {
        Self {
            border_width: TOOLTIP_BORDER_WIDTH,
            corner_radius: 6.0,
            font_scale: 1.0,
            font_family: None,
        }
    }
}

impl TooltipStyle {
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        let typography = tokens.typography.clone().normalized();
        let radius = if tokens.base_radius.is_finite() {
            (tokens.base_radius * 1.5).clamp(0.0, 12.0)
        } else {
            6.0
        };
        let font_scale = clamp_tooltip_font_scale(typography.base_size / 12.0);
        Self {
            border_width: TOOLTIP_BORDER_WIDTH,
            corner_radius: radius,
            font_scale,
            font_family: sanitize_tooltip_font_family(Some(typography.sans.as_str())),
        }
    }
}

#[must_use]
pub fn estimate_tooltip_size_with_style(label: &str, style: &TooltipStyle) -> (f32, f32) {
    let normalized = normalize_tooltip_text(label);
    let safe_border = if style.border_width.is_finite() {
        style.border_width.max(0.0)
    } else {
        TOOLTIP_BORDER_WIDTH
    };
    let scale = clamp_tooltip_font_scale(style.font_scale);
    let text_style = tooltip_text_style(scale, style.font_family.as_deref());
    let chrome_x = TOOLTIP_PAD_X * 2.0 + safe_border * 2.0;
    let chrome_y = TOOLTIP_PAD_Y * 2.0 + safe_border * 2.0;
    let max_w = (TOOLTIP_MAX_WIDTH * scale.max(1.0)).round();
    let max_h = (TOOLTIP_MAX_HEIGHT * scale.max(1.0)).round();
    let max_content_w = (max_w - chrome_x).max(16.0);
    let wrap_limit = (max_content_w - TOOLTIP_WRAP_SLACK_PX).max(16.0);

    let (measured_w, measured_h) = rune::text::measure_with(
        &normalized,
        &[],
        text_style,
        Some(wrap_limit),
        RichLayoutOptions::new().wrap_anywhere(),
    );

    let content_w = if measured_w.is_finite() && measured_w > 0.0 {
        (measured_w + TOOLTIP_WRAP_SLACK_PX)
            .ceil()
            .min(max_content_w)
    } else {
        0.0
    };
    let content_h = if measured_h.is_finite() && measured_h > 0.0 {
        measured_h.ceil()
    } else {
        (TOOLTIP_LINE_HEIGHT * scale).ceil()
    };

    let est_w = (content_w + chrome_x)
        .ceil()
        .clamp(TOOLTIP_MIN_WIDTH, max_w);
    let est_h = (content_h + chrome_y)
        .ceil()
        .clamp(TOOLTIP_MIN_HEIGHT, max_h);
    (est_w, est_h)
}

#[must_use]
pub fn estimate_tooltip_size(label: &str) -> (f32, f32) {
    estimate_tooltip_size_with_style(label, &TooltipStyle::default())
}
