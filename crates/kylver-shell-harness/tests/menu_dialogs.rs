// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_shell_harness::{BarMode, HarnessConfig, HeadlessHarness};
use rune::{ElementInfo, Key};
use serde_json::{Value, json};

const CARD: &str = "luau-modal-card:kylver.menu-dialog";
const PREFIX: &str = "luau:kylver.menu-dialog:menu-";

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

fn harness(size: (f32, f32), spec: LookSpec) -> HeadlessHarness {
    let mut h = HeadlessHarness::new(HarnessConfig {
        viewport_size: size,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: spec.embedded_fonts,
        ..HarnessConfig::default()
    })
    .expect("offline menu dialog harness");
    h.set_font_families(spec.sans, spec.mono);
    h.hub()
        .apply_theme_toml(spec.theme_toml)
        .expect("apply theme");
    h.settle();
    h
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

fn all_texts(els: &[ElementInfo]) -> Vec<String> {
    els.iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text.clone())
        .collect()
}

fn assert_contained(outer: [f32; 4], inner: [f32; 4], name: &str) {
    assert!(
        inner[0] >= outer[0] - 1.0
            && inner[1] >= outer[1] - 1.0
            && inner[0] + inner[2] <= outer[0] + outer[2] + 1.5
            && inner[1] + inner[3] <= outer[1] + outer[3] + 1.5,
        "{name}: {inner:?} escaped {outer:?}"
    );
}

fn render_image(h: &HeadlessHarness) -> image::RgbaImage {
    let bytes = h.render_software_png().expect("software PNG");
    image::load_from_memory(&bytes)
        .expect("decode PNG")
        .to_rgba8()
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
    let Some(dir) = std::env::var_os("KYLVER_648_SNAP_DIR") else {
        return;
    };
    let path = PathBuf::from(dir).join(name);
    let _ = std::fs::create_dir_all(path.parent().expect("snap parent"));
    img.save(&path).expect("save snap PNG");
}

fn assert_no_power_actions(h: &HeadlessHarness, ctx: &str) {
    let actions = h.telemetry()["dispatched_actions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for act in actions {
        let kind = act["kind"].as_str().unwrap_or_default();
        assert!(
            !matches!(
                kind,
                "ExecuteSessionAction" | "RequestSessionAction" | "RequestLock" | "QuitSession"
            ),
            "{ctx}: unexpected live power action {act:?}"
        );
    }
}

fn select_args() -> Value {
    json!({
        "prompt": "Select",
        "options": [
            { "icon": "monitor", "label": "Built-in display" },
            { "icon": "monitor", "label": "External display · Conference room" }
        ]
    })
}

fn keybindings_args() -> Value {
    json!({
        "prompt": "Keybindings",
        "keybindings": [
            { "id": "launcher", "icon": "launcher", "label": "Open launcher", "keys": "Super+Space" },
            { "id": "terminal", "icon": "terminal", "label": "Open terminal", "keys": "Super+Enter" }
        ]
    })
}

fn confirm_args() -> Value {
    json!({
        "action": "shutdown",
        "countdown_secs": 0
    })
}

fn verify_variants_for_spec(spec: LookSpec) {
    let cases = [
        (
            "input",
            "menu.input",
            json!({ "prompt": "Input", "initial": "Sample input" }),
            "dialog-input",
            "Input",
        ),
        (
            "select",
            "menu.select",
            select_args(),
            "dialog-select",
            "Select",
        ),
        ("power", "menu.power", json!({}), "dialog-power", "Power"),
        (
            "keybindings",
            "menu.keybindings",
            keybindings_args(),
            "dialog-keybindings",
            "Keybindings",
        ),
        (
            "confirm",
            "menu.confirm",
            confirm_args(),
            "dialog-confirm",
            "Shut Down System?",
        ),
    ];

    for (slug, alias, args, root_suffix, expected_title) in cases {
        let mut h = harness((1440.0, 900.0), spec);
        h.open_modal(alias, args);
        let els = h.elements();
        let card = h.element_rect(CARD).expect("modal card rect");
        let root = find_key(&els, root_suffix).rect;
        assert_contained(card, root, root_suffix);

        let texts = all_texts(&els);
        assert!(
            texts.iter().any(|t| t == expected_title),
            "{}/{slug}: missing title `{expected_title}` in {texts:?}",
            spec.tag
        );

        let img = render_image(&h);
        let tag = format!("{}-{slug}", spec.tag);
        assert_no_default_focus_ring(&img, &tag);
        snap_if_requested(&img, &format!("{tag}.png"));

        h.press_key(Key::Escape);
        assert!(
            h.element_rect(CARD).is_none(),
            "{tag}: Escape must close modal"
        );
        assert_no_power_actions(&h, &tag);
    }
}

#[test]
fn all_five_variants_render_cleanly_in_rounded_square_and_light() {
    verify_variants_for_spec(ROUNDED_INTER);
    verify_variants_for_spec(SQUARE_FIRACODE);
    verify_variants_for_spec(LIGHT_ROUNDED);
}

#[test]
fn power_confirm_keyboard_navigation_defaults_to_cancel_and_never_runs_live_action() {
    let mut h = harness((1440.0, 900.0), ROUNDED_INTER);
    h.open_modal("menu.power", json!({}));
    let els = h.elements();
    let texts = all_texts(&els);
    for expected in ["Lock", "Suspend", "Log Out...", "Reboot...", "Shut Down..."] {
        assert!(
            texts.iter().any(|t| t == expected),
            "missing power item `{expected}` in {texts:?}"
        );
    }

    assert!(
        els.iter().any(|el| !el.exiting
            && el.key.as_deref() == Some("luau:kylver.menu-dialog:menu-power-group-sep")),
        "missing divider hairline between Log Out... and Reboot..."
    );

    h.press_key(Key::Down);
    h.press_key(Key::Down);
    h.press_key(Key::Down);
    h.press_key(Key::Down);
    h.press_key(Key::Enter);

    let confirm_els = h.elements();
    assert_eq!(
        text_under(&confirm_els, "confirm-title"),
        "Shut Down System?"
    );
    assert_eq!(
        text_under(&confirm_els, "confirm-detail"),
        "All open applications will close and the system will power off."
    );
    assert_eq!(
        text_under(&confirm_els, "confirm-secondary"),
        "Unsaved changes may be lost."
    );

    // Default focus is Cancel: pressing Enter closes safely without triggering poweroff.
    h.press_key(Key::Enter);
    assert!(
        h.element_rect(CARD).is_none(),
        "Enter on Cancel-default confirm must dismiss modal"
    );
    assert_no_power_actions(&h, "confirm cancel default");
}

#[test]
fn select_keybindings_and_confirm_handle_overflow_narrow_and_scaled_text() {
    let long_options: Vec<Value> = (1..=14)
        .map(|i| {
            json!({
                "icon": "monitor",
                "label": format!("Display {i} · Very Long Conference Room Identifier That Truncates Cleanly"),
                "subtext": format!("3840x2160 @ 120Hz · Output DP-{i}")
            })
        })
        .collect();
    let mut overflow = harness((1440.0, 900.0), ROUNDED_INTER);
    overflow.open_modal(
        "menu.select",
        json!({ "prompt": "Select Display", "options": long_options }),
    );
    let card = overflow.element_rect(CARD).expect("overflow card");
    let footer = find_key(&overflow.elements(), "select-footer").rect;
    assert_contained(card, footer, "select-footer");
    let img = render_image(&overflow);
    assert_no_default_focus_ring(&img, "overflow-select");
    snap_if_requested(&img, "overflow-select.png");

    let mut narrow = harness((360.0, 720.0), ROUNDED_INTER);
    narrow
        .hub()
        .apply_theme_toml("preset = \"kylver\"\nroundness = 1.0\n[typography]\nbase_size = 15.0\n")
        .expect("apply scaled theme");
    narrow.settle();

    for (slug, alias, args, footer_key) in [
        (
            "narrow-input",
            "menu.input",
            json!({ "prompt": "Input", "initial": "Sample input" }),
            "input-footer",
        ),
        (
            "narrow-select",
            "menu.select",
            select_args(),
            "select-footer",
        ),
        ("narrow-power", "menu.power", json!({}), "power-footer"),
        (
            "narrow-keybindings",
            "menu.keybindings",
            keybindings_args(),
            "kb-footer",
        ),
        (
            "narrow-confirm",
            "menu.confirm",
            confirm_args(),
            "confirm-footer",
        ),
    ] {
        narrow.open_modal(alias, args);
        let n_card = narrow.element_rect(CARD).expect("narrow card");
        assert!(
            n_card[2] <= 360.0 + 1.0 && n_card[3] <= 720.0 + 1.0,
            "{slug}: card exceeded 360x720: {n_card:?}"
        );
        let n_footer = find_key(&narrow.elements(), footer_key).rect;
        assert_contained(n_card, n_footer, footer_key);
        let n_img = render_image(&narrow);
        assert_no_default_focus_ring(&n_img, slug);
        snap_if_requested(&n_img, &format!("{slug}.png"));
        narrow.press_key(Key::Escape);
        assert_no_power_actions(&narrow, slug);
    }
}

#[test]
fn input_long_typed_value_ellipsizes_inside_field_while_short_value_hugs_caret() {
    for spec in [ROUNDED_INTER, SQUARE_FIRACODE] {
        let mut short = harness((1440.0, 900.0), spec);
        short.open_modal(
            "menu.input",
            json!({ "prompt": "Input", "initial": "Sample input" }),
        );
        let short_els = short.elements();
        let short_field = find_key(&short_els, "input-field").rect;
        let short_val = find_key(&short_els, "input-value").rect;
        let short_caret = find_key(&short_els, "input-caret").rect;
        assert_contained(short_field, short_val, "short input-value");
        assert_contained(short_field, short_caret, "short input-caret");
        assert!(
            short_caret[0] - (short_val[0] + short_val[2]) <= 4.0,
            "{}: caret must hug short text: val={short_val:?} caret={short_caret:?}",
            spec.tag
        );

        let long_text = "A very long typed configuration value that exceeds the dialog input field width and must ellipsize cleanly before the caret";
        let mut long = harness((1440.0, 900.0), spec);
        long.open_modal(
            "menu.input",
            json!({ "prompt": "Input", "initial": long_text }),
        );
        let long_els = long.elements();
        let long_field = find_key(&long_els, "input-field").rect;
        let long_val = find_key(&long_els, "input-value").rect;
        let long_caret = find_key(&long_els, "input-caret").rect;
        assert_contained(long_field, long_val, "long input-value");
        assert_contained(long_field, long_caret, "long input-caret");
        assert!(
            long_val[0] + long_val[2] <= long_caret[0] + 1.0,
            "{}: long text must stop before caret: val={long_val:?} caret={long_caret:?}",
            spec.tag
        );
        let img = render_image(&long);
        assert_no_default_focus_ring(&img, &format!("{}-long-input", spec.tag));
        snap_if_requested(&img, &format!("{}-long-input.png", spec.tag));
    }
}
