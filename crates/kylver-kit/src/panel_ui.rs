// SPDX-License-Identifier: MIT

use rune::{
    Color, Cursor, Drag, El, Family, Icon, Phase, TextStyle, Tx, col, el, row, spacer, text,
};

use crate::fonts::active_nerd_font_family;
use crate::icons::{IconName, icon_el, render_icon};
use crate::look::{KylverLook, ShellDecorationChrome, SurfaceEffects};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActionTone {
    #[default]
    Neutral,
    Accent,
    Danger,
}

#[derive(Clone, Copy, Debug)]
pub enum PanelGlyph<'a> {
    Icon(IconName),
    Svg(&'static Icon),
    NerdFont(&'a str),
}

impl From<IconName> for PanelGlyph<'_> {
    fn from(name: IconName) -> Self {
        Self::Icon(name)
    }
}

impl From<&'static Icon> for PanelGlyph<'_> {
    fn from(art: &'static Icon) -> Self {
        Self::Svg(art)
    }
}

const MIN_INTERACTIVE_CONTRAST: f32 = 3.0;

fn linear_to_srgb(c: f32) -> f32 {
    let c = crate::clamp_unit(c, 0.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[must_use]
pub(crate) fn composite_srgb_over(fg: Color, bg: Color) -> Color {
    let a = crate::clamp_unit(fg.a, 1.0);
    let blend = |f: f32, b: f32| {
        let out_srgb = linear_to_srgb(f) * a + linear_to_srgb(b) * (1.0 - a);
        crate::srgb_to_linear(out_srgb)
    };
    Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

#[must_use]
pub(crate) fn linear_contrast_ratio(a: Color, b: Color) -> f32 {
    let lum = |c: Color| {
        0.2126 * crate::clamp_unit(c.r, 0.0)
            + 0.7152 * crate::clamp_unit(c.g, 0.0)
            + 0.0722 * crate::clamp_unit(c.b, 0.0)
    };
    let l1 = lum(a);
    let l2 = lum(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[must_use]
pub(crate) fn readable_accent_ink(look: &KylverLook, backdrop: Color, fills: [Color; 3]) -> Color {
    let c = &look.kit.c;
    let opaque_backdrop = composite_srgb_over(backdrop, Color::BLACK);
    let surfaces = fills.map(|fill| composite_srgb_over(fill, opaque_backdrop));
    let min_contrast = |ink: Color| -> f32 {
        surfaces
            .into_iter()
            .map(|bg| linear_contrast_ratio(ink, bg))
            .fold(f32::INFINITY, f32::min)
    };

    if min_contrast(c.text_accent) >= MIN_INTERACTIVE_CONTRAST {
        return c.text_accent;
    }

    let best_of = |candidates: &[Color]| -> (Color, f32) {
        let mut best = candidates[0];
        let mut best_ratio = min_contrast(best);
        for &candidate in &candidates[1..] {
            let ratio = min_contrast(candidate);
            if ratio > best_ratio {
                best = candidate;
                best_ratio = ratio;
            }
        }
        (best, best_ratio)
    };

    let (theme_ink, theme_ratio) = best_of(&[c.text_strong, c.text_inverse]);
    if theme_ratio >= MIN_INTERACTIVE_CONTRAST {
        return theme_ink;
    }

    let (extreme_ink, extreme_ratio) = best_of(&[Color::BLACK, Color::WHITE]);
    if extreme_ratio > theme_ratio {
        extreme_ink
    } else {
        theme_ink
    }
}

#[must_use]
fn readable_checked_toggle_colors(look: &KylverLook) -> (Color, Color, Color) {
    let kit = &look.kit;
    let c = &kit.c;
    let base_bg = composite_srgb_over(c.bg_base, Color::BLACK);
    let row_states = [
        base_bg,
        composite_srgb_over(c.hover, base_bg),
        composite_srgb_over(c.pressed, base_bg),
    ];

    let translucent_fill = kit.alpha(c.bg_accent, 0.25);
    let translucent_border = kit.alpha(c.bg_accent, 0.65);
    let min_over_track = |track_fill: Color, knob: Color| -> f32 {
        row_states
            .into_iter()
            .map(|row_bg| linear_contrast_ratio(knob, composite_srgb_over(track_fill, row_bg)))
            .fold(f32::INFINITY, f32::min)
    };
    let best_over_track = |track_fill: Color, candidates: &[Color]| -> (Color, f32) {
        let mut best = candidates[0];
        let mut best_ratio = min_over_track(track_fill, best);
        for &candidate in &candidates[1..] {
            let ratio = min_over_track(track_fill, candidate);
            if ratio > best_ratio {
                best = candidate;
                best_ratio = ratio;
            }
        }
        (best, best_ratio)
    };

    if min_over_track(translucent_fill, c.bg_accent) >= MIN_INTERACTIVE_CONTRAST {
        return (translucent_fill, translucent_border, c.bg_accent);
    }

    let (theme_translucent, theme_translucent_ratio) = best_over_track(
        translucent_fill,
        &[
            c.text_strong,
            look.transparency.opaque(c.surface_raised),
            c.text_inverse,
        ],
    );
    if theme_translucent_ratio >= MIN_INTERACTIVE_CONTRAST {
        return (translucent_fill, translucent_border, theme_translucent);
    }

    let (theme_solid, theme_solid_ratio) = best_over_track(
        c.bg_accent,
        &[
            c.text_inverse,
            c.text_strong,
            look.transparency.opaque(c.surface_raised),
        ],
    );
    if theme_solid_ratio >= MIN_INTERACTIVE_CONTRAST {
        return (c.bg_accent, c.bg_accent, theme_solid);
    }

    let (extreme_translucent, extreme_translucent_ratio) =
        best_over_track(translucent_fill, &[Color::BLACK, Color::WHITE]);
    if extreme_translucent_ratio >= MIN_INTERACTIVE_CONTRAST {
        return (translucent_fill, translucent_border, extreme_translucent);
    }

    let (extreme_solid, _) = best_over_track(c.bg_accent, &[Color::WHITE, Color::BLACK]);
    (c.bg_accent, c.bg_accent, extreme_solid)
}

#[must_use]
fn render_panel_glyph(glyph: PanelGlyph<'_>, canvas: f32, icon_size: f32, color: Color) -> El {
    let inner = match glyph {
        PanelGlyph::Icon(name) => icon_el(name, icon_size, color),
        PanelGlyph::Svg(art) => render_icon(art, icon_size, color),
        PanelGlyph::NerdFont(symbol) => text(symbol)
            .font(
                TextStyle::new(icon_size * 1.05, 400.0)
                    .family(Family::Named(active_nerd_font_family()))
                    .lh(1.0),
            )
            .color(color),
    };
    el().size(canvas, canvas)
        .center()
        .child(inner.a11y_hidden())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelStyle {
    pub corner_radius: f32,
    pub font_scale: f32,
}

impl Default for PanelStyle {
    fn default() -> Self {
        Self {
            corner_radius: 100.0,
            font_scale: 1.0,
        }
    }
}

impl PanelStyle {
    #[must_use]
    pub fn from_look(look: &KylverLook) -> Self {
        Self {
            corner_radius: if look.roundness <= 0.0 {
                0.0
            } else {
                look.round(12.0)
            },
            font_scale: look.font_scale(),
        }
    }
}

fn is_positive_finite(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

#[must_use]
pub fn clamp_font_scale(scale: f32) -> f32 {
    if is_positive_finite(scale) {
        scale.clamp(0.5, 2.5)
    } else {
        1.0
    }
}

#[must_use]
pub fn scale_text_style(mut style: TextStyle, font_scale: f32) -> TextStyle {
    let scale = clamp_font_scale(font_scale);
    if (scale - 1.0).abs() < f32::EPSILON {
        return style;
    }
    style.size = (style.size * scale).max(1.0);
    if style.line_height > 0.0 {
        style.line_height *= scale;
    }
    style
}

#[must_use]
pub fn resolve_panel_radius(requested: f32, corner_radius: f32) -> f32 {
    if !is_positive_finite(corner_radius) || !is_positive_finite(requested) {
        return 0.0;
    }
    if requested >= 50.0 {
        requested
    } else {
        requested.min(corner_radius)
    }
}

#[must_use]
pub fn resolve_pill_radius(pill_radius: f32, corner_radius: f32) -> f32 {
    if !is_positive_finite(corner_radius) || !is_positive_finite(pill_radius) {
        0.0
    } else {
        pill_radius
    }
}

#[must_use]
pub fn resolve_panel_card_border(
    default_width: f32,
    default_color: Color,
    effects: Option<&SurfaceEffects>,
) -> (f32, Color) {
    let base_width = if default_width.is_finite() {
        default_width.max(0.0)
    } else {
        0.0
    };
    match effects {
        Some(fx) if !fx.panel_border => (0.0, Color::TRANSPARENT),
        Some(fx) => {
            let width = fx
                .panel_border_width
                .filter(|w| is_positive_finite(*w))
                .unwrap_or(base_width);
            let color = fx.panel_border_color.unwrap_or(default_color);
            (width, color)
        }
        None => (base_width, default_color),
    }
}

#[must_use]
pub fn panel_card_frame(
    key: &str,
    a11y_label: &str,
    width: f32,
    corner_radius: f32,
    border_width: f32,
    look: &KylverLook,
    children: impl IntoIterator<Item = El>,
) -> El {
    panel_card_frame_with_effects(
        key,
        a11y_label,
        width,
        corner_radius,
        border_width,
        look,
        Some(&look.effects),
        children,
    )
}

#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors panel_card_frame signature with optional live SurfaceEffects"
)]
pub fn panel_card_frame_with_effects(
    key: &str,
    a11y_label: &str,
    width: f32,
    corner_radius: f32,
    border_width: f32,
    look: &KylverLook,
    effects: Option<&SurfaceEffects>,
    children: impl IntoIterator<Item = El>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let base_radius = if corner_radius.is_finite() {
        corner_radius.max(0.0)
    } else {
        0.0
    };
    let active_decoration = effects.and_then(|_| look.active_panel_decoration());
    let safe_radius = if active_decoration.is_some() {
        look.panel_corner_radius(base_radius)
    } else {
        base_radius
    };
    let card_fill = look.transparency.panel_fill(look.bg_overlay);
    let default_border = look
        .transparency
        .frosted_border(kit.alpha(c.std_border, c.std_border.a * 0.65));

    let mut card = col()
        .key(key)
        .role("dialog")
        .label(a11y_label)
        .w(width)
        .padding(14.0)
        .gap(10.0)
        .radius(safe_radius)
        .fill(card_fill);
    card = apply_panel_card_border(
        card,
        (border_width, default_border),
        effects,
        active_decoration,
    );
    // Compositor-side frosted glass is carried via `PanelGlassSpec`; skip Rune's in-surface
    // `El::backdrop_blur` on isolated offscreen panel cards to avoid redundant full-surface GPU
    // blur passes over transparent/scrim pixels.
    card = card.children(children);

    if let Some(dec) = active_decoration {
        card = dec.apply_effects_to(card);
    } else if let Some(fx) = effects {
        card = fx.apply_to(card);
    }
    card
}

fn apply_panel_card_border(
    card: El,
    (default_width, default_color): (f32, Color),
    effects: Option<&SurfaceEffects>,
    decoration: Option<&ShellDecorationChrome>,
) -> El {
    if let Some(dec) = decoration {
        if effects.is_some_and(|fx| fx.panel_border)
            && let Some(border) = dec.border
        {
            return border.apply_to(card);
        }
        return card;
    }
    let (width, color) = resolve_panel_card_border(default_width, default_color, effects);
    if width > 0.0 {
        card.border(width, color)
    } else {
        card
    }
}

#[must_use]
pub fn panel_hero(
    key: &str,
    glyph: Option<PanelGlyph<'_>>,
    title: &str,
    subtitle: Option<&str>,
    trailing: Option<El>,
    look: &KylverLook,
) -> El {
    panel_hero_styled(
        key,
        glyph,
        title,
        subtitle,
        trailing,
        look,
        PanelStyle::from_look(look),
    )
}

#[must_use]
pub fn panel_hero_styled(
    key: &str,
    glyph: Option<PanelGlyph<'_>>,
    title: &str,
    subtitle: Option<&str>,
    trailing: Option<El>,
    look: &KylverLook,
    style: PanelStyle,
) -> El {
    let kit = &look.kit;

    let mut text_col = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(title)
            .font(scale_text_style(look.ty.title, style.font_scale))
            .color(kit.c.text_strong)
            .truncate(),
    );
    if let Some(sub) = subtitle
        && !sub.is_empty()
    {
        text_col = text_col.child(
            text(sub)
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(kit.c.text_muted)
                .truncate(),
        );
    }

    let mut hero = row().key(key).w_full().min_w(0.0).gap(10.0).items_center();

    if let Some(g) = glyph {
        hero = hero.child(
            el().size(40.0, 40.0)
                .center()
                .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
                .fill(kit.alpha(kit.c.bg_accent, 0.14))
                .border(1.0, kit.alpha(kit.c.bg_accent, 0.28))
                .child(render_panel_glyph(g, 36.0, 22.0, kit.c.text_accent)),
        );
    }

    hero = hero.child(text_col);
    if let Some(right) = trailing {
        hero = hero.child(right);
    }
    hero
}

#[must_use]
pub fn panel_section_header(key: &str, title: &str, trailing: Option<El>, look: &KylverLook) -> El {
    panel_section_header_styled(key, title, trailing, look, PanelStyle::from_look(look))
}

#[must_use]
pub fn panel_section_header_styled(
    key: &str,
    title: &str,
    trailing: Option<El>,
    look: &KylverLook,
    style: PanelStyle,
) -> El {
    let kit = &look.kit;
    let mut header = row()
        .key(key)
        .w_full()
        .py(2.0)
        .items_center()
        .child(
            text(title.to_ascii_uppercase())
                .font(scale_text_style(
                    TextStyle::new(10.5, 600.0).tracking(0.6),
                    style.font_scale,
                ))
                .color(kit.c.text_muted),
        )
        .child(spacer());

    if let Some(right) = trailing {
        header = header.child(right);
    }
    header
}

#[must_use]
pub fn panel_separator(look: &KylverLook) -> El {
    el().w_full().h(1.0).fill(look.kit.c.border_muted)
}

#[must_use]
pub fn toggle_switch<S: 'static>(
    key: &str,
    label: &str,
    checked: bool,
    look: &KylverLook,
    on_toggle: impl Fn(&mut S) + 'static,
) -> El {
    toggle_switch_styled(
        key,
        label,
        checked,
        look,
        PanelStyle::from_look(look),
        on_toggle,
    )
}

#[must_use]
pub fn toggle_switch_styled<S: 'static>(
    key: &str,
    label: &str,
    checked: bool,
    look: &KylverLook,
    style: PanelStyle,
    on_toggle: impl Fn(&mut S) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let track_w = 34.0;
    let track_h = 18.0;
    let knob_d = 12.0;
    let knob_x = if checked { track_w - knob_d - 3.0 } else { 3.0 };

    let (track_fill, track_border, knob_fill) = if checked {
        readable_checked_toggle_colors(look)
    } else {
        let base_bg = composite_srgb_over(c.bg_base, Color::BLACK);
        let track_bg = composite_srgb_over(look.fill.muted, base_bg);
        let knob = if linear_contrast_ratio(c.text_muted, track_bg) >= MIN_INTERACTIVE_CONTRAST {
            c.text_muted
        } else {
            c.text_strong
        };
        (look.fill.muted, c.border_strong, knob)
    };

    let pill = el()
        .key(format!("{key}-track"))
        .size(track_w, track_h)
        .radius(resolve_pill_radius(track_h * 0.5, style.corner_radius))
        .fill(track_fill)
        .border(1.0, track_border)
        .child(
            el().key(format!("{key}-knob"))
                .absolute(knob_x, (track_h - knob_d) * 0.5)
                .size(knob_d, knob_d)
                .radius(resolve_pill_radius(knob_d * 0.5, style.corner_radius))
                .fill(knob_fill),
        );

    row()
        .key(key)
        .role("switch")
        .label(label)
        .checked(checked)
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(10.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .hover_fill(kit.c.hover)
        .press_fill(kit.c.pressed)
        .cursor(Cursor::Pointer)
        .on_press(on_toggle)
        .child(
            text(label)
                .font(scale_text_style(kit.ty.ui_compact, style.font_scale))
                .color(kit.c.text_base)
                .truncate(),
        )
        .child(spacer())
        .child(pill)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentOption<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub disabled: bool,
}

#[must_use]
pub fn segmented_control<S: 'static>(
    key: &str,
    options: &[SegmentOption<'_>],
    selected_index: usize,
    look: &KylverLook,
    on_select: impl Fn(&mut S, usize) + Clone + 'static,
) -> El {
    segmented_control_styled(
        key,
        options,
        selected_index,
        look,
        PanelStyle::from_look(look),
        on_select,
    )
}

#[must_use]
pub fn segmented_control_styled<S: 'static>(
    key: &str,
    options: &[SegmentOption<'_>],
    selected_index: usize,
    look: &KylverLook,
    style: PanelStyle,
    on_select: impl Fn(&mut S, usize) + Clone + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut bar = row()
        .key(key)
        .role("radiogroup")
        .w_full()
        .padding(2.0)
        .gap(2.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .fill(look.fill.muted)
        .border(1.0, kit.alpha(c.std_border, c.std_border.a * 0.55));

    let seg_radius = resolve_panel_radius(look.round(4.0), style.corner_radius);
    let seg_font = scale_text_style(kit.ty.small_medium, style.font_scale);
    let active_fill = kit.alpha(c.bg_accent, 0.20);
    let active_hover = kit.alpha(c.bg_accent, 0.26);
    let active_press = kit.alpha(c.bg_accent, 0.31);
    let seg_backdrop = composite_srgb_over(look.fill.muted, c.bg_base);
    let active_ink = readable_accent_ink(
        look,
        seg_backdrop,
        [active_fill, active_hover, active_press],
    );

    for (idx, opt) in options.iter().enumerate() {
        let active = idx == selected_index;
        let ink = match (active, opt.disabled) {
            (true, _) => active_ink,
            (false, true) => c.text_muted,
            (false, false) => c.text_base,
        };
        let seg = el()
            .key(format!("{key}-{}", opt.id))
            .role("radio")
            .label(opt.label)
            .checked(active)
            .grow(1.0)
            .min_w(0.0)
            .h(26.0)
            .px(8.0)
            .center()
            .radius(seg_radius)
            .fill(if active {
                active_fill
            } else {
                Color::TRANSPARENT
            })
            .child(text(opt.label).font(seg_font).color(ink).truncate());
        let seg = if opt.disabled {
            seg.disabled(true)
        } else {
            let cb = on_select.clone();
            seg.hover_fill(if active { active_hover } else { c.hover })
                .press_fill(if active { active_press } else { c.pressed })
                .cursor(Cursor::Pointer)
                .on_press(move |state: &mut S| cb(state, idx))
        };
        bar = bar.child(seg);
    }
    bar
}

#[derive(Clone, Copy, Debug)]
pub struct PanelSliderSpec<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub a11y_label: &'a str,
    pub value_label: Option<&'a str>,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub step: Option<f64>,
    pub ticks: &'a [(f64, Option<&'a str>)],
    pub track_width: f32,
    pub muted: bool,
}

#[must_use]
pub fn normalize_slider_position(x: f32, width: f32) -> f32 {
    if !x.is_finite() || !is_positive_finite(width) {
        return 0.0;
    }
    (x / width).clamp(0.0, 1.0)
}

#[must_use]
pub fn panel_slider<S: 'static>(
    spec: PanelSliderSpec<'_>,
    look: &KylverLook,
    on_change: impl Fn(&mut S, f32, &mut Tx) + 'static,
) -> El {
    panel_slider_styled(spec, look, PanelStyle::from_look(look), on_change)
}

#[must_use]
pub fn panel_slider_styled<S: 'static>(
    spec: PanelSliderSpec<'_>,
    look: &KylverLook,
    style: PanelStyle,
    on_change: impl Fn(&mut S, f32, &mut Tx) + 'static,
) -> El {
    panel_slider_styled_with_phase(spec, look, style, move |state, value, _phase, tx| {
        on_change(state, value, tx);
    })
}

fn slider_header(spec: PanelSliderSpec<'_>, look: &KylverLook, style: PanelStyle) -> Option<El> {
    let kit = &look.kit;
    let readout = spec.value_label.filter(|s| !s.is_empty());
    if spec.label.is_empty() && readout.is_none() {
        return None;
    }
    let mut header = row().w_full().items_center().mb(4.0);
    if !spec.label.is_empty() {
        header = header.child(
            text(spec.label)
                .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                .color(kit.c.text_base),
        );
    }
    if let Some(val_txt) = readout {
        header = header.child(spacer()).child(
            text(val_txt)
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(kit.c.text_muted),
        );
    }

    Some(header)
}

fn slider_track_width(requested: f32) -> f32 {
    if requested.is_finite() {
        requested.max(60.0)
    } else {
        160.0
    }
}

impl PanelSliderSpec<'_> {
    fn position(&self, value: f64) -> f32 {
        let fraction = (value - self.min) / (self.max - self.min);
        crate::clamp_unit(fraction as f32, 0.0) * self.track_width
    }

    fn accessible_track<S: 'static>(
        &self,
        on_change: impl Fn(&mut S, f32, Phase, &mut Tx) + 'static,
    ) -> El {
        let (min, max, value) = (self.min, self.max, self.value);
        let span = max - min;
        let step = self
            .step
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(span / 100.0);
        let track = el()
            .key(format!("{}-track", self.key))
            .role("slider")
            .label(self.a11y_label)
            .a11y_value(
                self.value_label
                    .map_or_else(|| self.value.to_string(), str::to_owned),
            )
            .range_value(self.value, self.min, self.max);
        if !(span > 0.0 && span.is_finite() && step > 0.0) {
            return track.disabled(true);
        }
        let change = std::rc::Rc::new(on_change);
        let commit = {
            let change = change.clone();
            move |state: &mut S, target: f64, tx: &mut Tx| {
                let fraction = ((target - min) / span).clamp(0.0, 1.0);
                change(state, fraction as f32, Phase::Up, tx);
            }
        };
        let by_step = commit.clone();
        let limit = commit.clone();
        track
            .focusable(true)
            .range_step(step)
            .on_step(move |state: &mut S, steps: i32, tx: &mut Tx| {
                by_step(state, value + f64::from(steps) * step, tx);
            })
            .on_step_limit(move |state: &mut S, upper: bool, tx: &mut Tx| {
                limit(state, if upper { max } else { min }, tx);
            })
            .on_set_value(commit)
            .drag_threshold(0.0)
            .on_drag(move |state: &mut S, drag: &mut Drag, tx: &mut Tx| {
                let next = normalize_slider_position(drag.x, drag.w);
                change(state, next, drag.phase, tx);
            })
    }

    fn with_ticks(&self, mut track: El, look: &KylverLook, style: PanelStyle) -> El {
        let radius = resolve_pill_radius(1.0, style.corner_radius);
        // Below the thumb's travel, even at an exact tick value.
        for (index, &(value, _)) in self.ticks.iter().enumerate() {
            let x = (self.position(value) - 1.0).clamp(0.0, self.track_width - 2.0);
            track = track.child(
                el().key(format!("{}-tick-{index}", self.key))
                    .absolute(x, SLIDER_HIT_HEIGHT - 3.0)
                    .size(2.0, 3.0)
                    .radius(radius)
                    .fill(look.kit.c.text_muted)
                    .a11y_hidden(),
            );
        }
        track
    }

    // Confine each caption between the midpoints to its neighbors. At the
    // ends, shift only the caption inward, keeping the mark at the actual value.
    fn caption_bounds(&self, index: usize, x: f32, desired: f32) -> (f32, f32) {
        let midpoint = |&(v, _): &(f64, Option<&str>)| (self.position(v) + x) * 0.5;
        let left = self.ticks[..index].last().map_or(0.0, midpoint);
        let right = self.ticks.get(index + 1).map_or(self.track_width, midpoint);
        let width = desired.min((right - left).max(0.0));
        ((x - width * 0.5).min(right - width).max(left), width)
    }

    fn tick_captions(&self, look: &KylverLook, style: PanelStyle) -> Option<El> {
        let font = scale_text_style(look.kit.ty.small, style.font_scale);
        let height = font.line_height.max(font.size * 1.3);
        let mut labels = None;
        for (index, &(value, label)) in self.ticks.iter().enumerate() {
            let Some(label) = label.filter(|s| !s.is_empty()) else {
                continue;
            };
            let desired = font.size * label.chars().count() as f32;
            let (x, width) = self.caption_bounds(index, self.position(value), desired);
            let caption = text(label)
                .key(format!("{}-tick-label-{index}", self.key))
                .font(font)
                .color(look.kit.c.text_muted)
                .max_w(width)
                .truncate()
                .a11y_hidden();
            let row = labels.unwrap_or_else(|| el().size(self.track_width, height));
            labels = Some(
                row.child(
                    el().absolute(x, 0.0)
                        .size(width, height)
                        .center()
                        .child(caption),
                ),
            );
        }
        labels
    }
}

const SLIDER_HIT_HEIGHT: f32 = 20.0;

#[must_use]
pub fn panel_slider_styled_with_phase<S: 'static>(
    spec: PanelSliderSpec<'_>,
    look: &KylverLook,
    style: PanelStyle,
    on_change: impl Fn(&mut S, f32, Phase, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let track_w = slider_track_width(spec.track_width);
    let spec = PanelSliderSpec {
        track_width: track_w,
        ..spec
    };
    let track_h = 6.0;
    let hit_h = SLIDER_HIT_HEIGHT;
    let knob_d = 12.0;
    let fill_w = spec.position(spec.value);
    let knob_x = (fill_w - knob_d * 0.5).clamp(0.0, (track_w - knob_d).max(0.0));
    let track_r = resolve_pill_radius(track_h * 0.5, style.corner_radius);
    let knob_r = resolve_pill_radius(knob_d * 0.5, style.corner_radius);

    let track_fill = kit.alpha(look.fill.muted, look.fill.muted.a * 0.72);
    let track_border = kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.68);
    let (fill_color, knob_fill, knob_border) = if spec.muted {
        (kit.c.text_base, kit.c.text_strong, kit.c.text_strong)
    } else {
        (
            kit.c.bg_accent,
            look.transparency.opaque(kit.c.surface_raised),
            kit.c.border_active,
        )
    };
    let track = spec
        .accessible_track(on_change)
        .w(track_w)
        .h(hit_h)
        .focus_ring(2.0, 2.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .child(
            el().absolute(0.0, (hit_h - track_h) * 0.5)
                .size(track_w, track_h)
                .radius(track_r)
                .fill(track_fill)
                .border(1.0, track_border),
        )
        .child(
            el().absolute(0.0, (hit_h - track_h) * 0.5)
                .size(fill_w, track_h)
                .radius(track_r)
                .fill(fill_color),
        );

    let track = spec.with_ticks(track, look, style).child(
        el().key(format!("{}-thumb", spec.key))
            .absolute(knob_x, (hit_h - knob_d) * 0.5)
            .size(knob_d, knob_d)
            .radius(knob_r)
            .fill(knob_fill)
            .border(2.0, knob_border)
            .a11y_hidden(),
    );

    let mut slider = col().key(spec.key).w_full();
    if let Some(header) = slider_header(spec, look, style) {
        slider = slider.child(header);
    }
    slider = slider.child(track);
    if let Some(captions) = spec.tick_captions(look, style) {
        slider = slider.child(captions);
    }
    slider
}

#[must_use]
pub fn has_accessible_text(label: &str) -> bool {
    label.chars().any(|ch| {
        !ch.is_whitespace()
            && !matches!(ch,
                '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}' |
                '\u{fe0e}' | '\u{fe0f}' | '\u{200d}'
            )
    })
}

#[must_use]
pub fn panel_button_text(label: &str) -> El {
    let child = text(label);
    if has_accessible_text(label) {
        child
    } else {
        child.a11y_hidden()
    }
}

#[must_use]
pub fn panel_action_button<S: 'static>(
    key: &str,
    label: &str,
    glyph: Option<PanelGlyph<'_>>,
    tone: ActionTone,
    look: &KylverLook,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    panel_action_button_styled(
        key,
        label,
        glyph,
        tone,
        look,
        PanelStyle::from_look(look),
        on_press,
    )
}

#[must_use]
pub fn panel_action_button_styled<S: 'static>(
    key: &str,
    label: &str,
    glyph: Option<PanelGlyph<'_>>,
    tone: ActionTone,
    look: &KylverLook,
    style: PanelStyle,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let spec = PanelActionSpec {
        key,
        label,
        glyph,
        tone,
    };
    panel_action_button_frame(spec, look, style)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
}

#[derive(Clone, Copy, Debug)]
pub struct PanelActionSpec<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub glyph: Option<PanelGlyph<'a>>,
    pub tone: ActionTone,
}

#[must_use]
pub fn panel_action_button_frame(
    spec: PanelActionSpec<'_>,
    look: &KylverLook,
    style: PanelStyle,
) -> El {
    let PanelActionSpec {
        key,
        label,
        glyph,
        tone,
    } = spec;
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, hover, press, border, ink): (Color, Color, Color, Color, Color) = match tone {
        ActionTone::Neutral => (
            look.fill.muted,
            c.hover,
            c.pressed,
            kit.alpha(c.std_border, c.std_border.a * 0.85),
            c.text_base,
        ),
        ActionTone::Accent => {
            let fill = kit.alpha(c.bg_accent, 0.20);
            let hover = kit.alpha(c.bg_accent, 0.28);
            let press = kit.alpha(c.bg_accent, 0.36);
            let ink = readable_accent_ink(look, c.bg_base, [fill, hover, press]);
            (fill, hover, press, kit.alpha(c.bg_accent, 0.65), ink)
        }
        ActionTone::Danger => (
            c.danger.bg,
            kit.alpha(c.danger.fg, 0.22),
            kit.alpha(c.danger.fg, 0.30),
            c.danger.border,
            c.text_strong,
        ),
    };

    let icon_only = label.is_empty() && glyph.is_some();
    let mut btn = row()
        .key(key)
        .role("button")
        .label(label)
        .w_full()
        .h(32.0)
        .px(if icon_only { 0.0 } else { 10.0 })
        .gap(if icon_only { 0.0 } else { 8.0 })
        .items_center()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .fill(fill)
        .hover_fill(hover)
        .press_fill(press)
        .press_scale(0.98)
        .border(1.0, border);

    if icon_only {
        btn = btn.justify_center();
    }

    if let Some(g) = glyph {
        btn = btn.child(render_panel_glyph(g, 18.0, 14.0, ink));
    }

    if !icon_only {
        btn = btn.child(
            panel_button_text(label)
                .font(scale_text_style(kit.ty.ui_compact, style.font_scale))
                .color(ink)
                .truncate(),
        );
    }

    btn
}

#[derive(Clone, Copy, Debug)]
pub struct MenuRowSpec<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub trailing: Option<&'a str>,
    pub glyph: Option<PanelGlyph<'a>>,
    pub selected: bool,
    pub disabled: bool,
}

#[must_use]
pub fn menu_row<S: 'static>(
    spec: MenuRowSpec<'_>,
    look: &KylverLook,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    menu_row_styled(spec, look, PanelStyle::from_look(look), on_press)
}

#[must_use]
pub fn menu_row_styled<S: 'static>(
    spec: MenuRowSpec<'_>,
    look: &KylverLook,
    style: PanelStyle,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let kit = &look.kit;
    let fg = if spec.disabled {
        kit.c.text_faint
    } else if spec.selected {
        kit.c.text_accent
    } else {
        kit.c.text_base
    };
    let fill = if spec.selected {
        kit.alpha(kit.c.bg_accent, 0.14)
    } else {
        kit.alpha(kit.c.bg_base, 0.0)
    };

    let mut item = row()
        .key(spec.key)
        .role("menuitem")
        .label(spec.label)
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(5.0), style.corner_radius))
        .fill(fill);

    if !spec.disabled {
        item = item
            .hover_fill(kit.c.hover)
            .press_fill(kit.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(on_press);
    }

    if let Some(g) = spec.glyph {
        item = item.child(render_panel_glyph(g, 18.0, 14.0, fg));
    }

    item = item
        .child(
            text(spec.label)
                .font(scale_text_style(kit.ty.ui_compact, style.font_scale))
                .color(fg)
                .truncate(),
        )
        .child(spacer());

    if let Some(right_txt) = spec.trailing
        && !right_txt.is_empty()
    {
        item = item.child(
            text(right_txt)
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(if spec.selected {
                    kit.c.text_accent
                } else {
                    kit.c.text_muted
                }),
        );
    }

    item
}

#[cfg(test)]
mod tests {
    use kylver_tokens::{bundled_presets, kylver_dark};
    use rune::{Cx, Env, Runtime};

    use super::*;

    struct PanelHarness {
        look: KylverLook,
        toggled: bool,
        selected_segment: usize,
        slider_value: f32,
        row_clicks: usize,
        action_clicks: usize,
    }

    fn layout_selector(s: &PanelHarness) -> El {
        let segments = [
            SegmentOption {
                id: "master",
                label: "Master",
                disabled: false,
            },
            SegmentOption {
                id: "dwindle",
                label: "Dwindle",
                disabled: false,
            },
            SegmentOption {
                id: "scroll",
                label: "Scroll",
                disabled: false,
            },
        ];

        segmented_control(
            "test-seg",
            &segments,
            s.selected_segment,
            &s.look,
            |st: &mut PanelHarness, idx| {
                st.selected_segment = idx;
            },
        )
    }

    fn volume_slider(s: &PanelHarness) -> El {
        panel_slider(
            PanelSliderSpec {
                key: "test-slider",
                label: "Volume",
                a11y_label: "Volume",
                value_label: Some("50%"),
                value: f64::from(s.slider_value),
                min: 0.0,
                max: 1.0,
                step: None,
                ticks: &[(0.0, None), (0.5, None), (1.0, None)],
                track_width: 280.0,
                muted: false,
            },
            &s.look,
            |st: &mut PanelHarness, v, _| {
                st.slider_value = v;
            },
        )
    }

    fn harness_view(s: &PanelHarness, _cx: &mut Cx<PanelHarness>) -> El {
        panel_card_frame(
            "test-card",
            "Quick Settings",
            320.0,
            s.look.round(8.0),
            1.0,
            &s.look,
            [
                panel_hero(
                    "test-hero",
                    Some(PanelGlyph::Icon(IconName::Settings)),
                    "Quick Settings",
                    Some("Kylver Desktop"),
                    None,
                    &s.look,
                ),
                panel_separator(&s.look),
                panel_section_header("test-sec", "Controls", None, &s.look),
                toggle_switch(
                    "test-toggle",
                    "Frosted Glass",
                    s.toggled,
                    &s.look,
                    |st: &mut PanelHarness| {
                        st.toggled = !st.toggled;
                    },
                ),
                layout_selector(s),
                volume_slider(s),
                menu_row(
                    MenuRowSpec {
                        key: "test-row",
                        label: "Reload Theme",
                        trailing: Some("Ctrl+R"),
                        glyph: Some(PanelGlyph::Icon(IconName::Refresh)),
                        selected: true,
                        disabled: false,
                    },
                    &s.look,
                    |st: &mut PanelHarness| {
                        st.row_clicks += 1;
                    },
                ),
                panel_action_button(
                    "test-btn-accent",
                    "Apply",
                    Some(PanelGlyph::Icon(IconName::Check)),
                    ActionTone::Accent,
                    &s.look,
                    |st: &mut PanelHarness| {
                        st.action_clicks += 1;
                    },
                ),
                panel_action_button(
                    "test-btn-danger",
                    "Shutdown",
                    Some(PanelGlyph::Icon(IconName::Power)),
                    ActionTone::Danger,
                    &s.look,
                    |st: &mut PanelHarness| {
                        st.action_clicks += 1;
                    },
                ),
            ],
        )
    }

    #[test]
    fn panel_primitives_build_lay_out_and_respond_to_clicks() {
        let mut rt = Runtime::new(
            PanelHarness {
                look: KylverLook::from_tokens(&kylver_dark()),
                toggled: false,
                selected_segment: 0,
                slider_value: 0.5,
                row_clicks: 0,
                action_clicks: 0,
            },
            harness_view,
            (400.0, 500.0),
            Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);

        let rect_of = |rt: &Runtime<PanelHarness>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
        };

        for key in [
            "test-card",
            "test-hero",
            "test-sec",
            "test-toggle",
            "test-seg",
            "test-seg-dwindle",
            "test-slider",
            "test-row",
            "test-btn-accent",
            "test-btn-danger",
        ] {
            let rect = rect_of(&rt, key).unwrap_or_else(|| panic!("missing element `{key}`"));
            assert!(
                rect[2] > 0.0 && rect[3] > 0.0,
                "`{key}` has empty rect {rect:?}"
            );
        }

        // Click toggle switch
        let toggle = rect_of(&rt, "test-toggle").expect("toggle rect");
        rt.pointer_down(toggle[0] + 20.0, toggle[1] + toggle[3] * 0.5);
        rt.pointer_up(toggle[0] + 20.0, toggle[1] + toggle[3] * 0.5);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.toggled);

        // Click second segment ("dwindle")
        let seg = rect_of(&rt, "test-seg-dwindle").expect("segment rect");
        rt.pointer_down(seg[0] + seg[2] * 0.5, seg[1] + seg[3] * 0.5);
        rt.pointer_up(seg[0] + seg[2] * 0.5, seg[1] + seg[3] * 0.5);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected_segment, 1);

        // Click menu row & action button
        let row_r = rect_of(&rt, "test-row").expect("row rect");
        rt.pointer_down(row_r[0] + 20.0, row_r[1] + row_r[3] * 0.5);
        rt.pointer_up(row_r[0] + 20.0, row_r[1] + row_r[3] * 0.5);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.row_clicks, 1);

        let btn_r = rect_of(&rt, "test-btn-accent").expect("button rect");
        rt.pointer_down(btn_r[0] + 20.0, btn_r[1] + btn_r[3] * 0.5);
        rt.pointer_up(btn_r[0] + 20.0, btn_r[1] + btn_r[3] * 0.5);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.action_clicks, 1);
    }

    #[test]
    fn slider_normalization_and_contrast_helpers_hold_across_all_presets() {
        assert_eq!(normalize_slider_position(-10.0, 200.0), 0.0);
        assert!((normalize_slider_position(50.0, 200.0) - 0.25).abs() < 1e-6);
        assert_eq!(normalize_slider_position(250.0, 200.0), 1.0);
        assert_eq!(normalize_slider_position(f32::NAN, 200.0), 0.0);
        assert_eq!(normalize_slider_position(50.0, 0.0), 0.0);

        assert_eq!(resolve_panel_radius(8.0, 0.0), 0.0);
        assert_eq!(resolve_panel_radius(8.0, 6.0), 6.0);
        assert_eq!(resolve_panel_radius(99.0, 6.0), 99.0);
        assert_eq!(resolve_pill_radius(9.0, 0.0), 0.0);
        assert_eq!(resolve_pill_radius(9.0, 4.0), 9.0);

        for preset in bundled_presets() {
            let look = KylverLook::from_tokens(&preset);
            let (track, _, knob) = readable_checked_toggle_colors(&look);
            let base_bg = composite_srgb_over(look.kit.c.bg_base, Color::BLACK);
            let ratio = linear_contrast_ratio(knob, composite_srgb_over(track, base_bg));
            assert!(
                ratio >= MIN_INTERACTIVE_CONTRAST,
                "preset `{}` toggle contrast dipped to {ratio:.2}",
                preset.name
            );
        }
    }

    #[test]
    fn panel_hero_scales_title_once_when_base_size_differs_from_default() {
        let mut base_tokens = kylver_dark();
        base_tokens.typography.base_size = 12.0;
        let base_look = KylverLook::from_tokens(&base_tokens);

        let mut large_tokens = kylver_dark();
        large_tokens.typography.base_size = 18.0; // font_scale = 1.5
        let large_look = KylverLook::from_tokens(&large_tokens);

        // `look.ty` stays at canonical unscaled base metrics matching `look.kit.ty`.
        assert!((large_look.ty.title.size - 14.0).abs() < 1e-6);
        assert!((large_look.ty.title.line_height - 20.0).abs() < 1e-6);
        let style = PanelStyle::from_look(&large_look);
        assert!((style.font_scale - 1.5).abs() < 1e-6);
        let scaled = scale_text_style(large_look.ty.title, style.font_scale);
        assert!((scaled.size - 21.0).abs() < 1e-6);
        assert!((scaled.line_height - 30.0).abs() < 1e-6);

        // Verify in Rune layout that `panel_hero` title height grows ~1.5x (not 2.25x).
        fn hero_view(look: &KylverLook, _cx: &mut Cx<KylverLook>) -> El {
            col()
                .w_full()
                .child(panel_hero("hero", None, "Title", None, None, look))
        }
        let mut rt_base = Runtime::new(base_look, hero_view, (320.0, 120.0), Env::new(false, 1.0));
        rt_base.frame(1.0 / 60.0);
        let h_base = rt_base
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("hero"))
            .expect("base hero")
            .rect[3];

        let mut rt_large =
            Runtime::new(large_look, hero_view, (320.0, 120.0), Env::new(false, 1.0));
        rt_large.frame(1.0 / 60.0);
        let h_large = rt_large
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("hero"))
            .expect("large hero")
            .rect[3];

        assert!(
            (h_base - 20.0).abs() < 1.0,
            "expected base hero height ~20, got {h_base}"
        );
        assert!(
            (h_large - 30.0).abs() < 1.0,
            "expected single-scaled hero height ~30 (not double-scaled 45), got {h_large}"
        );
    }

    #[test]
    fn color_compositing_and_contrast_sanitize_non_finite_channels() {
        let bad = Color {
            r: f32::NAN,
            g: f32::INFINITY,
            b: f32::NEG_INFINITY,
            a: f32::NAN,
        };
        let out = composite_srgb_over(bad, Color::WHITE);
        assert!(out.r.is_finite() && (0.0..=1.0).contains(&out.r));
        assert!(out.g.is_finite() && (0.0..=1.0).contains(&out.g));
        assert!(out.b.is_finite() && (0.0..=1.0).contains(&out.b));
        assert_eq!(out.a, 1.0);

        let ratio = linear_contrast_ratio(bad, Color::WHITE);
        assert!(ratio.is_finite() && ratio >= 1.0);
    }

    fn neon_chrome() -> ShellDecorationChrome {
        use crate::look::{ShellBorderPaint, ShellBorderSpec, ShellShadowSpec};

        ShellDecorationChrome {
            pack_id: "kylver.neon".to_owned(),
            corner_radius: Some(10.0),
            border: Some(ShellBorderSpec {
                widths: [2.5; 4],
                paint: ShellBorderPaint::Gradient {
                    top: Color::WHITE,
                    bottom: Color::BLACK,
                },
                dash: None,
            }),
            shadows: vec![ShellShadowSpec {
                x: 0.0,
                y: 10.0,
                blur: 24.0,
                spread: 0.0,
                color: Color::BLACK.alpha(0.45),
                inset: false,
            }],
            glows: vec![
                ShellShadowSpec {
                    x: 0.0,
                    y: 0.0,
                    blur: 24.0,
                    spread: 2.0,
                    color: Color::WHITE.alpha(0.34),
                    inset: false,
                },
                ShellShadowSpec {
                    x: 0.0,
                    y: 0.0,
                    blur: 6.0,
                    spread: 0.0,
                    color: Color::WHITE.alpha(0.20),
                    inset: true,
                },
            ],
            reduced_motion: false,
        }
    }

    #[test]
    fn panel_card_frame_inherits_window_decoration_chrome_when_enabled() {
        use kylver_tokens::SemanticTokens;
        use rune::render::{KIND_INSET, KIND_SHADOW};

        let chrome = neon_chrome();

        fn card_view(look: &KylverLook, _cx: &mut Cx<KylverLook>) -> El {
            col().w_full().h_full().center().child(panel_card_frame(
                "decorated-card",
                "Decorated Card",
                280.0,
                12.0,
                1.0,
                look,
                [text("Hello").color(look.text_strong)],
            ))
        }

        // Disabled: no inner rim glow instance.
        let tokens_off = SemanticTokens::dark_default();
        let look_off = KylverLook::from_tokens(&tokens_off).with_decoration(Some(chrome.clone()));
        let mut rt_off = Runtime::new(look_off, card_view, (420.0, 260.0), Env::new(false, 1.0));
        rt_off.frame(1.0 / 60.0);
        let inset_off = rt_off
            .instances
            .iter()
            .filter(|i| i.params[1] == KIND_INSET && i.fill[3] > 1e-4)
            .count();
        assert_eq!(inset_off, 0);

        // Enabled: emits outer drop shadow + outer glow + inner rim glow.
        let mut tokens_on = SemanticTokens::dark_default();
        tokens_on.effects.shell_inherit_decorations = true;
        let look_on = KylverLook::from_tokens(&tokens_on).with_decoration(Some(chrome));
        let mut rt_on = Runtime::new(look_on, card_view, (420.0, 260.0), Env::new(false, 1.0));
        rt_on.frame(1.0 / 60.0);
        let outer_on = rt_on
            .instances
            .iter()
            .filter(|i| i.params[1] == KIND_SHADOW && i.fill[3] > 1e-4)
            .count();
        let inset_on = rt_on
            .instances
            .iter()
            .filter(|i| i.params[1] == KIND_INSET && i.fill[3] > 1e-4)
            .count();
        assert!(
            outer_on >= 2,
            "expected outer shadow + outer glow, got {outer_on}"
        );
        assert!(inset_on >= 1, "expected inner rim glow, got {inset_on}");
    }
}
