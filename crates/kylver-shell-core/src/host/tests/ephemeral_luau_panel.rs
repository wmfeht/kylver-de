// SPDX-License-Identifier: MIT

use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kylver_luau::NoopHostBridge;
use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary};
use kylver_services::ServicePaths;
use rune::{KeyModifierState, Mods};
use tempfile::TempDir;

use super::*;
use crate::overlay_host::{PopoutKind, PopupCardSpec};
use crate::panel_runtime::PanelRuntimeError;
use crate::surface::{SurfaceContext, SurfacePlacement};

fn luau_panel_spec() -> SurfaceSpec {
    SurfaceSpec {
        panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
        role: PanelRole::Panel,
        layer: SurfaceLayer::Top,
        placement: SurfacePlacement::FullScreen,
        exclusive_zone: None,
        keyboard_mode: KeyboardMode::OnDemand,
        initially_visible: false,
        glass_blur_px: 16,
        glass_opacity_u8: 238,
    }
}

fn build_ephemeral_driver(
    ready: Arc<AtomicBool>,
    created_counter: Arc<AtomicUsize>,
) -> Box<dyn PanelDriver> {
    created_counter.fetch_add(1, Ordering::AcqRel);
    let blur_ready = Arc::clone(&ready);
    let driver = RunePanelComponent::new(luau_panel_spec(), false, |_, _| {
        rune::el().w_full().h_full()
    })
    .expect("ephemeral luau-panel driver")
    .with_on_show(|vis| *vis = true)
    .with_on_hide(|vis| *vis = false)
    .with_on_snapshot(|_, _| true)
    .with_input_region_fn(move |vis, _spec, _els| {
        if *vis && ready.load(Ordering::Acquire) {
            None
        } else {
            Some(Vec::new())
        }
    })
    .with_blur_rect_fn(move |vis, _spec, _els| {
        (*vis && blur_ready.load(Ordering::Acquire)).then_some(PanelBlurRect {
            x: 1100,
            y: 38,
            width: 320,
            height: 260,
            corner_radius_px: 12,
        })
    });
    Box::new(driver)
}

fn install_ephemeral_factory(host: &mut TestHost, ready: Arc<AtomicBool>) -> Arc<AtomicUsize> {
    let created = Arc::new(AtomicUsize::new(0));
    let created_clone = Arc::clone(&created);
    host.luau_panel_factory = Some(Box::new(move |_dispatcher| {
        Ok(build_ephemeral_driver(
            Arc::clone(&ready),
            Arc::clone(&created_clone),
        ))
    }));
    created
}

fn add_output(host: &mut TestHost, gid: u32, name: &str, w: f32, h: f32, scale: f32) {
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        gid, name, w, h, scale, 60_000,
    )));
}

fn set_focused_output(host: &mut TestHost, name: &str) {
    let snapshot = CompositorSnapshot {
        outputs: vec![OutputSummary {
            name: name.to_owned(),
            width: 2560,
            height: 1440,
            scale_120: 180,
            enabled: true,
            focused: true,
            ..OutputSummary::default()
        }],
        ..CompositorSnapshot::default()
    };
    host.wayland
        .push_event(WaylandEvent::StateSnapshot(Box::new(snapshot)));
    host.process_wayland_events();
}

fn request_popout(
    host: &TestHost,
    owner: &str,
    content: Option<&str>,
    monitor_global_id: Option<u32>,
) {
    let _ = host
        .popups
        .lock()
        .expect("popups")
        .request_popout_with_content_id(
            PopoutKind::Card(PopupCardSpec {
                owner_id: owner.to_owned(),
                panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
                section: BarSection::Right,
                anchor_rect: LogicalRect::from_array([1200.0, 0.0, 48.0, 30.0]),
                size: (320.0, 260.0),
                max_height: None,
                bar_edge: BarEdge::Top,
                bar_thickness: 30.0,
                gaps_out: 8.0,
                monitor_size: (1440.0, 900.0),
                monitor_global_id,
                outside_click_dismiss: true,
            }),
            content.map(str::to_owned),
            false,
            Instant::now(),
        );
}

fn luau_events(records: &Records) -> Vec<String> {
    records
        .lock()
        .expect("records")
        .panel_events
        .iter()
        .filter(|(id, _)| id == LUAU_PANEL_SURFACE_ID)
        .map(|(_, ev)| ev.clone())
        .collect()
}

fn luau_count(list: &[String]) -> usize {
    list.iter()
        .filter(|id| id.as_str() == LUAU_PANEL_SURFACE_ID)
        .count()
}

fn assert_event_order(events: &[String], first: &str, second: &str, msg: &str) {
    let a = events.iter().position(|e| e == first).expect(first);
    let b = events.iter().position(|e| e == second).expect(second);
    assert!(a < b, "{msg}: {events:?}");
}

struct EmptyStepDriver {
    inner: Box<dyn PanelDriver>,
    skip_next_step: Arc<AtomicBool>,
    panic_on_context: bool,
}

impl PanelDriver for EmptyStepDriver {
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
    fn is_visible(&self) -> bool {
        self.inner.is_visible()
    }
    fn set_visible(&mut self, visible: bool) {
        self.inner.set_visible(visible);
    }
    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        self.inner.set_viewport(logical_size, scale);
    }
    fn on_context(&mut self, ctx: &SurfaceContext) {
        if self.panic_on_context {
            panic!("simulated initial on_context panic");
        }
        self.inner.on_context(ctx);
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
        if self.skip_next_step.swap(false, Ordering::AcqRel) {
            return Ok(None);
        }
        self.inner.step_frame(dt, dispatcher)
    }
    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32) {
        self.inner.on_frame_done(slot_idx, frame_seq);
    }
    fn on_gpu_reset(&mut self) {
        self.inner.on_gpu_reset();
    }
    fn input_region(&self) -> Option<Vec<LogicalRect>> {
        self.inner.input_region()
    }
    fn blur_rect(&self) -> Option<PanelBlurRect> {
        self.inner.blur_rect()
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
    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState) {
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
}

#[test]
fn at_rest_has_no_mounted_luau_panel_and_dismiss_is_noop() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let ready = Arc::new(AtomicBool::new(true));
    let created = install_ephemeral_factory(&mut host, ready);

    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(created.load(Ordering::Acquire), 0);

    for action in [
        ShellAction::DismissPopout,
        ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned()),
        ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()),
        ShellAction::TogglePanel(LUAU_PANEL_SURFACE_ID.to_owned()),
    ] {
        host.handle_action(action);
        host.commit_pending_frames();
    }

    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(created.load(Ordering::Acquire), 0);
    let rec = records.lock().expect("records");
    assert_eq!(luau_count(&rec.created_panels), 0);
    assert_eq!(luau_count(&rec.destroyed_panels), 0);
}

#[test]
fn open_pins_to_output_guards_precommit_regions_and_reveals_after_commit() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    add_output(&mut host, 10, "DP-1", 1920.0, 1080.0, 1.0);
    add_output(&mut host, 20, "DP-2", 2560.0, 1440.0, 1.5);
    set_focused_output(&mut host, "DP-2");

    let ready = Arc::new(AtomicBool::new(true));
    let skip_step = Arc::new(AtomicBool::new(true));
    let created = Arc::new(AtomicUsize::new(0));
    let ready_c = Arc::clone(&ready);
    let skip_c = Arc::clone(&skip_step);
    let created_c = Arc::clone(&created);
    host.luau_panel_factory = Some(Box::new(move |_| {
        Ok(Box::new(EmptyStepDriver {
            inner: build_ephemeral_driver(Arc::clone(&ready_c), Arc::clone(&created_c)),
            skip_next_step: Arc::clone(&skip_c),
            panic_on_context: false,
        }))
    }));

    // Unpinned popout falls back to focused output DP-2.
    request_popout(&host, "kylver.audio", None, None);
    records.lock().expect("records").panel_events.clear();
    records.lock().expect("records").input_regions.clear();
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));

    assert_eq!(created.load(Ordering::Acquire), 1);
    let panel = &host.panels[LUAU_PANEL_SURFACE_ID];
    assert_eq!(panel.output_global_name, Some(20));
    assert!(panel.awaiting_first_commit);
    assert_eq!(panel.last_visible, Some(false));
    assert_eq!(panel.last_keyboard_mode, Some(KeyboardMode::None));
    assert_eq!(panel.last_input_region, Some(Vec::new()));
    assert_eq!(panel.last_blur_rect, None);

    // Early PanelConfigure pre-commit must NOT publish non-empty input region or blur rect.
    let key = panel.wayland.surface_key();
    host.handle_panel_configure(
        LUAU_PANEL_SURFACE_ID,
        Some(&key),
        PanelConfigure {
            width: 2560,
            height: 1440,
            scale_120: 180,
            output_name: "DP-2",
        },
    );
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].last_input_region,
        Some(Vec::new())
    );
    assert_eq!(host.panels[LUAU_PANEL_SURFACE_ID].last_blur_rect, None);
    assert!(luau_events(&records).iter().all(|e| e != "visible:true"));

    // Empty Ok(None) step pre-commit must also keep regions withheld.
    host.commit_pending_frames();
    assert!(host.panels[LUAU_PANEL_SURFACE_ID].awaiting_first_commit);
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].last_input_region,
        Some(Vec::new())
    );
    assert_eq!(host.panels[LUAU_PANEL_SURFACE_ID].last_blur_rect, None);
    assert!(luau_events(&records).iter().all(|e| e != "visible:true"));

    // Next step commits frame 1, installs blur + input, then reveals.
    host.commit_pending_frames();
    assert!(!host.panels[LUAU_PANEL_SURFACE_ID].awaiting_first_commit);
    assert_eq!(host.panels[LUAU_PANEL_SURFACE_ID].last_visible, Some(true));
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].last_keyboard_mode,
        Some(KeyboardMode::OnDemand)
    );
    let events = luau_events(&records);
    assert_event_order(&events, "blur:320", "commit:1", "blur precedes commit");
    assert_event_order(
        &events,
        "commit:1",
        "kb:OnDemand",
        "commit precedes keyboard interactivity",
    );
    assert_event_order(
        &events,
        "commit:1",
        "visible:true",
        "commit precedes reveal",
    );
}

#[test]
fn switch_destroys_old_and_mounts_fresh_across_owner_subpanel_and_monitor() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    add_output(&mut host, 10, "DP-1", 1920.0, 1080.0, 1.0);
    add_output(&mut host, 20, "DP-2", 2560.0, 1440.0, 1.5);
    let created = install_ephemeral_factory(&mut host, Arc::new(AtomicBool::new(true)));

    request_popout(&host, "kylver.audio", None, Some(10));
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    host.commit_pending_frames();
    let key1 = host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].output_global_name,
        Some(10)
    );

    // 1. Switch owner via ShowPanel.
    records.lock().expect("records").panel_events.clear();
    request_popout(&host, "kylver.clock", None, Some(10));
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    let key2 = host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();
    assert_ne!(key1, key2);
    assert_eq!(
        luau_count(&records.lock().expect("records").destroyed_panels),
        1
    );
    assert!(luau_events(&records).iter().all(|e| e != "visible:true"));
    host.commit_pending_frames();
    assert_eq!(host.panels[LUAU_PANEL_SURFACE_ID].last_visible, Some(true));

    // 2. Switch owner via RequestRedraw.
    request_popout(&host, "kylver.tray", Some("manage"), Some(10));
    host.handle_action(ShellAction::RequestRedraw);
    let key3 = host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();
    assert_ne!(key2, key3);
    assert_eq!(
        luau_count(&records.lock().expect("records").destroyed_panels),
        2
    );
    host.commit_pending_frames();

    // 3. Same-owner sub-panel switch.
    request_popout(&host, "kylver.tray", Some("dbusmenu"), Some(10));
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    let key4 = host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();
    assert_ne!(key3, key4);
    assert_eq!(
        luau_count(&records.lock().expect("records").destroyed_panels),
        3
    );
    host.commit_pending_frames();

    // 4. Same-widget multi-monitor DP-1 -> DP-2 switch.
    request_popout(&host, "kylver.tray", Some("dbusmenu"), Some(20));
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    let key5 = host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();
    assert_ne!(key4, key5);
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].output_global_name,
        Some(20)
    );
    assert_eq!(created.load(Ordering::Acquire), 5);
    assert_eq!(
        luau_count(&records.lock().expect("records").destroyed_panels),
        4
    );
}

#[test]
fn unpinned_popout_populated_by_configure_does_not_trigger_spurious_remount() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let created = install_ephemeral_factory(&mut host, Arc::new(AtomicBool::new(true)));

    // Open while no outputs are registered yet -> unpinned (`output_global_name == None`).
    request_popout(&host, "kylver.clock", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    host.commit_pending_frames();
    let initial_key = host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();
    assert_eq!(host.panels[LUAU_PANEL_SURFACE_ID].output_global_name, None);

    // Output appears, PanelConfigure arrives, and refresh_luau_panel populates card.monitor_global_id.
    add_output(&mut host, 7, "DP-1", 1920.0, 1080.0, 1.0);
    host.handle_panel_configure(
        LUAU_PANEL_SURFACE_ID,
        Some(&initial_key),
        PanelConfigure {
            width: 1920,
            height: 1080,
            scale_120: 120,
            output_name: "DP-1",
        },
    );
    let ctx = host.build_context(&host.panels[LUAU_PANEL_SURFACE_ID], true);
    let refreshed_gid = host
        .popups
        .lock()
        .expect("popups")
        .refresh_luau_panel(&ctx, &host.bar_anchors)
        .expect("active popout")
        .kind
        .monitor_global_id();
    assert_eq!(refreshed_gid, Some(7));

    host.handle_action(ShellAction::RequestRedraw);
    host.commit_pending_frames();
    assert_eq!(created.load(Ordering::Acquire), 1);
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key(),
        initial_key
    );
    assert_eq!(
        luau_count(&records.lock().expect("records").destroyed_panels),
        0
    );
}

#[test]
fn dismiss_unmounts_panel_and_resets_ime_for_both_focus_paths() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let _ = install_ephemeral_factory(&mut host, Arc::new(AtomicBool::new(true)));

    // Case 1: focused_ime_panel targets luau-panel.
    request_popout(&host, "kylver.network", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    host.focused_ime_panel = Some(LUAU_PANEL_SURFACE_ID.to_owned());
    records.lock().expect("records").text_input_syncs.clear();
    host.handle_action(ShellAction::DismissPopout);

    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(host.last_luau_popout, None);
    assert!(host.popups.lock().expect("popups").active().is_none());
    assert_eq!(host.focused_ime_panel, None);
    assert_eq!(
        records.lock().expect("records").text_input_syncs.last(),
        Some(&PanelImeState::default())
    );

    // Case 2: focused_keyboard_panel targets luau-panel (focused_ime_panel is None).
    request_popout(&host, "kylver.network", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    host.focused_keyboard_panel = Some(LUAU_PANEL_SURFACE_ID.to_owned());
    records.lock().expect("records").text_input_syncs.clear();
    host.handle_action(ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned()));

    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(host.focused_keyboard_panel, None);
    assert_eq!(
        records.lock().expect("records").text_input_syncs.last(),
        Some(&PanelImeState::default())
    );
}

#[test]
fn mount_failures_and_panics_roll_back_cleanly() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());

    // 1. Factory returns Err.
    host.luau_panel_factory = Some(Box::new(|_| {
        Err(PanelRuntimeError::CapacityOverflow {
            reason: "simulated factory error",
        })
    }));
    request_popout(&host, "kylver.clock", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(host.last_luau_popout, None);
    assert!(host.popups.lock().expect("popups").active().is_none());

    // 2. Factory panics.
    host.luau_panel_factory = Some(Box::new(|_| panic!("simulated factory panic")));
    request_popout(&host, "kylver.clock", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(host.last_luau_popout, None);
    assert!(host.popups.lock().expect("popups").active().is_none());

    // 3. Wayland create_panel returns Err.
    let _ = install_ephemeral_factory(&mut host, Arc::new(AtomicBool::new(true)));
    records.lock().expect("records").fail_next_create_panel = true;
    request_popout(&host, "kylver.clock", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(host.last_luau_popout, None);
    assert!(host.popups.lock().expect("popups").active().is_none());

    // 4. Initial driver setup panics in on_context -> surface unregistered & destroyed.
    let ready = Arc::new(AtomicBool::new(true));
    let created = Arc::new(AtomicUsize::new(0));
    host.luau_panel_factory = Some(Box::new(move |_| {
        Ok(Box::new(EmptyStepDriver {
            inner: build_ephemeral_driver(Arc::clone(&ready), Arc::clone(&created)),
            skip_next_step: Arc::new(AtomicBool::new(false)),
            panic_on_context: true,
        }))
    }));
    request_popout(&host, "kylver.clock", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(host.last_luau_popout, None);
    assert!(host.popups.lock().expect("popups").active().is_none());
    assert_eq!(
        luau_count(&records.lock().expect("records").destroyed_panels),
        1
    );
    assert!(host.wayland.surface_to_panel.is_empty());

    // 5. Runtime panic recovery unmounts completely.
    let _ = install_ephemeral_factory(&mut host, Arc::new(AtomicBool::new(true)));
    request_popout(&host, "kylver.clock", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    host.recover_from_panel_panic(LUAU_PANEL_SURFACE_ID);
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(host.last_luau_popout, None);
    assert!(host.popups.lock().expect("popups").active().is_none());
    assert_eq!(
        luau_count(&records.lock().expect("records").destroyed_panels),
        2
    );
}

#[test]
fn output_removal_unmounts_removed_monitor_without_dismissing_other_monitor_popout() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    add_output(&mut host, 10, "DP-1", 1920.0, 1080.0, 1.0);
    add_output(&mut host, 20, "DP-2", 2560.0, 1440.0, 1.5);
    let _ = install_ephemeral_factory(&mut host, Arc::new(AtomicBool::new(true)));

    // Popout active on DP-1 -> removing DP-1 dismisses and unmounts it.
    request_popout(&host, "kylver.audio", None, Some(10));
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].output_global_name,
        Some(10)
    );

    host.handle_output_change(OutputChangeEvent::Removed {
        global_name: 10,
        connector_name: "DP-1".to_owned(),
    });
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert!(host.popups.lock().expect("popups").active().is_none());
    assert_eq!(
        luau_count(&records.lock().expect("records").destroyed_panels),
        1
    );

    // Re-add DP-1, mount panel on DP-1, then switch PopupCoordinator target to DP-2 before sync.
    add_output(&mut host, 10, "DP-1", 1920.0, 1080.0, 1.0);
    request_popout(&host, "kylver.audio", None, Some(10));
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    request_popout(&host, "kylver.audio", None, Some(20));

    // Removing DP-1 must unmount stale panel on DP-1 without dismissing DP-2's active popout.
    host.handle_output_change(OutputChangeEvent::Removed {
        global_name: 10,
        connector_name: "DP-1".to_owned(),
    });
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(
        host.popups
            .lock()
            .expect("popups")
            .active()
            .and_then(|a| a.kind.monitor_global_id()),
        Some(20)
    );

    // Next frame sync mounts fresh panel pinned to DP-2.
    host.commit_pending_frames();
    assert!(host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].output_global_name,
        Some(20)
    );
}

#[test]
fn extension_disable_and_panel_closed_unmount_ephemeral_luau_panel() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_root = tmp.path().join("extensions");
    let ext_dir = ext_root.join("clock");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        "id = \"test.clock\"\nname = \"Clock\"\nversion = \"0.1.0\"\nkinds = [\"bar\"]\n",
    )
    .expect("manifest");
    std::fs::write(ext_dir.join("init.luau"), "return {}\n").expect("script");
    let mut mgr = ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(ext_root), None);
    let _ = mgr.discover_and_load();

    let hub = ServiceHub::with_paths(ServicePaths::in_dir(tmp.path()));
    let (mut host, records) =
        new_test_host_with_hub(hub, DisplayCutouts::empty(), tmp.path().join("awake"));
    host.extensions = Some(Arc::new(Mutex::new(mgr)));
    let _ = install_ephemeral_factory(&mut host, Arc::new(AtomicBool::new(true)));

    request_popout(&host, "test.clock", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(host.panels.contains_key(LUAU_PANEL_SURFACE_ID));

    host.set_extension_enabled(&["test.clock".to_owned(), "false".to_owned()])
        .expect("disable extension");
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert!(host.popups.lock().expect("popups").active().is_none());

    // Compositor PanelClosed also unmounts and resets IME.
    request_popout(&host, "kylver.audio", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    let key = host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();
    host.focused_ime_panel = Some(LUAU_PANEL_SURFACE_ID.to_owned());
    records.lock().expect("records").text_input_syncs.clear();
    host.panel_closed(LUAU_PANEL_SURFACE_ID.to_owned(), Some(&key));

    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(host.last_luau_popout, None);
    assert!(host.popups.lock().expect("popups").active().is_none());
    assert_eq!(
        records.lock().expect("records").text_input_syncs.last(),
        Some(&PanelImeState::default())
    );
}

#[test]
fn stale_surface_events_are_ignored_while_matching_surface_events_are_accepted() {
    let (mut host, _records) = new_test_host(DisplayCutouts::empty());
    add_output(&mut host, 10, "DP-1", 1920.0, 1080.0, 1.0);
    add_output(&mut host, 20, "DP-2", 2560.0, 1440.0, 1.5);
    let _ = install_ephemeral_factory(&mut host, Arc::new(AtomicBool::new(true)));

    request_popout(&host, "kylver.audio", None, Some(10));
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    let old_key = host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();

    // Switch to new popout -> old_key is now stale, new_key is live.
    request_popout(&host, "kylver.clock", None, Some(20));
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    host.commit_pending_frames();
    let new_key = host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();
    assert_ne!(old_key, new_key);
    let in_flight = host.panels[LUAU_PANEL_SURFACE_ID]
        .in_flight_seq
        .expect("new panel in-flight commit");

    // 1. Stale PanelConfigure must be ignored.
    host.handle_panel_configure(
        LUAU_PANEL_SURFACE_ID,
        Some(&old_key),
        PanelConfigure {
            width: 800,
            height: 600,
            scale_120: 120,
            output_name: "DP-1",
        },
    );
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].logical_size,
        (2560.0, 1440.0)
    );

    // 2. Stale PanelFrameDone must NOT clear in_flight_seq.
    host.frame_done(LUAU_PANEL_SURFACE_ID, Some(&old_key), 0, in_flight);
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].in_flight_seq,
        Some(in_flight)
    );

    // 3. Stale PanelClosed must NOT unmount the new panel or dismiss its popout.
    host.panel_closed(LUAU_PANEL_SURFACE_ID.to_owned(), Some(&old_key));
    assert!(host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key(),
        new_key
    );
    assert_eq!(
        host.active_luau_popout_identity(),
        Some(("kylver.clock".to_owned(), None))
    );

    // 4. Matching events ARE accepted.
    host.handle_panel_configure(
        LUAU_PANEL_SURFACE_ID,
        Some(&new_key),
        PanelConfigure {
            width: 1600,
            height: 900,
            scale_120: 120,
            output_name: "DP-2",
        },
    );
    assert_eq!(
        host.panels[LUAU_PANEL_SURFACE_ID].logical_size,
        (1600.0, 900.0)
    );

    host.frame_done(LUAU_PANEL_SURFACE_ID, Some(&new_key), 0, in_flight);
    assert_eq!(host.panels[LUAU_PANEL_SURFACE_ID].in_flight_seq, None);

    host.panel_closed(LUAU_PANEL_SURFACE_ID.to_owned(), Some(&new_key));
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert!(host.popups.lock().expect("popups").active().is_none());
}

#[test]
fn shell_host_factory_api_and_hdr_modal_dismissal_unmount_luau_panel() {
    let hub = ServiceHub::offline();
    let host_builder = ShellHost::new(hub);
    assert!(!host_builder.has_luau_panel_factory());
    let host_builder = host_builder.with_luau_panel_factory(|_| {
        Ok(build_ephemeral_driver(
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicUsize::new(0)),
        ))
    });
    assert!(host_builder.has_luau_panel_factory());

    let (mut host, _records) = new_test_host(DisplayCutouts::empty());
    let _ = install_ephemeral_factory(&mut host, Arc::new(AtomicBool::new(true)));
    let hdr_spec = SurfaceSpec {
        panel_id: HDR_POPOVER_SURFACE_ID.to_owned(),
        role: PanelRole::Panel,
        layer: SurfaceLayer::Overlay,
        placement: SurfacePlacement::FullScreen,
        exclusive_zone: None,
        keyboard_mode: KeyboardMode::Exclusive,
        initially_visible: false,
        glass_blur_px: 0,
        glass_opacity_u8: 255,
    };
    host.mount_panel(build_mock_panel(hdr_spec, "hdr"), None)
        .expect("mount hdr popover");

    request_popout(&host, "kylver.audio", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(host.panels.contains_key(LUAU_PANEL_SURFACE_ID));

    host.handle_hdr_popover_command("open", Some(1), "DP-1");
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert!(host.popups.lock().expect("popups").active().is_none());

    request_popout(&host, "kylver.clock", None, None);
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(host.panels.contains_key(LUAU_PANEL_SURFACE_ID));

    host.dismiss_overlays_for_modal();
    assert!(!host.panels.contains_key(LUAU_PANEL_SURFACE_ID));
    assert!(host.popups.lock().expect("popups").active().is_none());
}
