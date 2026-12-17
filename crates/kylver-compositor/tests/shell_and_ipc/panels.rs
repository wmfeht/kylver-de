// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn panel_z_order_hit_testing_and_local_pointer_coordinates() {
    let harness = Harness::start(Size::new(1280, 720));

    // Open a managed window on an untrusted client with wl_pointer bound.
    let mut app = App::untrusted(&harness, "untrusted registry roundtrip");
    app.bind_pointer();
    let window = app.open_window();
    app.wait(|u| u.last_configure_size.is_some());
    // Connect trusted shell and mount a Background panel behind the window AND an Overlay panel
    // at non-zero origin (300, 200) above the window.
    let mut shell = Shell::trusted(&harness, "trusted registry roundtrip");
    shell.bind_pointer();
    let manager = shell.manager();
    // Position pointer inside the managed window at (100, 100) BEFORE mounting the Background panel
    // so we prove neither `set_visible(1)` nor subsequent pointer motion inside the window lets
    // the Background panel steal focus from the managed window.
    harness.move_pointer(100.0, 100.0, "move pointer over managed window");
    app.wait(|u| u.pointer_entered_surface_ids.contains(&window.surface.id()));

    let (bg_surface, bg_panel) = mount_background(&shell, &manager);
    let overlay_surface = shell
        .state
        .bindings
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&shell.qh, ());
    let overlay_panel = manager.create_panel(
        &overlay_surface,
        None,
        PanelRole::Launcher,
        PanelLayer::Overlay,
        "launcher".to_owned(),
        &shell.qh,
        11,
    );
    overlay_panel.set_geometry(300, 200, 400, 300);
    overlay_panel.set_visible(1);
    shell.roundtrip().expect("flush panel geometry");

    // 1. Move pointer within the managed window at (150, 150) (inside both the Background panel
    //    and the managed window, outside Overlay). The managed window MUST win over Background!
    harness.move_pointer(150.0, 150.0, "move pointer inside managed window");
    app.roundtrip().expect("roundtrip untrusted after motion");
    shell
        .roundtrip()
        .expect("roundtrip shell after window hover");
    assert!(
        !shell
            .state
            .pointer_entered_surface_ids
            .contains(&bg_surface.id()),
        "Background panel behind managed window must not steal pointer focus"
    );

    // 2. Pointer at (345, 260) hits the Overlay panel at origin (300, 200) and must deliver exact
    //    surface-local coordinates (45.0, 60.0).
    harness.move_pointer(345.0, 260.0, "move pointer over overlay panel");
    shell.wait(|s| {
        s.pointer_enters.iter().any(|(id, sx, sy)| {
            *id == overlay_surface.id() && (*sx - 45.0).abs() < 1e-3 && (*sy - 60.0).abs() < 1e-3
        })
    });

    overlay_panel.destroy();
    bg_panel.destroy();
    overlay_surface.destroy();
    bg_surface.destroy();
    window.destroy();
    harness.handle.stop().expect("clean shutdown");
}

fn mount_background(
    shell: &Shell,
    manager: &KylverShellManagerV1,
) -> (wl_surface::WlSurface, KylverShellPanelV1) {
    let bg_surface = shell
        .state
        .bindings
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&shell.qh, ());
    let bg_panel = manager.create_panel(
        &bg_surface,
        None,
        PanelRole::Panel,
        PanelLayer::Background,
        "wallpaper".to_owned(),
        &shell.qh,
        10,
    );
    bg_panel.set_geometry(0, 0, 1280, 720);
    bg_panel.set_visible(1);
    (bg_surface, bg_panel)
}

struct PanelScene {
    shell: Shell,
    app: App,
    window: peer::Window,
    manager: KylverShellManagerV1,
    compositor: wl_compositor::WlCompositor,
    bar_surface: wl_surface::WlSurface,
    bar_panel: KylverShellPanelV1,
}

impl PanelScene {
    fn mount(harness: &Harness, tag: u32) -> Self {
        let mut app = App::untrusted(harness, "untrusted roundtrip");
        app.bind_pointer();
        app.bind_keyboard();
        let window = app.open_window();
        app.wait(|u| u.last_configure_size.is_some() && u.keyboard_focused);
        let mut shell = Shell::trusted(harness, "trusted roundtrip");
        shell.bind_pointer();
        let manager = shell.manager();
        let compositor = shell.compositor();
        let bar_surface = compositor.create_surface(&shell.qh, ());
        let bar_panel = manager.create_panel(
            &bar_surface,
            None,
            PanelRole::Bar,
            PanelLayer::Bar,
            "bar:HEADLESS-1".to_owned(),
            &shell.qh,
            tag,
        );
        bar_panel.set_geometry(0, 0, 1280, 32);
        bar_panel.set_exclusive_zone(Edge::Top, 32);
        bar_panel.set_visible(1);
        Self {
            shell,
            app,
            window,
            manager,
            compositor,
            bar_surface,
            bar_panel,
        }
    }

    fn click_through_to_app(&mut self, harness: &Harness) {
        // 3. Moving and clicking outside the toast cards reaches the underlying application window!
        harness.move_pointer(400.0, 360.0, "move pointer over app window");
        self.app
            .wait(|u| u.current_pointer_surface.as_ref() == Some(&self.window.surface.id()));
        self.shell.roundtrip().expect("check shell pointer idle");
        assert_eq!(
            self.shell.state.current_pointer_surface, None,
            "full-screen notification overlay must not steal pointer focus outside toast cards"
        );

        let clicks_before = self.app.state.pointer_button_count;
        harness.click("press over app window", "release over app window");
        self.app.wait(|u| u.pointer_button_count > clicks_before);
    }

    fn click_through_to_bar(&mut self, harness: &Harness) {
        // 4. Moving and clicking on the top bar reaches the bar surface through the toast overlay!
        harness.move_pointer(200.0, 16.0, "move pointer over bar");
        self.shell
            .wait(|s| s.current_pointer_surface.as_ref() == Some(&self.bar_surface.id()));
        self.shell.state.pointer_button_surfaces.clear();
        harness.click("press over bar", "release over bar");
        self.shell.wait(|s| !s.pointer_button_surfaces.is_empty());
        assert_eq!(
            self.shell.state.pointer_button_surfaces,
            vec![Some(self.bar_surface.id())],
            "clicking bar while toast is visible must deliver click to bar"
        );
    }

    fn click_first_card(&mut self, harness: &Harness, toast_surface: &wl_surface::WlSurface) {
        // 5. Moving into the 10px gap between stacked toast cards passes through to the app window!
        harness.move_pointer(950.0, 146.0, "move pointer into gap between toast cards");
        self.app
            .wait(|u| u.current_pointer_surface.as_ref() == Some(&self.window.surface.id()));

        // 6. Moving and clicking inside toast card 1 hits `notifications-toast`!
        harness.move_pointer(950.0, 90.0, "move pointer onto toast card 1");
        self.shell
            .wait(|s| s.current_pointer_surface.as_ref() == Some(&toast_surface.id()));
        self.shell.state.pointer_button_surfaces.clear();
        harness.click("press on toast card 1", "release on toast card 1");
        self.shell.wait(|s| !s.pointer_button_surfaces.is_empty());
        assert_eq!(
            self.shell.state.pointer_button_surfaces,
            vec![Some(toast_surface.id())],
            "clicking inside a toast card must hit notifications-toast"
        );
    }

    fn change_cards_under_pointer(&mut self, toast_surface: &wl_surface::WlSurface) {
        // 7. While the pointer stays stationary at `(950, 90)`, dismissing card 1 (shrinking the
        //    input region to card 2 only) immediately returns pointer focus to the app window!
        let card2_only = self.compositor.create_region(&self.shell.qh, ());
        card2_only.add(886, 152, 380, 90);
        toast_surface.set_input_region(Some(&card2_only));
        toast_surface.commit();
        card2_only.destroy();
        self.shell
            .roundtrip()
            .expect("commit shrunken toast input region");
        self.shell.wait(|s| s.current_pointer_surface.is_none());
        self.app
            .wait(|u| u.current_pointer_surface.as_ref() == Some(&self.window.surface.id()));

        // 8. Re-adding card 1 under the stationary cursor immediately returns focus to the toast!
        let card1_back = self.compositor.create_region(&self.shell.qh, ());
        card1_back.add(886, 52, 380, 90);
        toast_surface.set_input_region(Some(&card1_back));
        toast_surface.commit();
        card1_back.destroy();
        self.shell
            .wait(|s| s.current_pointer_surface.as_ref() == Some(&toast_surface.id()));
    }

    fn click_through_empty_panel(&mut self, harness: &Harness) {
        // 3. Clicking the app window and top bar passes through the empty-input-region `luau-panel`.
        harness.move_pointer(320.0, 320.0, "move over app window");
        self.app
            .wait(|u| u.current_pointer_surface.as_ref() == Some(&self.window.surface.id()));
        let clicks_before = self.app.state.pointer_button_count;
        harness.click("press on app window", "release on app window");
        self.app.wait(|u| u.pointer_button_count > clicks_before);

        harness.move_pointer(1200.0, 16.0, "move over tray chevron on top bar");
        self.shell
            .wait(|s| s.current_pointer_surface.as_ref() == Some(&self.bar_surface.id()));
        self.shell.state.pointer_button_surfaces.clear();
        harness.click("click bar", "release bar");
        self.shell.wait(|s| !s.pointer_button_surfaces.is_empty());
        assert_eq!(
            self.shell.state.pointer_button_surfaces,
            vec![Some(self.bar_surface.id())]
        );
    }

    fn activate_and_click_backdrop(
        &mut self,
        harness: &Harness,
        popup_surface: &wl_surface::WlSurface,
    ) {
        // 4. Open an active tray popup on `luau-panel`: restore full-surface input region (`None`)
        //    so clicking outside on the backdrop hits `luau-panel` and triggers dismissal.
        popup_surface.set_input_region(None);
        popup_surface.commit();
        self.shell
            .roundtrip()
            .expect("activate full-surface popup input region");

        self.shell.state.pointer_button_surfaces.clear();
        harness.move_pointer(200.0, 200.0, "move to popup backdrop");
        self.shell
            .wait(|s| s.current_pointer_surface.as_ref() == Some(&popup_surface.id()));
        harness.click("click popup backdrop", "release popup backdrop");
        self.shell.wait(|s| !s.pointer_button_surfaces.is_empty());
        assert_eq!(
            self.shell.state.pointer_button_surfaces,
            vec![Some(popup_surface.id())],
            "backdrop click on active tray popup must reach luau-panel for dismissal"
        );
    }

    fn dismiss_and_check_input(
        &mut self,
        harness: &Harness,
        popup_surface: &wl_surface::WlSurface,
        popup_panel: &KylverShellPanelV1,
    ) {
        // 5. Dismiss `luau-panel` (empty input region + set_visible(0)): pointer focus and clicks
        //    must immediately return to the underlying app window and top bar.
        let empty_after = self.compositor.create_region(&self.shell.qh, ());
        popup_surface.set_input_region(Some(&empty_after));
        popup_surface.commit();
        empty_after.destroy();
        popup_panel.set_visible(0);
        self.shell.roundtrip().expect("dismiss luau-panel");

        let clicks_after_dismiss = self.app.state.pointer_button_count;
        harness.move_pointer(205.0, 205.0, "move over window after popup dismiss");
        self.app
            .wait(|u| u.current_pointer_surface.as_ref() == Some(&self.window.surface.id()));
        harness.click(
            "click window after popup dismiss",
            "release window after popup dismiss",
        );
        self.app
            .wait(|u| u.pointer_button_count > clicks_after_dismiss);

        harness.move_pointer(1200.0, 16.0, "move over top bar after popup dismiss");
        self.shell
            .wait(|s| s.current_pointer_surface.as_ref() == Some(&self.bar_surface.id()));
    }

    fn destroy(&self, panel: &KylverShellPanelV1, surface: &wl_surface::WlSurface) {
        panel.destroy();
        self.bar_panel.destroy();
        surface.destroy();
        self.bar_surface.destroy();
        self.window.destroy();
    }
}

#[test]
fn notification_toast_input_region_passes_pointer_through_to_windows_and_bar() {
    let harness = Harness::start(Size::new(1280, 720));

    let mut scene = PanelScene::mount(&harness, 200);
    let toast_surface = scene.compositor.create_surface(&scene.shell.qh, ());
    let toast_panel = scene.manager.create_panel(
        &toast_surface,
        None,
        PanelRole::Notification,
        PanelLayer::Overlay,
        "notifications-toast".to_owned(),
        &scene.shell.qh,
        201,
    );
    toast_panel.set_geometry(0, 0, 1280, 720);
    toast_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    let cards = scene.compositor.create_region(&scene.shell.qh, ());
    cards.add(886, 52, 380, 90);
    cards.add(886, 152, 380, 90);
    toast_surface.set_input_region(Some(&cards));
    toast_surface.commit();
    cards.destroy();
    toast_panel.set_visible(1);
    scene.shell.roundtrip().expect("flush bar + toast setup");
    scene.click_through_to_app(&harness);
    scene.click_through_to_bar(&harness);
    scene.click_first_card(&harness, &toast_surface);
    scene.change_cards_under_pointer(&toast_surface);
    scene.destroy(&toast_panel, &toast_surface);
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn luau_panel_empty_input_region_passes_clicks_and_dismiss_restores_window_and_bar_input() {
    let harness = Harness::start(Size::new(1280, 720));

    let mut scene = PanelScene::mount(&harness, 210);
    let popup_surface = scene.compositor.create_surface(&scene.shell.qh, ());
    let popup_panel = scene.manager.create_panel(
        &popup_surface,
        None,
        PanelRole::Panel,
        PanelLayer::Top,
        "luau-panel".to_owned(),
        &scene.shell.qh,
        211,
    );
    popup_panel.set_geometry(0, 0, 1280, 720);
    popup_panel.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    let empty_region = scene.compositor.create_region(&scene.shell.qh, ());
    popup_surface.set_input_region(Some(&empty_region));
    popup_surface.commit();
    empty_region.destroy();
    // Even if `luau-panel` is momentarily visible with an empty input region, it must NOT block
    // clicks to the underlying app window or top bar.
    popup_panel.set_visible(1);
    scene
        .shell
        .roundtrip()
        .expect("flush bar + click-through luau-panel setup");
    scene.click_through_empty_panel(&harness);
    scene.activate_and_click_backdrop(&harness, &popup_surface);
    scene.dismiss_and_check_input(&harness, &popup_surface, &popup_panel);
    scene.destroy(&popup_panel, &popup_surface);
    harness.handle.stop().expect("clean shutdown");
}
