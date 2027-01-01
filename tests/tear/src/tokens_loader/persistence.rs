// SPDX-License-Identifier: MIT

use super::{FitChoice, TokensAction, TokensApp};
use kylver_tokens::{
    DEFAULT_DECORATION_ID, MAX_WORKSPACE_SLIDE_GAP, ThemeOverride, ThemeSnapshot, TokenError,
    clamp_roundness,
};
use std::fs;
use tear_host::Choice;

impl TokensApp {
    pub(super) fn check_corrupt_write(&mut self, res: Result<(), TokenError>) {
        if !matches!(res, Err(TokenError::InvalidToml(_))) {
            self.err = Some((
                "corrupt-toml-persist-fails".to_owned(),
                format!("expected InvalidToml on corrupt file, got {res:?}"),
            ));
        }
    }

    pub(super) fn persist_preset(&mut self, slug: &str) {
        let res = self.store.persist_user_preset(slug);
        if self.user_toml_corrupt {
            self.check_corrupt_write(res);
            return;
        }
        if let Err(e) = res {
            self.err = Some((
                "persist-user-preset".to_owned(),
                format!("persist_user_preset({slug:?}) failed: {e}"),
            ));
            return;
        }
        let snap = self.store.reload();
        if let Some((canonical, _)) = self.store.resolve_theme(slug)
            && snap.active_preset != canonical
        {
            self.err = Some((
                "preset-roundtrip".to_owned(),
                format!(
                    "persist_user_preset({slug:?}) resolved to {canonical:?} but reload had active_preset={:?}",
                    snap.active_preset
                ),
            ));
        }
    }

    pub(super) fn persist_roundness(&mut self, pct: i32) {
        let r = pct as f32 / 100.0;
        let res = self.store.persist_user_roundness(r);
        if self.user_toml_corrupt {
            self.check_corrupt_write(res);
            return;
        }
        if let Err(e) = res {
            self.err = Some((
                "persist-user-roundness".to_owned(),
                format!("persist_user_roundness({r}) failed: {e}"),
            ));
            return;
        }
        self.check_persisted_roundness(r);
    }

    fn check_persisted_roundness(&mut self, r: f32) {
        let expected = clamp_roundness(r);
        let snap = self.store.reload();
        self.check_numeric(snap.tokens.roundness, expected, || {
            (
                "persist-roundness-roundtrip".to_owned(),
                format!(
                    "persist_user_roundness({r}) expected reloaded roundness={expected}, got {}",
                    snap.tokens.roundness
                ),
            )
        });
    }

    pub(super) fn persist_size(&mut self, px: i32) {
        let res = self.store.persist_user_base_size(px as f32);
        if self.user_toml_corrupt {
            return;
        }
        if let Err(e) = res {
            self.err = Some((
                "persist-base-size".to_owned(),
                format!("persist_user_base_size({px}) failed: {e}"),
            ));
            return;
        }
        let expected = (px as f32).clamp(8.0, 28.0);
        let snap = self.store.reload();
        self.check_numeric(snap.tokens.typography.base_size, expected, || {
            (
                "persist-base-size-roundtrip".to_owned(),
                format!(
                    "persist_user_base_size({px}) expected {expected}, got {}",
                    snap.tokens.typography.base_size
                ),
            )
        });
    }

    pub(super) fn persist_nan(&mut self) {
        if self.user_toml_corrupt {
            return;
        }
        if self.store.persist_user_base_size(f32::NAN).is_ok() {
            self.err = Some((
                "persist-base-size-nan-rejected".to_owned(),
                "persist_user_base_size(NaN) unexpectedly succeeded".to_owned(),
            ));
            return;
        }
        if let Ok(raw) = fs::read_to_string(&self.user_path)
            && raw.contains("nan")
        {
            self.err = Some((
                "persist-base-size-no-nan-on-disk".to_owned(),
                format!("theme.toml contains nan after rejected persist: {raw:?}"),
            ));
            return;
        }
        let _ = self.store.reload();
    }

    pub(super) fn persist_decoration(&mut self, deco: &str) {
        let res = self.store.persist_user_decoration(deco);
        if self.user_toml_corrupt {
            return;
        }
        if let Err(e) = res {
            self.err = Some((
                "persist-decoration".to_owned(),
                format!("persist_user_decoration({deco:?}) failed: {e}"),
            ));
            return;
        }
        let snap = self.store.reload();
        let trimmed = deco.trim();
        if !trimmed.is_empty() && snap.tokens.decoration != trimmed {
            self.err = Some((
                "persist-decoration-roundtrip".to_owned(),
                format!(
                    "persist_user_decoration({deco:?}) reloaded as {:?}",
                    snap.tokens.decoration
                ),
            ));
        }
    }

    pub(super) fn persist_override(&mut self, patch: ThemeOverride) {
        if let Err(e) = self.store.persist_user_override(&patch) {
            self.err = Some((
                "persist-override".to_owned(),
                format!("persist_user_override failed: {e}"),
            ));
            return;
        }
        let snap = self.store.reload();
        if let Some(roundness) = patch.roundness {
            let expected = clamp_roundness(roundness);
            let actual = snap.tokens.roundness;
            self.check_numeric(actual, expected, || {
                (
                    "override-roundness-roundtrip".to_owned(),
                    format!("persist_user_override roundness={expected} reloaded as {actual}"),
                )
            });
        }
        if let Some(gap) = patch.motion.and_then(|m| m.workspace_slide_gap) {
            let expected = gap.clamp(0.0, MAX_WORKSPACE_SLIDE_GAP);
            let actual = snap.tokens.motion.workspace_slide_gap;
            self.check_numeric(actual, expected, || {
                (
                    "override-gap-roundtrip".to_owned(),
                    format!("workspace_slide_gap={expected} reloaded as {actual}"),
                )
            });
        }
        self.check_effects(&snap, patch.effects.and_then(|e| e.glow_enabled));
        self.check_accent(&snap, patch.surface.and_then(|s| s.accent));
    }

    fn check_effects(&mut self, snap: &ThemeSnapshot, glow_enabled: Option<bool>) {
        if let Some(g) = glow_enabled
            && snap.tokens.effects.glow_enabled != Some(g)
        {
            self.err = Some((
                "override-glow-enabled-roundtrip".to_owned(),
                format!(
                    "glow_enabled={g} reloaded as {:?}",
                    snap.tokens.effects.glow_enabled
                ),
            ));
        }
    }

    fn check_accent(&mut self, snap: &ThemeSnapshot, accent: Option<kylver_tokens::Rgba>) {
        if let Some(a) = accent
            && snap.tokens.surface.accent.to_hex_rgba() != a.to_hex_rgba()
        {
            self.err = Some((
                "override-accent-roundtrip".to_owned(),
                format!(
                    "accent {} reloaded as {}",
                    a.to_hex_rgba(),
                    snap.tokens.surface.accent.to_hex_rgba()
                ),
            ));
        }
    }

    fn check_numeric(
        &mut self,
        actual: f32,
        expected: f32,
        diagnostic: impl FnOnce() -> (String, String),
    ) {
        if (actual - expected).abs() > 1e-4 {
            self.err = Some(diagnostic());
        }
    }

    pub(super) fn reset_overrides(&mut self) {
        if self.user_toml_corrupt {
            return;
        }
        let expected = ThemeOverride::from_toml_file(&self.user_path)
            .ok()
            .and_then(|layer| layer.preset)
            .unwrap_or_else(|| self.store.snapshot().active_preset.clone());
        if let Err(e) = self.store.reset_user_overrides() {
            self.err = Some((
                "reset-overrides".to_owned(),
                format!("reset_user_overrides failed: {e}"),
            ));
            return;
        }
        let snap = self.store.reload();
        let saved = ThemeOverride::from_toml_file(&self.user_path)
            .ok()
            .and_then(|layer| layer.preset);
        let normalized = kylver_tokens::normalize_theme_slug(&expected);
        let expected_saved = self
            .store
            .resolve_theme(&normalized)
            .map_or_else(|| normalized.clone(), |(canonical, _)| canonical);
        if saved.as_deref() != Some(&expected_saved) {
            self.err = Some((
                "reset-preserves-preset".to_owned(),
                format!("expected persisted preset {expected_saved:?}, got {saved:?}"),
            ));
        } else if let Some((canonical, _)) = self.store.resolve_theme(&normalized)
            && snap.active_preset != canonical
        {
            self.err = Some((
                "reset-reloads-preset".to_owned(),
                format!(
                    "expected reloaded preset {canonical:?}, got {:?}",
                    snap.active_preset
                ),
            ));
        }
    }
}

pub(super) fn choices(out: &mut Vec<Choice<TokensAction>>) {
    for preset in [
        "kylver",
        "kylver-dark",
        "tokyo-night",
        "Nord",
        "gruvbox_dark",
        "kylver-light",
        "everforest",
        "cycle-a",
        "missing-theme",
    ] {
        out.push(Choice::exact(TokensAction::PersistPreset(
            preset.to_owned(),
        )));
        out.push(Choice::exact(TokensAction::SetThemeInMemory(
            preset.to_owned(),
        )));
    }
    for pct in [-50, 0, 1, 2, 3, 50, 100, 150, 200, 350] {
        out.push(Choice::exact(TokensAction::PersistRoundness(pct)));
    }
    for px in [-4, 6, 8, 12, 16, 28, 40] {
        out.push(Choice::exact(TokensAction::PersistBaseSize(px)));
    }
    out.push(Choice::exact(TokensAction::PersistBaseSizeNan));

    for deco in [DEFAULT_DECORATION_ID, "kylver.compact", "kylver.left", "  "] {
        out.push(Choice::exact(TokensAction::PersistDecoration(
            deco.to_owned(),
        )));
    }
    override_choices(out);
}

fn override_choices(out: &mut Vec<Choice<TokensAction>>) {
    out.push(Choice::exact(TokensAction::PersistOverride {
        roundness_pct: Some(125),
        base_radius: Some(8),
        wallpaper: Some("/tmp/wp-a.png".to_owned()),
        wallpaper_fit: Some(FitChoice::Contain),
        glow_enabled: Some(false),
        workspace_slide_gap: Some(64),
        accent_hex: Some("#ff55aa".to_owned()),
    }));
    out.push(Choice::exact(TokensAction::PersistOverride {
        roundness_pct: Some(1),
        base_radius: Some(-10),
        wallpaper: Some(String::new()),
        wallpaper_fit: Some(FitChoice::Center),
        glow_enabled: Some(true),
        workspace_slide_gap: Some(500),
        accent_hex: Some("#0fa".to_owned()),
    }));
    out.push(Choice::exact(TokensAction::ResetOverrides).weight(2));
}
