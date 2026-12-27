// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{NetworkDeviceInfo, NetworkKind};
use rune::TextEdit;

fn observe_network_tree(
    obs: &mut kylver_settings::SettingsObservation,
    rt: &mut Panel,
    surface_id: u32,
) -> Vec<String> {
    obs.request(rt, surface_id);
    let commit = obs
        .step_frame(rt, 0.016)
        .expect("step observed network frame")
        .expect("committed network frame");
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    let tree = obs
        .panel_tree(rt, surface_id, commit.frame_seq)
        .expect("network panel tree");
    tree.validate_tree().expect("valid network panel tree");
    tree.nodes
        .iter()
        .filter(|n| n.role == "button")
        .filter_map(|n| n.name.clone())
        .collect()
}

fn assert_no_bare_connect_or_disconnect(names: &[String], ctx: &str) {
    for forbidden in ["Connect", "Disconnect"] {
        assert!(
            !names.iter().any(|n| n == forbidden),
            "{ctx}: found ambiguous bare `{forbidden}` button in {names:?}"
        );
    }
}

fn assert_key_focused(rt: &Panel, key: &str, ctx: &str) {
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|el| el.focused && el.key.as_deref() == Some(key)),
        "{ctx}: expected `{key}` to be focused"
    );
}

fn assert_key_disabled(rt: &Panel, key: &str, expected: bool, ctx: &str) {
    let el = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{ctx}: missing element `{key}`"));
    assert_eq!(el.disabled, expected, "{ctx}: `{key}` disabled mismatch");
}

fn assert_within_container(inner: [f32; 4], outer: [f32; 4], label: &str) {
    let eps = 1.5;
    assert!(
        inner[0] >= outer[0] - eps && inner[0] + inner[2] <= outer[0] + outer[2] + eps,
        "{label}: {inner:?} overflows container {outer:?}"
    );
}

fn assert_vpn_target_labels(rt: &mut Panel, obs: &mut kylver_settings::SettingsObservation) {
    click_control(rt, "network-vpn-toggle-0-wg-work-0001", "connect VPN");
    let vpn_on = observe_network_tree(obs, rt, 31);
    assert_no_bare_connect_or_disconnect(&vpn_on, "vpn active");
    assert!(vpn_on.iter().any(|n| n == "Disconnect Work WireGuard"));
    click_control(rt, "network-vpn-toggle-0-wg-work-0001", "disconnect VPN");
    let vpn_off = observe_network_tree(obs, rt, 31);
    assert!(vpn_off.iter().any(|n| n == "Connect to Work WireGuard"));
}

fn assert_passphrase_join_disabled_state(
    rt: &mut Panel,
    obs: &mut kylver_settings::SettingsObservation,
) {
    assert!(
        rt.runtime()
            .find("network-wifi-connect-Studio-Guest")
            .is_none(),
        "redundant Connect to Studio-Guest button must hide while passphrase form is open"
    );
    assert_key_focused(
        rt,
        "settings-text-wifi-passphrase-Studio-Guest",
        "opening passphrase form",
    );
    assert_key_disabled(
        rt,
        "network-wifi-passphrase-connect-Studio-Guest",
        true,
        "empty passphrase disables Join Studio-Guest",
    );
    let open_names = observe_network_tree(obs, rt, 31);
    assert_no_bare_connect_or_disconnect(&open_names, "with passphrase open");
    for expected in [
        "Join Studio-Guest",
        "Connect to Cafe-Open",
        "Connect to Work WireGuard",
    ] {
        assert!(open_names.iter().any(|n| n == expected), "{open_names:?}");
    }

    for (draft, disabled, ctx) in [
        ("pass1234", false, "non-empty passphrase enables Join"),
        ("", true, "cleared passphrase disables Join again"),
    ] {
        let _ = rt.update_state(|state, _| {
            state.draft_edits.insert(
                "wifi-passphrase-Studio-Guest".to_owned(),
                TextEdit::new(draft).secure(),
            );
            true
        });
        step_expect_frame(rt, ctx);
        assert_key_disabled(
            rt,
            "network-wifi-passphrase-connect-Studio-Guest",
            disabled,
            ctx,
        );
    }
}

fn assert_passphrase_cancel_restores_focus(rt: &mut Panel) {
    click_control(
        rt,
        "network-wifi-passphrase-cancel-Studio-Guest",
        "cancel empty passphrase",
    );
    assert!(rt.inspect_state(|s| s.wifi_passphrase_target_ssid.is_none()));
    assert_key_focused(
        rt,
        "network-wifi-connect-Studio-Guest",
        "Cancel restores focus to Studio-Guest row button",
    );

    click_control(
        rt,
        "network-wifi-connect-Studio-Guest",
        "reopen Studio-Guest passphrase",
    );
    assert_key_focused(
        rt,
        "settings-text-wifi-passphrase-Studio-Guest",
        "reopen focuses passphrase input",
    );
    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    step_expect_frame(rt, "escape closes passphrase");
    assert!(rt.inspect_state(|s| s.wifi_passphrase_target_ssid.is_none()));
    assert_key_focused(
        rt,
        "network-wifi-connect-Studio-Guest",
        "Escape restores focus to Studio-Guest row button",
    );
}

#[test]
fn network_qualifies_connect_and_disconnect_actions_by_target_and_restores_focus() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Network, (1440.0, 900.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);
    let _ = rt.update_state(|state, _| {
        state.network.snapshot.devices.push(NetworkDeviceInfo {
            object_path: "/org/freedesktop/NetworkManager/Devices/3".to_owned(),
            iface: "enp5s0".to_owned(),
            kind: NetworkKind::Ethernet,
            state: 30,
            connected: false,
            ipv4_address: None,
            gateway: None,
            speed_mbps: None,
            carrier: Some(true),
        });
        true
    });
    let mut obs = kylver_settings::SettingsObservation::new();

    let before = observe_network_tree(&mut obs, &mut rt, 31);
    assert_no_bare_connect_or_disconnect(&before, "before passphrase open");
    for expected in [
        "Disconnect enp4s0",
        "Connect to enp5s0",
        "Disconnect Kylver-5G",
        "Connect to Studio-Guest",
        "Connect to Cafe-Open",
        "Connect to Work WireGuard",
    ] {
        assert!(before.iter().any(|n| n == expected), "missing `{expected}`");
    }

    assert_vpn_target_labels(&mut rt, &mut obs);
    click_control(
        &mut rt,
        "network-wifi-connect-Studio-Guest",
        "open Studio-Guest passphrase",
    );
    assert_passphrase_join_disabled_state(&mut rt, &mut obs);
    assert_passphrase_cancel_restores_focus(&mut rt);
}

fn rect_within(inner: [f32; 4], outer: [f32; 4]) -> bool {
    let eps = 0.5;
    inner[0] >= outer[0] - eps
        && inner[0] + inner[2] <= outer[0] + outer[2] + eps
        && inner[1] >= outer[1] - eps
        && inner[1] + inner[3] <= outer[1] + outer[3] + eps
}

fn assert_details_trailing_chevron(els: &[rune::ElementInfo], details_btn: [f32; 4], ctx: &str) {
    let details_label = els
        .iter()
        .find(|el| el.text.as_deref() == Some("Details") && rect_within(el.rect, details_btn))
        .unwrap_or_else(|| panic!("{ctx}: missing Details label"))
        .rect;
    let trailing_icon = els.iter().find(|el| {
        el.text.is_none()
            && el.rect[2] > 0.0
            && el.rect[2] < details_btn[2]
            && el.rect[0] >= details_label[0] + details_label[2] - 0.5
            && rect_within(el.rect, details_btn)
    });
    assert!(
        trailing_icon.is_some(),
        "{ctx}: expected trailing chevron to the right of Details label"
    );
}

#[test]
fn network_passphrase_layout_fits_wide_and_compact_viewports_and_both_corner_styles() {
    for roundness in [1.0_f32, 0.0_f32] {
        for (w, h) in [
            (1440.0, 900.0),
            (879.0, 640.0),
            (760.0, 640.0),
            (620.0, 560.0),
        ] {
            let (_host, mut rt) = open_page_at_size(SettingsPage::Network, (w, h));
            let _ = rt.update_state(|state, _| {
                state.patch_theme(ThemeOverride {
                    roundness: Some(roundness),
                    ..ThemeOverride::default()
                });
                state.open_wifi_passphrase("Studio-Guest");
                true
            });
            let ctx = format!("network {w}x{h} roundness={roundness}");
            step_expect_frame(&mut rt, &ctx);

            let els = rt.runtime().elements();
            let rect_of = |key: &str| {
                els.iter()
                    .find(|el| el.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("{ctx}: missing `{key}`"))
                    .rect
            };

            let wifi_card = rect_of("network-card-wifi");
            let pass_row = rect_of("network-wifi-passphrase-row-Studio-Guest");
            let pass_box = rect_of("network-wifi-passphrase-box-Studio-Guest");
            let cancel_btn = rect_of("network-wifi-passphrase-cancel-Studio-Guest");
            let join_btn = rect_of("network-wifi-passphrase-connect-Studio-Guest");
            let vpn_card = rect_of("network-card-vpn");
            let vpn_btn = rect_of("network-vpn-toggle-0-wg-work-0001");

            assert_within_container(pass_row, wifi_card, &format!("{ctx} pass_row"));
            assert_within_container(pass_box, pass_row, &format!("{ctx} pass_box"));
            assert_within_container(cancel_btn, pass_row, &format!("{ctx} cancel_btn"));
            assert_within_container(join_btn, pass_row, &format!("{ctx} join_btn"));
            assert_within_container(vpn_btn, vpn_card, &format!("{ctx} vpn_btn"));
            assert_details_trailing_chevron(
                &els,
                rect_of("network-eth-details-toggle-0-enp4s0"),
                &ctx,
            );

            assert_eq!(
                rt.inspect_state(|s| s.look.round(10.0)) == 0.0,
                roundness == 0.0,
                "{ctx}"
            );
            assert!(
                rt.runtime().live_only_warnings().is_empty(),
                "{ctx}: unexpected live_only warnings: {:?}",
                rt.runtime().live_only_warnings()
            );
        }
    }
}
