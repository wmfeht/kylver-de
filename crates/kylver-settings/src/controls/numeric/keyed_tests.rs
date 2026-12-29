// SPDX-License-Identifier: MIT

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime};

use super::Range;
use crate::controls::{keyed_number_stepper, keyed_slider_commit_control, keyed_slider_control};
use crate::host::InMemorySettingsHost;
use crate::state::{SettingsPage, SettingsState};

thread_local! {
    static TEST_VALUE: Cell<f64> = const { Cell::new(50.0) };
    static TEST_COMMITS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    static TEST_SPEC: Cell<StepperCase> = const {
        Cell::new(StepperCase {
            key: "test-num",
            label: "Test Number",
            min: 0.0,
            max: 100.0,
            step: 1.0,
            unit: "px",
            disabled: false,
            mode: ControlMode::Stepper,
        })
    };
}

#[derive(Clone, Copy)]
enum ControlMode {
    Stepper,
    Slider,
    SliderCommit,
}

#[derive(Clone, Copy)]
struct StepperCase {
    key: &'static str,
    label: &'static str,
    min: f64,
    max: f64,
    step: f64,
    unit: &'static str,
    disabled: bool,
    mode: ControlMode,
}

fn record_change(_s: &mut SettingsState, val: f64, _tx: &mut rune::Tx) {
    TEST_VALUE.with(|v| v.set(val));
    TEST_COMMITS.with(|c| c.borrow_mut().push(val));
}

fn test_view(s: &SettingsState, _: &mut Cx<SettingsState>) -> El {
    let spec = TEST_SPEC.with(Cell::get);
    let val = TEST_VALUE.with(Cell::get);
    let range = Range::new(spec.min, spec.max, spec.step);
    let control = match spec.mode {
        ControlMode::Stepper => keyed_number_stepper(
            s,
            &s.look,
            spec.key.to_owned(),
            spec.label.to_owned(),
            val,
            range,
            spec.unit,
            spec.disabled,
            record_change,
        ),
        ControlMode::Slider => keyed_slider_control(
            s,
            &s.look,
            spec.key.to_owned(),
            spec.label.to_owned(),
            val,
            range,
            spec.unit,
            record_change,
        ),
        ControlMode::SliderCommit => keyed_slider_commit_control(
            s,
            &s.look,
            spec.key.to_owned(),
            spec.label.to_owned(),
            val,
            range,
            spec.unit,
            record_change,
        ),
    };
    rune::row()
        .size(360.0, 48.0)
        .items_center()
        .child(control)
        .child(rune::el().key("outside").size(40.0, 40.0))
}

fn make_runtime(spec: StepperCase, initial: f64) -> Runtime<SettingsState> {
    TEST_SPEC.with(|s| s.set(spec));
    TEST_VALUE.with(|v| v.set(initial));
    TEST_COMMITS.with(|c| c.borrow_mut().clear());
    let host = Arc::new(InMemorySettingsHost::default());
    let state = SettingsState::new(host, SettingsPage::Windows);
    let mut rt = Runtime::new(state, test_view, (360.0, 48.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn commits() -> Vec<f64> {
    TEST_COMMITS.with(|c| c.borrow().clone())
}

fn current_val() -> f64 {
    TEST_VALUE.with(Cell::get)
}

fn click_key(rt: &mut Runtime<SettingsState>, key: &str) {
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect;
    let x = rect[0] + rect[2] / 2.0;
    let y = rect[1] + rect[3] / 2.0;
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn select_all_and_type(rt: &mut Runtime<SettingsState>, text: &str) {
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    rt.key(KeyEvent {
        key: Key::Text("a".to_owned()),
        mods: ctrl,
    });
    for ch in text.chars() {
        rt.key(KeyEvent::from(Key::Text(ch.to_string())));
    }
    rt.frame(0.0);
}

fn press_key(rt: &mut Runtime<SettingsState>, key: Key) {
    rt.key(KeyEvent::from(key));
    rt.frame(0.0);
}

fn poll_runtime(rt: &mut Runtime<SettingsState>) {
    rt.update(|s, tx| {
        s.poll(tx);
    });
    rt.frame(0.0);
}

fn blur_via_outside(rt: &mut Runtime<SettingsState>) {
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    poll_runtime(rt);
}

fn slider_a11y_value(rt: &Runtime<SettingsState>, label: &str) -> String {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .map(|(_, node)| node)
        .find(|node| node.role() == rune::a11y::Role::Slider && node.label() == Some(label))
        .and_then(|node| node.value().map(str::to_owned))
        .expect("slider a11y value")
}

#[test]
fn keyed_stepper_click_type_units_range_enter_escape_and_blur() {
    let spec = StepperCase {
        key: "step-px",
        label: "Step PX",
        min: 0.0,
        max: 100.0,
        step: 1.0,
        unit: "px",
        disabled: false,
        mode: ControlMode::Stepper,
    };
    let mut rt = make_runtime(spec, 20.0);

    // Click and type valid value -> Enter commits.
    click_key(&mut rt, "step-px-field-input");
    assert!(rt.state.has_focused_text_input());
    select_all_and_type(&mut rt, "64");
    press_key(&mut rt, Key::Enter);
    assert_eq!(current_val(), 64.0);
    assert_eq!(commits(), vec![64.0]);

    // Typing with unit suffix (with and without space) succeeds.
    select_all_and_type(&mut rt, "48px");
    press_key(&mut rt, Key::Enter);
    assert_eq!(current_val(), 48.0);
    select_all_and_type(&mut rt, "32 px");
    press_key(&mut rt, Key::Enter);
    assert_eq!(current_val(), 32.0);

    // Below min and above max mark invalid while editing and revert on Enter.
    select_all_and_type(&mut rt, "-5");
    assert!(rt.state.slider_fields["step-px"].field.invalid);
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.slider_fields["step-px"].field.invalid);
    assert_eq!(current_val(), 32.0);
    assert_eq!(rt.state.slider_fields["step-px"].field.edit.text, "32");

    select_all_and_type(&mut rt, "150");
    assert!(rt.state.slider_fields["step-px"].field.invalid);
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.slider_fields["step-px"].field.invalid);
    assert_eq!(current_val(), 32.0);

    // Invalid non-numeric input marks invalid and reverts on Enter.
    select_all_and_type(&mut rt, "abc");
    assert!(rt.state.slider_fields["step-px"].field.invalid);
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.slider_fields["step-px"].field.invalid);
    assert_eq!(current_val(), 32.0);

    // Escape cancels draft, clears invalid, blurs, and does not close Settings.
    let before = commits().len();
    select_all_and_type(&mut rt, "77");
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.should_close);
    assert!(!rt.state.has_focused_text_input());
    assert_eq!(current_val(), 32.0);
    assert_eq!(commits().len(), before);
    assert_eq!(rt.state.slider_fields["step-px"].field.edit.text, "32");

    // Fast type-then-blur commits even without an intervening poll while focused.
    click_key(&mut rt, "step-px-field-input");
    select_all_and_type(&mut rt, "85");
    blur_via_outside(&mut rt);
    assert_eq!(current_val(), 85.0);
    assert_eq!(commits().last().copied(), Some(85.0));

    // Blur with invalid text reverts cleanly without firing callback.
    let before_invalid_blur = commits().len();
    click_key(&mut rt, "step-px-field-input");
    select_all_and_type(&mut rt, "999");
    blur_via_outside(&mut rt);
    assert_eq!(current_val(), 85.0);
    assert_eq!(commits().len(), before_invalid_blur);

    // Plus / minus buttons still work alongside typed input.
    click_key(&mut rt, "step-px-inc");
    assert_eq!(current_val(), 86.0);
    click_key(&mut rt, "step-px-dec");
    assert_eq!(current_val(), 85.0);
}

#[test]
fn keyed_stepper_supports_negative_and_colon_units_and_respects_disabled() {
    let neg_spec = StepperCase {
        key: "pos-x",
        label: "Position X",
        min: -16_384.0,
        max: 16_384.0,
        step: 10.0,
        unit: "px",
        disabled: false,
        mode: ControlMode::Stepper,
    };
    let mut rt = make_runtime(neg_spec, 0.0);
    click_key(&mut rt, "pos-x-field-input");
    select_all_and_type(&mut rt, "-1920px");
    press_key(&mut rt, Key::Enter);
    assert_eq!(current_val(), -1920.0);

    let hour_spec = StepperCase {
        key: "start-hour",
        label: "Start hour",
        min: 0.0,
        max: 23.0,
        step: 1.0,
        unit: ":00",
        disabled: false,
        mode: ControlMode::Stepper,
    };
    let mut rt = make_runtime(hour_spec, 22.0);
    click_key(&mut rt, "start-hour-field-input");
    select_all_and_type(&mut rt, "14:00");
    press_key(&mut rt, Key::Enter);
    assert_eq!(current_val(), 14.0);
    select_all_and_type(&mut rt, "24:00");
    assert!(rt.state.slider_fields["start-hour"].field.invalid);
    press_key(&mut rt, Key::Enter);
    assert_eq!(current_val(), 14.0);

    let disabled_spec = StepperCase {
        key: "off-step",
        label: "Disabled",
        min: 0.0,
        max: 100.0,
        step: 1.0,
        unit: "px",
        disabled: true,
        mode: ControlMode::Stepper,
    };
    let mut rt = make_runtime(disabled_spec, 25.0);
    click_key(&mut rt, "off-step-field-input");
    assert!(!rt.state.has_focused_text_input());
    select_all_and_type(&mut rt, "90");
    press_key(&mut rt, Key::Enter);
    assert_eq!(current_val(), 25.0);
    assert!(commits().is_empty());
}

#[test]
fn keyed_slider_and_commit_slider_readout_boxes_accept_typed_input() {
    for mode in [ControlMode::Slider, ControlMode::SliderCommit] {
        let spec = StepperCase {
            key: "sl-pct",
            label: "Slider Percent",
            min: 0.0,
            max: 100.0,
            step: 1.0,
            unit: "%",
            disabled: false,
            mode,
        };
        let mut rt = make_runtime(spec, 40.0);

        click_key(&mut rt, "sl-pct-field-input");
        select_all_and_type(&mut rt, "75%");
        press_key(&mut rt, Key::Enter);
        assert_eq!(current_val(), 75.0);
        assert_eq!(rt.state.slider_fields["sl-pct"].slider.value(), 75.0);
        assert_eq!(slider_a11y_value(&rt, "Slider Percent"), "75%");

        // Out-of-range and invalid inputs revert without moving slider.
        let before = commits().len();
        select_all_and_type(&mut rt, "101");
        assert!(rt.state.slider_fields["sl-pct"].field.invalid);
        press_key(&mut rt, Key::Enter);
        assert_eq!(current_val(), 75.0);
        assert_eq!(commits().len(), before);

        select_all_and_type(&mut rt, "-1");
        assert!(rt.state.slider_fields["sl-pct"].field.invalid);
        press_key(&mut rt, Key::Enter);
        assert_eq!(current_val(), 75.0);
        assert_eq!(commits().len(), before);

        select_all_and_type(&mut rt, "nope");
        assert!(rt.state.slider_fields["sl-pct"].field.invalid);
        press_key(&mut rt, Key::Escape);
        assert!(!rt.state.has_focused_text_input());
        assert_eq!(current_val(), 75.0);
        assert_eq!(commits().len(), before);

        // Blur commits immediately for both standard and commit-on-release sliders.
        click_key(&mut rt, "sl-pct-field-input");
        select_all_and_type(&mut rt, "33");
        blur_via_outside(&mut rt);
        assert_eq!(current_val(), 33.0);
        assert_eq!(rt.state.slider_fields["sl-pct"].slider.value(), 33.0);
        assert_eq!(slider_a11y_value(&rt, "Slider Percent"), "33%");
        assert!(rt.state.hardware_ops.slider_sync.pending_blurs.is_empty());
    }
}

#[test]
fn keyed_stepper_step_button_uses_typed_draft_without_enter() {
    let spec = StepperCase {
        key: "draft-step",
        label: "Draft Step",
        min: 0.0,
        max: 100.0,
        step: 1.0,
        unit: "px",
        disabled: false,
        mode: ControlMode::Stepper,
    };
    let mut rt = make_runtime(spec, 20.0);

    click_key(&mut rt, "draft-step-field-input");
    select_all_and_type(&mut rt, "60");
    click_key(&mut rt, "draft-step-inc");
    assert_eq!(current_val(), 61.0);
    assert_eq!(commits(), vec![61.0]);

    click_key(&mut rt, "draft-step-field-input");
    select_all_and_type(&mut rt, "40");
    click_key(&mut rt, "draft-step-dec");
    assert_eq!(current_val(), 39.0);
    assert_eq!(commits(), vec![61.0, 39.0]);
    poll_runtime(&mut rt);
    assert_eq!(commits(), vec![61.0, 39.0]);
    assert!(rt.state.hardware_ops.slider_sync.pending_blurs.is_empty());
}

#[test]
fn pending_blurs_drain_on_noop_and_post_enter_blur_without_stray_hold() {
    let spec = StepperCase {
        key: "blur-drain",
        label: "Blur Drain",
        min: 0.0,
        max: 100.0,
        step: 1.0,
        unit: "px",
        disabled: false,
        mode: ControlMode::Stepper,
    };
    let mut rt = make_runtime(spec, 20.0);

    // Focus and blur without typing -> pending_blurs drains cleanly.
    click_key(&mut rt, "blur-drain-field-input");
    assert!(!rt.state.hardware_ops.slider_sync.pending_blurs.is_empty());
    blur_via_outside(&mut rt);
    assert!(rt.state.hardware_ops.slider_sync.pending_blurs.is_empty());
    assert!(commits().is_empty());

    // Enter then blur -> pending_blurs drains cleanly.
    click_key(&mut rt, "blur-drain-field-input");
    select_all_and_type(&mut rt, "55");
    press_key(&mut rt, Key::Enter);
    assert_eq!(current_val(), 55.0);
    blur_via_outside(&mut rt);
    assert!(rt.state.hardware_ops.slider_sync.pending_blurs.is_empty());
    assert_eq!(commits(), vec![55.0]);

    // Non-slider blur must not arm a 1.2s slider hold: external revert shows immediately on refocus.
    click_key(&mut rt, "blur-drain-field-input");
    select_all_and_type(&mut rt, "70");
    blur_via_outside(&mut rt);
    assert_eq!(current_val(), 70.0);
    assert!(
        !rt.state.slider_fields["blur-drain"].is_drag_or_hold_active(std::time::Instant::now())
    );
    TEST_VALUE.with(|v| v.set(12.0));
    rt.update(|_, _| {});
    rt.frame(0.0);
    click_key(&mut rt, "blur-drain-field-input");
    assert_eq!(rt.state.slider_fields["blur-drain"].field.edit.text, "12");
}

#[test]
fn window_styles_stepper_blur_commits_to_original_state_after_tab_switch() {
    use kylver_tokens::WindowStyleState;

    fn ws_view(s: &SettingsState, _: &mut Cx<SettingsState>) -> El {
        let mut menu_layer = Vec::new();
        let mut col = rune::col().size(900.0, 900.0);
        for child in crate::pages::window_styles::build(s, &mut menu_layer) {
            col = col.child(child);
        }
        col
    }

    let host = Arc::new(InMemorySettingsHost::default());
    let mut state = SettingsState::new(host, SettingsPage::WindowStyles);
    state.select_window_style_state(WindowStyleState::Dragging);
    state.set_window_style_use_at_rest(false);
    state.set_window_style_border_enabled(true);
    let border_thickness = |s: &SettingsState, ws: WindowStyleState| {
        s.theme_snapshot
            .tokens
            .window_styles
            .overrides
            .for_state(ws)
            .and_then(|st| st.border.as_ref())
            .and_then(|b| b.thickness)
    };
    let initial_focused = border_thickness(&state, WindowStyleState::Focused);

    let mut rt = Runtime::new(state, ws_view, (900.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);

    click_key(
        &mut rt,
        "window-styles-border-thickness-dragging-field-input",
    );
    assert!(rt.state.has_focused_text_input());
    select_all_and_type(&mut rt, "9");
    assert_eq!(
        rt.state.slider_fields["window-styles-border-thickness-dragging"]
            .field
            .edit
            .text,
        "9"
    );

    // Switch state tab before blurring the uncommitted Dragging draft.
    rt.update(|s, tx| {
        s.select_window_style_state(WindowStyleState::Focused);
        tx.blur();
    });
    rt.frame(0.0);
    poll_runtime(&mut rt);

    assert_eq!(
        border_thickness(&rt.state, WindowStyleState::Dragging),
        Some(9.0)
    );
    assert_eq!(
        border_thickness(&rt.state, WindowStyleState::Focused),
        initial_focused
    );
    assert!(rt.state.hardware_ops.slider_sync.pending_blurs.is_empty());
    assert_eq!(
        rt.state.window_styles_ui.selected_state,
        WindowStyleState::Focused
    );
}
