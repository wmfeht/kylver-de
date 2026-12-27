// SPDX-License-Identifier: MIT

use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use kylver_services::network::{
    NM_DEVICE_STATE_ACTIVATED, NM_DEVICE_STATE_DEACTIVATING, NM_DEVICE_STATE_DISCONNECTED,
    NM_DEVICE_STATE_FAILED, NM_DEVICE_STATE_IP_CONFIG, NM_DEVICE_STATE_NEED_AUTH,
    NM_DEVICE_STATE_UNAVAILABLE, NM_DEVICE_STATE_UNMANAGED,
};
use kylver_services::{ConnectivityState, NetworkDeviceInfo, NetworkKind};
use kylver_shell_core::CpuPanelRuntime;

use super::super::active::{
    EthernetAction, EthernetSpecInput, ethernet_details_disclosure_id, ethernet_row_spec,
};
use super::make_state;
use crate::state::{NetworkDeviceFailure, NetworkDevicePendingOp, SettingsState};

fn wired_dev(iface: &str, state: u32, connected: bool, carrier: Option<bool>) -> NetworkDeviceInfo {
    NetworkDeviceInfo {
        object_path: format!("/org/freedesktop/NetworkManager/Devices/{iface}"),
        iface: iface.to_owned(),
        kind: NetworkKind::Ethernet,
        state,
        connected,
        ipv4_address: connected.then(|| "192.168.1.42".to_owned()),
        gateway: connected.then(|| "192.168.1.1".to_owned()),
        speed_mbps: carrier.and_then(|c| c.then_some(1000)),
        carrier,
    }
}

fn network_page_view(state: &SettingsState, _cx: &mut rune::Cx<SettingsState>) -> rune::El {
    let mut menu_layer = Vec::new();
    let content = crate::pages::network::build(state, &mut menu_layer);
    rune::col()
        .w_full()
        .h_full()
        .children(content)
        .children(menu_layer)
}

fn make_page_runtime(state: SettingsState) -> CpuPanelRuntime<SettingsState> {
    CpuPanelRuntime::new(
        crate::APP_ID,
        state,
        network_page_view,
        (crate::SETTINGS_WIDTH, crate::SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create network page runtime")
}

fn step_and_done(rt: &mut CpuPanelRuntime<SettingsState>) {
    let glass = rt.inspect_state(|s| s.glass_spec());
    let commit = rt
        .step_frame(0.016, glass)
        .expect("step_frame")
        .expect("frame commit");
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

fn count_text(rt: &CpuPanelRuntime<SettingsState>, needle: &str) -> usize {
    rt.runtime()
        .elements()
        .iter()
        .filter(|el| el.text.as_deref() == Some(needle))
        .count()
}

fn count_text_in(rt: &CpuPanelRuntime<SettingsState>, container_key: &str, needle: &str) -> usize {
    let els = rt.runtime().elements();
    let rect = els
        .iter()
        .find(|el| el.key.as_deref() == Some(container_key))
        .expect("container element")
        .rect;
    els.iter()
        .filter(|el| {
            el.text.as_deref() == Some(needle)
                && el.rect[0] >= rect[0] - 0.5
                && el.rect[0] + el.rect[2] <= rect[0] + rect[2] + 0.5
                && el.rect[1] >= rect[1] - 0.5
                && el.rect[1] + el.rect[3] <= rect[1] + rect[3] + 0.5
        })
        .count()
}

fn row_spec(
    dev: &NetworkDeviceInfo,
    is_primary: bool,
    pending: Option<NetworkDevicePendingOp>,
    failure: Option<&NetworkDeviceFailure>,
) -> super::super::active::EthernetRowSpec {
    let connectivity = if dev.connected {
        ConnectivityState::Full
    } else {
        ConnectivityState::None
    };
    ethernet_row_spec(&EthernetSpecInput {
        dev,
        is_primary,
        connectivity,
        pending,
        failure,
    })
}

#[test]
fn ethernet_row_spec_covers_connect_disconnect_guidance_progress_and_retry() {
    let connected = wired_dev("enp4s0", NM_DEVICE_STATE_ACTIVATED, true, Some(true));
    let active = row_spec(&connected, true, None, None);
    assert_eq!(active.badge_label, "Connected");
    assert_eq!(active.action, EthernetAction::Disconnect);

    let dc_fail = NetworkDeviceFailure {
        op: NetworkDevicePendingOp::Disconnecting,
        message: "Permission denied".to_owned(),
    };
    let dc_failed = row_spec(&connected, true, None, Some(&dc_fail));
    assert_eq!(dc_failed.action, EthernetAction::RetryDisconnect);
    assert!(dc_failed.subtitle.contains("Permission denied"));

    let ready = wired_dev("enp4s0", NM_DEVICE_STATE_DISCONNECTED, false, Some(true));
    assert_eq!(
        row_spec(&ready, false, None, None).action,
        EthernetAction::Connect
    );
    assert_eq!(
        row_spec(
            &ready,
            false,
            Some(NetworkDevicePendingOp::Connecting),
            None
        )
        .action,
        EthernetAction::Pending("Connecting\u{2026}")
    );

    let nm_connecting = wired_dev("enp4s0", NM_DEVICE_STATE_IP_CONFIG, false, Some(true));
    assert_eq!(
        row_spec(&nm_connecting, false, None, None).action,
        EthernetAction::Pending("Connecting\u{2026}")
    );

    let nm_deactivating = wired_dev("enp4s0", NM_DEVICE_STATE_DEACTIVATING, false, Some(true));
    assert_eq!(
        row_spec(&nm_deactivating, false, None, None).action,
        EthernetAction::Pending("Disconnecting\u{2026}")
    );

    let no_cable = wired_dev("enp5s0", NM_DEVICE_STATE_UNAVAILABLE, false, Some(false));
    let no_cable_spec = row_spec(&no_cable, false, None, None);
    assert_eq!(no_cable_spec.badge_label, "No cable");
    assert_eq!(no_cable_spec.action, EthernetAction::None);
    assert!(no_cable_spec.subtitle.contains("Plug in a cable"));

    let unmanaged = wired_dev("enp6s0", NM_DEVICE_STATE_UNMANAGED, false, Some(true));
    let unmanaged_spec = row_spec(&unmanaged, false, None, None);
    assert_eq!(unmanaged_spec.badge_label, "Unmanaged");
    assert_eq!(unmanaged_spec.action, EthernetAction::None);
    assert!(unmanaged_spec.subtitle.contains("NetworkManager"));

    let need_auth = wired_dev("enp7s0", NM_DEVICE_STATE_NEED_AUTH, false, Some(true));
    assert_eq!(
        row_spec(&need_auth, false, None, None).action,
        EthernetAction::RetryConnect
    );

    let failed = wired_dev("enp8s0", NM_DEVICE_STATE_FAILED, false, Some(true));
    let fail = NetworkDeviceFailure {
        op: NetworkDevicePendingOp::Connecting,
        message: "DHCP lease timed out".to_owned(),
    };
    let fail_spec = row_spec(&failed, false, None, Some(&fail));
    assert_eq!(fail_spec.badge_label, "Failed");
    assert_eq!(fail_spec.action, EthernetAction::RetryConnect);
    assert!(fail_spec.subtitle.contains("DHCP lease timed out"));
}

#[test]
fn active_ethernet_renders_once_and_expands_details() {
    let (_host, mut state) = make_state();
    state.search_query.replace_text("ethernet");
    let mut rt = make_page_runtime(state);
    step_and_done(&mut rt);

    assert_eq!(count_text(&rt, "enp4s0"), 1);
    assert!(
        rt.runtime()
            .find("network-eth-disconnect-0-enp4s0")
            .is_some()
    );
    assert!(rt.runtime().find("network-eth-details-0-enp4s0").is_none());

    let disc_id = ethernet_details_disclosure_id("enp4s0");
    let _ = rt.update_state(|s, _| {
        s.toggle_disclosure(&disc_id, false);
        true
    });
    step_and_done(&mut rt);
    assert!(rt.runtime().find("network-eth-details-0-enp4s0").is_some());
    assert!(rt.runtime().find("network-detail-dns").is_some());
    assert!(rt.runtime().find("network-detail-mac").is_some());
}

#[test]
fn ethernet_disconnect_failed_reconnect_and_retry_round_trip() {
    let (host, mut state) = make_state();
    state.search_query.replace_text("ethernet");
    let mut rt = make_page_runtime(state);

    let _ = rt.update_state(|s, _| {
        s.network_disconnect(Some("enp4s0"));
        true
    });
    step_and_done(&mut rt);
    assert_eq!(count_text(&rt, "enp4s0"), 1);
    assert!(rt.runtime().find("network-eth-connect-0-enp4s0").is_some());

    host.set_device_connect_error("enp4s0", Some("DHCP lease timed out".to_owned()));
    let _ = rt.update_state(|s, _| {
        s.network_connect_device("enp4s0");
        true
    });
    step_and_done(&mut rt);
    assert!(rt.runtime().find("network-eth-retry-0-enp4s0").is_some());
    assert!(count_text(&rt, "DHCP lease timed out") >= 1);
    let els = rt.runtime().elements();
    let row_rect = els
        .iter()
        .find(|el| el.key.as_deref() == Some("network-eth-row-0-enp4s0"))
        .expect("eth row")
        .rect;
    assert!(
        els.iter().any(|el| {
            el.text.as_deref() == Some("DHCP lease timed out")
                && el.rect[1] >= row_rect[1] - 0.5
                && el.rect[1] + el.rect[3] <= row_rect[1] + row_rect[3] + 0.5
        }),
        "failure message must appear inline inside the failed adapter row"
    );

    host.set_device_connect_error("enp4s0", None);
    let _ = rt.update_state(|s, _| {
        s.network_connect_device("enp4s0");
        true
    });
    step_and_done(&mut rt);
    assert!(
        rt.runtime()
            .find("network-eth-disconnect-0-enp4s0")
            .is_some()
    );
    assert_eq!(
        host.recorded_device_connects(),
        vec!["enp4s0".to_owned(), "enp4s0".to_owned()]
    );
    assert_eq!(
        host.recorded_device_disconnects(),
        vec![Some("enp4s0".to_owned())]
    );
}

#[test]
fn multiple_ethernet_adapters_render_independently_with_no_cable_guidance() {
    let (_host, mut state) = make_state();
    state.network.snapshot.devices.push(wired_dev(
        "enp5s0",
        NM_DEVICE_STATE_UNAVAILABLE,
        false,
        Some(false),
    ));
    state.search_query.replace_text("ethernet");
    let mut rt = make_page_runtime(state);
    step_and_done(&mut rt);

    assert!(
        rt.runtime()
            .find("network-eth-disconnect-0-enp4s0")
            .is_some()
    );
    assert!(rt.runtime().find("network-eth-connect-1-enp5s0").is_none());
    assert!(
        rt.runtime()
            .find("network-eth-details-toggle-1-enp5s0")
            .is_some()
    );
    assert_eq!(
        count_text(
            &rt,
            "No Ethernet cable detected. Plug in a cable to connect."
        ),
        1
    );
}

fn wait_for_network_ops(state: &mut SettingsState) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while state.has_pending_network_ops() {
        assert!(Instant::now() < deadline, "timed out waiting for connect");
        if !state.drain_network_device_completions() {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn find_eth_device<'a>(state: &'a SettingsState, iface: &str) -> &'a NetworkDeviceInfo {
    state
        .network
        .snapshot
        .devices
        .iter()
        .find(|d| d.iface == iface)
        .expect("ethernet device in snapshot")
}

#[test]
fn active_ethernet_missing_device_falls_back_to_hero_and_link_details() {
    let (_host, mut state) = make_state();
    state.network.snapshot.devices.clear();
    state.search_query.replace_text("enp4s0");
    let mut rt = make_page_runtime(state);
    step_and_done(&mut rt);

    assert!(rt.runtime().find("network-active-hero").is_some());
    assert!(rt.runtime().find("network-link-details-row").is_some());
    assert!(rt.runtime().find("network-detail-ipv4").is_some());
    assert!(rt.runtime().find("network-detail-mac").is_some());
    assert_eq!(count_text_in(&rt, "network-active-hero", "enp4s0"), 1);

    let (_host, mut state) = make_state();
    state.network.snapshot.devices = vec![wired_dev(
        "enp5s0",
        NM_DEVICE_STATE_DISCONNECTED,
        false,
        Some(true),
    )];
    state.search_query.replace_text("ethernet");
    let mut rt = make_page_runtime(state);
    step_and_done(&mut rt);

    assert!(rt.runtime().find("network-active-hero").is_some());
    assert!(rt.runtime().find("network-link-details-row").is_some());
    assert!(rt.runtime().find("network-eth-row-0-enp5s0").is_some());

    let (_host, mut state) = make_state();
    state.network.snapshot.active_iface = None;
    state.network.snapshot.devices.clear();
    state.search_query.replace_text("active connection");
    let mut rt = make_page_runtime(state);
    step_and_done(&mut rt);

    assert!(rt.runtime().find("network-active-hero").is_some());
    assert!(rt.runtime().find("network-link-details-row").is_some());
}

#[test]
fn searching_active_vpn_expands_primary_ethernet_details_and_shows_vpn_pill() {
    let (_host, mut state) = make_state();
    state.network.snapshot.active_vpn = Some("Work WireGuard".to_owned());
    state.search_query.replace_text("Work WireGuard");
    let mut rt = make_page_runtime(state);
    step_and_done(&mut rt);

    assert!(rt.runtime().find("network-eth-row-0-enp4s0").is_some());
    assert!(rt.runtime().find("network-eth-details-0-enp4s0").is_some());
    assert!(rt.runtime().find("network-hero-vpn-pill").is_some());
}

#[test]
fn async_wired_connect_shows_pending_prevents_duplicates_and_clears_on_retry() {
    let (host, mut state) = make_state();
    state.network_disconnect(Some("enp4s0"));
    let dev = find_eth_device(&state, "enp4s0");
    assert!(!dev.connected);
    assert_eq!(dev.state, NM_DEVICE_STATE_DISCONNECTED);

    state.set_force_network_async(true);
    host.set_device_connect_error("enp4s0", Some("DHCP lease timed out".to_owned()));

    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    state.run_network_device_op(
        "enp4s0",
        NetworkDevicePendingOp::Connecting,
        move |h, iface| {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            h.network_connect_device(iface)
        },
    );
    assert_eq!(
        state.network_device_pending_op("enp4s0"),
        Some(NetworkDevicePendingOp::Connecting)
    );
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker started");

    state.network_connect_device("enp4s0");
    assert!(host.recorded_device_connects().is_empty());

    release_tx.send(()).expect("release");
    wait_for_network_ops(&mut state);
    assert_eq!(state.network_device_pending_op("enp4s0"), None);
    assert_eq!(
        state.network_device_failure("enp4s0"),
        Some(&NetworkDeviceFailure {
            op: NetworkDevicePendingOp::Connecting,
            message: "DHCP lease timed out".to_owned(),
        })
    );
    let failed_dev = find_eth_device(&state, "enp4s0");
    assert!(!failed_dev.connected);
    assert_eq!(failed_dev.state, NM_DEVICE_STATE_FAILED);
    assert_eq!(host.recorded_device_connects(), vec!["enp4s0".to_owned()]);

    host.set_device_connect_error("enp4s0", None);
    state.network_connect_device("enp4s0");
    assert_eq!(
        state.network_device_pending_op("enp4s0"),
        Some(NetworkDevicePendingOp::Connecting)
    );
    assert!(state.network_device_failure("enp4s0").is_none());

    wait_for_network_ops(&mut state);
    assert_eq!(state.network_device_pending_op("enp4s0"), None);
    assert!(state.network_device_failure("enp4s0").is_none());
    let reconnected_dev = find_eth_device(&state, "enp4s0");
    assert!(reconnected_dev.connected);
    assert_eq!(reconnected_dev.state, NM_DEVICE_STATE_ACTIVATED);
    assert_eq!(
        host.recorded_device_connects(),
        vec!["enp4s0".to_owned(), "enp4s0".to_owned()]
    );
    assert_eq!(
        host.recorded_device_disconnects(),
        vec![Some("enp4s0".to_owned())]
    );
}
