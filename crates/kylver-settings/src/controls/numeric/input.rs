// SPDX-License-Identifier: MIT

use std::rc::Rc;
use std::time::Instant;

use super::super::{DISABLED_OPACITY, compact_font};
use super::{
    Field, KeyOutcome, NumberFieldState, Range, SliderFieldState, SliderState, takes_wheel,
};
use crate::state::{KeyedNumberCommitFn, PendingBlurCommit, SettingsState};
use kylver_kit::{IconName, KylverLook};
use rune::{Align, Cursor, El, KeyEvent, TextStyle, Tx, WheelEvent, el, row, text, text_input};

const FIELD_HEIGHT: f32 = 32.0;

fn unit_gap(look: &KylverLook, unit: &str) -> f32 {
    if unit.starts_with(':') {
        0.0
    } else {
        look.space.xxs
    }
}

fn value_box_width(range: Range, font: TextStyle, min_width: f32, pad: f32) -> f32 {
    let digits = [range.format(range.min()), range.format(range.max())]
        .iter()
        .map(|t| rune::text::advance(t, font))
        .fold(0.0_f32, f32::max);
    (digits.ceil() + pad).max(min_width)
}

fn key_mods_allowed(ev: &KeyEvent, allow_ctrl: bool) -> bool {
    let m = ev.mods;
    if m.shift || m.alt {
        return false;
    }
    if m.logo || m.cmd {
        return false;
    }
    !m.ctrl || allow_ctrl
}

#[derive(Clone, Copy)]
struct ValueBoxPad {
    box_width: f32,
    pad_x: f32,
}

fn build_value_box(look: &KylverLook, st: &NumberFieldState, field: El, pad: ValueBoxPad) -> El {
    let font = compact_font(look);
    let mut value_box = row()
        .min_w(pad.box_width)
        .px(pad.pad_x)
        .gap(unit_gap(look, st.unit()))
        .center()
        .child(field);
    let unit = st.unit().trim_start();
    if !unit.is_empty() {
        value_box = value_box.child(
            text(unit.to_owned())
                .font(font)
                .color(look.kit.c.text_muted)
                .a11y_hidden(),
        );
    }
    value_box
}

#[derive(Clone, Copy)]
pub(crate) struct FrameState {
    pub disabled: bool,
    pub focused: bool,
    pub invalid: bool,
}

pub(crate) fn style_number_frame(look: &KylverLook, state: FrameState, frame: El) -> El {
    let c = &look.kit.c;
    let frame = frame.radius(look.round(8.0));
    if state.disabled {
        return frame
            .fill(c.surface_disabled)
            .border(1.0, c.border_disabled)
            .layer_opacity(DISABLED_OPACITY);
    }
    let frame = frame.fill(look.fill.muted);
    if state.invalid {
        frame
            .border(1.0, c.danger.fg)
            .outline(2.0, -2.0, c.danger.fg)
    } else if state.focused {
        frame
            .border(1.0, c.border_focus)
            .outline(2.0, -2.0, c.border_focus)
    } else {
        frame.border(1.0, c.border_strong)
    }
}

struct InputSpec {
    input_key: String,
    label: String,
    min_width: f32,
    disabled: bool,
}

fn make_text_input(look: &KylverLook, st: &NumberFieldState, spec: InputSpec) -> El {
    let k = &look.kit;
    let c = &k.c;
    let font = compact_font(look);
    let invalid = st.invalid && !spec.disabled;
    let ink = if invalid && k.invalid_text {
        c.danger.fg
    } else {
        c.text_base
    };
    let field = text_input(&st.edit, font)
        .single_line()
        .key(spec.input_key)
        .label(spec.label)
        .w(value_box_width(
            st.range(),
            font,
            spec.min_width,
            look.space.xs,
        ))
        .align(Align::Center)
        .color(ink)
        .caret(ink, k.selection())
        .spellcheck(false)
        .invalid(invalid);
    if spec.disabled {
        field.disabled(true)
    } else {
        field
    }
}

pub(crate) struct KeyedNumberBox<'a> {
    pub key: String,
    pub label: String,
    pub current: f64,
    pub range: Range,
    pub unit: &'a str,
    pub box_width: f32,
    pub height: f32,
    pub pad_x: f32,
    pub disabled: bool,
    pub framed: bool,
    pub is_slider: bool,
    pub on_change: KeyedNumberCommitFn,
}

#[derive(Clone, Copy)]
struct KeyedEntrySeed<'a> {
    key: &'a str,
    current: f64,
    range: Range,
    unit: &'a str,
}

fn ensure_keyed_entry<'a>(
    s: &'a mut SettingsState,
    seed: KeyedEntrySeed<'_>,
) -> &'a mut SliderFieldState {
    let now = Instant::now();
    let entry = s
        .slider_fields
        .entry(seed.key.to_owned())
        .or_insert_with(|| SliderFieldState::new(seed.current, seed.range, seed.unit));
    if !entry.field.edit.focused && !entry.is_drag_or_hold_active(now) {
        if entry.field.range() != seed.range || entry.field.unit() != seed.unit {
            *entry = SliderFieldState::new(seed.current, seed.range, seed.unit);
        } else if (entry.field.value() - seed.current).abs() > super::EPSILON {
            entry.slider = SliderState::new(seed.current, seed.range);
            entry.field.set_value(seed.current);
        }
    }
    entry
}

struct KeyedKeyCtx<'a> {
    key: &'a str,
    is_slider: bool,
    on_change: &'a KeyedNumberCommitFn,
}

fn handle_keyed_input_key(
    s: &mut SettingsState,
    ctx: KeyedKeyCtx<'_>,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if !key_mods_allowed(ev, true) {
        return false;
    }
    let Some(entry) = s.slider_fields.get_mut(ctx.key) else {
        return false;
    };
    match entry.field.handle_key(ev) {
        KeyOutcome::Unhandled => false,
        KeyOutcome::Cancel => {
            entry.field.cancel_edit();
            s.hardware_ops.slider_sync.pending_blurs.remove(ctx.key);
            tx.blur();
            true
        }
        KeyOutcome::Handled(moved) => {
            if let Some(v) = moved {
                if ctx.is_slider {
                    s.hardware_ops.slider_sync.pending_commits.remove(ctx.key);
                    entry.set_from_field(v);
                }
                (ctx.on_change)(s, v, tx);
            }
            true
        }
    }
}

pub(crate) struct KeyedStep<'a> {
    pub key: &'a str,
    pub delta: i32,
    pub fallback_val: f64,
    pub on_change: &'a KeyedNumberCommitFn,
}

pub(crate) fn apply_keyed_step(s: &mut SettingsState, step: KeyedStep<'_>, tx: &mut Tx) {
    s.hardware_ops.slider_sync.pending_commits.remove(step.key);
    s.hardware_ops.slider_sync.pending_blurs.remove(step.key);
    let next = match s.slider_fields.get_mut(step.key) {
        Some(sf) if sf.field.has_pending_edit() => {
            let Some(v) = sf.field.step(step.delta) else {
                return;
            };
            v
        }
        Some(sf) => {
            sf.field.set_value(step.fallback_val);
            step.fallback_val
        }
        None => step.fallback_val,
    };
    (step.on_change)(s, next, tx);
}

pub(crate) fn keyed_number_box(
    state: &SettingsState,
    look: &KylverLook,
    spec: KeyedNumberBox<'_>,
) -> El {
    let fallback = NumberFieldState::new(spec.current, spec.range).suffix(spec.unit);
    let st = match state.slider_fields.get(&spec.key) {
        Some(sf) if sf.field.edit.focused && !spec.disabled => &sf.field,
        _ => &fallback,
    };
    let frame_state = FrameState {
        disabled: spec.disabled,
        focused: st.edit.focused && !spec.disabled,
        invalid: st.invalid && !spec.disabled,
    };
    let mut field = make_text_input(
        look,
        st,
        InputSpec {
            input_key: format!("{}-field-input", spec.key),
            label: spec.label.clone(),
            min_width: 30.0,
            disabled: spec.disabled,
        },
    );
    if !spec.disabled {
        field = attach_keyed_handlers(field, &spec);
    }
    let inner = build_value_box(
        look,
        st,
        field,
        ValueBoxPad {
            box_width: spec.box_width,
            pad_x: spec.pad_x,
        },
    )
    .key(format!("{}-field", spec.key))
    .role("textbox")
    .h(spec.height);
    if spec.framed {
        style_number_frame(look, frame_state, inner)
    } else {
        inner
    }
}

fn attach_keyed_handlers(field: El, spec: &KeyedNumberBox<'_>) -> El {
    let key_edit = spec.key.clone();
    let key_change = spec.key.clone();
    let key_press = spec.key.clone();
    let unit = spec.unit.to_owned();
    let unit_change = unit.clone();
    let cb_edit = Rc::clone(&spec.on_change);
    let cb_change = Rc::clone(&spec.on_change);
    let cb_key = Rc::clone(&spec.on_change);
    let (current, range, is_slider) = (spec.current, spec.range, spec.is_slider);
    field
        .on_edit(move |s: &mut SettingsState| {
            s.hardware_ops.slider_sync.pending_blurs.insert(
                key_edit.clone(),
                PendingBlurCommit {
                    is_slider,
                    on_change: Rc::clone(&cb_edit),
                },
            );
            let seed = KeyedEntrySeed {
                key: &key_edit,
                current,
                range,
                unit: &unit,
            };
            &mut ensure_keyed_entry(s, seed).field.edit
        })
        .on_input_change(move |s: &mut SettingsState, _: &mut Tx| {
            s.hardware_ops.slider_sync.pending_blurs.insert(
                key_change.clone(),
                PendingBlurCommit {
                    is_slider,
                    on_change: Rc::clone(&cb_change),
                },
            );
            let seed = KeyedEntrySeed {
                key: &key_change,
                current,
                range,
                unit: &unit_change,
            };
            let entry = ensure_keyed_entry(s, seed);
            entry.field.edited();
            entry.field.mark_seen();
        })
        .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            let ctx = KeyedKeyCtx {
                key: &key_press,
                is_slider,
                on_change: &cb_key,
            };
            handle_keyed_input_key(s, ctx, ev, tx)
        })
}

#[derive(Clone, Copy)]
pub(super) enum Binding {
    Standalone(fn(&mut SettingsState) -> &mut NumberFieldState),
    Paired(fn(&mut SettingsState) -> &mut SliderFieldState),
}

impl Binding {
    fn field(self, s: &mut SettingsState) -> &mut NumberFieldState {
        match self {
            Self::Standalone(get) => get(s),
            Self::Paired(get) => &mut get(s).field,
        }
    }

    fn accepts(self, ev: &KeyEvent) -> bool {
        key_mods_allowed(ev, matches!(self, Self::Standalone(_)))
    }

    fn sync_slider(self, s: &mut SettingsState, key: &str, value: f64) {
        if let Self::Paired(get) = self {
            s.hardware_ops.slider_sync.pending_commits.remove(key);
            get(s).set_from_field(value);
        }
    }

    fn frame(self, key: &str) -> El {
        match self {
            Self::Standalone(_) => row(),
            Self::Paired(_) => row().key(format!("{key}-field")),
        }
        .role("textbox")
        .h(FIELD_HEIGHT)
        .items_center()
    }
}

#[derive(Clone, Copy)]
pub(super) struct NumberInput {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    pub(super) binding: Binding,
    pub(super) disabled: bool,
    pub(super) on_change: fn(&mut SettingsState, f64, &mut Tx),
}

impl NumberInput {
    fn step(self, s: &mut SettingsState, steps: i32, tx: &mut Tx) {
        if let Some(v) = self.binding.field(s).step(steps) {
            (self.on_change)(s, v, tx);
        }
    }

    fn handle_key(self, s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.binding.accepts(ev) {
            return false;
        }
        match self.binding.field(s).handle_key(ev) {
            KeyOutcome::Unhandled => false,
            KeyOutcome::Cancel => {
                self.binding.field(s).cancel_edit();
                tx.blur();
                true
            }
            KeyOutcome::Handled(moved) => {
                if let Some(v) = moved {
                    self.binding.sync_slider(s, self.key, v);
                    (self.on_change)(s, v, tx);
                }
                true
            }
        }
    }

    fn value_box(self, look: &KylverLook, st: &NumberFieldState) -> El {
        let Self {
            key,
            label,
            binding,
            disabled,
            ..
        } = self;
        let (input_key, min_width, box_width) = match binding {
            Binding::Standalone(_) => (format!("{key}-input"), 32.0, 42.0),
            Binding::Paired(_) => (format!("{key}-field-input"), 30.0, 40.0),
        };
        let mut field = make_text_input(
            look,
            st,
            InputSpec {
                input_key,
                label: label.to_owned(),
                min_width,
                disabled,
            },
        );
        if !disabled {
            field = field
                .on_edit(move |s: &mut SettingsState| &mut binding.field(s).edit)
                .on_input_change(move |s: &mut SettingsState, _: &mut Tx| {
                    let f = binding.field(s);
                    f.edited();
                    f.mark_seen();
                })
                .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                    self.handle_key(s, ev, tx)
                });
        }
        build_value_box(
            look,
            st,
            field,
            ValueBoxPad {
                box_width,
                pad_x: look.space.sm,
            },
        )
    }

    fn stepper(self, look: &KylverLook, up: bool, at_end: bool) -> El {
        let Self { key, disabled, .. } = self;
        let c = &look.kit.c;
        let (suffix, glyph, sides, step) = if up {
            ("increase", IconName::Plus, [0.0, 0.0, 0.0, 1.0], 1)
        } else {
            ("decrease", IconName::Minus, [0.0, 1.0, 0.0, 0.0], -1)
        };
        let off = disabled || at_end;
        let divider = if disabled {
            c.border_disabled
        } else {
            c.border_strong
        };
        let mut b = el()
            .key(format!("{key}-{suffix}"))
            .role("button")
            .w(32.0)
            .h(FIELD_HEIGHT - 2.0)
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
                .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
                    self.step(s, step, tx);
                });
        }
        b
    }

    pub(super) fn frame(self, look: &KylverLook, st: &NumberFieldState, steppers: bool) -> El {
        let value_box = self.value_box(look, st);
        let frame = self.binding.frame(self.key);
        let frame = if steppers {
            frame
                .child(self.stepper(look, false, st.at_min()))
                .child(value_box)
                .child(self.stepper(look, true, st.at_max()))
        } else {
            frame.child(value_box)
        };
        style_number_frame(
            look,
            FrameState {
                disabled: self.disabled,
                focused: st.edit.focused,
                invalid: st.invalid,
            },
            frame,
        )
    }
}

impl Field<NumberFieldState> {
    pub(in crate::controls) fn spin(
        self,
        look: &KylverLook,
        state: &SettingsState,
        steppers: bool,
    ) -> El {
        let Self {
            key,
            label,
            binding,
            disabled,
        } = self;
        let super::FieldBinding {
            get,
            get_mut,
            on_change,
        } = binding;
        let st = get(state);
        let range = st.range();
        let invalid = st.invalid && !disabled;
        let input = NumberInput {
            key,
            label,
            binding: Binding::Standalone(get_mut),
            disabled,
            on_change,
        };
        let frame = input.frame(look, st, steppers);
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
                input.step(s, steps, tx);
            })
            .focusable(false)
            .on_wheel(move |s: &mut SettingsState, w: WheelEvent, tx: &mut Tx| {
                if !takes_wheel(&w) {
                    return false;
                }
                if let Some(v) = get_mut(s).wheel_ticks(w.dy, w.ticks, w.precise) {
                    on_change(s, v, tx);
                }
                true
            });

        spin
    }
}
