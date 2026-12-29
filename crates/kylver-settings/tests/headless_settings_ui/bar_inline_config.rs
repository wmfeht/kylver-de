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

#[test]
fn bar_widget_row_remove_before_explicit_selection_preserves_first_widget() {
    let (host, state) = page_state(SettingsPage::Bar);
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 1700.0), 1.0)
        .expect("create initial bar panel");
    step_expect_frame(&mut rt, "initial unclicked selection");
    assert_eq!(
        rt.inspect_state(|s| s.bar_widget_drag.selected_widget_id.clone()),
        None,
        "fresh Bar page starts with implicit selection on entries[0]"
    );

    click_control(
        &mut rt,
        "bar-widget-remove-kylver.audio",
        "remove non-selected audio row before any row click",
    );
    assert!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after remove")
            .contains("kylver.audio")
            .is_none()
    );
    assert_eq!(
        rt.inspect_state(|s| s.bar_widget_drag.selected_widget_id.clone()),
        Some("kylver.perf".to_owned()),
        "removing a non-selected row before explicit selection must preserve entries[0]"
    );
}

#[test]
fn bar_inline_schema_bounds_stay_contained_at_880_960_and_1440() {
    for (w, h, expect_detached) in [
        (880.0, 1900.0, true),
        (960.0, 1900.0, true),
        (1440.0, 1900.0, false),
    ] {
        let (_host, state) = page_state(SettingsPage::Bar);
        let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (w, h), 1.0)
            .expect("create bar panel for bounds check");
        step_expect_frame(&mut rt, &format!("bounds initial {w}x{h}"));
        click_control(&mut rt, "bar-zone-card-center", "select clock zone");
        assert_present(
            &mut rt,
            &[
                "bar-selected-widget-editor",
                "bar-selected-widget-settings",
                "settings-row-ext-kylver.clock-custom_prefix",
                "settings-row-ext-kylver.clock-world_clocks",
                "settings-strlist-ext-kylver.clock-world_clocks-add",
            ],
        );
        if expect_detached {
            assert_present(&mut rt, &["bar-selected-widget-settings-card"]);
            assert_descendants_within(
                &rt,
                "bar-selected-widget-settings-card",
                &format!("detached clock settings at {w}x{h}"),
            );
        } else {
            assert_absent(&mut rt, &["bar-selected-widget-settings-card"]);
        }
        assert_descendants_within(
            &rt,
            "bar-selected-widget-editor",
            &format!("selected widget editor at {w}x{h}"),
        );
    }
}

#[test]
fn bar_workspaces_widget_keeps_behavior_link_inline() {
    let (_host, state) = page_state(SettingsPage::Bar);
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 1700.0), 1.0)
        .expect("create bar panel for workspaces behavior link");
    step_expect_frame(&mut rt, "initial");
    click_control(&mut rt, "bar-zone-card-left", "select Left zone");
    assert_present(
        &mut rt,
        &["bar-selected-widget-settings", "bar-selected-settings"],
    );
    assert_absent(&mut rt, &["bar-selected-widget-no-settings"]);
    click_control(&mut rt, "bar-selected-settings", "open workspace behavior");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Windows);
}

fn assert_descendants_within(rt: &Panel, container_key: &str, context: &str) {
    let elements = rt.runtime().elements();
    let root_idx = elements
        .iter()
        .position(|e| e.key.as_deref() == Some(container_key))
        .unwrap_or_else(|| panic!("{context}: missing `{container_key}`"));
    let bounds = elements[root_idx].rect;
    let right = bounds[0] + bounds[2];
    for (idx, el) in elements.iter().enumerate() {
        if !is_checkable_descendant(&elements, idx, root_idx) {
            continue;
        }
        let el_right = el.rect[0] + el.rect[2];
        assert!(
            el.rect[0] >= bounds[0] - 1.0 && el_right <= right + 1.0,
            "{context}: descendant {:?} rect={:?} overflows {container_key} bounds={bounds:?}",
            el.key,
            el.rect
        );
    }
}

fn is_checkable_descendant(elements: &[rune::ElementInfo], idx: usize, root_idx: usize) -> bool {
    idx != root_idx && elements[idx].rect[2] > 0.0 && has_ancestor(elements, idx, root_idx)
}

fn has_ancestor(elements: &[rune::ElementInfo], mut idx: usize, ancestor: usize) -> bool {
    while let Some(parent) = elements[idx].parent {
        if parent == ancestor {
            return true;
        }
        idx = parent;
    }
    false
}
