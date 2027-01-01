// SPDX-License-Identifier: MIT

pub mod ansi;
pub mod app_shortcuts;
pub mod audio;
pub mod color;
pub mod companion;
pub mod error;
pub mod gpu;
pub mod hdr;
pub mod input;
pub mod loader;
pub mod monitor;
pub mod paths;
pub mod presets;
pub mod rules;
pub mod shell_process_config;
pub mod tokens;
pub mod tone;
pub mod updates;
pub mod wallpaper;
pub mod wallpaper_hdr;
pub mod window_styles;

pub use ansi::AnsiPalette;
pub use app_shortcuts::{
    APP_SHORTCUTS_FILENAME, AppShortcutsConfig, AppShortcutsEntry, SavedAppShortcut,
    user_app_shortcuts_path, user_app_shortcuts_path_with_env,
};
pub use audio::SystemBellMode;
pub use color::{LIGHT_LUMINANCE_THRESHOLD, Rgba};
pub use companion::resolve_companion_binary_with;
pub use error::TokenError;
pub use gpu::{
    DEFAULT_DORMANT_TEARDOWN_DELAY_MS, DEFAULT_PRIMARY_GPU, GpuConfig, SecondaryCopyMode,
};
pub use hdr::*;
pub use input::{
    AccelProfile, ClickMethod, CursorConfig, CursorConfigOverride, DEFAULT_ACCEL_SPEED,
    DEFAULT_CURSOR_SIZE, DEFAULT_OVERVIEW_SWIPE_FINGERS, DEFAULT_RELEASE_CHORD,
    DEFAULT_REPEAT_DELAY_MS, DEFAULT_REPEAT_RATE, DEFAULT_SCROLL_FACTOR,
    DEFAULT_WORKSPACE_SWIPE_FINGERS, DeviceOverrideConfig, GesturesConfig, GesturesConfigOverride,
    InputConfig, InputConfigOverride, InputConfigSnapshot, InputConfigStore, KeyboardConfig,
    KeyboardConfigOverride, MAX_ACCEL_SPEED, MAX_CURSOR_SIZE, MAX_REPEAT_DELAY_MS, MAX_REPEAT_RATE,
    MAX_SCROLL_FACTOR, MIN_ACCEL_SPEED, MIN_CURSOR_SIZE, MIN_REPEAT_DELAY_MS, MIN_REPEAT_RATE,
    MIN_SCROLL_FACTOR, PointerConfig, PointerConfigOverride, ReleaseChord, ReleaseModifiers,
    SYSTEM_INPUT_PATH, ScrollMethod, ShortcutsConfig, ShortcutsConfigOverride, TapButtonMap,
    TouchpadConfig, TouchpadConfigOverride, canonicalize_release_key_name, device_pattern_matches,
    user_input_path, user_input_path_with_env,
};
pub use loader::{
    AnsiOverride, BorderOverride, MotionOverride, SYSTEM_THEME_PATH, SYSTEM_THEMES_DIR,
    SpaceOverride, SurfaceEffectsOverride, SurfaceOverride, TextOverride, ThemeCatalogInfo,
    ThemeLayerPaths, ThemeLayerWarning, ThemeOverride, ThemeSnapshot, ThemeStore,
    TransparencyOverride, TypeOverride, available_theme_catalog_in_dirs,
    available_theme_names_in_dirs, default_themes_dirs, discover_themes_in_dirs,
    load_merged_from_layer_paths, load_merged_from_layer_paths_with_warnings,
    load_merged_from_paths, load_merged_from_paths_with_dirs, load_merged_from_paths_with_state,
    normalize_theme_slug, resolve_stock_theme_in_dirs, resolve_theme_default,
    resolve_theme_in_dirs, themes_dirs_for_paths, tokens_to_full_override, user_theme_path,
    user_themes_dir,
};
pub use monitor::{
    EdidIdentifier, MonitorIdentity, MonitorKey, MonitorSelector, NormalizedRect,
    WorkspaceSwitchingMode,
};
pub use paths::{
    DEFAULT_XDG_CONFIG_DIRS, DEFAULT_XDG_DATA_DIRS, RULES_DIR_ENV_VAR, SYNC_DIR_ENV_VAR,
    SYSTEM_DATA_SUBDIR, SYSTEM_RULES_DIR, SYSTEM_SYNC_DIR, XdgEnv, default_rules_dirs,
    default_rules_dirs_with_env, default_sync_dirs, default_sync_dirs_with_env, kylver_data_dirs,
    kylver_data_file_candidates, kylver_layered_asset_dirs, user_rules_dir, user_sync_dir,
};
pub use presets::{
    BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, LEGACY_DEFAULT_PRESET_NAME, bundled_preset_names,
    bundled_presets, canonical_stock_slug, catppuccin_mocha, everfjord, everforest, gruvbox_dark,
    kylver, kylver_dark, kylver_light, nord, osaka_jade, preset_by_name,
    starting_wallpaper_filename, tokyo_night,
};
pub use rules::{
    HdrRuleSection, PlacementRuleSection, RuleLoadError, RuleMeta, RuleMutationKind,
    RuleMutationOutcome, RulePersistError, RuleSourceLayer, TransparencyMode,
    TransparencyRuleSection, TransparencyRuleUpsert, WindowRule, WindowRuleConfig, WindowRuleMatch,
    WindowRuleStore, clear_transparency_rule, discover_rules_in_dirs, has_any_domain_section,
    rule_file_path, sanitize_rule_id, suppress_rule, upsert_transparency_rule,
};
pub use shell_process_config::{
    KYLVER_CONFIG_FILENAME, LockProcessConfig, LockerCommandConfig, NO_SHELL_ENV_VAR,
    SHELL_CONFIG_FILENAME, SYSTEM_SHELL_CONFIG_PATH, ShellDisableReason, ShellProcessConfig,
    canonical_kylver_config_path, default_shell_process_config_paths, parse_no_shell_env,
    resolve_shell_enabled, shell_process_config_paths_for,
};
pub use tokens::{
    BorderTokens, DEFAULT_DECORATION_ID, DEFAULT_WINDOW_INNER_GAP, DEFAULT_WINDOW_OUTER_GAP,
    DEFAULT_WORKSPACE_SLIDE_GAP, MAX_ROUNDNESS, MAX_WINDOW_GAP, MAX_WORKSPACE_SLIDE_GAP,
    MIN_ROUNDNESS, MotionTokens, SemanticTokens, SpaceTokens, SurfaceEffectsTokens, SurfaceTokens,
    TextTokens, TransparencyTokens, TypeTokens, clamp_roundness,
};
pub use tone::{Oklab, ThemeTone, ensure_contrast, oklab_to_srgb, srgb_to_oklab};
pub use updates::{
    AvailableReleaseInfo, BuildInfo, BuildKind, Channel, DetectionReport, ExecutableInfo,
    INSTALL_SOURCE_MARKER_REL_PATH, INSTALLER_STATE_PATH, InstallProvider, InstallSource,
    InstallerState, ManagedInstall, SOURCE_COMMIT_REL_PATH, UpdateCheckCache, UpdateCheckStatus,
    UpdateNetworkError, UpdateSnapshot, UpdateState, UpdatesConfig, Version,
};
pub use wallpaper::{
    OutputWallpaperEntry, SUPPORTED_WALLPAPER_EXTENSIONS, SYSTEM_WALLPAPERS_DIR, SpanSlice,
    ThemeWallpaperSelection, WallpaperEntry, WallpaperFit, WallpaperImage, WallpaperMode,
    WallpaperState, compute_span_slice_from_crop, default_wallpaper_dirs,
    discover_wallpapers_in_dirs, format_wallpaper_label, is_readable_wallpaper_file,
    is_supported_wallpaper_path, normalized_to_pixel_rect, pictures_wallpapers_dir,
    resolve_theme_wallpaper_fallback, theme_wallpaper_lookup_slugs, user_wallpaper_state_path,
    user_wallpapers_dir,
};
pub use wallpaper_hdr::{
    AvifColorMetadata, is_avif_header, is_hdr_image_bytes, is_hdr_wallpaper_path,
    parse_avif_color_metadata,
};
pub use window_styles::{
    BAR_BG_COLOR_TOKENS, BorderEdges, BorderEffect, BorderPlacement, BorderStyleConfig,
    BorderStyleOverride, GlowLayerConfig, GlowLayerOverride, GlowPlacement, GlowStyleConfig,
    GlowStyleOverride, ResolvedBorderStyle, ResolvedGlowLayer, ResolvedShadowLayer,
    ResolvedStyleColor, ResolvedWindowStyle, ShadowLayerConfig, ShadowLayerOverride,
    ShadowStyleConfig, ShadowStyleOverride, StyleColorGroup, StyleColorRef, StyleColorTokenEntry,
    WINDOW_STYLE_COLOR_TOKENS, WindowStateStyleConfig, WindowStateStyleOverride,
    WindowStyleDefaults, WindowStyleField, WindowStyleState, WindowStylesOverride,
    WindowStylesTokens, resolve_bar_background_color, resolve_style_color, resolve_token_color,
    resolve_window_style, resolve_window_style_with_defaults, token_display_label,
};

#[cfg(test)]
mod tests {
    use super::*;

    mod catalog;
    mod colors;
    mod effects;
    mod external;
    mod geometry;
    mod layers;
    mod persistence;
    mod precision;
    mod stock_themes;

    fn assert_enabled_shadow(explicit: &SurfaceEffectsTokens) {
        assert_eq!(explicit.shadow_enabled, Some(true));
        assert!(explicit.bar_shadow);
    }

    fn assert_custom_borders(explicit: &SurfaceEffectsTokens) {
        assert!(!explicit.panel_border);
        assert!(!explicit.bar_border);
        assert_decoration_inheritance(explicit);
    }

    fn assert_decoration_inheritance(explicit: &SurfaceEffectsTokens) {
        assert!(explicit.bar_decoration_effects);
        assert!(explicit.shell_inherit_decorations);
    }
}
