// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_protocol::wayland::client::kylver_shell_manager_v1::PanelLayer as ClientLayer;

use super::stash_hover::{PanelSpec, mount_panel};
use super::*;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

struct StationaryScene {
    display: Display<KylverState>,
    state: KylverState,
    terminal: WindowId,
    layout_win: WindowId,
    music: WindowId,
    selected: WindowId,
}

impl StationaryScene {
    fn with_state(display: Display<KylverState>, mut state: KylverState) -> Self {
        state.dispatch(Action::SetTopInset(32));
        let terminal = add_window(&mut state, "foot", "Terminal");
        let selected = add_window(&mut state, "editor", "Editor");
        state.dispatch(Action::SwitchWorkspace(2));
        let layout_win = add_window(&mut state, "docs", "Overview layout");
        let _ws2_extra = add_window(&mut state, "notes", "Notes");
        state.dispatch(Action::SwitchWorkspace(1));
        let music = add_window(&mut state, "music", "Music queue");
        state.dispatch(Action::StashWindow(music));
        state.dispatch(Action::OpenOverview);
        state.dispatch(Action::OverviewSelectWindow(selected));
        let mut scene = Self {
            display,
            state,
            terminal,
            layout_win,
            music,
            selected,
        };
        scene.settle_frames();
        scene
    }

    fn new(name: &str) -> Self {
        let (display, state) = test_state(name, Size::new(1280, 720));
        Self::with_state(display, state)
    }

    fn reduced_motion(name: &str) -> Self {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let theme_path = tmp.path().join("theme.toml");
        std::fs::write(&theme_path, "[motion]\nanimations_enabled = false\n")
            .expect("write reduced-motion theme");
        let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));
        let display: Display<KylverState> = Display::new().expect("display");
        let state = KylverState::new_with_theme_store(
            display.handle(),
            name.to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
            theme_store,
        )
        .expect("reduced-motion state");
        Self::with_state(display, state)
    }

    fn settle_frames(&mut self) -> (Vec<Option<OverviewItemId>>, bool) {
        let mut seen = Vec::new();
        let mut now = self.state.last_tick;
        let expected_sel = self.state.core.overview().selected_item.clone();
        let mut saw_empty = false;
        for _ in 0..160 {
            now += Duration::from_millis(16);
            let animating = self.state.tick_animations_at(now);
            let hover = self.state.core.overview().hovered_item.clone();
            let hit = self.state.overview_item_at(
                self.state.pointer_location.x as f32,
                self.state.pointer_location.y as f32,
            );
            assert_eq!(
                hover, hit,
                "stored hover must match live click hit-test every frame"
            );
            assert_eq!(
                self.state.core.overview().selected_item,
                expected_sel,
                "hover refresh must leave keyboard selection alone"
            );
            if hover.is_none() {
                saw_empty = true;
            }
            if seen.last() != Some(&hover) {
                seen.push(hover);
            }
            if !animating {
                break;
            }
        }
        (seen, saw_empty)
    }

    fn hover_window(&mut self, win: WindowId) -> (f32, f32) {
        let (cx, cy) = card_preview_center(&self.state, win);
        self.state.handle_overview_pointer_motion(
            Point::from((f64::from(cx), f64::from(cy))),
            Point::from((0.0, 0.0)),
            10,
        );
        assert_eq!(
            self.state.core.overview().hovered_item,
            Some(OverviewItemId::Window(win))
        );
        assert_eq!(
            self.state.core.overview().selected_item,
            Some(OverviewItemId::Window(self.selected))
        );
        (cx, cy)
    }

    fn assert_hover_matches_click_target(&self, px: f32, py: f32) {
        let expected = self.state.overview_item_at(px, py);
        assert_eq!(self.state.core.overview().hovered_item, expected);
        assert_eq!(
            self.state.core.overview().selected_item,
            Some(OverviewItemId::Window(self.selected))
        );
    }
}

fn card_preview_center(state: &KylverState, win: WindowId) -> (f32, f32) {
    let (sx, sy) = state.reconciler.overview_scroll_offset();
    let card = state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| c.window_id() == Some(win))
        .expect("card exists");
    let vis = card.visual_rect;
    (vis.x - sx + vis.width * 0.5, vis.y - sy + vis.height * 0.5)
}

#[test]
fn stationary_pointer_refreshes_hover_through_scroll_frames_and_matches_clicks() {
    let mut scene = StationaryScene::new("kylver-ov-stationary-scroll");
    let (px, py) = scene.hover_window(scene.terminal);
    let mut visited_cards = vec![OverviewItemId::Window(scene.terminal)];
    let mut ever_cleared = false;

    for _ in 0..2 {
        scene.state.dispatch(Action::OverviewScrollY(407.0));
        let (seen, saw_empty) = scene.settle_frames();
        ever_cleared |= saw_empty;
        for item in seen.into_iter().flatten() {
            if !visited_cards.contains(&item) {
                visited_cards.push(item);
            }
        }
        scene.assert_hover_matches_click_target(px, py);
    }

    assert!(
        ever_cleared,
        "hover must clear while scrolling across empty space"
    );
    assert!(
        visited_cards.contains(&OverviewItemId::Window(scene.layout_win)),
        "expected stationary pointer to transition onto workspace 2 card, saw {visited_cards:?}"
    );
    assert!(
        visited_cards.contains(&OverviewItemId::Window(scene.music)),
        "expected stationary pointer to transition onto stashed card, saw {visited_cards:?}"
    );

    let expected_win = scene
        .state
        .overview_item_at(px, py)
        .and_then(|item| item.window_id())
        .expect("settled pointer sits on a card");
    assert_eq!(
        scene.state.core.overview().hovered_item,
        Some(OverviewItemId::Window(expected_win))
    );
    scene
        .state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 50);
    scene
        .state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 51);
    assert!(!scene.state.core.is_overview_active());
    assert_eq!(scene.state.core.focused_window(), Some(expected_win));
}

#[test]
fn reduced_motion_scroll_and_pan_drag_refresh_hover_without_changing_selection() {
    let mut reduced = StationaryScene::reduced_motion("kylver-ov-stationary-reduced");
    let (rpx, rpy) = reduced.hover_window(reduced.terminal);
    reduced.state.dispatch(Action::OverviewScrollY(407.0));
    reduced.assert_hover_matches_click_target(rpx, rpy);
    assert_eq!(
        reduced.state.core.overview().hovered_item,
        Some(OverviewItemId::Window(reduced.layout_win))
    );

    let mut scene = StationaryScene::new("kylver-ov-stationary-drag");
    let (px, py) = scene.hover_window(scene.terminal);
    scene
        .state
        .apply_pointer_button(BTN_RIGHT, ButtonState::Pressed, 20);
    assert!(scene.state.overview_pan_drag);
    scene.state.handle_overview_pointer_motion(
        Point::from((f64::from(px), f64::from(py))),
        Point::from((0.0, -407.0)),
        25,
    );
    let (seen, _) = scene.settle_frames();
    assert!(
        seen.contains(&Some(OverviewItemId::Window(scene.layout_win)))
            || scene.state.core.overview().hovered_item
                == Some(OverviewItemId::Window(scene.layout_win)),
        "pan drag must update hover onto scrolled card, saw {seen:?}"
    );
    scene
        .state
        .apply_pointer_button(BTN_RIGHT, ButtonState::Released, 30);
    assert!(!scene.state.overview_pan_drag);
    scene.assert_hover_matches_click_target(px, py);
}

#[test]
fn stationary_pointer_refreshes_hover_after_filtering_and_empty_results() {
    let mut scene = StationaryScene::new("kylver-ov-stationary-filter");
    let (px, py) = scene.hover_window(scene.terminal);

    scene
        .state
        .dispatch(Action::OverviewSetFilter("music".to_owned()));
    let _ = scene.settle_frames();
    assert_eq!(
        scene.state.core.overview().hovered_item,
        scene.state.overview_item_at(px, py)
    );
    assert_eq!(
        scene.state.core.overview().hovered_item,
        None,
        "hover must clear when filtering leaves empty space under the stationary pointer"
    );

    scene
        .state
        .dispatch(Action::OverviewSetFilter("zzzz-no-match".to_owned()));
    let _ = scene.settle_frames();
    assert_eq!(scene.state.core.overview().hovered_item, None);

    scene.state.dispatch(Action::OverviewFilterClear);
    let _ = scene.settle_frames();
    scene.assert_hover_matches_click_target(px, py);
    assert_eq!(
        scene.state.core.overview().hovered_item,
        Some(OverviewItemId::Window(scene.terminal))
    );

    scene.state.dispatch(Action::OverviewToggleStashFilter);
    let _ = scene.settle_frames();
    assert_eq!(
        scene.state.core.overview().hovered_item,
        scene.state.overview_item_at(px, py)
    );
}

fn panel_hit_at(state: &KylverState, px: f32, py: f32) -> bool {
    state
        .shell_panel_under_point_in_layers(Point::from((f64::from(px), f64::from(py))), 0, 4)
        .is_some()
}

#[test]
fn panel_appearing_moving_and_becoming_click_through_updates_overview_hover() {
    let mut scene = StationaryScene::new("kylver-ov-stationary-panel");
    let (px, py) = scene.hover_window(scene.terminal);
    let selected_before = scene.state.core.overview().selected_item.clone();
    let expected_term = Some(OverviewItemId::Window(scene.terminal));
    let mut overlay = mount_panel(
        &mut scene.display,
        &mut scene.state,
        PanelSpec {
            layer: ClientLayer::Overlay,
            key: "ov-blocker",
            geometry: (px as i32 - 60, py as i32 - 60, 120, 120),
            visible: false,
        },
    );
    assert_eq!(scene.state.core.overview().hovered_item, expected_term);

    let (surface, panel) = overlay._panel.as_ref().expect("overlay panel").clone();
    panel.set_visible(1);
    surface.commit();
    overlay.pump(&mut scene.display, &mut scene.state);
    assert!(panel_hit_at(&scene.state, px, py));
    assert_eq!(scene.state.core.overview().hovered_item, None);
    assert_eq!(scene.state.core.overview().selected_item, selected_before);

    let qh = overlay.queue.handle();
    let empty_region = overlay
        .data
        .compositor
        .as_ref()
        .expect("compositor")
        .create_region(&qh, ());
    surface.set_input_region(Some(&empty_region));
    surface.commit();
    overlay.pump(&mut scene.display, &mut scene.state);
    assert!(!panel_hit_at(&scene.state, px, py));
    assert_eq!(scene.state.core.overview().hovered_item, expected_term);

    surface.set_input_region(None);
    surface.commit();
    overlay.pump(&mut scene.display, &mut scene.state);
    assert_eq!(scene.state.core.overview().hovered_item, None);

    panel.set_geometry(900, 500, 120, 120);
    surface.commit();
    overlay.pump(&mut scene.display, &mut scene.state);
    assert_eq!(scene.state.core.overview().hovered_item, expected_term);

    panel.set_geometry(px as i32 - 60, py as i32 - 60, 120, 120);
    surface.commit();
    overlay.pump(&mut scene.display, &mut scene.state);
    assert_eq!(scene.state.core.overview().hovered_item, None);
    assert_eq!(scene.state.core.overview().selected_item, selected_before);
}
