// SPDX-License-Identifier: MIT

use kylver_core::OverviewCardGeometry;

use super::*;

const BTN_LEFT: u32 = 0x110;
const BTN_MIDDLE: u32 = 0x112;

struct MarginScene {
    _display: Display<KylverState>,
    state: KylverState,
    _client: DesktopClient,
    shell: DesktopShell,
    _windows: Vec<ClientWindow>,
}

impl MarginScene {
    fn new(name: &str, output_size: Size) -> Self {
        let (_display, mut state, _client) = desktop(name, output_size);
        let shell = _client.shell(6, 6);
        state.dispatch(Action::SetTopInset(32));
        Self {
            _display,
            state,
            _client,
            shell,
            _windows: Vec::new(),
        }
    }

    fn map_sized(&mut self, app: &str, title: &str, size: (f32, f32)) -> WindowId {
        let win = self.shell.window();
        let id = self._client.map(&mut self._display, &mut self.state, &win);
        self.state.dispatch(Action::WindowMetadataChanged {
            id,
            app_id: app.to_owned(),
            title: title.to_owned(),
        });
        self.state.dispatch(Action::SetFloatingRect {
            id,
            rect: Rect::new(0.0, 32.0, size.0, size.1),
        });
        self._windows.push(win);
        id
    }

    fn settle_scroll(&mut self) {
        for _ in 0..120 {
            let _ = self
                .state
                .reconciler
                .reconcile_with_animations(&self.state.core, 0.016, true);
            let (sx, sy) = self.state.reconciler.overview_scroll_offset();
            let ov = self.state.core.overview();
            if (sx - ov.camera_x).abs() <= 0.5 && (sy - ov.camera_y).abs() <= 0.5 {
                break;
            }
        }
    }

    fn step_mid_scroll(&mut self, dx: f64, dy: f64) {
        let prev = self.state.reconciler.overview_scroll_offset();
        self.state.handle_overview_scroll_axis(dx, dy);
        let _ = self
            .state
            .reconciler
            .reconcile_with_animations(&self.state.core, 0.016, true);
        let _ = self
            .state
            .reconciler
            .reconcile_with_animations(&self.state.core, 0.016, true);
        let now = self.state.reconciler.overview_scroll_offset();
        assert!(
            (now.0 - prev.0).abs() > 1.0 || (now.1 - prev.1).abs() > 1.0,
            "expected live scroll offset to move ({prev:?} -> {now:?})"
        );
    }
}

fn card_for(state: &KylverState, item: &OverviewItemId) -> OverviewCardGeometry {
    state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| &c.item == item)
        .expect("overview card present")
        .clone()
}

fn rect_center(rect: Rect) -> (f32, f32) {
    (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
}

fn screen_four_margins(
    card: &OverviewCardGeometry,
    scroll: (f32, f32),
) -> [(&'static str, f32, f32); 4] {
    let (sx, sy) = scroll;
    let cell = card.cell_rect;
    let vis = card.visual_rect;
    let (vis_cx, vis_cy) = rect_center(vis);
    [
        ("top", vis_cx - sx, (cell.y + vis.y) * 0.5 - sy),
        (
            "bottom",
            vis_cx - sx,
            (vis.y + vis.height + cell.y + cell.height) * 0.5 - sy,
        ),
        ("left", (cell.x + vis.x) * 0.5 - sx, vis_cy - sy),
        (
            "right",
            (vis.x + vis.width + cell.x + cell.width) * 0.5 - sx,
            vis_cy - sy,
        ),
    ]
}

fn assert_window_margins_ignored(
    state: &mut KylverState,
    id: WindowId,
    require_targets_visible: bool,
) {
    let item = OverviewItemId::Window(id);
    let card = card_for(state, &item);
    let scroll = state.reconciler.overview_scroll_offset();
    for (side, px, py) in screen_four_margins(&card, scroll) {
        let cx = px + scroll.0;
        let cy = py + scroll.1;
        assert!(card.cell_rect.contains(cx, cy), "{side} inside cell");
        assert!(!card.visual_rect.contains(cx, cy), "{side} outside visual");
        assert!(!card.label_rect.contains(cx, cy), "{side} outside label");
        assert_eq!(state.overview_item_at(px, py), None, "{id:?} {side} item");
        assert_eq!(
            state.overview_window_at(px, py),
            None,
            "{id:?} {side} window"
        );
        state.handle_overview_pointer_motion(
            Point::from((f64::from(px), f64::from(py))),
            Point::from((0.0, 0.0)),
            100,
        );
        assert_eq!(state.core.overview().hovered_item, None);
        state.pointer_location = Point::from((f64::from(px), f64::from(py)));
        state.apply_pointer_button(BTN_MIDDLE, ButtonState::Pressed, 110);
        state.apply_pointer_button(BTN_MIDDLE, ButtonState::Released, 111);
        assert!(
            state.recent_overview_close_requests.is_empty(),
            "{id:?} {side} margin must not request close"
        );
    }

    for (rect, label) in [(card.visual_rect, "preview"), (card.label_rect, "label")] {
        let (rx, ry) = rect_center(rect);
        let screen_y = ry - scroll.1;
        let in_vp = (32.0..720.0).contains(&screen_y);
        if require_targets_visible {
            assert!(in_vp, "{id:?} {label} must be visible in viewport");
        }
        if in_vp {
            assert_eq!(
                state.overview_item_at(rx - scroll.0, screen_y),
                Some(item.clone()),
                "{id:?} {label} must hit"
            );
        }
    }
}

fn assert_left_click_confirms(state: &mut KylverState, id: WindowId, use_label: bool) {
    let item = OverviewItemId::Window(id);
    let card = card_for(state, &item);
    let (sx, sy) = state.reconciler.overview_scroll_offset();
    let target = if use_label {
        card.label_rect
    } else {
        card.visual_rect
    };
    let (cx, cy) = rect_center(target);
    state.pointer_location = Point::from((f64::from(cx - sx), f64::from(cy - sy)));
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 200);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Released, 201);
    assert!(!state.core.is_overview_active());
    assert_eq!(state.core.focused_window(), Some(id));
}

#[test]
fn overview_blank_margins_never_close_or_activate_at_rest_or_mid_scroll() {
    let mut scene = MarginScene::new("kylver-overview-margins-window", Size::new(1280, 720));
    let landscape = scene.map_sized("docs", "Documentation", (1280.0, 720.0));
    let portrait = scene.map_sized("tool", "Portrait Tool", (600.0, 1080.0));
    let stashed_land = scene.map_sized("music", "Music Queue", (1280.0, 720.0));
    let stashed_port = scene.map_sized("notes", "Quick Notes", (600.0, 1080.0));
    scene.state.dispatch(Action::StashWindow(stashed_land));
    scene.state.dispatch(Action::StashWindow(stashed_port));

    scene.state.dispatch(Action::OpenOverview);
    scene.settle_scroll();
    for id in [landscape, portrait] {
        assert_window_margins_ignored(&mut scene.state, id, true);
    }

    scene.step_mid_scroll(0.0, 160.0);
    for id in [landscape, portrait, stashed_land, stashed_port] {
        assert_window_margins_ignored(&mut scene.state, id, false);
    }

    scene.state.dispatch(Action::OverviewJumpSection(1));
    scene.settle_scroll();
    for id in [stashed_land, stashed_port] {
        assert_window_margins_ignored(&mut scene.state, id, true);
    }

    scene.step_mid_scroll(0.0, -60.0);
    for id in [stashed_land, stashed_port] {
        assert_window_margins_ignored(&mut scene.state, id, true);
    }

    let first_card = card_for(&scene.state, &OverviewItemId::Window(stashed_land));
    let scroll = scene.state.reconciler.overview_scroll_offset();
    let (_, mx, my) = screen_four_margins(&first_card, scroll)[0];
    scene.state.pointer_location = Point::from((f64::from(mx), f64::from(my)));
    scene
        .state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 150);
    scene
        .state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 151);
    assert!(!scene.state.core.is_overview_active());
    assert_eq!(scene.state.core.focused_window(), Some(portrait));

    scene.state.dispatch(Action::OpenOverview);
    scene.settle_scroll();
    assert_left_click_confirms(&mut scene.state, landscape, false);

    scene.state.dispatch(Action::OpenOverview);
    scene.settle_scroll();
    assert_left_click_confirms(&mut scene.state, portrait, true);
}

#[test]
fn overview_ghost_launch_card_preserves_full_visible_cell_target() {
    let mut scene = MarginScene::new("kylver-overview-margins-ghost", Size::new(960, 720));
    let _win = scene.map_sized("docs", "Documentation", (1280.0, 720.0));
    scene.state.dispatch(Action::SyncAppCatalog(vec![
        kylver_core::AppCatalogEntry {
            desktop_id: "gimp".to_owned(),
            name: "GIMP".to_owned(),
            exec_basename: "gimp".to_owned(),
            ..kylver_core::AppCatalogEntry::default()
        },
        kylver_core::AppCatalogEntry {
            desktop_id: "gimp-beta".to_owned(),
            name: "GIMP Beta".to_owned(),
            exec_basename: "gimp-beta".to_owned(),
            ..kylver_core::AppCatalogEntry::default()
        },
        kylver_core::AppCatalogEntry {
            desktop_id: "gimp-dev".to_owned(),
            name: "GIMP Dev".to_owned(),
            exec_basename: "gimp-dev".to_owned(),
            ..kylver_core::AppCatalogEntry::default()
        },
        kylver_core::AppCatalogEntry {
            desktop_id: "gimp-alt".to_owned(),
            name: "GIMP Alt".to_owned(),
            exec_basename: "gimp-alt".to_owned(),
            ..kylver_core::AppCatalogEntry::default()
        },
    ]));
    scene.state.dispatch(Action::OpenOverview);
    scene
        .state
        .dispatch(Action::OverviewSetFilter("gimp".to_owned()));
    scene.settle_scroll();

    let ghost_item = OverviewItemId::GhostApp("gimp".to_owned());
    let check_ghost = |state: &mut KylverState| {
        let card = card_for(state, &ghost_item);
        let scroll = state.reconciler.overview_scroll_offset();
        for (side, px, py) in screen_four_margins(&card, scroll) {
            assert_eq!(
                state.overview_item_at(px, py),
                Some(ghost_item.clone()),
                "ghost {side} margin must stay interactive"
            );
            state.pointer_location = Point::from((f64::from(px), f64::from(py)));
            state.apply_pointer_button(BTN_MIDDLE, ButtonState::Pressed, 120);
            state.apply_pointer_button(BTN_MIDDLE, ButtonState::Released, 121);
            assert!(state.recent_overview_close_requests.is_empty());
        }
    };
    check_ghost(&mut scene.state);
    scene.step_mid_scroll(120.0, 0.0);
    check_ghost(&mut scene.state);
}
