// SPDX-License-Identifier: MIT

use kylver_luau::ModalSpec;
use kylver_protocol::ipc::{CompositorSnapshot, HdrPopoverStateSnapshot, OverviewSnapshot};

use crate::luau_host::ActiveModal;
use crate::surface::{PanelBlurRect, SurfaceContext};

use super::*;

pub(super) struct BlurRectMockPanel {
    pub(super) inner: Box<dyn PanelDriver>,
    pub(super) blur: Arc<Mutex<Option<PanelBlurRect>>>,
}

impl PanelDriver for BlurRectMockPanel {
    fn spec(&self) -> &SurfaceSpec {
        self.inner.spec()
    }
    fn ring_fd(&self) -> BorrowedFd<'_> {
        self.inner.ring_fd()
    }
    fn ring_byte_size(&self) -> u32 {
        self.inner.ring_byte_size()
    }
    fn take_ring_reattach(&mut self) -> bool {
        self.inner.take_ring_reattach()
    }
    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        self.inner.set_viewport(logical_size, scale);
    }
    fn set_visible(&mut self, visible: bool) {
        self.inner.set_visible(visible);
    }
    fn is_visible(&self) -> bool {
        self.inner.is_visible()
    }
    fn on_context(&mut self, ctx: &SurfaceContext) {
        self.inner.on_context(ctx);
    }
    fn on_pointer_move(&mut self, x: f32, y: f32) {
        self.inner.on_pointer_move(x, y);
    }
    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        self.inner.on_pointer_button(x, y, button, pressed);
    }
    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.inner.on_pointer_scroll(x, y, dx, dy);
    }
    fn on_pointer_wheel(&mut self, event: rune::WheelEvent) {
        self.inner.on_pointer_wheel(event);
    }
    fn on_pointer_leave(&mut self) {
        self.inner.on_pointer_leave();
    }
    fn on_keyboard_enter(&mut self) {
        self.inner.on_keyboard_enter();
    }
    fn on_keyboard_leave(&mut self) {
        self.inner.on_keyboard_leave();
    }
    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        self.inner.on_key(event, pressed, repeat, dispatcher)
    }
    fn on_modifiers(&mut self, mods: rune::Mods, mod_state: rune::KeyModifierState) {
        self.inner.on_modifiers(mods, mod_state);
    }
    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        self.inner.on_command(action, args, dispatcher)
    }
    fn on_gpu_reset(&mut self) {
        self.inner.on_gpu_reset();
    }
    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32) {
        self.inner.on_frame_done(slot_idx, frame_seq);
    }
    fn needs_frame(&self) -> bool {
        self.inner.needs_frame()
    }
    fn require_next_commit(&mut self) {
        self.inner.require_next_commit();
    }
    fn step_frame(
        &mut self,
        dt: f64,
        dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        self.inner.step_frame(dt, dispatcher)
    }
    fn blur_rect(&self) -> Option<PanelBlurRect> {
        *self.blur.lock().expect("blur lock")
    }
}

fn mount_hdr_test_host() -> (TestHost, Records, Arc<Mutex<Option<PanelBlurRect>>>) {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let blur = Arc::new(Mutex::new(None));
    let hdr_driver = BlurRectMockPanel {
        inner: build_mock_panel(SurfaceSpec::hdr_popover(), "hdr"),
        blur: Arc::clone(&blur),
    };
    host.mount_panel(Box::new(hdr_driver), None)
        .expect("mount hdr-popover");
    host.mount_panel(
        build_mock_panel(SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID), "launcher"),
        None,
    )
    .expect("mount launcher");
    host.mount_panel(
        build_mock_panel(
            SurfaceSpec::rect(
                LUAU_PANEL_SURFACE_ID,
                PanelRole::Panel,
                SurfaceLayer::Overlay,
                LogicalRect {
                    x: 0.0,
                    y: 0.0,
                    width: 280.0,
                    height: 300.0,
                },
            ),
            "luau-panel",
        ),
        None,
    )
    .expect("mount luau-panel");
    host.mount_panel(
        build_mock_panel(
            SurfaceSpec::rect(
                LUAU_MODAL_SURFACE_ID,
                PanelRole::Modal,
                SurfaceLayer::Overlay,
                LogicalRect {
                    x: 100.0,
                    y: 100.0,
                    width: 400.0,
                    height: 300.0,
                },
            ),
            "luau-modal",
        ),
        None,
    )
    .expect("mount luau-modal");
    host.mount_panel(
        build_mock_panel(SurfaceSpec::capture_overlay(), "capture"),
        None,
    )
    .expect("mount capture");
    (host, records, blur)
}

#[test]
fn sync_panel_blur_rect_runs_on_properties_and_step_frame_and_clears_on_none() {
    let (mut host, records, blur) = mount_hdr_test_host();

    let first = PanelBlurRect {
        x: 1052,
        y: 44,
        width: 372,
        height: 480,
        corner_radius_px: 14,
    };
    *blur.lock().expect("blur") = Some(first);
    host.set_panel_visibility(HDR_POPOVER_SURFACE_ID, true);
    assert_eq!(
        records.lock().expect("rec").blur_rects,
        vec![(HDR_POPOVER_SURFACE_ID.to_owned(), first)]
    );

    // Unchanged rect is deduplicated across step_frame.
    host.commit_pending_frames();
    assert_eq!(records.lock().expect("rec").blur_rects.len(), 1);

    // Mutating blur_rect right before commit_frame sends the updated rect inside step_panel.
    let flipped = PanelBlurRect {
        x: 16,
        y: 44,
        width: 372,
        height: 560,
        corner_radius_px: 14,
    };
    *blur.lock().expect("blur") = Some(flipped);
    if let Some(panel) = host.panels.get_mut(HDR_POPOVER_SURFACE_ID) {
        panel.in_flight_seq = None;
        panel.driver.on_frame_done(0, 1);
        let _ = panel
            .driver
            .on_command("expand", &[], &ShellDispatcher::noop());
    }
    host.commit_pending_frames();
    assert_eq!(
        records.lock().expect("rec").blur_rects.last(),
        Some(&(HDR_POPOVER_SURFACE_ID.to_owned(), flipped))
    );

    // Returning None emits an empty clear rect (0, 0, 0, 0, 0).
    *blur.lock().expect("blur") = None;
    host.set_panel_visibility(HDR_POPOVER_SURFACE_ID, false);
    assert_eq!(
        records.lock().expect("rec").blur_rects.last(),
        Some(&(HDR_POPOVER_SURFACE_ID.to_owned(), PanelBlurRect::default()))
    );
}

#[test]
fn rejected_open_while_hidden_emits_direct_set_visible_false() {
    for blocker in ["polkit", "portal", "capture", "locked", "overview"] {
        let (mut host, records, _) = mount_hdr_test_host();
        records.lock().expect("rec").visibilities.clear();
        assert!(!host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());

        match blocker {
            "polkit" => {
                let _ = host.active_modal.set(ActiveModal {
                    ext_id: POLKIT_MODAL_EXTENSION_ID.to_owned(),
                    args: serde_json::json!({}),
                    monitor: None,
                    spec: ModalSpec::default(),
                });
            }
            "portal" => {
                let _ = host.active_modal.set(ActiveModal {
                    ext_id: PORTAL_PICKER_MODAL_EXTENSION_ID.to_owned(),
                    args: serde_json::json!({}),
                    monitor: None,
                    spec: ModalSpec::default(),
                });
            }
            "capture" => host.set_panel_visibility(CAPTURE_OVERLAY_SURFACE_ID, true),
            "locked" => {
                let _ = host.idle_daemon.on_lock_state_changed(true, true);
            }
            "overview" => {
                host.hub.update_compositor_snapshot(CompositorSnapshot {
                    overview: Some(OverviewSnapshot {
                        active: true,
                        ..OverviewSnapshot::default()
                    }),
                    ..CompositorSnapshot::default()
                });
                host.latest_snapshot = Arc::new(host.hub.snapshot());
            }
            _ => unreachable!(),
        }

        host.wayland.push_event(WaylandEvent::HdrPopoverCommand {
            action: "open".to_owned(),
            target_window_id: Some(77),
            output_name: "DP-1".to_owned(),
        });
        host.process_wayland_events();

        assert!(
            !host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible(),
            "hdr-popover must remain hidden when blocked by {blocker}"
        );
        assert!(
            records
                .lock()
                .expect("rec")
                .visibilities
                .contains(&(HDR_POPOVER_SURFACE_ID.to_owned(), false)),
            "rejection under {blocker} must send set_visible(false) directly bypassing last_visible dedup"
        );
    }
}

#[test]
fn two_way_mutual_exclusion_and_ab_cleanup_on_lock_overview_and_launcher() {
    let (mut host, records, _) = mount_hdr_test_host();
    host.set_panel_visibility(DEFAULT_LAUNCHER_PANEL_ID, true);
    host.set_panel_visibility(LUAU_PANEL_SURFACE_ID, true);
    host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);

    // Opening hdr-popover dismisses launcher, luau-panel, and non-security luau-modal.
    host.handle_hdr_popover_command("open", Some(42), "DP-1");
    assert!(host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());
    assert!(!host.panels[DEFAULT_LAUNCHER_PANEL_ID].driver.is_visible());
    assert!(!host.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
    assert!(!host.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible());

    // Launcher show dismisses hdr-popover and clears A/B bypass.
    host.handle_action(ShellAction::SetHdrAbCompare {
        window_id: 42,
        bypass: true,
    });
    host.handle_launcher_command("show", None);
    assert!(!host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());
    assert_eq!(
        records.lock().expect("rec").hdr_ab_compares.last(),
        Some(&(42, false))
    );

    // dismiss_overlays_for_modal closes hdr-popover and clears A/B bypass.
    host.handle_hdr_popover_command("open", Some(42), "DP-1");
    host.handle_action(ShellAction::SetHdrAbCompare {
        window_id: 42,
        bypass: true,
    });
    host.dismiss_overlays_for_modal();
    assert!(!host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());

    // ShowPanel(luau-modal) closes hdr-popover (covering Polkit/Portal AutoModals).
    host.handle_hdr_popover_command("open", Some(42), "DP-1");
    host.handle_action(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
    assert!(!host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());

    // LockStateChanged { locked: true } closes hdr-popover.
    host.handle_hdr_popover_command("open", Some(42), "DP-1");
    host.wayland.push_event(WaylandEvent::LockStateChanged {
        locked: true,
        secure: true,
    });
    host.process_wayland_events();
    assert!(!host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());

    // Overview snapshot closes hdr-popover.
    let _ = host.idle_daemon.on_lock_state_changed(false, false);
    host.handle_hdr_popover_command("open", Some(42), "DP-1");
    host.wayland
        .push_event(WaylandEvent::StateSnapshot(Box::new(CompositorSnapshot {
            overview: Some(OverviewSnapshot {
                active: true,
                ..OverviewSnapshot::default()
            }),
            ..CompositorSnapshot::default()
        })));
    host.process_wayland_events();
    assert!(!host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());

    // Opening capture-overlay closes hdr-popover and clears A/B bypass.
    host.hub
        .update_compositor_snapshot(CompositorSnapshot::default());
    host.latest_snapshot = Arc::new(host.hub.snapshot());
    host.handle_hdr_popover_command("open", Some(42), "DP-1");
    host.handle_action(ShellAction::SetHdrAbCompare {
        window_id: 42,
        bypass: true,
    });
    host.handle_capture_command("overlay", "{}");
    assert!(!host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());
    assert_eq!(host.hdr_ab_bypass_window, None);
    assert_eq!(
        records.lock().expect("rec").hdr_ab_compares.last(),
        Some(&(42, false))
    );
}

#[test]
fn hdr_popover_is_exempt_from_output_removal_and_panel_closed_and_forwards_actions() {
    let (mut host, records, _) = mount_hdr_test_host();
    let out = OutputInfo::new(55, "DP-1", 1920.0, 1080.0, 1.0, 144_000);
    host.handle_output_change(OutputChangeEvent::Added(out.clone()));
    if let Some(p) = host.panels.get_mut(HDR_POPOVER_SURFACE_ID) {
        p.output = Some(out);
    }
    host.handle_hdr_popover_command("open", Some(9), "DP-1");
    assert!(host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());

    // Output removal hides hdr-popover but keeps it mounted.
    host.handle_output_change(OutputChangeEvent::Removed {
        global_name: 55,
        connector_name: "DP-1".to_owned(),
    });
    assert!(host.panels.contains_key(HDR_POPOVER_SURFACE_ID));
    assert!(!host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());

    // panel_closed hides hdr-popover without removing it from self.panels.
    host.handle_hdr_popover_command("open", Some(9), "DP-1");
    host.wayland.push_event(WaylandEvent::PanelClosed {
        panel_id: HDR_POPOVER_SURFACE_ID.to_owned(),
        surface_id: None,
    });
    host.process_wayland_events();
    assert!(host.panels.contains_key(HDR_POPOVER_SURFACE_ID));
    assert!(!host.panels[HDR_POPOVER_SURFACE_ID].driver.is_visible());

    // Snapshot & revert events + all v7 ShellActions forward cleanly.
    host.wayland
        .push_event(WaylandEvent::HdrStateSnapshot(Box::new(
            HdrPopoverStateSnapshot {
                target_window_id: Some(9),
                output_name: "DP-1".to_owned(),
                ab_bypass: true,
                ..HdrPopoverStateSnapshot::default()
            },
        )));
    host.wayland.push_event(WaylandEvent::HdrRevertPending {
        output_name: "DP-1".to_owned(),
        remaining_secs: 12,
        error_message: None,
    });
    host.process_wayland_events();
    assert_eq!(host.hdr_ab_bypass_window, Some(9));

    host.handle_action(ShellAction::SetWindowHdr {
        window_id: 9,
        patch_json: "{\"sdr\":{\"sdr_white_nits\":250.0}}".to_owned(),
    });
    host.handle_action(ShellAction::SaveWindowHdr {
        window_id: 9,
        scope: "app".to_owned(),
        label: "Game".to_owned(),
        output_scoped: true,
    });
    host.handle_action(ShellAction::ResetWindowHdr {
        window_id: 9,
        delete_saved: true,
    });
    host.handle_action(ShellAction::SetOutputHdr {
        output_name: "DP-1".to_owned(),
        patch_json: "{\"global_hdr_luminance_scale\":0.8}".to_owned(),
    });
    host.handle_action(ShellAction::SetOutputHdrEnabled {
        output_name: "DP-1".to_owned(),
        enabled: true,
    });
    host.handle_action(ShellAction::ConfirmOutputHdr {
        output_name: "DP-1".to_owned(),
        keep: true,
    });

    let rec = records.lock().expect("rec");
    assert_eq!(rec.window_hdr_sets.len(), 1);
    assert_eq!(rec.window_hdr_saves.len(), 1);
    assert_eq!(rec.window_hdr_resets, vec![(9, true)]);
    assert_eq!(rec.output_hdr_sets.len(), 1);
    assert_eq!(rec.output_hdr_enabled, vec![("DP-1".to_owned(), true)]);
    assert_eq!(rec.output_hdr_confirms, vec![("DP-1".to_owned(), true)]);
}

#[test]
fn settings_deep_link_forwards_displays_hdr_connector() {
    use std::os::unix::net::UnixListener;

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sock_path = tmp.path().join("kylver-settings.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind mock settings sock");
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("read");
        let mut writer = stream;
        writer.write_all(b"{\"ok\":true}\n").expect("reply");
        serde_json::from_str::<serde_json::Value>(&line).expect("json")
    });

    let (mut host, _, _) = mount_hdr_test_host();
    host.settings_socket_override = Some(sock_path);
    host.handle_action(ShellAction::OpenSettings(Some(
        "displays#hdr:DP-1".to_owned(),
    )));

    let received = server.join().expect("server thread");
    assert_eq!(received["op"], serde_json::json!("focus"));
    assert_eq!(received["page"], serde_json::json!("displays#hdr:DP-1"));
    host.hub.stop();
}
