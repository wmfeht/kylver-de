// SPDX-License-Identifier: MIT

use super::*;
use crate::start_menu::state::{
    ListMetrics, PageDirection, PageQuery, PageRequest, visible_page_step,
};
use kylver_protocol::automation::ControlState;

fn snapshot_with_pins(pin_count: usize, total_apps: usize, font_scale: f32) -> ShellSnapshot {
    let apps: Vec<DesktopApp> = (1..=total_apps)
        .map(|n| {
            sample_app(
                &format!("tool-{n}"),
                &format!("Tool {n}"),
                &format!("tool-{n}"),
                &["tool"],
            )
        })
        .collect();
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = PinStore::from_ids(apps.iter().take(pin_count).map(|app| app.id.clone()));
    let mut snap = ServiceHub::offline().snapshot();
    snap.launcher = Arc::new(LauncherSnapshot {
        apps,
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    });
    snap.config.launcher = default_test_config();
    snap.config.launcher.top_inset_auto = true;
    snap.config.bar.position = kylver_services::BarPosition::Top;
    snap.config.bar.floating = false;
    snap.theme.tokens.typography.base_size = 12.0 * font_scale;
    snap
}

fn interactive_menu(snap: &ShellSnapshot, size: (f32, f32)) -> MenuPanel {
    let state = StartMenuState::from_snapshot(snap);
    let panel = StartMenu::from_state(state)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("interactive launcher");
    let (tx, rx) = mpsc::channel();
    let mut menu = MenuPanel {
        panel,
        dispatcher: ShellDispatcher::from_mpsc(tx),
        rx,
    };
    menu.panel.set_viewport(size, 1.0);
    menu.show();
    menu.panel.on_keyboard_enter();
    settle(&mut menu);
    menu
}

fn settle(menu: &mut MenuPanel) {
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
}

fn fully_visible_pin_count(menu: &MenuPanel) -> usize {
    let rt = menu.panel.cpu_runtime();
    let [_, vp_top, _, vp_h] = presented(rt, PINNED_VIEWPORT_KEY);
    let vp_bot = vp_top + vp_h;
    menu.state()
        .pinned_tiles
        .iter()
        .filter(|tile| {
            let [_, y, _, h] = presented(rt, &pinned_tile_key(&tile.item_id));
            y >= vp_top - 0.5 && y + h <= vp_bot + 0.5
        })
        .count()
}

#[track_caller]
fn assert_pin_in_viewport(menu: &MenuPanel, idx: usize, label: &str) {
    let rt = menu.panel.cpu_runtime();
    let [_, vp_top, _, vp_h] = presented(rt, PINNED_VIEWPORT_KEY);
    let [_, footer_top, _, _] = presented(rt, "startmenu-footer");
    let key = pinned_tile_key(&menu.state().pinned_tiles[idx].item_id);
    let [_, y, _, h] = presented(rt, &key);
    assert!(
        vp_top + vp_h <= footer_top + 0.5,
        "{label}: viewport bottom {} > footer top {footer_top}",
        vp_top + vp_h
    );
    assert!(
        y >= vp_top - 0.5 && y + h <= vp_top + vp_h + 0.5,
        "{label}: {key} ({y}..{}) outside viewport {vp_top}..{}",
        y + h,
        vp_top + vp_h
    );
}

#[track_caller]
fn assert_selected_a11y_visible(menu: &mut MenuPanel, label: &str) {
    menu.panel.observe_next_frame(1);
    menu.frame(FRAME);
    let rt = menu.panel.cpu_runtime();
    let tree = menu
        .panel
        .panel_tree(1, rt.frame_seq())
        .expect("launcher observation");
    let selected = tree
        .nodes
        .iter()
        .find(|n| n.states.contains(&ControlState::Selected))
        .unwrap_or_else(|| panic!("{label}: expected selected node"));
    let [px, py, pw, ph] = presented(rt, "startmenu-panel");
    let [sx, sy, sw, sh] = selected.bounds_logical.map(|v| v as f32);
    assert!(
        sx >= px - 1.0 && sy >= py - 1.0 && sx + sw <= px + pw + 1.0 && sy + sh <= py + ph + 1.0,
        "{label}: selected node {sx}..{} / {sy}..{} outside panel",
        sx + sw,
        sy + sh
    );
}

fn page_query(
    viewport_h: f32,
    row_heights: &[f32],
    current: usize,
    direction: PageDirection,
) -> PageQuery<'_> {
    PageQuery {
        viewport_h,
        row_heights,
        row_gap: 3.0,
        current,
        direction,
    }
}

#[test]
fn visible_page_step_handles_uniform_variable_single_short_and_invalid_inputs() {
    let uniform = [43.0; 18];
    let invalid = [
        visible_page_step(page_query(0.0, &uniform, 0, PageDirection::Forward)),
        visible_page_step(page_query(f32::NAN, &uniform, 0, PageDirection::Forward)),
        visible_page_step(page_query(416.0, &[], 0, PageDirection::Forward)),
    ];
    assert_eq!(invalid, [None, None, None]);

    let mixed = [60.0, 60.0, 60.0, 60.0, 40.0, 40.0, 40.0, 40.0];
    let directional = [
        visible_page_step(page_query(416.0, &uniform, 0, PageDirection::Forward)),
        visible_page_step(page_query(416.0, &uniform, 17, PageDirection::Backward)),
        visible_page_step(page_query(200.0, &mixed, 0, PageDirection::Forward)),
        visible_page_step(page_query(200.0, &mixed, 7, PageDirection::Backward)),
    ];
    assert_eq!(directional, [Some(8), Some(8), Some(2), Some(3)]);

    let edges = [
        visible_page_step(page_query(40.0, &[60.0; 5], 0, PageDirection::Forward)),
        visible_page_step(page_query(65.0, &[60.0; 5], 0, PageDirection::Forward)),
        visible_page_step(page_query(448.0, &[43.0; 6], 0, PageDirection::Forward)),
    ];
    assert_eq!(edges, [Some(1), Some(1), Some(5)]);
}

#[test]
fn list_metrics_page_step_uses_deterministic_fallback_for_unmeasured_rows() {
    let metrics = ListMetrics::default();
    metrics.set_viewport_height(200.0);
    metrics.set_row_height("a", 40.0);
    metrics.set_row_height("b", 90.0);
    let ids = ["a", "b", "c", "d", "e", "f"];
    let step = |ids: &[&str], current: usize| {
        metrics.page_step(PageRequest {
            ids,
            fallback_h: 50.0,
            current,
            direction: PageDirection::Forward,
        })
    };

    assert_eq!(
        [step(&ids, 0), step(&ids, 1), step(&ids, 2), step(&[], 0)],
        [Some(2), Some(1), Some(2), None]
    );
}

#[track_caller]
fn page_until(menu: &mut MenuPanel, key: Key, target: usize, label: &str) {
    let mut prev = menu.state().pinned_selected;
    for _ in 0..20 {
        menu.press(key.clone());
        settle(menu);
        let curr = menu.state().pinned_selected;
        match key {
            Key::PageDown => assert!(curr >= prev, "{label}: PageDown moved backward"),
            _ => assert!(curr <= prev, "{label}: PageUp moved forward"),
        }
        assert_pin_in_viewport(menu, curr, label);
        prev = curr;
        if curr == target {
            return;
        }
    }
    panic!("{label}: failed to reach {target} (ended at {prev})");
}

fn check_eighteen_pins_paging(size: (f32, f32), font_scale: f32, expect_above_416: bool) {
    let label = format!("18pins {}x{}@{font_scale}x", size.0, size.1);
    let snap = snapshot_with_pins(18, 18, font_scale);
    let mut menu = interactive_menu(&snap, size);
    let rt = menu.panel.cpu_runtime();
    assert!(
        rt.runtime().presented("startmenu-pinned-preview").is_none(),
        "{label}: duplicate preview strip must be removed"
    );
    let [_, _, _, vp_h] = presented(rt, PINNED_VIEWPORT_KEY);
    if expect_above_416 {
        assert!(
            vp_h > 416.0,
            "{label}: reclaiming preview strip should grow viewport above 416px (got {vp_h})"
        );
    }

    menu.press(Key::Tab);
    settle(&mut menu);
    assert_eq!(menu.state().pinned_selected, 0);

    let visible_rows = fully_visible_pin_count(&menu);
    assert!((2..18).contains(&visible_rows), "{label}: {visible_rows}");
    menu.press(Key::PageDown);
    settle(&mut menu);
    assert_eq!(menu.state().pinned_selected, visible_rows - 1, "{label}");
    assert_pin_in_viewport(&menu, visible_rows - 1, &label);
    assert_selected_a11y_visible(&mut menu, &label);

    page_until(&mut menu, Key::PageDown, 17, &label);
    menu.press(Key::PageDown);
    settle(&mut menu);
    assert_eq!(menu.state().pinned_selected, 17, "{label}: clamp at end");

    let visible_from_end = fully_visible_pin_count(&menu);
    menu.press(Key::PageUp);
    settle(&mut menu);
    let expected_up = 17 - visible_from_end.saturating_sub(1).max(1);
    assert_eq!(menu.state().pinned_selected, expected_up, "{label}");
    assert_pin_in_viewport(&menu, expected_up, &label);

    page_until(&mut menu, Key::PageUp, 0, &label);
    menu.press(Key::PageUp);
    settle(&mut menu);
    assert_eq!(menu.state().pinned_selected, 0, "{label}: clamp at start");
}

#[test]
fn eighteen_pins_page_by_visible_rows_with_overlap_and_clamp() {
    check_eighteen_pins_paging((1280.0, 720.0), 1.0, true);
    check_eighteen_pins_paging((960.0, 540.0), 1.5, false);
}

#[test]
fn newly_added_pin_is_revealed_on_return_from_search() {
    let snap = snapshot_with_pins(18, 20, 1.0);

    let mut menu = interactive_menu(&snap, (1280.0, 720.0));
    menu.type_text("Tool 19");
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-19", FRAME);
    settle(&mut menu);
    menu.press(Key::Escape);
    settle(&mut menu);
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert_pin_in_viewport(&menu, 18, "revealed after Escape from search");

    let mut menu = interactive_menu(&snap, (1280.0, 720.0));
    menu.press(Key::Tab);
    settle(&mut menu);
    menu.type_text("Tool 19");
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-19", FRAME);
    settle(&mut menu);
    menu.press(Key::Escape);
    settle(&mut menu);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_eq!(menu.state().pinned_selected, 18);
    assert_pin_in_viewport(&menu, 18, "selected and revealed when Pinned was active");

    let mut menu = interactive_menu(&snap, (1280.0, 720.0));
    menu.type_text("Tool 19");
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-19", FRAME);
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-19", FRAME);
    settle(&mut menu);
    menu.press(Key::Escape);
    settle(&mut menu);
    assert_eq!(menu.state().pinned_tiles.len(), 18);
    assert_pin_in_viewport(&menu, 0, "top pin stays visible after pin+unpin");

    let mut menu = interactive_menu(&snap, (640.0, 480.0));
    menu.type_text("Tool 19");
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-19", FRAME);
    settle(&mut menu);
    menu.press(Key::Escape);
    settle(&mut menu);
    menu.click("startmenu-pane-pinned", FRAME);
    settle(&mut menu);
    assert_eq!(menu.state().pinned_selected, 18);
    assert_pin_in_viewport(&menu, 18, "revealed in compact Pinned tab");
}

#[test]
fn ctrl_w_clearing_single_word_query_reveals_newly_added_pin() {
    let snap = snapshot_with_pins(18, 20, 1.0);
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };

    let mut menu = interactive_menu(&snap, (1280.0, 720.0));
    menu.type_text("tool-19");
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-19", FRAME);
    settle(&mut menu);
    menu.shortcut("w", ctrl);
    settle(&mut menu);
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert!(menu.state().query.text.is_empty());
    assert_pin_in_viewport(&menu, 18, "revealed after Ctrl+W clears single-word query");

    let mut menu = interactive_menu(&snap, (1280.0, 720.0));
    menu.press(Key::Tab);
    settle(&mut menu);
    menu.type_text("tool-19");
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-19", FRAME);
    settle(&mut menu);
    menu.shortcut("w", ctrl);
    settle(&mut menu);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_eq!(menu.state().pinned_selected, 18);
    assert_pin_in_viewport(
        &menu,
        18,
        "selected and revealed after Ctrl+W when Pinned was active",
    );
}

#[test]
fn non_tx_query_clear_preserves_pending_pin_reveal() {
    let snap = snapshot_with_pins(18, 20, 1.0);
    let mut menu = interactive_menu(&snap, (1280.0, 720.0));
    menu.type_text("19");
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-19", FRAME);
    settle(&mut menu);
    menu.panel.cpu_runtime_mut().update_state(|state, _| {
        let popped = (state.pop_query_char(), state.pop_query_char());
        assert_eq!(
            (popped, &state.mode, state.query.text.is_empty()),
            ((true, true), &ViewMode::Home, true)
        );
        true
    });
    menu.press(Key::Tab);
    settle(&mut menu);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_eq!(menu.state().pinned_selected, 18);
    assert_pin_in_viewport(&menu, 18, "preserved across non-tx query clear");
}

#[test]
fn empty_six_and_eighteen_pins_reach_last_item_across_widths_and_text_scales() {
    let widths = [
        (640.0, 480.0),
        (800.0, 600.0),
        (960.0, 540.0),
        (1024.0, 600.0),
        (1280.0, 720.0),
    ];
    for font_scale in [1.0_f32, 1.5_f32] {
        for size in widths {
            check_empty_pins(size, font_scale);
            for pin_count in [6, 18] {
                check_pin_list_navigation(size, font_scale, pin_count);
            }
        }
    }
}

fn check_empty_pins(size: (f32, f32), font_scale: f32) {
    let label = format!("empty {}x{}@{font_scale}x", size.0, size.1);
    let snap = snapshot_with_pins(0, 6, font_scale);
    let mut menu = interactive_menu(&snap, size);
    menu.press(Key::Tab);
    settle(&mut menu);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu, "{label}");
    for key in [Key::PageDown, Key::PageUp, Key::Down, Key::Up] {
        menu.press(key);
    }
    settle(&mut menu);
    assert!(menu.state().pinned_tiles.is_empty(), "{label}");
    assert_selected_a11y_visible(&mut menu, &label);
}

fn assert_arrow_navigation(menu: &mut MenuPanel, last_idx: usize, label: &str) {
    for _ in 0..last_idx {
        menu.press(Key::Down);
    }
    settle(menu);
    assert_eq!(menu.state().pinned_selected, last_idx, "{label} arrow down");
    assert_pin_in_viewport(menu, last_idx, &format!("{label} arrow down"));
    assert_selected_a11y_visible(menu, &format!("{label} arrow down"));

    for _ in 0..last_idx {
        menu.press(Key::Up);
    }
    settle(menu);
    assert_eq!(menu.state().pinned_selected, 0, "{label} arrow up");
    assert_pin_in_viewport(menu, 0, &format!("{label} arrow up"));
}

fn assert_wheel_navigation(menu: &mut MenuPanel, last_idx: usize, label: &str) {
    let [vp_x, vp_y, vp_w, vp_h] = presented(menu.panel.cpu_runtime(), PINNED_VIEWPORT_KEY);
    let cx = vp_x + vp_w * 0.5;
    let cy = vp_y + vp_h * 0.5;
    for _ in 0..20 {
        menu.panel
            .cpu_runtime_mut()
            .pointer_scroll(cx, cy, 0.0, -120.0);
        settle(menu);
    }
    assert_pin_in_viewport(menu, last_idx, &format!("{label} wheel down"));
    for _ in 0..20 {
        menu.panel
            .cpu_runtime_mut()
            .pointer_scroll(cx, cy, 0.0, 120.0);
        settle(menu);
    }
    assert_pin_in_viewport(menu, 0, &format!("{label} wheel up"));
}

fn check_pin_list_navigation(size: (f32, f32), font_scale: f32, pin_count: usize) {
    let label = format!("{pin_count}pins {}x{}@{font_scale}x", size.0, size.1);
    let last_idx = pin_count - 1;
    let snap = snapshot_with_pins(pin_count, pin_count, font_scale);
    let mut menu = interactive_menu(&snap, size);
    menu.press(Key::Tab);
    settle(&mut menu);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned, "{label}");

    assert_arrow_navigation(&mut menu, last_idx, &label);
    page_until(&mut menu, Key::PageDown, last_idx, &format!("{label} pgdn"));
    page_until(&mut menu, Key::PageUp, 0, &format!("{label} pgup"));
    assert_wheel_navigation(&mut menu, last_idx, &label);
}
