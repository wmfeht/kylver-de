// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_shell_harness::{BarMode, HarnessConfig, HeadlessHarness};
use rune::{ElementInfo, Key};
use serde_json::{Value, json};

const CARD: &str = "luau-modal-card:kylver.polkit";
const PREFIX: &str = "luau:kylver.polkit:polkit-";

#[derive(Clone, Copy)]
struct LookSpec {
    tag: &'static str,
    theme_toml: &'static str,
    sans: &'static str,
    mono: &'static str,
    embedded_fonts: bool,
}

const ROUNDED_INTER: LookSpec = LookSpec {
    tag: "rounded",
    theme_toml: "preset = \"kylver\"\nroundness = 1.0\n",
    sans: "Inter",
    mono: "JetBrainsMono Nerd Font",
    embedded_fonts: true,
};

const SQUARE_FIRACODE: LookSpec = LookSpec {
    tag: "square",
    theme_toml: "preset = \"kylver\"\nroundness = 0.0\n",
    sans: "FiraCode Nerd Font Propo",
    mono: "FiraCode Nerd Font Propo",
    embedded_fonts: false,
};

const LIGHT_ROUNDED: LookSpec = LookSpec {
    tag: "light",
    theme_toml: "preset = \"kylver-light\"\nroundness = 1.0\n",
    sans: "Inter",
    mono: "JetBrainsMono Nerd Font",
    embedded_fonts: true,
};

const SCALED_ROUNDED: LookSpec = LookSpec {
    tag: "scaled",
    theme_toml: "preset = \"kylver\"\nroundness = 1.0\n[typography]\nbase_size = 15.0\n",
    sans: "Inter",
    mono: "JetBrainsMono Nerd Font",
    embedded_fonts: true,
};

fn harness(size: (f32, f32), spec: LookSpec, caps_lock: bool, layout: &str) -> HeadlessHarness {
    let mut h = HeadlessHarness::new(HarnessConfig {
        viewport_size: size,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: spec.embedded_fonts,
        ..HarnessConfig::default()
    })
    .expect("offline authorization harness");
    h.set_font_families(spec.sans, spec.mono);
    h.hub()
        .apply_theme_toml(spec.theme_toml)
        .expect("apply theme");
    let mut comp = h.hub().snapshot().compositor.raw().clone();
    comp.keyboard_locks.caps_lock = caps_lock;
    comp.input.keyboard.active_short_code = layout.to_owned();
    h.hub().update_compositor_snapshot(comp);
    h.settle();
    // Wait past the transient Caps Lock OSD toast so it never obscures the prompt footer.
    h.step(4.0);
    h.settle();
    h
}

fn mock_prompt(status_error: Option<&str>) -> Value {
    let status = match status_error {
        Some(msg) => json!({ "state": "error", "message": msg }),
        None => json!({ "state": "awaiting-input" }),
    };
    json!({
        "cookie": "mock-auth-657",
        "kind": { "kind": "polkit" },
        "action_id": "org.freedesktop.policykit.exec",
        "message": "Authenticate to run GParted",
        "icon_name": "gparted",
        "details": {
            "program": "/usr/bin/gparted",
            "command_line": "/usr/bin/gparted --readonly"
        },
        "identities": ["alice", "root"],
        "selected_identity": "alice",
        "status": status,
        "prompt_text": "",
    })
}

fn open_polkit(h: &mut HeadlessHarness, args: Value) {
    h.open_modal("kylver.polkit", args);
    h.settle();
}

fn find_key<'a>(els: &'a [ElementInfo], suffix: &str) -> &'a ElementInfo {
    let key = format!("{PREFIX}{suffix}");
    els.iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key.as_str()))
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn text_under(els: &[ElementInfo], suffix: &str) -> String {
    let root = find_key(els, suffix);
    els.iter()
        .filter(|el| !el.exiting && el.path.starts_with(&root.path))
        .filter_map(|el| el.text.as_deref())
        .collect::<Vec<_>>()
        .join("")
}

fn render_image(h: &HeadlessHarness) -> image::RgbaImage {
    let bytes = h.render_software_png().expect("software PNG");
    image::load_from_memory(&bytes)
        .expect("decode PNG")
        .to_rgba8()
}

fn srgb_to_linear(v: u8) -> f32 {
    let c = f32::from(v) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn rel_luminance(px: image::Rgba<u8>) -> f32 {
    0.2126 * srgb_to_linear(px[0]) + 0.7152 * srgb_to_linear(px[1]) + 0.0722 * srgb_to_linear(px[2])
}

fn contrast_ratio(a: image::Rgba<u8>, b: image::Rgba<u8>) -> f32 {
    let (hi, lo) = {
        let la = rel_luminance(a);
        let lb = rel_luminance(b);
        if la >= lb { (la, lb) } else { (lb, la) }
    };
    (hi + 0.05) / (lo + 0.05)
}

fn max_contrast_in_rect(img: &image::RgbaImage, rect: [f32; 4], bg: image::Rgba<u8>) -> f32 {
    let x0 = (rect[0].floor().max(0.0) as u32).min(img.width().saturating_sub(1));
    let y0 = (rect[1].floor().max(0.0) as u32).min(img.height().saturating_sub(1));
    let x1 = (rect[0] + rect[2]).ceil().max(0.0) as u32;
    let y1 = (rect[1] + rect[3]).ceil().max(0.0) as u32;
    let mut best = 1.0_f32;
    for y in y0..y1.min(img.height()) {
        for x in x0..x1.min(img.width()) {
            let ratio = contrast_ratio(*img.get_pixel(x, y), bg);
            if ratio > best {
                best = ratio;
            }
        }
    }
    best
}

fn assert_no_default_focus_ring(img: &image::RgbaImage, tag: &str) {
    for (x, y, px) in img.enumerate_pixels() {
        let is_legacy =
            px[0].abs_diff(0x15) <= 2 && px[1].abs_diff(0x57) <= 2 && px[2].abs_diff(0x9a) <= 2;
        assert!(
            !is_legacy,
            "{tag}: stray #15579a default focus ring pixel at ({x}, {y}): {px:?}"
        );
    }
}

fn snap_if_requested(img: &image::RgbaImage, name: &str) {
    let Some(dir) = std::env::var_os("KYLVER_657_SNAP_DIR") else {
        return;
    };
    let path = PathBuf::from(dir).join(name);
    let _ = std::fs::create_dir_all(path.parent().expect("snap parent"));
    img.save(&path).expect("save snap PNG");
}

fn assert_inside_card(els: &[ElementInfo], tag: &str) {
    let card = els
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(CARD))
        .expect("polkit card");
    let [left, top, width, height] = card.rect;
    for el in els
        .iter()
        .filter(|el| !el.exiting && el.key.as_deref().is_some_and(|k| k.starts_with(PREFIX)))
    {
        let [x, y, w, bh] = el.rect;
        assert!(
            x >= left - 0.5
                && x + w <= left + width + 0.5
                && y >= top - 0.5
                && y + bh <= top + height + 0.5,
            "{tag}: {:?} escaped card {:?}: {:?}",
            el.key,
            card.rect,
            el.rect
        );
    }
}

fn assert_contrast_in_scene(img: &image::RgbaImage, els: &[ElementInfo], tag: &str) {
    let body = find_key(els, "body").rect;
    let body_bg = *img.get_pixel(
        (body[0] + 6.0).round() as u32,
        (body[1] + 6.0).round() as u32,
    );
    let header = find_key(els, "header").rect;
    let band_bg = *img.get_pixel(
        (header[0] + 6.0).round() as u32,
        (header[1] + 6.0).round() as u32,
    );
    let submit = find_key(els, "submit-btn").rect;
    let submit_bg = *img.get_pixel(
        (submit[0] + 4.0).round() as u32,
        (submit[1] + submit[3] * 0.5).round() as u32,
    );
    let dropdown = find_key(els, "identity-dropdown").rect;
    let dropdown_bg = *img.get_pixel(
        (dropdown[0] + dropdown[2] * 0.5).round() as u32,
        (dropdown[1] + 6.0).round() as u32,
    );
    let pw_field = find_key(els, "password-field").rect;
    let pw_bg = *img.get_pixel(
        (pw_field[0] + pw_field[2] - 6.0).round() as u32,
        (pw_field[1] + pw_field[3] * 0.5).round() as u32,
    );
    assert!(
        rel_luminance(dropdown_bg) > rel_luminance(pw_bg),
        "{tag}: dropdown fill {dropdown_bg:?} should be lighter than recessed password field {pw_bg:?}"
    );

    let checks = [
        ("subtitle", band_bg, 4.5_f32),
        ("identity-dropdown", dropdown_bg, 4.5),
        ("xkb-label", body_bg, 4.5),
        ("caps-lock-label", body_bg, 4.5),
        ("error-text", body_bg, 4.5),
        ("details-shortcut", band_bg, 3.0),
        ("cancel-btn", band_bg, 4.5),
        ("submit-btn", submit_bg, 4.5),
    ];
    for (suffix, bg, min_ratio) in checks {
        let rect = find_key(els, suffix).rect;
        let ratio = max_contrast_in_rect(img, rect, bg);
        assert!(
            ratio >= min_ratio,
            "{tag}: {suffix} rendered contrast {ratio:.2}:1 < {min_ratio:.1}:1 (bg={bg:?})"
        );
    }
}

#[test]
fn authorization_matches_mockups_and_contrast_across_looks() {
    for spec in [
        ROUNDED_INTER,
        SQUARE_FIRACODE,
        LIGHT_ROUNDED,
        SCALED_ROUNDED,
    ] {
        let mut h = harness((640.0, 520.0), spec, true, "US");
        open_polkit(
            &mut h,
            mock_prompt(Some("Authentication failed. Try again.")),
        );
        let els = h.elements();
        assert_inside_card(&els, spec.tag);
        assert_eq!(text_under(&els, "title"), "Authenticate to run GParted");
        assert_eq!(
            text_under(&els, "subtitle"),
            "org.freedesktop.policykit.exec"
        );
        assert_eq!(text_under(&els, "xkb-badge"), "US");
        assert_eq!(text_under(&els, "caps-lock-badge"), "Caps Lock is on");
        assert_eq!(
            text_under(&els, "error-text"),
            "Authentication failed. Try again."
        );
        let img = render_image(&h);
        assert_no_default_focus_ring(&img, spec.tag);
        assert_contrast_in_scene(&img, &els, spec.tag);
        if spec.tag == "rounded" || spec.tag == "square" {
            let sub = find_key(&els, "subtitle");
            assert!(
                sub.rect[3] <= 20.0,
                "{}: subtitle wrapped unexpectedly: {:?}",
                spec.tag,
                sub.rect
            );
            let title = find_key(&els, "title");
            assert!(
                title.rect[3] <= 24.0,
                "{}: title wrapped unexpectedly: {:?}",
                spec.tag,
                title.rect
            );
        }
        snap_if_requested(&img, &format!("657-{}.png", spec.tag));
    }
}

#[test]
fn authorization_supports_details_toggle_identity_switch_narrow_and_escape() {
    let mut h = harness((640.0, 560.0), ROUNDED_INTER, true, "DE");
    open_polkit(
        &mut h,
        mock_prompt(Some("Authentication failed. Try again.")),
    );

    assert!(h.click_key(&format!("{PREFIX}details-toggle")));
    h.settle();
    let expanded = h.elements();
    assert_inside_card(&expanded, "details-expanded");
    let detail_text = text_under(&expanded, "details-panel");
    assert!(detail_text.contains("/usr/bin/gparted"), "{detail_text}");
    let val_xs: Vec<f32> = ["detail-val:1", "detail-val:2", "detail-val:3"]
        .iter()
        .map(|k| find_key(&expanded, k).rect[0])
        .collect();
    for x in &val_xs {
        assert!(
            (x - val_xs[0]).abs() <= 0.5,
            "detail values misaligned horizontally: {val_xs:?}"
        );
    }
    snap_if_requested(&render_image(&h), "657-details.png");

    let els = h.elements();
    let dd = find_key(&els, "identity-dropdown").rect;
    h.click_point(dd[0] + dd[2] * 0.5, dd[1] + dd[3] * 0.5);
    h.settle();
    assert_eq!(text_under(&h.elements(), "identity-dropdown"), "root");

    h.press_key(Key::Escape);
    h.settle();
    assert!(
        !h.elements()
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some(CARD))
    );

    let mut narrow = harness((360.0, 640.0), ROUNDED_INTER, true, "US");
    open_polkit(
        &mut narrow,
        mock_prompt(Some("Authentication failed. Try again.")),
    );
    assert!(narrow.click_key(&format!("{PREFIX}details-toggle")));
    narrow.settle();
    let narrow_els = narrow.elements();
    assert_inside_card(&narrow_els, "narrow");
    let narrow_img = render_image(&narrow);
    assert_no_default_focus_ring(&narrow_img, "narrow");
    assert_contrast_in_scene(&narrow_img, &narrow_els, "narrow");
    snap_if_requested(&narrow_img, "657-narrow.png");
}
