// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_kit::KylverLook;
use kylver_services::BluetoothDevice;

use super::{confirmation_palette, repair_copy};
use crate::controls::{
    MIN_BODY_CONTRAST, card_surface, composite_srgb_over, linear_contrast_ratio,
};
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::pages::bluetooth::device_key_suffix;
use crate::state::{SettingsPage, SettingsState};

fn base_device(address: &str, alias: &str) -> BluetoothDevice {
    BluetoothDevice {
        path: format!("/org/bluez/hci0/dev_{}", address.replace(':', "_")),
        address: address.to_owned(),
        name: alias.to_owned(),
        alias: alias.to_owned(),
        ..BluetoothDevice::default()
    }
}

fn new_bt_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    (
        host,
        SettingsState::new(trait_host, SettingsPage::Bluetooth),
    )
}

#[test]
fn repair_copy_and_palette_meet_wcag_aa_across_bundled_themes() {
    let copy_cases = [
        (
            Some("input-mouse"),
            "You\u{2019}ll need to pair this mouse again to use it.",
        ),
        (
            Some("input-keyboard"),
            "You\u{2019}ll need to pair this keyboard again to use it.",
        ),
        (
            Some("audio-headphones"),
            "You\u{2019}ll need to pair these headphones again to use them.",
        ),
        (
            Some("audio-headset"),
            "You\u{2019}ll need to pair these headphones again to use them.",
        ),
        (
            None,
            "You\u{2019}ll need to pair this device again to use it.",
        ),
    ];
    for (icon, expected) in copy_cases {
        assert_eq!(repair_copy(icon), expected);
    }

    for tokens in kylver_tokens::bundled_presets() {
        let look = KylverLook::from_tokens_with_focus(&tokens, true);
        let pal = confirmation_palette(&look);
        let base_bg = look.transparency.opaque(look.kit.c.bg_base);
        let card_bg = composite_srgb_over(card_surface(&look), base_bg);
        let row_bg = composite_srgb_over(pal.tint_fill, card_bg);
        let cancel_bg = composite_srgb_over(pal.cancel_fill, row_bg);
        let danger_bg = composite_srgb_over(pal.danger_fill, row_bg);
        let danger_hover_bg = composite_srgb_over(pal.danger_hover, danger_bg);

        for (role, fg, bg, min_ratio) in [
            ("title", pal.title_ink, row_bg, MIN_BODY_CONTRAST),
            ("body", pal.body_ink, row_bg, MIN_BODY_CONTRAST),
            ("icon", pal.icon_ink, row_bg, 3.0),
            ("cancel", pal.cancel_ink, cancel_bg, MIN_BODY_CONTRAST),
            ("danger", pal.danger_ink, danger_bg, MIN_BODY_CONTRAST),
            (
                "danger_hover",
                pal.danger_ink,
                danger_hover_bg,
                MIN_BODY_CONTRAST,
            ),
        ] {
            let ratio = linear_contrast_ratio(composite_srgb_over(fg, bg), bg);
            assert!(
                ratio >= min_ratio,
                "{}: {role} contrast {ratio:.2} < {min_ratio:.1}",
                tokens.name
            );
        }
    }
}

#[test]
fn remove_confirm_tracks_device_id_across_reorder_disappearance_and_adapters() {
    let (host, mut state) = new_bt_state();
    let mx_addr = "11:22:33:44:55:02";
    let mx_suffix = "-org-bluez-hci0-dev-11-22-33-44-55-02";
    state.arm_bluetooth_remove(mx_addr);
    assert_eq!(
        state.bluetooth_remove_confirm_addr.as_deref(),
        Some(mx_addr)
    );
    assert_eq!(
        state.nav.pending_focus_target.as_deref(),
        Some(format!("bt-remove-cancel-{mx_suffix}").as_str())
    );

    let mut earlier = base_device("11:22:33:44:55:09", "AAA Studio Headphones");
    earlier.paired = true;
    earlier.trusted = true;
    earlier.connected = true;
    state.bluetooth.devices.insert(0, earlier.clone());

    let mx = state
        .bluetooth
        .devices
        .iter()
        .find(|d| d.address == mx_addr)
        .expect("MX Master 3S still present");
    assert!(state.bluetooth_matches_remove_confirm(mx));
    assert!(!state.bluetooth_matches_remove_confirm(&earlier));

    state.nav.pending_focus_target = None;
    state.cancel_bluetooth_remove();
    assert!(state.bluetooth_remove_confirm_addr.is_none());
    assert_eq!(
        state.nav.pending_focus_target.as_deref(),
        Some(format!("bt-remove-arm-{mx_suffix}").as_str())
    );

    state.arm_bluetooth_remove(mx_addr);
    host.bluetooth_remove(mx_addr)
        .expect("remove mouse from host");
    state.refresh_bluetooth();
    assert!(state.bluetooth_remove_confirm_addr.is_none());
    assert!(state.hardware_ops.bluetooth.remove_confirm_path.is_none());

    let mut hci0_dev = base_device("AA:BB:CC:DD:EE:99", "Shared Address Mouse");
    hci0_dev.path = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_99".to_owned();
    hci0_dev.paired = true;
    let mut hci1_dev = hci0_dev.clone();
    hci1_dev.path = "/org/bluez/hci1/dev_AA_BB_CC_DD_EE_99".to_owned();
    state.bluetooth.devices = vec![hci0_dev.clone(), hci1_dev.clone()];

    state.arm_bluetooth_remove_device(&hci1_dev.path, &hci1_dev.address);
    assert!(!state.bluetooth_matches_remove_confirm(&hci0_dev));
    assert!(state.bluetooth_matches_remove_confirm(&hci1_dev));
    assert!(!state.confirm_bluetooth_remove_matches("", &hci1_dev.address));
    assert!(state.confirm_bluetooth_remove_matches(&hci1_dev.path, &hci1_dev.address));

    state.nav.pending_focus_target = None;
    state.cancel_bluetooth_remove();
    assert_eq!(
        state.nav.pending_focus_target.as_deref(),
        Some("bt-remove-arm--org-bluez-hci1-dev-aa-bb-cc-dd-ee-99")
    );

    state.bluetooth.devices = vec![earlier.clone()];
    state.bluetooth_remove_confirm_addr = Some(mx_addr.to_owned());
    state.nav.pending_focus_target = None;
    state.cancel_bluetooth_remove();
    let earlier_suffix = device_key_suffix(&earlier);
    assert_eq!(
        state.nav.pending_focus_target.as_deref(),
        Some(format!("bt-remove-arm-{earlier_suffix}").as_str())
    );
}
