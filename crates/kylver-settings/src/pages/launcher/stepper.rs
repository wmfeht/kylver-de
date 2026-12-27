// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, Tx, el, row, text};

use crate::controls::{DISABLED_OPACITY, Range, compact_font, control_border};
use crate::state::SettingsState;

pub(super) struct StepperSpec<'a> {
    pub(super) key: &'a str,
    pub(super) label: &'a str,
    pub(super) value: f64,
    pub(super) range: Range,
    pub(super) unit: &'a str,
    pub(super) disabled: bool,
}

const STEPPER_READOUT_MIN_W: f32 = 68.0;

struct StepButtonSpec {
    key: String,
    label: String,
    icon: IconName,
    sides: [f32; 4],
    corners: [f32; 4],
    disabled: bool,
}

fn joined_step_button(
    look: &KylverLook,
    spec: StepButtonSpec,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let divider = if spec.disabled {
        c.border_disabled
    } else {
        control_border(look)
    };
    let ink = if spec.disabled {
        c.text_weak
    } else {
        c.text_muted
    };
    let btn = el()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .w(32.0)
        .h(30.0)
        .corners(spec.corners)
        .border_sides(spec.sides, divider)
        .center()
        .focusable(!spec.disabled)
        .disabled(spec.disabled)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(look.icon_el(spec.icon, 13.0, ink));

    if spec.disabled {
        btn.layer_opacity(DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(c.hover)
            .press(c.pressed)
            .press_on_return()
            .on_press(on_press)
    }
}

fn stepper_readout_text(spec: &StepperSpec<'_>, clamped: f64) -> String {
    if spec.unit.is_empty() {
        spec.range.format(clamped)
    } else {
        format!("{} {}", spec.range.format(clamped), spec.unit)
    }
}

fn stepper_frame_colors(look: &KylverLook, disabled: bool) -> (Color, Color, Color) {
    let c = &look.kit.c;
    if disabled {
        (c.surface_disabled, c.border_disabled, c.text_muted)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    }
}

pub(super) fn joined_stepper(
    look: &KylverLook,
    spec: StepperSpec<'_>,
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    let clamped = spec.range.clamp(spec.value);
    let can_dec = !spec.disabled && clamped > spec.range.min() + 1e-9;
    let can_inc = !spec.disabled && clamped < spec.range.max() - 1e-9;
    let on_change = Rc::new(on_change);
    let (on_dec, on_inc) = (Rc::clone(&on_change), on_change);
    let (dec_val, inc_val) = (
        spec.range.stepped(clamped, -1),
        spec.range.stepped(clamped, 1),
    );
    let (fill, border, ink) = stepper_frame_colors(look, spec.disabled);
    let inner_r = look.concentric_round(8.0, 1.0);
    let dec_spec = StepButtonSpec {
        key: format!("{}-dec", spec.key),
        label: format!("Decrease {}", spec.label),
        icon: IconName::Minus,
        sides: [0.0, 1.0, 0.0, 0.0],
        corners: [inner_r, 0.0, 0.0, inner_r],
        disabled: !can_dec,
    };
    let inc_spec = StepButtonSpec {
        key: format!("{}-inc", spec.key),
        label: format!("Increase {}", spec.label),
        icon: IconName::Plus,
        sides: [0.0, 0.0, 0.0, 1.0],
        corners: [0.0, inner_r, inner_r, 0.0],
        disabled: !can_inc,
    };
    let readout = row()
        .min_w(STEPPER_READOUT_MIN_W)
        .h(30.0)
        .px(10.0)
        .center()
        .child(
            text(stepper_readout_text(&spec, clamped))
                .font(compact_font(look))
                .color(ink),
        );
    let control = row()
        .key(format!("{}-stepper", spec.key))
        .disabled(spec.disabled)
        .h(32.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .border_layout()
        .child(joined_step_button(look, dec_spec, move |s, tx| {
            on_dec(s, dec_val, tx);
        }))
        .child(readout)
        .child(joined_step_button(look, inc_spec, move |s, tx| {
            on_inc(s, inc_val, tx);
        }));

    if spec.disabled {
        control.layer_opacity(DISABLED_OPACITY)
    } else {
        control
    }
}
