// SPDX-License-Identifier: MIT

use super::super::{card_surface, mix_srgb, panel_border};
use super::KNOB;
use super::SLIDER_WIDTH;
use super::keyed::SliderStyle;
use kylver_kit::KylverLook;
use rune::{El, el};

const PLAIN_KNOB: f32 = 14.0;
const PLAIN_TRACK_HEIGHT: f32 = 4.0;

pub(super) fn slider_track(slider: El, look: &KylverLook, frac: f32) -> El {
    let c = &look.kit.c;
    let knob = KNOB;
    let track_h = 4.0_f32;
    let track_w = SLIDER_WIDTH;
    let fill_w = (frac * (track_w - knob) + knob / 2.0).clamp(0.0, track_w);
    let knob_x = frac * (track_w - knob);

    slider
        .child(
            el().absolute(0.0, (24.0 - track_h) / 2.0)
                .size(track_w, track_h)
                .radius(track_h / 2.0)
                .fill(look.fill.muted)
                .border(1.0, panel_border(look))
                .a11y_hidden(),
        )
        .child(
            el().absolute(0.0, (24.0 - track_h) / 2.0)
                .size(fill_w, track_h)
                .radius(track_h / 2.0)
                .fill(c.bg_accent)
                .a11y_hidden(),
        )
        .child(
            el().absolute(knob_x, (24.0 - knob) / 2.0)
                .size(knob, knob)
                .radius(knob / 2.0)
                .fill(c.bg_accent)
                .border(1.5, c.bg_base)
                .a11y_hidden(),
        )
}

fn slider_unfilled_track_color(look: &KylverLook, backdrop: Option<rune::Color>) -> rune::Color {
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let card = super::super::composite_srgb_over(card_surface(look), base_bg);
    let surface = backdrop.map_or(card, |b| super::super::composite_srgb_over(b, card));
    let toward = if super::super::linear_luminance(surface) < 0.5 {
        rune::Color::WHITE
    } else {
        rune::Color::BLACK
    };
    let start = mix_srgb(surface, look.kit.c.text_muted, 0.45);
    for step in 0..=20 {
        let candidate = mix_srgb(start, toward, (step as f32) * 0.05);
        if super::super::linear_contrast_ratio(candidate, surface) >= 3.25 {
            return candidate;
        }
    }
    look.kit.c.text_muted
}

pub(super) fn plain_slider_track(
    slider: El,
    look: &KylverLook,
    frac: f32,
    style: SliderStyle,
) -> El {
    let c = &look.kit.c;
    let track_w = style.track_width;
    let knob = PLAIN_KNOB;
    let track_h = PLAIN_TRACK_HEIGHT;
    let track_radius = look.round(999.0).min(track_h / 2.0);
    let knob_radius = look.round(999.0).min(knob / 2.0);
    let fill_w = (frac * (track_w - knob) + knob / 2.0).clamp(0.0, track_w);
    let knob_x = frac * (track_w - knob);
    let track_fill = slider_unfilled_track_color(look, style.backdrop);
    let mark_color = c.text_strong;

    let mut out = slider
        .child(
            el().key("track")
                .absolute(0.0, (24.0 - track_h) / 2.0)
                .size(track_w, track_h)
                .radius(track_radius)
                .fill(track_fill)
                .a11y_hidden(),
        )
        .child(
            el().key("fill")
                .absolute(0.0, (24.0 - track_h) / 2.0)
                .size(fill_w, track_h)
                .radius(track_radius)
                .fill(c.bg_accent)
                .a11y_hidden(),
        );
    if let Some(mf) = style.mark_frac {
        let mark_x = (mf * (track_w - knob) + knob / 2.0 - 1.0).clamp(0.0, track_w - 2.0);
        // Below the thumb's travel so the nominal mark stays visible at 100%.
        out = out.child(
            el().key("mark-nominal")
                .absolute(mark_x, 20.0)
                .size(2.0, 4.0)
                .radius(look.round(1.0).min(1.0))
                .fill(mark_color)
                .a11y_hidden(),
        );
    }
    out.child(
        el().key("thumb")
            .absolute(knob_x, (24.0 - knob) / 2.0)
            .size(knob, knob)
            .radius(knob_radius)
            .fill(c.text_strong)
            .a11y_hidden(),
    )
}
