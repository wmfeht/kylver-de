// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use kylver_protocol::ipc::{
    HdrCommand, HdrPresetTarget, HdrSaveScope, MonitorCommand, OutputSummary, TearingPolicy,
    VrrMode, WindowSummary,
};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::hdr::{
    CaptureHdrPatch, ClearableF32, HdrContentPatch, HdrMetadataMode, HdrPatchField, MatchPattern,
    OutputBpc, OutputHdrPatch, RecordingColorMode, ScreenshotColorMode, SdrPatchField,
    SdrToHdrPatch, WindowHdrMatcher, WindowHdrRule,
};

use super::*;
use crate::host::{
    InMemorySettingsHost, KylverSettingsHost, build_monitor_set_command,
    order_display_layout_commands,
};
use crate::pages::system;
use crate::state::{DISPLAY_REVERT_TIMEOUT_SECS, SettingsPage, parse_page_target};
use crate::watcher::ConfigChange;
use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

fn new_host_and_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let state = SettingsState::new(trait_host, SettingsPage::Displays);
    (host, state)
}

fn find_output<'a>(outputs: &'a [OutputSummary], name: &str) -> &'a OutputSummary {
    outputs
        .iter()
        .find(|o| o.name == name)
        .unwrap_or_else(|| panic!("missing output `{name}`"))
}

#[test]
fn order_display_layout_commands_wires_hdr_enabled_and_suppresses_popover() {
    let mut dp = OutputSummary {
        name: "DP-1".to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 120_000,
        enabled: true,
        hdr_capable: true,
        hdr_enabled: true,
        ..OutputSummary::default()
    };
    let edp = OutputSummary {
        name: "eDP-1".to_owned(),
        width: 2560,
        height: 1600,
        refresh_mhz: 120_000,
        enabled: false,
        hdr_capable: true,
        hdr_enabled: true, // Confirmed HDR retained on disabled panel must pass `hdr: None`.
        ..OutputSummary::default()
    };
    let cmds = order_display_layout_commands(&[edp, dp.clone()]).expect("valid layout");
    assert_eq!(cmds.len(), 2);
    assert!(matches!(
        &cmds[0],
        MonitorCommand::Set {
            name,
            hdr: Some(true),
            confirm: false,
            suppress_confirm_popover: true,
            ..
        } if name == "DP-1"
    ));
    assert!(matches!(
        &cmds[1],
        MonitorCommand::Set {
            name,
            enabled: Some(false),
            hdr: None,
            confirm: false,
            suppress_confirm_popover: true,
            ..
        } if name == "eDP-1"
    ));

    dp.hdr_enabled = false;
    let off_cmd = build_monitor_set_command(&dp, true, true);
    assert!(matches!(
        off_cmd,
        MonitorCommand::Set {
            hdr: Some(false),
            confirm: true,
            suppress_confirm_popover: true,
            ..
        }
    ));
}

#[test]
fn binary_hdr_switch_is_disabled_when_output_disabled() {
    let (host, mut state) = new_host_and_state();
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.enabled = false;
            dp.hdr_capable = true;
            dp.hdr_enabled = true;
        }
    });
    state.refresh_displays();
    state.select_display("DP-1");

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("step frame");
    let (x, y) = rt
        .runtime()
        .find("displays-hdr-toggle-DP-1")
        .expect("HDR toggle switch must mount");
    // Clicking a disabled switch must NOT mutate hdr_enabled in the staged draft.
    rt.pointer_button(x, y, rune::PointerButton::Primary, true);
    rt.pointer_button(x, y, rune::PointerButton::Primary, false);
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("step frame after click");
    assert!(
        rt.inspect_state(|s| s.selected_display_draft().expect("dp").hdr_enabled),
        "disabled HDR switch must ignore pointer toggles (retaining initial confirmed true)"
    );
    // Also verify from initial false state that clicking stays false.
    let _ = rt.update_state(|s, _| {
        s.update_display_draft("DP-1", |o| o.hdr_enabled = false);
        true
    });
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("step frame false");
    let (x, y) = rt
        .runtime()
        .find("displays-hdr-toggle-DP-1")
        .expect("HDR toggle switch must mount");
    rt.pointer_button(x, y, rune::PointerButton::Primary, true);
    rt.pointer_button(x, y, rune::PointerButton::Primary, false);
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("step frame after false click");
    assert!(
        !rt.inspect_state(|s| s.selected_display_draft().expect("dp").hdr_enabled),
        "disabled HDR switch must ignore pointer toggles when unchecked"
    );
}

#[test]
fn display_draft_has_changes_ignores_readonly_telemetry_and_syncs_while_dirty() {
    let (host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    assert!(!state.display_draft_has_changes());

    // Mutate only read-only VRR/HDR telemetry fields live.
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.vrr_active = true;
            dp.hdr_active = true;
            dp.effective_peak_nits = 1200;
            dp.output_bpc = 12;
            dp.edid_max_luminance_nits = Some(1200);
            dp.edid_max_fall_nits = Some(500);
            dp.edid_min_luminance_10000th_nits = Some(5);
            dp.hdr_revert_remaining_secs = Some(12);
        }
    });
    assert!(state.poll_displays());
    assert!(
        !state.display_draft_has_changes(),
        "read-only telemetry must never mark draft dirty"
    );

    // Now dirty an editable field (x position) and verify subsequent telemetry updates sync into
    // the dirty draft without wiping the staged x edit.
    state.update_display_draft("DP-1", |o| o.x += 120);
    assert!(state.display_draft_has_changes());
    let expected_x = state.selected_display_draft().expect("dp").x;
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.effective_peak_nits = 900;
            dp.output_bpc = 10;
            dp.hdr_active = false;
        }
    });
    assert!(state.poll_displays());
    let draft = state.selected_display_draft().expect("draft");
    assert_eq!(draft.x, expected_x);
    assert_eq!(draft.effective_peak_nits, 900);
    assert_eq!(draft.output_bpc, 10);
    assert!(!draft.hdr_active);

    // Toggling staged hdr_enabled DOES mark draft dirty.
    state.reset_display_draft();
    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    assert!(state.display_draft_has_changes());
}

#[test]
fn display_draft_reconciles_hotplug_unplug_mirror_and_drag_state() {
    let (host, mut state) = new_host_and_state();
    host.mutate_displays(|d| {
        let base = find_output(&d.outputs, "DP-1").clone();
        d.outputs = vec![
            base.clone(),
            OutputSummary {
                name: "DP-2".to_owned(),
                x: base.x + base.width as i32,
                ..base
            },
        ];
    });
    state.refresh_displays();
    state.select_display("DP-2");

    state.update_display_draft("DP-1", |o| {
        o.x = 120;
        o.mirror_of = Some("DP-2".to_owned());
    });
    state.display_canvas_state.dragging_name = Some("DP-2".to_owned());
    state.display_canvas_state.drag_preview_logical = Some((500, 0));
    assert!(state.display_draft_has_changes());

    host.mutate_displays(|d| {
        let dp1 = find_output(&d.outputs, "DP-1").clone();
        let hdmi = OutputSummary {
            name: "HDMI-A-1".to_owned(),
            x: dp1.width as i32,
            effective_peak_nits: 600,
            ..dp1.clone()
        };
        let mut live_dp1 = dp1;
        live_dp1.effective_peak_nits = 800;
        d.outputs = vec![hdmi, live_dp1];
    });
    assert!(state.poll_displays());

    let draft_names: Vec<&str> = state
        .display_draft_outputs
        .iter()
        .map(|o| o.name.as_str())
        .collect();
    assert_eq!(draft_names, vec!["HDMI-A-1", "DP-1"]);
    let dp1_draft = find_output(&state.display_draft_outputs, "DP-1");
    assert_eq!(dp1_draft.x, 120);
    assert_eq!(dp1_draft.effective_peak_nits, 800);
    assert_eq!(dp1_draft.mirror_of, None);
    assert_eq!(
        find_output(&state.display_draft_outputs, "HDMI-A-1").effective_peak_nits,
        600
    );
    assert_eq!(
        state.selected_display_connector.as_deref(),
        Some("HDMI-A-1")
    );
    assert_eq!(state.display_canvas_state.dragging_name, None);
    assert_eq!(state.display_canvas_state.drag_preview_logical, None);

    host.mutate_displays(|d| d.outputs.clear());
    assert!(state.poll_displays());
    assert!(state.display_draft_outputs.is_empty());
    assert_eq!(state.selected_display_connector, None);
}

#[test]
fn sync_compositor_hdr_revert_sanitizes_baseline_never_shortens_local_and_never_escalates() {
    let (host, mut state) = new_host_and_state();

    // 1. Fresh mirror from None sanitizes `hdr_enabled = false` in `previous_outputs`.
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.hdr_enabled = true;
            dp.hdr_active = true;
            dp.hdr_revert_remaining_secs = Some(14);
        }
    });
    assert!(state.poll_displays());
    let pending = state.display_revert_pending.as_ref().expect("pending");
    assert!(!pending.has_local_non_hdr_changes);
    assert_eq!(pending.remaining_secs, 14);
    assert!(pending.compositor_hdr_outputs.contains("DP-1"));
    assert!(!find_output(&pending.previous_outputs, "DP-1").hdr_enabled);

    // 2. External change on sibling output during pure-compositor countdown MUST NOT escalate
    // `has_local_non_hdr_changes`.
    host.mutate_displays(|d| {
        if let Some(edp) = d.outputs.iter_mut().find(|o| o.name == "eDP-1") {
            edp.scale_120 = 150;
        }
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.hdr_revert_remaining_secs = Some(9);
        }
    });
    assert!(state.poll_displays());
    let pending = state.display_revert_pending.as_ref().expect("pending");
    assert!(!pending.has_local_non_hdr_changes);
    assert_eq!(pending.remaining_secs, 9);

    // 3. `tick_display_revert_countdown` at 0s polls instead of firing revert_monitor on pure HDR.
    host.clear_recorded_monitor_commands();
    let t0 = pending.last_tick;
    assert!(state.tick_display_revert_countdown(t0 + Duration::from_secs(9)));
    assert!(
        host.recorded_monitor_commands().is_empty(),
        "pure-compositor countdown reaching 0s must poll instead of calling revert_monitor"
    );

    // 4. External confirm clears banner even when `poll_displays` sees `next == self.displays`.
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.hdr_revert_remaining_secs = None;
        }
    });
    state.displays = host.load_displays();
    assert!(
        state.poll_displays(),
        "poll_displays must still call sync_compositor_hdr_revert_state when next == self.displays"
    );
    assert!(state.display_revert_pending.is_none());

    // 5. Local countdown is never shortened by a shorter sibling HDR countdown, and external HDR
    // confirm while non-HDR edit (4K != 1080p) remains updates ONLY previous_outputs.hdr_enabled.
    let (host, mut state) = new_host_and_state();
    state.update_display_draft("DP-1", |o| {
        o.width = 2560;
        o.height = 1440;
    });
    state.apply_display_draft();
    let pending = state
        .display_revert_pending
        .as_ref()
        .expect("local pending");
    assert!(pending.has_local_non_hdr_changes);
    assert_eq!(pending.remaining_secs, DISPLAY_REVERT_TIMEOUT_SECS);
    let base_w = find_output(&pending.previous_outputs, "DP-1").width;
    assert_eq!(base_w, 3840);

    // External HDR turns ON on DP-1 with shorter 4s countdown.
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.hdr_enabled = true;
            dp.hdr_active = true;
            dp.hdr_revert_remaining_secs = Some(4);
        }
    });
    state.refresh_displays();
    let pending = state.display_revert_pending.as_ref().expect("pending");
    assert_eq!(pending.remaining_secs, DISPLAY_REVERT_TIMEOUT_SECS);
    assert!(pending.pre_hdr_local_revert_outputs.contains("DP-1"));

    // External confirm settles DP-1 HDR while 1440p != 4K remains.
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.hdr_revert_remaining_secs = None;
        }
    });
    state.refresh_displays();
    let pending = state
        .display_revert_pending
        .as_ref()
        .expect("still pending");
    assert!(pending.compositor_hdr_outputs.is_empty());
    assert!(pending.pre_hdr_local_revert_outputs.is_empty());
    assert!(pending.has_local_non_hdr_changes);
    let base_dp = find_output(&pending.previous_outputs, "DP-1");
    assert_eq!(base_dp.width, 3840, "non-HDR baseline must stay intact");
    assert!(base_dp.hdr_enabled, "settled HDR polarity must update");
}

#[test]
fn shared_countdown_waits_for_paused_compositor_and_reports_hotplug_rollback() {
    let (host, mut state) = new_host_and_state();
    let baseline = host.load_displays().outputs;
    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    state.update_display_draft("eDP-1", |o| o.transform = 1);
    state.apply_display_draft();
    host.clear_recorded_monitor_commands();
    let t0 = state
        .display_revert_pending
        .as_ref()
        .expect("pending")
        .last_tick;
    assert!(state.tick_display_revert_countdown(t0 + Duration::from_secs(60)));
    assert!(host.recorded_monitor_commands().is_empty());
    assert!(state.display_revert_pending.is_some());

    host.mutate_displays(|d| {
        d.outputs = baseline;
        d.outputs.push(OutputSummary {
            name: "HDMI-A-9".to_owned(),
            width: 1920,
            height: 1080,
            enabled: true,
            ..OutputSummary::default()
        });
    });
    assert!(state.poll_displays());
    assert!(state.display_revert_pending.is_none());
    assert!(
        state
            .status_banner
            .as_deref()
            .is_some_and(|msg| msg.starts_with("Displays changed"))
    );
}

#[test]
fn hotplug_banner_covers_swaps_and_leftover_differences_but_not_empty_polls() {
    let banner_after = |mutate: fn(&mut Vec<OutputSummary>)| {
        let (host, mut state) = new_host_and_state();
        let baseline = host.load_displays().outputs;
        state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
        state.update_display_draft("eDP-1", |o| o.transform = 1);
        state.apply_display_draft();
        host.mutate_displays(|d| {
            d.outputs = baseline;
            mutate(&mut d.outputs);
        });
        let _ = state.poll_displays();
        state
            .status_banner
            .as_deref()
            .is_some_and(|msg| msg.starts_with("Displays changed"))
    };
    assert!(!banner_after(Vec::clear));
    assert!(banner_after(|outputs| {
        for out in outputs.iter_mut().filter(|o| o.name == "eDP-1") {
            out.serial = "swapped".to_owned();
            out.transform = 2;
        }
    }));
}

#[test]
fn apply_display_draft_recomputes_pre_hdr_and_surfaces_partial_failure() {
    let (host, mut state) = new_host_and_state();

    // Pure HDR ON after an externally-initiated countdown preserves SDR baseline.
    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    state.apply_display_draft();
    let p = state.display_revert_pending.as_ref().expect("pending");
    assert!(!p.has_local_non_hdr_changes);
    assert!(p.pre_hdr_local_revert_outputs.is_empty());
    assert!(p.compositor_hdr_outputs.contains("DP-1"));
    assert!(!find_output(&p.previous_outputs, "DP-1").hdr_enabled);

    // Combined 1440p + HDR ON sets pre_hdr_local_revert_outputs = {"DP-1"}.
    state.update_display_draft("DP-1", |o| {
        o.width = 2560;
        o.height = 1440;
    });
    state.apply_display_draft();
    let p = state.display_revert_pending.as_ref().expect("pending");
    assert!(p.has_local_non_hdr_changes);
    assert!(p.pre_hdr_local_revert_outputs.contains("DP-1"));

    // Second Apply restoring 4K + HDR ON immediately clears DP-1 from pre_hdr_local_revert_outputs.
    state.update_display_draft("DP-1", |o| {
        o.width = 3840;
        o.height = 2160;
    });
    state.apply_display_draft();
    let p = state.display_revert_pending.as_ref().expect("pending");
    assert!(!p.has_local_non_hdr_changes);
    assert!(p.pre_hdr_local_revert_outputs.is_empty());

    // Turning unconfirmed HDR back OFF clears display_revert_pending cleanly.
    state.update_display_draft("DP-1", |o| o.hdr_enabled = false);
    state.apply_display_draft();
    assert!(state.display_revert_pending.is_none());

    // Partial failure: DP-1 (independent) enables HDR first, then eDP-1 (disabled, ordered last)
    // fails -> DP-1 is rolled back to SDR baseline, error recorded, draft stays dirty, and no
    // revert banner remains pending.
    host.set_monitor_set_error("eDP-1", Some("modeset busy".to_owned()));
    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    state.update_display_draft("eDP-1", |o| o.enabled = false);
    state.apply_display_draft();
    assert_eq!(state.save_error.as_deref(), Some("modeset busy"));
    assert!(state.display_draft_has_changes());
    assert!(state.display_revert_pending.is_none());
    let live = host.load_displays();
    let dp1 = find_output(&live.outputs, "DP-1");
    assert!(!dp1.hdr_enabled);
    assert!(dp1.hdr_revert_remaining_secs.is_none());
}

#[test]
fn keep_and_three_phase_revert_handle_errors_and_preserve_order() {
    // 1. keep_display_changes surfaces error and re-surfaces banner on failure.
    let (host, mut state) = new_host_and_state();
    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    state.apply_display_draft();
    host.set_confirm_monitor_error("DP-1", Some("IPC timeout".to_owned()));
    state.keep_display_changes();
    assert_eq!(state.save_error.as_deref(), Some("IPC timeout"));
    assert_ne!(state.status_banner.as_deref(), Some("Display changes kept"));
    assert!(
        state.display_revert_pending.is_some(),
        "still-pending HDR output must re-surface revert banner"
    );
    host.set_confirm_monitor_error("DP-1", None);
    state.keep_display_changes();
    assert_eq!(state.status_banner.as_deref(), Some("Display changes kept"));
    assert!(state.display_revert_pending.is_none());

    // 2. Pure-compositor revert runs ONLY Phase 2 (`MonitorCommand::Revert`).
    let (host, mut state) = new_host_and_state();
    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    state.apply_display_draft();
    host.clear_recorded_monitor_commands();
    state.revert_display_changes();
    let cmds = host.recorded_monitor_commands();
    assert_eq!(cmds.len(), 1);
    assert!(matches!(&cmds[0], MonitorCommand::Revert { name } if name == "DP-1"));

    // 3. Combined active swap (DP-1 HDR ON + eDP-1 disabled) executes strict 3-phase revert with
    // `confirm: true, suppress_confirm_popover: true`.
    let (host, mut state) = new_host_and_state();
    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    state.update_display_draft("eDP-1", |o| o.enabled = false);
    state.apply_display_draft();
    host.clear_recorded_monitor_commands();
    state.revert_display_changes();
    let cmds = host.recorded_monitor_commands();
    assert!(
        matches!(
            cmds.first(),
            Some(MonitorCommand::Set {
                name,
                enabled: Some(true),
                hdr: Some(false),
                confirm: true,
                suppress_confirm_popover: true,
                ..
            }) if name == "eDP-1"
        ),
        "Phase 1 must restore independent eDP-1 first: {cmds:?}"
    );
    assert!(
        matches!(
            cmds.get(1),
            Some(MonitorCommand::Revert { name }) if name == "DP-1"
        ),
        "Phase 2 must revert pending HDR DP-1: {cmds:?}"
    );
    assert!(!find_output(&host.load_displays().outputs, "DP-1").hdr_enabled);
    assert!(find_output(&host.load_displays().outputs, "eDP-1").enabled);
}

#[cfg(feature = "wayland")]
#[test]
fn hdr_poll_throttle_ticks_strictly_at_one_hz() {
    let t0 = std::time::Instant::now();
    assert!(!crate::wayland_app::should_poll_hdr_revert(false, None, t0));
    assert!(crate::wayland_app::should_poll_hdr_revert(true, None, t0));
    assert!(!crate::wayland_app::should_poll_hdr_revert(
        true,
        Some(t0),
        t0 + Duration::from_millis(500)
    ));
    assert!(crate::wayland_app::should_poll_hdr_revert(
        true,
        Some(t0),
        t0 + Duration::from_secs(1)
    ));
}

#[test]
fn lighting_badge_and_brightness_hints_follow_exact_hdr_gating() {
    // 1. Daytime (!nl.active) hides "Linear HDR GPU" even with enabled && hdr_active.
    let (host, mut state) = new_host_and_state();
    host.mutate_displays(|d| {
        d.night_light.enabled = true;
        d.night_light.active = false;
        d.night_light.hardware_ctm_active = false;
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.enabled = true;
            dp.hdr_enabled = true;
            dp.hdr_active = true;
        }
    });
    state.refresh_displays();
    state.select_display("DP-1");
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("frame");
    assert!(
        rt.runtime()
            .find("displays-night-light-linear-hdr-badge")
            .is_none()
    );
    assert!(rt.runtime().find("displays-hdr-ddc-hint-DP-1").is_some());

    // 2. Disabled display with confirmed hdr_enabled=true & hdr_active=false hides badge.
    let (host, mut state) = new_host_and_state();
    host.mutate_displays(|d| {
        d.night_light.enabled = true;
        d.night_light.active = true;
        d.night_light.hardware_ctm_active = false;
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.enabled = false;
            dp.hdr_enabled = true;
            dp.hdr_active = false;
        }
    });
    state.refresh_displays();
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("frame");
    assert!(
        rt.runtime()
            .find("displays-night-light-linear-hdr-badge")
            .is_none()
    );

    // 3. Active HDR + active Night Light (even with hardware_ctm_active = false) renders badge.
    let (host, mut state) = new_host_and_state();
    host.mutate_displays(|d| {
        d.night_light.enabled = true;
        d.night_light.active = true;
        d.night_light.hardware_ctm_active = false;
        if let Some(edp) = d.outputs.iter_mut().find(|o| o.name == "eDP-1") {
            edp.hdr_capable = true;
            edp.hdr_enabled = true;
            edp.hdr_active = true;
        }
    });
    state.refresh_displays();
    state.select_display("eDP-1");
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("frame");
    assert!(
        rt.runtime()
            .find("displays-night-light-linear-hdr-badge")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("displays-hdr-backlight-hint-eDP-1")
            .is_some()
    );
}

#[test]
fn calibration_dimmer_metadata_capture_and_window_accordion_clear_fields() {
    let (host, mut state) = new_host_and_state();
    state.select_display("DP-1");

    // 25-100% dimmer + Auto EDID/Manual + bpc + peak cap + desktop white link.
    state.update_hdr_output(
        "DP-1",
        OutputHdrPatch {
            global_hdr_luminance_scale: Some(0.60),
            hdr_metadata_mode: Some(HdrMetadataMode::Manual),
            output_bpc: Some(OutputBpc::Bpc12),
            link_desktop_to_sdr_default: Some(false),
            desktop_sdr_white_nits: Some(160.0),
            output_max_nits_clamp: Some(ClearableF32::Value(600.0)),
            ..OutputHdrPatch::default()
        },
    );
    let cfg = state.hdr_output_config("DP-1");
    assert!((cfg.global_hdr_luminance_scale - 0.60).abs() < 1e-4);
    assert_eq!(cfg.hdr_metadata_mode, HdrMetadataMode::Manual);
    assert_eq!(cfg.output_bpc, OutputBpc::Bpc12);
    assert!(!cfg.link_desktop_to_sdr_default);
    assert!((cfg.desktop_sdr_white_nits - 160.0).abs() < 1e-4);
    assert_eq!(cfg.output_max_nits_clamp, ClearableF32::Value(600.0));

    // Apply preset to DP-1.
    state.apply_hdr_preset(
        HdrPresetTarget::Output {
            name: "DP-1".to_owned(),
        },
        "cinema",
    );
    assert_eq!(
        state.hdr_output_config("DP-1").sdr_defaults.sdr_white_nits,
        Some(120.0)
    );

    // Capture & Streaming controls.
    state.update_hdr_capture(CaptureHdrPatch {
        screenshot_mode: Some(ScreenshotColorMode::HdrOnly),
        recording_color_mode: Some(RecordingColorMode::Hdr10),
        sdr_tonemap_white_nits: Some(ClearableF32::Value(180.0)),
        bypass_sdr_to_hdr_on_window_capture: Some(false),
    });
    assert_eq!(
        state.hdr.capture.screenshot_mode,
        ScreenshotColorMode::HdrOnly
    );
    assert_eq!(
        state.hdr.capture.recording_color_mode,
        RecordingColorMode::Hdr10
    );
    assert_eq!(
        state.hdr.capture.sdr_tonemap_white_nits,
        ClearableF32::Value(180.0)
    );
    assert!(!state.hdr.capture.bypass_sdr_to_hdr_on_window_capture);

    // Per-window saved rule & live session window with `clear_fields`.
    host.set_hdr_open_windows(vec![WindowSummary {
        id: 42,
        app_id: "mpv".to_owned(),
        title: "Demo HDR".to_owned(),
        output_name: "DP-1".to_owned(),
        has_hdr_override: true,
        hdr_override_source: "session-override".to_owned(),
        ..WindowSummary::default()
    }]);
    state.upsert_hdr_rule(WindowHdrRule {
        id: "game-1".to_owned(),
        label: "Game".to_owned(),
        enabled: true,
        matcher: WindowHdrMatcher {
            app_id: MatchPattern::Exact("game".to_owned()),
            title: None,
            output_name: Some("DP-1".to_owned()),
            output_serial: None,
        },
        sdr: SdrToHdrPatch {
            sdr_white_nits: Some(260.0),
            ..SdrToHdrPatch::default()
        },
        hdr: HdrContentPatch {
            exposure_ev: Some(0.25),
            ..HdrContentPatch::default()
        },
        session_gen: 0,
    });
    state.refresh_hdr();
    state.update_hdr_window_override(
        42,
        Some(SdrToHdrPatch {
            sdr_white_nits: Some(280.0),
            ..SdrToHdrPatch::default()
        }),
        Some(HdrContentPatch {
            exposure_ev: Some(0.5),
            ..HdrContentPatch::default()
        }),
    );
    state.clear_hdr_window_sdr_field(42, SdrPatchField::SdrWhiteNits);
    state.clear_hdr_window_hdr_field(42, HdrPatchField::ExposureEv);
    let commands = host.recorded_hdr_commands();
    assert!(commands.iter().any(|c| matches!(
        c,
        HdrCommand::WindowSet {
            window_id: Some(42),
            sdr: Some(p),
            ..
        } if p.clear_fields == vec![SdrPatchField::SdrWhiteNits]
    )));
    assert!(commands.iter().any(|c| matches!(
        c,
        HdrCommand::WindowSet {
            window_id: Some(42),
            hdr: Some(p),
            ..
        } if p.clear_fields == vec![HdrPatchField::ExposureEv]
    )));

    // Expand rule row and verify reset dots mount, then expand session window row.
    state.toggle_hdr_accordion_row("rule:game-1");
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("frame");
    assert!(rt.runtime().find("displays-hdr-section").is_none());
    assert!(
        rt.runtime()
            .find("settings-row-hdr-capture-screenshots")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("settings-row-hdr-capture-recording")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("settings-row-hdr-capture-reverse-sdr")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("hdr-rule-game-1-reset-sdr-white")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("hdr-rule-game-1-reset-exposure-ev")
            .is_some()
    );
    // Expand session window row after adding a fresh override and verify its reset dot mounts.
    let _ = rt.update_state(|s, _| {
        s.update_hdr_window_override(
            42,
            None,
            Some(HdrContentPatch {
                exposure_ev: Some(0.35),
                ..HdrContentPatch::default()
            }),
        );
        s.toggle_hdr_accordion_row("win:42");
        true
    });
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("frame");
    assert!(rt.runtime().find("hdr-win-42-reset-exposure-ev").is_some());
    let _ = rt.update_state(|s, _| {
        s.save_hdr_window(42, HdrSaveScope::App, None, false);
        s.clear_hdr_rule_sdr_field("game-1", SdrPatchField::SdrWhiteNits);
        s.delete_hdr_rule("game-1");
        true
    });
    assert!(rt.inspect_state(|s| s.hdr.window_rules.iter().all(|r| r.id != "game-1")));
}

#[test]
fn phase3_revert_excludes_pure_compositor_hdr_and_orders_independent_mirrored_disabled() {
    let (host, mut state) = new_host_and_state();
    // Add a third HDR-capable output HDMI-A-1 so we can test independent -> mirrored -> disabled
    // alongside a purely compositor-owned HDR output.
    host.upsert_display_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        enabled: true,
        mirror_of: Some("eDP-1".to_owned()),
        hdr_capable: true,
        hdr_enabled: false,
        ..OutputSummary::default()
    });
    host.upsert_display_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 2560,
        height: 1440,
        refresh_mhz: 60_000,
        enabled: false,
        hdr_capable: true,
        hdr_enabled: true, // Confirmed HDR retained on disabled display -> Phase 3 sends hdr: None.
        ..OutputSummary::default()
    });
    state.refresh_displays();

    // Locally edit HDMI-A-1 (disable) and DP-2 (enable), while DP-1 has pure HDR ON pending.
    state.update_display_draft("HDMI-A-1", |o| {
        o.enabled = false;
        o.mirror_of = None;
    });
    state.update_display_draft("DP-2", |o| o.enabled = true);
    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    state.apply_display_draft();

    // Pretend DP-1 was purely compositor-owned (no local non-HDR edits on DP-1).
    let pending = state.display_revert_pending.as_ref().expect("pending");
    assert!(pending.has_local_non_hdr_changes);
    assert!(pending.compositor_hdr_outputs.contains("DP-1"));
    assert!(!pending.pre_hdr_local_revert_outputs.contains("DP-1"));

    host.clear_recorded_monitor_commands();
    state.revert_display_changes();
    let cmds = host.recorded_monitor_commands();
    // Phase 1 restores independent eDP-1 (unchanged, still checked), Phase 2 reverts DP-1,
    // Phase 3 restores mirrored HDMI-A-1 then disabled DP-2 (with hdr: None). DP-1 must NEVER
    // appear in a MonitorCommand::Set!
    assert!(
        cmds.iter()
            .all(|c| !matches!(c, MonitorCommand::Set { name, .. } if name == "DP-1")),
        "pure compositor HDR output DP-1 must be excluded from Phase 3 Set commands: {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, MonitorCommand::Revert { name } if name == "DP-1")),
        "Phase 2 must revert DP-1: {cmds:?}"
    );
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            MonitorCommand::Set {
                name,
                enabled: Some(false),
                hdr: None,
                confirm: true,
                suppress_confirm_popover: true,
                ..
            } if name == "DP-2"
        )),
        "Phase 3 must restore disabled confirmed-HDR DP-2 with hdr: None and confirm: true: {cmds:?}"
    );
    let hdmi_idx = cmds
        .iter()
        .position(|c| matches!(c, MonitorCommand::Set { name, .. } if name == "HDMI-A-1"))
        .expect("HDMI-A-1 restored");
    let dp2_idx = cmds
        .iter()
        .position(|c| matches!(c, MonitorCommand::Set { name, .. } if name == "DP-2"))
        .expect("DP-2 restored");
    assert!(
        hdmi_idx < dp2_idx,
        "Phase 3 must restore mirrored HDMI-A-1 before disabled DP-2"
    );
}

#[test]
fn deep_link_cold_and_hot_clear_search_and_select_connector_and_reload_all_and_search() {
    let bare_hdr = parse_page_target("hdr").expect("parse hdr");
    assert_eq!(bare_hdr.page, SettingsPage::Displays);
    assert_eq!(bare_hdr.section.as_deref(), Some("hdr"));
    assert_eq!(bare_hdr.connector, None);

    let full = parse_page_target("displays#hdr:DP-1").expect("parse deep-link");
    assert_eq!(full.page, SettingsPage::Displays);
    assert_eq!(full.section.as_deref(), Some("hdr"));
    assert_eq!(full.connector.as_deref(), Some("DP-1"));

    // Cold launch with `displays#hdr:DP-1` selects DP-1 and arms scroll anchor.
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let mut state = SettingsState::new(trait_host, full.clone());
    assert_eq!(state.page, SettingsPage::Displays);
    assert_eq!(state.selected_display_connector.as_deref(), Some("DP-1"));
    assert_eq!(
        state.pending_scroll_target.as_deref(),
        Some("displays-hdr-section")
    );

    // Hot focus clears active search_query and pre-selects first HDR-capable output when omitted.
    state.navigate_to(SettingsPage::Audio);
    state.search_query.replace_text("volume");
    state.apply_page_target(&bare_hdr);
    assert_eq!(state.page, SettingsPage::Displays);
    assert!(state.search_query.text.is_empty());
    assert_eq!(state.selected_display_connector.as_deref(), Some("DP-1"));
    assert_eq!(
        state.pending_scroll_target.as_deref(),
        Some("displays-hdr-section")
    );

    // reload_all issues HdrCommand::Reload; reset_defaults preserves display calibration.
    state.update_hdr_output(
        "DP-1",
        OutputHdrPatch {
            peak_luminance_nits: Some(ClearableF32::Value(1500.0)),
            ..OutputHdrPatch::default()
        },
    );
    host.reload_all().expect("reload_all");
    assert_eq!(host.hdr_reload_calls(), 1);
    assert!(host.recorded_hdr_commands().contains(&HdrCommand::Reload));
    host.reset_defaults(None).expect("reset_defaults");
    assert_eq!(
        state
            .host
            .hdr_output_get("DP-1")
            .expect("get")
            .peak_luminance_nits,
        ClearableF32::Value(1500.0)
    );

    // ConfigChange::Hdr reloads HDR snapshot.
    host.hdr_capture_set(&CaptureHdrPatch {
        screenshot_mode: Some(ScreenshotColorMode::SdrOnly),
        ..CaptureHdrPatch::default()
    })
    .expect("capture set");
    state.reload_for_change(ConfigChange::Hdr);
    assert_eq!(
        state.hdr.capture.screenshot_mode,
        ScreenshotColorMode::SdrOnly
    );

    // Global search keywords.
    for kw in [
        "hdr",
        "pq",
        "st2084",
        "bt2020",
        "discord",
        "streaming",
        "recording",
        "screenshot",
    ] {
        assert!(matches_search(&state, kw), "Displays must match `{kw}`");
    }
    assert!(system::matches_search(&state, "hdr.toml"));
    assert!(state.diagnostics.hdr_config_path.ends_with("hdr.toml"));
    let _ = (BTreeSet::<String>::new(), TearingPolicy::Off, VrrMode::Off);
}

#[test]
fn phase3_revert_includes_pre_hdr_local_revert_outputs_after_phase2() {
    let (host, mut state) = new_host_and_state();
    // Combined local edit (3840x2160 -> 2560x1440) + HDR ON on DP-1.
    state.update_display_draft("DP-1", |o| {
        o.width = 2560;
        o.height = 1440;
        o.hdr_enabled = true;
    });
    state.apply_display_draft();
    let pending = state.display_revert_pending.as_ref().expect("pending");
    assert!(pending.has_local_non_hdr_changes);
    assert!(pending.compositor_hdr_outputs.contains("DP-1"));
    assert!(pending.pre_hdr_local_revert_outputs.contains("DP-1"));

    host.clear_recorded_monitor_commands();
    state.revert_display_changes();
    let cmds = host.recorded_monitor_commands();
    let p2_idx = cmds
        .iter()
        .position(|c| matches!(c, MonitorCommand::Revert { name } if name == "DP-1"))
        .expect("Phase 2 must call revert_monitor on DP-1");
    let p3_idx = cmds
        .iter()
        .position(|c| {
            matches!(
                c,
                MonitorCommand::Set {
                    name,
                    width: Some(3840),
                    height: Some(2160),
                    hdr: Some(false),
                    confirm: true,
                    suppress_confirm_popover: true,
                    ..
                } if name == "DP-1"
            )
        })
        .expect("Phase 3 must restore pre_hdr_local_revert_outputs DP-1 back to 3840x2160 SDR");
    assert!(
        p2_idx < p3_idx,
        "Phase 2 Revert must run before Phase 3 Set: {cmds:?}"
    );
    let displays = host.load_displays();
    let final_dp = find_output(&displays.outputs, "DP-1");
    assert_eq!((final_dp.width, final_dp.height), (3840, 2160));
    assert!(!final_dp.hdr_enabled);
}

fn seed_reset_dot_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
    let (host, mut state) = new_host_and_state();
    host.set_hdr_open_windows(vec![WindowSummary {
        id: 77,
        app_id: "mpv".to_owned(),
        title: "HDR Clip".to_owned(),
        output_name: "DP-1".to_owned(),
        has_hdr_override: true,
        hdr_override_source: "session-override".to_owned(),
        ..WindowSummary::default()
    }]);
    state.upsert_hdr_rule(WindowHdrRule {
        id: "mpv-rule".to_owned(),
        label: "MPV Rule".to_owned(),
        enabled: true,
        matcher: WindowHdrMatcher {
            app_id: MatchPattern::Exact("mpv".to_owned()),
            title: None,
            output_name: Some("DP-1".to_owned()),
            output_serial: None,
        },
        sdr: SdrToHdrPatch {
            sdr_white_nits: Some(280.0),
            ..SdrToHdrPatch::default()
        },
        hdr: HdrContentPatch::default(),
        session_gen: 0,
    });
    state.update_hdr_window_override(
        77,
        None,
        Some(HdrContentPatch {
            exposure_ev: Some(0.45),
            ..HdrContentPatch::default()
        }),
    );
    (host, state)
}

fn step_and_ack_reset(rt: &mut CpuPanelRuntime<SettingsState>) {
    for dt in [0.0, 0.5, 0.5] {
        if let Some(meta) = rt.step_frame(dt, PanelGlassSpec::default()).expect("frame") {
            rt.on_frame_done(meta.slot_idx, meta.frame_seq);
        }
    }
}

fn scroll_and_find_dot(rt: &mut CpuPanelRuntime<SettingsState>, key: &str) -> (f32, f32) {
    let key_owned = key.to_owned();
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", key_owned);
        true
    });
    step_and_ack_reset(rt);
    rt.runtime()
        .find(key)
        .unwrap_or_else(|| panic!("missing `{key}`"))
}

#[test]
fn pointer_clicking_reset_dots_clears_rule_and_session_override_fields() {
    let (host, mut state) = seed_reset_dot_state();
    state.toggle_hdr_accordion_row("rule:mpv-rule");
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("runtime");
    step_and_ack_reset(&mut rt);
    let (x, y) = scroll_and_find_dot(&mut rt, "hdr-rule-mpv-rule-reset-sdr-white");
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, rune::PointerButton::Primary, true);
    step_and_ack_reset(&mut rt);
    rt.pointer_button(x, y, rune::PointerButton::Primary, false);
    step_and_ack_reset(&mut rt);
    assert!(
        rt.inspect_state(|s| {
            s.hdr
                .window_rules
                .iter()
                .find(|r| r.id == "mpv-rule")
                .is_some_and(|r| r.sdr.sdr_white_nits.is_none())
        }),
        "clicking saved rule reset dot at ({x}, {y}) must clear sdr_white_nits"
    );

    let _ = rt.update_state(|s, _| {
        s.toggle_hdr_accordion_row("win:77");
        true
    });
    step_and_ack_reset(&mut rt);
    let (wx, wy) = scroll_and_find_dot(&mut rt, "hdr-win-77-reset-exposure-ev");
    rt.pointer_move(wx, wy);
    rt.pointer_button(wx, wy, rune::PointerButton::Primary, true);
    step_and_ack_reset(&mut rt);
    rt.pointer_button(wx, wy, rune::PointerButton::Primary, false);
    step_and_ack_reset(&mut rt);
    assert!(
        host.recorded_hdr_commands().iter().any(|c| matches!(
            c,
            HdrCommand::WindowSet {
                window_id: Some(77),
                hdr: Some(p),
                ..
            } if p.clear_fields == vec![HdrPatchField::ExposureEv]
        )),
        "clicking session override reset dot at ({wx}, {wy}) must dispatch HdrCommand::WindowSet with clear_fields"
    );
}

#[test]
fn installed_app_prefill_creates_rule_and_clears_draft_inputs() {
    let (_host, mut state) = new_host_and_state();
    state.hdr_add_profile_open = true;
    state.prefill_hdr_draft("vlc", "VLC Media Player");
    state.add_custom_hdr_profile();
    assert!(state.hdr.window_rules.iter().any(|r| {
        r.matcher.app_id == MatchPattern::Exact("vlc".to_owned()) && r.label == "VLC Media Player"
    }));
    assert!(!state.draft_edits.contains_key("hdr-draft-app-id"));
}

#[test]
fn add_profile_search_gates_installed_app_picker_on_non_empty_apps() {
    let (_host, mut state) = new_host_and_state();
    state.hdr_add_profile_open = true;
    state.hdr_installed_apps.clear();
    let query = crate::search::SearchQuery::parse("Installed application");
    assert!(!hdr_windows::matches_query(&state, &query));

    state.hdr_installed_apps.push(kylver_services::DesktopApp {
        id: "apps.vlc".to_owned(),
        desktop_id: "vlc".to_owned(),
        name: "VLC".to_owned(),
        generic_name: String::new(),
        comment: String::new(),
        exec: "vlc".to_owned(),
        raw_exec: "vlc".to_owned(),
        icon_name: "vlc".to_owned(),
        icon_path: None,
        keywords: Vec::new(),
        categories: Vec::new(),
        terminal: false,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: kylver_services::AppBadge::None,
        desktop_file: std::path::PathBuf::from("/usr/share/applications/vlc.desktop"),
    });
    assert!(hdr_windows::matches_query(&state, &query));
}
