// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_services::{NetworkKind, WifiAccessPoint};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::ThemeOverride;
use rune::{Key, KeyEvent, PointerButton};

use super::super::active::ethernet_details_disclosure_id;
use super::make_state;
use crate::state::SettingsState;
use crate::{SETTINGS_HEIGHT, SETTINGS_WIDTH, SettingsObservation, view};

fn wifi_state() -> SettingsState {
    let (_host, mut state) = make_state();
    state.network.snapshot.active_kind = NetworkKind::Wifi;
    state.network.snapshot.active_iface = Some("wlan0".to_owned());
    state.network.snapshot.active_ssid = Some("Kylver-5G".to_owned());
    state.network.snapshot.ipv4_address = Some("192.168.1.42".to_owned());
    state.network.snapshot.gateway = Some("192.168.1.1".to_owned());
    state.network.dns_servers = vec!["1.1.1.1".to_owned(), "8.8.8.8".to_owned()];
    state.network.mac_address = Some("DC:A6:32:AA:BB:CC".to_owned());
    state.network.snapshot.access_points = vec![WifiAccessPoint {
        ssid: "Kylver-5G".to_owned(),
        bssid: "AA:BB:CC:11:22:33".to_owned(),
        strength: 82,
        frequency_mhz: 5180,
        band: "5ghz".to_owned(),
        secured: true,
        active: true,
    }];
    state
}

fn make_runtime(state: SettingsState, size: (f32, f32)) -> CpuPanelRuntime<SettingsState> {
    let mut rt = CpuPanelRuntime::new(crate::APP_ID, state, view, size, 1.0)
        .expect("create settings runtime");
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);
    rt
}

fn step(rt: &mut CpuPanelRuntime<SettingsState>) {
    let glass = rt.inspect_state(|s| s.glass_spec());
    let commit = rt
        .step_frame(0.016, glass)
        .expect("step_frame")
        .expect("frame commit");
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

fn button_names(
    obs: &mut SettingsObservation,
    rt: &mut CpuPanelRuntime<SettingsState>,
) -> Vec<String> {
    obs.request(rt, 99);
    let commit = obs
        .step_frame(rt, 0.016)
        .expect("observed step_frame")
        .expect("observed commit");
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    let tree = obs
        .panel_tree(rt, 99, commit.frame_seq)
        .expect("panel tree");
    tree.validate_tree().expect("valid panel tree");
    tree.nodes
        .iter()
        .filter(|n| n.role == "button")
        .filter_map(|n| n.name.clone())
        .collect()
}

fn rect_of(rt: &CpuPanelRuntime<SettingsState>, key: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .rect
}

fn rect_within(inner: [f32; 4], outer: [f32; 4]) -> bool {
    let eps = 1.5;
    inner[0] >= outer[0] - eps
        && inner[0] + inner[2] <= outer[0] + outer[2] + eps
        && inner[1] >= outer[1] - eps
        && inner[1] + inner[3] <= outer[1] + outer[3] + eps
}

#[test]
fn network_link_details_copy_buttons_labels_visibility_and_empty_values() {
    let mut obs = SettingsObservation::new();
    let mut rt = make_runtime(wifi_state(), (SETTINGS_WIDTH, SETTINGS_HEIGHT));
    step(&mut rt);

    let names = button_names(&mut obs, &mut rt);
    for (key, expected_label) in [
        ("ipv4", "Copy IPv4"),
        ("gateway", "Copy Gateway"),
        ("dns", "Copy DNS"),
        ("mac", "Copy MAC"),
        ("link", "Copy Link"),
    ] {
        let btn_key = format!("network-detail-copy-{key}");
        let rect = rect_of(&rt, &btn_key);
        assert!(rect[2] >= 24.0 && rect[3] >= 24.0, "{btn_key}: {rect:?}");
        assert!(
            names.iter().any(|n| n == expected_label),
            "missing accessible name `{expected_label}` in {names:?}"
        );
    }

    let _ = rt.update_state(|s, _| {
        s.network.snapshot.ipv4_address = Some("   ".to_owned());
        s.network.dns_servers.clear();
        s.network.mac_address = None;
        s.network.snapshot.access_points.clear();
        s.network.snapshot.devices.clear();
        true
    });
    let names_after = button_names(&mut obs, &mut rt);
    for hidden_key in ["ipv4", "dns", "mac", "link"] {
        assert!(
            rt.runtime()
                .find(&format!("network-detail-copy-{hidden_key}"))
                .is_none(),
            "empty detail `{hidden_key}` must hide its copy button"
        );
    }
    assert!(rt.runtime().find("network-detail-copy-gateway").is_some());
    assert!(names_after.iter().any(|n| n == "Copy Gateway"));
    assert!(!names_after.iter().any(|n| n == "Copy IPv4"));
    assert!(!names_after.iter().any(|n| n == "Copy DNS"));
    assert!(!names_after.iter().any(|n| n == "Copy MAC"));
    assert!(!names_after.iter().any(|n| n == "Copy Link"));
}

fn take_copied(rt: &mut CpuPanelRuntime<SettingsState>) -> Option<String> {
    let mut copied = None;
    let _ = rt.update_state(|s, _| {
        copied = s.take_pending_clipboard_copy();
        true
    });
    copied
}

fn assert_feedback_expiry_and_failure(
    obs: &mut SettingsObservation,
    rt: &mut CpuPanelRuntime<SettingsState>,
) {
    let _ = rt.update_state(|s, _| {
        let now = Instant::now();
        s.copy_network_detail_at("mac", "DC:A6:32:AA:BB:CC", now);
        assert_eq!(
            s.take_pending_clipboard_copy().as_deref(),
            Some("DC:A6:32:AA:BB:CC")
        );
        assert!(!s.tick_copied_network_detail(
            now + SettingsState::COPY_FEEDBACK_DURATION - Duration::from_millis(1)
        ));
        assert!(s.is_network_detail_copied("mac"));
        assert!(s.tick_copied_network_detail(now + SettingsState::COPY_FEEDBACK_DURATION));
        assert!(!s.is_network_detail_copied("mac"));
        true
    });
    let names = button_names(obs, rt);
    assert!(names.iter().any(|n| n == "Copy MAC"));

    let _ = rt.update_state(|s, _| {
        s.copy_network_detail("dns", "   ");
        assert!(s.take_pending_clipboard_copy().is_none());
        assert!(!s.is_network_detail_copied("dns"));

        s.copy_network_detail("dns", "1.1.1.1");
        s.report_clipboard_copy_failed();
        assert!(!s.is_network_detail_copied("dns"));
        assert!(s.save_error.is_some());
        true
    });
}

#[test]
fn network_copy_button_click_keyboard_feedback_and_expiry() {
    let mut obs = SettingsObservation::new();
    let mut rt = make_runtime(wifi_state(), (SETTINGS_WIDTH, SETTINGS_HEIGHT));
    step(&mut rt);

    let ipv4_rect = rect_of(&rt, "network-detail-copy-ipv4");
    let cx = ipv4_rect[0] + ipv4_rect[2] * 0.5;
    let cy = ipv4_rect[1] + ipv4_rect[3] * 0.5;
    rt.pointer_move(cx, cy);
    crate::dispatch_pointer_button(&mut rt, cx, cy, PointerButton::Primary, true);
    crate::dispatch_pointer_button(&mut rt, cx, cy, PointerButton::Primary, false);
    step(&mut rt);
    assert_eq!(take_copied(&mut rt).as_deref(), Some("192.168.1.42"));
    assert!(rt.inspect_state(|s| s.is_network_detail_copied("ipv4")));

    let names = button_names(&mut obs, &mut rt);
    assert!(names.iter().any(|n| n == "Copied IPv4"));
    assert!(!names.iter().any(|n| n == "Copy IPv4"));

    rt.set_keyboard_focus(true);
    let _ = rt.update_state(|_, tx| {
        tx.focus("network-detail-copy-mac", true);
        true
    });
    step(&mut rt);
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|el| el.focused && el.key.as_deref() == Some("network-detail-copy-mac")),
        "expected network-detail-copy-mac to be focused"
    );
    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    step(&mut rt);
    assert_eq!(take_copied(&mut rt).as_deref(), Some("DC:A6:32:AA:BB:CC"));
    assert!(rt.inspect_state(|s| s.is_network_detail_copied("mac")));
    assert!(!rt.inspect_state(|s| s.is_network_detail_copied("ipv4")));

    let names = button_names(&mut obs, &mut rt);
    assert!(names.iter().any(|n| n == "Copied MAC"));
    assert!(names.iter().any(|n| n == "Copy IPv4"));

    let _ = rt.key_event(KeyEvent::from(Key::Text(" ".to_owned())), true, false);
    step(&mut rt);
    assert_eq!(take_copied(&mut rt).as_deref(), Some("DC:A6:32:AA:BB:CC"));

    assert_feedback_expiry_and_failure(&mut obs, &mut rt);
}

#[test]
fn expanded_ethernet_details_show_copy_buttons_except_throughput() {
    let (_host, state) = make_state();
    let mut rt = make_runtime(state, (SETTINGS_WIDTH, SETTINGS_HEIGHT));
    let disc_id = ethernet_details_disclosure_id("enp4s0");
    let _ = rt.update_state(|s, _| {
        s.toggle_disclosure(&disc_id, false);
        true
    });
    step(&mut rt);

    for key in ["0-ipv4", "0-gateway", "0-link", "dns", "mac"] {
        assert!(
            rt.runtime()
                .find(&format!("network-detail-copy-{key}"))
                .is_some(),
            "missing copy button for ethernet detail `{key}`"
        );
    }
    assert!(
        rt.runtime()
            .find("network-detail-copy-throughput")
            .is_none(),
        "live throughput readout must not render a copy button"
    );
}

#[test]
fn network_link_details_copy_layout_fits_narrow_and_wide_viewports() {
    for roundness in [1.0_f32, 0.0_f32] {
        for (w, h) in [(1440.0, 900.0), (879.0, 640.0), (620.0, 560.0)] {
            let mut rt = make_runtime(wifi_state(), (w, h));
            let _ = rt.update_state(|s, _| {
                s.patch_theme(ThemeOverride {
                    roundness: Some(roundness),
                    ..ThemeOverride::default()
                });
                let next = wifi_state();
                s.network = next.network;
                s.network.dns_servers = vec![
                    "1.1.1.1".to_owned(),
                    "8.8.8.8".to_owned(),
                    "9.9.9.9".to_owned(),
                    "2001:4860:4860::8888".to_owned(),
                ];
                true
            });
            step(&mut rt);

            let ctx = format!("network copy details {w}x{h} roundness={roundness}");
            let row_rect = rect_of(&rt, "network-link-details-row");
            for key in ["ipv4", "gateway", "dns", "mac", "link"] {
                let cell = rect_of(&rt, &format!("network-detail-{key}"));
                let btn = rect_of(&rt, &format!("network-detail-copy-{key}"));
                assert!(
                    rect_within(cell, row_rect),
                    "{ctx}: cell `{key}` {cell:?} overflows row {row_rect:?}"
                );
                assert!(
                    rect_within(btn, cell),
                    "{ctx}: copy button `{key}` {btn:?} overflows cell {cell:?}"
                );
                assert!(
                    btn[2] >= 24.0 && btn[3] >= 24.0,
                    "{ctx}: copy button `{key}` too small: {btn:?}"
                );
            }
        }
    }
}

#[test]
fn copy_button_icon_contrast_meets_ui_requirements_across_presets() {
    use crate::controls::{
        card_surface, composite_srgb_over, linear_contrast_ratio, readable_accent_ink,
        readable_body_ink,
    };
    use kylver_kit::KylverLook;

    for tokens in kylver_tokens::bundled_presets() {
        let look = KylverLook::from_tokens_with_focus(&tokens, true);
        let c = &look.kit.c;
        let base_bg = look.transparency.opaque(c.bg_base);
        let surface = card_surface(&look);
        let resolved_surface = composite_srgb_over(surface, base_bg);

        let rest_ink = readable_body_ink(&look, c.bg_base, surface, c.text_muted);
        let rest_ratio = linear_contrast_ratio(
            composite_srgb_over(rest_ink, resolved_surface),
            resolved_surface,
        );
        assert!(
            rest_ratio >= 4.5,
            "{}: copy icon rest contrast {rest_ratio:.2}:1 < 4.5:1",
            tokens.name
        );

        let copied_bg = composite_srgb_over(c.success.bg, resolved_surface);
        let copied_ink = readable_accent_ink(&look, surface, c.success.bg, c.success.fg);
        let copied_ratio =
            linear_contrast_ratio(composite_srgb_over(copied_ink, copied_bg), copied_bg);
        assert!(
            copied_ratio >= 3.0,
            "{}: copy icon copied contrast {copied_ratio:.2}:1 < 3.0:1",
            tokens.name
        );
    }
}
