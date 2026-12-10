//! Native Kylver TOML theme service backed by [`kylver_tokens::ThemeStore`].

use std::path::PathBuf;

pub use kylver_tokens::{
    BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, SYSTEM_THEME_PATH, SemanticTokens, ThemeOverride,
    ThemeSnapshot, ThemeStore, bundled_preset_names, bundled_presets, preset_by_name,
    user_theme_path,
};

use crate::ServiceError;

/// Reactive wrapper around [`ThemeStore`] providing disk reloads, TOML payload application, and
/// preset switching for [`crate::ServiceHub`].
#[derive(Clone, Debug)]
pub struct ThemeService {
    store: ThemeStore,
    watched_paths: Vec<PathBuf>,
}

impl ThemeService {
    /// Creates a live [`ThemeService`] loading from `/usr/share/kylver/theme.toml` and
    /// `~/.config/kylver/theme.toml`.
    #[must_use]
    pub fn load_default() -> Self {
        Self::from_paths(Some(PathBuf::from(SYSTEM_THEME_PATH)), user_theme_path())
    }

    /// Creates a [`ThemeService`] pinned to explicit system and user theme paths.
    #[must_use]
    pub fn from_paths(system_path: Option<PathBuf>, user_path: Option<PathBuf>) -> Self {
        let mut watched_paths = Vec::new();
        if let Some(ref p) = system_path {
            watched_paths.push(p.clone());
        }
        if let Some(ref p) = user_path {
            watched_paths.push(p.clone());
        }
        let store = ThemeStore::load_from_paths(system_path, user_path);
        Self {
            store,
            watched_paths,
        }
    }

    /// Creates an isolated offline [`ThemeService`] seeded with the built-in dark default theme.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            store: ThemeStore::load_from_paths(None, None),
            watched_paths: Vec::new(),
        }
    }

    /// Returns the current immutable [`ThemeSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> ThemeSnapshot {
        (*self.store.snapshot()).clone()
    }

    /// Reloads the configured system and user TOML files from disk and returns the updated
    /// [`ThemeSnapshot`].
    #[must_use]
    pub fn reload(&self) -> ThemeSnapshot {
        (*self.store.reload()).clone()
    }

    /// Parses a TOML theme payload (either a sparse [`ThemeOverride`] or a full
    /// [`SemanticTokens`] document pushed via `kylver_shell_v1.theme_changed`) and applies it
    /// atomically to the active store.
    ///
    /// # Errors
    /// Returns [`ServiceError::Token`] if `toml_payload` is not valid TOML or contains invalid
    /// color values.
    pub fn apply_toml(&self, toml_payload: &str) -> Result<ThemeSnapshot, ServiceError> {
        let ov = ThemeOverride::from_toml_str(toml_payload)?;
        Ok((*self.store.apply_override(&ov)).clone())
    }

    /// Switches to a bundled preset by name (e.g. `"tokyo-night"`, `"nord"`, `"kylver-light"`).
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `preset_name` does not match any bundled preset.
    pub fn apply_preset(&self, preset_name: &str) -> Result<ThemeSnapshot, ServiceError> {
        let Some(tokens) = preset_by_name(preset_name) else {
            return Err(ServiceError::Config(format!(
                "unknown theme preset `{preset_name}`"
            )));
        };
        Ok((*self.store.replace(tokens)).clone())
    }

    /// Returns the filesystem paths watched for live theme reloads.
    #[must_use]
    pub fn watched_paths(&self) -> &[PathBuf] {
        &self.watched_paths
    }

    /// Returns all bundled preset names supported by `kylver-tokens`.
    #[must_use]
    pub fn available_presets() -> &'static [&'static str] {
        bundled_preset_names()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn applies_toml_overrides_and_presets_cleanly() {
        let svc = ThemeService::offline();
        let initial = svc.snapshot();
        assert_eq!(initial.active_preset, DEFAULT_PRESET_NAME);

        let after_preset = svc.apply_preset("tokyo-night").expect("apply preset");
        assert_eq!(after_preset.active_preset, "tokyo-night");
        assert!(after_preset.revision > initial.revision);

        let after_toml = svc
            .apply_toml("roundness = 150\n[surface]\naccent = \"#ff55aa\"\n")
            .expect("apply toml");
        assert!((after_toml.tokens.roundness - 1.5).abs() < 1e-6);
        assert_eq!(after_toml.tokens.surface.accent.to_hex_rgb(), "#ff55aa");
        assert!(svc.apply_toml("[[[invalid").is_err());
        assert!(svc.apply_preset("no-such-preset").is_err());
    }

    #[test]
    fn reloads_from_explicit_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user_path = dir.path().join("theme.toml");
        fs::write(&user_path, "preset = \"nord\"\n").expect("write nord");

        let svc = ThemeService::from_paths(None, Some(user_path.clone()));
        assert_eq!(svc.snapshot().active_preset, "nord");

        fs::write(&user_path, "preset = \"gruvbox-dark\"\n").expect("write gruvbox");
        let reloaded = svc.reload();
        assert_eq!(reloaded.active_preset, "gruvbox-dark");
    }
}
