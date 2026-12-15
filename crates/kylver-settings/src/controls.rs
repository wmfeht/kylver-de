//! Strata-modeled reusable native Rune controls and layout primitives styled from
//! [`kylver_kit::KylverLook`].

use crate::state::SettingsState;
use kylver_kit::IconName;
use kylver_kit::panel_ui::scale_text_style;
use kylver_kit::{KylverLook, ScrollBar, ScrollBarLook};
use kylver_protocol::ipc::OutputSummary;
use rune::{Color, Family, TextStyle};
use rune::{Cursor, El, TextEdit, Tx, el};

mod buttons;
mod canvas;
mod choices;
mod fields;
mod indicators;
mod numeric;
mod rows;
mod snapping;

use buttons::{Action, ActionTone};
pub use buttons::{BadgeTone, badge_pill};
pub use canvas::MonitorCanvasState;
pub use choices::{
    ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, SegmentChoice, choice_menu,
    segmented_toggles, segmented_toggles_owned,
};
pub use indicators::{battery_pill, level_meter_bar, readable_accent_ink, signal_badge};
pub use numeric::{NumberFieldState, SliderFieldState, SliderState};
pub use rows::{RowSpec, group_card, option_row, section_heading, switch_row};
pub use snapping::{LogicalMonitorRect, MONITOR_SNAP_THRESHOLD_PX, snap_monitor_position};

/// Standard opacity applied to disabled rows and controls.
pub const DISABLED_OPACITY: f32 = 0.45;
/// Edge inset for Settings scrollbars.
pub const SCROLLBAR_EDGE_INSET: f32 = 2.0;
/// End inset for Settings scrollbars.
pub const SCROLLBAR_END_INSET: f32 = 4.0;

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

const EPSILON: f64 = 1e-9;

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

fn weighted_font(look: &KylverLook, style: TextStyle, weight: f32) -> TextStyle {
    scaled_font(look, TextStyle { weight, ..style })
}

/// Monospace keycap / path text style scaled by `look.font_scale()`.
#[must_use]
pub fn mono_font(look: &KylverLook) -> TextStyle {
    let style = TextStyle {
        family: Family::Mono,
        ..look.kit.ty.small_medium
    };
    weighted_font(look, style, 500.0)
}

/// Row and navigation title style (`weight: 600.0`, scaled by `look.font_scale()`).
#[must_use]
pub fn row_title_font(look: &KylverLook) -> TextStyle {
    weighted_font(look, look.kit.ty.ui, 600.0)
}

/// Secondary description style scaled by `look.font_scale()`.
#[must_use]
pub fn row_desc_font(look: &KylverLook) -> TextStyle {
    scaled_font(look, look.kit.ty.small)
}

/// Uppercase section heading style (`weight: 700.0`, `tracking: 1.5`, scaled).
#[must_use]
pub fn section_heading_font(look: &KylverLook) -> TextStyle {
    let style = TextStyle {
        tracking: 1.5,
        ..look.ty.heading
    };
    weighted_font(look, style, 700.0)
}

/// Main page header title style (`weight: 700.0`, scaled).
#[must_use]
pub fn page_title_font(look: &KylverLook) -> TextStyle {
    weighted_font(look, look.ty.title, 700.0)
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
    rows::toggle(
        look,
        rows::Switch {
            key,
            label,
            checked,
            disabled,
        },
        on_toggle,
    )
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
    let tone = if accent {
        ActionTone::Accent
    } else {
        ActionTone::Default
    };
    Action {
        key,
        label: label.into(),
        icon,
        disabled,
        tone,
    }
    .button(look, on_press)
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
    Action {
        key,
        label: label.into(),
        icon,
        disabled,
        tone: ActionTone::Danger,
    }
    .button(look, on_press)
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
    buttons::capture(
        look,
        buttons::Keycap {
            key,
            action_label,
            chord,
            recording,
            conflict_label,
        },
        on_press,
    )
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
    fields::search(
        look,
        get(state),
        fields::Search {
            key,
            placeholder,
            width,
        },
        get_mut,
    )
}

struct FieldLabel {
    key: String,
    label: String,
}

impl FieldLabel {
    fn new(key: String, label: String) -> Self {
        Self { key, label }
    }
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
    let fallback = TextEdit::new(current_value);
    let edit = state.text_edits.get(&field_key).unwrap_or(&fallback);
    let field = FieldLabel::new(field_key, label);
    fields::TextField::new(look, field, placeholder, width).apply(edit, current_value, on_commit)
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
    let fallback = TextEdit::new(current_value);
    let edit = match state.text_edits.get(&field_key) {
        Some(cached) if cached.focused => cached,
        _ => &fallback,
    };
    let field = FieldLabel::new(field_key, label);
    fields::TextField::new(look, field, placeholder, width).live(edit, current_value, on_commit)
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
    fields::TextField::new(look, FieldLabel::new(draft_key, label), placeholder, width)
        .submit(state, on_submit)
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
    fields::TextField::new(look, FieldLabel::new(draft_key, label), placeholder, width).draft(state)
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
    let binding = numeric::FieldBinding::new(get, get_mut, on_change);
    numeric::Field::new(key, label, disabled, binding).spin(look, state, steppers)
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
    let binding = numeric::FieldBinding::new(get, get_mut, on_change);
    let field = numeric::Field::new(key, label, disabled, binding);
    let slider = field.slider(look, pair, snaps);
    let input = field.companion(look, &get(state).field);
    numeric::slider_row(look, slider, input)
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
    numeric::KeyedNumber::new(FieldLabel::new(key, label), value, range, unit)
        .stepper(look, disabled, on_change)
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
    let field = numeric::KeyedNumber::new(FieldLabel::new(key, label), value, range, unit);
    let current = match state.slider_fields.get(&field.key) {
        Some(sf) if sf.slider.dragging() => sf.slider.value(),
        _ => field.clamped,
    };
    field.slider(current, look, on_change)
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
    canvas::render(
        canvas::Arrangement {
            state: &state.display_canvas_state,
            look,
            outputs,
            selected_name,
        },
        on_select,
        on_drag_end,
    )
}

#[cfg(test)]
mod tests {
    use kylver_tokens::bundled_presets;

    use super::indicators::{MIN_WCAG_CONTRAST, composite_srgb_over, linear_contrast_ratio};
    use super::snapping::rects_overlap_i64;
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

        fn external(x: i32, y: i32) -> LogicalMonitorRect {
            LogicalMonitorRect {
                name: "DP-1".to_owned(),
                x,
                y,
                width: 2560,
                height: 1440,
            }
        }
        // Within 24px of right edge + top edge -> snaps cleanly to (1920, 0).
        let near_right = external(1938, 16);
        assert_eq!(
            snap_monitor_position(&near_right, std::slice::from_ref(&primary)),
            (1920, 0)
        );

        // Outside 24px -> stays at dragged position without snapping.
        let far_right = external(1960, 50);
        assert_eq!(
            snap_monitor_position(&far_right, std::slice::from_ref(&primary)),
            (1960, 50)
        );

        // Overlapping heavily -> pushed cleanly to nearest non-overlapping edge.
        let overlapping = external(1700, 40);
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

        check_packed_layout(&primary);
    }

    fn check_packed_layout(primary: &LogicalMonitorRect) {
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
