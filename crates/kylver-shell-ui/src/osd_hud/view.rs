// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::resolve_pill_radius;
use kylver_kit::{IconName, icon_el};
use rune::{
    Color, Effect, El, Spring, SpringPair, TextStyle, Transition, Vec2, canvas_with, col, el, row,
    spacer, text,
};

use super::state::{OsdIcon, OsdIdentify, OsdState};
use crate::lock_screen::readable_ink_for_preferred;
use crate::luau_renderer::stripe_shape;

const SCREEN_MARGIN: f32 = 16.0;
const PILL_PADDING_H: f32 = 18.0;
const PILL_PADDING_V: f32 = 12.0;
const MUTED_PADDING_V: f32 = 15.0;
const PILL_GAP: f32 = 12.0;
const TRACK_MIN: f32 = 28.0;
const TRACK_WIDTH: f32 = 148.0;
const TRACK_HEIGHT: f32 = 6.0;
const MUTED_CARD_WIDTH: f32 = 354.0;
const MUTED_ICON_SIZE: f32 = 22.0;
const EXIT_OFFSET_Y: f32 = 12.0;

#[derive(Clone, Copy)]
struct PillViewport {
    available: f32,
    font_scale: f32,
}

#[derive(Clone, Copy)]
struct PillPalette {
    fg: Color,
    bar: Color,
    border: Color,
    track: Color,
}

impl PillPalette {
    fn for_muted(look: &KylverLook) -> (Color, Color, Color) {
        let bg = look.transparency.opaque(look.bg_raised);
        let strong = ink(look, look.text_strong, bg);
        let base = ink(look, look.text_base, bg);
        (strong, base, look.text_muted)
    }

    fn for_standard(state: &OsdState, look: &KylverLook) -> Self {
        let is_overamp = state.has_progress && state.percent > 100 && !state.muted;
        let bg = look.transparency.opaque(look.bg_raised);
        let fg_pref = if state.muted {
            look.text_muted
        } else {
            look.text_strong
        };
        let accent = if state.muted {
            look.text_muted
        } else if is_overamp {
            look.text_warning
        } else {
            look.accent
        };
        let border = if state.muted {
            look.border_base
        } else {
            accent
        };
        Self {
            fg: ink(look, fg_pref, bg),
            bar: accent,
            border,
            track: look.border_base,
        }
    }
}

struct PillMetrics {
    inner: f32,
    icon_width: f32,
    readout_width: f32,
    label_space: f32,
    meter_width: Option<f32>,
    compact: bool,
}

impl PillMetrics {
    fn compute(state: &OsdState, vp: PillViewport) -> Self {
        let inner = (vp.available - 2.0 * PILL_PADDING_H).max(0.0);
        let icon_width = (24.0 * vp.font_scale).min(inner);
        let readout_base = if state.progress_text.is_empty() {
            40.0
        } else {
            48.0
        };
        let readout_width =
            (readout_base * vp.font_scale).min((inner - PILL_GAP - TRACK_MIN).max(0.0));
        let mut label_space = (inner - icon_width - PILL_GAP).max(0.0);
        let mut meter_width = None;
        let mut compact = false;

        if state.has_progress {
            // Size for an 80 px label at normal scale so the pill stays stable
            // across 0%..100%..150% updates; switch to two rows when tight.
            let fixed = 2.0 * PILL_PADDING_H + 3.0 * PILL_GAP + icon_width + readout_width;
            let mw = vp.available.min(fixed + 80.0 * vp.font_scale + TRACK_WIDTH);
            let inline_space = mw - fixed - TRACK_MIN;
            compact = inline_space < 14.0 * vp.font_scale;
            if !compact {
                label_space = inline_space.max(0.0);
            }
            meter_width = Some(mw);
        }

        Self {
            inner,
            icon_width,
            readout_width,
            label_space,
            meter_width,
            compact,
        }
    }
}

#[derive(Clone, Copy)]
struct TrackStyle {
    fraction: f32,
    radius: f32,
    fill: Color,
    track: Color,
}

pub(super) fn render_osd_overlay(state: &OsdState, viewport: (f32, f32), look: &KylverLook) -> El {
    let (vw, vh) = (viewport.0.max(1.0), viewport.1.max(1.0));
    if !state.is_visible() {
        return el().key("osd-hud-empty").w(vw).h(vh).instant_changes();
    }

    let vp = PillViewport {
        available: (vw - 2.0 * SCREEN_MARGIN).max(0.0),
        font_scale: look.font_scale().clamp(0.5, 2.5),
    };
    if let Some(identify) = &state.identify {
        let card = render_identify_card(state, identify, vp, look);
        return col()
            .key("osd-overlay-root")
            .w(vw)
            .h(vh)
            .items_center()
            .justify_center()
            .px(SCREEN_MARGIN)
            .child(card);
    }
    let pill = if state.has_progress && state.muted {
        render_muted_card(state, vp, look)
    } else {
        render_standard_pill(state, vp, look)
    };

    col()
        .key("osd-overlay-root")
        .w(vw)
        .h(vh)
        .items_center()
        .justify_end()
        .pt(0.0)
        .pb(state.config.bottom_margin as f32)
        .px(SCREEN_MARGIN)
        .child(spacer())
        .child(pill)
}

struct IdentifyLayout {
    scale: f32,
    badge_size: f32,
    text_max_w: f32,
    badge_fill: Color,
    badge_border: Color,
    badge_ink: Color,
    strong_ink: Color,
    detail_ink: Color,
}

fn identify_badge(identify: &OsdIdentify, layout: &IdentifyLayout, look: &KylverLook) -> El {
    row()
        .key("osd-identify-number")
        .min_w(layout.badge_size)
        .h(layout.badge_size)
        .px(12.0 * layout.scale)
        .items_center()
        .justify_center()
        .radius(look.round(12.0))
        .fill(layout.badge_fill)
        .border(1.5, layout.badge_border)
        .child(
            text(identify.number.to_string())
                .font(osd_font(look, 36.0, 700.0))
                .color(layout.badge_ink),
        )
}

fn identify_details(identify: &OsdIdentify, layout: &IdentifyLayout, look: &KylverLook) -> El {
    let subtitle = identify
        .detail
        .as_deref()
        .filter(|d| !d.is_empty())
        .map_or_else(
            || identify.output.clone(),
            |d| format!("{} \u{00B7} {d}", identify.output),
        );
    col()
        .gap(4.0 * layout.scale)
        .max_w(layout.text_max_w)
        .min_w(0.0)
        .child(
            text(identify.label.clone())
                .key("osd-label")
                .font(osd_font(look, 20.0, 700.0))
                .color(layout.strong_ink)
                .wrap(),
        )
        .child(
            text(subtitle)
                .key("osd-identify-output")
                .font(osd_font(look, 13.0, 500.0))
                .color(layout.detail_ink)
                .wrap(),
        )
}

fn render_identify_card(
    state: &OsdState,
    identify: &OsdIdentify,
    vp: PillViewport,
    look: &KylverLook,
) -> El {
    let scale = vp.font_scale;
    let bg = look.transparency.opaque(look.bg_raised);
    let badge_bg = mix_color(bg, look.accent, 0.16);
    let pad_h = (24.0 * scale).min(vp.available * 0.1);
    let pad_v = 20.0 * scale;
    let gap = 16.0 * scale;
    let badge_size = (64.0 * scale).min((vp.available - 2.0 * pad_h).max(32.0));
    let layout = IdentifyLayout {
        scale,
        badge_size,
        text_max_w: (vp.available - 2.0 * pad_h - badge_size - gap).clamp(0.0, 360.0 * scale),
        badge_fill: look.kit.alpha(look.accent, 0.16),
        badge_border: look.kit.alpha(look.accent, 0.55),
        badge_ink: ink(look, look.accent, badge_bg),
        strong_ink: ink(look, look.text_strong, bg),
        detail_ink: ink(look, look.text_base, bg),
    };
    let card = row()
        .key("osd-pill")
        .max_w(vp.available)
        .fill(look.bg_raised)
        .border(2.0, look.accent)
        .radius(look.round(16.0))
        .px(pad_h)
        .py(pad_v)
        .gap(gap)
        .items_center()
        .child(identify_badge(identify, &layout, look))
        .child(identify_details(identify, &layout, look));

    apply_pill_motion(card, state, look)
}

fn render_muted_card(state: &OsdState, vp: PillViewport, look: &KylverLook) -> El {
    let card_width = vp.available.min(MUTED_CARD_WIDTH * vp.font_scale);
    let inner = (card_width - 2.0 * PILL_PADDING_H).max(0.0);
    let (strong_ink, base_ink, border) = PillPalette::for_muted(look);
    let radius = look.round(14.0).min(card_width * 0.5);
    let track_r = resolve_pill_radius(TRACK_HEIGHT * 0.5, look.round(TRACK_HEIGHT * 0.5));
    let track = TrackStyle {
        fraction: (state.percent as f32 / 100.0).clamp(0.0, 1.0),
        radius: track_r,
        fill: base_ink,
        track: look.border_base,
    };

    let card = col()
        .key("osd-pill")
        .w(card_width)
        .max_w(vp.available)
        .fill(look.bg_raised)
        .border(1.0, border)
        .radius(radius)
        .px(PILL_PADDING_H)
        .py(MUTED_PADDING_V)
        .gap(10.0)
        .items_stretch()
        .child(muted_header_row(
            state,
            vp,
            (inner, strong_ink, base_ink),
            look,
        ))
        .child(muted_track_row(inner, track));

    apply_pill_motion(card, state, look)
}

fn muted_header_row(
    state: &OsdState,
    vp: PillViewport,
    (inner, strong_ink, base_ink): (f32, Color, Color),
    look: &KylverLook,
) -> El {
    let icon_size = (MUTED_ICON_SIZE * vp.font_scale).min(inner);
    let header_gap = (6.0 * vp.font_scale).min(inner);
    let max_text_space = (inner - icon_size - header_gap - PILL_GAP).max(0.0);
    let label = if state.label.is_empty() {
        "Muted".to_owned()
    } else {
        state.label.clone()
    };
    let saved = if state.progress_text.is_empty() {
        format!("Saved: {}%", state.percent)
    } else {
        state.progress_text.clone()
    };

    row()
        .w(inner)
        .gap(PILL_GAP)
        .items_center()
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(header_gap)
                .items_center()
                .child(render_osd_icon(state, icon_size, strong_ink, vp.font_scale))
                .child(
                    text(label)
                        .key("osd-label")
                        .font(osd_font(look, 15.0, 600.0))
                        .color(strong_ink)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_w(max_text_space)
                        .truncate(),
                ),
        )
        .child(
            text(saved)
                .key("osd-percent")
                .font(osd_font(look, 13.0, 400.0))
                .color(base_ink)
                .max_w(max_text_space)
                .truncate(),
        )
}

fn muted_track_row(inner: f32, style: TrackStyle) -> El {
    row().w(inner).items_center().child(
        el().key("osd-progress")
            .role("progressbar")
            .range_value(f64::from(style.fraction), 0.0, 1.0)
            .grow(1.0)
            .min_w(0.0)
            .h(TRACK_HEIGHT)
            .radius(style.radius)
            .fill(style.track)
            .child(striped_track_fill(style)),
    )
}

fn render_standard_pill(state: &OsdState, vp: PillViewport, look: &KylverLook) -> El {
    let m = PillMetrics::compute(state, vp);
    let palette = PillPalette::for_standard(state, look);
    let header_items = build_header_items(state, vp, &m, (palette.fg, look));
    let meter_items = if state.has_progress {
        build_meter_items(state, look, m.readout_width, palette)
    } else {
        Vec::new()
    };

    let base = standard_pill_shell(state, vp.available, &m, (palette.border, look));
    let pill = if m.compact && state.has_progress {
        base.child(fill_row(
            row().w(m.inner).gap(PILL_GAP).items_center(),
            header_items,
        ))
        .child(fill_row(
            row().w(m.inner).gap(PILL_GAP).items_center(),
            meter_items,
        ))
    } else {
        let mut combined = header_items;
        combined.extend(meter_items);
        fill_row(base, combined)
    };

    apply_pill_motion(pill, state, look)
}

fn standard_pill_shell(
    state: &OsdState,
    available: f32,
    m: &PillMetrics,
    (border, look): (Color, &KylverLook),
) -> El {
    let container = if m.compact && state.has_progress {
        col()
    } else {
        row()
    };
    let mut shell = container
        .key("osd-pill")
        .max_w(available)
        .fill(look.bg_raised)
        .border(2.0, border)
        .radius(look.round(16.0))
        .px(PILL_PADDING_H)
        .py(PILL_PADDING_V)
        .gap(PILL_GAP)
        .items_center();
    if let Some(w) = m.meter_width {
        shell = shell.w(w);
    }
    shell
}

fn build_header_items(
    state: &OsdState,
    vp: PillViewport,
    m: &PillMetrics,
    (fg, look): (Color, &KylverLook),
) -> Vec<El> {
    let mut items = vec![render_osd_icon(state, m.icon_width, fg, vp.font_scale)];
    if !state.label.is_empty() && m.label_space > 0.0 {
        items.push(
            text(state.label.clone())
                .key("osd-label")
                .font(osd_font(look, 14.0, 600.0))
                .color(fg)
                .max_w(m.label_space.clamp(0.0, 240.0))
                .truncate(),
        );
    }
    items
}

fn fill_row(mut container: El, children: Vec<El>) -> El {
    for child in children {
        container = container.child(child);
    }
    container
}

fn build_meter_items(
    state: &OsdState,
    look: &KylverLook,
    readout_width: f32,
    palette: PillPalette,
) -> Vec<El> {
    let style = TrackStyle {
        fraction: (state.percent as f32 / 100.0).clamp(0.0, 1.0),
        radius: resolve_pill_radius(TRACK_HEIGHT * 0.5, look.round(TRACK_HEIGHT * 0.5)),
        fill: palette.bar,
        track: palette.track,
    };
    let progress = el()
        .key("osd-progress")
        .role("progressbar")
        .range_value(f64::from(style.fraction), 0.0, 1.0)
        .grow(1.0)
        .min_w(TRACK_MIN)
        .h(TRACK_HEIGHT)
        .radius(style.radius)
        .fill(style.track)
        .child(solid_track_fill(style));

    let readout = if state.progress_text.is_empty() {
        format!("{}%", state.percent)
    } else {
        state.progress_text.clone()
    };
    let readout_el = row()
        .key("osd-percent")
        .w(readout_width)
        .justify_end()
        .items_center()
        .child(
            text(readout)
                .font(osd_font(look, 13.0, 600.0))
                .color(palette.fg)
                .truncate(),
        );
    vec![progress, readout_el]
}

fn solid_track_fill(style: TrackStyle) -> El {
    let mut bar = row()
        .w_full()
        .min_w(0.0)
        .h(TRACK_HEIGHT)
        .clip_rounded(style.radius);
    if style.fraction > 0.0 {
        bar = bar.child(
            el().grow(style.fraction)
                .min_w(0.0)
                .h(TRACK_HEIGHT)
                .radius(style.radius)
                .fill(style.fill),
        );
    }
    if style.fraction < 1.0 {
        bar = bar.child(el().grow(1.0 - style.fraction).min_w(0.0).h(TRACK_HEIGHT));
    }
    bar
}

fn striped_track_fill(style: TrackStyle) -> El {
    let mut bar = row()
        .w_full()
        .min_w(0.0)
        .h(TRACK_HEIGHT)
        .clip_rounded(style.radius);
    if style.fraction > 0.0 {
        let base = mix_color(style.fill, style.track, 0.5);
        let fill = style.fill;
        bar = bar.child(
            canvas_with(move |[w, bar_h], _scale| stripe_shape(w, bar_h, fill))
                .grow(style.fraction)
                .min_w(0.0)
                .h(TRACK_HEIGHT)
                .fill(base),
        );
    }
    if style.fraction < 1.0 {
        bar = bar.child(el().grow(1.0 - style.fraction).min_w(0.0).h(TRACK_HEIGHT));
    }
    bar
}

fn mix_color(a: Color, b: Color, t: f32) -> Color {
    let u = 1.0 - t;
    Color {
        r: a.r * u + b.r * t,
        g: a.g * u + b.g * t,
        b: a.b * u + b.b * t,
        a: a.a * u + b.a * t,
    }
}

fn ink(look: &KylverLook, preferred: Color, bg: Color) -> Color {
    readable_ink_for_preferred(
        look,
        preferred,
        bg,
        bg,
        Color::TRANSPARENT,
        Color::TRANSPARENT,
    )
}

fn render_osd_icon(state: &OsdState, width: f32, color: Color, font_scale: f32) -> El {
    let slot = row()
        .key("osd-icon")
        .w(width)
        .justify_center()
        .items_center();
    if let Some(glyph) = state.custom_glyph.as_deref().filter(|s| !s.is_empty()) {
        return slot.child(
            text(glyph.to_owned())
                .font(TextStyle::new(18.0 * font_scale, 400.0))
                .color(color)
                .truncate(),
        );
    }
    let size = (20.0 * font_scale).min(width.max(12.0));
    slot.child(icon_el(icon_name_for_state(state), size, color))
}

const fn icon_name_for_state(state: &OsdState) -> IconName {
    match state.icon {
        OsdIcon::Volume => {
            if state.muted {
                IconName::VolumeMute
            } else if state.has_progress && state.percent <= 33 {
                IconName::VolumeLow
            } else {
                IconName::Volume
            }
        }
        OsdIcon::Mic => {
            if state.muted {
                IconName::MicOff
            } else {
                IconName::Mic
            }
        }
        OsdIcon::Brightness | OsdIcon::Display => IconName::Sun,
        OsdIcon::KeyboardBrightness | OsdIcon::KeyboardLayout => IconName::Keyboard,
        OsdIcon::CapsLock | OsdIcon::NumLock => IconName::Lock,
        OsdIcon::PowerSaver => IconName::Battery,
        OsdIcon::PowerBalanced | OsdIcon::PowerProfile => IconName::Activity,
        OsdIcon::PowerPerformance => IconName::Zap,
        OsdIcon::NightLight => IconName::Moon,
        OsdIcon::AudioOutput => IconName::Volume,
        OsdIcon::Headphones => IconName::Headphones,
        OsdIcon::Media | OsdIcon::MediaPlay => IconName::Play,
        OsdIcon::MediaPause => IconName::Pause,
        OsdIcon::MediaNext => IconName::SkipForward,
        OsdIcon::MediaPrevious => IconName::SkipBack,
        OsdIcon::Power => IconName::Power,
    }
}

fn osd_font(look: &KylverLook, base_px: f32, weight: f32) -> TextStyle {
    TextStyle::new(base_px * look.font_scale(), weight)
}

fn apply_pill_motion(pill: El, state: &OsdState, look: &KylverLook) -> El {
    let reduce_motion = state.reduce_motion || !look.animations;
    if reduce_motion {
        let out = pill.instant_changes();
        return if state.is_exiting() {
            out.opacity(0.0)
        } else {
            out
        };
    }
    let spring = Spring::new(0.25, 0.0);
    let eff = Effect {
        opacity: 0.0,
        offset: Vec2::new(0.0, EXIT_OFFSET_Y),
        ..Effect::IDENTITY
    };
    let styled = pill.motion(spring).transition(Transition {
        insertion: eff,
        removal: eff,
        pop_layout: true,
        springs: SpringPair::new(spring, spring),
    });
    if state.is_exiting() {
        styled.opacity(0.0).offset(0.0, EXIT_OFFSET_Y)
    } else {
        styled
    }
}
