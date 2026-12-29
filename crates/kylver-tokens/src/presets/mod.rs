// SPDX-License-Identifier: MIT

mod palettes;
mod window_styles;

use std::collections::BTreeMap;

use crate::ansi::AnsiPalette;
use crate::tokens::{
    BorderTokens, DEFAULT_DECORATION_ID, MotionTokens, SemanticTokens, SpaceTokens,
    SurfaceEffectsTokens, SurfaceTokens, TextTokens, TransparencyTokens, TypeTokens,
};
use crate::wallpaper::WallpaperFit;
use crate::window_styles::{WindowStyleDefaults, WindowStylesTokens};

pub const DEFAULT_PRESET_NAME: &str = "everfjord";
pub const LEGACY_DEFAULT_PRESET_NAME: &str = "kylver";

pub const BUNDLED_PRESET_NAMES: &[&str] = &[
    "everfjord",
    "everforest",
    "tokyo-night",
    "kylver-dark",
    "catppuccin-mocha",
    "nord",
    "gruvbox-dark",
    "kylver-light",
    "osaka-jade",
];

#[must_use]
pub const fn bundled_preset_names() -> &'static [&'static str] {
    BUNDLED_PRESET_NAMES
}

#[must_use]
pub fn canonical_stock_slug(raw: &str) -> String {
    let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
    if normalized == LEGACY_DEFAULT_PRESET_NAME {
        DEFAULT_PRESET_NAME.to_owned()
    } else {
        normalized
    }
}

#[must_use]
pub fn starting_wallpaper_filename(theme_slug: &str) -> Option<&'static str> {
    match canonical_stock_slug(theme_slug).as_str() {
        "everfjord" => Some("01-fjord-in-fog-c4sHywSrPes.webp"),
        "everforest" => Some("02-ember-moss-NI437pgc5VE.webp"),
        "tokyo-night" => Some("02-electric-alley-5-GNa303REg.webp"),
        "kylver-dark" => Some("02-midnight-passage-8Gl7Ew-q6D8.webp"),
        "catppuccin-mocha" => Some("03-mauve-twilight-xUFQ8iKcY-o.webp"),
        "nord" => Some("03-polar-stillness-UZOpP-YHe9Q.webp"),
        "gruvbox-dark" => Some("01-amber-canyon--RlktmDy3Ec.webp"),
        "kylver-light" => Some("01-soft-aperture-SSXHF6LNkvc.webp"),
        "osaka-jade" => Some("01-mossbound-steps-A5GmtHW3O9k.webp"),
        _ => None,
    }
}

#[must_use]
pub fn bundled_presets() -> Vec<SemanticTokens> {
    vec![
        everfjord(),
        everforest(),
        tokyo_night(),
        kylver_dark(),
        catppuccin_mocha(),
        nord(),
        gruvbox_dark(),
        kylver_light(),
        osaka_jade(),
    ]
}

#[must_use]
pub fn preset_by_name(name: &str) -> Option<SemanticTokens> {
    match canonical_stock_slug(name).as_str() {
        "everfjord" => Some(everfjord()),
        "everforest" => Some(everforest()),
        "tokyo-night" => Some(tokyo_night()),
        "kylver-dark" => Some(kylver_dark()),
        "catppuccin-mocha" => Some(catppuccin_mocha()),
        "nord" => Some(nord()),
        "gruvbox-dark" => Some(gruvbox_dark()),
        "kylver-light" => Some(kylver_light()),
        "osaka-jade" => Some(osaka_jade()),
        _ => None,
    }
}

pub(super) struct Preset {
    pub(super) name: &'static str,
    pub(super) is_light: bool,
    pub(super) base_radius: f32,
    pub(super) roundness: f32,
    pub(super) surface: SurfaceTokens,
    pub(super) border: BorderTokens,
    pub(super) text: TextTokens,
    pub(super) sans_font: &'static str,
    pub(super) mono_font: &'static str,
    pub(super) transparency: TransparencyTokens,
    pub(super) effects: SurfaceEffectsTokens,
    pub(super) ansi: AnsiPalette,
}

impl Preset {
    fn tokens(
        self,
        window_styles_defaults: WindowStyleDefaults,
        external: BTreeMap<String, BTreeMap<String, String>>,
    ) -> SemanticTokens {
        SemanticTokens {
            name: self.name.to_owned(),
            is_light: self.is_light,
            base_radius: self.base_radius,
            roundness: self.roundness,
            decoration: DEFAULT_DECORATION_ID.to_owned(),
            wallpaper: None,
            wallpaper_fit: WallpaperFit::Cover,
            surface: self.surface,
            border: self.border,
            text: self.text,
            space: SpaceTokens::dark_default(),
            typography: TypeTokens {
                sans: self.sans_font.to_owned(),
                mono: self.mono_font.to_owned(),
                base_size: TypeTokens::default().base_size,
            },
            motion: MotionTokens::dark_default(),
            transparency: self.transparency,
            effects: self.effects,
            window_styles: WindowStylesTokens {
                defaults: window_styles_defaults,
                overrides: Default::default(),
            },
            bar_background_color: None,
            origin_stock: None,
            cloned_from: None,
            ansi: Some(self.ansi),
            external,
        }
    }
}

#[must_use]
pub fn everfjord() -> SemanticTokens {
    palettes::EVERFJORD.tokens(
        window_styles::everfjord(),
        external_hints("everforest", "dark", "Everforest Dark", "Everforest Dark"),
    )
}

#[must_use]
pub fn kylver() -> SemanticTokens {
    everfjord()
}

#[must_use]
pub fn everforest() -> SemanticTokens {
    palettes::EVERFOREST.tokens(
        window_styles::everforest(),
        external_hints("everforest", "dark", "Everforest Dark", "Everforest Dark"),
    )
}

#[must_use]
pub fn tokyo_night() -> SemanticTokens {
    palettes::TOKYO_NIGHT.tokens(
        window_styles::tokyo_night(),
        external_hints("tokyonight-night", "dark", "Tokyo Night", "Tokyo Night"),
    )
}

#[must_use]
pub fn kylver_dark() -> SemanticTokens {
    palettes::KYLVER_DARK.tokens(
        window_styles::kylver_dark(),
        external_hints("habamax", "dark", "One Dark", "Default Dark Modern"),
    )
}

#[must_use]
pub fn catppuccin_mocha() -> SemanticTokens {
    palettes::CATPPUCCIN_MOCHA.tokens(
        window_styles::catppuccin_mocha(),
        external_hints(
            "catppuccin-mocha",
            "dark",
            "Catppuccin Mocha",
            "Catppuccin Mocha",
        ),
    )
}

#[must_use]
pub fn nord() -> SemanticTokens {
    palettes::NORD.tokens(
        window_styles::nord(),
        external_hints("nord", "dark", "Nord", "Nord"),
    )
}

#[must_use]
pub fn gruvbox_dark() -> SemanticTokens {
    palettes::GRUVBOX_DARK.tokens(
        window_styles::gruvbox_dark(),
        external_hints("gruvbox", "dark", "Gruvbox Dark", "Gruvbox Dark Medium"),
    )
}

#[must_use]
pub fn kylver_light() -> SemanticTokens {
    palettes::KYLVER_LIGHT.tokens(
        window_styles::kylver_light(),
        external_hints("shine", "light", "One Light", "Default Light Modern"),
    )
}

#[must_use]
pub fn osaka_jade() -> SemanticTokens {
    palettes::OSAKA_JADE.tokens(
        window_styles::osaka_jade(),
        external_hints("bamboo", "dark", "Everforest Dark", "Ocean Green: Dark"),
    )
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
