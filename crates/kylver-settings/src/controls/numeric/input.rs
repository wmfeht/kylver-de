// SPDX-License-Identifier: MIT

use super::super::{DISABLED_OPACITY, compact_font};
use super::{Field, NumberFieldState, SliderFieldState, takes_wheel};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use rune::{Align, Cursor, El, KeyEvent, Tx, WheelEvent, el, row, text, text_input};

const FIELD_HEIGHT: f32 = 32.0;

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
        let m = ev.mods;
        if m.shift || m.alt {
            return false;
        }
        if m.logo || m.cmd {
            return false;
        }
        !m.ctrl || matches!(self, Self::Standalone(_))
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
        let Some(moved) = self.binding.field(s).handle_key(ev) else {
            return false;
        };
        if let Some(v) = moved {
            self.binding.sync_slider(s, self.key, v);
            (self.on_change)(s, v, tx);
        }
        true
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
        let k = &look.kit;
        let c = &k.c;
        let range = st.range();
        let font = compact_font(look);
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
            .key(input_key)
            .label(label.to_owned())
            .w((digits.ceil() + look.space.xs).max(min_width))
            .align(Align::Center)
            .color(ink)
            .caret(ink, k.selection())
            .spellcheck(false)
            .invalid(invalid);

        if disabled {
            field = field.disabled(true);
        } else {
            field = field
                .on_edit(move |s: &mut SettingsState| &mut binding.field(s).edit)
                .on_input_change(move |s: &mut SettingsState, _: &mut Tx| binding.field(s).edited())
                .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                    self.handle_key(s, ev, tx)
                });
        }
        let mut value_box = row()
            .min_w(box_width)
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

        value_box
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
        self.style_frame(look, st, frame)
    }

    fn style_frame(self, look: &KylverLook, st: &NumberFieldState, frame: El) -> El {
        let c = &look.kit.c;
        let frame = frame.radius(look.round(8.0));
        if self.disabled {
            return frame
                .fill(c.surface_disabled)
                .border(1.0, c.border_disabled)
                .layer_opacity(DISABLED_OPACITY);
        }
        let frame = frame.fill(look.fill.muted);
        if st.invalid {
            frame
                .border(1.0, c.danger.fg)
                .outline(2.0, -2.0, c.danger.fg)
        } else if st.edit.focused {
            frame
                .border(1.0, c.border_focus)
                .outline(2.0, -2.0, c.border_focus)
        } else {
            frame.border(1.0, c.border_strong)
        }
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
