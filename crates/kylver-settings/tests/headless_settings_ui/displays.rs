// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::{OutputSummary, VrrMode};
use kylver_settings::{
    DISPLAY_REVERT_TIMEOUT_SECS, LogicalMonitorRect, NightLightSettings, snap_monitor_position,
};
use std::time::{Duration, Instant};

#[test]
fn displays_page_arrangement_snap_apply_revert_keep_night_light_and_backlight() {
    let (host, mut rt) = open_page(SettingsPage::Displays);
    let _ = step_expect_frame(&mut rt, "displays initial");
    establish_display_baseline(&mut rt);
    let snapped = snap_below_laptop(&mut rt);
    apply_rotated_display(&mut rt, snapped);
    revert_to_baseline(&mut rt, &host);
    reapply_and_tick_countdown(&mut rt, snapped);
    keep_rotated_display(&mut rt, &host, snapped);
    adjust_lighting(&mut rt, &host);
}

fn establish_display_baseline(rt: &mut Panel) {
    // Establish a 100% scale (scale_120 = 120) baseline on DP-1 so staging 150% (scale_120 = 180)
    // plus 90-degree rotation exercises a real scale + rotation delta through apply/revert/keep.
    let _ = rt.update_state(|state, _| {
        state.select_display("DP-1");
        state.update_display_draft("DP-1", |out| {
            out.scale_120 = 120;
            out.transform = 0;
        });
        state.apply_display_draft();
        state.keep_display_changes();
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.selected_display_draft().map(|o| o.name.clone())),
        Some("DP-1".to_owned())
    );
    step_expect_frame(rt, "displays baseline");
}

fn snap_below_laptop(rt: &mut Panel) -> (i32, i32) {
    let (snapped_x, snapped_y, expected_y) = rt.inspect_state(|s| {
        let edp = s
            .display_draft_outputs
            .iter()
            .find(|o| o.name == "eDP-1")
            .expect("eDP-1 output");
        let dp = s
            .display_draft_outputs
            .iter()
            .find(|o| o.name == "DP-1")
            .expect("DP-1 output");
        let edp_rect = LogicalMonitorRect::from_output(edp);
        let mut dragged = LogicalMonitorRect::from_output(dp);
        dragged.x = 10;
        dragged.y = edp_rect.height + 12;
        let (sx, sy) = snap_monitor_position(&dragged, std::slice::from_ref(&edp_rect));
        (sx, sy, edp_rect.height)
    });
    assert_eq!((snapped_x, snapped_y), (0, expected_y));
    (snapped_x, snapped_y)
}

fn stage_rotated_display(state: &mut SettingsState, (snapped_x, snapped_y): (i32, i32)) {
    // 150% scale and 90° rotation.
    state.update_display_draft("DP-1", |out| {
        out.x = snapped_x;
        out.y = snapped_y;
        out.scale_120 = 180;
        out.transform = 1;
    });
}

fn apply_rotated_display(rt: &mut Panel, snapped: (i32, i32)) {
    let _ = rt.update_state(|state, _| {
        stage_rotated_display(state, snapped);
        assert!(state.display_draft_has_changes());
        state.apply_display_draft();
        true
    });

    // Verify 15s revert safety banner is active and mounted in Rune tree.
    assert_eq!(
        rt.inspect_state(|s| s.display_revert_pending.as_ref().map(|p| p.remaining_secs)),
        Some(DISPLAY_REVERT_TIMEOUT_SECS)
    );
    step_expect_frame(rt, "displays with 15s revert banner");
    assert!(rt.runtime().find("displays-revert-safety-banner").is_some());
    assert!(rt.runtime().find("displays-revert-keep").is_some());
    assert!(rt.runtime().find("displays-revert-now").is_some());
}

fn persisted_dp(host: &InMemorySettingsHost, context: &str) -> OutputSummary {
    host.load_displays()
        .outputs
        .into_iter()
        .find(|o| o.name == "DP-1")
        .expect(context)
}

fn resolve_pending_change(rt: &mut Panel, action: fn(&mut SettingsState)) {
    let _ = rt.update_state(|state, _| {
        action(state);
        true
    });
    assert!(rt.inspect_state(|s| s.display_revert_pending.is_none()));
}

fn render_without_revert_banner(rt: &mut Panel, context: &str) {
    step_expect_frame(rt, context);
    assert!(rt.runtime().find("displays-revert-safety-banner").is_none());
}

fn revert_to_baseline(rt: &mut Panel, host: &InMemorySettingsHost) {
    resolve_pending_change(rt, SettingsState::revert_display_changes);
    let reverted_dp = persisted_dp(host, "DP-1 after revert");
    assert_eq!(reverted_dp.scale_120, 120);
    assert_eq!(reverted_dp.transform, 0);
    render_without_revert_banner(rt, "displays after revert now");
}

fn reapply_and_tick_countdown(rt: &mut Panel, snapped: (i32, i32)) {
    let _ = rt.update_state(|state, _| {
        stage_rotated_display(state, snapped);
        state.apply_display_draft();
        true
    });
    step_expect_frame(rt, "displays re-armed revert banner");
    let _ = rt.update_state(|state, _| {
        let future = Instant::now() + Duration::from_secs(3);
        assert!(state.tick_display_revert_countdown(future));
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.display_revert_pending.as_ref().map(|p| p.remaining_secs)),
        Some(DISPLAY_REVERT_TIMEOUT_SECS - 3)
    );
    step_expect_frame(rt, "displays countdown ticked");
}

fn keep_rotated_display(rt: &mut Panel, host: &InMemorySettingsHost, snapped: (i32, i32)) {
    resolve_pending_change(rt, SettingsState::keep_display_changes);
    let kept_dp = persisted_dp(host, "DP-1 after keep");
    assert_eq!((kept_dp.x, kept_dp.y), snapped);
    assert_eq!(kept_dp.scale_120, 180);
    assert_eq!(kept_dp.transform, 1);
    render_without_revert_banner(rt, "displays after keep changes");
}

fn adjust_lighting(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        let mut nl: NightLightSettings = state.displays.night_light.clone();
        nl.enabled = true;
        nl.mode = "manual".to_owned();
        nl.target_night_kelvin = 3800;
        state.set_night_light(nl);
        state.set_display_backlight(65);
        true
    });
    let disp = host.load_displays();
    assert_eq!(disp.night_light.target_night_kelvin, 3800);
    assert_eq!(disp.night_light.effective_kelvin, 3800);
    assert_eq!(disp.backlight.percent, 65);
    step_expect_frame(rt, "displays after night light and backlight");
}

#[test]
fn displays_page_surfaces_and_applies_high_refresh_modes() {
    let (host, mut rt) = open_page(SettingsPage::Displays);
    let _ = step_expect_frame(&mut rt, "displays high-refresh initial");

    // Select DP-1 (4K native with 240, 144, 120, 60 Hz modes).
    let _ = rt.update_state(|state, _| {
        state.select_display("DP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "displays high-refresh DP-1 selected");

    assert_eq!(
        rt.inspect_state(|s| s.selected_display_draft().map(|o| o.refresh_mhz)),
        Some(240_000)
    );
    assert!(rt.runtime().find("settings-row-displays-mode").is_some());
    assert!(
        rt.runtime()
            .find("settings-row-displays-refresh-rate")
            .is_some()
    );
    for idx in 0..4 {
        assert!(
            rt.runtime()
                .find(&format!("displays-refresh-rate-DP-1-{idx}"))
                .is_some(),
            "expected native refresh pill {idx} on DP-1"
        );
    }

    try_144hz_and_revert(&mut rt, &host);
    keep_1440p_mode(&mut rt, &host);
}

fn try_144hz_and_revert(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| out.refresh_mhz = 144_000);
        assert!(state.display_draft_has_changes());
        state.apply_display_draft();
        true
    });
    let applied_144 = persisted_dp(host, "DP-1 at 144 Hz");
    assert_eq!(applied_144.refresh_mhz, 144_000);
    step_expect_frame(rt, "displays DP-1 applied 144 Hz");
    assert!(rt.runtime().find("displays-revert-safety-banner").is_some());

    let _ = rt.update_state(|state, _| {
        state.revert_display_changes();
        true
    });
    let reverted_240 = persisted_dp(host, "DP-1 reverted to 240 Hz");
    assert_eq!(reverted_240.refresh_mhz, 240_000);
}

fn keep_1440p_mode(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| {
            out.width = 2560;
            out.height = 1440;
            out.refresh_mhz = 144_000;
        });
        state.apply_display_draft();
        state.keep_display_changes();
        true
    });
    step_expect_frame(rt, "displays DP-1 switched to 1440p@144Hz");
    assert!(rt.runtime().find("displays-refresh-rate-DP-1-0").is_some());
    assert!(rt.runtime().find("displays-refresh-rate-DP-1-1").is_some());
    assert!(rt.runtime().find("displays-refresh-rate-DP-1-2").is_none());

    let kept_1440p = persisted_dp(host, "DP-1 kept at 1440p@144Hz");
    assert_eq!(
        (kept_1440p.width, kept_1440p.height, kept_1440p.refresh_mhz),
        (2560, 1440, 144_000)
    );
}

#[test]
fn displays_page_vrr_control_handles_capable_and_unsupported_outputs() {
    let (host, mut rt) = open_page(SettingsPage::Displays);
    let _ = step_expect_frame(&mut rt, "displays VRR initial (eDP-1 unsupported)");

    // Default selected output is eDP-1 (vrr_capable = false): row is present with Unsupported
    // status and no interactive segment buttons.
    assert!(rt.runtime().find("settings-row-displays-vrr").is_some());
    assert!(rt.runtime().find("displays-vrr-eDP-1-0").is_none());
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "unexpected live_only_warnings on unsupported VRR display: {:?}",
        rt.runtime().live_only_warnings()
    );

    // Selecting DP-1 (vrr_capable = true) exposes all 3 VRR mode segments (Off / Fullscreen only / Always on).
    let _ = rt.update_state(|state, _| {
        state.select_display("DP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "displays VRR DP-1 selected");
    assert!(rt.runtime().find("settings-row-displays-vrr").is_some());
    for idx in 0..3 {
        assert!(
            rt.runtime()
                .find(&format!("displays-vrr-DP-1-{idx}"))
                .is_some(),
            "expected VRR segment {idx} on capable DP-1"
        );
    }

    apply_fullscreen_vrr(&mut rt, &host);
    keep_always_on_vrr(&mut rt, &host);

    // Runtime-only telemetry must not dirty the draft.
    let _ = rt.update_state(|state, _| {
        if let Some(dp) = state.displays.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.vrr_active = false;
        }
        assert!(!state.display_draft_has_changes());
        true
    });

    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "unexpected live_only_warnings after VRR interactions: {:?}",
        rt.runtime().live_only_warnings()
    );
}

fn apply_fullscreen_vrr(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| out.vrr = VrrMode::FullscreenOnly);
        assert!(state.display_draft_has_changes());
        state.apply_display_draft();
        true
    });
    let dp1_fs = persisted_dp(host, "DP-1 in FullscreenOnly");
    assert_eq!(dp1_fs.vrr, VrrMode::FullscreenOnly);
    assert!(!dp1_fs.vrr_active);
    step_expect_frame(rt, "displays VRR DP-1 FullscreenOnly applied");
    assert!(rt.runtime().find("displays-revert-safety-banner").is_some());
}

fn keep_always_on_vrr(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.update_display_draft("DP-1", |out| out.vrr = VrrMode::On);
        state.apply_display_draft();
        state.keep_display_changes();
        assert!(!state.display_draft_has_changes());
        true
    });
    let dp1_on = persisted_dp(host, "DP-1 in On");
    assert_eq!(dp1_on.vrr, VrrMode::On);
    assert!(dp1_on.vrr_active);
    render_without_revert_banner(rt, "displays VRR DP-1 On kept");
}

fn focused_element_key(rt: &Panel) -> Option<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| el.focused)
        .and_then(|el| el.key)
}

fn send_key(rt: &mut Panel, ev: KeyEvent, context: &str) {
    rt.runtime_mut().key(ev);
    step_expect_frame(rt, context);
}

fn assert_rect_inside_and_centered(rt: &Panel, key: &str, (vw, vh): (f32, f32), context: &str) {
    let (rect, opacity) = rt
        .runtime()
        .presented(key)
        .unwrap_or_else(|| panic!("{context}: missing presented rect for {key}"));
    assert!(opacity > 0.9, "{context}: {key} opacity was {opacity}");
    let [x, y, w, h] = rect;
    assert!(
        w > 0.0 && h > 0.0,
        "{context}: {key} had non-positive size {rect:?}"
    );
    assert!(
        x >= 0.0 && y >= 0.0 && x + w <= vw && y + h <= vh,
        "{context}: {key} rect {rect:?} escaped viewport {vw}x{vh}"
    );
    if key == "displays-revert-safety-banner" {
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        assert!(
            (cx - vw * 0.5).abs() <= 2.0 && (cy - vh * 0.5).abs() <= 2.0,
            "{context}: modal center ({cx}, {cy}) not centered in {vw}x{vh}"
        );
    }
}

fn assert_modal_visible_across_view(rt: &Panel, size: (f32, f32), context: &str) {
    for key in [
        "displays-revert-safety-banner",
        "displays-revert-keep",
        "displays-revert-now",
    ] {
        assert_rect_inside_and_centered(rt, key, size, context);
    }
}

fn scroll_and_apply_dp1_rotation(rt: &mut Panel, context: &str) {
    let _ = rt.update_state(|state, tx| {
        state.select_display("DP-1");
        state.update_display_draft("DP-1", |out| out.transform = 1);
        tx.scroll_into_view_in("settings-page-scroll", "displays-apply-changes");
        true
    });
    step_expect_frame(rt, &format!("{context}: scrolled to apply"));
    rt.runtime_mut().settle_all();
    step_expect_frame(rt, &format!("{context}: settled scroll"));
    click_control(rt, "displays-apply-changes", &format!("{context}: apply"));
    rt.runtime_mut().settle_all();
    step_expect_frame(rt, &format!("{context}: modal opened"));
}

fn assert_modal_focus_trap(rt: &mut Panel, label: &str) {
    assert_eq!(
        focused_element_key(rt).as_deref(),
        Some("displays-revert-keep"),
        "{label}: focus must move into confirmation modal on Apply"
    );
    send_key(rt, KeyEvent::from(Key::Tab), &format!("{label}: tab 1"));
    assert_eq!(
        focused_element_key(rt).as_deref(),
        Some("displays-revert-now"),
        "{label}: Tab must move focus to Revert Now"
    );
    send_key(rt, KeyEvent::from(Key::Tab), &format!("{label}: tab 2"));
    assert_eq!(
        focused_element_key(rt).as_deref(),
        Some("displays-revert-keep"),
        "{label}: Tab must trap and wrap back to Keep Changes"
    );
    send_key(
        rt,
        KeyEvent {
            key: Key::Tab,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        },
        &format!("{label}: shift+tab"),
    );
    assert_eq!(
        focused_element_key(rt).as_deref(),
        Some("displays-revert-now"),
        "{label}: Shift+Tab must trap and wrap to Revert Now"
    );
}

#[test]
fn displays_keep_changes_modal_stays_centered_and_keyboard_accessible() {
    let viewports = [
        ("960x720", (SETTINGS_WIDTH, SETTINGS_HEIGHT)),
        ("760x520", (MIN_WIDTH, MIN_HEIGHT)),
    ];
    for (label, size) in viewports {
        let (host, mut rt) = open_page_at_size(SettingsPage::Displays, size);
        step_expect_frame(&mut rt, &format!("{label}: initial"));

        scroll_and_apply_dp1_rotation(&mut rt, label);
        assert_eq!(persisted_dp(&host, label).transform, 1);
        assert_eq!(
            rt.inspect_state(|s| s.display_revert_pending.as_ref().map(|p| p.remaining_secs)),
            Some(DISPLAY_REVERT_TIMEOUT_SECS)
        );
        assert_modal_visible_across_view(&rt, size, &format!("{label}: initial modal"));
        assert_modal_focus_trap(&mut rt, label);

        dispatch_pointer_button(&mut rt, 8.0, 8.0, PointerButton::Primary, true);
        step_expect_frame(&mut rt, &format!("{label}: scrim click down"));
        dispatch_pointer_button(&mut rt, 8.0, 8.0, PointerButton::Primary, false);
        step_expect_frame(&mut rt, &format!("{label}: scrim click up"));
        assert!(
            rt.inspect_state(|s| s.display_revert_pending.is_some()),
            "{label}: clicking outside must not dismiss confirmation modal"
        );

        let _ = rt.update_state(|state, _| {
            state.navigate_to(SettingsPage::Appearance);
            true
        });
        step_expect_frame(&mut rt, &format!("{label}: switched to Appearance"));
        assert_modal_visible_across_view(&rt, size, &format!("{label}: across pages"));

        send_key(
            &mut rt,
            KeyEvent::from(Key::Escape),
            &format!("{label}: escape reverts"),
        );
        assert!(rt.inspect_state(|s| s.display_revert_pending.is_none()));
        assert!(!rt.inspect_state(|s| s.should_close));
        assert_eq!(
            persisted_dp(&host, &format!("{label}: after escape")).transform,
            0,
            "{label}: Escape must revert display changes"
        );
    }
}

#[test]
fn displays_keep_changes_modal_accept_and_timeout() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Displays, (MIN_WIDTH, MIN_HEIGHT));
    step_expect_frame(&mut rt, "accept/timeout: initial");

    scroll_and_apply_dp1_rotation(&mut rt, "accept");
    assert_eq!(
        focused_element_key(&rt).as_deref(),
        Some("displays-revert-keep")
    );
    send_key(&mut rt, KeyEvent::from(Key::Enter), "accept: enter");
    assert!(rt.inspect_state(|s| s.display_revert_pending.is_none()));
    assert_eq!(persisted_dp(&host, "after accept").transform, 1);
    render_without_revert_banner(&mut rt, "after accept");

    let _ = rt.update_state(|state, tx| {
        state.update_display_draft("DP-1", |out| out.transform = 2);
        tx.scroll_into_view_in("settings-page-scroll", "displays-apply-changes");
        true
    });
    step_expect_frame(&mut rt, "timeout: scrolled");
    rt.runtime_mut().settle_all();
    step_expect_frame(&mut rt, "timeout: settled");
    click_control(&mut rt, "displays-apply-changes", "timeout: apply");
    assert_eq!(persisted_dp(&host, "timeout applied").transform, 2);

    let _ = rt.update_state(|state, _| {
        let future = Instant::now() + Duration::from_secs(u64::from(DISPLAY_REVERT_TIMEOUT_SECS));
        assert!(state.tick_display_revert_countdown(future));
        true
    });
    assert!(rt.inspect_state(|s| s.display_revert_pending.is_none()));
    assert_eq!(
        persisted_dp(&host, "after timeout").transform,
        1,
        "countdown timeout must revert to previously kept configuration"
    );
    render_without_revert_banner(&mut rt, "after timeout");
}

fn open_hdr_profile_form(rt: &mut Panel, context: &str) {
    let _ = rt.update_state(|state, tx| {
        state.select_display("DP-1");
        tx.scroll_into_view_in("settings-page-scroll", "hdr-windows-add-btn");
        true
    });
    step_expect_frame(rt, &format!("{context}: scrolled to add button"));
    rt.runtime_mut().settle_all();
    step_expect_frame(rt, &format!("{context}: settled scroll"));
    click_control(rt, "hdr-windows-add-btn", &format!("{context}: open form"));
    rt.runtime_mut().settle_all();
    step_expect_frame(rt, &format!("{context}: form open"));
}

fn presented_rect(rt: &Panel, key: &str) -> [f32; 4] {
    rt.runtime()
        .presented(key)
        .unwrap_or_else(|| panic!("missing presented rect for {key}"))
        .0
}

fn element_text_snapshot(rt: &Panel, key: &str) -> String {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(key))
        .and_then(|el| el.label)
        .unwrap_or_default()
}

fn tree_has_text(rt: &Panel, needle: &str) -> bool {
    rt.runtime().elements().into_iter().any(|el| {
        !el.exiting
            && (el.text.as_deref().is_some_and(|t| t.contains(needle))
                || el.label.as_deref().is_some_and(|l| l.contains(needle)))
    })
}

fn scroll_to_key(rt: &mut Panel, key: &str, context: &str) {
    let key_owned = key.to_owned();
    let _ = rt.update_state(move |_state, tx| {
        tx.scroll_into_view_in("settings-page-scroll", key_owned);
        true
    });
    step_expect_frame(rt, &format!("{context}: scroll {key}"));
    rt.runtime_mut().settle_all();
    step_expect_frame(rt, &format!("{context}: settled {key}"));
}

fn assert_hdr_form_copy_and_single_plus(rt: &Panel) {
    let expected_copy = [
        "New HDR window profile",
        "App ID or glob",
        "Required",
        "Window title",
        "Display label",
        "Optional",
        "Only on this display",
        "LG Electronics 27GN950 \u{00B7} DP-1",
    ];
    for needle in expected_copy {
        assert!(tree_has_text(rt, needle), "missing expected copy: {needle}");
    }
    let create_label = element_text_snapshot(rt, "hdr-draft-create");
    assert_eq!(create_label, "Create Profile");
    assert!(
        !create_label.contains('+'),
        "Create Profile label must not duplicate the Plus icon: {create_label:?}"
    );
}

fn fill_hdr_draft(rt: &mut Panel, title: &str, label: &str, scoped: bool) {
    let title = title.to_owned();
    let label = label.to_owned();
    let _ = rt.update_state(move |state, _| {
        state
            .draft_edits
            .entry("hdr-draft-title".to_owned())
            .or_insert_with(|| rune::TextEdit::new(""))
            .replace_text(title);
        state
            .draft_edits
            .entry("hdr-draft-label".to_owned())
            .or_insert_with(|| rune::TextEdit::new(""))
            .replace_text(label);
        state.hdr_draft_output_scoped = scoped;
        true
    });
}

fn assert_inline_error_positioned_below_app_id(rt: &Panel) {
    let alert = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("hdr-draft-app-id-error"))
        .expect("inline alert element");
    assert_eq!(alert.role, "alert");
    assert!(tree_has_text(
        rt,
        kylver_settings::state::HDR_DRAFT_APP_ID_ERROR
    ));

    let app_rect = presented_rect(rt, "settings-text-hdr-draft-app-id");
    let err_rect = presented_rect(rt, "hdr-draft-app-id-error");
    let title_rect = presented_rect(rt, "settings-text-hdr-draft-title");
    assert!(
        err_rect[1] >= app_rect[1] + app_rect[3],
        "inline error {err_rect:?} must sit directly below App ID input {app_rect:?}"
    );
    assert!(
        err_rect[1] + err_rect[3] <= title_rect[1],
        "inline error {err_rect:?} must appear above Window title input {title_rect:?}"
    );
}

fn assert_blank_submit_rejected_inline(rt: &mut Panel) {
    let (save_err, app_err, rule_count) = rt.inspect_state(|s| {
        (
            s.save_error.clone(),
            s.hdr_draft_app_id_error,
            s.hdr.window_rules.len(),
        )
    });
    assert!(
        save_err.is_none(),
        "blank HDR submit must NOT set save_error"
    );
    assert!(rt.runtime().find("settings-error-banner").is_none());
    assert_eq!(
        app_err,
        Some(kylver_settings::state::HDR_DRAFT_APP_ID_ERROR)
    );
    assert_eq!(rule_count, 0, "blank submit must not create an HDR rule");
    assert_eq!(
        focused_element_key(rt).as_deref(),
        Some("settings-text-hdr-draft-app-id"),
        "invalid submit must move focus back to App ID or glob"
    );
    assert_inline_error_positioned_below_app_id(rt);
}

fn assert_create_profile_no_horizontal_shift(rt: &Panel, muted: ([f32; 4], [f32; 4])) {
    let create_ready = presented_rect(rt, "hdr-draft-create");
    let cancel_ready = presented_rect(rt, "hdr-draft-cancel");
    assert!(
        (create_ready[2] - muted.0[2]).abs() <= 0.01,
        "Create Profile width must not shift between empty ({:?}) and ready ({create_ready:?})",
        muted.0
    );
    assert!(
        (cancel_ready[0] - muted.1[0]).abs() <= 0.01,
        "Cancel must not shift horizontally between empty ({:?}) and ready ({cancel_ready:?})",
        muted.1
    );
}

#[test]
fn hdr_profile_validation_is_inline_accessible_and_preserves_draft() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Displays, (1440.0, 900.0));
    step_expect_frame(&mut rt, "hdr form: initial");

    let add_label = element_text_snapshot(&rt, "hdr-windows-add-btn");
    assert_eq!(add_label, "Add Window Profile");
    assert!(!add_label.contains('+'));
    assert!(!tree_has_text(&rt, "+ Add Window Profile"));

    open_hdr_profile_form(&mut rt, "hdr form");
    assert_hdr_form_copy_and_single_plus(&rt);
    assert_eq!(
        focused_element_key(&rt).as_deref(),
        Some("settings-text-hdr-draft-app-id")
    );

    fill_hdr_draft(&mut rt, "Grand Theft", "Gaming", true);
    scroll_to_key(&mut rt, "hdr-draft-create", "hdr form");
    click_control(&mut rt, "hdr-draft-create", "hdr form: blank submit");
    rt.runtime_mut().settle_all();
    step_expect_frame(&mut rt, "hdr form: after blank submit");

    assert_blank_submit_rejected_inline(&mut rt);
    let draft = rt.inspect_state(|s| {
        (
            s.draft_edits
                .get("hdr-draft-title")
                .map(|e| e.text.clone())
                .unwrap_or_default(),
            s.draft_edits
                .get("hdr-draft-label")
                .map(|e| e.text.clone())
                .unwrap_or_default(),
            s.hdr_draft_output_scoped,
        )
    });
    assert_eq!(draft, ("Grand Theft".to_owned(), "Gaming".to_owned(), true));
    let muted_rects = (
        presented_rect(&rt, "hdr-draft-create"),
        presented_rect(&rt, "hdr-draft-cancel"),
    );

    let _ = rt.update_state(|state, _| {
        state
            .draft_edits
            .entry("hdr-draft-app-id".to_owned())
            .or_insert_with(|| rune::TextEdit::new(""))
            .replace_text("mpv");
        state.sync_hdr_draft_app_id_error();
        true
    });
    step_expect_frame(&mut rt, "hdr form: error cleared on valid input");
    assert!(rt.inspect_state(|s| s.hdr_draft_app_id_error.is_none()));
    assert!(rt.runtime().find("hdr-draft-app-id-error").is_none());

    scroll_to_key(&mut rt, "hdr-draft-create", "hdr form: valid submit");
    assert_create_profile_no_horizontal_shift(&rt, muted_rects);
    click_control(&mut rt, "hdr-draft-create", "hdr form: create exact");
    assert!(rt.inspect_state(|s| !s.hdr_add_profile_open));
    assert!(rt.inspect_state(|s| s.hdr.window_rules.iter().any(|r| {
        r.matcher.app_id == kylver_tokens::hdr::MatchPattern::Exact("mpv".to_owned())
            && r.matcher.title
                == Some(kylver_tokens::hdr::MatchPattern::Exact(
                    "Grand Theft".to_owned(),
                ))
            && r.label == "Gaming"
            && r.matcher.output_name.as_deref() == Some("DP-1")
    })));
}

#[test]
fn hdr_profile_validates_on_blur_supports_glob_and_cancel_retry() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Displays, (1440.0, 900.0));
    step_expect_frame(&mut rt, "hdr blur: initial");

    open_hdr_profile_form(&mut rt, "hdr blur");
    assert_eq!(
        focused_element_key(&rt).as_deref(),
        Some("settings-text-hdr-draft-app-id")
    );
    assert!(rt.inspect_state(|s| s.hdr_draft_app_id_error.is_none()));

    send_key(&mut rt, KeyEvent::from(Key::Tab), "hdr blur: tab out");
    assert_eq!(
        focused_element_key(&rt).as_deref(),
        Some("settings-text-hdr-draft-title"),
        "blur validation must not trap focus away from Window title"
    );
    assert_eq!(
        rt.inspect_state(|s| s.hdr_draft_app_id_error),
        Some(kylver_settings::state::HDR_DRAFT_APP_ID_ERROR)
    );
    assert!(rt.runtime().find("hdr-draft-app-id-error").is_some());

    scroll_to_key(&mut rt, "hdr-draft-cancel", "hdr blur: cancel");
    click_control(&mut rt, "hdr-draft-cancel", "hdr blur: cancel click");
    assert!(rt.inspect_state(|s| !s.hdr_add_profile_open));
    assert!(rt.inspect_state(|s| s.hdr_draft_app_id_error.is_none()));

    open_hdr_profile_form(&mut rt, "hdr blur: reopen");
    assert!(rt.inspect_state(|s| s.hdr_draft_app_id_error.is_none()));
    assert!(rt.runtime().find("hdr-draft-app-id-error").is_none());

    let _ = rt.update_state(|state, _| {
        state
            .draft_edits
            .entry("hdr-draft-app-id".to_owned())
            .or_insert_with(|| rune::TextEdit::new(""))
            .replace_text("steam_app_*");
        state.sync_hdr_draft_app_id_error();
        true
    });
    scroll_to_key(&mut rt, "hdr-draft-create", "hdr glob: submit");
    click_control(&mut rt, "hdr-draft-create", "hdr glob: create");
    assert!(rt.inspect_state(|s| s.hdr.window_rules.iter().any(|r| {
        r.matcher.app_id == kylver_tokens::hdr::MatchPattern::Glob("steam_app_*".to_owned())
    })));
}

#[test]
fn hdr_profile_validation_is_independent_of_display_draft_and_recovery() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Displays, (1440.0, 900.0));
    step_expect_frame(&mut rt, "hdr indep: initial");

    let _ = rt.update_state(|state, _| {
        state.select_display("DP-1");
        state.update_display_draft("DP-1", |out| out.transform = 1);
        assert!(state.display_draft_has_changes());
        state.hdr_add_profile_open = true;
        state.add_custom_hdr_profile();
        true
    });
    let state_after_invalid = rt.inspect_state(|s| {
        (
            s.display_draft_has_changes(),
            s.save_error.is_none(),
            s.hdr_draft_app_id_error,
        )
    });
    assert_eq!(
        state_after_invalid,
        (
            true,
            true,
            Some(kylver_settings::state::HDR_DRAFT_APP_ID_ERROR)
        )
    );
    assert_eq!(persisted_dp(&host, "before apply").transform, 0);

    let _ = rt.update_state(|state, _| {
        state.apply_display_draft();
        true
    });
    let pending_before =
        rt.inspect_state(|s| s.display_revert_pending.as_ref().map(|p| p.remaining_secs));
    assert_eq!(pending_before, Some(DISPLAY_REVERT_TIMEOUT_SECS));

    let _ = rt.update_state(|state, _| {
        state.add_custom_hdr_profile();
        true
    });
    let after_second_invalid = rt.inspect_state(|s| {
        (
            s.display_revert_pending.as_ref().map(|p| p.remaining_secs),
            s.save_error.is_none(),
        )
    });
    assert_eq!(
        after_second_invalid,
        (Some(DISPLAY_REVERT_TIMEOUT_SECS), true)
    );
    assert_eq!(persisted_dp(&host, "after invalid hdr submit").transform, 1);
}

#[test]
fn hdr_profile_layout_responsive_and_square_mode() {
    let (_host, mut wide) = open_page_at_size(SettingsPage::Displays, (1440.0, 900.0));
    open_hdr_profile_form(&mut wide, "hdr wide");
    scroll_to_key(&mut wide, "hdr-draft-create", "hdr wide");
    click_control(&mut wide, "hdr-draft-create", "hdr wide: blank submit");
    let wide_title = presented_rect(&wide, "settings-text-hdr-draft-title");
    let wide_label = presented_rect(&wide, "settings-text-hdr-draft-label");
    assert!(
        (wide_title[1] - wide_label[1]).abs() <= 1.5 && wide_label[0] > wide_title[0],
        "at 1440x900 Window title ({wide_title:?}) and Display label ({wide_label:?}) must sit side-by-side"
    );

    let (_host, mut narrow) = open_page_at_size(SettingsPage::Displays, (820.0, 720.0));
    let _ = narrow.update_state(|state, _| {
        state.patch_theme(ThemeOverride {
            roundness: Some(0.0),
            ..ThemeOverride::default()
        });
        state.select_display("DP-1");
        state.hdr_add_profile_open = true;
        state.add_custom_hdr_profile();
        true
    });
    step_expect_frame(&mut narrow, "hdr compact square: initial");
    scroll_to_key(&mut narrow, "hdr-draft-app-id-field", "hdr compact square");
    let narrow_title = presented_rect(&narrow, "settings-text-hdr-draft-title");
    let narrow_label = presented_rect(&narrow, "settings-text-hdr-draft-label");
    assert!(
        narrow_label[1] > narrow_title[1] + narrow_title[3]
            && (narrow_label[0] - narrow_title[0]).abs() <= 1.5,
        "below 880px Window title ({narrow_title:?}) and Display label ({narrow_label:?}) must stack cleanly"
    );
    let square_radius = narrow.inspect_state(|s| s.look.round(8.0));
    assert_eq!(square_radius, 0.0);
    assert!(narrow.runtime().find("hdr-draft-app-id-error").is_some());
    assert!(tree_has_text(
        &narrow,
        "LG Electronics 27GN950 \u{00B7} DP-1"
    ));
}
