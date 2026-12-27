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
    let toggle_rect = find_el(&els, "bluetooth-discovery-toggle")
        .expect("missing bluetooth-discovery-toggle")
        .rect;
    assert!(
        (toggle_rect[1] - heading_y).abs() <= 40.0,
        "Start Scan must sit inside Nearby Devices heading (heading y={heading_y}, toggle={toggle_rect:?})"
    );
    assert!(
        toggle_rect[1] + toggle_rect[3] <= 520.5,
        "Start Scan must fit within 760x520 viewport when searching pair, got {toggle_rect:?}"
    );

    clear_all_devices(&mut rt, &host);
    step_expect_frame(&mut rt, "bt search pair empty lists");
    settle_frames(&mut rt);
    assert_no_directional_copy(&rt);
    assert!(has_key(&rt, "bluetooth-paired-empty-scan"));
    assert!(has_key(&rt, "bluetooth-nearby-empty-scan"));
    assert!(has_key(&rt, "bluetooth-discovery-toggle"));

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
fn bluetooth_nearby_empty_scan_transfers_focus_to_heading_toggle() {
    let (host, mut rt) = open_bt_page_at_size((760.0, 520.0));
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("pair");
        true
    });
    clear_all_devices(&mut rt, &host);
    step_expect_frame(&mut rt, "bt empty lists before inline scan");
    settle_frames(&mut rt);
    assert!(has_key(&rt, "bluetooth-nearby-empty-scan"));

    let _ = rt.update_state(|_state, tx| {
        tx.focus_when_shown("bluetooth-nearby-empty-scan", true);
        true
    });
    step_expect_frame(&mut rt, "bt inline scan focused");
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("bluetooth-nearby-empty-scan")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    let _ = rt.key_event(KeyEvent::from(Key::Enter), false, false);
    step_expect_frame(&mut rt, "bt scanning after keyboard inline scan");
    settle_frames(&mut rt);
    assert!(host.load_bluetooth().adapters[0].discovering);
    assert!(!has_key(&rt, "bluetooth-nearby-empty-scan"));
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("bluetooth-discovery-toggle")
    );
}
