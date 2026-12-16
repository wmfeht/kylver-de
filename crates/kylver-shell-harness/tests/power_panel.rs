//! Offline layout and accessibility regressions for the bundled power popup.

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};

fn popup(profile: FixtureProfile, edge: BarEdge, height: f32) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(profile),
        edge: Some(edge),
        viewport_size: (1280.0, height),
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
        ),
        embedded_fonts: true,
        open_panel: Some("kylver.power".into()),
        ..HarnessConfig::default()
    })
    .expect("open power panel")
}

fn card(harness: &HeadlessHarness) -> [f32; 4] {
    harness
        .element_rect("luau-panel-card:kylver.power")
        .expect("power card")
}

fn assert_session_visible(harness: &HeadlessHarness) {
    let [x, y, w, h] = card(harness);
    let elements = harness.elements();
    for name in ["Lock", "Suspend", "Log Out", "Reboot", "Shut Down"] {
        let button = elements
            .iter()
            .find(|el| el.role == "button" && el.accessible_name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("missing {name} button"));
        let [bx, by, bw, bh] = button.rect;
        assert!(
            bx > x && by > y && bx + bw < x + w && by + bh < y + h,
            "{name}"
        );
        assert_eq!(button.visible, button.rect, "{name} clipped");
    }
}

#[test]
fn bottom_popup_fits_the_same_content_as_top_and_keeps_the_gap() {
    let top = popup(FixtureProfile::Rich, BarEdge::Top, 900.0);
    let bottom = popup(FixtureProfile::Rich, BarEdge::Bottom, 900.0);
    let [x, y, w, h] = card(&bottom);
    assert_eq!(h, card(&top)[3]);
    assert_eq!(y + h, 900.0 - 30.0 - 8.0);
    let [px, py, pw, ph] = bottom
        .element_rect("luau:kylver.power:power_panel_root")
        .expect("power panel body");
    assert_eq!(px - x, x + w - px - pw);
    assert_eq!(py - y, y + h - py - ph);
    let bar = bottom
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("luau-bar:kylver.power:power_bar_btn"))
        .expect("power bar button");
    assert!(
        bar.accessible_name
            .as_deref()
            .is_some_and(|name| name.starts_with("Power & Session"))
    );
    assert_session_visible(&bottom);
}

#[test]
fn short_popup_scrolls_to_session_without_crossing_the_bar() {
    let mut harness = popup(FixtureProfile::Rich, BarEdge::Bottom, 480.0);
    let [x, y, w, h] = card(&harness);
    let before = harness
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("luau:kylver.power:power_session_strip"))
        .expect("session strip");
    assert!(before.rect[1] > y + h);
    assert_eq!(before.visible[3], 0.0);
    harness.scroll_point(x + w * 0.5, y + h * 0.5, 0.0, -1000.0);
    assert_eq!(card(&harness), [x, y, w, h]);
    assert_session_visible(&harness);
}

#[test]
fn read_only_charge_controls_share_one_wrapped_hint() {
    let harness = popup(FixtureProfile::Stress, BarEdge::Top, 720.0);
    let [x, _, w, _] = card(&harness);
    let elements = harness.elements();
    let mut hints = elements
        .iter()
        .filter(|el| el.text.as_deref().is_some_and(|s| s.contains("udev")));
    let hint = hints.next().expect("permissions guidance");
    assert!(hints.next().is_none());
    assert!(hint.wrap && !hint.text_cut);
    assert!(hint.rect[0] > x && hint.rect[0] + hint.rect[2] < x + w);
    for name in [
        "Battery Saver (80% limit)",
        "Top up to 100% once",
        "60%",
        "80%",
        "90%",
    ] {
        let control = elements
            .iter()
            .find(|el| el.accessible_name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("missing {name}"));
        assert!(control.disabled, "{name} should be disabled");
    }
}
