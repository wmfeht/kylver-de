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

fn wallpaper_harness_in(case: &LayoutCase, extensions_dir: PathBuf) -> HeadlessHarness {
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

fn wallpaper_harness(case: &LayoutCase) -> HeadlessHarness {
    let extensions_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    wallpaper_harness_in(case, extensions_dir)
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
    let trailing = h
        .element_rect(&format!("{WP}empty-choose"))
        .unwrap_or(close);

    assert_contained(panel, [0.0, 0.0, case.size.0, case.size.1], case.name);
    assert_contained(body, panel, case.name);
    assert_contained(label, body, case.name);
    assert_contained(copy, body, case.name);
    assert_contained(path_box, body, case.name);
    assert_contained(divider, panel, case.name);
    assert_contained(close, panel, case.name);
    assert_contained(trailing, panel, case.name);
    assert!(copy[1] >= label[1] + label[3] - 0.5, "{}", case.name);
    assert!(path_box[1] >= copy[1] + copy[3] - 0.5, "{}", case.name);
    assert!(divider[1] >= body[1] + body[3] - 0.5, "{}", case.name);
    assert!(close[1] >= divider[1] + divider[3] - 0.5, "{}", case.name);
    let path_right = path_box[0] + path_box[2];
    let trailing_right = trailing[0] + trailing[2];
    assert!(
        (trailing_right - path_right).abs() <= 0.5,
        "{}: trailing action right={trailing_right} != path box right={path_right}",
        case.name
    );
    panel
}

fn rgb_distance(a: [u8; 3], b: [u8; 3]) -> u32 {
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| u32::from(x.abs_diff(y)))
        .max()
        .unwrap_or(0)
}

fn pixel_rgb(img: &image::RgbaImage, x: u32, y: u32) -> [u8; 3] {
    let p = img.get_pixel(x.min(img.width() - 1), y.min(img.height() - 1));
    [p[0], p[1], p[2]]
}

fn assert_empty_borders_and_corners(h: &HeadlessHarness, panel: [f32; 4], case: &LayoutCase) {
    let png = h.render_software_png().expect("render software png");
    let img = image::load_from_memory(&png)
        .expect("decode png")
        .to_rgba8();
    let x0 = panel[0].round() as u32;
    let y0 = panel[1].round() as u32;
    let x1 = ((panel[0] + panel[2]).round() as u32).saturating_sub(1);
    let y1 = ((panel[1] + panel[3]).round() as u32).saturating_sub(1);
    let mx = (x0 + x1) / 2;
    let my = (y0 + y1) / 2;

    let backdrop = pixel_rgb(&img, x0.saturating_sub(8), y0.saturating_sub(8));
    let body_fill = pixel_rgb(&img, x1.saturating_sub(12), y0 + 12);
    let footer_fill = pixel_rgb(&img, x0 + 12, y1.saturating_sub(12));

    let top = pixel_rgb(&img, mx, y0);
    let bottom = pixel_rgb(&img, mx, y1);
    let left = pixel_rgb(&img, x0, my);
    let right = pixel_rgb(&img, x1, my);

    for (edge, px, inside) in [
        ("top", top, body_fill),
        ("bottom", bottom, footer_fill),
        ("left", left, body_fill),
        ("right", right, body_fill),
    ] {
        assert!(
            rgb_distance(px, backdrop) > 40 && rgb_distance(px, inside) > 40,
            "{}: {edge} border pixel {px:?} not distinct from backdrop={backdrop:?} and fill={inside:?}",
            case.name
        );
    }

    let corners = [
        ("top-left", pixel_rgb(&img, x0, y0)),
        ("top-right", pixel_rgb(&img, x1, y0)),
        ("bottom-left", pixel_rgb(&img, x0, y1)),
        ("bottom-right", pixel_rgb(&img, x1, y1)),
    ];
    for (label, corner) in corners {
        if case.roundness == 0.0 {
            assert!(
                rgb_distance(corner, top) <= 12 && rgb_distance(corner, backdrop) > 40,
                "{}: expected square {label} corner to match border {top:?}, got {corner:?} (backdrop={backdrop:?})",
                case.name
            );
        } else {
            assert!(
                rgb_distance(corner, top) > 40 && rgb_distance(corner, backdrop) <= 20,
                "{}: expected rounded {label} corner near backdrop {backdrop:?}, got {corner:?} (border={top:?})",
                case.name
            );
        }
    }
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

    assert_empty_borders_and_corners(&h, panel, case);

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

fn stubbed_both_actions_dir() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("temp extensions dir");
    let src =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/kylver.wallpaper-picker");
    let dst = tmp.path().join("kylver.wallpaper-picker");
    std::fs::create_dir_all(&dst).expect("create extension dir");
    for name in ["card.luau", "carousel.luau", "manifest.toml"] {
        std::fs::copy(src.join(name), dst.join(name)).expect("copy extension file");
    }
    let init = std::fs::read_to_string(src.join("init.luau")).expect("read init.luau");
    let stub = r#"local ok, result = true, {
		dirs = { "~/Pictures/Wallpapers" },
		user_dirs = { "~/Pictures/Wallpapers" },
		primary_dir = "~/Pictures/Wallpapers",
		can_choose_image = true,
		can_open_folder = true,
	}"#;
    let patched = init.replace("local ok, result = pcall(shell.theme.wallpaper_dirs)", stub);
    assert_ne!(patched, init, "expected wallpaper_dirs call in init.luau");
    std::fs::write(dst.join("init.luau"), patched).expect("write patched init.luau");
    tmp
}

#[test]
fn empty_wallpaper_both_actions_align_right_edge() {
    let ext_dir = stubbed_both_actions_dir();
    let cases = [
        LayoutCase {
            name: "both-rounded-inter",
            size: (1440.0, 900.0),
            roundness: 1.0,
            base_size: 12.0,
            fira_code: false,
        },
        LayoutCase {
            name: "both-scaled-15-inter",
            size: (1440.0, 900.0),
            roundness: 1.0,
            base_size: 15.0,
            fira_code: false,
        },
        LayoutCase {
            name: "both-scaled-15-fira",
            size: (1440.0, 900.0),
            roundness: 0.0,
            base_size: 15.0,
            fira_code: true,
        },
    ];
    for case in &cases {
        let h = wallpaper_harness_in(case, ext_dir.path().to_path_buf());
        let panel = assert_empty_geometry(&h, case);
        let open = rect_of(&h, "empty-open-folder", case.name);
        let choose = rect_of(&h, "empty-choose", case.name);
        assert_contained(open, panel, case.name);
        assert_contained(choose, panel, case.name);
        assert_empty_borders_and_corners(&h, panel, case);
    }
}
