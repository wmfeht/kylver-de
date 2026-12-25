// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::ipc::OutputSummary;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::hdr::{
    ClearableF32, HdrContentPatch, HdrMetadataMode, OutputBpc, OutputHdrConfig, OutputHdrPatch,
    SdrPatchField, SdrToHdrPatch,
};

use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::SettingsPage;
use crate::{APP_ID, view};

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

fn assert_keys_presence(rt: &CpuPanelRuntime<SettingsState>, keys: &[&str], expected: bool) {
    for &key in keys {
        let found = rt.runtime().find(key).is_some();
        assert_eq!(found, expected, "key `{key}` presence mismatch");
    }
}

fn has_label(rt: &CpuPanelRuntime<SettingsState>, needle: &str) -> bool {
    rt.runtime().elements().iter().any(|el| {
        !el.exiting
            && (el.text.as_deref().is_some_and(|t| t.contains(needle))
                || el.label.as_deref().is_some_and(|t| t.contains(needle)))
    })
}

fn has_exact_label(rt: &CpuPanelRuntime<SettingsState>, target: &str) -> bool {
    rt.runtime().elements().iter().any(|el| {
        !el.exiting && (el.text.as_deref() == Some(target) || el.label.as_deref() == Some(target))
    })
}

fn step_frame(rt: &mut CpuPanelRuntime<SettingsState>) {
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("frame");
}

fn seed_custom_hdr_output(state: &mut SettingsState) {
    state.update_hdr_output(
        "DP-1",
        OutputHdrPatch {
            peak_luminance_nits: Some(ClearableF32::Value(1400.0)),
            max_frame_avg_luminance_nits: Some(ClearableF32::Value(520.0)),
            min_luminance_nits: Some(ClearableF32::Value(0.005)),
            hdr_metadata_mode: Some(HdrMetadataMode::Manual),
            output_bpc: Some(OutputBpc::Bpc12),
            global_hdr_luminance_scale: Some(0.8),
            link_desktop_to_sdr_default: Some(false),
            desktop_sdr_white_nits: Some(160.0),
            calibration_enabled: Some(true),
            calibration_profile: Some("profiles/dp1-hdr.cube".to_owned()),
            sdr_defaults: Some(SdrToHdrPatch {
                sdr_white_nits: Some(250.0),
                contrast: Some(1.15),
                ..SdrToHdrPatch::default()
            }),
            hdr_defaults: Some(HdrContentPatch {
                exposure_ev: Some(0.3),
                ..HdrContentPatch::default()
            }),
            ..OutputHdrPatch::default()
        },
    );
}

fn activate_live_hdr(host: &InMemorySettingsHost, name: &str) {
    host.mutate_displays(|d| {
        if let Some(out) = d.outputs.iter_mut().find(|o| o.name == name) {
            out.enabled = true;
            out.hdr_capable = true;
            out.hdr_enabled = true;
            out.hdr_active = true;
            out.hdr_revert_remaining_secs = None;
        }
    });
}

fn assert_custom_hdr_fields_preserved(cfg: &OutputHdrConfig) {
    assert_eq!(
        (
            cfg.peak_luminance_nits,
            cfg.max_frame_avg_luminance_nits,
            cfg.min_luminance_nits,
        ),
        (
            ClearableF32::Value(1400.0),
            ClearableF32::Value(520.0),
            ClearableF32::Value(0.005),
        )
    );
    assert_eq!(
        (
            cfg.hdr_metadata_mode,
            cfg.output_bpc,
            cfg.link_desktop_to_sdr_default
        ),
        (HdrMetadataMode::Manual, OutputBpc::Bpc12, false)
    );
    assert!((cfg.global_hdr_luminance_scale - 0.8).abs() < 1e-4);
    assert!((cfg.desktop_sdr_white_nits - 160.0).abs() < 1e-4);
    assert!(cfg.calibration_enabled);
    assert_eq!(
        cfg.calibration_profile.as_deref(),
        Some("profiles/dp1-hdr.cube")
    );
    assert_eq!(
        (
            cfg.sdr_defaults.sdr_white_nits,
            cfg.sdr_defaults.contrast,
            cfg.hdr_defaults.exposure_ev
        ),
        (None, Some(1.15), Some(0.3))
    );
}

#[test]
fn hdr_off_staged_pending_and_revert_keep_status_truthful() {
    let (host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0).expect("runtime");
    step_frame(&mut rt);
    assert_keys_presence(
        &rt,
        &[
            "displays-hdr-section",
            "settings-row-hdr-sdr-white-DP-1",
            "hdr-cal-start-DP-1",
            "settings-row-hdr-open-config-DP-1",
            "settings-row-hdr-force-capable-DP-1",
            "displays-hdr-ddc-hint-DP-1",
            "displays-hdr-status-badge-DP-1",
        ],
        false,
    );

    let _ = rt.update_state(|s, _| {
        s.update_display_draft("DP-1", |o| o.hdr_enabled = true);
        true
    });
    step_frame(&mut rt);
    assert_keys_presence(
        &rt,
        &["displays-reset-draft", "displays-apply-changes"],
        true,
    );
    assert_keys_presence(
        &rt,
        &["displays-hdr-section", "displays-hdr-ddc-hint-DP-1"],
        false,
    );
    assert!(has_exact_label(&rt, "Staged") && !has_label(&rt, "HDR active"));

    let _ = rt.update_state(|s, _| {
        s.apply_display_draft();
        true
    });
    step_frame(&mut rt);
    assert_keys_presence(&rt, &["displays-revert-safety-banner"], true);
    assert_keys_presence(
        &rt,
        &["displays-hdr-section", "displays-hdr-ddc-hint-DP-1"],
        false,
    );
    assert!(has_label(&rt, "Pending ("));

    let _ = rt.update_state(|s, _| {
        s.revert_display_changes();
        true
    });
    step_frame(&mut rt);
    assert_keys_presence(
        &rt,
        &["displays-revert-safety-banner", "displays-hdr-section"],
        false,
    );
    assert!(!find_output(&host.load_displays().outputs, "DP-1").hdr_enabled);
}

#[test]
fn hdr_enabled_without_hdr_active_never_reports_active() {
    let (host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.hdr_enabled = true;
            dp.hdr_active = false;
            dp.hdr_revert_remaining_secs = None;
        }
    });
    state.refresh_displays();
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0).expect("runtime");
    step_frame(&mut rt);
    assert_keys_presence(
        &rt,
        &["displays-hdr-section", "displays-hdr-ddc-hint-DP-1"],
        false,
    );
    assert!(has_exact_label(&rt, "Enabled") && !has_exact_label(&rt, "Active"));
}

#[test]
fn active_hdr_shows_parity_controls_and_preserves_custom_hdr_toml_fields() {
    let (host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    seed_custom_hdr_output(&mut state);
    activate_live_hdr(&host, "DP-1");
    state.refresh_displays();
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0).expect("runtime");
    step_frame(&mut rt);
    assert_keys_presence(
        &rt,
        &[
            "displays-hdr-section",
            "settings-row-hdr-sdr-white-DP-1",
            "hdr-sdr-white-DP-1-reset",
            "hdr-cal-start-DP-1",
            "settings-row-hdr-open-config-DP-1",
            "hdr-open-config-DP-1-btn",
            "displays-hdr-ddc-hint-DP-1",
        ],
        true,
    );
    assert_keys_presence(
        &rt,
        &[
            "settings-row-hdr-dimmer-DP-1",
            "settings-row-hdr-peak-DP-1",
            "settings-row-hdr-maxfall-DP-1",
            "settings-row-hdr-min-DP-1",
            "settings-row-hdr-metadata-mode-DP-1",
            "settings-row-hdr-bpc-DP-1",
            "settings-row-hdr-exposure-DP-1",
            "settings-row-hdr-force-capable-DP-1",
        ],
        false,
    );
    assert!(has_label(&rt, "dp1-hdr.cube") && has_label(&rt, "desktop white unlinked at 160 nits"));

    let _ = rt.update_state(|s, _| {
        s.update_hdr_output(
            "DP-1",
            OutputHdrPatch {
                sdr_defaults: Some(SdrToHdrPatch {
                    sdr_white_nits: Some(320.0),
                    ..SdrToHdrPatch::default()
                }),
                ..OutputHdrPatch::default()
            },
        );
        s.update_hdr_output(
            "DP-1",
            hdr::sdr_white_reset_patch(s.hdr.defaults.sdr.sdr_white_nits),
        );
        s.update_display_draft("DP-1", |o| o.hdr_enabled = false);
        true
    });
    step_frame(&mut rt);
    assert!(has_exact_label(&rt, "Active \u{00B7} Staged off"));
    let cfg = rt.inspect_state(|s| s.hdr_output_config("DP-1"));
    assert_custom_hdr_fields_preserved(&cfg);
}

#[test]
fn unsupported_and_disabled_panels_stay_minimal_at_760x520_and_960x720() {
    for (w, h) in [(760.0, 520.0), (960.0, 720.0)] {
        let (host, mut state) = new_host_and_state();
        state.select_display("eDP-1");
        let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (w, h), 1.0).expect("runtime");
        step_frame(&mut rt);
        assert_keys_presence(&rt, &["settings-row-hdr-force-capable-eDP-1"], true);
        assert_keys_presence(
            &rt,
            &[
                "settings-row-hdr-sdr-white-eDP-1",
                "hdr-cal-start-eDP-1",
                "settings-row-hdr-open-config-eDP-1",
            ],
            false,
        );

        host.mutate_displays(|d| {
            if let Some(edp) = d.outputs.iter_mut().find(|o| o.name == "eDP-1") {
                edp.enabled = false;
            }
        });
        let _ = rt.update_state(|s, _| {
            s.refresh_displays();
            true
        });
        step_frame(&mut rt);
        assert_keys_presence(
            &rt,
            &[
                "displays-hdr-section",
                "settings-row-hdr-force-capable-eDP-1",
            ],
            false,
        );
    }
}

#[test]
fn single_and_multi_monitor_hdr_layouts_stay_within_bounds() {
    for single in [true, false] {
        for (w, h) in [(760.0, 520.0), (960.0, 720.0)] {
            let (host, mut state) = new_host_and_state();
            if single {
                host.mutate_displays(|d| d.outputs.retain(|o| o.name == "DP-1"));
            }
            activate_live_hdr(&host, "DP-1");
            state.refresh_displays();
            state.select_display("DP-1");
            let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (w, h), 1.0).expect("runtime");
            step_frame(&mut rt);
            let els = rt.runtime().elements();
            let row = els
                .iter()
                .find(|el| el.key.as_deref() == Some("settings-row-hdr-sdr-white-DP-1"))
                .expect("sdr white row");
            let reset = els
                .iter()
                .find(|el| el.key.as_deref() == Some("hdr-sdr-white-DP-1-reset"))
                .expect("reset button");
            assert!(row.rect[0] + row.rect[2] <= w + 1.5, "overflow at {w}x{h}");
            assert!(reset.rect[0] + reset.rect[2] <= row.rect[0] + row.rect[2] + 1.5);
        }
    }
}

#[test]
fn sdr_white_reset_patch_and_active_search_gates_work() {
    let default_patch = hdr::sdr_white_reset_patch(203.0);
    let sdr_d = default_patch.sdr_defaults.expect("sdr_defaults");
    assert_eq!(sdr_d.clear_fields, vec![SdrPatchField::SdrWhiteNits]);
    let custom_patch = hdr::sdr_white_reset_patch(300.0);
    let sdr_c = custom_patch.sdr_defaults.expect("sdr_defaults");
    assert!(sdr_c.clear_fields.is_empty() && sdr_c.sdr_white_nits == Some(203.0));

    let (_host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    assert!(!matches_search(&state, "autohdr") && !matches_search(&state, "bt2390"));
    state.update_display_draft("DP-1", |o| o.hdr_enabled = true);
    state.apply_display_draft();
    state.keep_display_changes();
    assert!(matches_search(&state, "autohdr") && matches_search(&state, "bt2390"));
}

#[test]
fn sdr_white_reset_with_custom_global_default_clears_override_state() {
    let (host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    state.update_hdr_defaults_sdr(SdrToHdrPatch {
        sdr_white_nits: Some(300.0),
        ..SdrToHdrPatch::default()
    });
    activate_live_hdr(&host, "DP-1");
    state.refresh_displays();
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0).expect("runtime");
    step_frame(&mut rt);

    let reset_key = "hdr-sdr-white-DP-1-reset";
    let dot_key = "settings-override-dot-hdr-sdr-white-DP-1";
    let reset_disabled = |rt: &CpuPanelRuntime<SettingsState>| {
        rt.runtime()
            .elements()
            .iter()
            .find(|el| el.key.as_deref() == Some(reset_key))
            .expect("reset button")
            .disabled
    };
    assert!(!reset_disabled(&rt));
    assert!(rt.runtime().find(dot_key).is_some());

    let _ = rt.update_state(|s, _| {
        s.update_hdr_output(
            "DP-1",
            hdr::sdr_white_reset_patch(s.hdr.defaults.sdr.sdr_white_nits),
        );
        true
    });
    step_frame(&mut rt);

    let cfg = rt.inspect_state(|s| s.hdr_output_config("DP-1"));
    assert_eq!(cfg.sdr_defaults.sdr_white_nits, Some(203.0));
    assert!(reset_disabled(&rt));
    assert!(rt.runtime().find(dot_key).is_none());
}
