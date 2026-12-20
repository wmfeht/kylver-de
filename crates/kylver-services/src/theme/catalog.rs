// SPDX-License-Identifier: MIT

//! Theme catalog presentation, ownership and palette derivation.

use super::*;

fn display_name_for_theme(slug: &str, token_name: &str) -> String {
    let trimmed = token_name.trim();
    if trimmed.is_empty() || trimmed == slug {
        format_theme_display_name(slug)
    } else {
        trimmed.to_owned()
    }
}

fn path_is_inside_dir(path: &Path, dir: &Path) -> bool {
    let Ok(canon_dir) = std::fs::canonicalize(dir) else {
        return false;
    };
    let Ok(canon_path) = std::fs::canonicalize(path) else {
        return false;
    };
    canon_path.starts_with(&canon_dir) && canon_path != canon_dir
}

impl ThemePaletteSummary {
    /// Derives a complete 15-color [`ThemePaletteSummary`] from resolved [`SemanticTokens`].
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        let base = tokens.surface.base;
        let black = Rgba::from_rgb8(0, 0, 0);

        let dark_bg = if !tokens.is_light && tokens.surface.bar.luminance() < base.luminance() {
            tokens.surface.bar
        } else {
            base.blend(black, if tokens.is_light { 0.08 } else { 0.18 })
        };
        let darker_bg = base.blend(black, if tokens.is_light { 0.16 } else { 0.34 });
        let lighter_bg = if tokens.is_light {
            tokens.surface.raised
        } else {
            tokens.surface.elevated
        };

        let selection = base.blend(tokens.surface.accent, 0.28);
        let red = tokens.text.danger;
        let yellow = tokens.text.warning;
        let orange = red.blend(yellow, 0.55);
        let green = tokens.text.success;
        let blue = tokens.text.accent;
        let cyan = blue.blend(green, 0.45);
        let magenta = blue.blend(red, 0.48);

        Self {
            background: base.to_hex_rgb(),
            dark_background: dark_bg.to_hex_rgb(),
            darker_background: darker_bg.to_hex_rgb(),
            lighter_background: lighter_bg.to_hex_rgb(),
            foreground: tokens.text.strong.to_hex_rgb(),
            accent: tokens.surface.accent.to_hex_rgb(),
            selection: selection.to_hex_rgb(),
            muted: tokens.text.muted.to_hex_rgb(),
            red: red.to_hex_rgb(),
            orange: orange.to_hex_rgb(),
            yellow: yellow.to_hex_rgb(),
            green: green.to_hex_rgb(),
            cyan: cyan.to_hex_rgb(),
            blue: blue.to_hex_rgb(),
            magenta: magenta.to_hex_rgb(),
        }
    }
}

impl From<&SemanticTokens> for ThemePaletteSummary {
    fn from(tokens: &SemanticTokens) -> Self {
        Self::from_tokens(tokens)
    }
}

impl ThemeService {
    /// Returns all available themes (bundled presets, system themes, and custom user themes)
    /// paired with their derived 15-color [`ThemePaletteSummary`].
    #[must_use]
    pub fn available_theme_palettes(&self) -> Vec<(String, ThemePaletteSummary)> {
        self.store
            .available_theme_catalog()
            .into_iter()
            .map(|info| (info.slug, ThemePaletteSummary::from_tokens(&info.tokens)))
            .collect()
    }

    /// Lists all available themes enriched with 15-color palette summaries, user/stock/deletable
    /// ownership flags, active status (reflecting the committed persisted theme), and
    /// theme-matched wallpaper metadata.
    #[must_use]
    pub fn list_theme_entries(&self) -> Vec<ThemeCatalogEntry> {
        self.list_theme_entries_with_thumbnails(None)
    }

    /// Lists all available themes enriched with 15-color palette summaries, ownership/deletable
    /// flags, theme-matched wallpaper metadata, and optional cached thumbnail lookups.
    #[must_use]
    pub fn list_theme_entries_with_thumbnails(
        &self,
        thumbnails: Option<&ThumbnailManager>,
    ) -> Vec<ThemeCatalogEntry> {
        let committed_slug = self.committed_snapshot().active_preset;
        let preview_slug = self.preview_slug();
        let user_dir = self.user_themes_dir();
        let stock_file_slugs = self.stock_file_slugs();

        self.store
            .available_theme_catalog()
            .into_iter()
            .map(|info| {
                let is_user = match (info.path.as_deref(), user_dir.as_deref()) {
                    (Some(path), Some(dir)) => path_is_inside_dir(path, dir),
                    _ => false,
                };
                let is_regular_user_file = info.path.as_deref().is_some_and(|p| {
                    std::fs::symlink_metadata(p).is_ok_and(|meta| meta.file_type().is_file())
                });
                let is_stock = BUNDLED_PRESET_NAMES.contains(&info.slug.as_str())
                    || stock_file_slugs.contains(&info.slug);
                let is_active = info.slug == committed_slug;
                let is_previewed = preview_slug.as_deref() == Some(info.slug.as_str());
                let deletable = is_user
                    && is_regular_user_file
                    && validate_theme_slug(&info.slug).is_ok()
                    && !is_stock
                    && !is_active
                    && !is_previewed;

                let dir = info
                    .path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let name = display_name_for_theme(&info.slug, &info.tokens.name);
                let is_light = info.tokens.is_light;
                let palette = ThemePaletteSummary::from_tokens(&info.tokens);

                let wallpapers = self.theme_matched_wallpaper_paths(&info);
                let background_count = wallpapers.len();
                let first_wallpaper = wallpapers.first();
                let preview_path = first_wallpaper.map(|p| p.to_string_lossy().into_owned());
                let preview_file_size =
                    first_wallpaper.and_then(|p| std::fs::metadata(p).ok().map(|m| m.len()));
                let thumbnail_path = first_wallpaper.and_then(|p| {
                    thumbnails
                        .and_then(|mgr| mgr.cached_path_for(p))
                        .map(|cached| cached.to_string_lossy().into_owned())
                });

                ThemeCatalogEntry {
                    slug: info.slug,
                    name,
                    dir,
                    is_user,
                    is_stock,
                    deletable,
                    is_active,
                    is_light,
                    preview_path,
                    preview_file_size,
                    thumbnail_path,
                    background_count,
                    palette,
                }
            })
            .collect()
    }

    fn stock_file_slugs(&self) -> HashSet<String> {
        kylver_tokens::discover_themes_in_dirs(&self.non_user_themes_dirs())
            .into_iter()
            .map(|(slug, _)| slug)
            .collect()
    }

    /// Returns metadata describing the currently active persisted theme (independent of any
    /// transient live preview).
    #[must_use]
    pub fn current_theme_info(&self) -> ThemeCurrentInfo {
        let committed = self.committed_snapshot();
        let name = display_name_for_theme(&committed.active_preset, &committed.tokens.name);
        let background = committed
            .tokens
            .wallpaper
            .filter(|bg| !bg.trim().is_empty());
        ThemeCurrentInfo {
            slug: committed.active_preset,
            name,
            is_light: committed.tokens.is_light,
            background,
        }
    }
}
