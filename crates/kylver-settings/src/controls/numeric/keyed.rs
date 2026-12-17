// SPDX-License-Identifier: MIT

use super::super::{DISABLED_OPACITY, compact_font, control_border, icon_button, panel_border};
use super::{EPSILON, KNOB, Range, SLIDER_WIDTH, SliderAction, SliderFieldState};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use rune::{Cursor, Drag, El, Tx, el, row, text};
use std::rc::Rc;

fn readout(range: Range, current: f64, unit: &str) -> String {
    if unit.is_empty() {
        range.format(current)
    } else {
        format!("{}{}", range.format(current), unit)
    }
}

pub(in crate::controls) struct KeyedNumber<'a> {
    pub key: String,
    label: String,
    pub clamped: f64,
    range: Range,
    unit: &'a str,
}

impl<'a> KeyedNumber<'a> {
    pub(in crate::controls) fn new(
        field: super::super::FieldLabel,
        value: f64,
        range: Range,
        unit: &'a str,
    ) -> Self {
        let super::super::FieldLabel { key, label } = field;
        Self {
            key,
            label,
            clamped: range.clamp(value),
            range,
            unit,
        }
    }

    pub(in crate::controls) fn stepper(
        self,
        look: &KylverLook,
        disabled: bool,
        on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
    ) -> El {
        let Self {
            key,
            label,
            clamped,
            range,
            unit,
        } = self;
        let kit = &look.kit;
        let c = &kit.c;
        let can_dec = !disabled && clamped > range.min() + EPSILON;
        let can_inc = !disabled && clamped < range.max() - EPSILON;
        let on_change = Rc::new(on_change);
        let on_dec = Rc::clone(&on_change);
        let on_inc = Rc::clone(&on_change);

        let dec_val = range.stepped(clamped, -1);
        let inc_val = range.stepped(clamped, 1);

        let display = readout(range, clamped, unit);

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

    pub(in crate::controls) fn slider(
        self,
        current: f64,
        look: &KylverLook,
        on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
    ) -> El {
        let Self {
            key,
            label,
            clamped,
            range,
            unit,
        } = self;
        let kit = &look.kit;
        let c = &kit.c;
        let frac = range.fraction(current) as f32;
        let track_w = SLIDER_WIDTH;
        let slider = el()
            .key(format!("{key}-slider"))
            .role("slider")
            .label(label)
            .size(track_w, 24.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 2.0, c.border_focus);
        let slider = KeyedSlider {
            key,
            unit: unit.to_owned(),
            range,
            clamped,
        }
        .attach(slider, on_change);
        let slider = slider_track(slider, look, frac);
        let readout = readout(range, current, unit);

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
}

struct KeyedSlider {
    key: String,
    unit: String,
    range: Range,
    clamped: f64,
}

impl KeyedSlider {
    fn entry<'a>(&self, s: &'a mut SettingsState) -> &'a mut SliderFieldState {
        s.slider_fields
            .entry(self.key.clone())
            .or_insert_with(|| SliderFieldState::new(self.clamped, self.range, self.unit.clone()))
    }

    fn update(&self, s: &mut SettingsState, action: SliderAction<'_>) -> Option<f64> {
        let entry = self.entry(s);
        if !entry.slider.dragging() {
            entry.sync(self.clamped);
        }
        if !entry.slider.apply(action) {
            return None;
        }
        let v = entry.slider.value();
        entry.set_from_slider(v);
        Some(v)
    }

    fn attach(
        self,
        slider: El,
        on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
    ) -> El {
        let layout = Rc::new(self);
        let drag = Rc::clone(&layout);
        let step = Rc::clone(&layout);
        let limit = Rc::clone(&layout);
        let on_change = Rc::new(on_change);
        let on_drag_cb = Rc::clone(&on_change);
        let on_step_cb = Rc::clone(&on_change);
        let on_limit_cb = Rc::clone(&on_change);
        slider
            .on_layout(move |s: &mut SettingsState, rect| {
                layout.entry(s).slider.set_width(rect[2]);
            })
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                if let Some(v) = drag.update(s, SliderAction::Drag(d, &[])) {
                    on_drag_cb(s, v, tx);
                }
            })
            .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
                if let Some(v) = step.update(s, SliderAction::Step(steps)) {
                    on_step_cb(s, v, tx);
                }
            })
            .on_step_limit(move |s: &mut SettingsState, max: bool, tx: &mut Tx| {
                if let Some(v) = limit.update(s, SliderAction::Limit(max)) {
                    on_limit_cb(s, v, tx);
                }
            })
    }
}

fn slider_track(slider: El, look: &KylverLook, frac: f32) -> El {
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
