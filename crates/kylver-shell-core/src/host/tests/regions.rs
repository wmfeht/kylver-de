// SPDX-License-Identifier: MIT

use super::*;
use crate::overlay_host::{PopoutKind, PopupCardSpec};

#[derive(Default)]
struct ToastLikeState {
    visible: bool,
    card_count: usize,
}

fn toast_like_view(state: &ToastLikeState, _cx: &mut Cx<ToastLikeState>) -> El {
    let mut root = el().key("toast-root").w_full().h_full();
    for idx in 0..state.card_count {
        let y = 52.0 + (idx as f32) * 100.0;
        root = root.child(
            el().key(format!("toast-card-{idx}"))
                .absolute(1046.0, y)
                .size(380.0, 90.0)
                .fill(Color::WHITE),
        );
    }
    root
}

#[test]
fn host_syncs_and_deduplicates_custom_panel_input_region() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());

    // 1. Standard panel without custom input region must never emit `set_input_region`.
    let standard_driver = RunePanelComponent::new(
        SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID),
        MockPanelState::default(),
        mock_panel_view,
    )
    .expect("launcher driver");
    runtime
        .mount_panel(Box::new(standard_driver), None)
        .expect("mount standard panel");
    assert!(
        records.lock().expect("records").input_regions.is_empty(),
        "panels using default full-surface input must not emit redundant set_input_region"
    );

    // 2. Full-screen notification panel with custom input region emits empty region on mount
    //    (click-through before layout), exact card rect after step_frame, deduplicates
    //    unchanged frames, and resets to empty when hidden.
    mount_toast(&mut runtime);
    assert_eq!(
        records.lock().expect("records").input_regions,
        vec![("notifications-toast".to_owned(), Some(Vec::new()))],
        "custom-input panel must install an empty click-through region on mount"
    );

    // Show & commit frame -> input region updates to exact laid-out toast card rect.
    runtime.set_panel_visibility("notifications-toast", true);
    runtime.commit_pending_frames();
    {
        let rec = records.lock().expect("records");
        assert_eq!(
            rec.input_regions,
            vec![
                ("notifications-toast".to_owned(), Some(Vec::new())),
                (
                    "notifications-toast".to_owned(),
                    Some(vec![(1046, 52, 380, 90)])
                ),
            ],
            "committing a frame must sync the exact laid-out card rect to wl_surface input region"
        );
    }

    // Complete frame_done and re-commit with identical layout -> deduplicated (no extra call).
    if let Some(panel) = runtime.panels.get_mut("notifications-toast") {
        let seq = panel.in_flight_seq.take().expect("in-flight frame");
        panel.driver.on_frame_done(0, seq);
        panel.driver.on_pointer_move(1100.0, 80.0);
    }
    runtime.commit_pending_frames();
    assert_eq!(
        records.lock().expect("records").input_regions.len(),
        2,
        "unchanged card layout must not emit duplicate set_input_region calls"
    );

    // Hiding resets input region back to empty click-through.
    runtime.set_panel_visibility("notifications-toast", false);
    assert_eq!(
        records.lock().expect("records").input_regions.last(),
        Some(&("notifications-toast".to_owned(), Some(Vec::new()))),
        "hiding panel must clear its wl_surface input region back to empty"
    );
}

fn mount_toast(runtime: &mut TestHost) {
    let spec = SurfaceSpec {
        panel_id: "notifications-toast".to_owned(),
        role: PanelRole::Notification,
        layer: SurfaceLayer::Overlay,
        placement: crate::surface::SurfacePlacement::FullScreen,
        exclusive_zone: None,
        keyboard_mode: KeyboardMode::None,
        initially_visible: false,
        glass_blur_px: 14,
        glass_opacity_u8: 236,
    };
    let toast_driver = RunePanelComponent::new(
        spec,
        ToastLikeState {
            visible: false,
            card_count: 1,
        },
        toast_like_view,
    )
    .expect("toast driver")
    .with_on_show(|s| s.visible = true)
    .with_on_hide(|s| s.visible = false)
    .with_input_region_fn(|state, _spec, elements| {
        if !state.visible {
            return Some(Vec::new());
        }
        let rects = elements
            .iter()
            .filter(|e| {
                !e.exiting
                    && e.key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("toast-card-"))
            })
            .map(|e| LogicalRect::from_array(e.rect))
            .collect();
        Some(rects)
    });

    runtime
        .mount_panel(Box::new(toast_driver), None)
        .expect("mount toast panel");
}

#[test]
fn luau_panel_guards_prevent_empty_fullscreen_show_and_clear_input_on_panic() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let panel_spec = SurfaceSpec {
        panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
        role: PanelRole::Panel,
        layer: SurfaceLayer::Top,
        placement: crate::surface::SurfacePlacement::FullScreen,
        exclusive_zone: None,
        keyboard_mode: KeyboardMode::OnDemand,
        initially_visible: false,
        glass_blur_px: 16,
        glass_opacity_u8: 238,
    };
    let panel_driver =
        RunePanelComponent::new(panel_spec, false, |_, _| rune::el().w_full().h_full())
            .expect("luau-panel driver")
            .with_on_show(|vis| *vis = true)
            .with_on_hide(|vis| *vis = false)
            .with_input_region_fn(|vis, _spec, _els| if *vis { None } else { Some(Vec::new()) });
    runtime
        .mount_panel(Box::new(panel_driver), None)
        .expect("mount luau-panel");

    // On mount while hidden, custom-input luau-panel starts with empty click-through region.
    assert_eq!(
        records.lock().expect("records").input_regions.last(),
        Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), Some(Vec::new())))
    );

    // 1. ShowPanel / TogglePanel / SetPanelVisibility(true) with NO active PopupCoordinator
    //    entry must keep luau-panel hidden and click-through!
    for action in [
        ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()),
        ShellAction::TogglePanel(LUAU_PANEL_SURFACE_ID.to_owned()),
        ShellAction::SetPanelVisibility {
            id: LUAU_PANEL_SURFACE_ID.to_owned(),
            visible: true,
        },
    ] {
        runtime.handle_action(action);
        assert!(
            !runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
            "luau-panel must remain hidden when PopupCoordinator has no active popout"
        );
        assert_eq!(
            records.lock().expect("records").input_regions.last(),
            Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), Some(Vec::new())))
        );
    }

    check_active_popout(&mut runtime, &records);
    check_popout_panic(&mut runtime, &records);
}

fn check_active_popout(runtime: &mut TestHost, records: &Records) {
    request_test_popout(runtime, "kylver.tray");
    runtime.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
    assert_eq!(
        records.lock().expect("records").input_regions.last(),
        Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), None)),
        "active luau-panel must accept backdrop + card input"
    );

    runtime.handle_action(ShellAction::DismissPopout);
    assert!(!runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
    assert_eq!(
        records.lock().expect("records").input_regions.last(),
        Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), Some(Vec::new()))),
        "DismissPopout must restore empty click-through input region"
    );
}

fn check_popout_panic(runtime: &mut TestHost, records: &Records) {
    request_test_popout(runtime, "kylver.tray");
    runtime.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert_eq!(
        records.lock().expect("records").input_regions.last(),
        Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), None))
    );
    runtime.recover_from_panel_panic(LUAU_PANEL_SURFACE_ID);
    assert!(!runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
    assert!(runtime.popups.lock().expect("popups").active().is_none());
    assert_eq!(
        records.lock().expect("records").input_regions.last(),
        Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), Some(Vec::new()))),
        "panic recovery must install empty click-through input region"
    );
}

fn request_test_popout(runtime: &TestHost, owner: &str) {
    request_test_popout_with_content(runtime, owner, None);
}

fn luau_panel_events(records: &Records) -> Vec<String> {
    records
        .lock()
        .expect("records")
        .panel_events
        .iter()
        .filter(|(id, _)| id == LUAU_PANEL_SURFACE_ID)
        .map(|(_, ev)| ev.clone())
        .collect()
}

fn mount_deferred_luau_panel(
    runtime: &mut TestHost,
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let blur_flag = std::sync::Arc::clone(&ready);
    let panel_spec = SurfaceSpec {
        panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
        role: PanelRole::Panel,
        layer: SurfaceLayer::Top,
        placement: crate::surface::SurfacePlacement::FullScreen,
        exclusive_zone: None,
        keyboard_mode: KeyboardMode::OnDemand,
        initially_visible: false,
        glass_blur_px: 16,
        glass_opacity_u8: 238,
    };
    let panel_driver =
        RunePanelComponent::new(panel_spec, false, |_, _| rune::el().w_full().h_full())
            .expect("luau-panel driver")
            .with_on_show(|vis| *vis = true)
            .with_on_hide(|vis| *vis = false)
            .with_on_snapshot(|_, _| true)
            .with_input_region_fn(move |vis, _spec, _els| {
                if *vis && ready.load(std::sync::atomic::Ordering::Acquire) {
                    None
                } else {
                    Some(Vec::new())
                }
            })
            .with_blur_rect_fn(move |vis, _spec, _els| {
                (*vis && blur_flag.load(std::sync::atomic::Ordering::Acquire)).then_some(
                    PanelBlurRect {
                        x: 1100,
                        y: 38,
                        width: 320,
                        height: 260,
                        corner_radius_px: 12,
                    },
                )
            });
    runtime
        .mount_panel(Box::new(panel_driver), None)
        .expect("mount luau-panel");
}

#[test]
fn luau_panel_defers_visible_until_first_frame_commits_after_hide() {
    use std::sync::atomic::AtomicBool;
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let ready = std::sync::Arc::new(AtomicBool::new(false));
    mount_deferred_luau_panel(&mut runtime, std::sync::Arc::clone(&ready));

    check_initial_deferred_show(&mut runtime, &records, &ready);
    check_reopen_and_dismiss_before_commit(&mut runtime, &records);
}

fn assert_event_before(events: &[String], first: &str, second: &str, context: &str) {
    let first_idx = events.iter().position(|e| e == first).expect(first);
    let second_idx = events.iter().position(|e| e == second).expect(second);
    assert!(first_idx < second_idx, "{context}: {events:?}");
}

fn check_initial_deferred_show(
    runtime: &mut TestHost,
    records: &Records,
    ready: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    request_test_popout(runtime, "kylver.audio");
    records.lock().expect("records").panel_events.clear();
    runtime.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(
        luau_panel_events(records)
            .iter()
            .all(|ev| ev != "visible:true"),
        "ShowPanel must not emit set_visible(true) before the first frame commits"
    );

    runtime.commit_pending_frames();
    assert!(
        luau_panel_events(records)
            .iter()
            .all(|ev| ev != "visible:true"),
        "empty frame with click-through input region must not emit set_visible(true)"
    );

    ready.store(true, std::sync::atomic::Ordering::Release);
    if let Some(panel) = runtime.panels.get_mut(LUAU_PANEL_SURFACE_ID) {
        let seq = panel.in_flight_seq.take().expect("in-flight empty commit");
        panel.driver.on_frame_done(0, seq);
    }
    runtime.handle_action(ShellAction::RequestRedraw);
    runtime.commit_pending_frames();
    let audio_events = luau_panel_events(records);
    assert_event_before(
        &audio_events,
        "blur:320",
        "commit:2",
        "blur must precede commit",
    );
    assert_event_before(
        &audio_events,
        "commit:2",
        "visible:true",
        "commit must precede set_visible(true)",
    );
}

fn check_reopen_and_dismiss_before_commit(runtime: &mut TestHost, records: &Records) {
    runtime.handle_action(ShellAction::DismissPopout);
    records.lock().expect("records").panel_events.clear();
    request_test_popout(runtime, "kylver.clock");
    runtime.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(
        luau_panel_events(records)
            .iter()
            .all(|ev| ev != "visible:true"),
        "re-opening luau-panel for a second widget must withhold set_visible(true)"
    );

    runtime.handle_action(ShellAction::DismissPopout);
    assert!(
        luau_panel_events(records)
            .iter()
            .all(|ev| ev != "visible:true"),
        "dismissing before commit must never emit set_visible(true)"
    );

    records.lock().expect("records").panel_events.clear();
    request_test_popout(runtime, "kylver.network");
    runtime.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    runtime.commit_pending_frames();
    let network_events = luau_panel_events(records);
    let net_commit = network_events
        .iter()
        .find(|e| e.starts_with("commit:"))
        .expect("network commit");
    assert_event_before(
        &network_events,
        net_commit,
        "visible:true",
        "second widget commit must precede set_visible(true)",
    );
}

fn request_test_popout_with_content(runtime: &TestHost, owner: &str, content: Option<&str>) {
    let _ = runtime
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
                monitor_global_id: None,
                outside_click_dismiss: true,
            }),
            content.map(str::to_owned),
            false,
            Instant::now(),
        );
}

fn assert_switch_hides_then_commits(
    runtime: &mut TestHost,
    records: &Records,
    context: &str,
    trigger: impl FnOnce(&mut TestHost),
) {
    records.lock().expect("records").panel_events.clear();
    trigger(runtime);
    let pre_commit = luau_panel_events(records);
    assert!(
        pre_commit.iter().any(|ev| ev == "visible:false"),
        "{context} must hide stale widget immediately: {pre_commit:?}"
    );
    assert!(
        pre_commit.iter().all(|ev| ev != "visible:true"),
        "{context} must withhold set_visible(true) before commit: {pre_commit:?}"
    );
    assert_eq!(
        records.lock().expect("records").input_regions.last(),
        Some(&(LUAU_PANEL_SURFACE_ID.to_owned(), Some(Vec::new()))),
        "{context} must clear input region on switch"
    );
    assert_eq!(
        runtime.panels[LUAU_PANEL_SURFACE_ID].last_blur_rect, None,
        "{context} must clear blur rect on switch"
    );
    assert!(
        pre_commit.iter().any(|ev| ev == "blur:0"),
        "{context} must emit clearing blur:0 on switch: {pre_commit:?}"
    );

    runtime.commit_pending_frames();
    let events = luau_panel_events(records);
    let commit = events
        .iter()
        .find(|e| e.starts_with("commit:"))
        .expect("switched widget commit");
    assert_event_before(
        &events,
        "blur:0",
        commit,
        &format!("{context}: blur clear must precede new commit"),
    );
    assert_event_before(
        &events,
        "visible:false",
        commit,
        &format!("{context}: hide must precede new commit"),
    );
    assert_event_before(
        &events,
        commit,
        "visible:true",
        &format!("{context}: new commit must precede reveal"),
    );
}

#[test]
fn luau_panel_switch_while_open_hides_clears_inflight_and_defers_reveal() {
    use std::sync::atomic::AtomicBool;
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let ready = std::sync::Arc::new(AtomicBool::new(true));
    mount_deferred_luau_panel(&mut runtime, ready);

    request_test_popout_with_content(&runtime, "kylver.audio", None);
    runtime.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    runtime.commit_pending_frames();
    assert!(
        runtime.panels[LUAU_PANEL_SURFACE_ID]
            .in_flight_seq
            .is_some()
    );
    assert_eq!(
        runtime.panels[LUAU_PANEL_SURFACE_ID].last_visible,
        Some(true)
    );

    assert_switch_hides_then_commits(
        &mut runtime,
        &records,
        "ShowPanel owner switch while in-flight",
        |rt| {
            request_test_popout_with_content(rt, "kylver.clock", None);
            rt.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        },
    );

    assert_switch_hides_then_commits(
        &mut runtime,
        &records,
        "RequestRedraw owner switch while in-flight",
        |rt| {
            request_test_popout_with_content(rt, "kylver.tray", Some("manage"));
            rt.handle_action(ShellAction::RequestRedraw);
        },
    );

    assert_switch_hides_then_commits(
        &mut runtime,
        &records,
        "same-owner sub-panel switch while in-flight",
        |rt| {
            request_test_popout_with_content(rt, "kylver.tray", Some("dbusmenu"));
            rt.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        },
    );

    runtime.handle_action(ShellAction::DismissPopout);
    assert_eq!(runtime.last_luau_popout, None);
    assert_eq!(
        runtime.panels[LUAU_PANEL_SURFACE_ID].last_visible,
        Some(false)
    );
}
