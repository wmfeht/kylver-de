// SPDX-License-Identifier: MIT

use super::{EPSILON, Range};
use crate::state::SettingsState;
use rune::Tx;
use rune::{Drag, Key, KeyEvent, Phase, TextEdit, WheelEvent};

mod input;
mod keyed;
mod slider;

pub(super) use keyed::KeyedNumber;
pub(super) use slider::slider_row;

pub(super) struct Field<T> {
    key: &'static str,
    label: &'static str,
    binding: FieldBinding<T>,
    disabled: bool,
}

impl<T> Field<T> {
    pub(super) fn new(
        key: &'static str,
        label: &'static str,
        disabled: bool,
        binding: FieldBinding<T>,
    ) -> Self {
        Self {
            key,
            label,
            disabled,
            binding,
        }
    }
}

pub(super) struct FieldBinding<T> {
    get: fn(&SettingsState) -> &T,
    get_mut: fn(&mut SettingsState) -> &mut T,
    on_change: fn(&mut SettingsState, f64, &mut Tx),
}

// Only the accessors are copied into event handlers, not the state they access.
impl<T> Copy for FieldBinding<T> {}

impl<T> Clone for FieldBinding<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> FieldBinding<T> {
    pub(super) fn new(
        get: fn(&SettingsState) -> &T,
        get_mut: fn(&mut SettingsState) -> &mut T,
        on_change: fn(&mut SettingsState, f64, &mut Tx),
    ) -> Self {
        Self {
            get,
            get_mut,
            on_change,
        }
    }
}

impl FieldBinding<SliderFieldState> {
    fn update(&self, s: &mut SettingsState, tx: &mut Tx, action: SliderAction<'_>) {
        if (self.get_mut)(s).slider.apply(action) {
            let v = (self.get)(s).slider.value();
            (self.get_mut)(s).set_from_slider(v);
            (self.on_change)(s, v, tx);
        }
    }
}

const SLIDER_WIDTH: f32 = 176.0;
const FIELD_SLOT_WIDTH: f32 = 72.0;
const WHEEL_PITCH: f32 = 40.0;
const KNOB: f32 = 16.0;

const fn takes_wheel(w: &WheelEvent) -> bool {
    let m = w.mods;
    w.dy != 0.0 && !(m.ctrl || m.alt || m.cmd || m.logo)
}

fn wheel_notches(pending: &mut f32, dy: f32, ticks: Option<f32>, precise: bool) -> f32 {
    if let Some(t) = ticks {
        if !t.is_finite() || t == 0.0 {
            return 0.0;
        }
        *pending += t;
        let whole = pending.trunc();
        *pending -= whole;
        return whole;
    }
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
    pub(super) invalid: bool,
    seen: bool,
    wheel: f32,
}

impl NumberFieldState {
    fn at_min(&self) -> bool {
        self.value <= self.range.min() + EPSILON
    }

    fn at_max(&self) -> bool {
        self.value >= self.range.max() - EPSILON
    }

    // Outer None means unhandled; a handled key need not change the value.
    fn handle_key(&mut self, ev: &KeyEvent) -> Option<Option<f64>> {
        let page = self.range().page_steps();
        if ev.mods.ctrl {
            return self.limit_key(&ev.key);
        }
        Some(match ev.key {
            Key::Enter => self.commit_text(),
            Key::Up => self.step(1),
            Key::Down => self.step(-1),
            Key::PageUp => self.step(page),
            Key::PageDown => self.step(-page),
            _ => return None,
        })
    }

    fn limit_key(&mut self, key: &Key) -> Option<Option<f64>> {
        match key {
            Key::Home | Key::PageDown => Some(self.jump_to_end(false)),
            Key::End | Key::PageUp => Some(self.jump_to_end(true)),
            _ => None,
        }
    }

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
        if !self.valid_digits(digits) {
            return None;
        }
        if t.starts_with('-') && self.range.min() >= 0.0 {
            return None;
        }
        let v = self.range.round(t.parse::<f64>().ok()?);
        (v >= self.range.min() && v <= self.range.max()).then_some(v)
    }

    fn valid_digits(&self, digits: &str) -> bool {
        let points = digits.chars().filter(|&c| c == '.').count();
        !digits.is_empty()
            && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
            && digits.chars().any(|c| c.is_ascii_digit())
            && points <= usize::from(self.range.decimal_places() > 0)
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
        self.wheel_ticks(dy, None, precise)
    }

    pub fn wheel_ticks(&mut self, dy: f32, ticks: Option<f32>, precise: bool) -> Option<f64> {
        let notches = wheel_notches(&mut self.wheel, dy, ticks, precise);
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

enum SliderAction<'a> {
    Drag(&'a Drag, &'a [f64]),
    Step(i32),
    Limit(bool),
}

impl SliderState {
    fn apply(&mut self, action: SliderAction<'_>) -> bool {
        match action {
            SliderAction::Drag(d, snaps) => self.handle_drag(d, snaps),
            SliderAction::Step(steps) => self.move_to(self.range.stepped(self.value, steps)),
            SliderAction::Limit(max) => {
                let next = if max {
                    self.range.max()
                } else {
                    self.range.min()
                };
                self.move_to(next)
            }
        }
    }

    fn handle_drag(&mut self, d: &Drag, snaps: &[f64]) -> bool {
        if self.width <= 1.0 {
            self.set_width(SLIDER_WIDTH);
        }
        match d.phase {
            Phase::Down => self.press(d, snaps),
            Phase::Move => self.drag(d, snaps),
            Phase::Up => self.release(d.cancelled()),
        }
    }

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

    pub(super) fn grab_start(&self) -> Option<f64> {
        self.grab.map(|(start, _)| start)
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

    fn x_of(&self, value: f64) -> f32 {
        let travel = (self.width - KNOB).max(0.0);
        KNOB / 2.0 + self.range.fraction(value) as f32 * travel
    }

    fn value_at(&self, x: f32) -> f64 {
        let travel = (self.width - KNOB).max(1.0);
        self.range.at(f64::from((x - KNOB / 2.0) / travel))
    }

    fn drag_value(&self, x: f32, snaps: &[f64]) -> f64 {
        let raw = self.value_at(x);
        let snap_within = 12.0;
        let near = snaps
            .iter()
            .map(|&s| (s, (self.x_of(s) - self.x_of(raw)).abs()))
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

    fn press(&mut self, d: &Drag, snaps: &[f64]) -> bool {
        let x = d.x;
        let centre = self.x_of(self.value);
        let on_knob = (x - centre).abs() <= KNOB / 2.0;
        self.grab = Some((self.value, if on_knob { x - centre } else { 0.0 }));
        if on_knob {
            return false;
        }
        let next = self.drag_value(x, snaps);
        self.move_to(next)
    }

    fn drag(&mut self, d: &Drag, snaps: &[f64]) -> bool {
        let Some((_, offset)) = self.grab else {
            return false;
        };
        let next = self.drag_value(d.x - offset, snaps);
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
