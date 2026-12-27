// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{HarnessConfig, HarnessMode, HeadlessHarness};
use rune::Key;

fn launcher_harness(size: (f32, f32)) -> HeadlessHarness {
    let extensions_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let config = HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Rich),
        extensions_dir: Some(extensions_dir),
        viewport_size: size,
        show_launcher: true,
        ..HarnessConfig::default()
    };
    let mut harness = HeadlessHarness::new(config).expect("launcher harness");
    harness.settle();
    harness
}

fn type_ascii(harness: &mut HeadlessHarness, s: &str) {
    for ch in s.chars() {
        harness.press_key(Key::Text(ch.to_string()));
    }
    harness.settle();
}

fn element_text(harness: &HeadlessHarness, key: &str) -> Option<String> {
    harness
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(key))
        .and_then(|el| el.text.or(el.label))
}

fn assert_row_in_viewport(harness: &HeadlessHarness, row_key: &str, context: &str) {
    let footer = harness
        .element_rect("startmenu-footer")
        .expect("footer rect");
    let viewport = harness
        .element_rect("startmenu-list")
        .expect("list viewport rect");
    let row = harness.element_rect(row_key).expect("row rect");
    let visible_bottom = (viewport[1] + viewport[3]).min(footer[1]);
    assert!(
        row[1] >= viewport[1] - 0.5 && row[1] + row[3] <= visible_bottom + 0.5,
        "{context}: {row_key}={row:?} clipped outside viewport={viewport:?} / footer={footer:?}"
    );
}

fn assert_all_apps_sync(size: (f32, f32)) {
    let mut harness = launcher_harness(size);
    type_ascii(&mut harness, "apps");
    harness.press_key(Key::Enter);
    harness.settle();

    harness.press_key(Key::End);
    harness.settle();
    assert_eq!(
        element_text(&harness, "startmenu-footer-title").as_deref(),
        Some("Spotify")
    );
    assert_eq!(
        element_text(&harness, "startmenu-footer-hint").as_deref(),
        Some("↵ Open · Backspace Back")
    );
    assert_row_in_viewport(&harness, "startmenu-row-7", "after End");

    harness.press_key(Key::Home);
    harness.settle();
    assert_eq!(
        element_text(&harness, "startmenu-footer-title").as_deref(),
        Some("Btop Monitor")
    );
    assert_row_in_viewport(&harness, "startmenu-row-0", "after Home");

    for _ in 0..7 {
        harness.press_key(Key::Down);
    }
    harness.settle();
    assert_eq!(
        element_text(&harness, "startmenu-footer-title").as_deref(),
        Some("Spotify")
    );
    assert_row_in_viewport(&harness, "startmenu-row-7", "after repeated Down");
}

#[test]
fn launcher_all_apps_end_home_scrolls_row_fully_into_view() {
    for size in [(640.0, 900.0), (1440.0, 900.0)] {
        assert_all_apps_sync(size);
    }
}

#[test]
fn launcher_pinned_grid_end_home_and_scoped_misses_report_source() {
    let mut harness = launcher_harness((744.0, 900.0));
    assert_eq!(
        element_text(&harness, "startmenu-footer-title").as_deref(),
        Some("Foot Terminal")
    );
    assert_eq!(
        element_text(&harness, "startmenu-footer-hint").as_deref(),
        Some("↵ Open · Alt+←→ Move")
    );

    harness.press_key(Key::End);
    assert_eq!(
        element_text(&harness, "startmenu-footer-title").as_deref(),
        Some("Kylver Settings")
    );
    harness.press_key(Key::Home);
    assert_eq!(
        element_text(&harness, "startmenu-footer-title").as_deref(),
        Some("Foot Terminal")
    );

    type_ascii(&mut harness, "@zzzz");
    assert_eq!(
        element_text(&harness, "startmenu-footer-title").as_deref(),
        Some("No matches in Open Windows")
    );
    harness.press_key(Key::Escape);
    type_ascii(&mut harness, "/zzzz");
    assert_eq!(
        element_text(&harness, "startmenu-footer-title").as_deref(),
        Some("No matches in Recent Files")
    );
}
