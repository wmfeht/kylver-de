// SPDX-License-Identifier: MIT

use kylver_tokens::{
    MotionOverride, SpaceOverride, SurfaceEffectsOverride, ThemeOverride, ThemeTone,
    TransparencyOverride, TransparencyTokens, TypeOverride, WallpaperFit, WallpaperMode,
};
use rune::Tx;

use super::SettingsState;
use crate::host::ConfigFileKind;

impl SettingsState {
    /// Remembers the shell and Settings variant for the active preset.
    pub fn set_theme_variant(&mut self, tone: ThemeTone) {
        if !self.guard_config_write(ConfigFileKind::Shell) {
            return;
        }
        let slug = &self.theme_snapshot.active_preset;
        self.record_host_result(self.host.save_theme_variant(slug, tone), None);
        self.shell_config = self.host.shell_config();
        self.config_health = self.host.config_health();
        self.rebuild_look();
    }

    /// Switches active theme preset and rebuilds [`Self::look`] immediately.
    pub fn set_theme_preset(&mut self, slug: &str, tx: &mut Tx) {
        let prev_families = self.look.families.clone();
        self.record_host_result(self.host.set_theme_preset(slug), None);
        self.refresh_from_host();
        if self.look.families != prev_families {
            self.sync_font_families(tx);
            self.pending_font_sync = false;
        }
    }

    /// Applies a sparse [`ThemeOverride`] patch and rebuilds [`Self::look`] immediately.
    pub fn patch_theme(&mut self, patch: ThemeOverride) {
        self.record_host_result(self.host.patch_theme(&patch), None);
        self.refresh_from_host();
    }

    /// Applies a sparse [`ThemeOverride`] patch and syncs Rune font families when changed.
    pub fn patch_theme_tx(&mut self, patch: ThemeOverride, tx: &mut Tx) {
        let prev_families = self.look.families.clone();
        self.record_host_result(self.host.patch_theme(&patch), None);
        self.refresh_from_host();
        if self.look.families != prev_families {
            self.sync_font_families(tx);
            self.pending_font_sync = false;
        }
    }

    /// Updates proportional UI font (`typography.sans`) and applies live to Rune.
    pub fn set_sans_font(&mut self, family: String, tx: &mut Tx) {
        self.patch_fonts(
            TypeOverride {
                sans: Some(family),
                ..TypeOverride::default()
            },
            tx,
        );
    }

    /// Updates monospace font (`typography.mono`) and applies live to Rune.
    pub fn set_mono_font(&mut self, family: String, tx: &mut Tx) {
        self.patch_fonts(
            TypeOverride {
                mono: Some(family),
                ..TypeOverride::default()
            },
            tx,
        );
    }

    fn patch_fonts(&mut self, typography: TypeOverride, tx: &mut Tx) {
        self.patch_theme_tx(
            ThemeOverride {
                typography: Some(typography),
                ..ThemeOverride::default()
            },
            tx,
        );
    }

    /// Updates `typography.base_size` (`9..=20` px).
    pub fn set_base_font_size(&mut self, px: f32) {
        self.patch_theme(ThemeOverride {
            typography: Some(TypeOverride {
                base_size: Some(px.clamp(8.0, 28.0)),
                ..TypeOverride::default()
            }),
            ..ThemeOverride::default()
        });
    }

    /// Toggles transparency effects on or off cleanly while preserving saved values.
    pub fn set_transparency_enabled(&mut self, enabled: bool) {
        let t = &self.theme_snapshot.tokens.transparency;
        let has_active_value =
            t.surface_opacity < 0.999 || t.raised_opacity < 0.999 || t.frosted_glass;
        let transparency = if enabled && !has_active_value {
            let defaults = TransparencyTokens::dark_default();
            TransparencyOverride {
                enabled: Some(true),
                surface_opacity: Some(defaults.surface_opacity),
                raised_opacity: Some(defaults.raised_opacity),
                frosted_glass: Some(defaults.frosted_glass),
                ..TransparencyOverride::default()
            }
        } else {
            TransparencyOverride {
                enabled: Some(enabled),
                ..TransparencyOverride::default()
            }
        };
        self.patch_transparency(transparency);
    }

    /// Updates `[effects]` overrides atomically.
    pub fn patch_effects(&mut self, effects: SurfaceEffectsOverride) {
        self.patch_theme(ThemeOverride {
            effects: Some(effects),
            ..ThemeOverride::default()
        });
    }

    /// Updates `[transparency]` overrides atomically.
    pub fn patch_transparency(&mut self, transparency: TransparencyOverride) {
        self.patch_theme(ThemeOverride {
            transparency: Some(transparency),
            ..ThemeOverride::default()
        });
    }

    /// Updates `[motion]` overrides atomically.
    pub fn patch_motion(&mut self, motion: MotionOverride) {
        self.patch_theme(ThemeOverride {
            motion: Some(motion),
            ..ThemeOverride::default()
        });
    }

    /// Updates `[space]` overrides atomically.
    pub fn patch_space(&mut self, space: SpaceOverride) {
        self.patch_theme(ThemeOverride {
            space: Some(space),
            ..ThemeOverride::default()
        });
    }

    /// Clears sparse user theme overrides while keeping the active preset.
    pub fn reset_theme_overrides(&mut self, tx: &mut Tx) {
        let prev_families = self.look.families.clone();
        self.record_host_result(
            self.host.reset_theme_overrides(),
            Some("Reset theme overrides to preset defaults".to_owned()),
        );
        self.refresh_from_host();
        if self.look.families != prev_families {
            self.sync_font_families(tx);
            self.pending_font_sync = false;
        }
    }

    /// Updates wallpaper scaling fit mode for the active mode and selected output target.
    pub fn set_wallpaper_fit(&mut self, fit: WallpaperFit) {
        let mode = self.theme_snapshot.wallpaper_config.mode;
        let target = self.wallpaper_target_output.clone();
        self.record_host_result(
            self.host.set_wallpaper_fit(mode, target.as_deref(), fit),
            None,
        );
        self.refresh_from_host();
    }

    pub fn customize_wallpaper_output(&mut self) {
        if self.theme_snapshot.wallpaper_config.mode != WallpaperMode::PerMonitor {
            return;
        }
        let Some(output) = self.wallpaper_target_output.clone() else {
            return;
        };
        let fit = crate::pages::appearance::active_wallpaper_fit(self, &self.theme_snapshot.tokens);
        self.record_host_result(
            self.host
                .set_wallpaper_fit(WallpaperMode::PerMonitor, Some(&output), fit),
            Some(format!("Customized wallpaper fit for {output}")),
        );
        self.refresh_from_host();
    }

    pub fn set_wallpaper_mode(&mut self, mode: WallpaperMode) {
        self.record_host_result(self.host.set_wallpaper_mode(mode), None);
        self.refresh_from_host();
    }

    pub fn set_wallpaper_target_output(&mut self, output: Option<String>) {
        self.wallpaper_target_output = output;
        self.refresh_wallpaper_hdr_cache();
    }

    pub(crate) fn refresh_wallpaper_hdr_cache(&mut self) {
        let next_path =
            crate::pages::appearance::active_wallpaper_path(self, &self.theme_snapshot.tokens)
                .map(str::to_owned);
        if self.wallpaper_hdr_cache.0 == next_path {
            return;
        }
        let is_hdr = next_path
            .as_deref()
            .is_some_and(|p| kylver_tokens::is_hdr_wallpaper_path(std::path::Path::new(p)));
        self.wallpaper_hdr_cache = (next_path, is_hdr);
    }

    pub(crate) fn is_cached_wallpaper_hdr(&self, path: &str) -> bool {
        self.wallpaper_hdr_cache.0.as_deref() == Some(path) && self.wallpaper_hdr_cache.1
    }

    /// Clears the active theme's wallpaper (or the selected output's override in per-monitor mode).
    pub fn clear_wallpaper(&mut self) {
        let mode = self.theme_snapshot.wallpaper_config.mode;
        if mode == WallpaperMode::PerMonitor
            && let Some(output) = self.wallpaper_target_output.clone()
        {
            self.record_host_result(
                self.host.clear_output_wallpaper(&output),
                Some(format!("Reverted {output} to default wallpaper")),
            );
        } else {
            self.record_host_result(
                self.host.clear_wallpaper(),
                Some("Cleared desktop wallpaper".to_owned()),
            );
        }
        self.refresh_from_host();
    }

    /// Opens the interactive shell wallpaper picker modal.
    pub fn open_wallpaper_picker(&mut self) {
        self.record_host_result(self.host.open_wallpaper_picker(), None);
    }

    /// Switches active window decoration pack.
    pub fn set_decoration(&mut self, id: &str) {
        self.record_host_result(self.host.set_decoration(id), None);
        self.refresh_from_host();
    }
}
