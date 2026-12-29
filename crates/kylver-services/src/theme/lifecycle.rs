// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_tokens::{
    StyleColorRef, ThemeOverride, ThemeStore, WallpaperState, WindowStylesOverride,
    resolve_stock_theme_in_dirs, tokens_to_full_override,
};

use super::lifecycle_wallpapers::{
    StagedWallpaperBundle, collect_bundled_wallpapers, primary_user_wallpaper_dir,
    remove_private_theme_wallpaper_dir, rewrite_wallpaper_path, rewrite_wallpaper_selection,
    stage_bundled_wallpapers, validate_referenced_wallpapers_exist,
};
use super::removal::{find_user_theme_files, validate_target};
use super::*;

static STAGE_TOML_COUNTER: AtomicU64 = AtomicU64::new(1);

fn is_slug_separator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '-' | '_')
}

fn has_disallowed_path_chars(raw: &str) -> bool {
    raw.chars().any(char::is_control) || raw.contains(['/', '\\', '\0']) || raw.contains("..")
}

#[must_use]
pub fn slug_from_theme_name(raw_name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in raw_name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if is_slug_separator(ch) && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

pub fn validate_clone_theme_name<'a>(
    raw_name: &str,
    existing_slugs: impl IntoIterator<Item = &'a str>,
) -> Result<String, String> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return Err("Enter a name for the new theme.".to_owned());
    }
    if has_disallowed_path_chars(trimmed) {
        return Err("Theme name cannot contain path characters.".to_owned());
    }
    let slug = slug_from_theme_name(trimmed);
    if slug.is_empty() || validate_theme_slug(&slug).is_err() {
        return Err("Use at least one letter or number for the theme name.".to_owned());
    }
    let collides = existing_slugs
        .into_iter()
        .any(|existing| normalize_theme_slug(existing) == slug);
    if collides {
        return Err("A theme with this name already exists.".to_owned());
    }
    Ok(slug)
}

struct CloneCommitPlan {
    target_slug: String,
    staged_toml: PathBuf,
    final_toml: PathBuf,
    wp_bundle: Option<super::lifecycle_wallpapers::StagedWallpaperBundle>,
    previous_wp_state: Option<WallpaperState>,
    cloned_wp_selection: Option<kylver_tokens::ThemeWallpaperSelection>,
}

struct StagedAliasCopy<'a> {
    slug: &'a str,
    is_new_alias: bool,
    staged: PathBuf,
    target_path: &'a Path,
    staged_wp: Option<StagedWallpaperBundle>,
}

struct AliasRollbackState<'a> {
    target_path: &'a Path,
    committed_wp: Option<super::lifecycle_wallpapers::AliasWallpaperCommit>,
    previous_wp_state: Option<WallpaperState>,
    rewrote_wp: bool,
}

fn format_source_display_name(source_norm: &str, token_name: &str) -> String {
    let trimmed = token_name.trim();
    if trimmed.is_empty() || normalize_theme_slug(trimmed) == source_norm {
        format_theme_display_name(source_norm)
    } else {
        trimmed.to_owned()
    }
}

fn build_cloned_tokens(
    mut source_tokens: SemanticTokens,
    source_norm: &str,
    new_name: &str,
    path_map: &std::collections::BTreeMap<PathBuf, PathBuf>,
) -> SemanticTokens {
    let source_display = format_source_display_name(source_norm, &source_tokens.name);
    source_tokens.name = new_name.trim().to_owned();
    source_tokens.origin_stock = None;
    source_tokens.cloned_from = Some(source_display);
    if let Some(ref wp) = source_tokens.wallpaper {
        source_tokens.wallpaper = Some(rewrite_wallpaper_path(wp, path_map));
    }
    source_tokens
}

impl ThemeService {
    #[must_use]
    pub fn has_stock_version(&self, slug: &str) -> bool {
        let normalized = normalize_theme_slug(slug);
        resolve_stock_theme_in_dirs(&normalized, &self.non_user_themes_dirs()).is_some()
    }

    #[must_use]
    pub fn is_modified_stock_alias(&self, slug: &str) -> bool {
        let normalized = normalize_theme_slug(slug);
        if !self.has_stock_version(&normalized) {
            return false;
        }
        let Some(user_dir) = self.user_themes_dir() else {
            return false;
        };
        let Ok(canon_dir) = fs::canonicalize(&user_dir) else {
            return false;
        };
        !find_user_theme_files(&canon_dir, &normalized).is_empty()
    }

    pub fn save_theme_patch(&self, patch: &ThemeOverride) -> Result<ThemeSnapshot, ServiceError> {
        let dirs = self.store.themes_dirs().to_vec();
        self.commit_active_tokens_edit(|tokens| {
            let _ = patch.apply_to_with_dirs(tokens, &dirs);
        })
    }

    pub fn save_window_styles(
        &self,
        styles: &WindowStylesOverride,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let mut normalized = styles.clone().normalized();
        self.commit_active_tokens_edit(|tokens| {
            normalized.prune_matching_defaults(&tokens.window_styles.defaults);
            tokens.window_styles.overrides = normalized;
        })
    }

    pub fn save_bar_background_color(
        &self,
        color: Option<&StyleColorRef>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let normalized = color
            .cloned()
            .map(StyleColorRef::normalized)
            .filter(|c| c.token_name().is_none_or(|t| !t.is_empty()));
        self.commit_active_tokens_edit(|tokens| {
            tokens.bar_background_color = normalized;
        })
    }

    fn commit_active_tokens_edit(
        &self,
        edit: impl FnOnce(&mut SemanticTokens),
    ) -> Result<ThemeSnapshot, ServiceError> {
        let current = self.committed_snapshot();
        let mut next_tokens = current.tokens.clone();
        edit(&mut next_tokens);
        next_tokens = next_tokens.normalized();
        if next_tokens == current.tokens {
            return Ok(self.finish_committed_update(current));
        }
        self.persist_active_theme_copy(&current.active_preset, next_tokens)
    }

    pub fn reset_theme_to_stock(&self, slug: &str) -> Result<ThemeSnapshot, ServiceError> {
        let valid = validate_theme_slug(slug)?;
        let normalized = normalize_theme_slug(valid);

        let stock_exists =
            resolve_stock_theme_in_dirs(&normalized, &self.non_user_themes_dirs()).is_some();
        if !stock_exists {
            return Err(ServiceError::Config(format!(
                "Stock theme `{normalized}` is no longer available; keeping your configuration intact."
            )));
        }

        for target in self.validated_user_alias_targets(&normalized)? {
            fs::remove_file(target)?;
        }
        self.cleanup_reset_theme_state(&normalized)?;

        let next = (*self.store.reload()).clone();
        Ok(self.finish_committed_update(next))
    }

    fn cleanup_reset_theme_state(&self, normalized: &str) -> Result<(), ServiceError> {
        if let Some(wp_root) = primary_user_wallpaper_dir(self) {
            remove_private_theme_wallpaper_dir(&wp_root, normalized)?;
        }
        if let Some(state_path) = self.store.wallpaper_state_path() {
            let mut wp_state = WallpaperState::try_load_from_file(state_path)?;
            let before = wp_state.themes.len();
            wp_state
                .themes
                .retain(|key, _| normalize_theme_slug(key) != normalized);
            if wp_state.themes.len() != before {
                wp_state.save_to_file(state_path)?;
            }
        }
        let committed = self.committed_snapshot();
        if normalize_theme_slug(&committed.active_preset) == normalized
            && self.store.user_path().is_some()
        {
            self.store.reset_user_overrides()?;
        }
        Ok(())
    }

    pub fn clone_theme(
        &self,
        source_slug: &str,
        new_name: &str,
    ) -> Result<(String, ThemeSnapshot), ServiceError> {
        let valid_source = validate_theme_slug(source_slug)?;
        let source_norm = normalize_theme_slug(valid_source);
        let existing = self.store.available_themes();
        let target_slug = validate_clone_theme_name(new_name, existing.iter().map(String::as_str))
            .map_err(ServiceError::InvalidArgs)?;

        let plan = self.prepare_clone_plan(&source_norm, &target_slug, new_name)?;
        let snap = self.commit_clone_plan(plan)?;
        Ok((target_slug, snap))
    }

    fn prepare_clone_plan(
        &self,
        source_norm: &str,
        target_slug: &str,
        new_name: &str,
    ) -> Result<CloneCommitPlan, ServiceError> {
        let source_tokens = self.resolve_effective_tokens(source_norm)?;
        let previous_wp_state = self
            .store
            .wallpaper_state_path()
            .map(WallpaperState::try_load_from_file)
            .transpose()?;
        let source_wp_selection = previous_wp_state
            .as_ref()
            .and_then(|st| st.get(source_norm));
        validate_referenced_wallpapers_exist(&source_tokens, source_wp_selection)?;

        let user_dir = self.user_themes_dir().ok_or_else(|| {
            ServiceError::Config("user themes directory is not configured".to_owned())
        })?;
        fs::create_dir_all(&user_dir)?;

        let bundled = collect_bundled_wallpapers(self, source_norm, false);
        let wp_bundle = primary_user_wallpaper_dir(self)
            .map(|root| stage_bundled_wallpapers(&root, target_slug, &bundled))
            .transpose()?;
        let path_map = wp_bundle
            .as_ref()
            .map(|b| b.path_map.clone())
            .unwrap_or_default();

        let cloned_tokens = build_cloned_tokens(source_tokens, source_norm, new_name, &path_map);
        let cloned_override = tokens_to_full_override(&cloned_tokens);
        let staged_toml = stage_validated_theme_toml(&user_dir, target_slug, &cloned_override)?;
        let final_toml = user_dir.join(format!("{target_slug}.toml"));
        let cloned_wp_selection =
            source_wp_selection.map(|sel| rewrite_wallpaper_selection(sel, &path_map));

        Ok(CloneCommitPlan {
            target_slug: target_slug.to_owned(),
            staged_toml,
            final_toml,
            wp_bundle,
            previous_wp_state,
            cloned_wp_selection,
        })
    }

    fn commit_clone_plan(&self, mut plan: CloneCommitPlan) -> Result<ThemeSnapshot, ServiceError> {
        if fs::symlink_metadata(&plan.final_toml).is_ok() {
            let _ = fs::remove_file(&plan.staged_toml);
            return Err(ServiceError::Config(format!(
                "theme file already exists: {}",
                plan.final_toml.display()
            )));
        }

        let committed_wp_dir = match plan.wp_bundle.take() {
            Some(bundle) => bundle.commit().inspect_err(|_| {
                let _ = fs::remove_file(&plan.staged_toml);
            })?,
            None => None,
        };

        if let Err(err) = fs::rename(&plan.staged_toml, &plan.final_toml) {
            let _ = fs::remove_file(&plan.staged_toml);
            cleanup_dir(committed_wp_dir.as_deref());
            return Err(err.into());
        }

        if let Err(err) = self.save_cloned_wallpaper_state(&plan) {
            rollback_cloned_files(&plan.final_toml, committed_wp_dir.as_deref());
            return Err(err);
        }

        if let Err(err) = self.store.persist_active_theme_clean(&plan.target_slug) {
            rollback_cloned_files(&plan.final_toml, committed_wp_dir.as_deref());
            self.restore_wallpaper_state(plan.previous_wp_state.as_ref());
            return Err(err.into());
        }

        let snap = (*self.store.reload()).clone();
        Ok(self.finish_committed_update(snap))
    }

    fn save_cloned_wallpaper_state(&self, plan: &CloneCommitPlan) -> Result<(), ServiceError> {
        let (Some(state_path), Some(selection)) =
            (self.store.wallpaper_state_path(), &plan.cloned_wp_selection)
        else {
            return Ok(());
        };
        let mut next_state = plan.previous_wp_state.clone().unwrap_or_default();
        next_state
            .themes
            .insert(plan.target_slug.clone(), selection.clone());
        next_state.save_to_file(state_path)?;
        Ok(())
    }

    fn restore_wallpaper_state(&self, previous: Option<&WallpaperState>) {
        if let (Some(state_path), Some(prev)) = (self.store.wallpaper_state_path(), previous) {
            let _ = prev.save_to_file(state_path);
        }
    }

    fn persist_active_theme_copy(
        &self,
        active_slug: &str,
        mut tokens: SemanticTokens,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let slug = normalize_theme_slug(active_slug);
        let Some(user_dir) = self.user_themes_dir() else {
            let snap = (*self.store.replace(tokens)).clone();
            return Ok(self.finish_committed_update(snap));
        };
        if let Some(user_theme_path) = self.store.user_path() {
            guard_theme_file_strict(user_theme_path)?;
        }
        fs::create_dir_all(&user_dir)?;

        let existing_file = find_existing_user_theme(&user_dir, &slug);
        if let Some(ref existing) = existing_file {
            guard_theme_file_strict(existing)?;
        }
        let is_new_alias = existing_file.is_none() && self.has_stock_version(&slug);
        let staged_wp = is_new_alias
            .then(|| self.stage_stock_alias_metadata(&slug, &mut tokens))
            .transpose()?
            .flatten();

        let full_override = tokens_to_full_override(&tokens);
        let target_path = existing_file.unwrap_or_else(|| user_dir.join(format!("{slug}.toml")));
        let staged = stage_validated_theme_toml(&user_dir, &slug, &full_override)?;
        let copy = StagedAliasCopy {
            slug: &slug,
            is_new_alias,
            staged,
            target_path: &target_path,
            staged_wp,
        };
        self.commit_staged_theme_copy(copy)?;

        let snap = (*self.store.reload()).clone();
        Ok(self.finish_committed_update(snap))
    }

    fn commit_staged_theme_copy(&self, mut copy: StagedAliasCopy<'_>) -> Result<(), ServiceError> {
        let path_map = copy
            .staged_wp
            .as_ref()
            .map(|b| b.path_map.clone())
            .unwrap_or_default();
        let committed_wp = match copy.staged_wp.take() {
            Some(bundle) => bundle.merge_into_target().inspect_err(|_| {
                let _ = fs::remove_file(&copy.staged);
            })?,
            None => super::lifecycle_wallpapers::AliasWallpaperCommit::default(),
        };
        if let Err(err) = fs::rename(&copy.staged, copy.target_path) {
            let _ = fs::remove_file(&copy.staged);
            committed_wp.rollback();
            return Err(err.into());
        }

        let rewrite_wp = copy.is_new_alias && !path_map.is_empty();
        let previous_wp_state = if rewrite_wp {
            match self.existing_wallpaper_state() {
                Ok(state) => state,
                Err(err) => {
                    let _ = fs::remove_file(copy.target_path);
                    committed_wp.rollback();
                    return Err(err);
                }
            }
        } else {
            None
        };
        let mut rollback = AliasRollbackState {
            target_path: copy.target_path,
            committed_wp: Some(committed_wp),
            previous_wp_state,
            rewrote_wp: rewrite_wp,
        };
        if rewrite_wp && let Err(err) = self.rewrite_alias_wallpaper_state(copy.slug, &path_map) {
            rollback.rewrote_wp = false;
            self.rollback_new_alias_copy(rollback);
            return Err(err);
        }
        self.finalize_theme_toml_for_copy(copy.slug, copy.is_new_alias, rollback)
    }

    fn existing_wallpaper_state(&self) -> Result<Option<WallpaperState>, ServiceError> {
        self.store
            .wallpaper_state_path()
            .filter(|p| p.exists())
            .map(WallpaperState::try_load_from_file)
            .transpose()
            .map_err(ServiceError::from)
    }

    fn finalize_theme_toml_for_copy(
        &self,
        slug: &str,
        is_new_alias: bool,
        rollback: AliasRollbackState<'_>,
    ) -> Result<(), ServiceError> {
        if self.store.user_path().is_none() {
            return Ok(());
        }
        if let Err(err) = self.store.persist_active_theme_clean(slug) {
            if is_new_alias {
                self.rollback_new_alias_copy(rollback);
            }
            return Err(err.into());
        }
        Ok(())
    }

    fn rollback_new_alias_copy(&self, mut state: AliasRollbackState<'_>) {
        let _ = fs::remove_file(state.target_path);
        if let Some(wp) = state.committed_wp.take() {
            wp.rollback();
        }
        if state.previous_wp_state.is_some() {
            self.restore_wallpaper_state(state.previous_wp_state.as_ref());
        } else if state.rewrote_wp
            && let Some(state_path) = self.store.wallpaper_state_path()
        {
            let _ = fs::remove_file(state_path);
        }
    }

    fn stage_stock_alias_metadata(
        &self,
        slug: &str,
        tokens: &mut SemanticTokens,
    ) -> Result<Option<StagedWallpaperBundle>, ServiceError> {
        tokens.origin_stock = Some(slug.to_owned());
        let Some(wp_root) = primary_user_wallpaper_dir(self) else {
            return Ok(None);
        };
        let bundled = collect_bundled_wallpapers(self, slug, true);
        let bundle = stage_bundled_wallpapers(&wp_root, slug, &bundled)?;
        if !bundle.path_map.is_empty()
            && let Some(ref wp) = tokens.wallpaper
        {
            tokens.wallpaper = Some(rewrite_wallpaper_path(wp, &bundle.path_map));
        }
        Ok(Some(bundle))
    }

    fn rewrite_alias_wallpaper_state(
        &self,
        slug: &str,
        path_map: &std::collections::BTreeMap<PathBuf, PathBuf>,
    ) -> Result<(), ServiceError> {
        let Some(state_path) = self.store.wallpaper_state_path() else {
            return Ok(());
        };
        let mut wp_state = WallpaperState::try_load_from_file(state_path)?;
        let Some(entry) = wp_state
            .get(slug)
            .or_else(|| {
                wp_state
                    .themes
                    .iter()
                    .find(|(key, _)| normalize_theme_slug(key) == slug)
                    .map(|(_, value)| value)
            })
            .cloned()
        else {
            return Ok(());
        };
        wp_state
            .themes
            .retain(|key, _| normalize_theme_slug(key) != slug);
        wp_state.themes.insert(
            slug.to_owned(),
            rewrite_wallpaper_selection(&entry, path_map),
        );
        wp_state.save_to_file(state_path)?;
        Ok(())
    }

    fn resolve_effective_tokens(
        &self,
        normalized_slug: &str,
    ) -> Result<SemanticTokens, ServiceError> {
        let committed = self.committed_snapshot();
        if normalize_theme_slug(&committed.active_preset) == normalized_slug {
            return Ok(committed.tokens);
        }
        self.store
            .resolve_theme(normalized_slug)
            .map(|(_, tokens)| tokens)
            .ok_or_else(|| ServiceError::Config(format!("unknown theme `{normalized_slug}`")))
    }

    fn validated_user_alias_targets(&self, normalized: &str) -> Result<Vec<PathBuf>, ServiceError> {
        let Some(user_dir) = self.user_themes_dir() else {
            return Err(ServiceError::Config(
                "user themes directory is not configured".to_owned(),
            ));
        };
        let canonical_user_dir = fs::canonicalize(&user_dir).map_err(|_| {
            ServiceError::Config(format!("no personal copy found for `{normalized}`"))
        })?;
        let candidates = find_user_theme_files(&canonical_user_dir, normalized);
        if candidates.is_empty() {
            return Err(ServiceError::Config(format!(
                "no personal copy found for `{normalized}`"
            )));
        }
        candidates
            .iter()
            .map(|candidate| validate_target(candidate, &canonical_user_dir, normalized))
            .collect()
    }
}

fn guard_theme_file_strict(path: &Path) -> Result<(), ServiceError> {
    if !path.is_file() {
        return Ok(());
    }
    ThemeOverride::from_toml_file(path)
        .map(|_| ())
        .map_err(|err| {
            ServiceError::Config(format!(
                "refusing to overwrite invalid theme file `{}`: {err}",
                path.display()
            ))
        })
}

fn find_existing_user_theme(user_dir: &Path, slug: &str) -> Option<PathBuf> {
    fs::canonicalize(user_dir)
        .ok()
        .and_then(|canon| find_user_theme_files(&canon, slug).into_iter().next())
}

fn cleanup_dir(dir: Option<&Path>) {
    if let Some(path) = dir {
        let _ = fs::remove_dir_all(path);
    }
}

fn rollback_cloned_files(final_toml: &Path, committed_wp_dir: Option<&Path>) {
    let _ = fs::remove_file(final_toml);
    cleanup_dir(committed_wp_dir);
}

fn stage_validated_theme_toml(
    user_dir: &Path,
    slug: &str,
    doc: &ThemeOverride,
) -> Result<PathBuf, ServiceError> {
    let seq = STAGE_TOML_COUNTER.fetch_add(1, Ordering::Relaxed);
    let staged = user_dir.join(format!(".{slug}.stage-{}-{seq}.toml", std::process::id()));
    ThemeStore::write_theme_override_file(&staged, doc)?;
    if let Err(err) = ThemeOverride::from_toml_file(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(ServiceError::Token(err));
    }
    Ok(staged)
}
