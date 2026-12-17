// SPDX-License-Identifier: MIT

//! Bounded artwork downloads, validation and cache resolution.
use super::{MediaService, MediaState};
use crate::config::{kylver_cache_dir, write_file_atomic};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime};

const REMOTE_ART_MAX_BYTES: usize = 4 * 1024 * 1024;
const REMOTE_ART_MAX_SIDE: u32 = 4096;
const REMOTE_ART_TIMEOUT: Duration = Duration::from_secs(5);
const REMOTE_ART_RETRY_COOLDOWN: Duration = Duration::from_secs(300);
const MAX_CACHED_ART_FILES: usize = 32;
const MAX_ART_CACHE_ENTRIES: usize = 128;

#[derive(Clone, Debug)]
pub(super) enum ArtCacheEntry {
    Pending,
    Ready(PathBuf),
    Failed(Instant),
}

/// Returns `true` if `url` is a remote HTTP/HTTPS artwork URL that needs local caching before
/// native UI image rendering.
#[must_use]
pub fn is_remote_art_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

pub(super) fn default_art_cache_dir() -> PathBuf {
    kylver_cache_dir()
        .map(|d| d.join("mpris-art"))
        .unwrap_or_else(|| std::env::temp_dir().join("kylver-mpris-art"))
}

/// Deterministic, path-traversal-safe cache path for a remote album art URL.
#[must_use]
pub fn remote_art_cache_path(cache_dir: &Path, url: &str) -> PathBuf {
    const FNV_OFFSET_A: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_OFFSET_B: u64 = 0x8422_2325_cbf2_9ce4;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut h1 = FNV_OFFSET_A;
    let mut h2 = FNV_OFFSET_B;
    for &b in url.as_bytes() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(FNV_PRIME);
        h2 = h2.wrapping_mul(FNV_PRIME);
        h2 ^= u64::from(b).wrapping_add(0x9e);
    }
    cache_dir.join(format!("art-{h1:016x}{h2:016x}.img"))
}

pub(super) fn validate_remote_art_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("empty response body".to_owned());
    }
    if bytes.len() > REMOTE_ART_MAX_BYTES {
        return Err(format!("artwork exceeds {REMOTE_ART_MAX_BYTES} byte limit"));
    }
    let limits = artwork_limits();
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("failed to probe image format: {e}"))?;
    reader.limits(limits);
    if reader.format().is_none() {
        return Err("unrecognized image format".to_owned());
    }
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("failed to read image dimensions: {e}"))?;
    let valid_side = 1..=REMOTE_ART_MAX_SIDE;
    if !valid_side.contains(&w) || !valid_side.contains(&h) {
        return Err(format!(
            "artwork dimensions {w}x{h} outside 1..={REMOTE_ART_MAX_SIDE}"
        ));
    }
    Ok(())
}

fn artwork_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(REMOTE_ART_MAX_SIDE);
    limits.max_image_height = Some(REMOTE_ART_MAX_SIDE);
    limits.max_alloc = Some((REMOTE_ART_MAX_BYTES * 4) as u64);
    limits
}

fn cached_image(entry: std::fs::DirEntry) -> Option<(SystemTime, PathBuf)> {
    let path = entry.path();
    if path.extension().and_then(|e| e.to_str()) != Some("img") {
        return None;
    }
    let meta = entry.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    Some((mtime, path))
}

fn prune_art_cache_dir(cache_dir: &Path, max_files: usize) {
    if cache_dir.as_os_str().is_empty() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut files: Vec<_> = entries.flatten().filter_map(cached_image).collect();
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(mtime, _)| *mtime);
    let remove_count = files.len().saturating_sub(max_files);
    for (_, path) in files.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(path);
    }
}

pub(super) fn fetch_and_cache_remote_art(url: &str, cache_dir: &Path) -> Result<PathBuf, String> {
    if cache_dir.as_os_str().is_empty() {
        return Err("remote art cache directory is empty".to_owned());
    }
    if !is_remote_art_url(url) {
        return Err("unsupported artwork URL scheme".to_owned());
    }
    let target = remote_art_cache_path(cache_dir, url);
    if target.is_file() {
        return Ok(target);
    }

    let agent = artwork_agent();

    let response = agent
        .get(url)
        .call()
        .map_err(|e| format!("HTTP fetch failed: {e}"))?;

    let mut body = response
        .into_body()
        .into_reader()
        .take((REMOTE_ART_MAX_BYTES + 1) as u64);
    let mut bytes = Vec::with_capacity(64 * 1024);
    body.read_to_end(&mut bytes)
        .map_err(|e| format!("failed to read artwork body: {e}"))?;

    validate_remote_art_bytes(&bytes)?;

    write_file_atomic(&target, &bytes).map_err(|e| format!("failed to cache art file: {e}"))?;
    prune_art_cache_dir(cache_dir, MAX_CACHED_ART_FILES);
    Ok(target)
}

fn artwork_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(REMOTE_ART_TIMEOUT))
        .max_redirects(3)
        .http_status_as_error(true)
        .build()
        .new_agent()
}

impl ArtCacheEntry {
    fn is_current(&self) -> bool {
        match self {
            Self::Pending => true,
            Self::Ready(p) => p.is_file(),
            Self::Failed(at) => at.elapsed() < REMOTE_ART_RETRY_COOLDOWN,
        }
    }
}

impl MediaState {
    pub(super) fn resolve_art_url(
        &mut self,
        raw_url: Option<&str>,
        to_fetch: &mut Vec<String>,
    ) -> Option<String> {
        let trimmed = raw_url?.trim();
        if trimmed.is_empty() {
            return None;
        }
        if !is_remote_art_url(trimmed) {
            return Some(trimmed.to_owned());
        }
        if self.art_cache_dir.as_os_str().is_empty() {
            return None;
        }

        self.resolve_remote_art(trimmed, to_fetch)
    }

    fn resolve_remote_art(&mut self, trimmed: &str, to_fetch: &mut Vec<String>) -> Option<String> {
        if let Some(entry) = self.art_cache.get(trimmed).filter(|e| e.is_current()) {
            return match entry {
                ArtCacheEntry::Ready(path) => Some(format!("file://{}", path.display())),
                ArtCacheEntry::Pending | ArtCacheEntry::Failed(_) => None,
            };
        }

        let disk_path = remote_art_cache_path(&self.art_cache_dir, trimmed);
        if disk_path.is_file() {
            self.art_cache
                .insert(trimmed.to_owned(), ArtCacheEntry::Ready(disk_path.clone()));
            return Some(format!("file://{}", disk_path.display()));
        }

        self.prune_art_entries();
        self.art_cache
            .insert(trimmed.to_owned(), ArtCacheEntry::Pending);
        to_fetch.push(trimmed.to_owned());
        None
    }

    fn prune_art_entries(&mut self) {
        if self.art_cache.len() >= MAX_ART_CACHE_ENTRIES {
            self.art_cache.retain(|_, entry| entry.is_current());
            if self.art_cache.len() >= MAX_ART_CACHE_ENTRIES {
                self.art_cache
                    .retain(|_, entry| matches!(entry, ArtCacheEntry::Pending));
            }
        }
    }
}

impl MediaService {
    pub(super) fn spawn_art_downloads(
        &self,
        rt: &tokio::runtime::Handle,
        running: &Arc<AtomicBool>,
        urls: Vec<String>,
    ) {
        for url in urls {
            if !running.load(Ordering::Acquire) {
                break;
            }
            let service = self.clone();
            let running = Arc::clone(running);
            let cache_dir = {
                service
                    .inner
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .art_cache_dir
                    .clone()
            };
            rt.spawn(async move {
                let url_for_fetch = url.clone();
                let fetch_res = tokio::task::spawn_blocking(move || {
                    fetch_and_cache_remote_art(&url_for_fetch, &cache_dir)
                })
                .await;

                if !running.load(Ordering::Acquire) {
                    return;
                }

                let updated = {
                    let mut guard = service
                        .inner
                        .state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match fetch_res {
                        Ok(Ok(path)) => {
                            guard.art_cache.insert(url, ArtCacheEntry::Ready(path));
                        }
                        Ok(Err(err)) => {
                            tracing::debug!(url = %url, error = %err, "failed to fetch remote MPRIS album art");
                            guard
                                .art_cache
                                .insert(url, ArtCacheEntry::Failed(Instant::now()));
                        }
                        Err(err) => {
                            tracing::debug!(url = %url, error = %err, "MPRIS art fetch task failed");
                            guard
                                .art_cache
                                .insert(url, ArtCacheEntry::Failed(Instant::now()));
                        }
                    }
                    guard.rebuild_snapshot().then(|| guard.snapshot.clone())
                };
                if let Some(snap) = updated {
                    service.notify_change(snap);
                }
            });
        }
    }
}
