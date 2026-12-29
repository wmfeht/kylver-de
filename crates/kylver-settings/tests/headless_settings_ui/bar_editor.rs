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
    assert_zone_header_shows_only_zone_name(&rt, BarZone::CenterBegin, "empty zone header");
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

#[test]
fn bar_preview_overflow_order_leading_edge_and_centered_clock() {
    let (_host, state) = page_state(SettingsPage::Bar);
    let mut wide = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 900.0), 1.0)
        .expect("create wide bar panel");
    step_expect_frame(&mut wide, "wide preview");
    let strip = element_rect(&wide, "bar-layout-preview");
    let clock = element_rect(&wide, "bar-preview-widget-kylver.clock");
    let strip_cx = strip[0] + strip[2] * 0.5;
    let clock_cx = clock[0] + clock[2] * 0.5;
    assert!(
        (clock_cx - strip_cx).abs() <= 1.5,
        "clock must center in bar strip at 1440px: clock_cx={clock_cx}, strip_cx={strip_cx}"
    );
    assert_preview_chip_a11y(&mut wide);

    let (_host, mut state) = page_state(SettingsPage::Bar);
    state.theme_snapshot.tokens.typography.sans = "Inter".to_owned();
    state.rebuild_look();
    let mut default_rt =
        CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (960.0, 720.0), 1.0)
            .expect("create default 960x720 bar panel");
    step_expect_frame(&mut default_rt, "default 960x720 preview");
    let strip_d = element_rect(&default_rt, "bar-layout-preview");
    let clock_d = element_rect(&default_rt, "bar-preview-widget-kylver.clock");
    assert!(
        ((clock_d[0] + clock_d[2] * 0.5) - (strip_d[0] + strip_d[2] * 0.5)).abs() <= 1.5,
        "clock must center in bar strip at 960px: clock={clock_d:?}, strip={strip_d:?}"
    );
    assert_present(&mut default_rt, &["bar-layout-preview-overflow"]);
    assert_absent(
        &mut default_rt,
        &[
            "bar-preview-widget-kylver.perf",
            "bar-preview-widget-kylver.stay-awake",
            "bar-preview-widget-kylver.indicators",
            "bar-preview-widget-kylver.media",
            "bar-preview-widget-kylver.tray",
        ],
    );
    assert_present(
        &mut default_rt,
        &[
            "bar-preview-widget-kylver.capture",
            "bar-preview-widget-kylver.bluetooth",
            "bar-preview-widget-kylver.audio",
            "bar-preview-widget-kylver.network",
            "bar-preview-widget-kylver.notifications",
            "bar-preview-widget-kylver.power",
            "bar-preview-widget-kylver.monitor",
        ],
    );
    let overflow = element_rect(&default_rt, "bar-layout-preview-overflow");
    let capture = element_rect(&default_rt, "bar-preview-widget-kylver.capture");
    let bluetooth = element_rect(&default_rt, "bar-preview-widget-kylver.bluetooth");
    assert!(
        clock_d[0] + clock_d[2] <= capture[0] && capture[0] + capture[2] < overflow[0],
        "CenterEnd capture must flank Clock to the left of Right overflow: clock={clock_d:?}, capture={capture:?}, overflow={overflow:?}"
    );
    assert!(
        overflow[0] < bluetooth[0],
        "overflow button must sit at the leading edge of Right: overflow={overflow:?}, bluetooth={bluetooth:?}"
    );

    assert_eviction_order_at_880();
    assert_clock_centered_at_760();
    check_workspace_count_and_font_scale_preview();
}

fn assert_eviction_order_at_880() {
    let mut rt = bar_panel_with_font((880.0, 900.0), "Inter");
    step_expect_frame(&mut rt, "880x900 overflow order");
    assert_absent(
        &mut rt,
        &[
            "bar-preview-widget-kylver.perf",
            "bar-preview-widget-kylver.stay-awake",
            "bar-preview-widget-kylver.indicators",
            "bar-preview-widget-kylver.media",
            "bar-preview-widget-kylver.tray",
            "bar-preview-widget-kylver.keyboard-layout",
            "bar-preview-widget-kylver.monitor",
        ],
    );
    assert_present(
        &mut rt,
        &[
            "bar-preview-widget-kylver.capture",
            "bar-preview-widget-kylver.bluetooth",
            "bar-preview-widget-kylver.notifications",
            "bar-preview-widget-kylver.network",
            "bar-preview-widget-kylver.audio",
            "bar-preview-widget-kylver.power",
        ],
    );
}

fn assert_clock_centered_at_760() {
    for (font_name, sans) in [("Inter", "Inter"), ("FiraCode", "FiraCode Nerd Font")] {
        let mut rt = bar_panel_with_font((760.0, 900.0), sans);
        step_expect_frame(&mut rt, &format!("760x900 preview {font_name}"));
        let strip = element_rect(&rt, "bar-layout-preview");
        let clock = element_rect(&rt, "bar-preview-widget-kylver.clock");
        let strip_cx = strip[0] + strip[2] * 0.5;
        let clock_cx = clock[0] + clock[2] * 0.5;
        assert!(
            (clock_cx - strip_cx).abs() <= 1.5,
            "clock must center in bar strip at 760px ({font_name}): clock_cx={clock_cx}, strip_cx={strip_cx}"
        );
    }
}

fn bar_panel_with_font(size: (f32, f32), sans: &str) -> Panel {
    let (_host, mut state) = page_state(SettingsPage::Bar);
    state.theme_snapshot.tokens.typography.sans = sans.to_owned();
    state.theme_snapshot.tokens.typography.mono = "FiraCode Nerd Font".to_owned();
    state.rebuild_look();
    let families = state.look.families.clone();
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, size, 1.0)
        .expect("create bar panel");
    let _ = kylver_kit::register_shell_fonts_on_runtime(rt.runtime_mut(), Some(&families));
    rt
}

fn assert_preview_chip_a11y(rt: &mut Panel) {
    let media_el = rt
        .runtime()
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("bar-preview-widget-kylver.media"))
        .expect("media preview chip")
        .clone();
    assert!(media_el.focusable, "preview chip must be focusable");
    assert_eq!(
        media_el.label.as_deref(),
        Some("Select Media Player in preview")
    );
    let _ = rt.update_state(|_, tx| {
        tx.focus("bar-preview-widget-kylver.media", true);
        true
    });
    step_expect_frame(rt, "focus media preview chip");
    let _ = rt.key_event(
        KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        },
        true,
        false,
    );
    step_expect_frame(rt, "activate media preview chip with Enter");
    assert_eq!(
        rt.inspect_state(|s| s.bar_widget_drag.selected_widget_id.clone()),
        Some("kylver.media".to_owned())
    );
}

fn check_workspace_count_and_font_scale_preview() {
    let (_host, mut state) = page_state(SettingsPage::Bar);
    state.set_workspace_count(3);
    let mut rt3 = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 900.0), 1.0)
        .expect("ws3 preview");
    step_expect_frame(&mut rt3, "ws3 preview");
    let ws3_w = element_rect(&rt3, "bar-preview-widget-kylver.workspaces")[2];

    let (_host, mut state) = page_state(SettingsPage::Bar);
    state.set_workspace_count(7);
    let mut rt7 = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 900.0), 1.0)
        .expect("ws7 preview");
    step_expect_frame(&mut rt7, "ws7 preview");
    let ws7_w = element_rect(&rt7, "bar-preview-widget-kylver.workspaces")[2];
    assert!(
        ws7_w > ws3_w,
        "workspace preview must reflect actual workspace_count: ws3={ws3_w}, ws7={ws7_w}"
    );
    assert!(
        rt7.runtime()
            .elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("+2")
                || e.label.as_deref().is_some_and(|l| l.contains("+2"))),
        "workspace_count=7 must show +2 overflow pill"
    );

    let (_host, mut state) = page_state(SettingsPage::Bar);
    state.theme_snapshot.tokens.typography.base_size = 18.0;
    state.rebuild_look();
    let mut scaled =
        CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1150.0, 900.0), 1.0)
            .expect("scaled preview");
    step_expect_frame(&mut scaled, "scaled font preview");
    assert_present(&mut scaled, &["bar-layout-preview-overflow"]);
}

#[test]
fn bar_editor_no_truncation_header_align_and_compact_zones() {
    for (font_name, sans) in [("Inter", "Inter"), ("FiraCode", "FiraCode Nerd Font")] {
        for (w, h) in [(880.0, 900.0), (960.0, 720.0), (1440.0, 900.0)] {
            let mut rt = bar_panel_with_font((w, h), sans);
            step_expect_frame(&mut rt, &format!("bar layout {font_name} {w}x{h}"));
            assert_wide_editor_fit(&rt, font_name, w, h);
        }
    }

    assert_zone_header_with_add_widget_at_880();
    assert_move_zone_popover_left_aligned();

    let (_host, state) = page_state(SettingsPage::Bar);
    let mut compact =
        CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (760.0, 900.0), 1.0)
            .expect("create compact 760 bar panel");
    step_expect_frame(&mut compact, "compact 760 zones");
    assert_zone_header_shows_only_zone_name(&compact, BarZone::Right, "compact 760 zones");
    let zone_ys: Vec<f32> = BarZone::ALL
        .into_iter()
        .map(|z| element_rect(&compact, &format!("bar-zone-card-{}", z.key()))[1])
        .collect();
    let last_y = *zone_ys.last().expect("right zone y");
    let same_row = zone_ys
        .iter()
        .filter(|&&y| (y - last_y).abs() <= 2.0)
        .count();
    assert!(
        same_row >= 2,
        "at 760px, Right zone must not be orphaned alone on row 2: ys={zone_ys:?}"
    );
}

fn assert_wide_editor_fit(rt: &Panel, font_name: &str, w: f32, h: f32) {
    let up = element_rect(rt, "bar-selected-move-up");
    let down = element_rect(rt, "bar-selected-move-down");
    assert!(
        up[2] >= 110.0 && down[2] >= 110.0,
        "at {font_name} {w}x{h}, Move up/down must fit without truncation: up={up:?}, down={down:?}"
    );
    let header = element_rect(rt, "bar-zone-header-right");
    assert!(
        header[3] <= 34.0,
        "at {font_name} {w}x{h}, active zone header must stay on one line: header={header:?}"
    );
    assert_zone_header_shows_only_zone_name(rt, BarZone::Right, &format!("{font_name} {w}x{h}"));
    let zones_y = element_rect(rt, "bar-zones-list")[1];
    let list_y = element_rect(rt, "bar-zone-active-list")[1];
    let editor_y = element_rect(rt, "bar-selected-widget-editor")[1];
    assert!(
        (zones_y - list_y).abs() <= 1.0 && (list_y - editor_y).abs() <= 1.0,
        "at {font_name} {w}x{h}, column cards must align vertically: zones={zones_y}, list={list_y}, editor={editor_y}"
    );
    assert_zone_labels_untruncated(rt, font_name, w, h);
    for label in ["Move up", "Move down"] {
        assert_text_untruncated(rt, label, &format!("{font_name} {w}x{h}"));
    }
}

fn assert_zone_labels_untruncated(rt: &Panel, font_name: &str, w: f32, h: f32) {
    let elements = rt.runtime().elements();
    for zone in BarZone::ALL {
        let card_key = format!("bar-zone-card-{}", zone.key());
        let card_idx = elements
            .iter()
            .position(|e| e.key.as_deref() == Some(card_key.as_str()))
            .unwrap_or_else(|| panic!("missing `{card_key}` at {font_name} {w}x{h}"));
        let label_el = elements
            .iter()
            .find(|e| e.parent == Some(card_idx) && e.text.as_deref() == Some(zone.label()))
            .unwrap_or_else(|| panic!("missing label for `{card_key}` at {font_name} {w}x{h}"));
        assert!(
            !label_el.text_cut,
            "at {font_name} {w}x{h}, zone label `{}` truncated: rect={:?}, text_size={:?}",
            zone.label(),
            label_el.rect,
            label_el.text_size
        );
    }
}

fn assert_text_untruncated(rt: &Panel, needle: &str, context: &str) {
    let found = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|e| e.text.as_deref() == Some(needle))
        .unwrap_or_else(|| panic!("missing text `{needle}` at {context}"));
    assert!(
        !found.text_cut,
        "at {context}, text `{needle}` truncated: rect={:?}, text_size={:?}",
        found.rect, found.text_size
    );
}

fn assert_zone_header_with_add_widget_at_880() {
    for (font_name, sans) in [("Inter", "Inter"), ("FiraCode", "FiraCode Nerd Font")] {
        let mut rt = bar_panel_with_font((880.0, 900.0), sans);
        let _ = rt.update_state(|s, _| s.remove_widget_from_zone(BarZone::Right, "kylver.perf"));
        step_expect_frame(&mut rt, &format!("880x900 add widget header {font_name}"));
        let header = element_rect(&rt, "bar-zone-header-right");
        assert!(
            header[3] <= 34.0,
            "at {font_name} 880x900, active zone header with + Add widget must stay on one line: header={header:?}"
        );
        assert_zone_header_shows_only_zone_name(
            &rt,
            BarZone::Right,
            &format!("{font_name} 880x900 add widget"),
        );
    }
}

fn assert_zone_header_shows_only_zone_name(rt: &Panel, zone: BarZone, context: &str) {
    let elements = rt.runtime().elements();
    let header_key = format!("bar-zone-header-{}", zone.key());
    let header_idx = elements
        .iter()
        .position(|e| e.key.as_deref() == Some(header_key.as_str()))
        .unwrap_or_else(|| panic!("missing `{header_key}` at {context}"));
    let expected = zone.label().to_ascii_uppercase();
    let heading_idx = elements
        .iter()
        .position(|e| e.parent == Some(header_idx))
        .unwrap_or_else(|| panic!("missing heading container in `{header_key}` at {context}"));
    let heading_texts: Vec<_> = elements
        .iter()
        .filter(|e| e.parent == Some(heading_idx) && e.text.is_some())
        .collect();
    assert_eq!(
        heading_texts.len(),
        1,
        "at {context}, `{header_key}` must render only one heading text element"
    );
    let heading_el = heading_texts[0];
    assert_eq!(
        heading_el.text.as_deref(),
        Some(expected.as_str()),
        "at {context}, `{header_key}` must show only the zone name without a widget count"
    );
    assert!(
        !heading_el.text_cut,
        "at {context}, `{header_key}` heading `{expected}` truncated: rect={:?}, text_size={:?}",
        heading_el.rect, heading_el.text_size
    );
}

fn assert_move_zone_popover_left_aligned() {
    let (_host, state) = page_state(SettingsPage::Bar);
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, (1440.0, 900.0), 1.0)
        .expect("create 1440x900 bar panel");
    step_expect_frame(&mut rt, "before opening move zone popover");
    let _ = rt.update_state(|s, _| {
        s.open_choice = Some("bar-selected-move-zone".to_owned());
        true
    });
    step_expect_frame(&mut rt, "open Move to zone popover");
    let toggle = element_rect(&rt, "settings-choice-bar-selected-move-zone-toggle");
    let menu = element_rect(&rt, "settings-choice-bar-selected-move-zone-menu");
    assert!(
        (menu[0] - toggle[0]).abs() <= 2.0,
        "Move to zone popover must left-align with trigger: menu={menu:?}, toggle={toggle:?}"
    );
}

#[test]
fn bar_editor_add_last_widget_focus_monitor_label_and_bounds_focus_transfer() {
    let (_host, state) = page_state(SettingsPage::Bar);
    assert_eq!(state.bar_widget_label("kylver.monitor"), "Monitor");
    let mut rt = tall_bar_panel(state);
    step_expect_frame(&mut rt, "monitor label initial");
    assert!(
        rt.runtime().elements().iter().any(|e| {
            e.key.as_deref() == Some("bar-widget-drag-kylver.monitor")
                && e.label
                    .as_deref()
                    .is_some_and(|l| l.contains("Monitor") && !l.contains("kylver.monitor"))
        }),
        "kylver.monitor must display friendly name Monitor"
    );

    let _ = rt.update_state(|s, _| s.remove_widget_from_zone(BarZone::Right, "kylver.perf"));
    step_expect_frame(&mut rt, "one unplaced widget");
    click_control(
        &mut rt,
        "settings-choice-bar-zone-add-right-toggle",
        "open add widget menu",
    );
    click_control(
        &mut rt,
        "settings-choice-bar-zone-add-right-opt-0",
        "add last unplaced widget",
    );
    assert_focused(
        &mut rt,
        "settings-choice-bar-selected-move-zone-toggle",
        "adding last widget must focus Move to zone toggle instead of removed + Add widget",
    );

    // After removing and re-adding `kylver.perf`, it sits at the end: `kylver.tray` is index 1
    // and `kylver.monitor` is second-to-last.
    click_control(&mut rt, "bar-widget-drag-kylver.tray", "select index 1");
    click_control(&mut rt, "bar-selected-move-up", "move to index 0");
    assert_disabled(&mut rt, "bar-selected-move-up", true);
    assert_focused(
        &mut rt,
        "bar-selected-move-down",
        "hitting top bound must transfer focus to Move down",
    );
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("bar-layout-status") && e.role == "status"),
        "inline status announcement must render near widget editor"
    );

    click_control(
        &mut rt,
        "bar-widget-drag-kylver.monitor",
        "select penultimate",
    );
    click_control(&mut rt, "bar-selected-move-down", "move to last index");
    assert_disabled(&mut rt, "bar-selected-move-down", true);
    assert_focused(
        &mut rt,
        "bar-selected-move-up",
        "hitting bottom bound must transfer focus to Move up",
    );
}

pub(super) fn element_rect(rt: &Panel, key: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected element `{key}` in runtime tree"))
        .rect
}

fn preview_with_layout(
    size: (f32, f32),
    layout: kylver_services::BarLayoutConfig,
    roundness: f32,
) -> Panel {
    let (_host, mut state) = page_state(SettingsPage::Bar);
    state.shell_config.bar.layout = Some(layout);
    state.theme_snapshot.tokens.roundness = roundness;
    state.rebuild_look();
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, size, 1.0)
        .expect("create preview panel");
    step_expect_frame(&mut rt, "preview panel");
    rt
}

fn assert_preview_hashmarks(rt: &Panel) {
    let strip = element_rect(rt, "bar-layout-preview");
    let keys = [
        "bar-preview-divider-left-center_begin",
        "bar-preview-divider-center_begin-center",
        "bar-preview-divider-center-center_end",
        "bar-preview-divider-center_end-right",
    ];
    let rects: Vec<[f32; 4]> = keys.iter().map(|k| element_rect(rt, k)).collect();
    for (key, rect) in keys.iter().zip(&rects) {
        assert_eq!(
            rect[2], 1.0,
            "{key} must be a 1px vertical hashmark: {rect:?}"
        );
        assert!(
            rect[3] >= 12.0,
            "{key} must be visible vertically: {rect:?}"
        );
        assert!(
            rect[0] >= strip[0] && rect[0] + rect[2] <= strip[0] + strip[2],
            "{key} must lie inside preview strip: rect={rect:?}, strip={strip:?}"
        );
    }
    for pair in rects.windows(2) {
        assert!(
            pair[0][0] + pair[0][2] < pair[1][0],
            "hashmarks must appear left-to-right without overlapping: {rects:?}"
        );
    }
}

#[test]
fn bar_preview_flanks_center_empty_axis_overflow_and_renders_hashmarks() {
    let flanked = kylver_services::BarLayoutConfig {
        left: vec!["kylver.workspaces".to_owned()],
        center_begin: vec!["kylver.media".to_owned()],
        center: vec!["kylver.clock".to_owned()],
        center_end: vec!["kylver.capture".to_owned()],
        right: vec!["kylver.network".to_owned(), "kylver.power".to_owned()],
    };
    let rt = preview_with_layout((1440.0, 900.0), flanked, 1.0);
    assert_preview_hashmarks(&rt);
    let ws = element_rect(&rt, "bar-preview-widget-kylver.workspaces");
    let media = element_rect(&rt, "bar-preview-widget-kylver.media");
    let clock = element_rect(&rt, "bar-preview-widget-kylver.clock");
    let capture = element_rect(&rt, "bar-preview-widget-kylver.capture");
    let network = element_rect(&rt, "bar-preview-widget-kylver.network");
    let d_cb = element_rect(&rt, "bar-preview-divider-center_begin-center");
    let d_ce = element_rect(&rt, "bar-preview-divider-center-center_end");
    assert!(
        ws[0] + ws[2] < media[0] && media[0] + media[2] < d_cb[0] && d_cb[0] < clock[0],
        "CenterBegin must flank Center on the left: ws={ws:?}, media={media:?}, d_cb={d_cb:?}, clock={clock:?}"
    );
    assert!(
        clock[0] + clock[2] < d_ce[0]
            && d_ce[0] < capture[0]
            && capture[0] + capture[2] < network[0],
        "CenterEnd must flank Center on the right: clock={clock:?}, d_ce={d_ce:?}, capture={capture:?}, network={network:?}"
    );
    assert!(clock[0] - (media[0] + media[2]) < media[0] - (ws[0] + ws[2]));
    assert!(capture[0] - (clock[0] + clock[2]) < network[0] - (capture[0] + capture[2]));

    assert_empty_center_axis_and_overflow();
}

fn assert_preview_non_overlapping(rt: &Panel, ordered_keys: &[&str]) {
    let strip = element_rect(rt, "bar-layout-preview");
    let mut rects = Vec::with_capacity(ordered_keys.len());
    for &key in ordered_keys {
        let rect = element_rect(rt, key);
        assert!(
            rect[0] >= strip[0] - 0.5 && rect[0] + rect[2] <= strip[0] + strip[2] + 0.5,
            "{key} must lie inside preview strip: rect={rect:?}, strip={strip:?}"
        );
        rects.push((key, rect));
    }
    for pair in rects.windows(2) {
        let (lk, lr) = pair[0];
        let (rk, rr) = pair[1];
        assert!(
            lr[0] + lr[2] <= rr[0] + 0.5,
            "preview overlap between {lk} {lr:?} and {rk} {rr:?}"
        );
    }
}

fn assert_empty_center_axis_and_overflow() {
    let empty_center = kylver_services::BarLayoutConfig {
        left: vec!["kylver.workspaces".to_owned()],
        center_begin: vec!["kylver.media".to_owned()],
        center: Vec::new(),
        center_end: vec!["kylver.capture".to_owned()],
        right: vec!["kylver.network".to_owned(), "kylver.power".to_owned()],
    };
    let rt = preview_with_layout((1440.0, 900.0), empty_center, 0.0);
    assert_preview_hashmarks(&rt);
    let strip = element_rect(&rt, "bar-layout-preview");
    let strip_cx = strip[0] + strip[2] * 0.5;
    let media = element_rect(&rt, "bar-preview-widget-kylver.media");
    let capture = element_rect(&rt, "bar-preview-widget-kylver.capture");
    let d_cb = element_rect(&rt, "bar-preview-divider-center_begin-center");
    let d_ce = element_rect(&rt, "bar-preview-divider-center-center_end");
    assert!(media[0] + media[2] < d_cb[0] && d_cb[0] < strip_cx);
    assert!(strip_cx < d_ce[0] && d_ce[0] < capture[0]);
    let left_dist = strip_cx - (media[0] + media[2]);
    let right_dist = capture[0] - strip_cx;
    assert!(
        (left_dist - right_dist).abs() <= 1.5,
        "empty Center must align CenterBegin/CenterEnd symmetrically around center axis: left_dist={left_dist}, right_dist={right_dist}"
    );

    assert_left_heavy_overflow();
    assert_right_heavy_overflow();
}

fn assert_left_heavy_overflow() {
    let left_heavy = kylver_services::BarLayoutConfig {
        left: vec![
            "kylver.workspaces".to_owned(),
            "kylver.audio".to_owned(),
            "kylver.bluetooth".to_owned(),
            "kylver.monitor".to_owned(),
        ],
        center_begin: vec![
            "kylver.media".to_owned(),
            "kylver.perf".to_owned(),
            "kylver.indicators".to_owned(),
        ],
        center: Vec::new(),
        center_end: vec!["kylver.capture".to_owned(), "kylver.stay-awake".to_owned()],
        right: vec!["kylver.network".to_owned(), "kylver.power".to_owned()],
    };
    let mut rt_left = preview_with_layout((760.0, 900.0), left_heavy, 1.0);
    assert_preview_hashmarks(&rt_left);
    assert_present(
        &mut rt_left,
        &[
            "bar-layout-preview-overflow",
            "bar-preview-widget-kylver.workspaces",
            "bar-preview-widget-kylver.capture",
            "bar-preview-widget-kylver.stay-awake",
            "bar-preview-widget-kylver.network",
            "bar-preview-widget-kylver.power",
        ],
    );
    assert_absent(&mut rt_left, &["bar-preview-widget-kylver.indicators"]);
    assert_preview_non_overlapping(
        &rt_left,
        &[
            "bar-preview-widget-kylver.workspaces",
            "bar-preview-divider-left-center_begin",
            "bar-preview-divider-center_begin-center",
            "bar-preview-divider-center-center_end",
            "bar-preview-widget-kylver.capture",
            "bar-preview-widget-kylver.stay-awake",
            "bar-preview-divider-center_end-right",
            "bar-layout-preview-overflow",
            "bar-preview-widget-kylver.network",
            "bar-preview-widget-kylver.power",
        ],
    );
}

fn assert_right_heavy_overflow() {
    let right_heavy = kylver_services::BarLayoutConfig {
        left: vec!["kylver.workspaces".to_owned()],
        center_begin: vec!["kylver.media".to_owned()],
        center: Vec::new(),
        center_end: vec![
            "kylver.capture".to_owned(),
            "kylver.indicators".to_owned(),
            "kylver.stay-awake".to_owned(),
        ],
        right: vec![
            "kylver.perf".to_owned(),
            "kylver.tray".to_owned(),
            "kylver.keyboard-layout".to_owned(),
            "kylver.bluetooth".to_owned(),
            "kylver.audio".to_owned(),
            "kylver.network".to_owned(),
            "kylver.notifications".to_owned(),
            "kylver.power".to_owned(),
            "kylver.monitor".to_owned(),
        ],
    };
    let mut rt_right = preview_with_layout((760.0, 900.0), right_heavy, 1.0);
    assert_preview_hashmarks(&rt_right);
    assert_present(
        &mut rt_right,
        &[
            "bar-layout-preview-overflow",
            "bar-preview-widget-kylver.workspaces",
            "bar-preview-widget-kylver.media",
            "bar-preview-widget-kylver.capture",
            "bar-preview-widget-kylver.power",
        ],
    );
    assert_absent(&mut rt_right, &["bar-preview-widget-kylver.perf"]);
    assert_preview_non_overlapping(
        &rt_right,
        &[
            "bar-preview-widget-kylver.workspaces",
            "bar-preview-divider-left-center_begin",
            "bar-preview-widget-kylver.media",
            "bar-preview-divider-center_begin-center",
            "bar-preview-divider-center-center_end",
            "bar-preview-widget-kylver.capture",
            "bar-preview-divider-center_end-right",
            "bar-layout-preview-overflow",
            "bar-preview-widget-kylver.power",
        ],
    );
}

#[test]
fn bar_search_matches_friendly_widget_display_names() {
    let (_host, state) = page_state(SettingsPage::Bar);
    for query in [
        "Media Player",
        "Monitor",
        "Performance",
        "Status Indicators",
    ] {
        assert!(
            kylver_settings::pages::bar::matches_search(&state, query),
            "Bar page search must match friendly display name `{query}`"
        );
    }
}

pub(super) fn assert_present(rt: &mut Panel, keys: &[&str]) {
    for &key in keys {
        assert!(
            rt.runtime().find(key).is_some(),
            "expected `{key}` to exist"
        );
    }
}

pub(super) fn assert_absent(rt: &mut Panel, keys: &[&str]) {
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
