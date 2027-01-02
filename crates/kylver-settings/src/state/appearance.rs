// SPDX-License-Identifier: MIT

use kylver_tokens::{
    MotionOverride, SpaceOverride, SurfaceEffectsOverride, ThemeOverride, ThemeTone,
    TransparencyOverride, TransparencyTokens, TypeOverride, WallpaperFit, WallpaperMode,
};
use rune::Tx;

use super::SettingsState;
use crate::host::ConfigFileKind;

#[derive(Clone, Debug, Default)]
pub struct WallpaperUiState {
    pub target_output: Option<String>,
    pub hdr_cache: (Option<String>, bool),
}

impl SettingsState {
    pub fn set_theme_variant(&mut self, tone: ThemeTone) {
        if !self.guard_config_write(ConfigFileKind::Shell) {
            return;
        }
        let slug = &self.theme_snapshot.active_preset;
        self.record_host_result(self.host.save_theme_variant(slug, tone), None);
        self.shell_config = self.host.shell_config();
        self.config_health = self.host.config_health();
        self.refresh_sync();
        self.rebuild_look();
    }

    pub fn set_theme_preset(&mut self, slug: &str, tx: &mut Tx) {
        self.clear_slider_holds();
        let slug = slug.to_owned();
        self.apply_theme_mutation_tx(tx, None, move |host| host.set_theme_preset(&slug));
    }

    pub fn patch_theme(&mut self, patch: ThemeOverride) {
        self.record_host_result(self.host.patch_theme(&patch), None);
        self.refresh_from_host();
    }

    pub fn patch_theme_tx(&mut self, patch: ThemeOverride, tx: &mut Tx) {
        self.apply_theme_mutation_tx(tx, None, move |host| host.patch_theme(&patch));
    }

    pub fn set_sans_font(&mut self, family: String, tx: &mut Tx) {
        self.patch_fonts(
            TypeOverride {
                sans: Some(family),
                ..TypeOverride::default()
            },
            tx,
        );
    }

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

    pub fn set_base_font_size(&mut self, px: f32) {
        self.patch_theme(ThemeOverride {
            typography: Some(TypeOverride {
                base_size: Some(px.clamp(8.0, 28.0)),
                ..TypeOverride::default()
            }),
            ..ThemeOverride::default()
        });
    }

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

    pub fn patch_effects(&mut self, effects: SurfaceEffectsOverride) {
        self.patch_theme(ThemeOverride {
            effects: Some(effects),
            ..ThemeOverride::default()
        });
    }

    pub fn patch_transparency(&mut self, transparency: TransparencyOverride) {
        self.patch_theme(ThemeOverride {
            transparency: Some(transparency),
            ..ThemeOverride::default()
        });
    }

    pub fn patch_motion(&mut self, motion: MotionOverride) {
        self.patch_theme(ThemeOverride {
            motion: Some(motion),
            ..ThemeOverride::default()
        });
    }

    pub fn patch_space(&mut self, space: SpaceOverride) {
        self.patch_theme(ThemeOverride {
            space: Some(space),
            ..ThemeOverride::default()
        });
    }

    pub fn reset_theme_overrides(&mut self, tx: &mut Tx) {
        self.clear_slider_holds();
        self.apply_theme_mutation_tx(
            tx,
            Some("Reset theme overrides to preset defaults".to_owned()),
            |host| host.reset_theme_overrides(),
        );
    }

    fn apply_theme_mutation_tx(
        &mut self,
        tx: &mut Tx,
        banner: Option<String>,
        mutate: impl FnOnce(&dyn crate::host::KylverSettingsHost) -> Result<(), String>,
    ) {
        let prev_families = self.look.families.clone();
        let result = mutate(self.host.as_ref());
        self.record_host_result(result, banner);
        self.refresh_from_host();
        if self.look.families != prev_families {
            self.sync_font_families(tx);
            self.pending_font_sync = false;
        }
    }

    pub fn set_wallpaper_fit(&mut self, fit: WallpaperFit) {
        let mode = self.theme_snapshot.wallpaper_config.mode;
        let target = self.wallpaper_ui.target_output.clone();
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
        let Some(output) = self.wallpaper_ui.target_output.clone() else {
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
        self.wallpaper_ui.target_output = output;
        self.refresh_wallpaper_hdr_cache();
    }

    pub(crate) fn refresh_wallpaper_hdr_cache(&mut self) {
        let next_path =
            crate::pages::appearance::active_wallpaper_path(self, &self.theme_snapshot.tokens)
                .map(str::to_owned);
        if self.wallpaper_ui.hdr_cache.0 == next_path {
            return;
        }
        let is_hdr = next_path
            .as_deref()
            .is_some_and(|p| kylver_tokens::is_hdr_wallpaper_path(std::path::Path::new(p)));
        self.wallpaper_ui.hdr_cache = (next_path, is_hdr);
    }

    pub(crate) fn is_cached_wallpaper_hdr(&self, path: &str) -> bool {
        self.wallpaper_ui.hdr_cache.0.as_deref() == Some(path) && self.wallpaper_ui.hdr_cache.1
    }

    pub fn clear_wallpaper(&mut self) {
        let mode = self.theme_snapshot.wallpaper_config.mode;
        if mode == WallpaperMode::PerMonitor
            && let Some(output) = self.wallpaper_ui.target_output.clone()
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

    pub fn open_wallpaper_picker(&mut self) {
        self.record_host_result(self.host.open_wallpaper_picker(), None);
    }

    pub fn set_decoration(&mut self, id: &str) {
        self.record_host_result(self.host.set_decoration(id), None);
        self.refresh_from_host();
    }
}
