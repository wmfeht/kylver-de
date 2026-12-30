// SPDX-License-Identifier: MIT

use super::{FitChoice, TokensAction, TokensApp};
use kylver_tokens::{
    ThemeWallpaperSelection, WallpaperEntry, WallpaperFit, WallpaperState,
    discover_wallpapers_in_dirs, format_wallpaper_label, is_supported_wallpaper_path,
    normalize_theme_slug,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use tear_host::Choice;

impl TokensApp {
    pub(super) fn persist_wallpaper(
        &mut self,
        theme: String,
        img: Option<String>,
        fit: Option<FitChoice>,
    ) {
        let fit_val = fit.map(WallpaperFit::from);
        let before = self.user_toml_corrupt.then(|| self.wallpaper_file_pair());
        let result = self
            .store
            .persist_user_wallpaper(&theme, img.as_deref(), fit_val);
        if let Some(files) = before {
            self.check_corrupt_wallpaper_write(files, result);
            return;
        }
        if let Err(e) = result {
            self.err = Some((
                "persist-wallpaper".to_owned(),
                format!("persist_user_wallpaper failed: {e}"),
            ));
            return;
        }
        self.verify_persisted_wallpaper(&theme, img.as_deref(), fit_val);
    }

    fn wallpaper_file_pair(&self) -> [Result<Vec<u8>, std::io::ErrorKind>; 2] {
        [&self.user_path, &self.wallpaper_state_path]
            .map(|path| fs::read(path).map_err(|error| error.kind()))
    }

    fn check_corrupt_wallpaper_write(
        &mut self,
        before: [Result<Vec<u8>, std::io::ErrorKind>; 2],
        result: Result<(), kylver_tokens::TokenError>,
    ) {
        let unchanged = before == self.wallpaper_file_pair()
            && before[0].is_ok()
            && matches!(before[1], Ok(_) | Err(std::io::ErrorKind::NotFound));
        if !unchanged {
            self.err = Some((
                "corrupt-wallpaper-files".to_owned(),
                "expected unchanged theme and wallpaper files after rejection".to_owned(),
            ));
            return;
        }
        self.check_corrupt_write(result);
    }

    fn verify_persisted_wallpaper(
        &mut self,
        theme: &str,
        img: Option<&str>,
        fit_val: Option<WallpaperFit>,
    ) {
        let state = WallpaperState::load_from_file(&self.wallpaper_state_path);
        let slug = normalize_theme_slug(theme);
        if slug.is_empty() {
            return;
        }
        match img.map(str::trim).filter(|s| !s.is_empty()) {
            Some(expected_path) => {
                self.check_saved_entry(state.get(&slug), &slug, (expected_path, fit_val));
            }
            None => self.check_cleared_entry(&state, &slug),
        }
    }

    fn check_saved_entry(
        &mut self,
        entry: Option<&ThemeWallpaperSelection>,
        slug: &str,
        expected: (&str, Option<WallpaperFit>),
    ) {
        let Some(entry) = entry else {
            self.err = Some((
                "wallpaper-state-persisted".to_owned(),
                format!("wallpaper for {slug} missing after persist"),
            ));
            return;
        };
        self.check_selection(entry, expected.0, expected.1);
    }

    fn check_cleared_entry(&mut self, state: &WallpaperState, slug: &str) {
        let Some(entry) = state.get(slug) else {
            return;
        };
        if !entry.cleared || !entry.path.is_empty() {
            self.err = Some((
                "wallpaper-state-cleared".to_owned(),
                format!("wallpaper for {slug} was not cleared: {entry:?}"),
            ));
        }
    }

    fn check_selection(
        &mut self,
        entry: &ThemeWallpaperSelection,
        expected_path: &str,
        fit_val: Option<WallpaperFit>,
    ) {
        if entry.path != expected_path {
            self.err = Some((
                "wallpaper-state-path-match".to_owned(),
                format!(
                    "expected wallpaper path {expected_path:?}, got {:?}",
                    entry.path
                ),
            ));
        }
        if let Some(expected_fit) = fit_val
            && entry.fit != expected_fit
        {
            self.err = Some((
                "wallpaper-state-fit-match".to_owned(),
                format!(
                    "expected wallpaper fit {expected_fit:?}, got {:?}",
                    entry.fit
                ),
            ));
        }
    }

    fn relative(&self, p: &Path) -> String {
        p.strip_prefix(&self.wallpaper_root)
            .unwrap_or(p)
            .display()
            .to_string()
    }

    pub(super) fn check_discovery(
        &self,
        active_theme: Option<String>,
        include_all: bool,
    ) -> Result<(), (String, String)> {
        let entries = discover_wallpapers_in_dirs(
            std::slice::from_ref(&self.wallpaper_root),
            active_theme.as_deref(),
            include_all,
        );
        let seen_paths = self.check_entries(&entries)?;
        if include_all {
            self.check_all(&entries, &seen_paths, active_theme.as_deref())?;
        }
        if let Some(active) = active_theme {
            self.check_active(&active, include_all, &seen_paths)?;
        }
        Ok(())
    }

    fn check_entries(
        &self,
        entries: &[WallpaperEntry],
    ) -> Result<BTreeSet<PathBuf>, (String, String)> {
        let mut seen_paths = BTreeSet::new();
        for entry in entries {
            if !seen_paths.insert(entry.path.clone()) {
                return Err((
                    "wallpaper-no-duplicates".to_owned(),
                    format!(
                        "duplicate wallpaper entry: {:?}",
                        self.relative(&entry.path)
                    ),
                ));
            }
            if !is_supported_wallpaper_path(&entry.path) {
                return Err((
                    "wallpaper-supported-ext".to_owned(),
                    format!(
                        "unsupported wallpaper extension discovered: {:?}",
                        self.relative(&entry.path)
                    ),
                ));
            }
            if entry.filename.starts_with('.') {
                return Err((
                    "wallpaper-no-hidden".to_owned(),
                    format!("hidden file discovered: {}", entry.filename),
                ));
            }
            if entry.label.is_empty() {
                return Err((
                    "wallpaper-non-empty-label".to_owned(),
                    format!("empty label for {:?}", self.relative(&entry.path)),
                ));
            }
            let _ = format_wallpaper_label(&entry.path);
        }
        Ok(seen_paths)
    }

    fn check_all(
        &self,
        entries: &[WallpaperEntry],
        seen_paths: &BTreeSet<PathBuf>,
        active_theme: Option<&str>,
    ) -> Result<(), (String, String)> {
        let got_rels: Vec<String> = entries.iter().map(|e| self.relative(&e.path)).collect();
        for (slug, path) in &self.seeded_wallpapers {
            let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if !seen_paths.contains(&canonical) {
                return Err((
                    "wallpaper-include-all-complete".to_owned(),
                    format!(
                        "discover_wallpapers_in_dirs(active={active_theme:?}, include_all=true) missed seeded wallpaper {:?} (theme_slug={slug:?}); got {got_rels:?}",
                        self.relative(path)
                    ),
                ));
            }
        }
        Ok(())
    }

    fn check_active(
        &self,
        active: &str,
        include_all: bool,
        seen_paths: &BTreeSet<PathBuf>,
    ) -> Result<(), (String, String)> {
        let active_slug = normalize_theme_slug(active);
        for (slug, path) in &self.seeded_wallpapers {
            if slug == &active_slug {
                let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
                if !seen_paths.contains(&canonical) {
                    return Err((
                        "wallpaper-active-theme-found".to_owned(),
                        format!(
                            "discover_wallpapers_in_dirs(active={active:?}, include_all={include_all}) missed active-theme wallpaper {:?} (normalized slug {slug:?})",
                            self.relative(path)
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

pub(super) fn choices(out: &mut Vec<Choice<TokensAction>>) {
    for (theme, img, fit) in [
        ("nord", Some("/tmp/fjord.jpg"), Some(FitChoice::Contain)),
        ("everforest", Some("/tmp/pines.png"), None),
        ("nord", None, None),
        ("tokyo-night", Some("   "), Some(FitChoice::Stretch)),
    ] {
        out.push(Choice::exact(TokensAction::PersistWallpaper {
            theme: theme.to_owned(),
            img: img.map(str::to_owned),
            fit,
        }));
    }

    for active in [
        None,
        Some("nord"),
        Some("tokyo-night"),
        Some("everforest"),
        Some("gruvbox-dark"),
    ] {
        for include_all in [false, true] {
            out.push(Choice::exact(TokensAction::CheckWallpaperDiscovery {
                active_theme: active.map(str::to_owned),
                include_all,
            }));
        }
    }
}
