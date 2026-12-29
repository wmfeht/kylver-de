// SPDX-License-Identifier: MIT

use std::sync::Arc;

use crate::display_identity::display_identity_for;
use crate::host::InMemorySettingsHost;
use crate::state::{SettingsPage, SettingsState};

#[test]
fn identify_display_sends_matching_identity_and_clears_across_lifecycle() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host.clone(), SettingsPage::Displays);

    let expected_dp1 =
        display_identity_for(&state.display_draft_outputs, "DP-1").expect("DP-1 identity");
    state.identify_display("DP-1");
    let active = host
        .active_display_identify()
        .expect("identify should be active on host");
    assert_eq!(active.number, expected_dp1.number as u32);
    assert_eq!(active.label, expected_dp1.name);
    assert_eq!(active.output, "DP-1");
    assert_eq!(
        state.display_canvas_state.identify_target.as_deref(),
        Some("DP-1")
    );

    // Switching directly from DP-1 to eDP-1 replaces without a redundant clear.
    let expected_edp =
        display_identity_for(&state.display_draft_outputs, "eDP-1").expect("eDP-1 identity");
    state.identify_display("eDP-1");
    let active = host
        .active_display_identify()
        .expect("identify should move to eDP-1");
    assert_eq!(active.number, expected_edp.number as u32);
    assert_eq!(active.label, expected_edp.name);
    assert_eq!(active.output, "eDP-1");
    assert_eq!(
        host.display_identify_calls()
            .iter()
            .filter(|c| c.is_none())
            .count(),
        0
    );

    // Toggling off clears immediately.
    state.identify_display("eDP-1");
    assert_eq!(host.active_display_identify(), None);
    assert_eq!(state.display_canvas_state.identify_target, None);

    // Selecting a different display clears identify.
    state.select_display("eDP-1");
    state.identify_display("eDP-1");
    assert!(host.active_display_identify().is_some());
    state.select_display("DP-1");
    assert_eq!(host.active_display_identify(), None);
    assert_eq!(state.display_canvas_state.identify_target, None);

    // Navigating away from Displays clears identify.
    state.identify_display("DP-1");
    assert!(host.active_display_identify().is_some());
    state.navigate_to(SettingsPage::Appearance);
    assert_eq!(host.active_display_identify(), None);
    assert_eq!(state.display_canvas_state.identify_target, None);
}

#[test]
fn identify_display_clears_on_disconnect_and_on_drop() {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host.clone(), SettingsPage::Displays);

    state.identify_display("DP-1");
    assert!(host.active_display_identify().is_some());

    // Dropping SettingsState without calling close() clears via DisplayIdentifyLease.
    drop(state);
    assert_eq!(host.active_display_identify(), None);

    // Disconnecting the identified output clears identify during refresh_displays().
    let host2 = Arc::new(InMemorySettingsHost::new());
    let mut state2 = SettingsState::new(host2.clone(), SettingsPage::Displays);
    state2.identify_display("DP-1");
    assert!(host2.active_display_identify().is_some());
    host2.mutate_displays(|d| d.outputs.retain(|o| o.name != "DP-1"));
    state2.refresh_displays();
    assert_eq!(host2.active_display_identify(), None);
    assert_eq!(state2.display_canvas_state.identify_target, None);
}

#[test]
fn identify_display_clears_on_client_timeout_and_does_not_arm_on_ipc_error() {
    use std::time::{Duration, Instant};

    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host.clone(), SettingsPage::Displays);

    // Failed IPC must not leave identify_target active or arm the lease.
    host.set_fail_next_display_identify(Some("shell offline".to_owned()));
    state.identify_display("DP-1");
    assert_eq!(state.display_canvas_state.identify_target, None);
    assert_eq!(host.active_display_identify(), None);
    let calls_before_drop = host.display_identify_calls().len();
    drop(state);
    assert_eq!(
        host.display_identify_calls().len(),
        calls_before_drop,
        "failed show_display_identify must not arm a lease that clears on drop"
    );

    // Successful identify stays active before timeout and clears once expired.
    let mut state2 = SettingsState::new(host.clone(), SettingsPage::Displays);
    state2.identify_display("DP-1");
    assert!(host.active_display_identify().is_some());
    assert_eq!(
        state2.display_canvas_state.identify_target.as_deref(),
        Some("DP-1")
    );
    let started = Instant::now();
    assert!(!state2.tick_display_identify_expiry(started + Duration::from_millis(2_000)));
    assert_eq!(
        state2.display_canvas_state.identify_target.as_deref(),
        Some("DP-1")
    );
    assert!(state2.tick_display_identify_expiry(started + Duration::from_millis(4_010)));
    assert_eq!(state2.display_canvas_state.identify_target, None);
    assert_eq!(host.active_display_identify(), None);
}
