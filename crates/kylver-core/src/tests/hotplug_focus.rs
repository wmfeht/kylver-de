// SPDX-License-Identifier: MIT

use kylver_tokens::MonitorIdentity;

use super::*;

fn make_edid_identity(connector: &str, serial: &str) -> MonitorIdentity {
    MonitorIdentity {
        pnp_id: "DEL".to_owned(),
        product_code: Some(0x1001),
        serial: serial.to_owned(),
        manufacture_week: Some(12),
        manufacture_year: Some(2024),
        edid_hash: Some(0xAAA1),
        mst_path: None,
        gpu_pci_slot: None,
        connector_name: connector.to_owned(),
        edid_valid: true,
    }
}

fn setup_two_monitors() -> (CompositorState, OutputId, OutputId, MonitorIdentity) {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out_a = OutputId(1);
    let out_b = OutputId(2);
    let ident_a = make_edid_identity("DP-1", "SN-A");
    let ident_b = make_edid_identity("DP-2", "SN-B");

    let _ = reduce(
        &mut state,
        Action::SetOutputMonitorIdentity {
            output: out_a,
            identity: Box::new(ident_a),
        },
    );
    let _ = reduce(
        &mut state,
        Action::OutputAddedWithIdentity {
            spec: make_output(2, "DP-2", Rect::new(1920.0, 0.0, 1280.0, 720.0), 1),
            identity: Box::new(ident_b.clone()),
        },
    );
    (state, out_a, out_b, ident_b)
}

fn disconnect_b_with_browser(
    state: &mut CompositorState,
    out_a: OutputId,
    out_b: OutputId,
) -> WindowId {
    let _ = reduce(state, Action::FocusOutput { id: out_b });
    let browser = state.allocate_window_id();
    let _ = reduce(state, Action::WindowAdded { id: browser });
    assert_eq!(state.output_for_window(browser), Some(out_b));

    let _ = reduce(state, Action::OutputRemoved { id: out_b });
    let migrated = (
        state.focused_output(),
        state.output_for_window(browser),
        state.window(browser).expect("browser").workspace,
        state.return_home_bookmarks().contains_key(&browser),
    );
    assert_eq!(migrated, (out_a, Some(out_a), 1, true));
    browser
}

fn reconnect_b(
    state: &mut CompositorState,
    out_b: OutputId,
    ident_b: &MonitorIdentity,
    active_ws: u32,
) -> Vec<Effect> {
    let mut effects = reduce(
        state,
        Action::OutputAdded(make_output(
            2,
            "DP-2",
            Rect::new(1920.0, 0.0, 1280.0, 720.0),
            active_ws,
        )),
    );
    effects.extend(reduce(
        state,
        Action::SetOutputMonitorIdentity {
            output: out_b,
            identity: Box::new(ident_b.clone()),
        },
    ));
    effects
}

#[track_caller]
fn assert_focused_visible_on_focused_output(state: &CompositorState) {
    let Some(focused) = state.focused_window() else {
        return;
    };
    let win = state.window(focused).expect("focused window exists");
    assert!(!win.stashed, "focused window must not be stashed");
    assert_eq!(
        win.workspace_key(),
        state.focused_workspace_key(),
        "focused window {focused:?} must sit on focused output workspace {:?}",
        state.focused_workspace_key()
    );
    assert!(
        state.is_window_visible(focused),
        "focused window {focused:?} must be visible"
    );
}

#[track_caller]
fn assert_returned_and_repaired(
    state: &CompositorState,
    effects: &[Effect],
    browser: WindowId,
    expected_focus: Option<WindowId>,
) {
    let actual = (
        state.output_for_window(browser),
        state.window(browser).expect("browser").workspace,
        state.focused_output(),
        state.focused_window(),
    );
    assert_eq!(actual, (Some(OutputId(2)), 1, OutputId(1), expected_focus));
    assert!(
        effects.contains(&Effect::SetKeyboardFocus { id: expected_focus }),
        "expected SetKeyboardFocus({expected_focus:?}) in {effects:?}"
    );
    assert!(!state.window(browser).expect("browser").activated);
    assert_focused_visible_on_focused_output(state);
}

#[track_caller]
fn assert_stayed_on_a(
    state: &CompositorState,
    browser: WindowId,
    out_a: OutputId,
    expected_ws: u32,
) {
    let actual = (
        state.output_for_window(browser),
        state.window(browser).expect("browser").workspace,
        state.focused_output(),
        state.focused_window(),
        state.window(browser).expect("browser").activated,
    );
    assert_eq!(
        actual,
        (Some(out_a), expected_ws, out_a, Some(browser), true)
    );
    assert_focused_visible_on_focused_output(state);
}

#[test]
fn automatic_migration_repairs_focus_when_b_returns_on_ws_1_or_2() {
    for return_ws in [1, 2] {
        let (mut state, out_a, out_b, ident_b) = setup_two_monitors();
        let browser = disconnect_b_with_browser(&mut state, out_a, out_b);
        let _ = reduce(&mut state, Action::FocusWindow { id: browser });
        let effects = reconnect_b(&mut state, out_b, &ident_b, return_ws);
        assert_returned_and_repaired(&state, &effects, browser, None);

        let (mut state, out_a, out_b, ident_b) = setup_two_monitors();
        let a_win = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: a_win });
        let browser = disconnect_b_with_browser(&mut state, out_a, out_b);
        let _ = reduce(&mut state, Action::FocusWindow { id: browser });
        let effects = reconnect_b(&mut state, out_b, &ident_b, return_ws);
        assert_returned_and_repaired(&state, &effects, browser, Some(a_win));
    }
}

#[test]
fn explicit_promotion_clears_bookmark_and_survives_reconnect_on_ws_1_or_2() {
    for return_ws in [1, 2] {
        let (mut state, out_a, out_b, ident_b) = setup_two_monitors();
        let a_win = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: a_win });
        let browser = disconnect_b_with_browser(&mut state, out_a, out_b);

        let _ = reduce(&mut state, Action::FocusOutput { id: out_a });
        let _ = select_in_overview(&mut state, browser, CloseOverviewMode::PullToCurrent);
        assert_eq!(state.workspace_window_order_on(out_a, 1)[0], browser);
        assert!(
            !state.return_home_bookmarks().contains_key(&browser),
            "Shift+Enter promotion must clear return-home bookmark"
        );

        let _ = reconnect_b(&mut state, out_b, &ident_b, return_ws);
        assert_stayed_on_a(&state, browser, out_a, 1);
    }
}

#[test]
fn cross_output_pull_clears_bookmark_and_survives_reconnect_on_ws_1_or_2() {
    for return_ws in [1, 2] {
        let (mut state, out_a, out_b, ident_b) = setup_two_monitors();
        let browser = disconnect_b_with_browser(&mut state, out_a, out_b);
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = select_in_overview(&mut state, browser, CloseOverviewMode::PullToCurrent);
        assert!(!state.return_home_bookmarks().contains_key(&browser));
        assert_stayed_on_a(&state, browser, out_a, 2);

        let _ = reconnect_b(&mut state, out_b, &ident_b, return_ws);
        assert_stayed_on_a(&state, browser, out_a, 2);

        let (mut state, out_a, out_b, ident_b) = setup_two_monitors();
        let _ = reduce(&mut state, Action::FocusOutput { id: out_b });
        let browser = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: browser });
        let _ = reduce(&mut state, Action::FocusOutput { id: out_a });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = select_in_overview(&mut state, browser, CloseOverviewMode::PullToCurrent);
        assert_stayed_on_a(&state, browser, out_a, 2);

        let _ = reduce(&mut state, Action::OutputRemoved { id: out_b });
        let _ = reconnect_b(&mut state, out_b, &ident_b, return_ws);
        assert_stayed_on_a(&state, browser, out_a, 2);
    }
}

#[test]
fn overview_confirm_preserves_bookmark_and_repairs_focus_on_reconnect() {
    for return_ws in [1, 2] {
        let (mut state, _out_a, out_b, ident_b) = setup_two_monitors();
        let a_win = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: a_win });
        let _ = reduce(&mut state, Action::FocusOutput { id: out_b });
        let browser = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: browser });
        let _ = reduce(&mut state, Action::ToggleFloating { id: browser });
        let _ = reduce(&mut state, Action::OutputRemoved { id: out_b });
        assert!(state.return_home_bookmarks().contains_key(&browser));

        let _ = select_in_overview(&mut state, browser, CloseOverviewMode::Confirm);
        assert!(
            state.return_home_bookmarks().contains_key(&browser),
            "plain Enter must preserve return-home bookmark"
        );
        assert_eq!(state.focused_window(), Some(browser));

        let effects = reconnect_b(&mut state, out_b, &ident_b, return_ws);
        assert_returned_and_repaired(&state, &effects, browser, Some(a_win));
    }
}

#[test]
fn connector_only_reconnect_clamshell_reenable_and_limbo_maintain_focus_invariant() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out_a = OutputId(1);
    let out_b = OutputId(2);
    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            2,
            "DP-2",
            Rect::new(1920.0, 0.0, 1280.0, 720.0),
            1,
        )),
    );
    let browser = disconnect_b_with_browser(&mut state, out_a, out_b);
    let _ = reduce(&mut state, Action::FocusWindow { id: browser });
    let effects = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            2,
            "DP-2",
            Rect::new(1920.0, 0.0, 1280.0, 720.0),
            2,
        )),
    );
    assert_returned_and_repaired(&state, &effects, browser, None);

    let mut b_disabled = state.output(out_b).expect("out_b").clone();
    b_disabled.enabled = false;
    let _ = reduce(&mut state, Action::OutputUpdated(b_disabled));
    assert_eq!(state.output_for_window(browser), Some(out_a));
    let _ = reduce(&mut state, Action::FocusWindow { id: browser });

    let mut b_enabled = state.output(out_b).expect("out_b").clone();
    b_enabled.enabled = true;
    b_enabled.active_workspace = 2;
    let effects = reduce(&mut state, Action::OutputUpdated(b_enabled));
    assert_returned_and_repaired(&state, &effects, browser, None);

    let _ = reduce(&mut state, Action::OutputRemoved { id: out_b });
    let _ = reduce(&mut state, Action::FocusWindow { id: browser });
    let mut a_disabled = state.output(out_a).expect("out_a").clone();
    a_disabled.enabled = false;
    let _ = reduce(&mut state, Action::OutputUpdated(a_disabled));
    assert!(state.is_zero_output_limbo());
    assert_eq!(state.focused_window(), None);
    assert_focused_visible_on_focused_output(&state);
}
