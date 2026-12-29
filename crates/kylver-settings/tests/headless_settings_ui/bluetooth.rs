// SPDX-License-Identifier: MIT

use super::*;
use rune::ElementInfo;

const KEYCHRON_ADDR: &str = "11:22:33:44:55:03";
const KEYCHRON_SUFFIX: &str = "-org-bluez-hci0-dev-11-22-33-44-55-03";

fn find_el<'a>(elements: &'a [ElementInfo], key: &str) -> Option<&'a ElementInfo> {
    elements
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn has_key(rt: &Panel, key: &str) -> bool {
    find_el(&rt.runtime().elements(), key).is_some()
}

fn keys_with_label(rt: &Panel, label: &str) -> Vec<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting && el.label.as_deref() == Some(label))
        .filter_map(|el| el.key)
        .collect()
}

fn focused_key(rt: &Panel) -> Option<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.focused)
        .and_then(|el| el.key)
}

fn settle_frames(rt: &mut Panel) {
    let glass = rt.inspect_state(|s| s.glass_spec());
    for _ in 0..8 {
        if let Ok(Some(commit)) = rt.step_frame(0.05, glass) {
            rt.on_frame_done(commit.slot_idx, commit.frame_seq);
        }
    }
}

fn click_key(rt: &mut Panel, key: &str) {
    let (x, y) = rt
        .runtime()
        .find(key)
        .unwrap_or_else(|| panic!("missing clickable element `{key}`"));
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, PointerButton::Primary, true);
    rt.pointer_button(x, y, PointerButton::Primary, false);
}

fn assert_no_directional_copy(rt: &Panel) {
    for el in rt.runtime().elements() {
        if el.exiting {
            continue;
        }
        if let Some(t) = el.text.as_deref() {
            let lower = t.to_ascii_lowercase();
            assert!(
                !lower.contains(" above") && !lower.contains(" below"),
                "unexpected directional copy `{t}`"
            );
        }
    }
}

fn assert_no_bare_device_action_labels(rt: &Panel, label: &str) {
    for el in rt.runtime().elements() {
        if el.exiting {
            continue;
        }
        if let Some(a11y) = el.label.as_deref() {
            assert!(
                !matches!(a11y, "Connect" | "Disconnect" | "Pair"),
                "{label}: bare ambiguous accessible label `{a11y}` on {:?}",
                el.key
            );
        }
    }
}

fn assert_heading_controls_fit(rt: &Panel) {
    let els = rt.runtime().elements();
    let heading = find_el(&els, "bt-heading-nearby").expect("missing bt-heading-nearby");
    let controls =
        find_el(&els, "bt-nearby-heading-controls").expect("missing bt-nearby-heading-controls");
    let eps = 1.5;
    assert!(
        controls.rect[0] >= heading.rect[0] - eps
            && controls.rect[0] + controls.rect[2] <= heading.rect[0] + heading.rect[2] + eps,
        "heading controls {:?} overflow heading {:?}",
        controls.rect,
        heading.rect
    );
}

fn clear_all_devices(rt: &mut Panel, host: &InMemorySettingsHost) {
    let addrs: Vec<String> = host
        .load_bluetooth()
        .devices
        .into_iter()
        .map(|d| d.address)
        .collect();
    let _ = rt.update_state(|state, _| {
        for addr in &addrs {
            state.bluetooth_remove(addr);
        }
        true
    });
}

fn bt_page_view(state: &SettingsState, _cx: &mut rune::Cx<SettingsState>) -> rune::El {
    let mut menu_layer = Vec::new();
    let content = pages::bluetooth::build(state, &mut menu_layer);
    rune::col()
        .w_full()
        .h_full()
        .children(content)
        .children(menu_layer)
}

fn open_bt_page_at_size(size: (f32, f32)) -> (Arc<InMemorySettingsHost>, Panel) {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let state = SettingsState::new(trait_host, SettingsPage::Bluetooth);
    let rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, bt_page_view, size, 1.0)
        .expect("create bluetooth page runtime");
    (host, rt)
}

#[test]
fn bluetooth_search_pair_keeps_scan_and_retry_controls_at_compact_size() {
    let (host, mut rt) = open_bt_page_at_size((760.0, 520.0));
    step_expect_frame(&mut rt, "bt initial 760x520");

    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("pair");
        true
    });
    step_expect_frame(&mut rt, "bt search pair with two paired devices");
    settle_frames(&mut rt);
    assert_no_directional_copy(&rt);
    assert_heading_controls_fit(&rt);
    assert!(has_key(&rt, "bt-heading-nearby"));
    assert!(has_key(&rt, "bluetooth-discovery-toggle"));
    assert!(!has_key(&rt, "bt-heading-adapter"));

    let els = rt.runtime().elements();
    let heading_y = find_el(&els, "bt-heading-nearby")
        .expect("missing bt-heading-nearby")
        .rect[1];
    let toggle =
        find_el(&els, "bluetooth-discovery-toggle").expect("missing bluetooth-discovery-toggle");
    assert_eq!(toggle.label.as_deref(), Some("Start scan"));
    let toggle_rect = toggle.rect;
    assert!(
        (toggle_rect[1] - heading_y).abs() <= 40.0,
        "Start scan must sit inside Nearby Devices heading (heading y={heading_y}, toggle={toggle_rect:?})"
    );
    assert!(
        toggle_rect[1] + toggle_rect[3] <= 520.5,
        "Start scan must fit within 760x520 viewport when searching pair, got {toggle_rect:?}"
    );

    clear_all_devices(&mut rt, &host);
    step_expect_frame(&mut rt, "bt search pair empty lists");
    settle_frames(&mut rt);
    assert_no_directional_copy(&rt);
    assert!(has_key(&rt, "bluetooth-paired-empty-scan"));
    assert!(has_key(&rt, "bluetooth-nearby-empty"));
    assert!(!has_key(&rt, "bluetooth-nearby-empty-scan"));
    assert!(has_key(&rt, "bluetooth-discovery-toggle"));
    let nearby_scan_keys: Vec<String> = keys_with_label(&rt, "Start scan")
        .into_iter()
        .filter(|k| k != "bluetooth-paired-empty-scan")
        .collect();
    assert_eq!(nearby_scan_keys, vec!["bluetooth-discovery-toggle"]);

    click_key(&mut rt, "bluetooth-discovery-toggle");
    step_expect_frame(&mut rt, "bt scanning empty lists");
    assert!(host.load_bluetooth().adapters[0].discovering);
    assert!(has_key(&rt, "bt-nearby-discovery-progress"));
    assert_heading_controls_fit(&rt);

    click_key(&mut rt, "bluetooth-discovery-toggle");
    step_expect_frame(&mut rt, "bt stopped scanning");
    assert!(!host.load_bluetooth().adapters[0].discovering);

    host.set_bluetooth_discovery_error(Some("org.bluez.Error.Failed".to_owned()));
    click_key(&mut rt, "bluetooth-discovery-toggle");
    step_expect_frame(&mut rt, "bt scan error");
    assert!(has_key(&rt, "bluetooth-discovery-retry"));
    assert_heading_controls_fit(&rt);

    host.set_bluetooth_discovery_error(None);
    click_key(&mut rt, "bluetooth-discovery-retry");
    step_expect_frame(&mut rt, "bt scan retry ok");
    assert!(host.load_bluetooth().adapters[0].discovering);
    assert!(!has_key(&rt, "bluetooth-discovery-retry"));
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("bluetooth-discovery-toggle")
    );
}

#[test]
fn bluetooth_search_pair_preserves_focus_when_device_moves_to_paired() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Bluetooth, (760.0, 520.0));
    step_expect_frame(&mut rt, "bt before pairing");
    settle_frames(&mut rt);

    let pair_key = format!("bt-pair-{KEYCHRON_SUFFIX}");
    let connect_key = format!("bt-connect-{KEYCHRON_SUFFIX}");
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", pair_key.clone());
        true
    });
    step_expect_frame(&mut rt, "bt scroll pair into view");
    settle_frames(&mut rt);
    assert!(has_key(&rt, &pair_key));
    assert_no_bare_device_action_labels(&rt, "bt before pairing");
    let els_before = rt.runtime().elements();
    assert_eq!(
        find_el(&els_before, &pair_key).and_then(|e| e.label.as_deref()),
        Some(format!("Pair Keychron Q1 Pro ({KEYCHRON_ADDR})").as_str())
    );

    click_key(&mut rt, &pair_key);
    step_expect_frame(&mut rt, "bt after pair move");
    settle_frames(&mut rt);
    assert!(
        host.load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == KEYCHRON_ADDR && d.paired)
    );
    assert!(!has_key(&rt, &pair_key));
    assert!(has_key(&rt, &connect_key));
    assert_no_bare_device_action_labels(&rt, "bt after pairing");
    let els_after = rt.runtime().elements();
    assert_eq!(
        find_el(&els_after, &connect_key).and_then(|e| e.label.as_deref()),
        Some(format!("Connect Keychron Q1 Pro ({KEYCHRON_ADDR})").as_str())
    );
    assert_eq!(focused_key(&rt).as_deref(), Some(connect_key.as_str()));
}

#[test]
fn bluetooth_search_pair_powered_off_keeps_radio_switch_and_inline_enable() {
    let (host, mut rt) = open_bt_page_at_size((760.0, 520.0));
    let _ = rt.update_state(|state, _| {
        state.bluetooth_set_powered(false);
        state.search_query.replace_text("pair");
        true
    });
    step_expect_frame(&mut rt, "bt powered off search pair");
    assert_no_directional_copy(&rt);
    assert!(has_key(&rt, "settings-switch-bluetooth-adapter-powered"));
    assert!(has_key(&rt, "bluetooth-powered-off-enable"));

    click_key(&mut rt, "bluetooth-powered-off-enable");
    step_expect_frame(&mut rt, "bt enabled from powered off card");
    assert!(host.load_bluetooth().adapters[0].powered);
    assert!(has_key(&rt, "bt-heading-nearby"));
    assert!(has_key(&rt, "bluetooth-discovery-toggle"));
}

#[test]
fn bluetooth_search_for_nearby_device_shows_heading_discovery_controls_and_error() {
    let (host, mut rt) = open_bt_page_at_size((760.0, 520.0));
    host.set_bluetooth_discovery_error(Some("controller busy".to_owned()));
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("keychron");
        state.bluetooth_set_discovery(true);
        true
    });
    step_expect_frame(&mut rt, "bt search keychron with discovery error");
    assert!(has_key(&rt, "bt-heading-nearby"));
    assert!(has_key(&rt, "bluetooth-discovery-toggle"));
    assert!(has_key(&rt, "bluetooth-discovery-retry"));
    assert!(has_key(&rt, "bt-nearby-discovery-error"));
    assert!(!has_key(&rt, "bt-heading-paired"));
}

#[test]
fn bluetooth_discovery_search_hit_targets_nearby_heading() {
    let (_host, state) = page_state(SettingsPage::Bluetooth);
    let query = kylver_settings::search::SearchQuery::parse("scan");
    let hits = pages::bluetooth::search_hits(&state, &query);
    let discovery = hits
        .iter()
        .find(|hit| hit.id == "bluetooth-adapter-discovery")
        .expect("discovery search hit");
    assert_eq!(discovery.scroll_key, "bt-heading-nearby");
    assert_eq!(discovery.focus_key, "bluetooth-discovery-toggle");
}

#[test]
fn bluetooth_nearby_empty_shows_only_header_scan_button() {
    let (host, mut rt) = open_bt_page_at_size((760.0, 520.0));
    let nearby_addrs: Vec<String> = host
        .load_bluetooth()
        .devices
        .into_iter()
        .filter(|d| !d.paired)
        .map(|d| d.address)
        .collect();
    assert!(
        !nearby_addrs.is_empty(),
        "fixture must start with nearby devices"
    );
    let _ = rt.update_state(|state, _| {
        for addr in &nearby_addrs {
            state.bluetooth_remove(addr);
        }
        true
    });
    step_expect_frame(&mut rt, "bt nearby empty with paired devices");
    settle_frames(&mut rt);

    assert!(has_key(&rt, "bluetooth-nearby-empty"));
    assert!(!has_key(&rt, "bluetooth-nearby-empty-scan"));
    assert_eq!(
        keys_with_label(&rt, "Start scan"),
        vec!["bluetooth-discovery-toggle"]
    );

    click_key(&mut rt, "bluetooth-discovery-toggle");
    step_expect_frame(&mut rt, "bt nearby empty scanning");
    settle_frames(&mut rt);
    assert!(host.load_bluetooth().adapters[0].discovering);
    assert_eq!(
        keys_with_label(&rt, "Stop Scan"),
        vec!["bluetooth-discovery-toggle"]
    );
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    let eps = 0.5;
    a[0] < b[0] + b[2] - eps
        && a[0] + a[2] > b[0] + eps
        && a[1] < b[1] + b[3] - eps
        && a[1] + a[3] > b[1] + eps
}

fn assert_rect_inside(inner: [f32; 4], outer: [f32; 4], label: &str) {
    let eps = 1.5;
    assert!(
        inner[0] >= outer[0] - eps
            && inner[1] >= outer[1] - eps
            && inner[0] + inner[2] <= outer[0] + outer[2] + eps
            && inner[1] + inner[3] <= outer[1] + outer[3] + eps,
        "{label}: {inner:?} overflows {outer:?}"
    );
}

fn assert_no_overlap(a: [f32; 4], b: [f32; 4], message: &str) {
    assert!(!rects_overlap(a, b), "{message}: {a:?} vs {b:?}");
}

fn assert_confirm_layout_clean(rt: &Panel, suffix: &str, viewport_label: &str) {
    let els = rt.runtime().elements();
    let row = find_el(&els, &format!("bt-paired-row-{suffix}"))
        .unwrap_or_else(|| panic!("{viewport_label}: missing confirm row"));
    let title = find_el(&els, &format!("bt-remove-confirm-title-{suffix}"))
        .unwrap_or_else(|| panic!("{viewport_label}: missing confirm title"));
    let mac = find_el(&els, &format!("bt-paired-mac-{suffix}"))
        .unwrap_or_else(|| panic!("{viewport_label}: missing confirm mac"));
    let desc = find_el(&els, &format!("bt-remove-confirm-desc-{suffix}"))
        .unwrap_or_else(|| panic!("{viewport_label}: missing confirm desc"));
    let cancel = find_el(&els, &format!("bt-remove-cancel-{suffix}"))
        .unwrap_or_else(|| panic!("{viewport_label}: missing cancel button"));
    let remove = find_el(&els, &format!("bt-remove-confirm-{suffix}"))
        .unwrap_or_else(|| panic!("{viewport_label}: missing remove button"));

    for (name, el) in [
        ("title", title),
        ("mac", mac),
        ("desc", desc),
        ("cancel", cancel),
        ("remove", remove),
    ] {
        assert_rect_inside(el.rect, row.rect, &format!("{viewport_label} {name}"));
    }
    let pairs = [
        ("cancel/remove", cancel.rect, remove.rect),
        ("title/cancel", title.rect, cancel.rect),
        ("mac/cancel", mac.rect, cancel.rect),
        ("title/remove", title.rect, remove.rect),
        ("desc/remove", desc.rect, remove.rect),
    ];
    for (pair, a, b) in pairs {
        assert_no_overlap(a, b, &format!("{viewport_label}: {pair} overlap"));
    }
    assert!(
        (cancel.rect[3] - remove.rect[3]).abs() <= 1.0,
        "{viewport_label}: cancel and remove button heights must match ({:?} vs {:?})",
        cancel.rect,
        remove.rect
    );
}

fn assert_icon_column_aligned(els: &[ElementInfo], label: &str, keys: &[(&str, String)]) {
    let x_center = |r: [f32; 4]| r[0] + r[2] * 0.5;
    let ref_x = x_center(
        find_el(els, "bluetooth-adapter-icon")
            .expect("adapter icon")
            .rect,
    );
    for (name, key) in keys {
        let icon = find_el(els, key).unwrap_or_else(|| panic!("{label}: missing {key}"));
        assert!(
            (x_center(icon.rect) - ref_x).abs() <= 1.5,
            "{label}: {name} icon center {} drifted from adapter icon center {ref_x}",
            x_center(icon.rect)
        );
    }
}

fn assert_mouse_confirm_content(els: &[ElementInfo], suffix: &str, addr: &str, label: &str) {
    let title =
        find_el(els, &format!("bt-remove-confirm-title-{suffix}")).and_then(|e| e.text.as_deref());
    let mac = find_el(els, &format!("bt-paired-mac-{suffix}")).and_then(|e| e.text.as_deref());
    let desc =
        find_el(els, &format!("bt-remove-confirm-desc-{suffix}")).and_then(|e| e.text.as_deref());
    assert_eq!(title, Some("Remove MX Master 3S?"), "{label}: title");
    assert_eq!(mac, Some(addr), "{label}: mac");
    assert!(
        desc.is_some_and(|t| t.contains("pair this mouse again")),
        "{label}: re-pair copy missing"
    );
}

fn insert_headset_above_mouse(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        let inserted = kylver_services::BluetoothDevice {
            path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_10".to_owned(),
            address: "AA:BB:CC:DD:EE:10".to_owned(),
            name: "AAA Studio Headset".to_owned(),
            alias: "AAA Studio Headset".to_owned(),
            icon: Some("audio-headphones".to_owned()),
            paired: true,
            trusted: true,
            connected: true,
            blocked: false,
            rssi: Some(-42),
            battery_pct: Some(95),
        };
        state.bluetooth.devices.insert(0, inserted);
        true
    });
}

fn assert_wide_confirm_alignment(els: &[ElementInfo], suffix: &str, label: &str) {
    let icon = find_el(els, &format!("bt-paired-icon-{suffix}")).expect("confirm icon");
    let title = find_el(els, &format!("bt-remove-confirm-title-{suffix}")).expect("confirm title");
    let mac = find_el(els, &format!("bt-paired-mac-{suffix}")).expect("confirm mac");
    let desc = find_el(els, &format!("bt-remove-confirm-desc-{suffix}")).expect("confirm desc");
    let icon_cy = icon.rect[1] + icon.rect[3] * 0.5;
    let title_cy = title.rect[1] + title.rect[3] * 0.5;
    assert!(
        (icon_cy - title_cy).abs() <= 6.0,
        "{label}: confirm icon center {icon_cy} should align with heading line center {title_cy}"
    );
    let repair_gap = desc.rect[1] - (mac.rect[1] + mac.rect[3]);
    assert!(
        repair_gap >= 8.0,
        "{label}: expected re-pair explanation gap >= 8px, got {repair_gap:.1}px"
    );
    assert_icon_column_aligned(
        els,
        label,
        &[
            (
                "sony",
                "bt-paired-icon--org-bluez-hci0-dev-11-22-33-44-55-01".to_owned(),
            ),
            ("mouse confirm", format!("bt-paired-icon-{suffix}")),
            ("keychron", format!("bt-nearby-icon-{KEYCHRON_SUFFIX}")),
        ],
    );
}

fn paired_headset_fixture(
    address: &str,
    name: &str,
    trusted_connected: bool,
    (rssi, battery_pct): (i16, u8),
) -> kylver_services::BluetoothDevice {
    kylver_services::BluetoothDevice {
        path: format!("/org/bluez/hci0/dev_{}", address.replace(':', "_")),
        address: address.to_owned(),
        name: name.to_owned(),
        alias: name.to_owned(),
        icon: Some("audio-headphones".to_owned()),
        paired: true,
        trusted: trusted_connected,
        connected: trusted_connected,
        blocked: false,
        rssi: Some(rssi),
        battery_pct: Some(battery_pct),
    }
}

fn verify_confirm_cycle_at_viewport(label: &str, size: (f32, f32)) {
    let mouse_addr = "11:22:33:44:55:02";
    let mouse_suffix = "-org-bluez-hci0-dev-11-22-33-44-55-02";
    let arm_key = format!("bt-remove-arm-{mouse_suffix}");
    let cancel_key = format!("bt-remove-cancel-{mouse_suffix}");

    let (host, mut rt) = open_page_at_size(SettingsPage::Bluetooth, size);
    step_expect_frame(&mut rt, label);
    settle_frames(&mut rt);

    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", arm_key.clone());
        true
    });
    step_expect_frame(&mut rt, &format!("{label} scrolled"));
    settle_frames(&mut rt);

    click_key(&mut rt, &arm_key);
    step_expect_frame(&mut rt, &format!("{label} armed"));
    settle_frames(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some(cancel_key.as_str()));

    assert_no_bare_device_action_labels(&rt, label);
    let els = rt.runtime().elements();
    assert_mouse_confirm_content(&els, mouse_suffix, mouse_addr, label);
    assert!(!has_key(&rt, &format!("bt-paired-actions-{mouse_suffix}")));
    assert_confirm_layout_clean(&rt, mouse_suffix, label);
    if size.0 >= 880.0 {
        assert_wide_confirm_alignment(&els, mouse_suffix, label);
    }

    insert_headset_above_mouse(&mut rt);
    step_expect_frame(&mut rt, &format!("{label} reordered"));
    settle_frames(&mut rt);
    assert!(has_key(&rt, &cancel_key));
    assert!(!has_key(
        &rt,
        "bt-remove-cancel--org-bluez-hci0-dev-aa-bb-cc-dd-ee-10"
    ));
    assert_confirm_layout_clean(&rt, mouse_suffix, &format!("{label} reordered"));

    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", cancel_key.clone());
        true
    });
    step_expect_frame(&mut rt, &format!("{label} cancel scrolled"));
    settle_frames(&mut rt);
    click_key(&mut rt, &cancel_key);
    step_expect_frame(&mut rt, &format!("{label} cancelled"));
    settle_frames(&mut rt);
    assert!(
        host.load_bluetooth()
            .devices
            .iter()
            .any(|d| d.address == mouse_addr)
    );
    assert_eq!(focused_key(&rt).as_deref(), Some(arm_key.as_str()));
}

#[test]
fn bluetooth_inline_remove_confirm_focus_identity_and_compact_layout() {
    for (label, size) in [
        ("wide 1440x900", (1440.0, 900.0)),
        ("compact 760x640", (760.0, 640.0)),
        ("narrow 620x560", (620.0, 560.0)),
    ] {
        verify_confirm_cycle_at_viewport(label, size);
    }
}

#[test]
fn bluetooth_long_similar_names_stay_unambiguous_in_confirm_prompt() {
    let (host, mut rt) = open_bt_page_at_size((760.0, 640.0));
    let long_a = "Studio Reference Noise-Canceling Headphones Pro (Office Desk Edition)";
    let long_b = "Studio Reference Noise-Canceling Headphones Pro (Travel Bag Edition)";
    let addr_a = "AA:BB:CC:DD:EE:01";
    let addr_b = "AA:BB:CC:DD:EE:02";
    let suffix_b = "-org-bluez-hci0-dev-aa-bb-cc-dd-ee-02";

    host.set_bluetooth_devices(vec![
        paired_headset_fixture(addr_a, long_a, true, (-44, 88)),
        paired_headset_fixture(addr_b, long_b, false, (-56, 64)),
    ]);
    let _ = rt.update_state(|state, _| {
        state.refresh_bluetooth();
        state.arm_bluetooth_remove(addr_b);
        true
    });
    step_expect_frame(&mut rt, "long similar device names confirming");
    settle_frames(&mut rt);

    assert_no_bare_device_action_labels(&rt, "long similar names 760x640");
    let els = rt.runtime().elements();
    let disconnect_a = find_el(&els, "bt-disconnect--org-bluez-hci0-dev-aa-bb-cc-dd-ee-01")
        .and_then(|e| e.label.as_deref());
    assert_eq!(
        disconnect_a,
        Some(format!("Disconnect {long_a} ({addr_a})").as_str())
    );
    assert_eq!(
        find_el(&els, &format!("bt-remove-confirm-title-{suffix_b}"))
            .and_then(|e| e.text.as_deref()),
        Some(format!("Remove {long_b}?").as_str())
    );
    assert_eq!(
        find_el(&els, &format!("bt-paired-mac-{suffix_b}")).and_then(|e| e.text.as_deref()),
        Some(addr_b)
    );
    assert!(
        find_el(&els, &format!("bt-remove-confirm-desc-{suffix_b}"))
            .and_then(|e| e.text.as_deref())
            .is_some_and(|t| t.contains("pair these headphones again"))
    );
    assert_confirm_layout_clean(&rt, suffix_b, "long similar names 760x640");

    host.bluetooth_remove(addr_b)
        .expect("remove addr_b from host");
    let _ = rt.update_state(|state, _| {
        state.refresh_bluetooth();
        true
    });
    step_expect_frame(&mut rt, "after external disappearance");
    settle_frames(&mut rt);
    assert!(!has_key(&rt, &format!("bt-remove-confirm-bar-{suffix_b}")));
}

#[test]
fn bluetooth_remove_confirm_respects_rounded_and_square_look_radii() {
    let mouse_addr = "11:22:33:44:55:02";
    let mouse_suffix = "-org-bluez-hci0-dev-11-22-33-44-55-02";

    for (label, roundness, expect_zero) in [("rounded", 1.0, false), ("square", 0.0, true)] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::Bluetooth, (1440.0, 900.0));
        let _ = rt.update_state(|state, _| {
            state.look.roundness = roundness;
            state.arm_bluetooth_remove(mouse_addr);
            true
        });
        step_expect_frame(&mut rt, label);
        settle_frames(&mut rt);

        let expected = rt.inspect_state(|s| s.look.round(6.0));
        if expect_zero {
            assert_eq!(expected, 0.0, "{label}: round(6.0) must be 0.0");
        } else {
            assert!(expected > 0.0, "{label}: round(6.0) must be > 0.0");
        }
        assert_confirm_layout_clean(&rt, mouse_suffix, label);
    }
}
