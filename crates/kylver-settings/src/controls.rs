//! Strata-modeled reusable native Rune controls and layout primitives styled from
//! [`kylver_kit::KylverLook`].

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::panel_ui::scale_text_style;
use kylver_kit::{IconName, KylverLook, ScrollBar, ScrollBarLook};
use kylver_protocol::ipc::OutputSummary;
use rune::{
    Align, Color, Cursor, Drag, El, Family, Key, KeyEvent, Phase, ScrollSpec, TextEdit, TextStyle,
    Tx, WheelEvent, col, el, row, text, text_input,
};
use rune_kit::{Placement, popover};

use crate::state::SettingsState;

/// Standard opacity applied to disabled rows and controls.
pub const DISABLED_OPACITY: f32 = 0.45;
/// Edge inset for Settings scrollbars.
pub const SCROLLBAR_EDGE_INSET: f32 = 2.0;
/// End inset for Settings scrollbars.
pub const SCROLLBAR_END_INSET: f32 = 4.0;

const SLIDER_WIDTH: f32 = 176.0;
const FIELD_SLOT_WIDTH: f32 = 72.0;
const WHEEL_PITCH: f32 = 40.0;
const EPSILON: f64 = 1e-9;

/// Creates a Settings scrollbar shown whenever its viewport overflows and hidden when it fits.
#[must_use]
pub fn settings_bar() -> ScrollBar {
    ScrollBar::always()
}

/// Builds a [`ScrollBarLook`] for Settings scroll viewports with explicit edge/end insets.
#[must_use]
pub fn settings_bar_look(look: &KylverLook, edge: f32, ends: f32) -> ScrollBarLook {
    ScrollBarLook::from_look(look).with_insets(edge, ends)
}

/// Bounded numeric range with step and display precision, matching Strata's slider/number-field
/// `Range`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    min: f64,
    max: f64,
    step: f64,
    page: f64,
    decimals: u8,
}

impl Range {
    /// Creates a new bounded numeric range `[min, max]` with increment `step`.
    ///
    /// Defensively sanitizes non-finite bounds, enforces `min <= max`, and ensures `step` is a
    /// positive finite increment so downstream clamping can never panic.
    #[must_use]
    pub fn new(min: f64, max: f64, step: f64) -> Self {
        let lo = if min.is_finite() { min } else { 0.0 };
        let hi = if max.is_finite() { max } else { lo };
        let (min, max) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        let step = if step.is_finite() && step > 0.0 {
            step
        } else {
            1.0
        };
        let page = if (step * 10.0).is_finite() {
            step * 10.0
        } else {
            step
        };
        Self {
            min,
            max,
            step,
            page,
            decimals: decimals_of(step),
        }
    }

    /// Configures the PageUp / PageDown step size.
    #[must_use]
    pub fn page(mut self, page: f64) -> Self {
        if page.is_finite() && page > 0.0 {
            self.page = page.max(self.step);
        }
        self
    }

    /// Lower bound.
    #[must_use]
    pub const fn min(self) -> f64 {
        self.min
    }

    /// Upper bound.
    #[must_use]
    pub const fn max(self) -> f64 {
        self.max
    }

    /// Single-step increment.
    #[must_use]
    pub const fn step(self) -> f64 {
        self.step
    }

    /// Number of single steps per PageUp / PageDown jump.
    #[must_use]
    pub fn page_steps(self) -> i32 {
        ((self.page / self.step).round() as i32).max(1)
    }

    /// Display decimal places inferred from [`Self::step`].
    #[must_use]
    pub const fn decimal_places(self) -> u8 {
        self.decimals
    }

    /// Clamps `value` into `[min, max]` and rounds to [`Self::decimal_places`].
    #[must_use]
    pub fn clamp(self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.min;
        }
        self.round(value.clamp(self.min, self.max))
    }

    /// Rounds `value` to [`Self::decimal_places`], normalizing `-0.0` to `0.0`.
    #[must_use]
    pub fn round(self, value: f64) -> f64 {
        let factor = 10_f64.powi(i32::from(self.decimals));
        let rounded = (value * factor).round() / factor;
        if rounded == 0.0 { 0.0 } else { rounded }
    }

    /// Snaps `value` to the nearest step multiple inside `[min, max]`.
    #[must_use]
    pub fn snap_to_grid(self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.min;
        }
        let clamped = value.clamp(self.min, self.max);
        let k = ((clamped - self.min) / self.step).round();
        let on = self.min + k * self.step;
        let on = if on > self.max + EPSILON || (self.max - clamped).abs() < (on - clamped).abs() {
            self.max
        } else {
            on
        };
        self.clamp(on)
    }

    /// Moves `value` by `steps` increments along the range grid.
    #[must_use]
    pub fn stepped(self, value: f64, steps: i32) -> f64 {
        let clamped = self.clamp(value);
        if steps == 0 {
            return clamped;
        }
        let at = (clamped - self.min) / self.step;
        let base = if steps > 0 {
            (at + EPSILON).floor()
        } else {
            (at - EPSILON).ceil()
        };
        self.clamp(self.min + (base + f64::from(steps)) * self.step)
    }

    /// Normalizes `value` into `[0.0, 1.0]`.
    #[must_use]
    pub fn fraction(self, value: f64) -> f64 {
        if !value.is_finite() || self.max <= self.min {
            return 0.0;
        }
        ((value - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
    }

    /// Maps normalized fraction `[0.0, 1.0]` back into `[min, max]`.
    #[must_use]
    pub fn at(self, frac: f64) -> f64 {
        if !frac.is_finite() {
            return self.min;
        }
        self.min + frac.clamp(0.0, 1.0) * (self.max - self.min)
    }

    /// Formats `value` with [`Self::decimal_places`] precision.
    #[must_use]
    pub fn format(self, value: f64) -> String {
        format!("{:.*}", usize::from(self.decimals), self.clamp(value))
    }
}

fn decimals_of(step: f64) -> u8 {
    let mut s = format!("{step:.6}");
    while s.ends_with('0') {
        s.pop();
    }
    s.split_once('.')
        .map_or(0, |(_, frac)| frac.len().min(6) as u8)
}

const fn takes_wheel(w: &WheelEvent) -> bool {
    let m = w.mods;
    w.dy != 0.0 && !(m.ctrl || m.alt || m.cmd || m.logo)
}

fn wheel_notches(pending: &mut f32, dy: f32, precise: bool) -> f32 {
    if dy == 0.0 {
        return 0.0;
    }
    if !precise {
        return dy.signum();
    }
    *pending += dy / WHEEL_PITCH;
    let whole = pending.trunc();
    *pending -= whole;
    whole
}

/// Numeric text input with optional `-` / `+` steppers and blur commit.
#[derive(Clone, Debug)]
pub struct NumberFieldState {
    range: Range,
    suffix: String,
    value: f64,
    /// Underlying Rune single-line text editor state.
    pub edit: TextEdit,
    invalid: bool,
    seen: bool,
    wheel: f32,
}

impl NumberFieldState {
    /// Creates a new numeric field initialized to `value` within `range`.
    #[must_use]
    pub fn new(value: f64, range: Range) -> Self {
        let value = range.clamp(value);
        Self {
            range,
            suffix: String::new(),
            value,
            edit: TextEdit::new(range.format(value)),
            invalid: false,
            seen: false,
            wheel: 0.0,
        }
    }

    /// Attaches a display unit suffix (e.g. `"%"`, `"px"`, `"×"`).
    #[must_use]
    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.suffix = suffix.into();
        self
    }

    /// Current committed numeric value.
    #[must_use]
    pub const fn value(&self) -> f64 {
        self.value
    }

    /// Configured numeric [`Range`].
    #[must_use]
    pub const fn range(&self) -> Range {
        self.range
    }

    /// Display unit suffix.
    #[must_use]
    pub fn unit(&self) -> &str {
        &self.suffix
    }

    /// Formatted value string including its unit suffix.
    #[must_use]
    pub fn value_text(&self) -> String {
        format!("{}{}", self.range.format(self.value), self.suffix)
    }

    /// Updates value unconditionally and synchronizes the displayed text.
    pub fn set_value(&mut self, value: f64) {
        self.value = self.range.clamp(value);
        self.show_value();
    }

    /// Synchronizes value from external state only when the text box is not focused.
    pub fn sync(&mut self, value: f64) {
        if !self.edit.focused {
            self.set_value(value);
        }
    }

    /// Re-validates the current edit buffer after user typing.
    pub fn edited(&mut self) {
        self.invalid = self.parse().is_none();
    }

    fn parse(&self) -> Option<f64> {
        let mut t = self.edit.text.trim();
        let unit = self.suffix.trim();
        if !unit.is_empty()
            && let Some(rest) = t.strip_suffix(unit)
        {
            t = rest.trim_end();
        }
        let digits = t.strip_prefix(['-', '+']).unwrap_or(t);
        let negative = t.starts_with('-');
        let points = digits.chars().filter(|&c| c == '.').count();
        let numeric = !digits.is_empty()
            && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
            && digits.chars().any(|c| c.is_ascii_digit())
            && points <= usize::from(self.range.decimal_places() > 0);
        if !numeric || (negative && self.range.min() >= 0.0) {
            return None;
        }
        let v = self.range.round(t.parse::<f64>().ok()?);
        (v >= self.range.min() && v <= self.range.max()).then_some(v)
    }

    /// Parses and commits the edit buffer, returning `Some(new_value)` when changed.
    pub fn commit_text(&mut self) -> Option<f64> {
        let moved = match self.parse() {
            Some(v) if (v - self.value).abs() > EPSILON => {
                self.value = v;
                true
            }
            _ => false,
        };
        self.show_value();
        moved.then_some(self.value)
    }

    /// Steps the numeric value by `steps` increments.
    pub fn step(&mut self, steps: i32) -> Option<f64> {
        let before = self.value;
        let _ = self.commit_text();
        self.value = self.range.stepped(self.value, steps);
        self.show_value();
        ((self.value - before).abs() > EPSILON).then_some(self.value)
    }

    /// Jumps to the range minimum (`max == false`) or maximum (`max == true`).
    pub fn jump_to_end(&mut self, max: bool) -> Option<f64> {
        let before = self.value;
        let _ = self.commit_text();
        self.value = if max {
            self.range.max()
        } else {
            self.range.min()
        };
        self.show_value();
        ((self.value - before).abs() > EPSILON).then_some(self.value)
    }

    /// Applies a mouse wheel delta to step the value.
    pub fn wheel(&mut self, dy: f32, precise: bool) -> Option<f64> {
        let notches = wheel_notches(&mut self.wheel, dy, precise);
        if notches == 0.0 {
            return None;
        }
        self.step(notches as i32)
    }

    /// Detects focus loss and commits any edited text.
    pub fn poll_blur(&mut self) -> Option<Option<f64>> {
        if self.edit.focused {
            self.seen = true;
            return None;
        }
        if !self.seen {
            return None;
        }
        self.seen = false;
        let prev = self.edit.text.clone();
        let moved = self.commit_text();
        (moved.is_some() || prev != self.edit.text).then_some(moved)
    }

    fn show_value(&mut self) {
        let formatted = self.range.format(self.value);
        if self.edit.text != formatted {
            self.edit.replace_text(formatted);
        }
        self.invalid = false;
    }
}

/// Interactive slider drag/step state, matching Strata's `SliderState`.
#[derive(Clone, Debug)]
pub struct SliderState {
    range: Range,
    value: f64,
    grab: Option<(f64, f32)>,
    width: f32,
}

impl SliderState {
    /// Creates a new slider initialized to `value` within `range`.
    #[must_use]
    pub fn new(value: f64, range: Range) -> Self {
        Self {
            range,
            value: range.clamp(value),
            grab: None,
            width: 0.0,
        }
    }

    /// Current slider value.
    #[must_use]
    pub const fn value(&self) -> f64 {
        self.value
    }

    /// Configured [`Range`].
    #[must_use]
    pub const fn range(&self) -> Range {
        self.range
    }

    /// `true` while the user is dragging the slider thumb.
    #[must_use]
    pub const fn dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// Sets the slider value directly, clamped to [`Self::range`].
    pub fn set_value(&mut self, value: f64) {
        self.value = self.range.clamp(value);
    }

    fn set_width(&mut self, w: f32) -> bool {
        let changed = (self.width - w).abs() > 0.01;
        self.width = w;
        changed
    }

    fn x_of(&self, value: f64, knob: f32) -> f32 {
        let travel = (self.width - knob).max(0.0);
        knob / 2.0 + self.range.fraction(value) as f32 * travel
    }

    fn value_at(&self, x: f32, knob: f32) -> f64 {
        let travel = (self.width - knob).max(1.0);
        self.range.at(f64::from((x - knob / 2.0) / travel))
    }

    fn drag_value(&self, x: f32, knob: f32, snaps: &[f64]) -> f64 {
        let raw = self.value_at(x, knob);
        let snap_within = 12.0;
        let near = snaps
            .iter()
            .map(|&s| (s, (self.x_of(s, knob) - self.x_of(raw, knob)).abs()))
            .filter(|&(_, d)| d < snap_within)
            .min_by(|a, b| a.1.total_cmp(&b.1));
        match near {
            Some((s, _)) => self.range.clamp(s),
            None => self.range.snap_to_grid(raw),
        }
    }

    fn move_to(&mut self, next: f64) -> bool {
        let next = self.range.clamp(next);
        if (next - self.value).abs() > EPSILON {
            self.value = next;
            true
        } else {
            false
        }
    }

    fn press(&mut self, x: f32, knob: f32, snaps: &[f64]) -> bool {
        let centre = self.x_of(self.value, knob);
        let on_knob = (x - centre).abs() <= knob / 2.0;
        self.grab = Some((self.value, if on_knob { x - centre } else { 0.0 }));
        if on_knob {
            return false;
        }
        let next = self.drag_value(x, knob, snaps);
        self.move_to(next)
    }

    fn drag(&mut self, x: f32, knob: f32, snaps: &[f64]) -> bool {
        let Some((_, offset)) = self.grab else {
            return false;
        };
        let next = self.drag_value(x - offset, knob, snaps);
        self.move_to(next)
    }

    fn release(&mut self, cancelled: bool) -> bool {
        let Some((start, _)) = self.grab.take() else {
            return false;
        };
        if cancelled {
            self.move_to(start)
        } else {
            false
        }
    }

    fn step(&mut self, steps: i32) -> bool {
        let next = self.range.stepped(self.value, steps);
        self.move_to(next)
    }

    fn jump_to_end(&mut self, max: bool) -> bool {
        let next = if max {
            self.range.max()
        } else {
            self.range.min()
        };
        self.move_to(next)
    }
}

/// Paired state for a Strata slider and direct numeric input box.
#[derive(Clone, Debug)]
pub struct SliderFieldState {
    /// Interactive slider drag state.
    pub slider: SliderState,
    /// Companion numeric input box state.
    pub field: NumberFieldState,
}

impl SliderFieldState {
    /// Creates a paired slider + numeric field state initialized to `value`.
    #[must_use]
    pub fn new(value: f64, range: Range, suffix: impl Into<String>) -> Self {
        Self {
            slider: SliderState::new(value, range),
            field: NumberFieldState::new(value, range).suffix(suffix),
        }
    }

    /// Returns `true` when the companion text field holds keyboard focus.
    #[must_use]
    pub const fn focused(&self) -> bool {
        self.field.edit.focused
    }

    /// Syncs both slider (unless dragging) and field (unless focused) from an external value.
    pub fn sync(&mut self, value: f64) {
        if !self.slider.dragging() {
            self.slider.set_value(value);
        }
        self.field.sync(value);
    }

    /// Mirrors a slider change into the companion numeric text box.
    pub fn set_from_slider(&mut self, value: f64) {
        self.field.set_value(value);
    }

    /// Mirrors a numeric text box change into the slider thumb.
    pub fn set_from_field(&mut self, value: f64) {
        self.slider.set_value(value);
    }
}

/// Mixes two linear Rune colors in sRGB space (matching Strata's `controls::mix_srgb`).
#[must_use]
pub fn mix_srgb(base: Color, other: Color, t: f32) -> Color {
    let ch = |a: f32, b: f32| {
        let sa = rune::color::srgb_encode(a);
        let sb = rune::color::srgb_encode(b);
        rune::color::srgb_decode(sa + (sb - sa) * t)
    };
    Color {
        r: ch(base.r, other.r),
        g: ch(base.g, other.g),
        b: ch(base.b, other.b),
        a: base.a + (other.a - base.a) * t,
    }
}

/// Scales any [`TextStyle`] cleanly by `look.font_scale()`.
#[must_use]
pub fn scaled_font(look: &KylverLook, style: TextStyle) -> TextStyle {
    scale_text_style(style, look.font_scale())
}

/// Body text style scaled by `look.font_scale()`.
#[must_use]
pub fn body_font(look: &KylverLook) -> TextStyle {
    scaled_font(look, look.kit.ty.ui)
}

/// Compact UI text style for inputs and steppers, scaled by `look.font_scale()`.
#[must_use]
pub fn compact_font(look: &KylverLook) -> TextStyle {
    scaled_font(look, look.kit.ty.ui_compact)
}

/// Small medium-weight text style for badges and segmented toggles.
#[must_use]
pub fn small_medium_font(look: &KylverLook) -> TextStyle {
    scaled_font(look, look.kit.ty.small_medium)
}

/// Monospace keycap / path text style scaled by `look.font_scale()`.
#[must_use]
pub fn mono_font(look: &KylverLook) -> TextStyle {
    scaled_font(
        look,
        TextStyle {
            family: Family::Mono,
            weight: 500.0,
            ..look.kit.ty.small_medium
        },
    )
}

/// Row and navigation title style (`weight: 600.0`, scaled by `look.font_scale()`).
#[must_use]
pub fn row_title_font(look: &KylverLook) -> TextStyle {
    scaled_font(
        look,
        TextStyle {
            weight: 600.0,
            ..look.kit.ty.ui
        },
    )
}

/// Secondary description style scaled by `look.font_scale()`.
#[must_use]
pub fn row_desc_font(look: &KylverLook) -> TextStyle {
    scaled_font(look, look.kit.ty.small)
}

/// Uppercase section heading style (`weight: 700.0`, `tracking: 1.5`, scaled).
#[must_use]
pub fn section_heading_font(look: &KylverLook) -> TextStyle {
    scaled_font(
        look,
        TextStyle {
            weight: 700.0,
            tracking: 1.5,
            ..look.ty.heading
        },
    )
}

/// Main page header title style (`weight: 700.0`, scaled).
#[must_use]
pub fn page_title_font(look: &KylverLook) -> TextStyle {
    scaled_font(
        look,
        TextStyle {
            weight: 700.0,
            ..look.ty.title
        },
    )
}

/// Elevated card fill matching Strata's translucent surface formula when transparency is enabled,
/// and preserving rich dark-theme contrast when opaque.
#[must_use]
pub fn card_surface(look: &KylverLook) -> Color {
    let bg = look.transparency.opaque(look.kit.c.bg_base);
    if look.transparency.enabled {
        let base = mix_srgb(bg, look.fill.muted, 0.25);
        return Color {
            a: (look.transparency.raised_opacity * 0.65).clamp(0.35, 0.88),
            ..base
        };
    }
    if !look.is_light {
        let layer = look.transparency.opaque(look.kit.c.layer_01);
        if bg != layer {
            return mix_srgb(bg, layer, 0.35);
        }
        return mix_srgb(bg, Color::BLACK, 0.14);
    }
    mix_srgb(bg, look.fill.muted, 0.25)
}

/// Subtle panel and divider border (`alpha(border.subtle, 0.55)`).
#[must_use]
pub fn panel_border(look: &KylverLook) -> Color {
    let border = look.border_subtle;
    look.kit.alpha(border, border.a * 0.55)
}

/// Control outline border (`alpha(border.base, 0.90)`).
#[must_use]
pub fn control_border(look: &KylverLook) -> Color {
    let border = look.border_base;
    look.kit.alpha(border, border.a * 0.90)
}

/// Uppercase section heading above a settings card (`THEME`, `SHAPE`, `TRANSPARENCY`, etc.).
#[must_use]
pub fn section_heading(look: &KylverLook, title: &str, first: bool) -> El {
    text(title.to_owned())
        .font(section_heading_font(look))
        .color(look.kit.c.text_muted)
        .px(4.0)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(10.0)
}

/// Rounded settings card grouping related rows with 1px horizontal dividers.
#[must_use]
pub fn group_card(look: &KylverLook, rows: Vec<Option<El>>) -> Option<El> {
    let visible: Vec<El> = rows.into_iter().flatten().collect();
    if visible.is_empty() {
        return None;
    }
    let border = panel_border(look);
    let mut card = col()
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, border);
    for (idx, item) in visible.into_iter().enumerate() {
        let row_key = item.key_ref().map(|k| format!("card-row-{k}"));
        let wrapped = if idx > 0 {
            let mut slot = col()
                .w_full()
                .min_w(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], border);
            if let Some(key) = row_key {
                slot = slot.key(key);
            }
            slot.child(item)
        } else if let Some(key) = row_key {
            col().key(key).w_full().min_w(0.0).child(item)
        } else {
            item
        };
        card = card.child(wrapped);
    }
    Some(card)
}

/// Descriptor for a single row inside a settings card.
#[derive(Clone, Copy)]
pub struct RowSpec<'a> {
    /// Stable suffix used for Rune element keys.
    pub key: &'a str,
    /// Primary setting label.
    pub title: &'a str,
    /// Secondary muted explanation wrapping cleanly below the title.
    pub description: &'a str,
    /// `true` for dependent sub-rows prefixed with `CornerDownRight`.
    pub indented: bool,
    /// `true` when the setting is currently inactive (renders at `0.45` opacity).
    pub disabled: bool,
    /// `true` to show the `6×6` accent override dot next to the title.
    pub overridden: bool,
}

impl<'a> RowSpec<'a> {
    /// Creates a standard top-level enabled row specification.
    #[must_use]
    pub const fn new(key: &'a str, title: &'a str, description: &'a str) -> Self {
        Self {
            key,
            title,
            description,
            indented: false,
            disabled: false,
            overridden: false,
        }
    }

    /// Marks this row as an indented sub-setting.
    #[must_use]
    pub const fn indented(mut self) -> Self {
        self.indented = true;
        self
    }

    /// Sets disabled visual state (`0.45` opacity).
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Sets the `6×6` accent override indicator dot.
    #[must_use]
    pub const fn overridden(mut self, overridden: bool) -> Self {
        self.overridden = overridden;
        self
    }
}

/// Horizontal settings row with title + description on the left and a control on the right.
#[must_use]
pub fn option_row(look: &KylverLook, spec: RowSpec<'_>, control: El) -> El {
    let c = &look.kit.c;
    let mut title_line = row().w_full().min_w(0.0).gap(look.space.xs).items_center();
    if spec.indented {
        title_line = title_line.child(look.icon_el(
            IconName::CornerDownRight,
            12.0,
            look.kit.alpha(c.icon_accent, 0.65),
        ));
    }
    title_line = title_line.child(
        text(spec.title.to_owned())
            .key(format!("settings-row-title-{}", spec.key))
            .font(row_title_font(look))
            .color(c.text_base)
            .shrink()
            .min_w(0.0)
            .truncate(),
    );
    if spec.overridden {
        title_line = title_line.child(
            el().key(format!("settings-override-dot-{}", spec.key))
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(c.bg_accent)
                .a11y_hidden(),
        );
    }

    let mut copy = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(title_line);
    if !spec.description.is_empty() {
        copy = copy.child(
            text(spec.description.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );
    }
    if spec.disabled {
        copy = copy.layer_opacity(DISABLED_OPACITY);
    }

    row()
        .key(format!("settings-row-{}", spec.key))
        .w_full()
        .min_w(0.0)
        .pl(if spec.indented { 28.0 } else { 18.0 })
        .pr(18.0)
        .py(15.0)
        .gap(look.space.xl)
        .items_center()
        .child(copy)
        .child(control)
}

/// Strata toggle switch (`46×24` track, `20×20` sliding thumb).
#[must_use]
pub fn switch_control(
    look: &KylverLook,
    key: String,
    label: &str,
    checked: bool,
    disabled: bool,
    on_toggle: impl Fn(&mut SettingsState, bool, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let track_w = 46.0;
    let track_h = 24.0;
    let knob_size = 20.0;
    let inset = 2.0;
    let track_radius = look.round(24.0).min(track_h / 2.0);
    let knob_radius = look.round(20.0).min(knob_size / 2.0);

    let (track_fill, track_border, track_hover, knob_fill) = if checked {
        (
            kit.alpha(c.bg_accent, 0.25),
            kit.alpha(c.bg_accent, 0.65),
            kit.alpha(c.bg_accent, 0.32),
            c.bg_accent,
        )
    } else {
        (look.fill.muted, c.border_strong, c.hover, c.text_muted)
    };
    let knob_x = if checked {
        track_w - inset - knob_size
    } else {
        inset
    };

    let knob = el()
        .key("thumb")
        .size(knob_size, knob_size)
        .absolute(knob_x, inset)
        .radius(knob_radius)
        .fill(knob_fill)
        .motion(kit.motion.control)
        .a11y_hidden();

    let mut track = el()
        .key(key)
        .role("switch")
        .label(label.to_owned())
        .checked(checked)
        .size(track_w, track_h)
        .radius(track_radius)
        .fill(track_fill)
        .border(1.0, track_border)
        .focus_ring(2.0, 2.0, c.border_focus)
        .focusable(!disabled)
        .disabled(disabled)
        .motion(kit.motion.control)
        .child(knob);

    if disabled {
        track = track.layer_opacity(DISABLED_OPACITY);
    } else {
        track = track
            .cursor(Cursor::Pointer)
            .hover(track_hover)
            .press_on_return()
            .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| {
                on_toggle(s, !checked, tx);
            });
    }
    track
}

/// Settings row containing a Strata [`switch_control`].
#[must_use]
pub fn switch_row(
    look: &KylverLook,
    spec: RowSpec<'_>,
    checked: bool,
    on_toggle: impl Fn(&mut SettingsState, bool, &mut Tx) + 'static,
) -> El {
    let toggle = switch_control(
        look,
        format!("settings-switch-{}", spec.key),
        spec.title,
        checked,
        spec.disabled,
        on_toggle,
    );
    option_row(look, spec, toggle)
}

/// Renders a Strata numeric input with optional `-` / `+` stepper buttons.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "explicit field wiring keeps control stateless"
)]
pub fn number_field_el(
    state: &SettingsState,
    look: &KylverLook,
    key: &'static str,
    label: &'static str,
    get: fn(&SettingsState) -> &NumberFieldState,
    get_mut: fn(&mut SettingsState) -> &mut NumberFieldState,
    steppers: bool,
    disabled: bool,
    on_change: fn(&mut SettingsState, f64, &mut Tx),
) -> El {
    let st = get(state);
    let k = &look.kit;
    let c = &k.c;
    let range = st.range();
    let font = compact_font(look);
    let height = 32.0;
    let focused = st.edit.focused && !disabled;
    let invalid = st.invalid && !disabled;
    let ink = if invalid && k.invalid_text {
        c.danger.fg
    } else {
        c.text_base
    };
    let digits = [range.format(range.min()), range.format(range.max())]
        .iter()
        .map(|t| rune::text::advance(t, font))
        .fold(0.0_f32, f32::max);

    let mut field = text_input(&st.edit, font)
        .single_line()
        .key(format!("{key}-input"))
        .label(label.to_owned())
        .w((digits.ceil() + look.space.xs).max(32.0))
        .align(Align::Center)
        .color(ink)
        .caret(ink, k.selection())
        .spellcheck(false)
        .invalid(invalid);

    if disabled {
        field = field.disabled(true);
    } else {
        field = field
            .on_edit(move |s: &mut SettingsState| &mut get_mut(s).edit)
            .on_input_change(move |s: &mut SettingsState, _: &mut Tx| get_mut(s).edited())
            .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                let m = ev.mods;
                if m.shift || m.alt || m.logo || m.cmd {
                    return false;
                }
                let st = get_mut(s);
                let page = st.range().page_steps();
                let moved = if m.ctrl {
                    match ev.key {
                        Key::Home | Key::PageDown => st.jump_to_end(false),
                        Key::End | Key::PageUp => st.jump_to_end(true),
                        _ => return false,
                    }
                } else {
                    match ev.key {
                        Key::Enter => st.commit_text(),
                        Key::Up => st.step(1),
                        Key::Down => st.step(-1),
                        Key::PageUp => st.step(page),
                        Key::PageDown => st.step(-page),
                        _ => return false,
                    }
                };
                if let Some(v) = moved {
                    on_change(s, v, tx);
                }
                true
            });
    }

    let mut value_box = row()
        .min_w(42.0)
        .px(look.space.sm)
        .gap(look.space.xxs)
        .center()
        .child(field);
    if !st.unit().is_empty() {
        value_box = value_box.child(
            text(st.unit().to_owned())
                .font(font)
                .color(c.text_muted)
                .a11y_hidden(),
        );
    }

    let at_min = st.value() <= range.min() + EPSILON;
    let at_max = st.value() >= range.max() - EPSILON;
    let border_color = if disabled {
        c.border_disabled
    } else if invalid {
        c.danger.fg
    } else if focused {
        c.border_focus
    } else {
        c.border_strong
    };

    let stepper_btn = |up: bool, at_end: bool| {
        let glyph = if up { IconName::Plus } else { IconName::Minus };
        let off = disabled || at_end;
        let divider = if disabled {
            c.border_disabled
        } else {
            c.border_strong
        };
        let sides = if up {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0, 0.0]
        };
        let mut b = el()
            .key(format!(
                "{key}-{}",
                if up { "increase" } else { "decrease" }
            ))
            .role("button")
            .w(32.0)
            .h(height - 2.0)
            .border_sides(sides, divider)
            .center()
            .child(look.icon_el(glyph, 14.0, if off { c.icon_faint } else { c.icon_accent }))
            .a11y_hidden();
        if !off {
            b = b
                .cursor(Cursor::Pointer)
                .hit()
                .hover(c.hover)
                .press(c.pressed)
                .focusable(false)
                .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| {
                    if let Some(v) = get_mut(s).step(if up { 1 } else { -1 }) {
                        on_change(s, v, tx);
                    }
                });
        }
        b
    };

    let mut frame = row()
        .role("textbox")
        .h(height)
        .items_center()
        .children(steppers.then(|| stepper_btn(false, at_min)))
        .child(value_box)
        .children(steppers.then(|| stepper_btn(true, at_max)))
        .radius(look.round(8.0))
        .fill(if disabled {
            c.surface_disabled
        } else {
            look.fill.muted
        })
        .border(1.0, border_color);

    if disabled {
        frame = frame.layer_opacity(DISABLED_OPACITY);
    } else if invalid {
        frame = frame.outline(2.0, -2.0, c.danger.fg);
    } else if focused {
        frame = frame.outline(2.0, -2.0, c.border_focus);
    }

    let mut spin = el()
        .key(key)
        .role("spinbutton")
        .label(label.to_owned())
        .range_value(st.value(), range.min(), range.max())
        .range_step(range.step())
        .a11y_value(st.value_text())
        .invalid(invalid)
        .child(frame);

    if disabled {
        return spin.disabled(true);
    }

    spin = spin
        .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
            if let Some(v) = get_mut(s).step(steps) {
                on_change(s, v, tx);
            }
        })
        .focusable(false)
        .on_wheel(move |s: &mut SettingsState, w: WheelEvent, tx: &mut Tx| {
            if !takes_wheel(&w) {
                return false;
            }
            if let Some(v) = get_mut(s).wheel(w.dy, w.precise) {
                on_change(s, v, tx);
            }
            true
        });

    spin
}

/// Renders a paired Strata slider + inline numeric text box.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "explicit slider-field wiring avoids macro boilerplate"
)]
pub fn slider_field_el(
    state: &SettingsState,
    look: &KylverLook,
    key: &'static str,
    label: &'static str,
    get: fn(&SettingsState) -> &SliderFieldState,
    get_mut: fn(&mut SettingsState) -> &mut SliderFieldState,
    snaps: &'static [f64],
    disabled: bool,
    on_change: fn(&mut SettingsState, f64, &mut Tx),
) -> El {
    let pair = get(state);
    let st = &pair.slider;
    let k = &look.kit;
    let c = &k.c;
    let range = st.range();
    let value = st.value();

    let height = 24.0;
    let knob = 16.0;
    let track = 6.0;
    let tick = 4.0;
    let mid = height / 2.0;
    let w = if st.width > 1.0 {
        st.width
    } else {
        SLIDER_WIDTH
    };
    let travel = (w - knob).max(0.0);
    let x = knob / 2.0 + range.fraction(value) as f32 * travel;

    let mut slider = el()
        .key(key)
        .role("slider")
        .label(label.to_owned())
        .a11y_value(pair.field.value_text())
        .w_full()
        .h(height)
        .min_w(knob)
        .range_value(value, range.min(), range.max())
        .range_step(range.step())
        .on_layout_tx(move |s: &mut SettingsState, r: [f32; 4], tx: &mut Tx| {
            if !get_mut(s).slider.set_width(r[2]) {
                tx.live_only();
            }
        });

    let track_y = mid - track / 2.0;
    let track_radius = look.round(999.0).min(track / 2.0);
    let knob_radius = look.round(999.0).min(knob / 2.0);
    let track_fill = k.alpha(look.fill.muted, look.fill.muted.a * 0.72);
    let track_border = k.alpha(c.std_border, c.std_border.a * 0.68);

    slider = slider
        .child(
            el().key(format!("{key}-track"))
                .pin(Some(0.0), Some(track_y), None, None)
                .size(w, track)
                .radius(track_radius)
                .fill(track_fill)
                .border(1.0, track_border)
                .a11y_hidden(),
        )
        .child(
            el().key(format!("{key}-fill"))
                .pin(Some(0.0), Some(track_y), None, None)
                .size(x, track)
                .radius(track_radius)
                .fill(c.bg_accent)
                .a11y_hidden(),
        );

    for (i, &snap_val) in snaps.iter().enumerate() {
        let sx = knob / 2.0 + range.fraction(range.clamp(snap_val)) as f32 * travel;
        slider = slider.child(
            el().key(format!("{key}-tick-{i}"))
                .pin(Some(sx - 0.5), Some(height - tick), None, None)
                .size(1.0, tick)
                .fill(c.text_muted)
                .a11y_hidden(),
        );
    }

    let knob_fill = if st.dragging() && !disabled {
        look.fill.highlight
    } else {
        look.transparency.opaque(c.surface_raised)
    };
    let mut knob_el = el()
        .key(format!("{key}-knob"))
        .pin(Some(x - knob / 2.0), Some(mid - knob / 2.0), None, None)
        .size(knob, knob)
        .radius(knob_radius)
        .fill(knob_fill)
        .border(2.0, c.border_active)
        .shadow(2.0, 7.0, k.alpha(c.bg_base, 0.7))
        .a11y_hidden();

    if !disabled {
        knob_el = knob_el.hover(look.fill.highlight);
        if st.dragging() {
            knob_el = knob_el.scale(1.15);
        }
    }
    slider = slider.child(knob_el);

    if disabled {
        slider = slider.disabled(true).layer_opacity(0.5);
    } else {
        slider = slider
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 2.0, c.border_focus)
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                let moved = {
                    let sl = &mut get_mut(s).slider;
                    if sl.width <= 1.0 {
                        sl.set_width(SLIDER_WIDTH);
                    }
                    match d.phase {
                        Phase::Down => sl.press(d.x, knob, snaps),
                        Phase::Move => sl.drag(d.x, knob, snaps),
                        Phase::Up => sl.release(d.cancelled()),
                    }
                };
                if moved {
                    let v = get(s).slider.value();
                    get_mut(s).set_from_slider(v);
                    on_change(s, v, tx);
                }
            })
            .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
                if get_mut(s).slider.step(steps) {
                    let v = get(s).slider.value();
                    get_mut(s).set_from_slider(v);
                    on_change(s, v, tx);
                }
            })
            .on_step_limit(move |s: &mut SettingsState, max: bool, tx: &mut Tx| {
                if get_mut(s).slider.jump_to_end(max) {
                    let v = get(s).slider.value();
                    get_mut(s).set_from_slider(v);
                    on_change(s, v, tx);
                }
            });
    }

    let field_el =
        number_field_for_slider(state, look, key, label, get, get_mut, disabled, on_change);

    row()
        .gap(look.space.md)
        .items_center()
        .child(row().w(SLIDER_WIDTH).items_center().child(slider))
        .child(
            row()
                .min_w(FIELD_SLOT_WIDTH)
                .justify_end()
                .items_center()
                .child(field_el),
        )
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors slider_field_el accessors"
)]
fn number_field_for_slider(
    state: &SettingsState,
    look: &KylverLook,
    key: &'static str,
    label: &'static str,
    get: fn(&SettingsState) -> &SliderFieldState,
    get_mut: fn(&mut SettingsState) -> &mut SliderFieldState,
    disabled: bool,
    on_change: fn(&mut SettingsState, f64, &mut Tx),
) -> El {
    let st = &get(state).field;
    let k = &look.kit;
    let c = &k.c;
    let range = st.range();
    let font = compact_font(look);
    let height = 32.0;
    let focused = st.edit.focused && !disabled;
    let invalid = st.invalid && !disabled;
    let ink = if invalid && k.invalid_text {
        c.danger.fg
    } else {
        c.text_base
    };
    let digits = [range.format(range.min()), range.format(range.max())]
        .iter()
        .map(|t| rune::text::advance(t, font))
        .fold(0.0_f32, f32::max);

    let mut field = text_input(&st.edit, font)
        .single_line()
        .key(format!("{key}-field-input"))
        .label(label.to_owned())
        .w((digits.ceil() + look.space.xs).max(30.0))
        .align(Align::Center)
        .color(ink)
        .caret(ink, k.selection())
        .spellcheck(false)
        .invalid(invalid);

    if disabled {
        field = field.disabled(true);
    } else {
        field = field
            .on_edit(move |s: &mut SettingsState| &mut get_mut(s).field.edit)
            .on_input_change(move |s: &mut SettingsState, _: &mut Tx| get_mut(s).field.edited())
            .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                let m = ev.mods;
                if m.shift || m.alt || m.logo || m.cmd || m.ctrl {
                    return false;
                }
                let f = &mut get_mut(s).field;
                let page = f.range().page_steps();
                let moved = match ev.key {
                    Key::Enter => f.commit_text(),
                    Key::Up => f.step(1),
                    Key::Down => f.step(-1),
                    Key::PageUp => f.step(page),
                    Key::PageDown => f.step(-page),
                    _ => return false,
                };
                if let Some(v) = moved {
                    get_mut(s).set_from_field(v);
                    on_change(s, v, tx);
                }
                true
            });
    }

    let mut value_box = row()
        .min_w(40.0)
        .px(look.space.sm)
        .gap(look.space.xxs)
        .center()
        .child(field);
    if !st.unit().is_empty() {
        value_box = value_box.child(
            text(st.unit().to_owned())
                .font(font)
                .color(c.text_muted)
                .a11y_hidden(),
        );
    }

    let border_color = if disabled {
        c.border_disabled
    } else if invalid {
        c.danger.fg
    } else if focused {
        c.border_focus
    } else {
        c.border_strong
    };

    let mut frame = row()
        .key(format!("{key}-field"))
        .role("textbox")
        .h(height)
        .items_center()
        .child(value_box)
        .radius(look.round(8.0))
        .fill(if disabled {
            c.surface_disabled
        } else {
            look.fill.muted
        })
        .border(1.0, border_color);

    if disabled {
        frame = frame.layer_opacity(DISABLED_OPACITY);
    } else if invalid {
        frame = frame.outline(2.0, -2.0, c.danger.fg);
    } else if focused {
        frame = frame.outline(2.0, -2.0, c.border_focus);
    }
    frame
}

/// Callback executed when a dropdown choice or segmented toggle is picked.
pub type PickHandler = Rc<dyn Fn(&mut SettingsState, &mut Tx)>;

/// Segment label, active flag, and click handler.
pub type SegmentChoice = (&'static str, bool, PickHandler);

/// Owned segment choice entry for dynamic segmented toggle strips.
pub type OwnedSegmentChoice = (String, bool, PickHandler);

/// Option inside a Strata dropdown choice menu.
pub struct ChoiceOption {
    /// Display label rendered in the menu row.
    pub label: String,
    /// `true` to show the accent checkmark icon.
    pub selected: bool,
    /// Action executed when this option is clicked.
    pub on_pick: PickHandler,
}

impl ChoiceOption {
    /// Creates a new [`ChoiceOption`].
    pub fn new(
        label: impl Into<String>,
        selected: bool,
        on_pick: impl Fn(&mut SettingsState, &mut Tx) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            selected,
            on_pick: Rc::new(on_pick),
        }
    }
}

/// Configuration for a Strata-modeled dropdown choice menu.
pub struct ChoiceSpec {
    /// Unique identifier for open-popover tracking and element keys.
    pub id: Cow<'static, str>,
    /// Accessible title for the menu trigger and popup.
    pub title: Cow<'static, str>,
    /// Label displayed inside the closed trigger button.
    pub current: String,
    /// Disables opening the menu when `true`.
    pub disabled: bool,
    /// Choices shown inside the dropdown popover.
    pub options: Vec<ChoiceOption>,
}

/// Strata-modeled choice menu trigger button + anchored popover list.
#[must_use]
pub fn choice_menu(
    state: &SettingsState,
    look: &KylverLook,
    spec: ChoiceSpec,
    menu_layer: &mut Vec<El>,
) -> El {
    let ChoiceSpec {
        id,
        title,
        current,
        disabled,
        options,
    } = spec;
    let id_str = id.into_owned();
    let title_str = title.into_owned();
    let kit = &look.kit;
    let c = &kit.c;
    let is_open = !disabled && state.open_choice.as_deref() == Some(id_str.as_str());
    let toggle_key = format!("settings-choice-{id_str}-toggle");

    let (fill, border, ink) = if disabled {
        (c.surface_disabled, c.border_disabled, c.text_muted)
    } else if is_open {
        (look.fill.highlight, c.border_active, c.text_accent)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };

    let mut toggle = row()
        .key(toggle_key.clone())
        .role("button")
        .label(title_str.clone())
        .description(current.clone())
        .checked(is_open)
        .min_w(160.0)
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focus_ring(2.0, -2.0, c.border_focus)
        .focusable(!disabled)
        .disabled(disabled)
        .child(
            el().grow(1.0)
                .center()
                .child(text(current).font(body_font(look)).color(ink).a11y_hidden()),
        )
        .child(look.icon_el(IconName::ChevronDown, 14.0, ink));

    if disabled {
        toggle = toggle.layer_opacity(DISABLED_OPACITY);
    } else {
        let id_toggle = id_str.clone();
        toggle = toggle
            .cursor(Cursor::Pointer)
            .hover(c.hover)
            .press(look.fill.highlight)
            .press_on_return()
            .on_press_tx(move |s: &mut SettingsState, _tx: &mut Tx| {
                s.close_font_pickers();
                s.open_choice = if s.open_choice.as_deref() == Some(id_toggle.as_str()) {
                    None
                } else {
                    Some(id_toggle.clone())
                };
            });
    }

    if is_open {
        let rows: Vec<El> = options
            .into_iter()
            .enumerate()
            .map(|(idx, opt)| {
                let on_pick = opt.on_pick;
                let selected = opt.selected;
                let anchor = toggle_key.clone();
                row()
                    .key(format!("settings-choice-{id_str}-opt-{idx}"))
                    .role("menuitemradio")
                    .label(opt.label.clone())
                    .checked(selected)
                    .w_full()
                    .min_h(28.0)
                    .px(look.space.sm)
                    .py(look.space.xs)
                    .gap(10.0)
                    .items_center()
                    .radius(kit.radius.sm)
                    .hover(c.hover)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .focus_ring(2.0, -2.0, c.border_focus)
                    .press_on_return()
                    .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| {
                        s.open_choice = None;
                        on_pick(s, tx);
                        tx.focus(anchor.clone(), true);
                    })
                    .child(
                        text(opt.label)
                            .font(body_font(look))
                            .color(c.text_base)
                            .grow(1.0)
                            .a11y_hidden(),
                    )
                    .children(selected.then(|| look.icon_el(IconName::Check, 15.0, c.icon_accent)))
            })
            .collect();

        let anchor_dismiss = toggle_key.clone();
        let list = col()
            .w_full()
            .min_w(0.0)
            .padding(look.space.xs)
            .gap(look.space.xxs)
            .children(rows);

        let body = col()
            .key(format!("settings-choice-{id_str}-menu"))
            .role("menu")
            .label(title_str)
            .min_w(176.0)
            .max_h(280.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .modal_tx(true, move |s: &mut SettingsState, tx: &mut Tx| {
                s.open_choice = None;
                tx.focus(anchor_dismiss.clone(), true);
            })
            .child(list);

        let mut surface = popover::raised(kit, body, kit.radius.md);
        if look.transparency.enabled {
            surface = surface
                .fill(look.transparency.overlay_color(look.bg_overlay))
                .border(
                    1.0,
                    look.transparency
                        .frosted_border(kit.alpha(c.std_border, 0.5)),
                );
        } else {
            surface = surface.fill(look.bg_overlay).border(1.0, c.border_base);
        }

        menu_layer.push(popover::anchored(
            kit,
            surface,
            &toggle_key,
            Placement::Bottom,
            look.space.xs,
        ));
    }

    toggle
}

/// Strata-modeled segmented toggle strip (`All` | `Light` | `Dark`).
#[must_use]
pub fn segmented_toggles(
    look: &KylverLook,
    key_prefix: &'static str,
    choices: Vec<SegmentChoice>,
) -> El {
    let owned: Vec<OwnedSegmentChoice> = choices
        .into_iter()
        .map(|(label, active, handler)| (label.to_owned(), active, handler))
        .collect();
    segmented_toggles_owned(look, key_prefix, owned)
}

/// Strata-modeled segmented toggle strip supporting dynamic labels and keys.
#[must_use]
pub fn segmented_toggles_owned(
    look: &KylverLook,
    key_prefix: &str,
    choices: Vec<OwnedSegmentChoice>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut strip = row()
        .padding(2.0)
        .gap(2.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look));

    for (idx, (label, active, on_pick)) in choices.into_iter().enumerate() {
        let (fill, border, ink) = if active {
            (
                kit.alpha(c.bg_accent, 0.18),
                look.border_accent,
                c.text_accent,
            )
        } else {
            (Color::TRANSPARENT, Color::TRANSPARENT, c.text_muted)
        };
        let btn = row()
            .key(format!("{key_prefix}-{idx}"))
            .role("button")
            .label(label.clone())
            .checked(active)
            .px(10.0)
            .py(4.0)
            .center()
            .radius(look.round(6.0))
            .fill(fill)
            .border(1.0, border)
            .hover(if active {
                kit.alpha(c.bg_accent, 0.24)
            } else {
                c.hover
            })
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, -2.0, c.border_focus)
            .press_on_return()
            .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| on_pick(s, tx))
            .child(
                text(label)
                    .font(small_medium_font(look))
                    .color(ink)
                    .a11y_hidden(),
            );
        strip = strip.child(btn);
    }

    strip
}

/// Compact Strata-styled search field with clear button.
#[must_use]
pub fn search_field(
    state: &SettingsState,
    look: &KylverLook,
    key: &'static str,
    placeholder: &'static str,
    get: fn(&SettingsState) -> &TextEdit,
    get_mut: fn(&mut SettingsState) -> &mut TextEdit,
    width: Option<f32>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let edit = get(state);
    let has_text = !edit.text.is_empty();

    let field = text_input(edit, compact_font(look))
        .single_line()
        .key(key)
        .label(placeholder.to_owned())
        .placeholder(placeholder.to_owned(), c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| get_mut(s));

    let mut box_el = row()
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if edit.focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(look.icon_el(IconName::Search, 14.0, c.icon_muted))
        .child(field);

    if has_text {
        box_el = box_el.child(
            row()
                .key(format!("{key}-clear"))
                .role("button")
                .label("Clear search")
                .size(20.0, 20.0)
                .center()
                .radius(look.round(4.0))
                .hover(c.hover)
                .cursor(Cursor::Pointer)
                .on_press_tx(move |s: &mut SettingsState, _tx: &mut Tx| get_mut(s).clear())
                .child(look.icon_el(IconName::Close, 12.0, c.icon_muted)),
        );
    }

    if let Some(w) = width {
        box_el.w(w)
    } else {
        box_el.w_full()
    }
}

/// Compact Strata action button (optionally accented).
#[must_use]
pub fn action_button(
    look: &KylverLook,
    key: String,
    label: impl Into<String>,
    icon: Option<IconName>,
    accent: bool,
    disabled: bool,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let label_str = label.into();
    let (fill, border, ink, hover) = if disabled {
        (
            c.surface_disabled,
            c.border_disabled,
            c.text_muted,
            c.surface_disabled,
        )
    } else if accent {
        (
            kit.alpha(c.bg_accent, 0.18),
            kit.alpha(c.bg_accent, 0.55),
            c.text_accent,
            kit.alpha(c.bg_accent, 0.26),
        )
    } else {
        (look.fill.muted, control_border(look), c.text_base, c.hover)
    };

    let mut btn = row()
        .key(key)
        .role("button")
        .label(label_str.clone())
        .min_h(30.0)
        .px(11.0)
        .py(5.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(!disabled)
        .disabled(disabled)
        .focus_ring(2.0, -2.0, c.border_focus);

    if let Some(icon_name) = icon {
        btn = btn.child(look.icon_el(icon_name, 14.0, ink));
    }
    btn = btn.child(
        text(label_str)
            .font(small_medium_font(look))
            .color(ink)
            .a11y_hidden(),
    );

    if disabled {
        btn.layer_opacity(DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(hover)
            .press(c.pressed)
            .press_on_return()
            .on_press_tx(on_press)
    }
}

/// Compact square Strata icon-only button for inline list actions (reorder, remove, settings,
/// edit).
#[must_use]
pub fn icon_button(
    look: &KylverLook,
    key: String,
    label: impl Into<String>,
    icon_name: IconName,
    disabled: bool,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let ink = if disabled { c.text_weak } else { c.text_muted };
    let btn = el()
        .key(key)
        .role("button")
        .label(label.into())
        .size(26.0, 26.0)
        .center()
        .radius(look.round(6.0))
        .fill(Color::TRANSPARENT)
        .border(
            1.0,
            if disabled {
                Color::TRANSPARENT
            } else {
                panel_border(look)
            },
        )
        .focusable(!disabled)
        .disabled(disabled)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(look.icon_el(icon_name, 13.0, ink));

    if disabled {
        btn.layer_opacity(DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(c.hover)
            .press(c.pressed)
            .press_on_return()
            .on_press_tx(on_press)
    }
}

/// Visual tone for [`badge_pill`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    /// Highlighted accent tint.
    Accent,
    /// Neutral muted pill.
    Muted,
    /// Positive / synced success pill.
    Success,
    /// Attention / conflict warning pill.
    Warning,
    /// Error / danger pill.
    Danger,
}

/// Compact status pill badge (`Active`, `Synced`, `Conflict`, `Disabled`, `Error`, `Match`, `Custom`).
#[must_use]
pub fn badge_pill(look: &KylverLook, label: impl Into<String>, tone: BadgeTone) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, ink) = match tone {
        BadgeTone::Accent => (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
        ),
        BadgeTone::Muted => (look.fill.muted, panel_border(look), c.text_muted),
        BadgeTone::Success => (c.success.bg, c.success.border, c.success.fg),
        BadgeTone::Warning => (c.warning.bg, c.warning.border, c.warning.fg),
        BadgeTone::Danger => (c.danger.bg, c.danger.border, c.danger.fg),
    };
    row()
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(text(label.into()).font(small_medium_font(look)).color(ink))
}

/// Styled keycap button for declarative keybind capture on Page 5 (`Keybinds`).
///
/// Displays the current chord (e.g. `Mod + Space`), or `"Press keys…"` with an accent focus ring
/// while `recording == true`. Optionally displays an inline conflict badge when `conflict_label`
/// is `Some`.
#[must_use]
pub fn keybind_capture_button(
    look: &KylverLook,
    key: String,
    action_label: &str,
    chord: &str,
    recording: bool,
    conflict_label: Option<&str>,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let display = if recording {
        "Press keys\u{2026}".to_owned()
    } else if chord.trim().is_empty() {
        "Unbound".to_owned()
    } else {
        chord.replace('+', " + ")
    };

    let (fill, border, ink) = if recording {
        (
            kit.alpha(c.bg_accent, 0.22),
            look.border_accent,
            c.text_accent,
        )
    } else if conflict_label.is_some() {
        (c.danger.bg, c.danger.border, c.danger.fg)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };

    let mut keycap = row()
        .key(key)
        .role("button")
        .label(format!("Rebind {action_label}"))
        .description(display.clone())
        .min_w(124.0)
        .min_h(30.0)
        .px(12.0)
        .py(5.0)
        .center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(if recording { 1.5 } else { 1.0 }, border)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(if recording {
            kit.alpha(c.bg_accent, 0.28)
        } else {
            c.hover
        })
        .press(c.pressed)
        .on_press_tx(on_press)
        .child(text(display).font(mono_font(look)).color(ink).a11y_hidden());

    if recording {
        keycap = keycap
            .outline(2.0, -2.0, look.border_accent)
            .on_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| s.handle_key(ev, tx));
    } else {
        keycap = keycap.press_on_return();
    }

    if let Some(conflict) = conflict_label {
        row()
            .gap(8.0)
            .items_center()
            .child(badge_pill(look, conflict, BadgeTone::Danger))
            .child(keycap)
    } else {
        keycap
    }
}

/// Compact Strata danger-toned action button (used for destructive confirmation actions such as
/// `"Confirm Reset"`).
#[must_use]
pub fn danger_action_button(
    look: &KylverLook,
    key: String,
    label: impl Into<String>,
    icon: Option<IconName>,
    disabled: bool,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let label_str = label.into();
    let (fill, border, ink, hover) = if disabled {
        (
            c.surface_disabled,
            c.border_disabled,
            c.text_muted,
            c.surface_disabled,
        )
    } else {
        (
            c.danger.bg,
            c.danger.border,
            c.danger.fg,
            kit.alpha(c.danger.border, 0.35),
        )
    };

    let mut btn = row()
        .key(key)
        .role("button")
        .label(label_str.clone())
        .min_h(30.0)
        .px(11.0)
        .py(5.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(!disabled)
        .disabled(disabled)
        .focus_ring(2.0, -2.0, c.border_focus);

    if let Some(icon_name) = icon {
        btn = btn.child(look.icon_el(icon_name, 14.0, ink));
    }
    btn = btn.child(
        text(label_str)
            .font(small_medium_font(look))
            .color(ink)
            .a11y_hidden(),
    );

    if disabled {
        btn.layer_opacity(DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(hover)
            .press(c.pressed)
            .press_on_return()
            .on_press_tx(on_press)
    }
}

/// Middle-truncates a long path or string to at most `max_chars` characters using an ellipsis.
#[must_use]
pub fn middle_truncate(raw: &str, max_chars: usize) -> String {
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() <= max_chars || max_chars < 5 {
        return raw.to_owned();
    }
    let keep = max_chars - 1;
    let head = keep / 2;
    let tail = keep - head;
    let mut out = String::with_capacity(raw.len());
    for &ch in &chars[..head] {
        out.push(ch);
    }
    out.push('\u{2026}');
    for &ch in &chars[chars.len() - tail..] {
        out.push(ch);
    }
    out
}

/// Dynamic single-line text input backed by `SettingsState::text_edits` that commits only on
/// `Enter` or when the companion `"Apply"` button is pressed (avoiding per-keystroke disk/IPC
/// writes).
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "stateless text input builder mirrors keyed_text_field"
)]
pub fn keyed_apply_text_field(
    state: &SettingsState,
    look: &KylverLook,
    field_key: String,
    label: String,
    placeholder: String,
    current_value: &str,
    width: f32,
    on_commit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fallback = TextEdit::new(current_value);
    let edit = state.text_edits.get(&field_key).unwrap_or(&fallback);
    let focused = edit.focused;

    let key_edit = field_key.clone();
    let key_submit = field_key.clone();
    let key_apply = field_key.clone();
    let initial_for_edit = current_value.to_owned();
    let initial_for_apply = current_value.to_owned();
    let on_commit = Rc::new(on_commit);
    let on_commit_enter = Rc::clone(&on_commit);
    let on_commit_apply = Rc::clone(&on_commit);

    let input = text_input(edit, compact_font(look))
        .single_line()
        .key(format!("settings-text-{field_key}"))
        .label(label)
        .placeholder(placeholder, c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| {
            s.text_edits
                .entry(key_edit.clone())
                .or_insert_with(|| TextEdit::new(&initial_for_edit))
        })
        .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Enter {
                let val = s
                    .text_edits
                    .get(&key_submit)
                    .map(|ed| ed.text.clone())
                    .unwrap_or_default();
                on_commit_enter(s, val, tx);
                return true;
            }
            false
        });

    let box_el = row()
        .w(width)
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(input);

    let apply_btn = action_button(
        look,
        format!("settings-text-{field_key}-apply"),
        "Apply",
        None,
        false,
        false,
        move |s, tx| {
            let val = s
                .text_edits
                .get(&key_apply)
                .map_or_else(|| initial_for_apply.clone(), |ed| ed.text.clone());
            on_commit_apply(s, val, tx);
        },
    );

    row().gap(8.0).items_center().child(box_el).child(apply_btn)
}

/// Dynamic single-line text input backed by `SettingsState::text_edits` for schema-driven string
/// fields and system settings.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "stateless text input builder mirrors search_field / slider_field_el"
)]
pub fn keyed_text_field(
    state: &SettingsState,
    look: &KylverLook,
    field_key: String,
    label: String,
    placeholder: String,
    current_value: &str,
    width: f32,
    on_commit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fallback = TextEdit::new(current_value);
    let edit = match state.text_edits.get(&field_key) {
        Some(cached) if cached.focused => cached,
        _ => &fallback,
    };
    let focused = edit.focused;

    let key_edit = field_key.clone();
    let key_change = field_key.clone();
    let key_submit = field_key.clone();
    let initial_for_edit = current_value.to_owned();
    let initial_for_change = current_value.to_owned();
    let on_commit = Rc::new(on_commit);
    let on_commit_enter = Rc::clone(&on_commit);

    let input = text_input(edit, compact_font(look))
        .single_line()
        .key(format!("settings-text-{field_key}"))
        .label(label)
        .placeholder(placeholder, c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| {
            let entry = s
                .text_edits
                .entry(key_edit.clone())
                .or_insert_with(|| TextEdit::new(&initial_for_edit));
            if !entry.focused && entry.text != initial_for_edit {
                entry.replace_text(initial_for_edit.clone());
            }
            entry
        })
        .on_input_change(move |s: &mut SettingsState, tx: &mut Tx| {
            let text_val = s
                .text_edits
                .entry(key_change.clone())
                .or_insert_with(|| TextEdit::new(&initial_for_change))
                .text
                .clone();
            on_commit(s, text_val, tx);
        })
        .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Enter {
                if let Some(ed) = s.text_edits.get(&key_submit) {
                    let val = ed.text.clone();
                    on_commit_enter(s, val, tx);
                }
                return true;
            }
            false
        });

    row()
        .w(width)
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(input)
}

/// Transient draft text input backed by `SettingsState::draft_edits` that also invokes
/// `on_submit` when the user presses `Enter`.
#[must_use]
pub fn keyed_draft_text_field_submit(
    state: &SettingsState,
    look: &KylverLook,
    draft_key: String,
    label: String,
    placeholder: String,
    width: f32,
    on_submit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fallback = TextEdit::new("");
    let edit = state.draft_edits.get(&draft_key).unwrap_or(&fallback);
    let focused = edit.focused;

    let key_edit = draft_key.clone();
    let key_submit = draft_key.clone();
    let input = text_input(edit, compact_font(look))
        .single_line()
        .key(format!("settings-text-{draft_key}"))
        .label(label)
        .placeholder(placeholder, c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| {
            s.draft_edits
                .entry(key_edit.clone())
                .or_insert_with(|| TextEdit::new(""))
        })
        .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Enter {
                let text_val = s
                    .draft_edits
                    .get(&key_submit)
                    .map(|ed| ed.text.clone())
                    .unwrap_or_default();
                on_submit(s, text_val, tx);
                return true;
            }
            false
        });

    row()
        .w(width)
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(input)
}

/// Transient draft text input backed by `SettingsState::draft_edits` (retains typed text across
/// blur until explicitly committed by an adjacent "Add" button or cleared on reload/reset).
#[must_use]
pub fn keyed_draft_text_field(
    state: &SettingsState,
    look: &KylverLook,
    draft_key: String,
    label: String,
    placeholder: String,
    width: f32,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fallback = TextEdit::new("");
    let edit = state.draft_edits.get(&draft_key).unwrap_or(&fallback);
    let focused = edit.focused;

    let key_edit = draft_key.clone();
    let input = text_input(edit, compact_font(look))
        .single_line()
        .key(format!("settings-text-{draft_key}"))
        .label(label)
        .placeholder(placeholder, c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| {
            s.draft_edits
                .entry(key_edit.clone())
                .or_insert_with(|| TextEdit::new(""))
        });

    row()
        .w(width)
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(input)
}

/// Dynamic numeric `- value +` stepper control (used for margins, timeouts, insets, and schema
/// fields without requiring static function pointers).
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "reusable numeric stepper mirroring number_field_el with disabled support"
)]
pub fn keyed_number_stepper(
    look: &KylverLook,
    key: String,
    label: String,
    value: f64,
    range: Range,
    unit: &str,
    disabled: bool,
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let clamped = range.clamp(value);
    let can_dec = !disabled && clamped > range.min() + EPSILON;
    let can_inc = !disabled && clamped < range.max() - EPSILON;
    let on_change = Rc::new(on_change);
    let on_dec = Rc::clone(&on_change);
    let on_inc = Rc::clone(&on_change);

    let dec_val = range.stepped(clamped, -1);
    let inc_val = range.stepped(clamped, 1);

    let display = if unit.is_empty() {
        range.format(clamped)
    } else {
        format!("{}{}", range.format(clamped), unit)
    };

    let dec_btn = icon_button(
        look,
        format!("{key}-dec"),
        format!("Decrease {label}"),
        IconName::Minus,
        !can_dec,
        move |s, tx| on_dec(s, dec_val, tx),
    );
    let inc_btn = icon_button(
        look,
        format!("{key}-inc"),
        format!("Increase {label}"),
        IconName::Plus,
        !can_inc,
        move |s, tx| on_inc(s, inc_val, tx),
    );

    let (readout_fill, readout_border, readout_ink) = if disabled {
        (c.surface_disabled, c.border_disabled, c.text_muted)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };

    let control = row()
        .key(format!("{key}-stepper"))
        .disabled(disabled)
        .gap(6.0)
        .items_center()
        .child(dec_btn)
        .child(
            row()
                .min_w(64.0)
                .h(30.0)
                .px(8.0)
                .center()
                .radius(look.round(8.0))
                .fill(readout_fill)
                .border(1.0, readout_border)
                .child(text(display).font(compact_font(look)).color(readout_ink)),
        )
        .child(inc_btn);

    if disabled {
        control.layer_opacity(DISABLED_OPACITY)
    } else {
        control
    }
}

/// Dynamic slider + value readout backed by `SettingsState::slider_fields` for bounded schema
/// `Int`/`Float` controls.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors slider_field_el with owned key for dynamic schemas"
)]
pub fn keyed_slider_control(
    state: &SettingsState,
    look: &KylverLook,
    key: String,
    label: String,
    value: f64,
    range: Range,
    unit: &str,
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let clamped = range.clamp(value);
    let current = match state.slider_fields.get(&key) {
        Some(sf) if sf.slider.dragging() => sf.slider.value(),
        _ => clamped,
    };
    let frac = range.fraction(current) as f32;
    let knob = 16.0_f32;
    let track_h = 4.0_f32;

    let key_layout = key.clone();
    let key_drag = key.clone();
    let key_step = key.clone();
    let key_limit = key.clone();
    let unit_for_layout = unit.to_owned();
    let unit_for_drag = unit.to_owned();
    let unit_for_step = unit.to_owned();
    let unit_for_limit = unit.to_owned();
    let on_change = Rc::new(on_change);
    let on_drag_cb = Rc::clone(&on_change);
    let on_step_cb = Rc::clone(&on_change);
    let on_limit_cb = Rc::clone(&on_change);

    let track_w = SLIDER_WIDTH;
    let fill_w = (frac * (track_w - knob) + knob / 2.0).clamp(0.0, track_w);
    let knob_x = frac * (track_w - knob);

    let slider =
        el().key(format!("{key}-slider"))
            .role("slider")
            .label(label)
            .size(track_w, 24.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 2.0, c.border_focus)
            .on_layout(move |s: &mut SettingsState, rect| {
                let entry = s
                    .slider_fields
                    .entry(key_layout.clone())
                    .or_insert_with(|| {
                        SliderFieldState::new(clamped, range, unit_for_layout.clone())
                    });
                entry.slider.set_width(rect[2]);
            })
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                let entry = s.slider_fields.entry(key_drag.clone()).or_insert_with(|| {
                    SliderFieldState::new(clamped, range, unit_for_drag.clone())
                });
                if !entry.slider.dragging() {
                    entry.sync(clamped);
                }
                if entry.slider.width <= 1.0 {
                    entry.slider.set_width(track_w);
                }
                let moved = match d.phase {
                    Phase::Down => entry.slider.press(d.x, knob, &[]),
                    Phase::Move => entry.slider.drag(d.x, knob, &[]),
                    Phase::Up => entry.slider.release(d.cancelled()),
                };
                if moved {
                    let v = entry.slider.value();
                    entry.set_from_slider(v);
                    on_drag_cb(s, v, tx);
                }
            })
            .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
                let entry = s.slider_fields.entry(key_step.clone()).or_insert_with(|| {
                    SliderFieldState::new(clamped, range, unit_for_step.clone())
                });
                if !entry.slider.dragging() {
                    entry.sync(clamped);
                }
                if entry.slider.step(steps) {
                    let v = entry.slider.value();
                    entry.set_from_slider(v);
                    on_step_cb(s, v, tx);
                }
            })
            .on_step_limit(move |s: &mut SettingsState, max: bool, tx: &mut Tx| {
                let entry = s.slider_fields.entry(key_limit.clone()).or_insert_with(|| {
                    SliderFieldState::new(clamped, range, unit_for_limit.clone())
                });
                if !entry.slider.dragging() {
                    entry.sync(clamped);
                }
                if entry.slider.jump_to_end(max) {
                    let v = entry.slider.value();
                    entry.set_from_slider(v);
                    on_limit_cb(s, v, tx);
                }
            })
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
            );

    let readout = if unit.is_empty() {
        range.format(current)
    } else {
        format!("{}{}", range.format(current), unit)
    };

    row().gap(look.space.md).items_center().child(slider).child(
        row()
            .min_w(58.0)
            .h(30.0)
            .px(8.0)
            .center()
            .radius(look.round(8.0))
            .fill(look.fill.muted)
            .border(1.0, control_border(look))
            .child(text(readout).font(compact_font(look)).color(c.text_base)),
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// Hardware UI Primitives (Audio, Displays, Network, Bluetooth, Power)
// ─────────────────────────────────────────────────────────────────────────────

const MIN_WCAG_CONTRAST: f32 = 3.0;
const LEVEL_METER_WIDTH: f32 = 160.0;
const LEVEL_METER_HEIGHT: f32 = 8.0;
const MONITOR_CANVAS_HEIGHT: f32 = 210.0;
const MONITOR_CANVAS_PADDING: f32 = 24.0;
/// Logical pixel snap threshold for [`snap_monitor_position`].
pub const MONITOR_SNAP_THRESHOLD_PX: i32 = 24;

fn clamp_unit(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

fn composite_srgb_over(fg: Color, bg: Color) -> Color {
    let a = clamp_unit(fg.a, 1.0);
    let blend = |f: f32, b: f32| {
        let out_srgb = rune::color::srgb_encode(clamp_unit(f, 0.0)) * a
            + rune::color::srgb_encode(clamp_unit(b, 0.0)) * (1.0 - a);
        rune::color::srgb_decode(out_srgb)
    };
    Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

fn linear_contrast_ratio(a: Color, b: Color) -> f32 {
    let lum = |c: Color| {
        0.2126 * clamp_unit(c.r, 0.0)
            + 0.7152 * clamp_unit(c.g, 0.0)
            + 0.0722 * clamp_unit(c.b, 0.0)
    };
    let l1 = lum(a);
    let l2 = lum(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Picks a foreground ink color for a tinted pill or badge that maintains at least `3.0:1` WCAG
/// contrast against `fill` composited over `backdrop`, preferring `preferred` before falling back
/// to theme and high-contrast inks.
#[must_use]
pub fn readable_accent_ink(
    look: &KylverLook,
    backdrop: Color,
    fill: Color,
    preferred: Color,
) -> Color {
    let c = &look.kit.c;
    let base_surface = look.transparency.opaque(c.bg_base);
    let opaque_backdrop = composite_srgb_over(backdrop, base_surface);
    let surface = composite_srgb_over(fill, opaque_backdrop);
    let contrast_of = |fg: Color| linear_contrast_ratio(composite_srgb_over(fg, surface), surface);

    if contrast_of(preferred) >= MIN_WCAG_CONTRAST {
        return preferred;
    }

    let best_of = |candidates: &[Color]| -> (Color, f32) {
        let mut best = candidates[0];
        let mut best_ratio = contrast_of(best);
        for &candidate in &candidates[1..] {
            let ratio = contrast_of(candidate);
            if ratio > best_ratio {
                best = candidate;
                best_ratio = ratio;
            }
        }
        (best, best_ratio)
    };

    let (theme_ink, theme_ratio) = best_of(&[c.text_strong, c.text_base, c.text_inverse]);
    if theme_ratio >= MIN_WCAG_CONTRAST {
        return theme_ink;
    }

    let (extreme_ink, extreme_ratio) = best_of(&[Color::BLACK, Color::WHITE]);
    if extreme_ratio > theme_ratio {
        extreme_ink
    } else {
        theme_ink
    }
}

/// Live horizontal audio level meter (`160px × 8px`) smoothly transitioning from `icon_accent`
/// (`0–70%`) through `warning` (`70–90%`) to `danger` (`90–100%`).
///
/// Non-finite or out-of-range `normalized` values are clamped safely to `0.0..=1.0`.
#[must_use]
pub fn level_meter_bar(
    look: &KylverLook,
    key: impl Into<String>,
    normalized: f32,
    active: bool,
) -> El {
    let c = &look.kit.c;
    let key_str = key.into();
    let level = if normalized.is_finite() {
        normalized.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let radius = look.round(999.0).min(LEVEL_METER_HEIGHT * 0.5);
    let fill_w = if active && level > 0.0 {
        (level * LEVEL_METER_WIDTH).clamp(0.0, LEVEL_METER_WIDTH)
    } else {
        0.0
    };

    let fill_color = if level <= 0.70 {
        c.icon_accent
    } else if level <= 0.90 {
        let t = ((level - 0.70) / 0.20).clamp(0.0, 1.0);
        mix_srgb(c.icon_accent, c.warning.fg, t)
    } else {
        let t = ((level - 0.90) / 0.10).clamp(0.0, 1.0);
        mix_srgb(c.warning.fg, c.danger.fg, t)
    };

    let mut track = el()
        .key(key_str.clone())
        .role("meter")
        .label("Input level")
        .range_value(
            if active {
                f64::from(level * 100.0)
            } else {
                0.0
            },
            0.0,
            100.0,
        )
        .size(LEVEL_METER_WIDTH, LEVEL_METER_HEIGHT)
        .radius(radius)
        .fill(look.fill.muted)
        .border(1.0, control_border(look));

    if fill_w > 0.0 {
        track = track.child(
            el().key(format!("{key_str}-fill"))
                .absolute(0.0, 0.0)
                .size(fill_w, LEVEL_METER_HEIGHT)
                .radius(radius)
                .fill(fill_color)
                .a11y_hidden(),
        );
    }

    if active {
        track
    } else {
        track.layer_opacity(0.65)
    }
}

/// Logical monitor rectangle in multi-monitor compositor desktop coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalMonitorRect {
    /// Output connector name (e.g. `"eDP-1"`, `"DP-1"`).
    pub name: String,
    /// Logical X coordinate.
    pub x: i32,
    /// Logical Y coordinate.
    pub y: i32,
    /// Logical width in pixels (`>= 1`).
    pub width: i32,
    /// Logical height in pixels (`>= 1`).
    pub height: i32,
}

impl LogicalMonitorRect {
    /// Computes the logical monitor rectangle from an [`OutputSummary`], accounting for
    /// fractional scale (`scale_120`) and quarter-turn rotation (`transform % 2 == 1` swaps
    /// width and height).
    #[must_use]
    pub fn from_output(output: &OutputSummary) -> Self {
        let scale = (f64::from(output.scale_120.max(1)) / 120.0).max(0.25);
        let (phys_w, phys_h) = if output.transform % 2 == 1 {
            (output.height, output.width)
        } else {
            (output.width, output.height)
        };
        let width = ((f64::from(phys_w) / scale).round() as i32).max(1);
        let height = ((f64::from(phys_h) / scale).round() as i32).max(1);
        Self {
            name: output.name.clone(),
            x: output.x,
            y: output.y,
            width,
            height,
        }
    }
}

fn rects_overlap_i64(a: [i64; 4], b: [i64; 4]) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

fn overlaps_any(x: i32, y: i32, w: i32, h: i32, others: &[&LogicalMonitorRect]) -> bool {
    let a = [
        i64::from(x),
        i64::from(y),
        i64::from(w.max(1)),
        i64::from(h.max(1)),
    ];
    others.iter().any(|o| {
        rects_overlap_i64(
            a,
            [
                i64::from(o.x),
                i64::from(o.y),
                i64::from(o.width.max(1)),
                i64::from(o.height.max(1)),
            ],
        )
    })
}

fn dist_sq_i128(ax: i32, ay: i32, bx: i32, by: i32) -> i128 {
    let dx = i128::from(ax) - i128::from(bx);
    let dy = i128::from(ay) - i128::from(by);
    dx * dx + dy * dy
}

/// Computes a snapped, non-overlapping logical `(x, y)` position for `dragged` relative to
/// `others`.
///
/// - Snaps left/right/top/bottom edges (alignment and adjacency) within
///   [`MONITOR_SNAP_THRESHOLD_PX`] (`24` logical px).
/// - Guarantees the returned rectangle does not overlap any rectangle in `others`, pushing to
///   the nearest non-overlapping edge when an overlap would otherwise occur.
#[must_use]
pub fn snap_monitor_position(
    dragged: &LogicalMonitorRect,
    others: &[LogicalMonitorRect],
) -> (i32, i32) {
    let w = dragged.width.max(1);
    let h = dragged.height.max(1);
    let peers: Vec<&LogicalMonitorRect> =
        others.iter().filter(|o| o.name != dragged.name).collect();
    if peers.is_empty() {
        return (dragged.x, dragged.y);
    }

    let threshold = i64::from(MONITOR_SNAP_THRESHOLD_PX);
    let mut best_x = dragged.x;
    let mut best_x_dist = threshold + 1;
    let mut best_y = dragged.y;
    let mut best_y_dist = threshold + 1;

    for o in &peers {
        let ow = o.width.max(1);
        let oh = o.height.max(1);
        let x_candidates = [
            o.x,
            o.x.saturating_add(ow).saturating_sub(w),
            o.x.saturating_add(ow),
            o.x.saturating_sub(w),
        ];
        for cand in x_candidates {
            let d = (i64::from(dragged.x) - i64::from(cand)).abs();
            if d < best_x_dist || (d == best_x_dist && cand < best_x) {
                best_x_dist = d;
                best_x = cand;
            }
        }

        let y_candidates = [
            o.y,
            o.y.saturating_add(oh).saturating_sub(h),
            o.y.saturating_add(oh),
            o.y.saturating_sub(h),
        ];
        for cand in y_candidates {
            let d = (i64::from(dragged.y) - i64::from(cand)).abs();
            if d < best_y_dist || (d == best_y_dist && cand < best_y) {
                best_y_dist = d;
                best_y = cand;
            }
        }
    }

    let snapped_x = if best_x_dist <= threshold {
        best_x
    } else {
        dragged.x
    };
    let snapped_y = if best_y_dist <= threshold {
        best_y
    } else {
        dragged.y
    };

    if !overlaps_any(snapped_x, snapped_y, w, h, &peers) {
        return (snapped_x, snapped_y);
    }

    // Check single-axis snaps before falling back to full non-overlap edge resolution.
    let single_axis_ok: Vec<(i32, i32)> = [(snapped_x, dragged.y), (dragged.x, snapped_y)]
        .into_iter()
        .filter(|&(x, y)| !overlaps_any(x, y, w, h, &peers))
        .collect();
    if let Some(&best) = single_axis_ok.iter().min_by(|&&(ax, ay), &&(bx, by)| {
        dist_sq_i128(ax, ay, dragged.x, dragged.y)
            .cmp(&dist_sq_i128(bx, by, dragged.x, dragged.y))
            .then_with(|| (ax, ay).cmp(&(bx, by)))
    }) {
        return best;
    }

    let mut candidates: Vec<(i32, i32)> = Vec::with_capacity(peers.len() * 16 + 4);
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    for o in &peers {
        let ow = o.width.max(1);
        let oh = o.height.max(1);
        let right = o.x.saturating_add(ow);
        let bottom = o.y.saturating_add(oh);
        min_x = min_x.min(o.x);
        min_y = min_y.min(o.y);
        max_x = max_x.max(right);
        max_y = max_y.max(bottom);

        let left_x = o.x.saturating_sub(w);
        let above_y = o.y.saturating_sub(h);
        let align_bottom_y = bottom.saturating_sub(h);
        let align_right_x = right.saturating_sub(w);

        candidates.extend([
            (left_x, snapped_y),
            (left_x, dragged.y),
            (left_x, o.y),
            (left_x, align_bottom_y),
            (right, snapped_y),
            (right, dragged.y),
            (right, o.y),
            (right, align_bottom_y),
            (snapped_x, above_y),
            (dragged.x, above_y),
            (o.x, above_y),
            (align_right_x, above_y),
            (snapped_x, bottom),
            (dragged.x, bottom),
            (o.x, bottom),
            (align_right_x, bottom),
        ]);
    }

    // Guaranteed non-overlapping fallback positions outside the combined bounding box.
    candidates.extend([
        (min_x.saturating_sub(w), snapped_y),
        (max_x, snapped_y),
        (snapped_x, min_y.saturating_sub(h)),
        (snapped_x, max_y),
    ]);

    candidates
        .into_iter()
        .filter(|&(x, y)| !overlaps_any(x, y, w, h, &peers))
        .min_by(|&(ax, ay), &(bx, by)| {
            dist_sq_i128(ax, ay, dragged.x, dragged.y)
                .cmp(&dist_sq_i128(bx, by, dragged.x, dragged.y))
                .then_with(|| (ax, ay).cmp(&(bx, by)))
        })
        .unwrap_or((max_x, dragged.y))
}

/// Transient layout and drag state owned by [`SettingsState`] for [`monitor_arrangement_canvas`].
#[derive(Clone, Debug, Default)]
pub struct MonitorCanvasState {
    /// Measured canvas width in logical pixels from `on_layout`.
    pub canvas_width: f32,
    /// Connector name of the monitor tile currently being dragged, if any.
    pub dragging_name: Option<String>,
    /// Starting logical `(x, y)` of the dragged monitor when the pointer pressed down.
    pub drag_origin_logical: (i32, i32),
    /// Starting pointer `(x, y)` in canvas-local pixels when the pointer pressed down.
    pub drag_origin_px: (f32, f32),
    /// Canvas transform scale locked for the duration of an active drag.
    pub drag_scale: f32,
    /// Canvas transform origin locked for the duration of an active drag.
    pub drag_canvas_origin: (f32, f32),
    /// Live snapped logical `(x, y)` preview while dragging.
    pub drag_preview_logical: Option<(i32, i32)>,
}

/// Interactive multi-monitor arrangement canvas (`w_full`, `h: 210px`) scaling logical monitor
/// rectangles into draggable tiles with click-to-select and [`snap_monitor_position`] snapping.
#[must_use]
pub fn monitor_arrangement_canvas(
    state: &SettingsState,
    look: &KylverLook,
    outputs: &[OutputSummary],
    selected_name: Option<&str>,
    on_select: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
    on_drag_end: impl Fn(&mut SettingsState, String, i32, i32, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;

    if outputs.is_empty() {
        return row()
            .key("displays-arrangement-canvas-empty")
            .w_full()
            .h(MONITOR_CANVAS_HEIGHT)
            .center()
            .radius(look.round(10.0))
            .fill(c.bg_base)
            .border(1.0, panel_border(look))
            .child(
                text("No displays detected")
                    .font(body_font(look))
                    .color(c.text_muted),
            );
    }

    let canvas_state = &state.display_canvas_state;
    let canvas_w = if canvas_state.canvas_width.is_finite() && canvas_state.canvas_width > 120.0 {
        canvas_state.canvas_width
    } else {
        560.0
    };

    let base_rects: Vec<LogicalMonitorRect> = outputs
        .iter()
        .map(LogicalMonitorRect::from_output)
        .collect();
    let display_rects: Vec<LogicalMonitorRect> = base_rects
        .iter()
        .map(|r| {
            if canvas_state.dragging_name.as_deref() == Some(r.name.as_str())
                && let Some((px, py)) = canvas_state.drag_preview_logical
            {
                LogicalMonitorRect {
                    x: px,
                    y: py,
                    ..r.clone()
                }
            } else {
                r.clone()
            }
        })
        .collect();

    let (scale, origin_x, origin_y) =
        if canvas_state.dragging_name.is_some() && canvas_state.drag_scale > 0.001 {
            (
                canvas_state.drag_scale,
                canvas_state.drag_canvas_origin.0,
                canvas_state.drag_canvas_origin.1,
            )
        } else {
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for r in &base_rects {
                min_x = min_x.min(r.x);
                min_y = min_y.min(r.y);
                max_x = max_x.max(r.x.saturating_add(r.width));
                max_y = max_y.max(r.y.saturating_add(r.height));
            }
            let span_w = (f64::from(max_x) - f64::from(min_x)).max(1.0) as f32;
            let span_h = (f64::from(max_y) - f64::from(min_y)).max(1.0) as f32;
            let avail_w = (canvas_w - 2.0 * MONITOR_CANVAS_PADDING).max(40.0);
            let avail_h = (MONITOR_CANVAS_HEIGHT - 2.0 * MONITOR_CANVAS_PADDING).max(40.0);
            let s = (avail_w / span_w).min(avail_h / span_h).clamp(0.01, 0.22);
            let ox = (canvas_w - span_w * s) * 0.5 - (min_x as f32) * s;
            let oy = (MONITOR_CANVAS_HEIGHT - span_h * s) * 0.5 - (min_y as f32) * s;
            (s, ox, oy)
        };

    let any_focused = outputs.iter().any(|o| o.focused);
    let on_select = Rc::new(on_select);
    let on_drag_end = Rc::new(on_drag_end);
    let canvas_radius = look.round(10.0);

    let mut canvas = el()
        .key("displays-arrangement-canvas")
        .role("region")
        .label("Display arrangement canvas")
        .w_full()
        .h(MONITOR_CANVAS_HEIGHT)
        .radius(canvas_radius)
        .clip_rounded(canvas_radius)
        .fill(c.bg_base)
        .border(1.0, panel_border(look))
        .on_layout_tx(|s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            let next_w = rect[2];
            if next_w.is_finite() && (s.display_canvas_state.canvas_width - next_w).abs() > 0.5 {
                s.display_canvas_state.canvas_width = next_w;
            } else {
                tx.live_only();
            }
        });

    for (idx, (output, rect)) in outputs.iter().zip(display_rects.iter()).enumerate() {
        let is_selected = selected_name == Some(output.name.as_str());
        let is_primary = output.focused || (!any_focused && idx == 0);
        let is_dragging = canvas_state.dragging_name.as_deref() == Some(output.name.as_str());

        let tile_w = (rect.width as f32 * scale).max(60.0);
        let tile_h = (rect.height as f32 * scale).max(42.0);
        let tile_x = origin_x + rect.x as f32 * scale;
        let tile_y = origin_y + rect.y as f32 * scale;

        let (fill, border_w, border_color) = if is_selected || is_dragging {
            (kit.alpha(c.bg_accent, 0.22), 2.0, look.border_accent)
        } else {
            (card_surface(look), 1.0, control_border(look))
        };

        let res_label = if output.refresh_mhz > 0 {
            format!(
                "{}×{} · {}",
                output.width,
                output.height,
                crate::pages::displays::format_refresh_label(output.refresh_mhz)
            )
        } else {
            format!("{}×{}", output.width, output.height)
        };
        let name_drag = output.name.clone();
        let name_click = output.name.clone();
        let name_key = output.name.clone();
        let base_rect = base_rects[idx].clone();
        let peers: Vec<LogicalMonitorRect> = base_rects
            .iter()
            .filter(|other| other.name != output.name)
            .cloned()
            .collect();
        let on_select_drag = Rc::clone(&on_select);
        let on_select_click = Rc::clone(&on_select);
        let on_select_key = Rc::clone(&on_select);
        let on_drag_end_cb = Rc::clone(&on_drag_end);

        let mut tile_body = col()
            .center()
            .gap(2.0)
            .px(6.0)
            .py(4.0)
            .child(
                text(output.name.clone())
                    .font(small_medium_font(look))
                    .color(if is_selected {
                        c.text_accent
                    } else {
                        c.text_base
                    })
                    .truncate()
                    .a11y_hidden(),
            )
            .child(
                text(res_label)
                    .font(row_desc_font(look))
                    .color(c.text_muted)
                    .truncate()
                    .a11y_hidden(),
            );

        if is_primary && tile_h >= 62.0 {
            tile_body = tile_body.child(badge_pill(
                look,
                if output.focused { "Focused" } else { "Primary" },
                BadgeTone::Accent,
            ));
        }

        let tile = el()
            .key(format!("display-tile-{}", output.name))
            .role("button")
            .label(format!(
                "Display {} ({}x{} at {}, {})",
                output.name, output.width, output.height, rect.x, rect.y
            ))
            .checked(is_selected)
            .absolute(tile_x, tile_y)
            .size(tile_w, tile_h)
            .center()
            .radius(look.round(8.0))
            .fill(fill)
            .border(border_w, border_color)
            .hover(if is_selected {
                kit.alpha(c.bg_accent, 0.28)
            } else {
                c.hover
            })
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, -2.0, c.border_focus)
            .drag_threshold(4.0)
            .on_press_tx(move |s: &mut SettingsState, tx: &mut Tx| {
                on_select_click(s, name_click.clone(), tx);
            })
            .on_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Enter || ev.key == Key::Text(" ".to_owned()) {
                    on_select_key(s, name_key.clone(), tx);
                    return true;
                }
                false
            })
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                let pointer_x = tile_x + d.x;
                let pointer_y = tile_y + d.y;
                match d.phase {
                    Phase::Down => {
                        on_select_drag(s, name_drag.clone(), tx);
                        let st = &mut s.display_canvas_state;
                        st.dragging_name = Some(name_drag.clone());
                        st.drag_origin_logical = (base_rect.x, base_rect.y);
                        st.drag_origin_px = (pointer_x, pointer_y);
                        st.drag_scale = scale;
                        st.drag_canvas_origin = (origin_x, origin_y);
                        st.drag_preview_logical = Some((base_rect.x, base_rect.y));
                    }
                    Phase::Move => {
                        let st = &mut s.display_canvas_state;
                        if st.dragging_name.as_deref() != Some(name_drag.as_str()) {
                            return;
                        }
                        let active_scale = st.drag_scale.max(0.01);
                        let ldx = ((pointer_x - st.drag_origin_px.0) / active_scale).round() as i32;
                        let ldy = ((pointer_y - st.drag_origin_px.1) / active_scale).round() as i32;
                        let candidate = LogicalMonitorRect {
                            x: st.drag_origin_logical.0.saturating_add(ldx),
                            y: st.drag_origin_logical.1.saturating_add(ldy),
                            ..base_rect.clone()
                        };
                        let snapped = snap_monitor_position(&candidate, &peers);
                        st.drag_preview_logical = Some(snapped);
                    }
                    Phase::Up => {
                        let st = &mut s.display_canvas_state;
                        if st.dragging_name.as_deref() != Some(name_drag.as_str()) {
                            return;
                        }
                        let origin = st.drag_origin_logical;
                        let preview = st.drag_preview_logical.take();
                        st.dragging_name = None;
                        if !d.cancelled()
                            && let Some((fx, fy)) = preview
                            && (fx, fy) != origin
                        {
                            on_drag_end_cb(s, name_drag.clone(), fx, fy, tx);
                        }
                    }
                }
            })
            .child(tile_body);

        canvas = canvas.child(tile);
    }

    canvas
}

/// Compact Wi-Fi signal strength badge with optional security lock icon, guaranteeing `>= 3.0:1`
/// WCAG contrast via [`readable_accent_ink`].
#[must_use]
pub fn signal_badge(look: &KylverLook, strength_pct: u8, secured: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let pct = strength_pct.min(100);
    let (fill, border, preferred_ink) = if pct >= 70 {
        (c.success.bg, c.success.border, c.success.fg)
    } else if pct >= 40 {
        (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
        )
    } else {
        (c.warning.bg, c.warning.border, c.warning.fg)
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred_ink);

    let mut pill = row()
        .px(8.0)
        .py(2.0)
        .gap(5.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(look.icon_el(IconName::Wifi, 12.0, ink));
    if secured {
        pill = pill.child(look.icon_el(IconName::Lock, 11.0, ink));
    }
    pill.child(
        text(format!("{pct}%"))
            .font(small_medium_font(look))
            .color(ink),
    )
}

/// Compact battery level pill with charging/low status icon, guaranteeing `>= 3.0:1` WCAG
/// contrast via [`readable_accent_ink`].
#[must_use]
pub fn battery_pill(look: &KylverLook, pct: u8, charging: bool) -> El {
    let c = &look.kit.c;
    let level = pct.min(100);
    let (icon, fill, border, preferred_ink) = if charging {
        (
            IconName::BatteryCharging,
            c.success.bg,
            c.success.border,
            c.success.fg,
        )
    } else if level <= 15 {
        (
            IconName::BatteryLow,
            c.danger.bg,
            c.danger.border,
            c.danger.fg,
        )
    } else if level <= 30 {
        (
            IconName::BatteryLow,
            c.warning.bg,
            c.warning.border,
            c.warning.fg,
        )
    } else {
        (
            IconName::Battery,
            look.fill.muted,
            panel_border(look),
            c.text_base,
        )
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred_ink);

    row()
        .px(8.0)
        .py(2.0)
        .gap(5.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(look.icon_el(icon, 13.0, ink))
        .child(
            text(format!("{level}%"))
                .font(small_medium_font(look))
                .color(ink),
        )
}

#[cfg(test)]
mod tests {
    use kylver_tokens::bundled_presets;

    use super::*;

    #[test]
    fn negative_number_field_parsing_normalizes_negative_zero_and_rejects_out_of_range() {
        let offset_range = Range::new(-24.0, 24.0, 1.0);
        let mut field = NumberFieldState::new(0.0, offset_range).suffix("px");

        field.edit.replace_text("-6".to_owned());
        field.edited();
        assert!(!field.invalid);
        assert_eq!(field.commit_text(), Some(-6.0));
        assert_eq!(field.value_text(), "-6px");

        field.edit.replace_text("-0".to_owned());
        field.edited();
        assert!(!field.invalid);
        let committed = field.commit_text().expect("expected move from -6 to 0");
        assert_eq!(committed, 0.0);
        assert!(!committed.is_sign_negative());
        assert_eq!(field.value_text(), "0px");

        field.edit.replace_text("-25".to_owned());
        field.edited();
        assert!(field.invalid);
        assert_eq!(field.commit_text(), None);
        assert!(!field.invalid);
        assert_eq!(field.value(), 0.0);
    }

    #[test]
    fn range_sanitizes_pathological_bounds_without_panicking() {
        let inverted = Range::new(100.0, 10.0, 0.0);
        assert_eq!(inverted.min(), 10.0);
        assert_eq!(inverted.max(), 100.0);
        assert_eq!(inverted.step(), 1.0);
        assert_eq!(inverted.clamp(50.0), 50.0);
        assert_eq!(inverted.clamp(0.0), 10.0);

        let non_finite = Range::new(f64::NAN, f64::INFINITY, -5.0).page(f64::NAN);
        assert!(non_finite.min().is_finite());
        assert!(non_finite.max().is_finite());
        assert!(non_finite.min() <= non_finite.max());
        assert!(non_finite.step() > 0.0);
        assert_eq!(non_finite.clamp(f64::NAN), non_finite.min());
        assert_eq!(non_finite.snap_to_grid(f64::NEG_INFINITY), non_finite.min());
        assert_eq!(non_finite.stepped(0.0, 1), non_finite.min());
    }

    #[test]
    fn snap_monitor_position_snaps_within_24px_and_prevents_overlaps() {
        let primary = LogicalMonitorRect {
            name: "eDP-1".to_owned(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };

        // Within 24px of right edge + top edge -> snaps cleanly to (1920, 0).
        let near_right = LogicalMonitorRect {
            name: "DP-1".to_owned(),
            x: 1938,
            y: 16,
            width: 2560,
            height: 1440,
        };
        assert_eq!(
            snap_monitor_position(&near_right, std::slice::from_ref(&primary)),
            (1920, 0)
        );

        // Outside 24px -> stays at dragged position without snapping.
        let far_right = LogicalMonitorRect {
            name: "DP-1".to_owned(),
            x: 1960,
            y: 50,
            width: 2560,
            height: 1440,
        };
        assert_eq!(
            snap_monitor_position(&far_right, std::slice::from_ref(&primary)),
            (1960, 50)
        );

        // Overlapping heavily -> pushed cleanly to nearest non-overlapping edge.
        let overlapping = LogicalMonitorRect {
            name: "DP-1".to_owned(),
            x: 1700,
            y: 40,
            width: 2560,
            height: 1440,
        };
        let (rx, ry) = snap_monitor_position(&overlapping, std::slice::from_ref(&primary));
        assert!(
            !rects_overlap_i64(
                [
                    i64::from(rx),
                    i64::from(ry),
                    i64::from(overlapping.width),
                    i64::from(overlapping.height),
                ],
                [
                    i64::from(primary.x),
                    i64::from(primary.y),
                    i64::from(primary.width),
                    i64::from(primary.height),
                ],
            ),
            "resolved monitor position ({rx}, {ry}) must not overlap primary"
        );
        assert_eq!(rx, 1920);

        // Multi-monitor packed layout: overlap with two adjacent displays still resolves cleanly.
        let left = LogicalMonitorRect {
            name: "HDMI-A-1".to_owned(),
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let middle_overlap = LogicalMonitorRect {
            name: "DP-2".to_owned(),
            x: -500,
            y: 100,
            width: 1280,
            height: 720,
        };
        let others = [left.clone(), primary.clone()];
        let (mx, my) = snap_monitor_position(&middle_overlap, &others);
        for other in &others {
            assert!(
                !rects_overlap_i64(
                    [
                        i64::from(mx),
                        i64::from(my),
                        i64::from(middle_overlap.width),
                        i64::from(middle_overlap.height),
                    ],
                    [
                        i64::from(other.x),
                        i64::from(other.y),
                        i64::from(other.width),
                        i64::from(other.height),
                    ],
                ),
                "resolved position ({mx}, {my}) must not overlap {}",
                other.name
            );
        }
    }

    #[test]
    fn readable_accent_ink_maintains_wcag_3_to_1_across_bundled_themes() {
        for tokens in bundled_presets() {
            let look = KylverLook::from_tokens_with_focus(&tokens, true);
            let c = &look.kit.c;
            let backdrop = card_surface(&look);
            let opaque_backdrop =
                composite_srgb_over(backdrop, look.transparency.opaque(c.bg_base));
            let samples = [
                (c.success.bg, c.success.fg),
                (c.warning.bg, c.warning.fg),
                (c.danger.bg, c.danger.fg),
                (look.kit.alpha(c.bg_accent, 0.16), c.text_accent),
                (look.fill.muted, c.text_base),
            ];
            for (fill, preferred) in samples {
                let ink = readable_accent_ink(&look, backdrop, fill, preferred);
                let surface = composite_srgb_over(fill, opaque_backdrop);
                let effective_ink = composite_srgb_over(ink, surface);
                let ratio = linear_contrast_ratio(effective_ink, surface);
                assert!(
                    ratio >= MIN_WCAG_CONTRAST,
                    "expected >= 3.0:1 contrast, got {ratio:.2}"
                );
            }
        }
    }

    #[test]
    fn level_meter_bar_sanitizes_non_finite_and_out_of_range_values() {
        let tokens = &bundled_presets()[0];
        let look = KylverLook::from_tokens_with_focus(tokens, true);
        let _ = level_meter_bar(&look, "m-nan", f32::NAN, true);
        let _ = level_meter_bar(&look, "m-inf", f32::INFINITY, true);
        let _ = level_meter_bar(&look, "m-neg", -2.5, true);
        let _ = level_meter_bar(&look, "m-mid", 0.5, true);
        let _ = level_meter_bar(&look, "m-warn", 0.8, true);
        let _ = level_meter_bar(&look, "m-hot", 0.98, true);
        let _ = level_meter_bar(&look, "m-idle", 0.6, false);
        let _ = signal_badge(&look, 120, true);
        let _ = signal_badge(&look, 30, false);
        let _ = battery_pill(&look, 10, false);
        let _ = battery_pill(&look, 85, true);
    }
}
