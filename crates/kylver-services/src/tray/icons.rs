// SPDX-License-Identifier: MIT

use super::*;

#[derive(Clone, Copy, Debug, Default)]
pub struct SniIconInput<'a> {
    pub status: TrayStatus,
    pub icon_name: Option<&'a str>,
    pub attention_icon_name: Option<&'a str>,
    pub icon_theme_path: Option<&'a str>,
    pub icon_pixmaps: Option<&'a [(i32, i32, Vec<u8>)]>,
    pub attention_icon_pixmaps: Option<&'a [(i32, i32, Vec<u8>)]>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedTrayIcon {
    pub icon_path: Option<String>,
    pub is_symbolic: bool,
    pub pixmap: Option<TrayPixmapMeta>,
}

#[must_use]
pub fn resolve_sni_icon(
    input: &SniIconInput<'_>,
    icon_dirs: &[PathBuf],
    active_themes: &[String],
    cache_dir: &Path,
) -> ResolvedTrayIcon {
    let named = |name: Option<&str>| {
        let name = nonblank(name)?;
        let path =
            resolve_xdg_icon_with_themes(name, input.icon_theme_path, icon_dirs, active_themes)?;
        let path = path.to_string_lossy().into_owned();
        Some((is_symbolic_icon(name) || is_symbolic_icon(&path), path))
    };
    let mut result = ResolvedTrayIcon::default();
    if input.status == TrayStatus::NeedsAttention {
        result.resolve_or_cache(
            named(input.attention_icon_name),
            input.attention_icon_pixmaps,
            cache_dir,
        );
    }
    if result.icon_path.is_none()
        && let Some((symbolic, path)) = named(input.icon_name)
    {
        result.icon_path = Some(path);
        result.is_symbolic = symbolic;
    }
    result.finish(input, cache_dir);
    result
}

fn nonblank(name: Option<&str>) -> Option<&str> {
    name.filter(|s| !s.trim().is_empty())
}

fn fallback_name<'a>(input: &SniIconInput<'a>) -> Option<&'a str> {
    if input.status == TrayStatus::NeedsAttention {
        nonblank(input.attention_icon_name).or_else(|| nonblank(input.icon_name))
    } else {
        nonblank(input.icon_name)
    }
}

impl ResolvedTrayIcon {
    fn finish(&mut self, input: &SniIconInput<'_>, cache_dir: &Path) {
        if self.icon_path.is_none() {
            self.cache_best(input.icon_pixmaps, cache_dir);
        } else if self.pixmap.as_ref().is_none_or(|m| !m.has_pixels)
            && let Some(meta) = input.icon_pixmaps.and_then(select_best_pixmap)
        {
            self.pixmap = Some(meta);
        }
        if self.icon_path.is_none() {
            self.is_symbolic = fallback_name(input).is_some_and(is_symbolic_icon);
        }
    }

    fn resolve_or_cache(
        &mut self,
        named: Option<(bool, String)>,
        pixmaps: Option<&[(i32, i32, Vec<u8>)]>,
        cache_dir: &Path,
    ) {
        if let Some((symbolic, path)) = named {
            self.icon_path = Some(path);
            self.is_symbolic = symbolic;
        } else {
            self.cache_best(pixmaps, cache_dir);
        }
    }

    fn cache_best(&mut self, pixmaps: Option<&[(i32, i32, Vec<u8>)]>, cache_dir: &Path) {
        let Some(best) = pixmaps.and_then(select_best_pixmap_entry) else {
            return;
        };
        let meta = pixmap::ArgbPixmap::from(best).metadata();
        if meta.has_pixels {
            match cache_pixmap_png(cache_dir, best.0, best.1, &best.2) {
                Ok(path) => self.icon_path = Some(path.to_string_lossy().into_owned()),
                Err(err) => tracing::debug!(error = %err, "failed to cache SNI pixmap PNG"),
            }
        }
        if self.icon_path.is_some() || self.pixmap.is_none() {
            self.pixmap = Some(meta);
        }
    }
}

#[must_use]
pub fn select_best_pixmap_entry(pixmaps: &[(i32, i32, Vec<u8>)]) -> Option<&(i32, i32, Vec<u8>)> {
    pixmaps
        .iter()
        .filter(|(w, h, data)| *w > 0 && *h > 0 && !data.is_empty())
        .min_by_key(|entry| pixmap::ArgbPixmap::from(*entry).selection_rank())
}

#[must_use]
pub fn select_best_pixmap(pixmaps: &[(i32, i32, Vec<u8>)]) -> Option<TrayPixmapMeta> {
    let best = select_best_pixmap_entry(pixmaps)?;
    Some(pixmap::ArgbPixmap::from(best).metadata())
}
