// SPDX-License-Identifier: MIT

use super::bar::tall_bar_panel;
use super::*;
use kylver_services::BarZone;

#[test]
fn bar_widget_editor_wide_layout_and_overflow_preview() {
    let (_host, state) = page_state(SettingsPage::Bar);
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 900.0), 1.0)
        .expect("create wide Bar CpuPanelRuntime");
    step_expect_frame(&mut rt, "wide bar editor");
    assert_present(
        &mut rt,
        &[
            "bar-layout-preview",
            "bar-layout-columns",
            "bar-zones-column",
            "bar-widgets-column",
            "bar-selected-column",
            "bar-selected-widget-editor",
            "bar-layout-footer",
            "bar-layout-reset",
        ],
    );
    assert_absent(
        &mut rt,
        &[
            "bar-layout-preview-overflow",
            "bar-zone-right-0-up",
            "bar-zone-right-0-down",
            "bar-zone-right-0-settings",
            "bar-zone-right-0-remove",
            "settings-choice-bar-zone-move-right-0-toggle",
        ],
    );

    check_compact_overflow_layout();
}

fn check_compact_overflow_layout() {
    let (_host, state) = page_state(SettingsPage::Bar);
    let mut narrow_rt =
        CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (760.0, 900.0), 1.0)
            .expect("create compact Bar CpuPanelRuntime");
    step_expect_frame(&mut narrow_rt, "compact bar editor");
    assert_present(
        &mut narrow_rt,
        &[
            "bar-layout-compact",
            "bar-selected-widget-editor",
            "bar-layout-preview-overflow",
        ],
    );
    assert_absent(
        &mut narrow_rt,
        &["bar-layout-columns", "bar-selected-column"],
    );
}

#[test]
fn bar_widget_editor_empty_zone_bounds_announcements_and_removal_focus() {
    let (host, state) = page_state(SettingsPage::Bar);
    let mut rt = tall_bar_panel(state);
    step_expect_frame(&mut rt, "bar editor initial");

    click_control(&mut rt, "bar-zone-card-center_begin", "select empty zone");
    assert_present(
        &mut rt,
        &[
            "bar-zone-header-center_begin",
            "bar-selected-widget-editor-empty",
        ],
    );
    let _ = rt.update_state(|s, _| {
        let _ = s.remove_widget_from_zone(BarZone::Right, "kylver.notifications");
        s.select_bar_zone(BarZone::CenterBegin);
        true
    });
    step_expect_frame(&mut rt, "empty zone with unplaced widget");
    assert_present(
        &mut rt,
        &["settings-choice-bar-zone-add-center_begin-toggle"],
    );
    let _ = rt.update_state(|s, _| s.add_widget_to_zone(BarZone::Right, "kylver.notifications"));
    step_expect_frame(&mut rt, "restore notifications widget");
    click_control(&mut rt, "bar-zone-card-right", "select Right zone");
    assert_disabled(&mut rt, "bar-selected-move-up", true);
    assert_disabled(&mut rt, "bar-selected-move-down", false);

    check_reorder_and_zone_transfer_announcements(&mut rt);
    check_removal_focus_return(&mut rt, &host);
}

fn check_reorder_and_zone_transfer_announcements(rt: &mut Panel) {
    click_control(rt, "bar-selected-move-down", "move first widget down");
    assert_eq!(
        rt.inspect_state(|s| s.bar_widget_drag.selected_widget_id.clone()),
        Some("kylver.perf".to_owned()),
        "selection must follow the moved widget by stable ID"
    );
    assert_eq!(
        rt.inspect_state(|s| s.visible_status_banner().map(str::to_owned)),
        Some("Moved Performance to position 2 of 10 in Right".to_owned())
    );
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("settings-status-banner") && e.role == "status")
    );

    let _ = rt.update_state(|s, _| s.move_widget_to_zone("kylver.perf", BarZone::CenterBegin));
    step_expect_frame(rt, "after move to empty zone");
    assert_eq!(
        rt.inspect_state(|s| s.bar_widget_drag.selected_zone),
        BarZone::CenterBegin
    );
    assert_eq!(
        rt.inspect_state(|s| s.visible_status_banner().map(str::to_owned)),
        Some("Moved Performance to Center Begin (1 of 1)".to_owned())
    );
}

fn check_removal_focus_return(rt: &mut Panel, host: &InMemorySettingsHost) {
    click_control(rt, "bar-selected-remove", "remove sole widget");
    assert!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after remove")
            .zone(BarZone::CenterBegin)
            .is_empty()
    );
    assert_focused(
        rt,
        "settings-choice-bar-zone-add-center_begin-toggle",
        "removing the last widget in a zone must focus + Add widget",
    );

    click_control(rt, "bar-zone-card-right", "select Right for neighbor");
    click_control(rt, "bar-selected-remove", "remove first Right widget");
    assert_eq!(
        rt.inspect_state(|s| s.bar_widget_drag.selected_widget_id.clone()),
        Some("kylver.tray".to_owned())
    );
    assert_focused(
        rt,
        "bar-widget-drag-kylver.tray",
        "removing a widget with neighbors must select and focus a neighbor",
    );
}

#[test]
fn bar_widget_editor_keyboard_navigation_and_square_mode() {
    let (_host, mut state) = page_state(SettingsPage::Bar);
    state.theme_snapshot.tokens.roundness = 0.0;
    state.rebuild_look();
    let mut rt = tall_bar_panel(state);
    rt.runtime_mut().on_key =
        Some(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut rune::Tx| s.handle_key(ev, tx));
    step_expect_frame(&mut rt, "square bar editor");
    assert_eq!(rt.inspect_state(|s| s.look.round(8.0)), 0.0);

    click_control(&mut rt, "bar-widget-drag-kylver.perf", "focus first widget");
    let _ = rt.update_state(|_, tx| {
        tx.focus("bar-widget-drag-kylver.perf", true);
        true
    });
    step_expect_frame(&mut rt, "perf focused");
    let _ = rt.key_event(
        KeyEvent {
            key: Key::Down,
            mods: Mods::default(),
        },
        true,
        false,
    );
    step_expect_frame(&mut rt, "after Down key");
    assert_eq!(
        rt.inspect_state(|s| s.bar_widget_drag.selected_widget_id.clone()),
        Some("kylver.media".to_owned())
    );
    let _ = rt.key_event(
        KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        },
        true,
        false,
    );
    step_expect_frame(&mut rt, "after Enter key");
    assert_focused(
        &mut rt,
        "settings-choice-bar-selected-move-zone-toggle",
        "Enter on selected widget row must focus Move to zone editor",
    );
}

fn assert_present(rt: &mut Panel, keys: &[&str]) {
    for &key in keys {
        assert!(
            rt.runtime().find(key).is_some(),
            "expected `{key}` to exist"
        );
    }
}

fn assert_absent(rt: &mut Panel, keys: &[&str]) {
    for &key in keys {
        assert!(
            rt.runtime().find(key).is_none(),
            "expected `{key}` to be absent"
        );
    }
}

fn assert_focused(rt: &mut Panel, key: &str, context: &str) {
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.focused && e.key.as_deref() == Some(key)),
        "{context}: expected `{key}` to be focused"
    );
}

fn assert_disabled(rt: &mut Panel, key: &str, disabled: bool) {
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && e.disabled == disabled),
        "expected `{key}` disabled={disabled}"
    );
}
