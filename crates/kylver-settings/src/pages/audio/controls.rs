// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, Tx, col, el, row, text};

use crate::controls::{
    card_surface, compact_font, composite_srgb_over, control_border, linear_contrast_ratio,
    linear_luminance, mix_srgb, readable_body_ink, readable_status_ink, row_desc_font,
    row_title_font, small_medium_font,
};
use crate::state::SettingsState;

pub(super) const AUDIO_SLIDER_WIDTH: f32 = 200.0;
pub(super) const AUDIO_SLIDER_NARROW_WIDTH: f32 = 160.0;
pub(super) const AUDIO_READOUT_WIDTH: f32 = 54.0;
pub(super) const AUDIO_CONTROL_GAP: f32 = 12.0;
pub(super) const AUDIO_NARROW_BREAKPOINT: f32 = 460.0;
pub(super) const AUDIO_ROW_PAD_X: f32 = 18.0;
const AUDIO_ROW_GAP_X: f32 = 24.0;
const AUDIO_ROW_MIN_COPY_WIDE: f32 = 190.0;
const AUDIO_ROW_MIN_COPY_COMPACT: f32 = 160.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct AudioLayout {
    pub compact: bool,
    pub slider_width: f32,
}

impl AudioLayout {
    pub(super) fn for_viewport(compact: bool, content_width: f32) -> Self {
        let default_col_w = AUDIO_SLIDER_WIDTH + AUDIO_CONTROL_GAP + AUDIO_READOUT_WIDTH;
        let safe_w = if content_width.is_finite() {
            content_width.max(240.0)
        } else {
            default_col_w * 3.0
        };
        let slider_width = if safe_w >= AUDIO_NARROW_BREAKPOINT {
            AUDIO_SLIDER_WIDTH
        } else {
            AUDIO_SLIDER_NARROW_WIDTH
        };
        Self {
            compact,
            slider_width,
        }
    }
}

pub(super) struct AudioRowSpec<'a> {
    pub key: &'a str,
    pub title: String,
    pub description: &'a str,
    pub leading_icon: Option<(IconName, Color)>,
    pub title_color: Option<Color>,
    pub disabled: bool,
    pub compact: bool,
}

pub(super) fn warning_ink(look: &KylverLook) -> Color {
    ensure_contrast(look, card_surface(look), look.kit.c.warning.fg, 5.0)
}

pub(super) fn danger_ink(look: &KylverLook) -> Color {
    readable_status_ink(look, card_surface(look), look.kit.c.danger.fg)
}

fn ensure_contrast(look: &KylverLook, backdrop: Color, preferred: Color, min_ratio: f32) -> Color {
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let surface = composite_srgb_over(backdrop, base_bg);
    if linear_contrast_ratio(composite_srgb_over(preferred, surface), surface) >= min_ratio {
        return preferred;
    }
    let toward = if linear_luminance(surface) < 0.5 {
        Color::WHITE
    } else {
        Color::BLACK
    };
    for step in 1..=20 {
        let candidate = mix_srgb(preferred, toward, (step as f32) * 0.05);
        if linear_contrast_ratio(composite_srgb_over(candidate, surface), surface) >= min_ratio {
            return candidate;
        }
    }
    readable_status_ink(look, backdrop, preferred)
}

pub(super) struct MuteToggleSpec {
    pub key: String,
    pub label: String,
    pub icon: IconName,
    pub muted: bool,
}

pub(super) fn mute_toggle_button(
    look: &KylverLook,
    spec: MuteToggleSpec,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let (fill, border, ink) = if spec.muted {
        let warn = warning_ink(look);
        (look.kit.alpha(c.warning.fg, 0.14), warn, warn)
    } else {
        (
            Color::TRANSPARENT,
            control_border(look),
            readable_body_ink(look, c.bg_base, card_surface(look), c.text_base),
        )
    };
    el().key(spec.key)
        .role("button")
        .label(spec.label)
        .size(26.0, 26.0)
        .center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(c.hover)
        .press(c.pressed)
        .press_on_return()
        .on_press(on_press)
        .child(look.icon_el(spec.icon, 13.0, ink))
}

pub(super) fn app_monogram_badge(
    look: &KylverLook,
    app_name: &str,
    icon: IconName,
    card_bg: Color,
) -> El {
    let initial = app_name
        .trim()
        .chars()
        .find(|ch| ch.is_alphanumeric())
        .map(|ch| ch.to_ascii_uppercase().to_string());
    let hue = app_badge_color(look, app_name);
    let fill = look.kit.alpha(hue, 0.16);
    let border = look.kit.alpha(hue, 0.55);
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let surface = composite_srgb_over(fill, composite_srgb_over(card_bg, base_bg));
    let ink = ensure_contrast(look, surface, hue, 5.0);
    let inner = match initial {
        Some(ch) => text(ch)
            .font(small_medium_font(look))
            .color(ink)
            .a11y_hidden(),
        None => look.icon_el(icon, 13.0, ink),
    };
    el().size(24.0, 24.0)
        .center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .a11y_hidden()
        .child(inner)
}

fn app_badge_color(look: &KylverLook, app_name: &str) -> Color {
    let c = &look.kit.c;
    let palette = [c.text_accent, c.success.fg, c.warning.fg, c.danger.fg];
    let hash = app_name.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(usize::from(b))
    });
    palette[hash % palette.len()]
}

pub(super) fn audio_row(look: &KylverLook, spec: AudioRowSpec<'_>, control: El) -> El {
    let c = &look.kit.c;
    let title_color = spec.title_color.unwrap_or(c.text_base);
    let mut text_block = col().grow(1.0).shrink().min_w(0.0).gap(3.0).child(
        text(spec.title)
            .key(format!("settings-row-title-{}", spec.key))
            .font(row_title_font(look))
            .color(title_color)
            .shrink()
            .min_w(0.0)
            .truncate(),
    );
    if !spec.description.is_empty() {
        text_block = text_block.child(
            text(spec.description.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );
    }

    let min_copy = if spec.compact {
        AUDIO_ROW_MIN_COPY_COMPACT
    } else {
        AUDIO_ROW_MIN_COPY_WIDE
    };
    let mut copy = if let Some((icon, color)) = spec.leading_icon {
        row()
            .grow(1.0)
            .shrink()
            .min_w(min_copy)
            .gap(look.space.sm)
            .items_start()
            .child(
                row()
                    .h(row_title_font(look).line_height.max(16.0))
                    .items_center()
                    .child(look.icon_el(icon, 15.0, color)),
            )
            .child(text_block)
    } else {
        text_block.min_w(min_copy)
    };
    if spec.disabled {
        copy = copy.layer_opacity(crate::controls::DISABLED_OPACITY);
    }

    row()
        .key(format!("settings-row-{}", spec.key))
        .w_full()
        .min_w(0.0)
        .px(AUDIO_ROW_PAD_X)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, AUDIO_ROW_GAP_X)
        .items_center()
        .child(copy)
        .child(control)
}

pub(super) fn device_mute_icon(is_input: bool, muted: bool) -> IconName {
    match (is_input, muted) {
        (true, true) => IconName::MicOff,
        (true, false) => IconName::Mic,
        (false, true) => IconName::VolumeMute,
        (false, false) => IconName::Volume,
    }
}

pub(super) fn mic_meter_key(
    active_peak_src: Option<u32>,
    device: &kylver_services::AudioDevice,
) -> String {
    let primary = active_peak_src.map_or(device.is_default, |id| id == device.id);
    if primary {
        "audio-mic-meter".to_owned()
    } else {
        format!("audio-mic-meter-{}", device.id)
    }
}

pub(super) fn meter_readout(look: &KylverLook, key: String, label: String, color: Color) -> El {
    row()
        .key(key)
        .w(AUDIO_READOUT_WIDTH)
        .justify_end()
        .items_center()
        .child(text(label).font(compact_font(look)).color(color))
}

pub(super) fn plain_status_label(look: &KylverLook, label: &str, color: Color) -> El {
    text(label.to_owned())
        .font(small_medium_font(look))
        .color(color)
}
