// SPDX-License-Identifier: MIT

use super::*;
use crate::start_menu::state::{
    ListMetrics, PageDirection, PageQuery, PageRequest, visible_page_step,
};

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

#[test]
fn shelf_caps_display_at_ten_slots_and_preserves_overflow_pins() {
    let snap = snapshot_with_pins(18, 18, 1.0);
    let menu = interactive_menu(&snap, (1280.0, 720.0));
    assert_eq!(menu.state().launcher.pins.ids().len(), 18);
    assert_eq!(menu.state().pinned_tiles.len(), MAX_SHELF_SLOTS);
    assert_eq!(menu.state().pinned_tiles[9].shortcut, Some("0"));
    assert!(menu.state().is_pin_shelf_full());
    let [_, _, _, panel_h] = presented(menu.panel.cpu_runtime(), "startmenu-panel");
    assert!((panel_h - SHELF_TWO_ROW_HEIGHT).abs() <= 1.0);
}

#[test]
fn newly_added_pin_within_capacity_appears_on_shelf_after_search() {
    let snap = snapshot_with_pins(6, 10, 1.0);
    let mut menu = interactive_menu(&snap, (1280.0, 720.0));
    menu.type_text("Tool 9");
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-9", FRAME);
    settle(&mut menu);
    menu.press(Key::Escape);
    settle(&mut menu);
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert_eq!(menu.state().pinned_tiles.len(), 7);
    assert!(
        menu.state()
            .pinned_tiles
            .iter()
            .any(|t| t.item_id == "apps.tool-9")
    );
}

#[test]
fn full_shelf_rejects_eleventh_pin_without_evicting() {
    let snap = snapshot_with_pins(10, 12, 1.0);
    let mut menu = interactive_menu(&snap, (1280.0, 720.0));
    let before: Vec<String> = menu
        .state()
        .pinned_tiles
        .iter()
        .map(|t| t.item_id.clone())
        .collect();
    menu.type_text("Tool 11");
    settle(&mut menu);
    menu.click("startmenu-row-pin-action-apps.tool-11", FRAME);
    settle(&mut menu);
    let after: Vec<String> = menu
        .state()
        .pinned_tiles
        .iter()
        .map(|t| t.item_id.clone())
        .collect();
    assert_eq!(after, before);
    assert!(
        menu.state()
            .status_hint
            .as_deref()
            .is_some_and(|h| h.contains("full"))
    );
}
