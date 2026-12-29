// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::ipc::OutputSummary;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::CpuPanelRuntime;

use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::{SettingsPage, SettingsState};
use crate::{APP_ID, view};

fn sample_output(name: &str, mirror_of: Option<&str>) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        enabled: true,
        focused: mirror_of.is_none(),
        mirror_of: mirror_of.map(str::to_owned),
        ..OutputSummary::default()
    }
}

fn sole_display_state() -> SettingsState {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = host;
    let mut state = SettingsState::new(trait_host, SettingsPage::Displays);
    let only = sample_output("eDP-1", None);
    state.displays.outputs = vec![only.clone()];
    state.display_draft_outputs = vec![only];
    state.selected_display_connector = Some("eDP-1".to_owned());
    state
}

#[test]
fn disabling_last_active_display_shows_warning_and_permits_toggle() {
    let state = sole_display_state();
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0)
        .expect("create displays runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render sole active display");

    assert!(
        rt.runtime()
            .find("displays-last-active-warning-eDP-1")
            .is_some(),
        "expected warning banner when sole active display is selected"
    );
    let switch = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("settings-switch-displays-enable"))
        .expect("enable switch");
    assert!(
        !switch.disabled,
        "last active display toggle must stay enabled"
    );
    rt.runtime_mut().click("settings-switch-displays-enable");
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("render all-disabled display draft");

    let mut enabled = true;
    let _ = rt.update_state(|s, _| {
        enabled = s.display_draft_outputs[0].enabled;
        false
    });
    assert!(
        !enabled,
        "toggling off the last active display must update the draft"
    );
    assert!(
        rt.runtime()
            .find("displays-last-active-warning-eDP-1")
            .is_some(),
        "expected warning banner to stay visible while zero displays remain enabled"
    );
}

#[test]
fn no_last_display_warning_when_mirror_dependent_stays_enabled() {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = host;
    let mut state = SettingsState::new(trait_host, SettingsPage::Displays);
    let outputs = vec![
        sample_output("eDP-1", None),
        sample_output("DP-1", Some("eDP-1")),
    ];
    state.displays.outputs = outputs.clone();
    state.display_draft_outputs = outputs;
    state.selected_display_connector = Some("eDP-1".to_owned());

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0)
        .expect("create displays runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("render mirrored display pair");

    assert!(
        rt.runtime()
            .find("displays-last-active-warning-eDP-1")
            .is_none(),
        "must not warn when a mirrored display remains enabled after detach"
    );
}
