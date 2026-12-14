//! Curated built-in semantic theme presets shipped with `kylver-de`.

use std::collections::BTreeMap;

use crate::ansi::AnsiPalette;
use crate::color::Rgba;
use crate::tokens::{
    BorderTokens, DEFAULT_DECORATION_ID, MotionTokens, SemanticTokens, SpaceTokens,
    SurfaceEffectsTokens, SurfaceTokens, TextTokens, TransparencyTokens, TypeTokens,
};
use crate::wallpaper::WallpaperFit;

/// Canonical slug of the default built-in Kylver theme (Arctic Dusk).
pub const DEFAULT_PRESET_NAME: &str = "kylver";

/// Ordered list of all bundled preset slugs.
pub const BUNDLED_PRESET_NAMES: &[&str] = &[
    "kylver",
    "kylver-dark",
    "kylver-light",
    "tokyo-night",
    "catppuccin-mocha",
    "nord",
    "gruvbox-dark",
];

/// Returns the canonical list of bundled preset names.
#[must_use]
pub const fn bundled_preset_names() -> &'static [&'static str] {
    BUNDLED_PRESET_NAMES
}

/// Returns all built-in semantic theme presets in canonical order.
#[must_use]
pub fn bundled_presets() -> Vec<SemanticTokens> {
    vec![
        kylver(),
        kylver_dark(),
        kylver_light(),
        tokyo_night(),
        catppuccin_mocha(),
        nord(),
        gruvbox_dark(),
    ]
}

/// Looks up a built-in theme preset by slug (case-insensitive, tolerating `_` for `-`).
#[must_use]
pub fn preset_by_name(name: &str) -> Option<SemanticTokens> {
    let normalized = name.trim().to_ascii_lowercase().replace('_', "-");
    match normalized.as_str() {
        "kylver" => Some(kylver()),
        "kylver-dark" => Some(kylver_dark()),
        "kylver-light" => Some(kylver_light()),
        "tokyo-night" => Some(tokyo_night()),
        "catppuccin-mocha" => Some(catppuccin_mocha()),
        "nord" => Some(nord()),
        "gruvbox-dark" => Some(gruvbox_dark()),
        _ => None,
    }
}

/// Canonical default Kylver preset (`kylver` — Arctic Dusk).
///
/// Modeled on Everforest Dark Medium's low-glare luminosity and contrast ramp,
/// hue-shifted into calm maritime blue-slate tones with arctic twilight accents.
#[must_use]
pub fn kylver() -> SemanticTokens {
    SemanticTokens {
        name: "kylver".to_owned(),
        is_light: false,
        base_radius: 4.0,
        roundness: 1.0,
        decoration: DEFAULT_DECORATION_ID.to_owned(),
        wallpaper: None,
        wallpaper_fit: WallpaperFit::Cover,
        surface: SurfaceTokens {
            base: Rgba::from_rgb8(0x28, 0x36, 0x41),
            raised: Rgba::from_rgb8(0x30, 0x3f, 0x4b),
            bar: Rgba::from_rgba8(0x1f, 0x2a, 0x35, 0xf8),
            elevated: Rgba::from_rgb8(0x39, 0x48, 0x54),
            overlay: Rgba::from_rgba8(0x28, 0x36, 0x41, 0xf2),
            accent: Rgba::from_rgb8(0x73, 0xba, 0xde),
            scrim: Rgba::from_rgba8(0x0f, 0x18, 0x21, 0x94),
        },
        border: BorderTokens {
            subtle: Rgba::from_rgb8(0x39, 0x48, 0x54),
            base: Rgba::from_rgb8(0x48, 0x59, 0x66),
            accent: Rgba::from_rgb8(0x73, 0xba, 0xde),
            danger: Rgba::from_rgb8(0xe4, 0x7f, 0x84),
        },
        text: TextTokens {
            strong: Rgba::from_rgb8(0xd2, 0xde, 0xe4),
            base: Rgba::from_rgb8(0xbb, 0xc9, 0xd2),
            muted: Rgba::from_rgb8(0x90, 0xa3, 0xaf),
            accent: Rgba::from_rgb8(0x7a, 0xc0, 0xe2),
            danger: Rgba::from_rgb8(0xe4, 0x7f, 0x84),
            warning: Rgba::from_rgb8(0xdc, 0xbb, 0x7f),
            success: Rgba::from_rgb8(0x8b, 0xc5, 0x9a),
        },
        space: SpaceTokens::dark_default(),
        typography: TypeTokens::default(),
        motion: MotionTokens::dark_default(),
        transparency: TransparencyTokens::dark_default(),
        effects: SurfaceEffectsTokens {
            shadow_blur: 22.0,
            shadow_spread: -1.0,
            shadow_offset_y: 7.0,
            glow_blur: 0.0,
            glow_spread: 0.0,
            ..SurfaceEffectsTokens::dark_default()
        },
        ansi: Some(AnsiPalette::kylver_default()),
        external: external_hints("everforest", "dark", "Everforest Dark", "Everforest Dark"),
    }
}

/// High-contrast dark Kylver variant (`kylver-dark`).
#[must_use]
pub fn kylver_dark() -> SemanticTokens {
    SemanticTokens::dark_default()
}

/// Tokyo Night dark preset (`tokyo-night`).
#[must_use]
pub fn tokyo_night() -> SemanticTokens {
    SemanticTokens {
        name: "tokyo-night".to_owned(),
        is_light: false,
        base_radius: 4.0,
        roundness: 1.0,
        decoration: DEFAULT_DECORATION_ID.to_owned(),
        wallpaper: None,
        wallpaper_fit: WallpaperFit::Cover,
        surface: SurfaceTokens {
            base: Rgba::from_rgb8(0x1a, 0x1b, 0x26),
            raised: Rgba::from_rgb8(0x24, 0x28, 0x3b),
            bar: Rgba::from_rgba8(0x16, 0x16, 0x1e, 0xf8),
            elevated: Rgba::from_rgb8(0x29, 0x2e, 0x42),
            overlay: Rgba::from_rgba8(0x1f, 0x23, 0x35, 0xf2),
            accent: Rgba::from_rgb8(0x7a, 0xa2, 0xf7),
            scrim: Rgba::from_rgba8(0x0c, 0x0d, 0x14, 0x99),
        },
        border: BorderTokens {
            subtle: Rgba::from_rgb8(0x29, 0x2e, 0x42),
            base: Rgba::from_rgb8(0x3b, 0x42, 0x61),
            accent: Rgba::from_rgb8(0x7a, 0xa2, 0xf7),
            danger: Rgba::from_rgb8(0xf7, 0x76, 0x8e),
        },
        text: TextTokens {
            strong: Rgba::from_rgb8(0xc0, 0xca, 0xf5),
            base: Rgba::from_rgb8(0xa9, 0xb1, 0xd6),
            muted: Rgba::from_rgb8(0x88, 0x90, 0xb0),
            accent: Rgba::from_rgb8(0x7a, 0xa2, 0xf7),
            danger: Rgba::from_rgb8(0xf7, 0x76, 0x8e),
            warning: Rgba::from_rgb8(0xe0, 0xaf, 0x68),
            success: Rgba::from_rgb8(0x9e, 0xce, 0x6a),
        },
        space: SpaceTokens::dark_default(),
        typography: TypeTokens::default(),
        motion: MotionTokens::dark_default(),
        transparency: TransparencyTokens::dark_default(),
        effects: SurfaceEffectsTokens {
            shadow_blur: 22.0,
            shadow_spread: -1.0,
            shadow_offset_y: 7.0,
            glow_blur: 20.0,
            glow_spread: 0.0,
            ..SurfaceEffectsTokens::dark_default()
        },
        ansi: Some(AnsiPalette {
            black: Rgba::from_rgb8(0x15, 0x16, 0x1e),
            red: Rgba::from_rgb8(0xf7, 0x76, 0x8e),
            green: Rgba::from_rgb8(0x9e, 0xce, 0x6a),
            yellow: Rgba::from_rgb8(0xe0, 0xaf, 0x68),
            blue: Rgba::from_rgb8(0x7a, 0xa2, 0xf7),
            magenta: Rgba::from_rgb8(0xbb, 0x9a, 0xf7),
            cyan: Rgba::from_rgb8(0x7d, 0xcf, 0xff),
            white: Rgba::from_rgb8(0xa9, 0xb1, 0xd6),
            bright_black: Rgba::from_rgb8(0x41, 0x48, 0x68),
            bright_red: Rgba::from_rgb8(0xff, 0x89, 0x9d),
            bright_green: Rgba::from_rgb8(0xb9, 0xf2, 0x7c),
            bright_yellow: Rgba::from_rgb8(0xff, 0x9e, 0x64),
            bright_blue: Rgba::from_rgb8(0x8d, 0xb0, 0xff),
            bright_magenta: Rgba::from_rgb8(0xc7, 0xa9, 0xff),
            bright_cyan: Rgba::from_rgb8(0xa4, 0xda, 0xff),
            bright_white: Rgba::from_rgb8(0xc0, 0xca, 0xf5),
        }),
        external: external_hints("tokyonight-night", "dark", "Tokyo Night", "Tokyo Night"),
    }
}

/// Catppuccin Mocha dark preset (`catppuccin-mocha`).
#[must_use]
pub fn catppuccin_mocha() -> SemanticTokens {
    SemanticTokens {
        name: "catppuccin-mocha".to_owned(),
        is_light: false,
        base_radius: 4.0,
        roundness: 1.0,
        decoration: DEFAULT_DECORATION_ID.to_owned(),
        wallpaper: None,
        wallpaper_fit: WallpaperFit::Cover,
        surface: SurfaceTokens {
            base: Rgba::from_rgb8(0x1e, 0x1e, 0x2e),
            raised: Rgba::from_rgb8(0x26, 0x26, 0x37),
            bar: Rgba::from_rgba8(0x18, 0x18, 0x25, 0xf8),
            elevated: Rgba::from_rgb8(0x31, 0x32, 0x44),
            overlay: Rgba::from_rgba8(0x1e, 0x1e, 0x2e, 0xf2),
            accent: Rgba::from_rgb8(0x89, 0xb4, 0xfa),
            scrim: Rgba::from_rgba8(0x11, 0x11, 0x1b, 0x99),
        },
        border: BorderTokens {
            subtle: Rgba::from_rgb8(0x31, 0x32, 0x44),
            base: Rgba::from_rgb8(0x45, 0x47, 0x5a),
            accent: Rgba::from_rgb8(0x89, 0xb4, 0xfa),
            danger: Rgba::from_rgb8(0xf3, 0x8b, 0xa8),
        },
        text: TextTokens {
            strong: Rgba::from_rgb8(0xcd, 0xd6, 0xf4),
            base: Rgba::from_rgb8(0xba, 0xc2, 0xde),
            muted: Rgba::from_rgb8(0x93, 0x99, 0xb2),
            accent: Rgba::from_rgb8(0x89, 0xb4, 0xfa),
            danger: Rgba::from_rgb8(0xf3, 0x8b, 0xa8),
            warning: Rgba::from_rgb8(0xf9, 0xe2, 0xaf),
            success: Rgba::from_rgb8(0xa6, 0xe3, 0xa1),
        },
        space: SpaceTokens::dark_default(),
        typography: TypeTokens::default(),
        motion: MotionTokens::dark_default(),
        transparency: TransparencyTokens::dark_default(),
        effects: SurfaceEffectsTokens {
            shadow_blur: 22.0,
            shadow_spread: -1.0,
            shadow_offset_y: 7.0,
            glow_blur: 18.0,
            glow_spread: 0.0,
            ..SurfaceEffectsTokens::dark_default()
        },
        ansi: Some(AnsiPalette {
            black: Rgba::from_rgb8(0x45, 0x47, 0x5a),
            red: Rgba::from_rgb8(0xf3, 0x8b, 0xa8),
            green: Rgba::from_rgb8(0xa6, 0xe3, 0xa1),
            yellow: Rgba::from_rgb8(0xf9, 0xe2, 0xaf),
            blue: Rgba::from_rgb8(0x89, 0xb4, 0xfa),
            magenta: Rgba::from_rgb8(0xf5, 0xc2, 0xe7),
            cyan: Rgba::from_rgb8(0x94, 0xe2, 0xd5),
            white: Rgba::from_rgb8(0xba, 0xc2, 0xde),
            bright_black: Rgba::from_rgb8(0x58, 0x5b, 0x70),
            bright_red: Rgba::from_rgb8(0xf7, 0xa1, 0xb8),
            bright_green: Rgba::from_rgb8(0xb8, 0xeb, 0xb4),
            bright_yellow: Rgba::from_rgb8(0xfa, 0xe9, 0xc3),
            bright_blue: Rgba::from_rgb8(0xa0, 0xc4, 0xfc),
            bright_magenta: Rgba::from_rgb8(0xf8, 0xd2, 0xed),
            bright_cyan: Rgba::from_rgb8(0xa9, 0xea, 0xe0),
            bright_white: Rgba::from_rgb8(0xcd, 0xd6, 0xf4),
        }),
        external: external_hints(
            "catppuccin-mocha",
            "dark",
            "Catppuccin Mocha",
            "Catppuccin Mocha",
        ),
    }
}

/// Nord arctic dark preset (`nord`).
#[must_use]
pub fn nord() -> SemanticTokens {
    SemanticTokens {
        name: "nord".to_owned(),
        is_light: false,
        base_radius: 4.0,
        roundness: 1.0,
        decoration: DEFAULT_DECORATION_ID.to_owned(),
        wallpaper: None,
        wallpaper_fit: WallpaperFit::Cover,
        surface: SurfaceTokens {
            base: Rgba::from_rgb8(0x2e, 0x34, 0x40),
            raised: Rgba::from_rgb8(0x35, 0x3c, 0x4a),
            bar: Rgba::from_rgba8(0x29, 0x2e, 0x39, 0xf8),
            elevated: Rgba::from_rgb8(0x3b, 0x42, 0x52),
            overlay: Rgba::from_rgba8(0x2e, 0x34, 0x40, 0xf2),
            accent: Rgba::from_rgb8(0x88, 0xc0, 0xd0),
            scrim: Rgba::from_rgba8(0x1d, 0x21, 0x29, 0x94),
        },
        border: BorderTokens {
            subtle: Rgba::from_rgb8(0x3b, 0x42, 0x52),
            base: Rgba::from_rgb8(0x4c, 0x56, 0x6a),
            accent: Rgba::from_rgb8(0x88, 0xc0, 0xd0),
            danger: Rgba::from_rgb8(0xbf, 0x61, 0x6a),
        },
        text: TextTokens {
            strong: Rgba::from_rgb8(0xec, 0xef, 0xf4),
            base: Rgba::from_rgb8(0xe5, 0xe9, 0xf0),
            muted: Rgba::from_rgb8(0xa5, 0xb1, 0xc6),
            accent: Rgba::from_rgb8(0x88, 0xc0, 0xd0),
            danger: Rgba::from_rgb8(0xd0, 0x6f, 0x79),
            warning: Rgba::from_rgb8(0xeb, 0xcb, 0x8b),
            success: Rgba::from_rgb8(0xa3, 0xbe, 0x8c),
        },
        space: SpaceTokens::dark_default(),
        typography: TypeTokens::default(),
        motion: MotionTokens::dark_default(),
        transparency: TransparencyTokens::dark_default(),
        effects: SurfaceEffectsTokens {
            shadow_blur: 22.0,
            shadow_spread: -1.0,
            shadow_offset_y: 7.0,
            glow_blur: 0.0,
            glow_spread: 0.0,
            ..SurfaceEffectsTokens::dark_default()
        },
        ansi: Some(AnsiPalette {
            black: Rgba::from_rgb8(0x3b, 0x42, 0x52),
            red: Rgba::from_rgb8(0xd0, 0x6f, 0x79),
            green: Rgba::from_rgb8(0xa3, 0xbe, 0x8c),
            yellow: Rgba::from_rgb8(0xeb, 0xcb, 0x8b),
            blue: Rgba::from_rgb8(0x81, 0xa1, 0xc1),
            magenta: Rgba::from_rgb8(0xb4, 0x8e, 0xad),
            cyan: Rgba::from_rgb8(0x88, 0xc0, 0xd0),
            white: Rgba::from_rgb8(0xe5, 0xe9, 0xf0),
            bright_black: Rgba::from_rgb8(0x61, 0x6e, 0x88),
            bright_red: Rgba::from_rgb8(0xdf, 0x84, 0x8d),
            bright_green: Rgba::from_rgb8(0xb7, 0xd1, 0xa1),
            bright_yellow: Rgba::from_rgb8(0xf2, 0xd8, 0xa2),
            bright_blue: Rgba::from_rgb8(0x95, 0xb4, 0xd3),
            bright_magenta: Rgba::from_rgb8(0xc8, 0xa4, 0xc1),
            bright_cyan: Rgba::from_rgb8(0x8f, 0xbc, 0xbb),
            bright_white: Rgba::from_rgb8(0xec, 0xef, 0xf4),
        }),
        external: external_hints("nord", "dark", "Nord", "Nord"),
    }
}

/// Gruvbox Dark warm retro preset (`gruvbox-dark`).
#[must_use]
pub fn gruvbox_dark() -> SemanticTokens {
    SemanticTokens {
        name: "gruvbox-dark".to_owned(),
        is_light: false,
        base_radius: 4.0,
        roundness: 1.0,
        decoration: DEFAULT_DECORATION_ID.to_owned(),
        wallpaper: None,
        wallpaper_fit: WallpaperFit::Cover,
        surface: SurfaceTokens {
            base: Rgba::from_rgb8(0x28, 0x28, 0x28),
            raised: Rgba::from_rgb8(0x32, 0x30, 0x2f),
            bar: Rgba::from_rgba8(0x1d, 0x20, 0x21, 0xf8),
            elevated: Rgba::from_rgb8(0x3c, 0x38, 0x36),
            overlay: Rgba::from_rgba8(0x28, 0x28, 0x28, 0xf2),
            accent: Rgba::from_rgb8(0xd7, 0x99, 0x21),
            scrim: Rgba::from_rgba8(0x14, 0x16, 0x17, 0x99),
        },
        border: BorderTokens {
            subtle: Rgba::from_rgb8(0x3c, 0x38, 0x36),
            base: Rgba::from_rgb8(0x50, 0x49, 0x45),
            accent: Rgba::from_rgb8(0xfa, 0xbd, 0x2f),
            danger: Rgba::from_rgb8(0xfb, 0x49, 0x34),
        },
        text: TextTokens {
            strong: Rgba::from_rgb8(0xfb, 0xf1, 0xc7),
            base: Rgba::from_rgb8(0xeb, 0xdb, 0xb2),
            muted: Rgba::from_rgb8(0xa8, 0x99, 0x84),
            accent: Rgba::from_rgb8(0xfa, 0xbd, 0x2f),
            danger: Rgba::from_rgb8(0xfb, 0x49, 0x34),
            warning: Rgba::from_rgb8(0xfe, 0x80, 0x19),
            success: Rgba::from_rgb8(0xb8, 0xbb, 0x26),
        },
        space: SpaceTokens::dark_default(),
        typography: TypeTokens::default(),
        motion: MotionTokens::dark_default(),
        transparency: TransparencyTokens::dark_default(),
        effects: SurfaceEffectsTokens {
            shadow_blur: 24.0,
            shadow_spread: -2.0,
            shadow_offset_y: 8.0,
            glow_blur: 0.0,
            glow_spread: 0.0,
            ..SurfaceEffectsTokens::dark_default()
        },
        ansi: Some(AnsiPalette {
            black: Rgba::from_rgb8(0x1d, 0x20, 0x21),
            red: Rgba::from_rgb8(0xe0, 0x51, 0x41),
            green: Rgba::from_rgb8(0x98, 0x97, 0x1a),
            yellow: Rgba::from_rgb8(0xd7, 0x99, 0x21),
            blue: Rgba::from_rgb8(0x45, 0x85, 0x88),
            magenta: Rgba::from_rgb8(0xb1, 0x62, 0x86),
            cyan: Rgba::from_rgb8(0x68, 0x9d, 0x6a),
            white: Rgba::from_rgb8(0xeb, 0xdb, 0xb2),
            bright_black: Rgba::from_rgb8(0x92, 0x83, 0x74),
            bright_red: Rgba::from_rgb8(0xfb, 0x49, 0x34),
            bright_green: Rgba::from_rgb8(0xb8, 0xbb, 0x26),
            bright_yellow: Rgba::from_rgb8(0xfa, 0xbd, 0x2f),
            bright_blue: Rgba::from_rgb8(0x83, 0xa5, 0x98),
            bright_magenta: Rgba::from_rgb8(0xd3, 0x86, 0x9b),
            bright_cyan: Rgba::from_rgb8(0x8e, 0xc0, 0x7c),
            bright_white: Rgba::from_rgb8(0xfb, 0xf1, 0xc7),
        }),
        external: external_hints("gruvbox", "dark", "Gruvbox Dark", "Gruvbox Dark Medium"),
    }
}

/// Daylight counterpart to `kylver-dark` (`kylver-light`).
#[must_use]
pub fn kylver_light() -> SemanticTokens {
    SemanticTokens {
        name: "kylver-light".to_owned(),
        is_light: true,
        base_radius: 4.0,
        roundness: 1.0,
        decoration: DEFAULT_DECORATION_ID.to_owned(),
        wallpaper: None,
        wallpaper_fit: WallpaperFit::Cover,
        surface: SurfaceTokens {
            base: Rgba::from_rgb8(0xf4, 0xf6, 0xfa),
            raised: Rgba::from_rgb8(0xff, 0xff, 0xff),
            bar: Rgba::from_rgba8(0xee, 0xf1, 0xf7, 0xf8),
            elevated: Rgba::from_rgb8(0xe8, 0xec, 0xf4),
            overlay: Rgba::from_rgba8(0xff, 0xff, 0xff, 0xf2),
            accent: Rgba::from_rgb8(0x25, 0x63, 0xeb),
            scrim: Rgba::from_rgba8(0x0f, 0x17, 0x2a, 0x40),
        },
        border: BorderTokens {
            subtle: Rgba::from_rgb8(0xdc, 0xe2, 0xee),
            base: Rgba::from_rgb8(0xc4, 0xcd, 0xdc),
            accent: Rgba::from_rgb8(0x25, 0x63, 0xeb),
            danger: Rgba::from_rgb8(0xdc, 0x26, 0x26),
        },
        text: TextTokens {
            strong: Rgba::from_rgb8(0x11, 0x18, 0x27),
            base: Rgba::from_rgb8(0x33, 0x41, 0x55),
            muted: Rgba::from_rgb8(0x52, 0x60, 0x77),
            accent: Rgba::from_rgb8(0x1d, 0x4e, 0xd8),
            danger: Rgba::from_rgb8(0xdc, 0x26, 0x26),
            warning: Rgba::from_rgb8(0xb4, 0x53, 0x09),
            success: Rgba::from_rgb8(0x15, 0x80, 0x3d),
        },
        space: SpaceTokens::dark_default(),
        typography: TypeTokens::default(),
        motion: MotionTokens::dark_default(),
        transparency: TransparencyTokens::dark_default(),
        effects: SurfaceEffectsTokens {
            shadow_blur: 18.0,
            shadow_spread: -2.0,
            shadow_offset_y: 6.0,
            glow_blur: 0.0,
            glow_spread: 0.0,
            ..SurfaceEffectsTokens::dark_default()
        },
        ansi: Some(AnsiPalette {
            black: Rgba::from_rgb8(0xdc, 0xe2, 0xee),
            red: Rgba::from_rgb8(0xdc, 0x26, 0x26),
            green: Rgba::from_rgb8(0x15, 0x80, 0x3d),
            yellow: Rgba::from_rgb8(0xa1, 0x62, 0x07),
            blue: Rgba::from_rgb8(0x25, 0x63, 0xeb),
            magenta: Rgba::from_rgb8(0x93, 0x33, 0xea),
            cyan: Rgba::from_rgb8(0x0e, 0x74, 0x90),
            white: Rgba::from_rgb8(0x33, 0x41, 0x55),
            bright_black: Rgba::from_rgb8(0x52, 0x60, 0x77),
            bright_red: Rgba::from_rgb8(0xb9, 0x1c, 0x1c),
            bright_green: Rgba::from_rgb8(0x16, 0x65, 0x34),
            bright_yellow: Rgba::from_rgb8(0x85, 0x4d, 0x0e),
            bright_blue: Rgba::from_rgb8(0x1d, 0x4e, 0xd8),
            bright_magenta: Rgba::from_rgb8(0x7e, 0x22, 0xce),
            bright_cyan: Rgba::from_rgb8(0x15, 0x5e, 0x75),
            bright_white: Rgba::from_rgb8(0x11, 0x18, 0x27),
        }),
        external: external_hints("shine", "light", "One Light", "Default Light Modern"),
    }
}

fn external_hints(
    neovim_colorscheme: &str,
    neovim_background: &str,
    zed_theme: &str,
    vscode_theme: &str,
) -> BTreeMap<String, BTreeMap<String, String>> {
    BTreeMap::from([
        (
            "neovim".to_owned(),
            BTreeMap::from([
                ("colorscheme".to_owned(), neovim_colorscheme.to_owned()),
                ("background".to_owned(), neovim_background.to_owned()),
            ]),
        ),
        (
            "zed".to_owned(),
            BTreeMap::from([("theme".to_owned(), zed_theme.to_owned())]),
        ),
        (
            "vscode".to_owned(),
            BTreeMap::from([("theme".to_owned(), vscode_theme.to_owned())]),
        ),
    ])
}
