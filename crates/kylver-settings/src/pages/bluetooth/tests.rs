// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::BluetoothSnapshot;
use kylver_shell_core::CpuPanelRuntime;
use rune::FontSmoothing;

use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::SettingsPage;
use crate::view::view;
use crate::{SETTINGS_HEIGHT, SETTINGS_WIDTH};

fn base_device(address: &str, alias: &str) -> BluetoothDevice {
    BluetoothDevice {
        path: format!("/org/bluez/hci0/dev_{}", address.replace(':', "_")),
        address: address.to_owned(),
        name: alias.to_owned(),
        alias: alias.to_owned(),
        ..BluetoothDevice::default()
    }
}

#[test]
fn device_icon_maps_freedesktop_hints_and_falls_back_to_bluetooth() {
    assert_eq!(device_icon(Some("audio-headphones")), IconName::Headphones);
    assert_eq!(device_icon(Some("audio-headset")), IconName::Headphones);
    assert_eq!(
        device_icon(Some("  AUDIO-HEADPHONES  ")),
        IconName::Headphones
    );
    assert_eq!(device_icon(Some("input-keyboard")), IconName::Keyboard);
    assert_eq!(device_icon(Some("input-mouse")), IconName::Mouse);
    assert_eq!(device_icon(Some("phone")), IconName::Bluetooth);
    assert_eq!(device_icon(Some("")), IconName::Bluetooth);
    assert_eq!(device_icon(None), IconName::Bluetooth);
}

fn mixed_devices() -> Vec<BluetoothDevice> {
    vec![
        BluetoothDevice {
            icon: Some("input-mouse".to_owned()),
            paired: true,
            trusted: true,
            rssi: Some(-52),
            battery_pct: Some(60),
            ..base_device("AA:BB:CC:DD:EE:01", "Zebra Mouse")
        },
        BluetoothDevice {
            icon: Some("audio-headphones".to_owned()),
            paired: true,
            trusted: true,
            connected: true,
            rssi: Some(-45),
            battery_pct: Some(90),
            ..base_device("AA:BB:CC:DD:EE:02", "Alpha Headphones")
        },
        BluetoothDevice {
            trusted: true,
            ..base_device("AA:BB:CC:DD:EE:03", "Beta Trusted Only")
        },
        BluetoothDevice {
            icon: Some("audio-card".to_owned()),
            rssi: Some(-82),
            ..base_device("AA:BB:CC:DD:EE:04", "Weak Speaker")
        },
        BluetoothDevice {
            icon: Some("input-keyboard".to_owned()),
            rssi: Some(-46),
            ..base_device("AA:BB:CC:DD:EE:05", "Strong Keyboard")
        },
        BluetoothDevice {
            icon: Some("input-gaming".to_owned()),
            ..base_device("AA:BB:CC:DD:EE:06", "No RSSI Gamepad")
        },
        BluetoothDevice {
            blocked: true,
            rssi: Some(-30),
            ..base_device("AA:BB:CC:DD:EE:07", "Blocked Beacon")
        },
        BluetoothDevice {
            icon: Some("audio-headset".to_owned()),
            rssi: Some(-58),
            ..base_device("AA:BB:CC:DD:EE:08", "Medium Earbuds")
        },
    ]
}

#[test]
fn paired_and_nearby_filtering_sorting_and_blocked_exclusion() {
    let devices = mixed_devices();

    let paired: Vec<&str> = paired_devices(&devices)
        .into_iter()
        .map(BluetoothDevice::display_name)
        .collect();
    assert_eq!(
        paired,
        vec!["Alpha Headphones", "Beta Trusted Only", "Zebra Mouse"]
    );

    let nearby: Vec<&str> = nearby_devices(&devices)
        .into_iter()
        .map(BluetoothDevice::display_name)
        .collect();
    assert_eq!(
        nearby,
        vec![
            "Strong Keyboard",
            "Medium Earbuds",
            "Weak Speaker",
            "No RSSI Gamepad",
        ]
    );
}

#[test]
fn search_keywords_and_dynamic_device_matching() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Bluetooth);

    for kw in [
        "bluetooth",
        "bt",
        "pair",
        "headphones",
        "audio",
        "keyboard",
        "mouse",
        "discoverable",
        "scan",
        "adapter",
        "trust",
    ] {
        assert!(
            matches_search(&state, kw),
            "expected keyword `{kw}` to match Bluetooth page"
        );
    }

    assert!(matches_search(&state, "sony wh-1000xm5"));
    assert!(matches_search(&state, "keychron"));
    assert!(matches_search(&state, "11:22:33:44:55:02"));
    assert!(matches_search(&state, "kylver-laptop"));
    assert!(!matches_search(&state, "nonexistent-xyz-token"));

    let mut menu_layer = Vec::new();
    for kw in SEARCH_KEYWORDS.split_whitespace() {
        assert!(
            matches_search(&state, kw),
            "expected SEARCH_KEYWORDS token `{kw}` to match"
        );
        state.search_query.replace_text(kw.to_owned());
        assert!(
            !build(&state, &mut menu_layer).is_empty(),
            "powered-on build must be non-empty for SEARCH_KEYWORDS token `{kw}`"
        );
    }

    state.bluetooth_set_powered(false);
    for kw in SEARCH_KEYWORDS.split_whitespace() {
        assert!(
            matches_search(&state, kw),
            "expected SEARCH_KEYWORDS token `{kw}` to match while powered off"
        );
        state.search_query.replace_text(kw.to_owned());
        assert!(
            !build(&state, &mut menu_layer).is_empty(),
            "powered-off build must be non-empty for SEARCH_KEYWORDS token `{kw}`"
        );
    }
    state.bluetooth_set_powered(true);

    state.search_query.replace_text("keychron".to_owned());
    assert!(!build(&state, &mut menu_layer).is_empty());

    state
        .search_query
        .replace_text("nonexistent-xyz-token".to_owned());
    assert!(build(&state, &mut menu_layer).is_empty());

    let hci0 = BluetoothDevice {
        path: "/org/bluez/hci0/dev_11_22_33_44_55_01".to_owned(),
        address: "11:22:33:44:55:01".to_owned(),
        ..BluetoothDevice::default()
    };
    let hci1 = BluetoothDevice {
        path: "/org/bluez/hci1/dev_11_22_33_44_55_01".to_owned(),
        address: "11:22:33:44:55:01".to_owned(),
        ..BluetoothDevice::default()
    };
    assert_ne!(device_key_suffix(&hci0), device_key_suffix(&hci1));
}

#[test]
fn search_parity_for_powered_state_and_unavailable_variants() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Bluetooth);
    let mut menu_layer = Vec::new();

    for q in ["Bluetooth is turned off", "turned"] {
        let matched = matches_search(&state, q);
        state.search_query.replace_text(q);
        let rendered = build(&state, &mut menu_layer);
        assert!(!matched, "powered-on Bluetooth must not match `{q}`");
        assert_eq!(matched, !rendered.is_empty(), "parity mismatch for `{q}`");
    }

    state.bluetooth_set_powered(false);
    for q in ["Bluetooth is turned off", "turned"] {
        let matched = matches_search(&state, q);
        state.search_query.replace_text(q);
        let rendered = build(&state, &mut menu_layer);
        assert!(matched, "powered-off Bluetooth must match `{q}`");
        assert_eq!(matched, !rendered.is_empty(), "parity mismatch for `{q}`");
    }

    state.bluetooth = BluetoothSnapshot::default();
    for (q, expected) in [
        ("BlueZ daemon unavailable", true),
        ("org.bluez", true),
        ("No Bluetooth adapter detected", false),
        ("dongles", false),
    ] {
        let matched = matches_search(&state, q);
        state.search_query.replace_text(q);
        let rendered = build(&state, &mut menu_layer);
        assert_eq!(matched, expected, "unavailable matches_search(`{q}`)");
        assert_eq!(
            matched,
            !rendered.is_empty(),
            "unavailable parity mismatch for `{q}`"
        );
    }

    state.bluetooth = BluetoothSnapshot {
        available: true,
        adapters: Vec::new(),
        devices: Vec::new(),
    };
    for (q, expected) in [
        ("No Bluetooth adapter detected", true),
        ("dongles", true),
        ("BlueZ daemon unavailable", false),
        ("org.bluez", false),
    ] {
        let matched = matches_search(&state, q);
        state.search_query.replace_text(q);
        let rendered = build(&state, &mut menu_layer);
        assert_eq!(matched, expected, "no-adapter matches_search(`{q}`)");
        assert_eq!(
            matched,
            !rendered.is_empty(),
            "no-adapter parity mismatch for `{q}`"
        );
    }
}

#[test]
fn search_parity_ignores_non_default_adapter_alias_and_path() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Bluetooth);
    let default_alias = state
        .bluetooth
        .default_adapter()
        .expect("default adapter present")
        .alias
        .clone();
    state.bluetooth.adapters.push(BluetoothAdapter {
        path: "/org/bluez/hci1".to_owned(),
        alias: "USB-Dongle-Secondary".to_owned(),
        powered: false,
        discoverable: false,
        discovering: false,
    });
    let mut menu_layer = Vec::new();

    for q in ["USB-Dongle-Secondary", "/org/bluez/hci1"] {
        let matched = matches_search(&state, q);
        state.search_query.replace_text(q);
        let rendered = build(&state, &mut menu_layer);
        assert!(!matched, "non-default adapter query `{q}` must not match");
        assert_eq!(
            matched,
            !rendered.is_empty(),
            "multi-adapter parity mismatch for `{q}`"
        );
    }

    let matched_default = matches_search(&state, &default_alias);
    state.search_query.replace_text(&default_alias);
    let rendered_default = build(&state, &mut menu_layer);
    assert!(matched_default);
    assert_eq!(matched_default, !rendered_default.is_empty());
}

#[test]
fn bluetooth_state_mutations_via_in_memory_host() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Bluetooth);

    check_discovery(&mut state);
    let sony_addr = "11:22:33:44:55:01";
    check_connection_and_trust(&mut state, sony_addr);
    check_pairing(&mut state);
    check_removal(&mut state, sony_addr);
    state.bluetooth_set_powered(false);
    let adapter_off = state
        .bluetooth
        .default_adapter()
        .expect("adapter powered off");
    assert!(!adapter_off.powered);
    assert!(!adapter_off.discoverable);
    assert!(!adapter_off.discovering);
    assert!(state.bluetooth.devices.iter().all(|d| !d.connected));

    state.bluetooth_set_powered(true);
    assert!(
        state
            .bluetooth
            .default_adapter()
            .expect("adapter powered on")
            .powered
    );
}

fn check_discovery(state: &mut SettingsState) {
    assert!(state.bluetooth.available);
    let adapter = state
        .bluetooth
        .default_adapter()
        .expect("default fixture adapter");
    assert!(adapter.powered);
    assert!(!adapter.discoverable);
    assert!(!adapter.discovering);

    state.bluetooth_set_discoverable(true);
    state.bluetooth_set_discovery(true);
    let adapter = state
        .bluetooth
        .default_adapter()
        .expect("adapter after scan toggle");
    assert!(adapter.discoverable);
    assert!(adapter.discovering);
    assert!(state.save_error.is_none());

    state.bluetooth_set_discovery(false);
    assert!(
        !state
            .bluetooth
            .default_adapter()
            .expect("adapter after stop scan")
            .discovering
    );
}

fn check_connection_and_trust(state: &mut SettingsState, sony_addr: &str) {
    fn sony<'a>(state: &'a SettingsState, address: &str) -> &'a BluetoothDevice {
        state
            .bluetooth
            .devices
            .iter()
            .find(|d| d.address == address)
            .expect("sony present")
    }
    state.bluetooth_disconnect(sony_addr);
    assert!(!sony(state, sony_addr).connected);
    state.bluetooth_connect(sony_addr);
    assert!(sony(state, sony_addr).connected);
    state.bluetooth_set_trusted(sony_addr, false);
    assert!(!sony(state, sony_addr).trusted);
    state.bluetooth_set_trusted(sony_addr, true);
    assert!(sony(state, sony_addr).trusted);
}

fn check_pairing(state: &mut SettingsState) {
    let keychron_addr = "11:22:33:44:55:03";
    assert!(
        nearby_devices(&state.bluetooth.devices)
            .iter()
            .any(|d| d.address == keychron_addr)
    );
    state.bluetooth_pair(keychron_addr);
    assert!(
        paired_devices(&state.bluetooth.devices)
            .iter()
            .any(|d| d.address == keychron_addr)
    );
    assert!(
        !nearby_devices(&state.bluetooth.devices)
            .iter()
            .any(|d| d.address == keychron_addr)
    );
}

fn check_removal(state: &mut SettingsState, sony_addr: &str) {
    state.arm_bluetooth_remove(sony_addr);
    assert_eq!(
        state.bluetooth_remove_confirm_addr.as_deref(),
        Some(sony_addr)
    );
    state.cancel_bluetooth_remove();
    assert!(state.bluetooth_remove_confirm_addr.is_none());
    assert!(
        state
            .bluetooth
            .devices
            .iter()
            .any(|d| d.address == sony_addr),
        "canceling two-step remove must preserve device"
    );

    state.arm_bluetooth_remove(sony_addr);
    state.bluetooth_remove(sony_addr);
    assert!(state.bluetooth_remove_confirm_addr.is_none());
    assert!(
        !state
            .bluetooth
            .devices
            .iter()
            .any(|d| d.address == sony_addr),
        "confirming remove must delete device"
    );
}

#[test]
fn headless_cpu_runtime_renders_all_bluetooth_states() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let state = SettingsState::new(host, SettingsPage::Bluetooth);
    let mut rt = CpuPanelRuntime::new(
        "org.kylver.Settings.bt-test",
        state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create GPU-free CpuPanelRuntime");
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

    let step_and_assert = |rt: &mut CpuPanelRuntime<SettingsState>, label: &str| {
        let commit = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step_frame must succeed")
            .expect("dirty bluetooth frame must emit commit");
        assert!(
            commit.instance_count > 10,
            "{label}: expected > 10 rendered instances, got {}",
            commit.instance_count
        );
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    };

    step_and_assert(&mut rt, "rich powered state");
    step_pending_pairing_state(&mut rt, &step_and_assert);

    let _ = rt.update_state(|s, _| {
        s.bluetooth_set_discovery(true);
        s.arm_bluetooth_remove("11:22:33:44:55:01");
        true
    });
    step_and_assert(&mut rt, "remove-confirm armed & scanning state");

    let _ = rt.update_state(|s, _| {
        s.cancel_bluetooth_remove();
        s.bluetooth.devices.clear();
        true
    });
    step_and_assert(&mut rt, "empty devices scanning state");

    let _ = rt.update_state(|s, _| {
        s.bluetooth_set_discovery(false);
        s.bluetooth.devices.clear();
        true
    });
    step_and_assert(&mut rt, "empty devices idle state");

    let _ = rt.update_state(|s, _| {
        s.bluetooth_set_powered(false);
        true
    });
    step_and_assert(&mut rt, "powered-off state");

    let _ = rt.update_state(|s, _| {
        s.bluetooth = BluetoothSnapshot {
            available: true,
            adapters: Vec::new(),
            devices: Vec::new(),
        };
        true
    });
    step_and_assert(&mut rt, "no-adapter state");

    let _ = rt.update_state(|s, _| {
        s.bluetooth = BluetoothSnapshot::default();
        true
    });
    step_and_assert(&mut rt, "bluez-unavailable state");
}

fn step_pending_pairing_state(
    rt: &mut CpuPanelRuntime<SettingsState>,
    step_and_assert: &impl Fn(&mut CpuPanelRuntime<SettingsState>, &str),
) {
    let _ = rt.update_state(|s, _| {
        s.set_force_bluetooth_async(true);
        s.hardware_ops
            .bluetooth
            .mark_pending_for_test("11:22:33:44:55:03", BluetoothDevicePendingOp::Pairing);
        true
    });
    step_and_assert(rt, "pending pairing state");
    let _ = rt.update_state(|s, _| {
        s.hardware_ops
            .bluetooth
            .clear_pending_for_test("11:22:33:44:55:03");
        s.set_force_bluetooth_async(false);
        true
    });
}
