// SPDX-License-Identifier: MIT

//! Ordered, canonical wallpaper discovery for a catalog entry.

use super::*;

impl ThemeService {
    pub(super) fn theme_matched_wallpaper_paths(&self, info: &ThemeCatalogInfo) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        if validate_theme_slug(&info.slug).is_ok() {
            for root in self.store.wallpaper_dirs() {
                paths.extend(
                    themed_wallpapers(root, &info.slug).filter(|file| seen.insert(file.clone())),
                );
            }
        }

        // An explicit wallpaper may live outside the roots. Don't reorder a duplicate.
        if let Some(file) = info
            .tokens
            .wallpaper
            .as_deref()
            .and_then(explicit_wallpaper)
            && seen.insert(file.clone())
        {
            paths.insert(0, file);
        }
        paths
    }
}

fn explicit_wallpaper(value: &str) -> Option<PathBuf> {
    let path = Path::new(value.trim());
    if !path.is_absolute() {
        return None;
    }
    resolve_wallpaper(path, None)
}

fn is_descendant(path: &Path, root: &Path) -> bool {
    path.starts_with(root) && path != root
}

fn resolve_wallpaper(path: &Path, root: Option<&Path>) -> Option<PathBuf> {
    let file = std::fs::canonicalize(path).ok()?;
    if root.is_some_and(|root| !is_descendant(&file, root)) {
        return None;
    }
    if !file.is_file() || !is_supported_wallpaper_path(&file) {
        return None;
    }
    Some(file)
}

fn themed_wallpapers(root: &Path, slug: &str) -> impl Iterator<Item = PathBuf> {
    themed_entries(root, slug)
        .into_iter()
        .flat_map(|(root, entries)| {
            sorted_candidates(entries)
                .into_iter()
                .filter_map(move |(_, path)| resolve_wallpaper(&path, Some(&root)))
        })
}

fn themed_entries(root: &Path, slug: &str) -> Option<(PathBuf, std::fs::ReadDir)> {
    let canonical_root = std::fs::canonicalize(root).ok()?;
    if !canonical_root.is_dir() {
        return None;
    }
    let dir = std::fs::canonicalize(root.join(slug)).ok()?;
    if !is_descendant(&dir, &canonical_root) || !dir.is_dir() {
        return None;
    }
    Some((canonical_root, std::fs::read_dir(dir).ok()?))
}

fn sorted_candidates(entries: std::fs::ReadDir) -> Vec<(String, PathBuf)> {
    let mut candidates: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?.to_owned();
            if name.starts_with('.') {
                return None;
            }
            Some((name, path))
        })
        .collect();
    candidates.sort_by(|(a_name, _), (b_name, _)| {
        a_name
            .to_ascii_lowercase()
            .cmp(&b_name.to_ascii_lowercase())
            .then_with(|| a_name.cmp(b_name))
    });
    candidates
}
