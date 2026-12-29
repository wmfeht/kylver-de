// SPDX-License-Identifier: MIT

use super::bar_editor::{assert_absent, assert_present, element_rect};
use super::*;

#[test]
fn bar_editor_narrows_widget_list_and_expands_selected_widget_panel() {
    for (w, h) in [(1440.0, 900.0), (1600.0, 900.0)] {
        let (_host, state) = page_state(SettingsPage::Bar);
        let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (w, h), 1.0)
            .expect("create wide bar panel");
        step_expect_frame(&mut rt, &format!("wide proportions {w}x{h}"));
        let zones = element_rect(&rt, "bar-zones-column");
        let list = element_rect(&rt, "bar-widgets-column");
        let editor = element_rect(&rt, "bar-selected-column");
        assert!(
            (200.0..=240.5).contains(&list[2]),
            "middle widget list column must stay within 200..=240px at {w}x{h}: list={list:?}"
        );
        assert!(
            editor[2] > 600.0,
            "SELECTED WIDGET panel must receive reclaimed wide-canvas width at {w}x{h}: zones={zones:?}, list={list:?}, editor={editor:?}"
        );
        assert!(
            zones[2] <= 190.5,
            "zones column must stay compact at {w}x{h}: zones={zones:?}"
        );
        assert_present(&mut rt, &["bar-widget-remove-kylver.perf"]);
    }
}

#[test]
fn bar_widget_row_remove_button_removes_immediately_and_preserves_other_selection() {
    let (host, state) = page_state(SettingsPage::Bar);
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 1700.0), 1.0)
        .expect("create tall wide bar panel");
    step_expect_frame(&mut rt, "initial bar editor");

    click_control(&mut rt, "bar-widget-drag-kylver.audio", "select audio");
    click_control(
        &mut rt,
        "bar-widget-remove-kylver.perf",
        "remove non-selected perf row",
    );
    assert!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after row remove")
            .contains("kylver.perf")
            .is_none(),
        "per-row Remove must remove widget immediately without confirmation"
    );
    assert_eq!(
        rt.inspect_state(|s| s.bar_widget_drag.selected_widget_id.clone()),
        Some("kylver.audio".to_owned()),
        "removing a non-selected widget must preserve selection on the active widget"
    );

    click_control(
        &mut rt,
        "bar-widget-remove-kylver.audio",
        "remove selected audio row",
    );
    assert!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after selected row remove")
            .contains("kylver.audio")
            .is_none()
    );
    assert_ne!(
        rt.inspect_state(|s| s.bar_widget_drag.selected_widget_id.clone()),
        Some("kylver.audio".to_owned())
    );
}

#[test]
fn bar_selected_widget_renders_inline_schema_and_updates_settings() {
    let (host, state) = page_state(SettingsPage::Bar);
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 1800.0), 1.0)
        .expect("create wide bar panel for inline schema");
    step_expect_frame(&mut rt, "initial");

    click_control(&mut rt, "bar-zone-card-center", "select Center zone");
    assert_present(
        &mut rt,
        &[
            "bar-selected-widget-settings",
            "settings-switch-ext-kylver.clock-show_seconds",
            "settings-row-ext-kylver.clock-refresh_interval",
        ],
    );
    assert_absent(
        &mut rt,
        &["bar-selected-settings", "bar-selected-widget-no-settings"],
    );

    click_control(
        &mut rt,
        "settings-switch-ext-kylver.clock-show_seconds",
        "toggle clock show_seconds inline",
    );
    assert_eq!(
        host.shell_config()
            .extensions
            .extension_settings_json("kylver.clock")
            .get("show_seconds"),
        Some(&serde_json::json!(true)),
        "toggling inline widget setting must persist immediately"
    );
}

#[test]
fn bar_selected_widget_shows_clean_empty_state_without_schema() {
    let (_host, state) = page_state(SettingsPage::Bar);
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 1700.0), 1.0)
        .expect("create wide bar panel for empty schema");
    step_expect_frame(&mut rt, "initial");

    click_control(&mut rt, "bar-zone-card-center_end", "select Center End");
    click_control(
        &mut rt,
        "bar-widget-drag-kylver.stay-awake",
        "select stay-awake without settings",
    );
    assert_present(&mut rt, &["bar-selected-widget-no-settings"]);
    assert_absent(
        &mut rt,
        &["bar-selected-settings", "bar-selected-widget-settings"],
    );
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("No configurable options")),
        "empty state must explain that widget has no configurable options"
    );
}

#[test]
fn bar_compact_inline_editor_renders_schema_and_per_row_remove() {
    let (_host, state) = page_state(SettingsPage::Bar);
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (760.0, 1700.0), 1.0)
        .expect("create compact bar panel");
    step_expect_frame(&mut rt, "compact initial");
    click_control(&mut rt, "bar-zone-card-center", "select Center zone");
    assert_present(
        &mut rt,
        &[
            "bar-layout-compact",
            "bar-widget-remove-kylver.clock",
            "bar-selected-widget-editor",
            "bar-selected-widget-settings",
            "settings-switch-ext-kylver.clock-show_seconds",
        ],
    );
    assert_absent(&mut rt, &["bar-selected-remove"]);
}
