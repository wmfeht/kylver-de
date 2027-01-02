// SPDX-License-Identifier: MIT

use super::{ConfigThemeTzAction, ConfigThemeTzApp, FloatInput, fit_from_u8};
use tear_host::Choice;

impl ConfigThemeTzApp {
    pub(super) fn apply_preset(&mut self, name: String) {
        let prev_rev = self.theme.snapshot().revision;
        match self.theme.apply_preset(&name) {
            Ok(snap) => {
                if snap.active_preset != name {
                    self.err = Some((
                        "theme-preset-active".to_owned(),
                        format!("apply_preset({name:?}) active={:?}", snap.active_preset),
                    ));
                    return;
                }
                if snap.revision < prev_rev {
                    self.err = Some((
                        "theme-rev-monotonic".to_owned(),
                        format!("revision went backward: {prev_rev} -> {}", snap.revision),
                    ));
                    return;
                }
                self.last_theme_rev = snap.revision;
                let reloaded = self.theme.reload();
                if reloaded.active_preset != name {
                    self.err = Some((
                        "theme-preset-persists-reload".to_owned(),
                        format!(
                            "preset {name:?} did not persist across reload (got {:?})",
                            reloaded.active_preset
                        ),
                    ));
                }
                self.last_theme_rev = reloaded.revision;
            }
            Err(_) => {
                if matches!(name.as_str(), "tokyo-night" | "nord" | "everforest") {
                    self.err = Some((
                        "theme-known-preset-succeeds".to_owned(),
                        format!("known preset {name:?} failed to apply"),
                    ));
                }
            }
        }
    }

    pub(super) fn apply_toml(&mut self, payload: &str) {
        let prev_rev = self.theme.snapshot().revision;
        if let Ok(snap) = self.theme.apply_toml(payload) {
            if snap.revision < prev_rev {
                self.err = Some((
                    "theme-rev-monotonic".to_owned(),
                    format!(
                        "revision decreased after apply_toml: {prev_rev} -> {}",
                        snap.revision
                    ),
                ));
            }
            self.last_theme_rev = snap.revision;
        }
    }

    pub(super) fn set_text_size(&mut self, px_in: FloatInput) {
        let px = px_in.as_f32();
        let res = self.theme.set_text_size(px);
        if !px.is_finite() {
            if res.is_ok() {
                self.err = Some((
                    "theme-text-size-rejects-nonfinite".to_owned(),
                    format!("set_text_size({px:?}) succeeded"),
                ));
            }
            return;
        }
        match res {
            Ok(snap) => self.check_text_size(px, snap.tokens.typography.base_size),
            Err(e) => {
                self.err = Some((
                    "theme-text-size-finite-succeeds".to_owned(),
                    format!("set_text_size({px}) failed: {e}"),
                ));
            }
        }
    }

    fn check_text_size(&mut self, px: f32, actual: f32) {
        let expected = px.clamp(8.0, 28.0);
        if (actual - expected).abs() > 1e-4 {
            self.err = Some((
                "theme-text-size-clamped".to_owned(),
                format!("set_text_size({px}) -> {}, expected {expected}", actual),
            ));
            return;
        }
        self.check_persisted_size(expected);
    }

    fn check_persisted_size(&mut self, expected: f32) {
        let reloaded = self.theme.reload();
        if (reloaded.tokens.typography.base_size - expected).abs() > 1e-4 {
            self.err = Some((
                "theme-text-size-persists".to_owned(),
                format!(
                    "base_size did not persist across reload: {} != {expected}",
                    reloaded.tokens.typography.base_size
                ),
            ));
        }
        self.last_theme_rev = reloaded.revision;
    }

    fn wallpaper_path(&self, which: u8) -> (std::path::PathBuf, bool) {
        match which {
            0 => (self.wp_a.clone(), true),
            1 => (self.wp_b.clone(), true),
            2 => (self.wp_bad.clone(), false),
            _ => (self._tmp.path().join("does-not-exist.png"), false),
        }
    }

    pub(super) fn set_wallpaper(&mut self, which: u8, fit: Option<u8>) {
        let (path, expect_ok) = self.wallpaper_path(which);
        let path_str = path.to_string_lossy().into_owned();
        let res = self.theme.set_wallpaper(&path_str, fit.map(fit_from_u8));
        match (expect_ok, res) {
            (true, Ok(snap)) => {
                let reloaded = self.theme.reload();
                if snap.tokens.wallpaper.is_none() || reloaded.tokens.wallpaper.is_none() {
                    self.err = Some((
                        "theme-wallpaper-persists".to_owned(),
                        format!("wallpaper {path_str:?} missing after set/reload"),
                    ));
                }
                self.last_theme_rev = reloaded.revision;
            }
            (true, Err(e)) => {
                self.err = Some((
                    "theme-valid-wallpaper-succeeds".to_owned(),
                    format!("set_wallpaper({path_str:?}) failed: {e}"),
                ));
            }
            (false, Ok(_)) => {
                self.err = Some((
                    "theme-invalid-wallpaper-rejected".to_owned(),
                    format!("set_wallpaper({path_str:?}) unexpectedly succeeded"),
                ));
            }
            (false, Err(_)) => {}
        }
    }

    pub(super) fn cycle_wallpaper(&mut self, delta: isize) {
        match self.theme.cycle_wallpaper(delta) {
            Ok(snap) => {
                if snap.tokens.wallpaper.is_none() {
                    self.err = Some((
                        "theme-cycle-sets-wallpaper".to_owned(),
                        "cycle_wallpaper returned snapshot with wallpaper=None".to_owned(),
                    ));
                }
                self.last_theme_rev = snap.revision;
            }
            Err(e) => {
                self.err = Some((
                    "theme-cycle-succeeds-with-wallpapers".to_owned(),
                    format!("cycle_wallpaper({delta}) failed with 2 wallpapers present: {e}"),
                ));
            }
        }
    }

    pub(super) fn reload_theme(&mut self) {
        let snap = self.theme.reload();
        if snap.revision < self.last_theme_rev {
            self.err = Some((
                "theme-rev-monotonic".to_owned(),
                format!(
                    "reload revision decreased: {} -> {}",
                    self.last_theme_rev, snap.revision
                ),
            ));
        }
        self.last_theme_rev = snap.revision;
    }
}

pub(super) fn choices(out: &mut Vec<Choice<ConfigThemeTzAction>>) {
    // ThemeService actions
    for preset in [
        "tokyo-night",
        "nord",
        "everforest",
        "kylver-dark",
        "bogus-preset",
    ] {
        out.push(Choice::exact(ConfigThemeTzAction::ThemeApplyPreset(
            preset.to_owned(),
        )));
    }
    for toml in [
        "roundness = 120\n[surface]\naccent = \"#ff55aa\"\n",
        "[[[bad toml",
    ] {
        out.push(Choice::exact(ConfigThemeTzAction::ThemeApplyToml(
            toml.to_owned(),
        )));
    }
    for px in [
        FloatInput::Finite(4.0),
        FloatInput::Finite(14.0),
        FloatInput::Finite(40.0),
        FloatInput::Nan,
        FloatInput::Inf,
    ] {
        out.push(Choice::exact(ConfigThemeTzAction::ThemeSetTextSize(px)));
    }
    out.push(Choice::exact(ConfigThemeTzAction::ThemeSetWallpaper {
        which: 0,
        fit: Some(0),
    }));
    out.push(Choice::exact(ConfigThemeTzAction::ThemeSetWallpaper {
        which: 1,
        fit: Some(1),
    }));
    out.push(Choice::exact(ConfigThemeTzAction::ThemeSetWallpaper {
        which: 2,
        fit: None,
    }));
    out.push(Choice::exact(ConfigThemeTzAction::ThemeSetWallpaper {
        which: 3,
        fit: None,
    }));
    for delta in [-1isize, 1, 3, 0] {
        out.push(Choice::exact(ConfigThemeTzAction::ThemeCycleWallpaper(
            delta,
        )));
    }
    out.push(Choice::exact(ConfigThemeTzAction::ThemeReload));
}
