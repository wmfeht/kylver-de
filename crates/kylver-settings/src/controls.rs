// SPDX-License-Identifier: MIT

use crate::state::SettingsState;
use kylver_kit::IconName;
use kylver_kit::{KylverLook, ScrollBar, ScrollBarLook};
use kylver_protocol::ipc::OutputSummary;
use rune::{Color, Cursor, El, TextEdit, Tx, el};

mod banners;
mod buttons;
mod canvas;
mod choices;
mod disclosure;
mod fields;
mod fonts;
mod indicators;
mod numeric;
mod reflow;
mod rows;
mod snapping;

pub use banners::{shell_disabled_banner, shell_disabled_notice_row};
use buttons::{Action, ActionTone};
pub use buttons::{
    ActionButton, BadgeTone, KeycapSpec, badge_pill, badge_pill_on_backdrop, conflict_link_pill,
    keybind_capture_keycap,
};
pub use canvas::MonitorCanvasState;
pub(crate) use choices::choice_menu_sized;
pub use choices::{
    ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, SegmentChoice, choice_menu,
    choice_menu_start_parts, segmented_toggles, segmented_toggles_owned,
};
pub use disclosure::{
    DisclosureSpec, disclosure_content_key, disclosure_row, disclosure_trigger_key,
    focus_parent_if_collapsed,
};
pub use fields::global_search_field;
pub use fonts::{
    body_font, compact_font, mono_font, page_title_font, row_desc_font, row_title_font,
    scaled_font, section_heading_font, small_medium_font,
};
pub(crate) use indicators::{
    LevelMeterSpec, MIN_BODY_CONTRAST, composite_srgb_over, level_meter_bar_sized,
    linear_contrast_ratio, linear_luminance, readable_body_ink_for_fills, readable_danger_ink,
    readable_danger_ink_for_fills, readable_status_ink,
};
pub use indicators::{
    MIC_METER_SEGMENTS, battery_pill, level_meter_bar, readable_accent_ink, readable_body_ink,
    signal_badge,
};
pub(crate) use numeric::{
    FrameState, KeyedNumberBox, KeyedStep, apply_keyed_step, keyed_number_box, style_number_frame,
};
pub use numeric::{NumberFieldState, SliderFieldState, SliderState};
pub(crate) use reflow::reflow_outputs_after_resize;
pub use rows::{RowSpec, group_card, option_row, section_heading, switch_row};
pub use snapping::{LogicalMonitorRect, MONITOR_SNAP_THRESHOLD_PX, snap_monitor_position};

pub const DISABLED_OPACITY: f32 = 0.45;
pub const SCROLLBAR_EDGE_INSET: f32 = 2.0;
pub const SCROLLBAR_END_INSET: f32 = 4.0;

#[must_use]
pub fn settings_bar() -> ScrollBar {
    ScrollBar::always()
}

#[must_use]
pub fn settings_bar_look(look: &KylverLook, edge: f32, ends: f32) -> ScrollBarLook {
    ScrollBarLook::from_look(look).with_insets(edge, ends)
}

const EPSILON: f64 = 1e-9;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    min: f64,
    max: f64,
    step: f64,
    page: f64,
    decimals: u8,
}

impl Range {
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

    #[must_use]
    pub fn page(mut self, page: f64) -> Self {
        if page.is_finite() && page > 0.0 {
            self.page = page.max(self.step);
        }
        self
    }

    #[must_use]
    pub const fn min(self) -> f64 {
        self.min
    }

    #[must_use]
    pub const fn max(self) -> f64 {
        self.max
    }

    #[must_use]
    pub const fn step(self) -> f64 {
        self.step
    }

    #[must_use]
    pub fn page_steps(self) -> i32 {
        ((self.page / self.step).round() as i32).max(1)
    }

    #[must_use]
    pub const fn decimal_places(self) -> u8 {
        self.decimals
    }

    #[must_use]
    pub fn clamp(self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.min;
        }
        self.round(value.clamp(self.min, self.max))
    }

    #[must_use]
    pub fn round(self, value: f64) -> f64 {
        let factor = 10_f64.powi(i32::from(self.decimals));
        let rounded = (value * factor).round() / factor;
        if rounded == 0.0 { 0.0 } else { rounded }
    }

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

    #[must_use]
    pub fn fraction(self, value: f64) -> f64 {
        if !value.is_finite() || self.max <= self.min {
            return 0.0;
        }
        ((value - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn at(self, frac: f64) -> f64 {
        if !frac.is_finite() {
            return self.min;
        }
        self.min + frac.clamp(0.0, 1.0) * (self.max - self.min)
    }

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

#[must_use]
pub fn panel_border(look: &KylverLook) -> Color {
    let border = look.border_subtle;
    look.kit.alpha(border, border.a * 0.55)
}

#[must_use]
pub fn control_border(look: &KylverLook) -> Color {
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let surface = composite_srgb_over(card_surface(look), base_bg);
    control_border_on_surface(look, surface)
}

#[must_use]
pub fn control_border_on_surface(look: &KylverLook, surface: Color) -> Color {
    let border = look.border_base;
    let start = look.kit.alpha(border, border.a * 0.90);
    if linear_contrast_ratio(composite_srgb_over(start, surface), surface) >= 3.25 {
        return start;
    }
    let toward = if linear_luminance(surface) < 0.5 {
        Color::WHITE
    } else {
        Color::BLACK
    };
    let opaque_start = composite_srgb_over(start, surface);
    for step in 1..=20 {
        let candidate = mix_srgb(opaque_start, toward, (step as f32) * 0.05);
        if linear_contrast_ratio(candidate, surface) >= 3.25 {
            return candidate;
        }
    }
    look.kit.c.text_muted
}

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
        a11y_label: None,
        icon,
        trailing_icon: None,
        disabled,
        tone,
        backdrop: None,
    }
    .button(look, on_press)
}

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
        a11y_label: None,
        icon,
        trailing_icon: None,
        disabled,
        tone: ActionTone::Danger,
        backdrop: None,
    }
    .button(look, on_press)
}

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
    let ink = if disabled {
        c.text_weak
    } else {
        readable_body_ink(look, c.bg_base, card_surface(look), c.text_base)
    };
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
            .on_press(on_press)
    }
}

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
            conflicted: conflict_label.is_some(),
            conflict_label,
        },
        on_press,
    )
}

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

pub(crate) struct ApplyFieldSpec<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub placeholder: &'a str,
    pub current_value: &'a str,
    pub min_width: f32,
    pub trailing: Option<El>,
}

#[must_use]
pub(crate) fn keyed_apply_text_field_flex(
    state: &SettingsState,
    look: &KylverLook,
    spec: ApplyFieldSpec<'_>,
    on_commit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
) -> El {
    let fallback = TextEdit::new(spec.current_value);
    let edit = state.text_edits.get(spec.key).unwrap_or(&fallback);
    let field = FieldLabel::new(spec.key.to_owned(), spec.label.to_owned());
    fields::TextField::flex(look, field, spec.placeholder.to_owned(), spec.min_width)
        .trailing(spec.trailing)
        .apply(edit, spec.current_value, on_commit)
}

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

#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "reusable numeric stepper mirroring number_field_el with disabled support"
)]
pub fn keyed_number_stepper(
    state: &SettingsState,
    look: &KylverLook,
    key: String,
    label: String,
    value: f64,
    range: Range,
    unit: &str,
    disabled: bool,
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    numeric::KeyedNumber::new(FieldLabel::new(key, label), value, range, unit).stepper(
        numeric::KeyedHost { state, look },
        disabled,
        on_change,
    )
}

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
    keyed_slider_with_mode(
        state,
        look,
        (key, label, value, range, unit),
        (false, false),
        on_change,
    )
}

pub(crate) struct LockedSliderSpec<'a> {
    pub key: String,
    pub label: String,
    pub value: f64,
    pub range: Range,
    pub unit: &'a str,
    pub disabled: bool,
}

#[must_use]
pub(crate) fn keyed_slider_with_lock(
    state: &SettingsState,
    look: &KylverLook,
    spec: LockedSliderSpec<'_>,
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    keyed_slider_with_mode(
        state,
        look,
        (spec.key, spec.label, spec.value, spec.range, spec.unit),
        (false, spec.disabled),
        on_change,
    )
}

#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors keyed_slider_control for commit-on-release persistence"
)]
pub fn keyed_slider_commit_control(
    state: &SettingsState,
    look: &KylverLook,
    key: String,
    label: String,
    value: f64,
    range: Range,
    unit: &str,
    on_commit: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    keyed_slider_with_mode(
        state,
        look,
        (key, label, value, range, unit),
        (true, false),
        on_commit,
    )
}

pub(crate) struct PlainSliderSpec {
    pub key: String,
    pub label: String,
    pub value: f64,
    pub range: Range,
    pub unit: &'static str,
    pub track_width: f32,
    pub readout_width: f32,
    pub gap: f32,
    pub mark_value: Option<f64>,
    pub snap_to_mark: bool,
    pub backdrop: Option<Color>,
}

fn resolved_slider_value(state: &SettingsState, key: &str, backend_value: f64) -> f64 {
    match state.slider_fields.get(key) {
        Some(sf) => sf.peek_effective_value(backend_value, std::time::Instant::now()),
        None => backend_value,
    }
}

#[must_use]
pub(crate) fn keyed_plain_slider(
    state: &SettingsState,
    look: &KylverLook,
    spec: PlainSliderSpec,
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    let field = numeric::KeyedNumber::new(
        FieldLabel::new(spec.key, spec.label),
        spec.value,
        spec.range,
        spec.unit,
    );
    let current = resolved_slider_value(state, &field.key, field.clamped);
    let span = spec.range.max() - spec.range.min();
    let mark_frac = spec
        .mark_value
        .filter(|_| span > 0.0)
        .map(|v| ((spec.range.clamp(v) - spec.range.min()) / span) as f32);
    let snap_mark = spec.snap_to_mark.then_some(spec.mark_value).flatten();
    let style = numeric::SliderStyle {
        track_width: spec.track_width,
        readout_width: spec.readout_width,
        gap: spec.gap,
        plain: true,
        commit_on_release: false,
        disabled: false,
        mark_frac,
        snap_mark,
        backdrop: spec.backdrop,
    };
    field.slider(
        numeric::KeyedHost { state, look },
        numeric::SliderInput { current, style },
        on_change,
    )
}

fn keyed_slider_with_mode(
    state: &SettingsState,
    look: &KylverLook,
    spec: (String, String, f64, Range, &str),
    (commit_on_release, disabled): (bool, bool),
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    let (key, label, value, range, unit) = spec;
    let field = numeric::KeyedNumber::new(FieldLabel::new(key, label), value, range, unit);
    let current = resolved_slider_value(state, &field.key, field.clamped);
    let mut style = numeric::SliderStyle::standard(look, commit_on_release);
    style.disabled = disabled;
    field.slider(
        numeric::KeyedHost { state, look },
        numeric::SliderInput { current, style },
        on_change,
    )
}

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
            all_outputs: &state.display_draft_outputs,
            selected_name,
            identify_target: state.display_canvas_state.identify_target.as_deref(),
        },
        on_select,
        on_drag_end,
    )
}

#[cfg(test)]
mod tests {
    use kylver_tokens::bundled_presets;

    use super::indicators::{
        MIN_BODY_CONTRAST, MIN_WCAG_CONTRAST, composite_srgb_over, linear_contrast_ratio,
    };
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
    fn readable_danger_ink_maintains_wcag_body_contrast_across_bundled_themes() {
        for tokens in bundled_presets() {
            let look = KylverLook::from_tokens_with_focus(&tokens, true);
            let c = &look.kit.c;
            let backdrop = card_surface(&look);
            let surface = composite_srgb_over(backdrop, look.transparency.opaque(c.bg_base));
            let ink = readable_danger_ink(&look, backdrop, c.danger.fg);
            let effective_ink = composite_srgb_over(ink, surface);
            let ratio = linear_contrast_ratio(effective_ink, surface);
            assert!(
                ratio >= MIN_BODY_CONTRAST,
                "expected >= {MIN_BODY_CONTRAST:.1}:1 danger ink contrast, got {ratio:.2}"
            );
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
