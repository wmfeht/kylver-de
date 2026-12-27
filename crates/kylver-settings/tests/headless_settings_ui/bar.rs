// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{BarBackgroundMode, BarPosition, BarZone};

#[test]
fn stay_awake_is_available_to_place_move_and_remove() {
    let (host, mut state) = page_state(SettingsPage::Bar);
    let id = "kylver.stay-awake";
    assert!(
        state
            .extensions
            .iter()
            .any(|ext| ext.id == id && ext.is_bar_widget && ext.enabled)
    );
    assert_eq!(
        state.effective_bar_layout().contains(id),
        Some(BarZone::CenterEnd)
    );
    assert!(state.remove_widget_from_zone(BarZone::CenterEnd, id));
    assert!(state.effective_bar_layout().contains(id).is_none());
    assert!(state.add_widget_to_zone(BarZone::Right, id));
    assert!(state.move_widget_to_zone_at(id, BarZone::CenterEnd, 0));
    let placed = host.shell_config().bar.layout.expect("layout");
    assert_eq!(
        placed.center_end,
        [id, "kylver.capture", "kylver.indicators"]
    );
    assert!(state.remove_widget_from_zone(BarZone::CenterEnd, id));
    assert!(state.effective_bar_layout().contains(id).is_none());
}

#[test]
fn bar_five_zone_add_move_reorder_remove_and_duplicate_prevention() {
    let (_host, mut state) = page_state(SettingsPage::Bar);

    // Edge position & background mode.
    state.set_bar_position(BarPosition::Bottom);
    state.set_bar_background(BarBackgroundMode::Glassy);
    assert_eq!(state.shell_config.bar.position, BarPosition::Bottom);
    assert_eq!(state.shell_config.bar.background, BarBackgroundMode::Glassy);

    add_perf_widget(&mut state);
    reject_invalid_widgets(&mut state);
    move_perf_to_left(&mut state);
    move_perf_to_front(&mut state);
    remove_perf_from_left(&mut state);
}

fn add_perf_widget(state: &mut SettingsState) {
    assert!(state.remove_widget_from_zone(BarZone::Right, "kylver.perf"));
    assert!(state.add_widget_to_zone(BarZone::CenterBegin, "kylver.perf"));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::CenterBegin),
        &["kylver.perf".to_owned()]
    );
}

fn reject_invalid_widgets(state: &mut SettingsState) {
    assert!(
        !state.add_widget_to_zone(BarZone::Left, "kylver.perf"),
        "already-placed widget must not be added twice"
    );
    assert!(
        !state.add_widget_to_zone(BarZone::Center, "   "),
        "blank widget ID must be rejected"
    );
}

fn move_perf_to_left(state: &mut SettingsState) {
    // Move `kylver.perf` from CenterBegin to Left (after `kylver.workspaces`).
    assert!(state.move_widget_to_zone("kylver.perf", BarZone::Left));
    assert!(
        state
            .effective_bar_layout()
            .zone(BarZone::CenterBegin)
            .is_empty()
    );
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::Left),
        &["kylver.workspaces".to_owned(), "kylver.perf".to_owned()]
    );
}

fn move_perf_to_front(state: &mut SettingsState) {
    // Reorder `kylver.perf` up inside Left -> now index 0.
    assert!(state.move_widget_in_zone(BarZone::Left, "kylver.perf", -1));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::Left),
        &["kylver.perf".to_owned(), "kylver.workspaces".to_owned()]
    );
}

fn remove_perf_from_left(state: &mut SettingsState) {
    assert!(state.remove_widget_from_zone(BarZone::Left, "kylver.perf"));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::Left),
        &["kylver.workspaces".to_owned()]
    );
    assert_eq!(state.effective_bar_layout().contains("kylver.perf"), None);
}

#[test]
fn bar_widget_drag_and_drop_headless_pointer_end_to_end() {
    let (host, mut state) = page_state(SettingsPage::Bar);
    state.update_shell_config(|cfg| {
        cfg.bar.layout = Some(kylver_services::BarLayoutConfig {
            left: vec!["kylver.workspaces".to_owned(), "kylver.media".to_owned()],
            center_begin: Vec::new(),
            center: vec!["kylver.clock".to_owned()],
            center_end: Vec::new(),
            right: vec![
                "kylver.tray".to_owned(),
                "kylver.audio".to_owned(),
                "kylver.power".to_owned(),
            ],
        });
    });

    let mut rt = tall_bar_panel(state);
    rt.runtime_mut().on_key =
        Some(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut rune::Tx| s.handle_key(ev, tx));

    step_expect_frame(&mut rt, "bar dnd initial layout frame");
    drain_layout(&mut rt, "bar dnd drain on_layout_tx frame");
    assert!(
        rt.inspect_state(|s| s.bar_widget_drag.viewport_rect.is_some()),
        "scroll viewport rect must be recorded"
    );
    assert_zone_rects(&mut rt, "initial layout");

    drag_tray_below_power(&mut rt, &host);
    let layout = drop_media_in_empty_zone(&mut rt, &host);
    cancel_clock_drag_with_escape(&mut rt);
    assert_eq!(
        host.shell_config().bar.layout.expect("layout after esc"),
        layout
    );
    cancel_clock_drag_with_right_click(&mut rt);
    assert_eq!(
        host.shell_config().bar.layout.expect("layout after rclick"),
        layout
    );
    drop_clock_over_nav_rail(&mut rt);
    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after invalid drop"),
        layout
    );
    move_audio_with_fallback_button(&mut rt, &host);
}

// Keep all five zone cards and footer reset controls visible simultaneously.
pub(super) fn tall_bar_panel(state: SettingsState) -> Panel {
    CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        view,
        (SETTINGS_WIDTH, 3000.0),
        1.0,
    )
    .expect("create tall Bar CpuPanelRuntime")
}

pub(super) fn drain_layout(rt: &mut Panel, context: &str) {
    // Drain any on_layout_tx callbacks from the previous frame before hit testing.
    if rt.needs_frame() {
        step_expect_frame(rt, context);
    }
}

fn assert_zone_rects(rt: &mut Panel, context: &str) {
    for zone in BarZone::ALL {
        assert!(
            rt.inspect_state(|s| {
                s.bar_widget_drag.zone_rects[kylver_settings::BarWidgetDragState::zone_index(zone)]
                    .is_some()
            }),
            "{context}: zone card rect for {zone:?} must be recorded via on_layout_tx"
        );
    }
}

fn begin_drag(rt: &mut Panel, start: (f32, f32), target: (f32, f32), context: &str) {
    dispatch_pointer_button(rt, start.0, start.1, PointerButton::Primary, true);
    step_expect_frame(rt, &format!("{context} down"));
    rt.pointer_move(target.0, target.1);
    step_expect_frame(rt, &format!("{context} move"));
}

fn drag_tray_below_power(rt: &mut Panel, host: &InMemorySettingsHost) {
    let (start_x, start_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.tray")
        .expect("tray drag handle");
    let power_row = rt
        .inspect_state(|s| s.bar_widget_drag.row_rect(BarZone::Right, "kylver.power"))
        .expect("power row rect");
    let drop_x = power_row[0] + 60.0;
    let drop_y = power_row[1] + power_row[3] - 4.0;

    begin_drag(rt, (start_x, start_y), (drop_x, drop_y), "bar dnd intra");

    assert!(
        rt.inspect_state(|s| s.bar_widget_drag.is_dragging()),
        "pointer drag past threshold must enter active dragging state"
    );
    assert!(
        rt.runtime().find("bar-widget-drag-ghost").is_some(),
        "floating ghost overlay must render while dragging"
    );
    assert!(
        rt.runtime().find("bar-drop-indicator-bottom").is_some(),
        "bottom insertion indicator must render when dropping after last row"
    );

    dispatch_pointer_button(rt, drop_x, drop_y, PointerButton::Primary, false);
    step_expect_frame(rt, "bar dnd intra drop");
    assert!(!rt.inspect_state(|s| s.bar_widget_drag.is_active()));
    assert!(rt.runtime().find("bar-widget-drag-ghost").is_none());
    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("persisted layout")
            .zone(BarZone::Right),
        &[
            "kylver.audio".to_owned(),
            "kylver.power".to_owned(),
            "kylver.tray".to_owned(),
        ]
    );
    assert!(
        rt.inspect_state(|s| s.visible_status_banner().is_some()),
        "reordering via drag must announce new position"
    );
}

fn drop_media_in_empty_zone(
    rt: &mut Panel,
    host: &InMemorySettingsHost,
) -> kylver_services::BarLayoutConfig {
    settle_drawer(rt);
    click_control(rt, "bar-zone-card-left", "select Left zone");
    settle_drawer(rt);
    let (m_x, m_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.media")
        .expect("media drag handle");
    let (cb_x, cb_y) = rt
        .runtime()
        .find("bar-zone-card-center_begin")
        .expect("empty center_begin zone button");

    begin_drag(rt, (m_x, m_y), (cb_x, cb_y), "bar dnd empty");
    assert_eq!(
        rt.inspect_state(|s| {
            s.bar_widget_drag
                .active
                .as_ref()
                .and_then(|a| a.drop_target)
                .map(|t| t.zone)
        }),
        Some(BarZone::CenterBegin),
        "hovered empty zone in ZONES column must accept drop"
    );
    dispatch_pointer_button(rt, cb_x, cb_y, PointerButton::Primary, false);
    step_expect_frame(rt, "bar dnd empty drop");

    let after_empty_drop = host
        .shell_config()
        .bar
        .layout
        .expect("persisted layout after empty zone drop");
    assert_eq!(after_empty_drop.zone(BarZone::Left), &["kylver.workspaces"]);
    assert_eq!(
        after_empty_drop.zone(BarZone::CenterBegin),
        &["kylver.media"]
    );
    assert_eq!(
        rt.inspect_state(|s| (
            s.bar_widget_drag.selected_zone,
            s.bar_widget_drag.selected_widget_id.clone()
        )),
        (BarZone::CenterBegin, Some("kylver.media".to_owned()))
    );

    after_empty_drop
}

fn cancel_clock_drag_with_escape(rt: &mut Panel) {
    click_control(rt, "bar-zone-card-center", "select Center zone");
    drain_layout(rt, "bar dnd center zone layout");
    let (c_x, c_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.clock")
        .expect("clock drag handle");
    let (ce_x, ce_y) = rt
        .runtime()
        .find("bar-zone-card-center_end")
        .expect("center_end zone button");

    begin_drag(rt, (c_x, c_y), (ce_x, ce_y), "bar dnd esc");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_dragging()));

    let _ = rt.key_event(
        KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        },
        true,
        false,
    );
    step_expect_frame(rt, "bar dnd esc cancel");
    assert!(!rt.inspect_state(|s| s.bar_widget_drag.is_active()));
    assert!(
        !rt.inspect_state(|s| s.should_close),
        "Escape during drag must not close Settings"
    );
    release_cancelled_drag(rt, ce_x, ce_y);
}

// A release after cancellation may not produce a frame.
fn release_cancelled_drag(rt: &mut Panel, x: f32, y: f32) {
    dispatch_pointer_button(rt, x, y, PointerButton::Primary, false);
    if let Ok(Some(commit)) = rt.step_frame(0.016, PanelGlassSpec::default()) {
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }
}

fn cancel_clock_drag_with_right_click(rt: &mut Panel) {
    let (c_x, c_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.clock")
        .expect("clock drag handle before rclick");
    let (ce_x, ce_y) = rt
        .runtime()
        .find("bar-zone-card-center_end")
        .expect("center_end card before rclick");
    dispatch_pointer_button(rt, c_x, c_y, PointerButton::Primary, true);
    step_expect_frame(rt, "bar dnd rclick down");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_active()));
    rt.pointer_move(ce_x, ce_y);
    step_expect_frame(rt, "bar dnd rclick move");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_dragging()));
    dispatch_pointer_button(rt, ce_x, ce_y, PointerButton::Secondary, true);
    step_expect_frame(rt, "bar dnd rclick cancel");
    assert!(!rt.inspect_state(|s| s.bar_widget_drag.is_active()));
    release_cancelled_drag(rt, ce_x, ce_y);
}

fn drop_clock_over_nav_rail(rt: &mut Panel) {
    let (c_x, c_y) = rt
        .runtime()
        .find("bar-widget-drag-kylver.clock")
        .expect("clock drag handle before invalid drop");
    begin_drag(rt, (c_x, c_y), (80.0, 200.0), "bar dnd invalid");
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_dragging()));
    assert!(
        rt.inspect_state(|s| {
            s.bar_widget_drag
                .active
                .as_ref()
                .and_then(|a| a.drop_target)
                .is_none()
        }),
        "pointer over left rail must not match any bar zone"
    );
    dispatch_pointer_button(rt, 80.0, 200.0, PointerButton::Primary, false);
    step_expect_frame(rt, "bar dnd invalid release");
    assert!(!rt.inspect_state(|s| s.bar_widget_drag.is_active()));
}

fn move_audio_with_fallback_button(rt: &mut Panel, host: &InMemorySettingsHost) {
    click_control(rt, "bar-zone-card-right", "select Right zone");
    drain_layout(rt, "bar fallback right zone layout");
    click_control(rt, "bar-widget-drag-kylver.audio", "select audio widget");
    let (bx, by) = rt
        .runtime()
        .find("bar-selected-move-down")
        .expect("selected widget move down button");
    dispatch_pointer_button(rt, bx, by, PointerButton::Primary, true);
    step_expect_frame(rt, "bar fallback btn down");
    assert!(
        !rt.inspect_state(|s| s.bar_widget_drag.is_active()),
        "clicking fallback button must not start widget drag"
    );
    dispatch_pointer_button(rt, bx, by, PointerButton::Primary, false);
    step_expect_frame(rt, "bar fallback btn up");
    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after fallback button")
            .zone(BarZone::Right),
        &[
            "kylver.power".to_owned(),
            "kylver.audio".to_owned(),
            "kylver.tray".to_owned(),
        ]
    );
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "on_layout_tx live_only must produce zero stale-view warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
}

#[test]
fn bar_widget_drag_survives_same_page_nav_click_and_bar_reset() {
    let (host, state) = page_state(SettingsPage::Bar);

    let mut rt = tall_bar_panel(state);
    step_expect_frame(&mut rt, "bar reset/nav initial frame");
    drain_layout(&mut rt, "bar reset/nav drain layout frame");

    click_control(&mut rt, "settings-nav-bar", "same-page bar nav");
    assert_zone_rects(&mut rt, "same-page navigate_to(Bar)");
    let _ = rt.update_state(|state, _| {
        state.update_shell_config(|cfg| {
            cfg.bar.floating = true;
            cfg.bar.position = BarPosition::Bottom;
            cfg.bar.background = BarBackgroundMode::Glassy;
            cfg.bar.floating_margin_x = 20.0;
            cfg.bar.floating_margin_y = 12.0;
        });
        true
    });
    step_expect_frame(&mut rt, "post-floating frame");
    settle_drawer(&mut rt);
    drain_layout(&mut rt, "post-floating drain layout frame");
    drag_to_left(&mut rt, BarZone::Right, "kylver.media", "post-nav");
    drain_layout(&mut rt, "post-nav drain layout frame");
    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after post-nav drop")
            .contains("kylver.media"),
        Some(BarZone::Left)
    );

    click_control(&mut rt, "bar-layout-reset", "bar widget layout reset");
    drain_layout(&mut rt, "bar reset drain layout frame");
    assert_zone_rects(&mut rt, "after bar-layout-reset");
    let after = host.shell_config().bar;
    assert_eq!(after.layout, Some(kylver_settings::default_bar_layout()));
    assert!(after.floating && after.position == BarPosition::Bottom);
    assert!(after.background == BarBackgroundMode::Glassy);
    assert!(
        (after.floating_margin_x - 20.0).abs() < 1e-4
            && (after.floating_margin_y - 12.0).abs() < 1e-4
    );
    assert_eq!(
        host.reset_defaults_calls(),
        vec![Some("bar_layout".to_owned())]
    );
    drag_to_left(&mut rt, BarZone::Center, "kylver.clock", "post-reset");

    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("layout after post-reset drop")
            .contains("kylver.clock"),
        Some(BarZone::Left)
    );
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "live_only must produce zero stale-view warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
}

fn drag_to_left(rt: &mut Panel, source_zone: BarZone, widget: &str, context: &str) {
    click_control(
        rt,
        &format!("bar-zone-card-{}", source_zone.key()),
        &format!("{context} select zone"),
    );
    drain_layout(rt, &format!("{context} zone layout"));
    let handle = rt
        .runtime()
        .find(&format!("bar-widget-drag-{widget}"))
        .expect("drag handle");
    let left = rt
        .runtime()
        .find("bar-zone-card-left")
        .expect("left zone card");
    begin_drag(rt, handle, left, &format!("{context} drag"));
    assert!(rt.inspect_state(|s| s.bar_widget_drag.is_dragging()));
    dispatch_pointer_button(rt, left.0, left.1, PointerButton::Primary, false);
    step_expect_frame(rt, &format!("{context} drag drop"));
}

#[test]
fn windows_workspace_count_stepper_persists_clamps_clears_legacy_min_slots_and_searches_cleanly() {
    let host = Arc::new(InMemorySettingsHost::new());
    // Seed a legacy extension-local `min_slots` override so we verify the unified Settings
    // control clears it when updated.
    {
        let mut cfg = host.shell_config();
        let _ = cfg.extensions.set_extension_setting(
            "kylver.workspaces",
            "min_slots",
            serde_json::json!(7),
        );
        host.save_shell_config(&cfg).expect("seed legacy min_slots");
    }

    let state = SettingsState::new(
        Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
        SettingsPage::Windows,
    );
    assert_eq!(state.shell_config.workspace_count, 5);

    // Search keywords ("workspaces", "count", "slots") must match the Windows & Workspaces page.
    for query in ["workspaces", "count", "slots"] {
        assert!(
            kylver_settings::pages::windows::matches_search(&state, query),
            "Windows & Workspaces page search must match `{query}`"
        );
    }

    let mut rt = tall_bar_panel(state);
    let _ = step_expect_frame(&mut rt, "windows workspace count initial");

    // Clicking `+` increments workspace_count from 5 -> 6 and clears legacy min_slots.
    click_control(&mut rt, "windows-workspace-count-inc", "ws count inc");

    assert_eq!(host.shell_config().workspace_count, 6);
    assert!(
        host.shell_config()
            .extensions
            .extension_settings_json("kylver.workspaces")
            .get("min_slots")
            .is_none(),
        "updating unified workspace_count must clear legacy kylver.workspaces.min_slots override"
    );

    // Clicking `-` decrements workspace_count from 6 -> 5.
    click_control(&mut rt, "windows-workspace-count-dec", "ws count dec");
    assert_eq!(host.shell_config().workspace_count, 5);

    // Clamping bounds via SettingsState::set_workspace_count (0 -> 1, 99 -> 10).
    rt.update_state(|s, _| {
        s.set_workspace_count(99);
        true
    });
    let _ = step_expect_frame(&mut rt, "ws count max");
    assert_eq!(host.shell_config().workspace_count, 10);

    rt.update_state(|s, _| {
        s.set_workspace_count(0);
        true
    });
    let _ = step_expect_frame(&mut rt, "ws count min");
    assert_eq!(host.shell_config().workspace_count, 1);

    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "Windows & Workspaces page workspace count stepper must produce zero live_only_warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
}
