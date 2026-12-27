// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{HarnessConfig, HarnessMode, HeadlessHarness};
use rune::Key;

fn launcher_harness_styled(size: (f32, f32), roundness: f32, mono_sans: bool) -> HeadlessHarness {
    let extensions_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let config = HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Rich),
        extensions_dir: Some(extensions_dir),
        viewport_size: size,
        show_launcher: true,
        embedded_fonts: !mono_sans,
        ..HarnessConfig::default()
    };
    let mut harness = HeadlessHarness::new(config).expect("launcher harness");
    let (sans, mono) = if mono_sans {
        ("FiraCode Nerd Font Propo", "FiraCode Nerd Font Propo")
    } else {
        ("Inter", "JetBrainsMono Nerd Font")
    };
    harness
        .hub()
        .apply_theme_toml(&format!(
            "roundness = {roundness}\n[typography]\nsans = \"{sans}\"\nmono = \"{mono}\"\n"
        ))
        .expect("apply theme override");
    harness.set_font_families(sans, mono);
    harness.settle();
    harness
}

fn launcher_harness(size: (f32, f32)) -> HeadlessHarness {
    launcher_harness_styled(size, 1.0, false)
}

fn type_ascii(harness: &mut HeadlessHarness, s: &str) {
    for ch in s.chars() {
        harness.press_key(Key::Text(ch.to_string()));
    }
    harness.settle();
}

fn element_by_key(harness: &HeadlessHarness, key: &str) -> Option<rune::ElementInfo> {
    harness
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn element_text(harness: &HeadlessHarness, key: &str) -> Option<String> {
    element_by_key(harness, key).and_then(|el| el.text.or(el.label))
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

fn assert_row_bottom_clearance(harness: &HeadlessHarness, row_key: &str, context: &str) {
    let footer = harness
        .element_rect("startmenu-footer")
        .expect("footer rect");
    let row = harness.element_rect(row_key).expect("row rect");
    let clearance = footer[1] - (row[1] + row[3]);
    assert!(
        clearance >= 4.0,
        "{context}: {row_key}={row:?} too close to footer={footer:?} (clearance={clearance:.2})"
    );
}

fn assert_all_apps_sync(size: (f32, f32), roundness: f32, mono_sans: bool) {
    let mut harness = launcher_harness_styled(size, roundness, mono_sans);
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
    assert_row_bottom_clearance(&harness, "startmenu-row-7", "after End");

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
    for (size, roundness, mono_sans) in [
        ((640.0, 900.0), 1.0, false),
        ((640.0, 900.0), 0.0, true),
        ((1440.0, 900.0), 1.0, false),
    ] {
        assert_all_apps_sync(size, roundness, mono_sans);
    }
}

#[derive(Clone, Copy)]
struct ScopedMissExpect<'a> {
    query: &'a str,
    footer: &'a str,
    context: &'a str,
}

fn assert_scoped_miss_footer(harness: &mut HeadlessHarness, expect: ScopedMissExpect<'_>) {
    type_ascii(harness, expect.query);
    let title = element_by_key(harness, "startmenu-footer-title").expect("footer title");
    assert_eq!(
        title.text.as_deref(),
        Some(expect.footer),
        "{}",
        expect.context
    );
    assert!(
        !title.text_cut,
        "{}: footer title truncated ({title:?})",
        expect.context
    );
    assert!(
        element_by_key(harness, "startmenu-result-count").is_none(),
        "{}: redundant count pill should be omitted",
        expect.context
    );
    harness.press_key(Key::Escape);
    harness.settle();
}

#[test]
fn launcher_narrow_scoped_misses_keep_source_untruncated() {
    for (roundness, mono_sans, label) in [(1.0, false, "inter"), (0.0, true, "fira")] {
        let mut harness = launcher_harness_styled((640.0, 900.0), roundness, mono_sans);
        assert_scoped_miss_footer(
            &mut harness,
            ScopedMissExpect {
                query: "@zzzz",
                footer: "Open Windows · 0",
                context: &format!("at-miss-640-{label}"),
            },
        );
        assert_scoped_miss_footer(
            &mut harness,
            ScopedMissExpect {
                query: "/zzzz",
                footer: "Recent Files · 0",
                context: &format!("slash-miss-640-{label}"),
            },
        );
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
        Some("Open Windows · 0")
    );
    harness.press_key(Key::Escape);
    type_ascii(&mut harness, "/zzzz");
    assert_eq!(
        element_text(&harness, "startmenu-footer-title").as_deref(),
        Some("Recent Files · 0")
    );
    harness.press_key(Key::Escape);
    type_ascii(&mut harness, "fi");
    assert!(element_by_key(&harness, "startmenu-result-count").is_some());
}
