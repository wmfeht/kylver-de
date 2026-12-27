// SPDX-License-Identifier: MIT

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use kylver_tokens::{Rgba, ThemeTone};
use rune::ElementInfo;

struct PopupSpec {
    profile: FixtureProfile,
    scale: f32,
    edge: BarEdge,
    viewport_size: (f32, f32),
    embedded_fonts: bool,
}

fn build_popup(spec: PopupSpec) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(spec.profile),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size: spec.viewport_size,
        scale: spec.scale,
        edge: Some(spec.edge),
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: spec.embedded_fonts,
        open_panel: Some("kylver.bluetooth".into()),
        ..HarnessConfig::default()
    })
    .expect("offline Bluetooth panel")
}

fn popup(profile: FixtureProfile, scale: f32, edge: BarEdge) -> HeadlessHarness {
    build_popup(PopupSpec {
        profile,
        scale,
        edge,
        viewport_size: (1280.0, 720.0),
        embedded_fonts: true,
    })
}

fn element<'a>(panel: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    let key = format!("luau:kylver.bluetooth:bt_{key}");
    panel
        .iter()
        .find(|el| el.key.as_deref() == Some(&key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn device<'a>(panel: &'a [ElementInfo], action: &str, suffix: &str) -> &'a ElementInfo {
    element(panel, &format!("{action}:AA:BB:CC:11:22:{suffix}"))
}

fn text<'a>(panel: &'a [ElementInfo], fragment: &str) -> &'a ElementInfo {
    panel
        .iter()
        .find(|el| el.text.as_deref().is_some_and(|s| s.contains(fragment)))
        .unwrap_or_else(|| panic!("missing {fragment}"))
}

fn assert_trailing_action(
    row: &ElementInfo,
    label: &ElementInfo,
    action: &ElementInfo,
    right_inset: f32,
) {
    let [x, y, w, h] = row.rect;
    let [ax, ay, aw, ah] = action.rect;
    assert!(aw > 0.0 && aw < w / 2.0, "action width {aw} vs row {w}");
    assert!(
        (x + w - ax - aw - right_inset).abs() <= 1.5,
        "trailing edge mismatch: row_end={} action_end={} inset={right_inset}",
        x + w,
        ax + aw
    );
    assert!((y + h / 2.0 - ay - ah / 2.0).abs() <= 1.5);
    assert!(label.rect[2] > 0.0 && !label.text_cut, "{:?}", label.text);
    assert!(label.rect[0] >= x && label.rect[0] + label.rect[2] < ax);
    assert!((y..y + h).contains(&label.rect[1]));
    assert_eq!(label.visible, label.rect);
    assert_eq!(action.visible, action.rect);
}

fn has_pua_glyph(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}')
    })
}

fn assert_available_device(panel: &[ElementInfo], suffix: &str, name: &str) {
    let row = device(panel, "dev_available", suffix);
    let pair = device(panel, "pair", suffix);
    let meta = text(panel, &format!("AA:BB:CC:11:22:{suffix}"));
    let rssi_icon = device(panel, "rssi_icon", suffix);
    let rssi = panel
        .iter()
        .find(|el| {
            el.text.as_deref().is_some_and(|s| s.contains("dBm"))
                && el.rect[1] >= row.rect[1]
                && el.rect[1] <= row.rect[1] + row.rect[3]
        })
        .unwrap_or_else(|| panic!("missing dBm text inside {name}"));
    let name_el = text(panel, name);
    assert_eq!(name_el.text.as_deref(), Some(name));
    assert!(!name_el.text_cut, "{name} truncated");
    let meta_text = meta.text.as_deref().expect("address");
    let rssi_text = rssi.text.as_deref().expect("signal");
    assert!(
        !has_pua_glyph(meta_text),
        "PUA glyph in meta: {meta_text:?}"
    );
    assert!(
        !has_pua_glyph(rssi_text),
        "PUA glyph in rssi: {rssi_text:?}"
    );
    assert!(rssi_icon.rect[2] > 0.0 && rssi_icon.rect[3] > 0.0);
    assert_eq!(rssi_icon.visible, rssi_icon.rect);
    assert!(name_el.rect[1] + name_el.rect[3] <= pair.rect[1] + 1.0);
    assert_eq!(meta.visible, meta.rect);
    assert_eq!(rssi.visible, rssi.rect);
    assert_eq!(pair.visible, pair.rect);
    assert!(
        meta.rect[0] + meta.rect[2] < rssi_icon.rect[0],
        "meta overlaps rssi icon for {name}"
    );
    assert!(
        rssi.rect[0] + rssi.rect[2] < pair.rect[0],
        "rssi overlaps Pair for {name}"
    );
    assert!(
        (row.rect[0] + row.rect[2] - pair.rect[0] - pair.rect[2] - 12.0).abs() <= 1.5,
        "Pair not aligned to row trailing edge"
    );
}

#[test]
fn discovery_and_pair_buttons_leave_status_names_and_signal_readable() {
    for scale in [1.0, 2.0] {
        let idle = popup(FixtureProfile::Rich, scale, BarEdge::Top).elements();
        let mut stress = popup(FixtureProfile::Stress, scale, BarEdge::Top);
        let collapsed = stress.elements();
        for (elements, button, status) in [
            (&idle, "Scan", "Discovery idle"),
            (&collapsed, "Stop", "Scanning nearby..."),
        ] {
            let scan = element(elements, "scan_btn");
            assert_eq!(scan.accessible_name.as_deref(), Some(button));
            assert_trailing_action(
                element(elements, "discovery_bar"),
                text(elements, status),
                scan,
                0.0,
            );
        }

        assert!(stress.click_key("luau:kylver.bluetooth:bt_available_disclosure"));
        let panel = stress.elements();
        for (suffix, name) in [("55", "JBL Flip 6"), ("66", "Xbox Wireless Controller")] {
            assert_available_device(&panel, suffix, name);
        }
    }
}

#[test]
fn pair_clicks_report_the_target_device_offline() {
    let mut harness = popup(FixtureProfile::Stress, 1.0, BarEdge::Top);
    assert!(harness.click_key("luau:kylver.bluetooth:bt_available_disclosure"));
    for (suffix, name) in [("55", "JBL Flip 6"), ("66", "Xbox Wireless Controller")] {
        assert!(harness.click_key(&format!(
            "luau:kylver.bluetooth:bt_pair:AA:BB:CC:11:22:{suffix}"
        )));
        let panel = harness.elements();
        let feedback = text(&panel, &format!("Failed to pair with {name}"));
        assert_eq!(feedback.visible, feedback.rect);
    }
}

fn scroll_and_click(harness: &mut HeadlessHarness, key: &str) {
    let elements = harness.elements();
    let el = elements
        .iter()
        .find(|el| el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing {key}"));
    if el.visible[3] < el.rect[3] * 0.5
        && let Some(scroll_rect) = harness.element_rect("luau:kylver.bluetooth:bt_device_scroll")
    {
        let dy = el.rect[1] + el.rect[3] - (scroll_rect[1] + scroll_rect[3]) + 16.0;
        harness.scroll_point(
            scroll_rect[0] + scroll_rect[2] * 0.5,
            scroll_rect[1] + scroll_rect[3] * 0.5,
            0.0,
            -dy.max(120.0),
        );
        harness.settle();
    }
    assert!(harness.click_key(key), "click {key}");
}

fn assert_collapsed_spoken_names(collapsed: &[ElementInfo]) {
    let bar = collapsed
        .iter()
        .find(|el| el.key.as_deref() == Some("luau-bar:kylver.bluetooth:bt_bar_btn"))
        .expect("Bluetooth button");
    assert!(
        bar.accessible_name
            .as_deref()
            .expect("bar label")
            .starts_with("Bluetooth")
    );
    let switch = element(collapsed, "power_toggle");
    assert_eq!(switch.role, "switch");
    assert_eq!(switch.accessible_name.as_deref(), Some("Bluetooth power"));
    for (key, expected) in [
        ("paired_disclosure", "Expand Paired, Keychron K3"),
        ("available_disclosure", "Expand Available, 2 nearby"),
        ("settings_btn", "Bluetooth settings"),
    ] {
        assert_eq!(
            element(collapsed, key).accessible_name.as_deref(),
            Some(expected)
        );
    }
}

fn assert_device_spoken_names(panel: &[ElementInfo], expected: &[(&str, &str, &str)]) {
    for &(action, suffix, name) in expected {
        assert_eq!(
            device(panel, action, suffix).accessible_name.as_deref(),
            Some(name)
        );
    }
}

#[test]
fn bluetooth_and_device_actions_have_spoken_names() {
    for edge in [BarEdge::Top, BarEdge::Left] {
        let mut harness = popup(FixtureProfile::Stress, 1.0, edge);
        assert_collapsed_spoken_names(&harness.elements());

        scroll_and_click(&mut harness, "luau:kylver.bluetooth:bt_paired_disclosure");
        harness.advance(std::time::Duration::from_millis(350));
        assert_device_spoken_names(
            &harness.elements(),
            &[
                ("primary", "34", "MX Master 3S, disconnect"),
                ("disconnect", "34", "Disconnect MX Master 3S"),
                ("primary", "44", "Keychron K3, connect"),
                ("connect", "44", "Connect to Keychron K3"),
                ("more", "44", "Show options for Keychron K3"),
            ],
        );

        scroll_and_click(&mut harness, "luau:kylver.bluetooth:bt_paired_disclosure");
        harness.advance(std::time::Duration::from_millis(350));
        scroll_and_click(
            &mut harness,
            "luau:kylver.bluetooth:bt_available_disclosure",
        );
        harness.advance(std::time::Duration::from_millis(350));
        assert_device_spoken_names(
            &harness.elements(),
            &[
                ("primary", "55", "JBL Flip 6, pair and connect"),
                ("pair", "55", "Pair and connect to JBL Flip 6"),
                ("pair", "66", "Pair and connect to Xbox Wireless Controller"),
            ],
        );
    }
}

fn assert_options_button_bounds(panel: &[ElementInfo], suffix: &str, expected_label: &str) {
    let button = device(panel, "more", suffix);
    assert_eq!(button.accessible_name.as_deref(), Some(expected_label));
    assert_eq!(button.visible, button.rect);
    let [x, y, w, h] = button.rect;
    assert!((w - 26.0).abs() <= 1.0 && (h - 26.0).abs() <= 1.0);
    assert!(x >= 0.0 && y >= 0.0);
}

#[test]
fn options_and_forget_confirmation_stay_in_the_device_card() {
    for scale in [1.0, 2.0] {
        let mut harness = popup(FixtureProfile::Rich, scale, BarEdge::Top);
        assert!(harness.click_key("luau:kylver.bluetooth:bt_paired_disclosure"));
        let panel = harness.elements();
        assert_options_button_bounds(&panel, "33", "Show options for Sony WH-1000XM5");
        assert_options_button_bounds(&panel, "44", "Show options for Keychron K3");
        assert!(harness.click_key("luau:kylver.bluetooth:bt_more:AA:BB:CC:11:22:33"));
        let panel = harness.elements();
        assert_options_button_bounds(&panel, "33", "Hide options for Sony WH-1000XM5");
        assert_actions(&panel, &[("trust", "Untrust"), ("forget", "Forget")]);
        assert!(harness.click_key("luau:kylver.bluetooth:bt_forget:AA:BB:CC:11:22:33"));
        assert_forget_confirmation_layout(&harness.elements(), "default");

        assert!(harness.click_key("luau:kylver.bluetooth:bt_forget_cancel:AA:BB:CC:11:22:33"));
        assert_actions(&harness.elements(), &[("forget", "Forget")]);
        assert!(harness.click_key("luau:kylver.bluetooth:bt_forget:AA:BB:CC:11:22:33"));
        assert!(harness.click_key("luau:kylver.bluetooth:bt_forget_confirm:AA:BB:CC:11:22:33"));
        let panel = harness.elements();
        let feedback = text(&panel, "Failed to forget Sony WH-1000XM5");
        assert_eq!(feedback.visible, feedback.rect);
    }
}

#[test]
fn forget_confirmation_and_footer_stay_unclipped_at_320_width() {
    let cases = [
        LayoutCase {
            viewport: (320.0, 540.0),
            square: false,
            base_size: 12.0,
        },
        LayoutCase {
            viewport: (320.0, 540.0),
            square: true,
            base_size: 12.0,
        },
        LayoutCase {
            viewport: (320.0, 540.0),
            square: false,
            base_size: 14.4,
        },
    ];
    for case in cases {
        let mut harness = build_popup(PopupSpec {
            profile: FixtureProfile::Stress,
            scale: 1.0,
            edge: BarEdge::Top,
            viewport_size: case.viewport,
            embedded_fonts: false,
        });
        apply_layout_theme(&mut harness, case);
        scroll_and_click(
            &mut harness,
            "luau:kylver.bluetooth:bt_more:AA:BB:CC:11:22:33",
        );
        scroll_and_click(
            &mut harness,
            "luau:kylver.bluetooth:bt_forget:AA:BB:CC:11:22:33",
        );
        let panel = harness.elements();
        let label = format!("{case:?}");
        assert_forget_confirmation_layout(&panel, &label);
        assert_unclipped(&panel, "bt_footer", &label);
        assert_unclipped(&panel, "bt_settings_btn", &label);
    }
}

fn assert_unclipped(panel: &[ElementInfo], key: &str, ctx: &str) {
    let el = element(panel, key.strip_prefix("bt_").unwrap_or(key));
    let max_delta = (0..4)
        .map(|i| (el.visible[i] - el.rect[i]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_delta <= 0.5,
        "{key} clipped in {ctx}: visible={:?} rect={:?}",
        el.visible,
        el.rect
    );
}

fn assert_forget_confirmation_layout(panel: &[ElementInfo], ctx: &str) {
    assert_actions(
        panel,
        &[
            ("trust", "Untrust"),
            ("forget_cancel", "Cancel"),
            ("forget_confirm", "Confirm"),
        ],
    );
    let confirm_text = text(panel, "Confirm Forget");
    assert!(!confirm_text.text_cut, "Confirm Forget cut in {ctx}");
    let cancel = device(panel, "forget_cancel", "33").rect;
    let confirm = device(panel, "forget_confirm", "33").rect;
    assert!(
        cancel[0] + cancel[2] <= confirm[0],
        "Cancel overlaps Confirm Forget in {ctx}: cancel={cancel:?} confirm={confirm:?}"
    );
    assert!(
        (cancel[1] - confirm[1]).abs() <= 2.0,
        "Cancel and Confirm Forget misaligned in {ctx}"
    );
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

fn assert_actions(panel: &[ElementInfo], actions: &[(&str, &str)]) {
    let container = device(panel, "dev_actions", "33").rect;
    let [x, y, w, h] = container;
    let [card_x, _, card_w, _] = device(panel, "dev_connected", "33").rect;
    assert!(x >= card_x && x + w <= card_x + card_w);
    let mut placed: Vec<[f32; 4]> = Vec::with_capacity(actions.len());
    for (action, verb) in actions {
        let button = device(panel, action, "33");
        let rect = button.rect;
        let [bx, by, bw, bh] = rect;
        assert!(
            bx >= x - 0.5 && bx + bw <= x + w + 0.5 && by >= y - 0.5 && by + bh <= y + h + 0.5,
            "{action} out of dev_actions bounds: {rect:?} vs {container:?}"
        );
        for prev in &placed {
            assert!(
                !rects_overlap(*prev, rect),
                "{action} overlaps sibling: {prev:?} vs {rect:?}"
            );
        }
        assert_eq!(button.visible, button.rect, "{action} clipped");
        let label = button.accessible_name.as_deref().expect("action name");
        assert!(
            label.starts_with(verb) && label.contains("Sony WH-1000XM5"),
            "{label}"
        );
        placed.push(rect);
    }
}

#[derive(Clone, Copy, Debug)]
struct LayoutCase {
    viewport: (f32, f32),
    square: bool,
    base_size: f32,
}

fn apply_layout_theme(harness: &mut HeadlessHarness, case: LayoutCase) {
    let theme = if case.square {
        format!(
            "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\nbase_size = {}\n",
            case.base_size
        )
    } else {
        format!(
            "roundness = 1.0\n[typography]\nsans = \"Inter\"\nbase_size = {}\n",
            case.base_size
        )
    };
    let applied = harness
        .hub()
        .apply_theme_toml(&theme)
        .expect("apply theme override");
    harness.set_font_families(
        &applied.tokens.typography.sans,
        &applied.tokens.typography.mono,
    );
}

fn assert_connected_layout(panel: &[ElementInfo], case: LayoutCase) {
    let mouse_name = text(panel, "MX Master 3S");
    let sony_name = text(panel, "Sony WH-1000XM5 Studio Edition");
    assert!(
        !mouse_name.text_cut && !sony_name.text_cut,
        "truncated in {case:?}"
    );
    if case.square && case.viewport.0 == 320.0 {
        assert!(
            sony_name.rect[3] > mouse_name.rect[3] + 6.0,
            "expected Sony name to wrap in FiraCode at 320 px: sony={} mouse={}",
            sony_name.rect[3],
            mouse_name.rect[3]
        );
    }

    let mouse_icon = device(panel, "icon", "34");
    let sony_icon = device(panel, "icon", "33");
    let mouse_batt = device(panel, "battery", "34");
    let sony_batt = device(panel, "battery", "33");
    assert!(
        (mouse_batt.rect[0] - mouse_icon.rect[0]).abs() <= 1.5,
        "mouse battery {} not aligned with icon {}",
        mouse_batt.rect[0],
        mouse_icon.rect[0]
    );
    assert!(
        (sony_batt.rect[0] - sony_icon.rect[0]).abs() <= 1.5,
        "sony battery {} not aligned with icon {}",
        sony_batt.rect[0],
        sony_icon.rect[0]
    );

    let mouse_disc = device(panel, "disconnect", "34");
    let sony_disc = device(panel, "disconnect", "33");
    let right_delta =
        (mouse_disc.rect[0] + mouse_disc.rect[2] - sony_disc.rect[0] - sony_disc.rect[2]).abs();
    assert!(
        right_delta <= 1.0,
        "Disconnect buttons misaligned: {right_delta}"
    );
    assert!(mouse_disc.rect[1] >= mouse_name.rect[1] + mouse_name.rect[3] - 1.0);
    assert!(sony_disc.rect[1] >= sony_name.rect[1] + sony_name.rect[3] - 1.0);
}

fn assert_disclosures_unclipped(panel: &[ElementInfo], case: LayoutCase) {
    for key in [
        "paired_disclosure",
        "available_disclosure",
        "settings_btn",
        "connected_header",
    ] {
        let el = element(panel, key);
        let max_delta = (0..4)
            .map(|i| (el.visible[i] - el.rect[i]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_delta <= 1.0,
            "{key} clipped in {case:?}: visible={:?} rect={:?}",
            el.visible,
            el.rect
        );
    }
}

#[test]
fn connected_device_names_wrap_and_disclosures_stay_visible_in_rounded_and_square_themes() {
    let cases = [
        LayoutCase {
            viewport: (320.0, 540.0),
            square: false,
            base_size: 12.0,
        },
        LayoutCase {
            viewport: (320.0, 540.0),
            square: true,
            base_size: 12.0,
        },
        LayoutCase {
            viewport: (320.0, 540.0),
            square: false,
            base_size: 14.4,
        },
        LayoutCase {
            viewport: (1280.0, 720.0),
            square: false,
            base_size: 12.0,
        },
        LayoutCase {
            viewport: (1280.0, 720.0),
            square: true,
            base_size: 12.0,
        },
    ];
    for case in cases {
        let mut harness = build_popup(PopupSpec {
            profile: FixtureProfile::Stress,
            scale: 1.0,
            edge: BarEdge::Top,
            viewport_size: case.viewport,
            embedded_fonts: false,
        });
        apply_layout_theme(&mut harness, case);
        let panel = harness.elements();
        assert_connected_layout(&panel, case);
        assert_disclosures_unclipped(&panel, case);
        if case.square && case.viewport.0 == 320.0 {
            assert!(harness.click_key("luau:kylver.bluetooth:bt_paired_disclosure"));
            harness.advance(std::time::Duration::from_millis(350));
            assert!(device(&harness.elements(), "connect", "44").visible[3] > 0.0);
        }
    }
}

#[test]
fn interactive_controls_are_focusable() {
    let harness = build_popup(PopupSpec {
        profile: FixtureProfile::Stress,
        scale: 1.0,
        edge: BarEdge::Top,
        viewport_size: (320.0, 540.0),
        embedded_fonts: true,
    });
    let panel = harness.elements();
    for key in [
        "scan_btn",
        "primary:AA:BB:CC:11:22:34",
        "disconnect:AA:BB:CC:11:22:34",
        "more:AA:BB:CC:11:22:34",
        "primary:AA:BB:CC:11:22:33",
        "disconnect:AA:BB:CC:11:22:33",
        "more:AA:BB:CC:11:22:33",
        "paired_disclosure",
        "available_disclosure",
        "settings_btn",
    ] {
        let el = element(&panel, key);
        assert!(el.focusable, "expected {key} to be focusable");
    }
}

#[test]
fn normal_and_low_battery_percentages_contrast_with_their_rows() {
    let harness = popup(FixtureProfile::Stress, 1.0, BarEdge::Top);
    assert_battery_contrast(&harness);
}

#[test]
fn battery_percentages_remain_legible_in_darker_kylver_light() {
    let mut harness = popup(FixtureProfile::Stress, 1.0, BarEdge::Top);
    let hub = harness.hub();
    let mut config = hub.snapshot().config;
    config
        .theme_variants
        .insert("kylver-light".into(), ThemeTone::Darker);
    hub.set_config(config);
    hub.preview_theme_preset(Some("kylver-light"))
        .expect("light preview");
    harness.settle();
    assert_battery_contrast(&harness);
}

fn max_region_contrast(
    pixel: impl Fn(u32, u32) -> Rgba,
    background: Rgba,
    cols: std::ops::Range<u32>,
    rows: std::ops::Range<u32>,
) -> f32 {
    let mut contrast = 0.0_f32;
    for row in rows {
        for col in cols.clone() {
            contrast = contrast.max(pixel(col, row).contrast_ratio(background));
        }
    }
    contrast
}

#[test]
fn scan_indicator_keeps_contrast_above_3_to_1_across_pulse() {
    let mut dark = popup(FixtureProfile::Stress, 1.0, BarEdge::Top);
    assert_scan_indicator_contrast(&mut dark, "dark");

    let mut light = popup(FixtureProfile::Stress, 1.0, BarEdge::Top);
    let hub = light.hub();
    let mut config = hub.snapshot().config;
    config
        .theme_variants
        .insert("kylver-light".into(), ThemeTone::Darker);
    hub.set_config(config);
    hub.preview_theme_preset(Some("kylver-light"))
        .expect("light preview");
    light.settle();
    assert_scan_indicator_contrast(&mut light, "kylver-light darker");
}

fn assert_scan_indicator_contrast(harness: &mut HeadlessHarness, label: &str) {
    for step in 0..=14 {
        if step > 0 {
            harness.advance(std::time::Duration::from_millis(100));
        }
        let panel = harness.elements();
        let [x, y, w, h] = element(&panel, "scan_indicator").rect;
        let png = harness.render_software_png().expect("render panel");
        let image = image::load_from_memory(&png)
            .expect("decode panel")
            .to_rgba8();
        let pixel = |px, py| {
            let [r, g, b, _] = image.get_pixel(px, py).0;
            Rgba::from_rgb8(r, g, b)
        };
        let background = pixel((x + w + 2.0) as u32, (y + h / 2.0) as u32);
        let contrast = max_region_contrast(
            pixel,
            background,
            x as u32..(x + w).ceil() as u32,
            y as u32..(y + h).ceil() as u32,
        );
        assert!(
            contrast >= 3.0,
            "scan indicator ({label}, step {step}): {contrast}:1"
        );
    }
}

fn assert_battery_contrast(harness: &HeadlessHarness) {
    let panel = harness.elements();
    let png = harness.render_software_png().expect("render panel");
    let image = image::load_from_memory(&png)
        .expect("decode panel")
        .to_rgba8();
    let pixel = |x, y| {
        let [r, g, b, _] = image.get_pixel(x, y).0;
        Rgba::from_rgb8(r, g, b)
    };
    for suffix in ["33", "34"] {
        let [x, y, w, h] = device(&panel, "battery", suffix).rect;
        let background = pixel((x - 4.0) as u32, (y + h / 2.0) as u32);
        let split = (x + w * 0.45) as u32;
        let rows = y as u32..(y + h) as u32;
        let icon_contrast = max_region_contrast(pixel, background, x as u32..split, rows.clone());
        assert!(
            icon_contrast >= 3.0,
            "battery icon {suffix}: {icon_contrast}:1"
        );
        let contrast = max_region_contrast(pixel, background, split..(x + w) as u32, rows);
        assert!(contrast >= 4.5, "battery {suffix}: {contrast}:1");
    }
}
