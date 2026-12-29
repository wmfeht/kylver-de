// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use rune::{Cursor, El, Tx, el, row};

use crate::controls::{
    DISABLED_OPACITY, FrameState, KeyedNumberBox, KeyedStep, Range, apply_keyed_step,
    control_border, keyed_number_box, style_number_frame,
};
use crate::state::{KeyedNumberCommitFn, SettingsState};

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
    parent_disabled: bool,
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
        if spec.parent_disabled {
            btn
        } else {
            btn.layer_opacity(DISABLED_OPACITY)
        }
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(c.hover)
            .press(c.pressed)
            .press_on_return()
            .on_press(on_press)
    }
}

fn joined_value_box(
    state: &SettingsState,
    look: &KylverLook,
    spec: &StepperSpec<'_>,
    on_change: KeyedNumberCommitFn,
) -> (El, FrameState) {
    let clamped = spec.range.clamp(spec.value);
    let (focused, invalid) = match state.slider_fields.get(spec.key) {
        Some(sf) if sf.field.edit.focused && !spec.disabled => (true, sf.field.is_invalid()),
        _ => (false, false),
    };
    let box_el = keyed_number_box(
        state,
        look,
        KeyedNumberBox {
            key: spec.key.to_owned(),
            label: spec.label.to_owned(),
            current: clamped,
            range: spec.range,
            unit: spec.unit,
            box_width: STEPPER_READOUT_MIN_W,
            height: 30.0,
            pad_x: 10.0,
            disabled: spec.disabled,
            framed: false,
            is_slider: false,
            on_change,
        },
    );
    (
        box_el,
        FrameState {
            disabled: spec.disabled,
            focused,
            invalid,
        },
    )
}

fn joined_edge_btn(
    look: &KylverLook,
    spec: &StepperSpec<'_>,
    delta: i32,
    on_change: &KeyedNumberCommitFn,
) -> El {
    let clamped = spec.range.clamp(spec.value);
    let inner_r = look.concentric_round(8.0, 1.0);
    let (suffix, verb, icon, sides, corners, disabled) = if delta < 0 {
        (
            "dec",
            "Decrease",
            IconName::Minus,
            [0.0, 1.0, 0.0, 0.0],
            [inner_r, 0.0, 0.0, inner_r],
            spec.disabled || clamped <= spec.range.min() + 1e-9,
        )
    } else {
        (
            "inc",
            "Increase",
            IconName::Plus,
            [0.0, 0.0, 0.0, 1.0],
            [0.0, inner_r, inner_r, 0.0],
            spec.disabled || clamped >= spec.range.max() - 1e-9,
        )
    };
    let btn_spec = StepButtonSpec {
        key: format!("{}-{suffix}", spec.key),
        label: format!("{verb} {}", spec.label),
        icon,
        sides,
        corners,
        disabled,
        parent_disabled: spec.disabled,
    };
    let key = spec.key.to_owned();
    let fallback_val = spec.range.stepped(clamped, delta);
    let cb = Rc::clone(on_change);
    joined_step_button(look, btn_spec, move |s, tx| {
        let step = KeyedStep {
            key: &key,
            delta,
            fallback_val,
            on_change: &cb,
        };
        apply_keyed_step(s, step, tx);
    })
}

pub(super) fn joined_stepper(
    state: &SettingsState,
    look: &KylverLook,
    spec: StepperSpec<'_>,
    on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
) -> El {
    let on_change: KeyedNumberCommitFn = Rc::new(on_change);
    let dec = joined_edge_btn(look, &spec, -1, &on_change);
    let inc = joined_edge_btn(look, &spec, 1, &on_change);
    let (readout, frame_state) = joined_value_box(state, look, &spec, on_change);
    let control = row()
        .key(format!("{}-stepper", spec.key))
        .disabled(spec.disabled)
        .h(32.0)
        .items_center()
        .border_layout()
        .child(dec)
        .child(readout)
        .child(inc);

    style_number_frame(look, frame_state, control)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;

    use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime};

    use super::*;
    use crate::host::InMemorySettingsHost;
    use crate::state::SettingsPage;

    thread_local! {
        static JOINED_VALUE: Cell<f64> = const { Cell::new(24.0) };
        static JOINED_COMMITS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
        static JOINED_UNIT: Cell<&'static str> = const { Cell::new("px") };
        static JOINED_DISABLED: Cell<bool> = const { Cell::new(false) };
    }

    fn test_view(s: &SettingsState, _: &mut Cx<SettingsState>) -> El {
        let val = JOINED_VALUE.with(Cell::get);
        let unit = JOINED_UNIT.with(Cell::get);
        let disabled = JOINED_DISABLED.with(Cell::get);
        let ctrl = joined_stepper(
            s,
            &s.look,
            StepperSpec {
                key: "joined-test",
                label: "Joined test",
                value: val,
                range: Range::new(0.0, 200.0, 1.0),
                unit,
                disabled,
            },
            |_s, v, _| {
                JOINED_VALUE.with(|cur| cur.set(v));
                JOINED_COMMITS.with(|c| c.borrow_mut().push(v));
            },
        );
        rune::row()
            .size(320.0, 48.0)
            .items_center()
            .child(ctrl)
            .child(el().key("outside").size(40.0, 40.0))
    }

    fn make_runtime(initial: f64, unit: &'static str, disabled: bool) -> Runtime<SettingsState> {
        JOINED_VALUE.with(|v| v.set(initial));
        JOINED_UNIT.with(|u| u.set(unit));
        JOINED_DISABLED.with(|d| d.set(disabled));
        JOINED_COMMITS.with(|c| c.borrow_mut().clear());
        let host = Arc::new(InMemorySettingsHost::default());
        let state = SettingsState::new(host, SettingsPage::Launcher);
        let mut rt = Runtime::new(state, test_view, (320.0, 48.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn click_key(rt: &mut Runtime<SettingsState>, key: &str) {
        let rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
            .rect;
        let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    fn type_replacing(rt: &mut Runtime<SettingsState>, text: &str) {
        rt.key(KeyEvent {
            key: Key::Text("a".to_owned()),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        });
        for ch in text.chars() {
            rt.key(KeyEvent::from(Key::Text(ch.to_string())));
        }
        rt.frame(0.0);
    }

    fn press(rt: &mut Runtime<SettingsState>, key: Key) {
        rt.key(KeyEvent::from(key));
        rt.frame(0.0);
    }

    #[test]
    fn joined_stepper_supports_typing_units_validation_escape_blur_and_buttons() {
        let mut rt = make_runtime(24.0, "px", false);

        click_key(&mut rt, "joined-test-field-input");
        assert!(rt.state.has_focused_text_input());
        type_replacing(&mut rt, "120px");
        press(&mut rt, Key::Enter);
        assert_eq!(JOINED_VALUE.with(Cell::get), 120.0);

        type_replacing(&mut rt, "90 px");
        press(&mut rt, Key::Enter);
        assert_eq!(JOINED_VALUE.with(Cell::get), 90.0);

        // Out-of-range below min, above max, and invalid text revert without committing.
        let before = JOINED_COMMITS.with(|c| c.borrow().len());
        for bad in ["-1", "201", "oops"] {
            type_replacing(&mut rt, bad);
            assert!(rt.state.slider_fields["joined-test"].field.is_invalid());
            press(&mut rt, Key::Enter);
            assert!(!rt.state.slider_fields["joined-test"].field.is_invalid());
            assert_eq!(JOINED_VALUE.with(Cell::get), 90.0);
        }
        assert_eq!(JOINED_COMMITS.with(|c| c.borrow().len()), before);

        // Escape cancels draft and blurs without committing.
        type_replacing(&mut rt, "150");
        press(&mut rt, Key::Escape);
        assert!(!rt.state.has_focused_text_input());
        assert_eq!(JOINED_VALUE.with(Cell::get), 90.0);
        assert_eq!(JOINED_COMMITS.with(|c| c.borrow().len()), before);

        // Blur commits valid draft via SettingsState::poll.
        click_key(&mut rt, "joined-test-field-input");
        type_replacing(&mut rt, "42");
        rt.update(|_, tx| tx.blur());
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.poll(tx);
        });
        rt.frame(0.0);
        assert_eq!(JOINED_VALUE.with(Cell::get), 42.0);

        // Stepper buttons preserve focus keys and step cleanly.
        click_key(&mut rt, "joined-test-inc");
        assert_eq!(JOINED_VALUE.with(Cell::get), 43.0);
        click_key(&mut rt, "joined-test-dec");
        assert_eq!(JOINED_VALUE.with(Cell::get), 42.0);

        // Clicking +/- with an uncommitted typed draft steps from the draft.
        click_key(&mut rt, "joined-test-field-input");
        type_replacing(&mut rt, "80");
        click_key(&mut rt, "joined-test-inc");
        assert_eq!(JOINED_VALUE.with(Cell::get), 81.0);
        assert!(rt.state.hardware_ops.slider_sync.pending_blurs.is_empty());
    }

    #[test]
    fn joined_stepper_disabled_blocks_typing_and_focus() {
        let mut rt = make_runtime(10.0, "", true);
        click_key(&mut rt, "joined-test-field-input");
        assert!(!rt.state.has_focused_text_input());
        type_replacing(&mut rt, "55");
        press(&mut rt, Key::Enter);
        assert_eq!(JOINED_VALUE.with(Cell::get), 10.0);
        assert!(JOINED_COMMITS.with(|c| c.borrow().is_empty()));
    }
}
