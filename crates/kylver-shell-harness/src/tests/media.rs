// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::time::Duration;

use kylver_shell_core::BarEdge;

use crate::fixtures::FixtureProfile;
use crate::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};

const BUTTON: &str = "luau-bar:kylver.media:media-bar";

struct MediaTheme {
    tag: &'static str,
    toml: &'static str,
    sans: &'static str,
    mono: &'static str,
}

const THEMES: [MediaTheme; 2] = [
    MediaTheme {
        tag: "rounded",
        toml: "roundness = 1.0\n[typography]\nsans = \"Inter\"\n",
        sans: "Inter",
        mono: "JetBrainsMono Nerd Font",
    },
    MediaTheme {
        tag: "square",
        toml: "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\n",
        sans: "FiraCode Nerd Font Propo",
        mono: "FiraCode Nerd Font Propo",
    },
];

#[test]
fn media_panel_renders_distinct_rounded_inter_and_square_firacode_themes() {
    let mut rendered = Vec::new();
    for theme in THEMES {
        let mut h = HeadlessHarness::new(HarnessConfig {
            mode: HarnessMode::Offline(FixtureProfile::Rich),
            bar_mode: BarMode::LuauStatusBar,
            edge: Some(BarEdge::Top),
            viewport_size: (1440.0, 900.0),
            extensions_dir: Some(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
            ),
            embedded_fonts: false,
            ..HarnessConfig::default()
        })
        .expect("offline media bar");
        h.hub().apply_theme_toml(theme.toml).expect("apply theme");
        h.runtime.set_font_families(theme.sans, theme.mono);
        h.settle();
        assert!(h.click_key(BUTTON));
        h.advance(Duration::from_millis(350));
        h.settle();

        let png = h.render_software_png().expect("render media panel png");
        assert!(!png.is_empty(), "{}: empty png", theme.tag);
        if let Ok(dir) = std::env::var("KYLVER_SNAP_DIR") {
            let path = PathBuf::from(dir).join(format!("media-{}.png", theme.tag));
            std::fs::write(path, &png).expect("write snapshot");
        }
        rendered.push(png);
    }
    assert_ne!(
        rendered[0], rendered[1],
        "rounded Inter and square FiraCode Nerd Font renders must differ"
    );
}
