// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn network_page_wifi_toggle_secured_connect_forget_and_wireguard_vpn() {
    let (host, mut rt) = open_page(SettingsPage::Network);
    let _ = step_expect_frame(&mut rt, "network initial");

    // 1. Toggle Wi-Fi radio off -> clears active SSID and renders cleanly.
    let _ = rt.update_state(|state, _| {
        state.network_set_wifi(false);
        true
    });
    let net_off = host.load_network();
    assert!(!net_off.snapshot.wireless_enabled);
    assert!(net_off.snapshot.active_ssid.is_none());
    let _ = step_expect_frame(&mut rt, "network wifi off");

    connect_guest_wifi(&mut rt, &host);
    forget_guest_wifi(&mut rt, &host);
    toggle_work_vpn(&mut rt, &host);
}

fn connect_guest_wifi(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.network_set_wifi(true);
        state.network_scan();
        state.open_wifi_passphrase("Studio-Guest");
        true
    });
    assert_eq!(host.network_scans(), 1);
    assert_eq!(
        rt.inspect_state(|s| s.wifi_passphrase_target_ssid.clone()),
        Some("Studio-Guest".to_owned())
    );
    step_expect_frame(rt, "network passphrase prompt open");

    let _ = rt.update_state(|state, _| {
        state.network_connect("Studio-Guest", Some("kylver-secret-pass"));
        true
    });
    assert!(rt.inspect_state(|s| s.wifi_passphrase_target_ssid.is_none()));
    let net_connected = host.load_network();
    assert!(net_connected.snapshot.wireless_enabled);
    assert_eq!(
        net_connected.snapshot.active_ssid.as_deref(),
        Some("Studio-Guest")
    );
    assert!(
        net_connected
            .saved_profiles
            .iter()
            .any(|p| p.name == "Studio-Guest")
    );
    step_expect_frame(rt, "network connected to Studio-Guest");
}

fn forget_guest_wifi(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.network_forget("Studio-Guest");
        true
    });
    let net_forgotten = host.load_network();
    assert!(
        !net_forgotten
            .saved_profiles
            .iter()
            .any(|p| p.name == "Studio-Guest")
    );
    assert!(net_forgotten.snapshot.active_ssid.is_none());
    step_expect_frame(rt, "network after forget");
}

fn toggle_work_vpn(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.network_vpn_toggle("wg-work-0001", true);
        true
    });
    let net_vpn_on = host.load_network();
    assert_eq!(
        net_vpn_on.snapshot.active_vpn.as_deref(),
        Some("Work WireGuard")
    );
    assert!(
        net_vpn_on
            .snapshot
            .vpns
            .iter()
            .any(|v| v.uuid == "wg-work-0001" && v.active)
    );
    step_expect_frame(rt, "network wireguard vpn active");

    let _ = rt.update_state(|state, _| {
        state.network_vpn_toggle("wg-work-0001", false);
        true
    });
    assert!(host.load_network().snapshot.active_vpn.is_none());
    step_expect_frame(rt, "network wireguard vpn inactive");
}

#[test]
fn bluetooth_page_adapter_scan_connect_trust_two_step_remove_and_pair() {
    let (host, mut rt) = open_page(SettingsPage::Bluetooth);
    let _ = step_expect_frame(&mut rt, "bluetooth initial");

    // 1. Toggle adapter power off -> on, enable discoverable, and start scan.
    let _ = rt.update_state(|state, _| {
        state.bluetooth_set_powered(false);
        true
    });
    assert!(!host.load_bluetooth().adapters[0].powered);
    let _ = step_expect_frame(&mut rt, "bluetooth powered off");

    let _ = rt.update_state(|state, _| {
        state.bluetooth_set_powered(true);
        state.bluetooth_set_discoverable(true);
        state.bluetooth_set_discovery(true);
        true
    });
    let bt_adapter = host.load_bluetooth().adapters[0].clone();
    assert!(bt_adapter.powered);
    assert!(bt_adapter.discoverable);
    assert!(bt_adapter.discovering);
    let _ = step_expect_frame(&mut rt, "bluetooth discoverable and scanning");

    connect_and_trust_mouse(&mut rt, &host);
    cancel_then_confirm_mouse_removal(&mut rt, &host);
    pair_nearby_keyboard(&mut rt, &host);
}

const MOUSE: &str = "11:22:33:44:55:02";

fn connect_and_trust_mouse(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.bluetooth_connect(MOUSE);
        state.bluetooth_set_trusted(MOUSE, false);
        true
    });
    let mx = host
        .load_bluetooth()
        .devices
        .into_iter()
        .find(|d| d.address == MOUSE)
        .expect("MX Master 3S");
    assert!(mx.connected);
    assert!(!mx.trusted);
    step_expect_frame(rt, "bluetooth connected and untrusted");

    let _ = rt.update_state(|state, _| {
        state.bluetooth_set_trusted(MOUSE, true);
        true
    });
    assert!(
        host.load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == MOUSE && d.trusted)
    );
    step_expect_frame(rt, "bluetooth trusted");
}

fn cancel_then_confirm_mouse_removal(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.arm_bluetooth_remove(MOUSE);
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.bluetooth_remove_confirm_addr.clone()),
        Some(MOUSE.to_owned())
    );
    step_expect_frame(rt, "bluetooth two-step remove armed");

    let _ = rt.update_state(|state, _| {
        state.cancel_bluetooth_remove();
        true
    });
    assert!(rt.inspect_state(|s| s.bluetooth_remove_confirm_addr.is_none()));
    assert!(
        host.load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == MOUSE)
    );
    step_expect_frame(rt, "bluetooth two-step remove cancelled");

    let _ = rt.update_state(|state, _| {
        state.arm_bluetooth_remove(MOUSE);
        state.bluetooth_remove(MOUSE);
        true
    });
    assert!(rt.inspect_state(|s| s.bluetooth_remove_confirm_addr.is_none()));
    assert!(
        !host
            .load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == MOUSE)
    );
    step_expect_frame(rt, "bluetooth after remove");
}

fn pair_nearby_keyboard(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.bluetooth_pair("11:22:33:44:55:03");
        true
    });
    assert!(
        host.load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == "11:22:33:44:55:03" && d.paired)
    );
    step_expect_frame(rt, "bluetooth after pairing nearby device");
}
