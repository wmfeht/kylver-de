// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{HarnessConfig, HarnessMode, HeadlessHarness};
use rune::Key;

const WP: &str = "luau:kylver.wallpaper-picker:wp-";

struct LayoutCase {
    name: &'static str,
    size: (f32, f32),
    roundness: f32,
    base_size: f32,
    fira_code: bool,
}

fn wallpaper_harness(case: &LayoutCase) -> HeadlessHarness {
    let extensions_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let config = HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Rich),
        extensions_dir: Some(extensions_dir),
        viewport_size: case.size,
        embedded_fonts: !case.fira_code,
        ..HarnessConfig::default()
    };
    let mut harness = HeadlessHarness::new(config).expect("wallpaper harness");
    let (sans, mono) = if case.fira_code {
        ("FiraCode Nerd Font Propo", "FiraCode Nerd Font Propo")
    } else {
        ("Inter", "JetBrainsMono Nerd Font")
    };
    harness
        .hub()
        .apply_theme_toml(&format!(
            "roundness = {}\n[typography]\nsans = \"{sans}\"\nmono = \"{mono}\"\nbase_size = {}\n",
            case.roundness, case.base_size
        ))
        .expect("apply theme override");
    harness.set_font_families(sans, mono);
    harness.set_scene("modal-wallpaper");
    harness.settle();
    harness
}

fn rect_of(h: &HeadlessHarness, suffix: &str, case_name: &str) -> [f32; 4] {
    h.element_rect(&format!("{WP}{suffix}"))
        .unwrap_or_else(|| panic!("{case_name}: missing {suffix}"))
}

fn assert_contained(inner: [f32; 4], outer: [f32; 4], label: &str) {
    assert!(
        inner[0] >= outer[0] - 0.5
            && inner[1] >= outer[1] - 0.5
            && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
            && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5,
        "{label}: inner={inner:?} overflows outer={outer:?}"
    );
}

fn assert_empty_geometry(h: &HeadlessHarness, case: &LayoutCase) -> [f32; 4] {
    let panel = rect_of(h, "empty-state", case.name);
    let body = rect_of(h, "empty-body", case.name);
    let label = rect_of(h, "empty-label", case.name);
    let copy = rect_of(h, "empty-copy", case.name);
    let path_box = rect_of(h, "empty-path-box", case.name);
    let divider = rect_of(h, "empty-divider", case.name);
    let close = rect_of(h, "empty-close", case.name);

    assert_contained(panel, [0.0, 0.0, case.size.0, case.size.1], case.name);
    assert_contained(body, panel, case.name);
    assert_contained(label, body, case.name);
    assert_contained(copy, body, case.name);
    assert_contained(path_box, body, case.name);
    assert_contained(divider, panel, case.name);
    assert_contained(close, panel, case.name);
    assert!(copy[1] >= label[1] + label[3] - 0.5, "{}", case.name);
    assert!(path_box[1] >= copy[1] + copy[3] - 0.5, "{}", case.name);
    assert!(divider[1] >= body[1] + body[3] - 0.5, "{}", case.name);
    assert!(close[1] >= divider[1] + divider[3] - 0.5, "{}", case.name);
    panel
}

fn assert_empty_layout(case: &LayoutCase) {
    let mut h = wallpaper_harness(case);
    let panel = assert_empty_geometry(&h, case);
    assert!(
        h.element_rect(&format!("{WP}empty-open-folder")).is_none()
            && h.element_rect(&format!("{WP}empty-choose")).is_none(),
        "{}: offline fixture must not expose unavailable file actions",
        case.name
    );

    let texts: Vec<String> = h
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text.or(el.label))
        .collect();
    assert!(
        texts.iter().any(|t| t == "No wallpaper folders configured"),
        "{}: missing title in {texts:?}",
        case.name
    );
    assert!(
        texts.iter().any(|t| t == "~/.config/kylver/wallpapers"),
        "{}: missing default path in {texts:?}",
        case.name
    );

    if case.roundness == 0.0 {
        let png = h.render_software_png().expect("render software png");
        let img = image::load_from_memory(&png)
            .expect("decode png")
            .to_rgba8();
        let px = (panel[0].floor() as u32).min(img.width() - 1);
        let py = (panel[1].floor() as u32).min(img.height() - 1);
        let alpha = img.get_pixel(px, py)[3];
        assert!(
            alpha > 200,
            "{}: expected opaque square corner, got alpha={alpha}",
            case.name
        );
    }

    h.press_key(Key::Tab);
    h.settle();
    h.press_key(Key::Escape);
    h.settle();
    assert!(
        h.element_rect(&format!("{WP}empty-state")).is_none(),
        "{}: Escape must close empty wallpaper picker",
        case.name
    );
}

#[test]
fn empty_wallpaper_modal_layout_holds_for_rounded_square_narrow_and_scaled_text() {
    let cases = [
        LayoutCase {
            name: "desktop-rounded-inter",
            size: (1440.0, 900.0),
            roundness: 1.0,
            base_size: 12.0,
            fira_code: false,
        },
        LayoutCase {
            name: "desktop-square-fira",
            size: (1440.0, 900.0),
            roundness: 0.0,
            base_size: 12.0,
            fira_code: true,
        },
        LayoutCase {
            name: "desktop-scaled-15",
            size: (1440.0, 900.0),
            roundness: 1.0,
            base_size: 15.0,
            fira_code: false,
        },
        LayoutCase {
            name: "narrow-rounded-360",
            size: (360.0, 720.0),
            roundness: 1.0,
            base_size: 12.0,
            fira_code: false,
        },
        LayoutCase {
            name: "narrow-square-scaled",
            size: (360.0, 720.0),
            roundness: 0.0,
            base_size: 15.0,
            fira_code: true,
        },
    ];
    for case in &cases {
        assert_empty_layout(case);
    }
}
