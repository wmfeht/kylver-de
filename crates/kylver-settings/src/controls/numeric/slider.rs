// SPDX-License-Identifier: MIT

use super::input::{Binding, NumberInput};
use super::{
    FIELD_SLOT_WIDTH, Field, KNOB, SLIDER_WIDTH, SliderAction, SliderFieldState, SliderState,
};
use crate::state::SettingsState;
use kylver_kit::KylverLook;
use rune::{Cursor, Drag, El, Tx, el, row};

const HEIGHT: f32 = 24.0;

struct SliderView<'a> {
    look: &'a KylverLook,
    key: &'static str,
    st: &'a SliderState,
    disabled: bool,
}

impl SliderView<'_> {
    fn draw(&self, mut slider: El, snaps: &[f64]) -> El {
        let Self { look, key, st, .. } = *self;
        let k = &look.kit;
        let c = &k.c;
        let range = st.range();
        let value = st.value();
        let height = HEIGHT;
        let knob = KNOB;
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

        let track_y = mid - track / 2.0;
        let track_radius = look.round(999.0).min(track / 2.0);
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

        slider.child(self.knob(x))
    }

    fn knob(&self, x: f32) -> El {
        let Self {
            look,
            key,
            st,
            disabled,
        } = *self;
        let k = &look.kit;
        let c = &k.c;
        let knob = KNOB;
        let mid = HEIGHT / 2.0;
        let knob_radius = look.round(999.0).min(knob / 2.0);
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
        knob_el
    }
}

impl super::FieldBinding<SliderFieldState> {
    fn attach(self, slider: El, look: &KylverLook, snaps: &'static [f64]) -> El {
        let c = &look.kit.c;
        slider
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 2.0, c.border_focus)
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                self.update(s, tx, SliderAction::Drag(d, snaps));
            })
            .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
                self.update(s, tx, SliderAction::Step(steps));
            })
            .on_step_limit(move |s: &mut SettingsState, max: bool, tx: &mut Tx| {
                self.update(s, tx, SliderAction::Limit(max));
            })
    }
}

impl Field<SliderFieldState> {
    pub(in crate::controls) fn slider(
        &self,
        look: &KylverLook,
        pair: &SliderFieldState,
        snaps: &'static [f64],
    ) -> El {
        let Self {
            key,
            label,
            binding,
            disabled,
        } = *self;
        let get_mut = binding.get_mut;
        let st = &pair.slider;
        let range = st.range();
        let value = st.value();

        let mut slider = el()
            .key(key)
            .role("slider")
            .label(label.to_owned())
            .a11y_value(pair.field.value_text())
            .w_full()
            .h(HEIGHT)
            .min_w(KNOB)
            .range_value(value, range.min(), range.max())
            .range_step(range.step())
            .on_layout_tx(move |s: &mut SettingsState, r: [f32; 4], tx: &mut Tx| {
                if !get_mut(s).slider.set_width(r[2]) {
                    tx.live_only();
                }
            });

        slider = SliderView {
            look,
            key,
            st,
            disabled,
        }
        .draw(slider, snaps);
        if disabled {
            slider.disabled(true).layer_opacity(0.5)
        } else {
            binding.attach(slider, look, snaps)
        }
    }

    pub(in crate::controls) fn companion(
        self,
        look: &KylverLook,
        field: &super::NumberFieldState,
    ) -> El {
        NumberInput {
            key: self.key,
            label: self.label,
            binding: Binding::Paired(self.binding.get_mut),
            disabled: self.disabled,
            on_change: self.binding.on_change,
        }
        .frame(look, field, false)
    }
}

pub(in crate::controls) fn slider_row(look: &KylverLook, slider: El, field_el: El) -> El {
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
