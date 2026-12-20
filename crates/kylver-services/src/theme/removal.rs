// SPDX-License-Identifier: MIT

//! Validate the full set of normalized matches before unlinking any theme.

use super::*;

impl ThemeService {
    /// Safely removes a user-created `.toml` theme file strictly inside [`Self::user_themes_dir`].
    ///
    /// Refuses invalid or traversal slugs, all bundled/stock themes, the currently active
    /// persisted theme, any theme currently under transient preview, symlinks, non-`.toml` files,
    /// and any target whose canonical path escapes [`Self::user_themes_dir`]. When multiple regular
    /// `.toml` files in [`Self::user_themes_dir`] normalize to the same slug (e.g.
    /// `sunset-glow.toml` and `sunset_glow.toml`), validates and removes all of them so the slug is
    /// completely gone on `Ok(())`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] on invalid slugs or path-containment violations,
    /// [`ServiceError::Config`] when the theme is stock, active, previewed, or missing, or
    /// [`ServiceError::Io`] if deleting the file fails.
    pub fn remove_user_theme(&self, slug: &str) -> Result<(), ServiceError> {
        let valid = validate_theme_slug(slug)?;
        let normalized = normalize_theme_slug(valid);

        self.ensure_removable(&normalized)?;
        let targets = self.unlink_targets(&normalized)?;
        for target in targets {
            std::fs::remove_file(&target)?;
        }

        let mut guard = self
            .preview_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let store_rev = self.store.revision();
        let rev = guard.next_revision(store_rev);
        if let Some(ref mut preview) = guard.active_preview {
            preview.revision = rev;
        }
        Ok(())
    }

    fn ensure_removable(&self, normalized: &str) -> Result<(), ServiceError> {
        if BUNDLED_PRESET_NAMES.contains(&normalized) {
            return Err(ServiceError::Config(format!(
                "cannot remove bundled stock theme `{normalized}`"
            )));
        }
        let is_system_stock = kylver_tokens::discover_themes_in_dirs(&self.non_user_themes_dirs())
            .into_iter()
            .any(|(candidate, _)| candidate == normalized);
        if is_system_stock {
            return Err(ServiceError::Config(format!(
                "cannot remove stock theme `{normalized}`"
            )));
        }

        let committed_slug = self.committed_snapshot().active_preset;
        if committed_slug == normalized {
            return Err(ServiceError::Config(format!(
                "cannot remove active theme `{normalized}`"
            )));
        }
        if self.preview_slug().as_deref() == Some(normalized) {
            return Err(ServiceError::Config(format!(
                "cannot remove theme `{normalized}` while it is being previewed"
            )));
        }
        Ok(())
    }

    fn unlink_targets(&self, normalized: &str) -> Result<Vec<PathBuf>, ServiceError> {
        let Some(user_dir) = self.user_themes_dir() else {
            return Err(ServiceError::Config(
                "user themes directory is not configured".to_owned(),
            ));
        };
        let canonical_user_dir = std::fs::canonicalize(&user_dir)
            .map_err(|_| ServiceError::Config(format!("user theme `{normalized}` not found")))?;
        if !canonical_user_dir.is_dir() {
            return Err(ServiceError::Config(format!(
                "user theme `{normalized}` not found"
            )));
        }

        let candidates = find_user_theme_files(&canonical_user_dir, normalized);
        if candidates.is_empty() {
            return Err(ServiceError::Config(format!(
                "user theme `{normalized}` not found"
            )));
        }

        candidates
            .iter()
            .map(|candidate| validate_target(candidate, &canonical_user_dir, normalized))
            .collect()
    }
}

fn validate_target(
    candidate: &Path,
    canonical_user_dir: &Path,
    normalized: &str,
) -> Result<PathBuf, ServiceError> {
    let Some(file_name) = candidate.file_name() else {
        return Err(ServiceError::InvalidArgs(format!(
            "theme `{normalized}` has invalid filename"
        )));
    };
    let link_meta = std::fs::symlink_metadata(candidate)
        .map_err(|_| ServiceError::Config(format!("user theme `{normalized}` not found")))?;
    if link_meta.file_type().is_symlink() {
        return Err(ServiceError::InvalidArgs(format!(
            "refusing to remove symlinked theme `{normalized}`"
        )));
    }
    if !link_meta.file_type().is_file() {
        return Err(ServiceError::InvalidArgs(format!(
            "theme `{normalized}` target is not a regular file"
        )));
    }

    let canonical_target = std::fs::canonicalize(candidate).map_err(|_| {
        ServiceError::InvalidArgs(format!("theme `{normalized}` target cannot be resolved"))
    })?;
    let direct_child = canonical_target.starts_with(canonical_user_dir)
        && canonical_target.parent() == Some(canonical_user_dir);
    if !direct_child || canonical_target.file_name() != Some(file_name) {
        return Err(ServiceError::InvalidArgs(format!(
            "theme `{normalized}` escapes user themes directory"
        )));
    }
    if canonical_target
        .extension()
        .and_then(|ext| ext.to_str())
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("toml"))
    {
        return Err(ServiceError::InvalidArgs(format!(
            "theme `{normalized}` target is not a .toml file"
        )));
    }
    Ok(canonical_user_dir.join(file_name))
}

fn find_user_theme_files(canonical_user_dir: &Path, normalized_slug: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(canonical_user_dir) else {
        return Vec::new();
    };
    let mut matches: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let is_toml = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));
            let stem_matches = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| normalize_theme_slug(stem) == normalized_slug);
            is_toml && stem_matches
        })
        .collect();
    matches.sort();
    matches
}
