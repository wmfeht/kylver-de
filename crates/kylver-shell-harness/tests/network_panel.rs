// SPDX-License-Identifier: MIT

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::{Color, ElementInfo, Key};

fn popup(edge: BarEdge, viewport_size: (f32, f32), scale: f32) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Rich),
        edge: Some(edge),
        viewport_size,
        scale,
        bar_mode: BarMode::LuauStatusBar,
        open_panel: Some("kylver.network".into()),
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("offline network popup")
}

fn element<'a>(nodes: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    let key = format!("luau:kylver.network:{key}");
    nodes
        .iter()
        .find(|el| el.key.as_deref() == Some(&key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn visible<'a>(nodes: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    let el = element(nodes, key);
    assert!(el.rect[2] > 0.0 && el.rect[3] > 0.0);
    assert_eq!(el.visible, el.rect, "clipped {key}");
    el
}

fn click(h: &mut HeadlessHarness, key: &str) {
    let [x, y, w, height] = visible(&h.elements(), key).rect;
    h.click_point(x + w / 2.0, y + height / 2.0);
}

fn scroll_to_bottom(h: &mut HeadlessHarness) {
    let [x, y, w, card_h] = h
        .element_rect("luau-panel-card:kylver.network")
        .expect("network card");
    h.scroll_point(x + w / 2.0, y + card_h / 2.0, 0.0, -1500.0);
}

fn scroll_to_networks(h: &mut HeadlessHarness) {
    let [x, y, w, card_h] = h
        .element_rect("luau-panel-card:kylver.network")
        .expect("network card");
    let [_, bar_y, _, bar_h] = h.element_rect("harness-bar-layer").expect("bar");
    let gap = if bar_y < y {
        y - bar_y - bar_h
    } else {
        bar_y - y - card_h
    };
    assert_eq!(gap, 8.0);
    h.scroll_point(x + w / 2.0, y + card_h / 2.0, 0.0, -1500.0);
    let nodes = h.elements();
    for ssid in ["Studio-6E", "Lab-Guest", "NeighborMesh"] {
        let [_, top, _, row_h] = visible(&nodes, &format!("ap:{ssid}")).rect;
        assert!(top > y && top + row_h < y + card_h, "{ssid} outside card");
    }
}

#[test]
fn viewport_reaches_all_networks_even_with_credentials_open() {
    for (edge, height) in [
        (BarEdge::Bottom, 900.0),
        (BarEdge::Bottom, 480.0),
        (BarEdge::Top, 480.0),
    ] {
        let mut h = popup(edge, (1440.0, height), 1.0);
        scroll_to_networks(&mut h);
        click(&mut h, "ap:Studio-6E");
        scroll_to_bottom(&mut h);
        assert_prompt(&h.elements());
        scroll_to_networks(&mut h);
        click(&mut h, "ap:NeighborMesh");
        scroll_to_bottom(&mut h);
        assert_prompt(&h.elements());
        let [x, y, _, _] = element(&h.elements(), "wifi_passphrase").rect;
        h.scroll_point(x + 10.0, y + 10.0, 0.0, 80.0);
        click(&mut h, "prompt_eap_toggle");
        visible(&h.elements(), "wifi_eap_identity");
        scroll_to_bottom(&mut h);
        assert_prompt(&h.elements());
        scroll_to_networks(&mut h);
    }
}

#[test]
fn reselecting_the_same_network_reveals_and_focuses_the_fresh_prompt() {
    let mut h = popup(BarEdge::Bottom, (1440.0, 360.0), 1.0);
    scroll_to_networks(&mut h);
    click(&mut h, "ap:NeighborMesh");
    type_into(&mut h, "wifi_passphrase", "old", "•••");
    scroll_to_networks(&mut h);
    // Inline prompt stays visible beneath NeighborMesh; clicking the row again resets and refocuses it.
    click(&mut h, "ap:NeighborMesh");
    h.advance(std::time::Duration::from_millis(500));
    assert_prompt(&h.elements());
    type_into(&mut h, "wifi_passphrase", "new", "•••");
}

#[test]
fn narrow_scaled_prompt_keeps_both_actions_inside_the_viewport() {
    let mut h = popup(BarEdge::Top, (240.0, 900.0), 2.0);
    click(&mut h, "ap:Studio-6E");
    assert_prompt(&h.elements());
    click(&mut h, "prompt_eap_toggle");
    assert_prompt(&h.elements());
    visible(&h.elements(), "wifi_eap_identity");
    click(&mut h, "prompt_cancel");
    click(&mut h, "ap:Studio-6E");
    click(&mut h, "prompt_connect");
    assert!(
        h.element_rect("luau:kylver.network:wifi_passphrase")
            .is_none()
    );
}

fn label<'a>(nodes: &'a [ElementInfo], owner: &ElementInfo) -> &'a ElementInfo {
    nodes
        .iter()
        .find(|el| el.text.is_some() && el.path.starts_with(&owner.path))
        .expect("label")
}

fn assert_prompt(nodes: &[ElementInfo]) {
    let field = visible(nodes, "wifi_passphrase");
    assert!(field.focusable && field.focused, "passphrase needs focus");
    let cancel = visible(nodes, "prompt_cancel");
    let connect = visible(nodes, "prompt_connect");
    assert!(cancel.rect[0] + cancel.rect[2] < connect.rect[0]);
    for (button, name) in [(cancel, "Cancel"), (connect, "Connect")] {
        let [x, _, w, _] = button.rect;
        let label = label(nodes, button);
        assert_eq!(label.text.as_deref(), Some(name));
        assert!(!label.text_cut);
        assert!((label.rect[0] + label.rect[2] / 2.0 - x - w / 2.0).abs() <= 1.0);
    }
}

fn type_into(h: &mut HeadlessHarness, field: &str, input: &str, display: &str) {
    h.press_key(Key::Text(input.into()));
    let nodes = h.elements();
    let field = visible(&nodes, field);
    assert!(field.focused);
    assert_eq!(label(&nodes, field).text.as_deref(), Some(display));
}

#[test]
fn wpa_and_eap_allow_typing_cancel_and_connect() {
    for eap in [false, true] {
        let mut h = popup(BarEdge::Top, (1440.0, 900.0), 1.0);
        for action in ["prompt_cancel", "prompt_connect"] {
            click(&mut h, "ap:Studio-6E");
            if eap {
                click(&mut h, "prompt_eap_toggle");
            }
            assert_prompt(&h.elements());
            type_into(&mut h, "wifi_passphrase", "test", "••••");
            if eap {
                click(&mut h, "wifi_eap_identity");
                type_into(&mut h, "wifi_eap_identity", "user", "user");
            }
            click(&mut h, action);
            assert!(
                h.element_rect("luau:kylver.network:passphrase_prompt")
                    .is_none()
            );
            let nodes = h.elements();
            let status = label(&nodes, visible(&nodes, "network_hero_subtitle"));
            assert_eq!(
                status.text.as_deref() == Some("Failed to connect to Studio-6E"),
                action == "prompt_connect"
            );
        }
    }
}

#[test]
fn active_connection_keeps_speed_and_loss_visible_and_discloses_details() {
    let mut h = popup(BarEdge::Top, (320.0, 540.0), 1.0);
    let nodes = h.elements();
    assert_eq!(
        label(&nodes, visible(&nodes, "metric_value:wlan0:rx"))
            .text
            .as_deref(),
        Some("1.8 MB/s")
    );
    assert_eq!(
        label(&nodes, visible(&nodes, "metric_value:wlan0:tx"))
            .text
            .as_deref(),
        Some("410.2 KB/s")
    );
    assert_eq!(
        label(&nodes, visible(&nodes, "metric_value:wlan0:loss"))
            .text
            .as_deref(),
        Some("—")
    );
    assert!(
        h.element_rect("luau:kylver.network:conn_details:wlan0")
            .is_none()
    );
    click(&mut h, "conn_toggle:wlan0");
    let expanded = h.elements();
    visible(&expanded, "conn_details:wlan0");
    visible(&expanded, "copy_ip_btn:wlan0");
    visible(&expanded, "copy_gateway_btn:wlan0");
    visible(&expanded, "disconnect:wlan0");
    assert_eq!(
        element(&expanded, "disconnect:wlan0").label.as_deref(),
        Some("Disconnect Studio-5G")
    );
}

#[test]
fn connected_and_disconnected_protocols_have_readable_contrast() {
    let mut h = popup(BarEdge::Top, (1440.0, 900.0), 1.0);
    click(&mut h, "vpn_toggle");
    let nodes = h.elements();
    // Rune reports linear RGB, so these are already WCAG luminance components.
    let luminance = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    for id in ["wg-office", "ovpn-home"] {
        let badge = element(&nodes, &format!("vpn_proto:{id}"));
        let color = label(&nodes, badge).text_color.expect("protocol ink");
        assert_eq!((color.a, badge.fill.a), (1.0, 1.0));
        let ink = luminance(color);
        let bg = luminance(badge.fill);
        let ratio = (ink.max(bg) + 0.05) / (ink.min(bg) + 0.05);
        assert!(ratio >= 4.5, "{id} contrast {ratio}:1");
    }
}
