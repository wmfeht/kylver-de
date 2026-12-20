// SPDX-License-Identifier: MIT

use super::*;

use kylver_protocol::ipc::OverviewAction;

struct Capture {
    panel: KylverShellPanelV1,
    surface: wl_surface::WlSurface,
}

impl Capture {
    fn hidden(
        shell: &Shell,
        manager: &KylverShellManagerV1,
        compositor: &wl_compositor::WlCompositor,
        tag: u32,
    ) -> Self {
        let capture_surface = compositor.create_surface(&shell.qh, ());
        let capture_panel = manager.create_panel(
            &capture_surface,
            None,
            PanelRole::Modal,
            PanelLayer::Overlay,
            "capture-overlay".to_owned(),
            &shell.qh,
            tag,
        );
        capture_panel.set_geometry(0, 0, 1280, 720);
        capture_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
        capture_panel.set_visible(0);
        Self {
            panel: capture_panel,
            surface: capture_surface,
        }
    }

    fn take_launcher_focus(&self, harness: &Harness, shell: &mut Shell) {
        // 2. Show `capture-overlay` WITHOUT hiding `launcher`: keyboard + pointer focus MUST move to
        //    `capture-overlay`, and clicking at (500, 320) MUST hit `capture-overlay`, NOT `launcher`.
        self.panel
            .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        self.panel.set_visible(1);
        shell.wait(|s| {
            s.current_keyboard_surface.as_ref() == Some(&self.surface.id())
                && s.current_pointer_surface.as_ref() == Some(&self.surface.id())
        });

        shell.state.pointer_button_surfaces.clear();
        harness.click(
            "press left button on capture-overlay",
            "release left button on capture-overlay",
        );
        shell.wait(|s| !s.pointer_button_surfaces.is_empty());
        assert_eq!(
            shell.state.pointer_button_surfaces,
            vec![Some(self.surface.id())],
            "pointer clicks must target capture-overlay, never passing through to launcher"
        );
    }

    fn open_over_overview(&self, harness: &Harness, shell: &mut Shell, sock: &Path) {
        // -------------------------------------------------------------------------
        // Part 1: Global Overview is active.
        // -------------------------------------------------------------------------
        let resp = send_request(
            sock,
            &ControlRequest::Overview {
                action: OverviewAction::Open,
            },
        )
        .expect("open overview via IPC");
        assert!(matches!(resp, ControlResponse::Ok { .. }));
        shell.wait(|s| {
            s.snapshots
                .last()
                .is_some_and(|snap| snap.overview.is_some())
        });

        // Pressing hardware `Print` (evdev 99) while Overview is active MUST dispatch
        // `OpenCaptureOverlay` (not get swallowed by Overview).
        shell.state.capture_commands.clear();
        harness
            .handle
            .send_key(99, true)
            .expect("press Print in overview");
        harness
            .handle
            .send_key(99, false)
            .expect("release Print in overview");
        shell.wait(|s| {
            s.capture_commands
                .iter()
                .any(|(action, _)| action == "overlay")
        });

        // Show `capture-overlay` while Overview remains open underneath.
        self.panel
            .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        self.panel.set_visible(1);
        shell.wait(|s| s.current_keyboard_surface.as_ref() == Some(&self.surface.id()));
    }

    fn check_overview_keys(harness: &Harness, shell: &mut Shell, sock: &Path) {
        // Pressing `Escape` (evdev 1) and `Enter` (evdev 28) while `capture-overlay` is visible over
        // Overview MUST reach `capture-overlay` rather than closing or confirming Overview!
        shell.state.keyboard_pressed_keys.clear();
        harness
            .handle
            .send_key(1, true)
            .expect("press Escape on capture-overlay");
        harness
            .handle
            .send_key(1, false)
            .expect("release Escape on capture-overlay");
        harness
            .handle
            .send_key(28, true)
            .expect("press Enter on capture-overlay");
        harness
            .handle
            .send_key(28, false)
            .expect("release Enter on capture-overlay");
        shell.wait(|s| {
            s.keyboard_pressed_keys.contains(&1) && s.keyboard_pressed_keys.contains(&28)
        });

        // Verify Overview is STILL active underneath (not closed by Escape/Enter).
        let status_resp = send_request(sock, &ControlRequest::Status).expect("status in overview");
        let ControlResponse::Ok {
            data: Some(status_val),
            ..
        } = status_resp
        else {
            panic!("unexpected status response: {status_resp:?}");
        };
        let snapshot: CompositorSnapshot =
            serde_json::from_value(status_val).expect("parse CompositorSnapshot");
        assert!(
            snapshot.overview.is_some(),
            "Escape/Enter on capture-overlay must not close Overview underneath"
        );
    }

    fn click_then_close_overview(&self, harness: &Harness, shell: &mut Shell, sock: &Path) {
        // Pointer clicks on `capture-overlay` over Overview must hit `capture-overlay` without
        // closing Overview.
        shell.state.pointer_button_surfaces.clear();
        harness.move_pointer(320.0, 240.0, "move pointer on capture-overlay");
        harness.click(
            "click capture-overlay over overview",
            "release capture-overlay over overview",
        );
        shell.wait(|s| !s.pointer_button_surfaces.is_empty());
        assert_eq!(
            shell.state.pointer_button_surfaces,
            vec![Some(self.surface.id())]
        );

        // Hide `capture-overlay` and close Overview before Part 2.
        self.panel
            .set_keyboard_interactivity(KeyboardInteractivity::None);
        self.panel.set_visible(0);
        shell.roundtrip().expect("hide capture-overlay");
        let _ = send_request(
            sock,
            &ControlRequest::Overview {
                action: OverviewAction::Close { confirm: false },
            },
        )
        .expect("close overview");
        shell.wait(|s| {
            s.snapshots
                .last()
                .is_some_and(|snap| snap.overview.is_none())
        });
    }

    fn preempt_grab(&self, harness: &Harness, shell: &mut Shell, app: &mut App) {
        // Show `capture-overlay` while the `xdg_popup` holds both pointer and keyboard grabs.
        // The compositor must release the popup grab cleanly (`PopupDone`), move both keyboard and
        // pointer focus to `capture-overlay`, and deliver the VERY FIRST click directly to
        // `capture-overlay`!
        self.panel
            .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        self.panel.set_visible(1);
        shell.conn.flush().expect("flush capture-overlay show");
        app.wait(|u| u.popup_done_count > 0);
        shell.wait(|s| {
            s.current_keyboard_surface.as_ref() == Some(&self.surface.id())
                && s.current_pointer_surface.as_ref() == Some(&self.surface.id())
        });

        shell.state.pointer_button_surfaces.clear();
        harness.move_pointer(
            520.0,
            360.0,
            "move pointer on capture-overlay after popup grab release",
        );
        harness.click(
            "first click on capture-overlay after popup grab release",
            "release first click on capture-overlay",
        );
        shell.wait(|s| !s.pointer_button_surfaces.is_empty());
        assert_eq!(
            shell.state.pointer_button_surfaces,
            vec![Some(self.surface.id())],
            "very first click on capture-overlay must be delivered after preempting xdg_popup grab"
        );
    }
}

#[test]
fn capture_overlay_focus_and_pointer_above_open_start_menu() {
    let harness = Harness::start(Size::new(1280, 720));

    // Open a managed window so we can also verify clean focus restoration once all panels close.
    let mut app = App::untrusted(&harness, "untrusted roundtrip");
    app.bind_keyboard();
    let window = app.open_window();
    app.wait(|u| u.last_configure_size.is_some() && u.keyboard_focused);
    let mut shell = Shell::trusted(&harness, "trusted roundtrip");
    shell.bind_pointer();
    shell.bind_keyboard();
    let manager = shell.manager();
    let compositor = shell.compositor();
    // Create `capture-overlay` BEFORE `launcher` so `launcher` gets a higher PanelId.
    let capture = Capture::hidden(&shell, &manager, &compositor, 100);
    let launcher_surface = compositor.create_surface(&shell.qh, ());
    let launcher_panel = manager.create_panel(
        &launcher_surface,
        None,
        PanelRole::Launcher,
        PanelLayer::Overlay,
        "launcher".to_owned(),
        &shell.qh,
        101,
    );
    launcher_panel.set_geometry(0, 0, 1280, 720);
    launcher_panel.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    launcher_panel.set_visible(1);
    shell.roundtrip().expect("flush initial panel setup");

    // 1. Start Menu is open and owns exclusive keyboard + pointer focus.
    harness.move_pointer(500.0, 320.0, "move pointer over launcher");
    shell.wait(|s| {
        s.current_keyboard_surface.as_ref() == Some(&launcher_surface.id())
            && s.current_pointer_surface.as_ref() == Some(&launcher_surface.id())
    });

    capture.take_launcher_focus(&harness, &mut shell);
    // 3. Hide `capture-overlay` (cancel or complete): keyboard + pointer focus MUST return cleanly
    //    to the still-visible Start Menu (`launcher`).
    capture
        .panel
        .set_keyboard_interactivity(KeyboardInteractivity::None);
    capture.panel.set_visible(0);
    shell.wait(|s| {
        s.current_keyboard_surface.as_ref() == Some(&launcher_surface.id())
            && s.current_pointer_surface.as_ref() == Some(&launcher_surface.id())
    });

    // 4. Close Start Menu -> keyboard focus returns cleanly to the managed window.
    launcher_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    launcher_panel.set_visible(0);
    shell.roundtrip().expect("flush launcher hide");
    app.wait(|u| u.keyboard_focused);
    shell.wait(|s| s.current_keyboard_surface.is_none());

    capture.panel.destroy();
    launcher_panel.destroy();
    capture.surface.destroy();
    launcher_surface.destroy();
    window.destroy();
    harness.handle.stop().expect("clean shutdown");
}

fn grab_serial(harness: &Harness, app: &mut App) -> u32 {
    harness.move_pointer(400.0, 300.0, "move pointer over client window");
    harness.click(
        "click client window for grab serial",
        "release click on client window",
    );
    app.wait(|u| u.last_pointer_button_serial.is_some());
    app.state
        .last_pointer_button_serial
        .expect("pointer button serial")
}

#[test]
fn capture_overlay_works_over_overview_and_grabbed_xdg_popup() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();

    // Connect an untrusted Wayland client with pointer + keyboard so we can open a grabbed
    // `xdg_popup` popover in Part 2.
    let mut app = App::untrusted(&harness, "untrusted roundtrip");
    let u_seat = app.state.bindings.seat.as_ref().expect("seat").clone();
    app.state.pointer = Some(u_seat.get_pointer(&app.qh, ()));
    app.state.keyboard = Some(u_seat.get_keyboard(&app.qh, ()));
    let window = app.open_window();
    app.wait(|u| u.last_configure_size.is_some() && u.keyboard_focused);
    let mut shell = Shell::trusted(&harness, "trusted roundtrip");
    shell.bind_pointer();
    shell.bind_keyboard();
    let manager = shell.manager();
    let compositor = shell.compositor();
    let capture = Capture::hidden(&shell, &manager, &compositor, 200);
    shell.roundtrip().expect("flush capture-overlay setup");

    capture.open_over_overview(&harness, &mut shell, sock);
    Capture::check_overview_keys(&harness, &mut shell, sock);
    capture.click_then_close_overview(&harness, &mut shell, sock);
    // -------------------------------------------------------------------------
    // Part 2: Client `xdg_popup` holds explicit `PopupPointerGrab` + `PopupKeyboardGrab`.
    // -------------------------------------------------------------------------
    let grab_serial = grab_serial(&harness, &mut app);
    let wm_base = app.state.wm_base.as_ref().expect("wm_base").clone();
    let positioner = wm_base.create_positioner(&app.qh, ());
    positioner.set_size(200, 140);
    positioner.set_anchor_rect(100, 100, 40, 24);
    let popup_surface = app
        .state
        .bindings
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&app.qh, ());
    let popup_xdg = wm_base.get_xdg_surface(&popup_surface, &app.qh, ());
    let popup = popup_xdg.get_popup(Some(&window.xdg), &positioner, &app.qh, ());
    popup.grab(&u_seat, grab_serial);
    popup_surface.commit();
    app.wait(|u| u.popup_configured_count > 0);

    capture.preempt_grab(&harness, &mut shell, &mut app);
    popup.destroy();
    popup_xdg.destroy();
    popup_surface.destroy();
    positioner.destroy();
    capture.panel.destroy();
    capture.surface.destroy();
    window.destroy();
    harness.handle.stop().expect("clean shutdown");
}
