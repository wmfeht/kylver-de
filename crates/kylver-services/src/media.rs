//! MPRIS2 media player service (`org.mpris.MediaPlayer2.*`) over `zbus` with bounded remote
//! album-art caching.

use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::zvariant::OwnedValue;
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;
use crate::config::{kylver_cache_dir, write_file_atomic};

/// Well-known D-Bus name prefix for MPRIS2 media players.
pub const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
/// Standard MPRIS2 D-Bus object path.
pub const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
/// Root MPRIS2 D-Bus interface name.
pub const MPRIS_ROOT_INTERFACE: &str = "org.mpris.MediaPlayer2";
/// MPRIS2 Player D-Bus interface name.
pub const MPRIS_PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";

const REMOTE_ART_MAX_BYTES: usize = 4 * 1024 * 1024;
const REMOTE_ART_MAX_SIDE: u32 = 4096;
const REMOTE_ART_TIMEOUT: Duration = Duration::from_secs(5);
const REMOTE_ART_RETRY_COOLDOWN: Duration = Duration::from_secs(300);
const MAX_CACHED_ART_FILES: usize = 32;
const MAX_ART_CACHE_ENTRIES: usize = 128;

/// Canonical MPRIS2 `PlaybackStatus`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlaybackStatus {
    /// Player is actively playing media.
    Playing,
    /// Player is paused.
    Paused,
    /// Player is stopped or idle.
    #[default]
    Stopped,
}

impl PlaybackStatus {
    /// Parses an MPRIS `PlaybackStatus` string.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "playing" => Self::Playing,
            "paused" => Self::Paused,
            _ => Self::Stopped,
        }
    }

    const fn rank_weight(self) -> u8 {
        match self {
            Self::Playing => 3,
            Self::Paused => 2,
            Self::Stopped => 1,
        }
    }
}

/// Snapshot of a single discovered MPRIS2 media player.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MprisPlayer {
    /// Full D-Bus name (e.g. `org.mpris.MediaPlayer2.spotify`).
    pub bus_name: String,
    /// Short stable identifier derived from `bus_name` (e.g. `spotify`).
    pub key: String,
    /// Human-readable `Identity` property (e.g. `"Spotify"`).
    pub identity: String,
    /// Current playback state.
    pub playback_status: PlaybackStatus,
    /// Current track title (`xesam:title`).
    pub title: String,
    /// Current track artist(s) (`xesam:artist`).
    pub artist: String,
    /// Current album name (`xesam:album`).
    pub album: String,
    /// Resolved local artwork URI (`file://...`) or `None` while pending/absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub art_url: Option<String>,
    /// Whether the player accepts `Play`.
    pub can_play: bool,
    /// Whether the player accepts `Pause`.
    pub can_pause: bool,
    /// Whether the player accepts `Next`.
    pub can_go_next: bool,
    /// Whether the player accepts `Previous`.
    pub can_go_previous: bool,
    /// Whether the player accepts transport controls.
    pub can_control: bool,
    /// `true` for multiplexer/proxy players such as `playerctld`.
    pub is_proxy: bool,
    /// `true` when matched against a running PipeWire audio playback stream.
    pub has_active_audio_stream: bool,
}

impl MprisPlayer {
    /// Returns `true` if the player exposes at least a non-empty track title or artist.
    #[must_use]
    pub fn has_metadata(&self) -> bool {
        !self.title.trim().is_empty() || !self.artist.trim().is_empty()
    }
}

/// Aggregated MPRIS2 media state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaSnapshot {
    /// Whether the session D-Bus MPRIS watcher is active.
    pub available: bool,
    /// Key of the active/selected player, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_key: Option<String>,
    /// Currently active/selected player snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<MprisPlayer>,
    /// All discovered players in priority order.
    pub players: Vec<MprisPlayer>,
}

/// Derives the short player key from an `org.mpris.MediaPlayer2.*` bus name.
#[must_use]
pub fn player_key_from_bus_name(bus_name: &str) -> String {
    bus_name
        .strip_prefix(MPRIS_PREFIX)
        .unwrap_or(bus_name)
        .to_owned()
}

/// Returns `true` if `bus_name` belongs to an MPRIS proxy/multiplexer that should be deprioritized
/// behind real players (e.g. `playerctld`).
#[must_use]
pub fn is_proxy_player(bus_name: &str) -> bool {
    let lower = bus_name.to_ascii_lowercase();
    lower.contains("playerctld") || lower.contains("plasma-browser-integration")
}

/// Returns `true` when `player` matches any active PipeWire playback application name.
#[must_use]
pub fn matches_active_audio_stream(player: &MprisPlayer, active_audio_apps: &[String]) -> bool {
    if active_audio_apps.is_empty() {
        return false;
    }
    let key_base = player
        .key
        .split('.')
        .next()
        .unwrap_or(&player.key)
        .to_ascii_lowercase();
    let ident_lower = player.identity.to_ascii_lowercase();
    active_audio_apps.iter().any(|app| {
        let app_lower = app.trim().to_ascii_lowercase();
        !app_lower.is_empty()
            && (app_lower == key_base
                || app_lower == ident_lower
                || app_lower.contains(&key_base)
                || key_base.contains(&app_lower)
                || (!ident_lower.is_empty()
                    && (app_lower.contains(&ident_lower) || ident_lower.contains(&app_lower))))
    })
}

/// Sorts MPRIS players by priority:
/// 1. Real players ahead of proxies (`playerctld`).
/// 2. Active `Playing` > `Paused` > `Stopped`.
/// 3. Players with an active PipeWire playback stream ahead of silent ones.
/// 4. Players with non-empty metadata (`title` or `artist`).
/// 5. Deterministic tie-breaker by `key`.
#[must_use]
pub fn rank_players(players: &[MprisPlayer], active_audio_apps: &[String]) -> Vec<MprisPlayer> {
    let mut ranked: Vec<MprisPlayer> = players
        .iter()
        .cloned()
        .map(|mut p| {
            p.is_proxy = p.is_proxy || is_proxy_player(&p.bus_name);
            p.has_active_audio_stream =
                p.has_active_audio_stream || matches_active_audio_stream(&p, active_audio_apps);
            p
        })
        .collect();

    ranked.sort_by(|a, b| {
        let a_score = (
            !a.is_proxy,
            a.playback_status.rank_weight(),
            a.has_active_audio_stream,
            a.has_metadata(),
        );
        let b_score = (
            !b.is_proxy,
            b.playback_status.rank_weight(),
            b.has_active_audio_stream,
            b.has_metadata(),
        );
        b_score
            .cmp(&a_score)
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.bus_name.cmp(&b.bus_name))
    });
    ranked
}

/// Selects the active player from a ranked list, honoring manual `selected_key` when still present.
#[must_use]
pub fn choose_active_player(
    ranked: &[MprisPlayer],
    selected_key: Option<&str>,
) -> Option<MprisPlayer> {
    if let Some(wanted) = selected_key
        && let Some(found) = ranked
            .iter()
            .find(|p| p.key == wanted || p.bus_name == wanted)
    {
        return Some(found.clone());
    }
    ranked.first().cloned()
}

#[derive(Clone, Debug)]
enum ArtCacheEntry {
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

fn default_art_cache_dir() -> PathBuf {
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

fn validate_remote_art_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("empty response body".to_owned());
    }
    if bytes.len() > REMOTE_ART_MAX_BYTES {
        return Err(format!("artwork exceeds {REMOTE_ART_MAX_BYTES} byte limit"));
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(REMOTE_ART_MAX_SIDE);
    limits.max_image_height = Some(REMOTE_ART_MAX_SIDE);
    limits.max_alloc = Some((REMOTE_ART_MAX_BYTES * 4) as u64);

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
    if w == 0 || h == 0 || w > REMOTE_ART_MAX_SIDE || h > REMOTE_ART_MAX_SIDE {
        return Err(format!(
            "artwork dimensions {w}x{h} outside 1..={REMOTE_ART_MAX_SIDE}"
        ));
    }
    Ok(())
}

fn prune_art_cache_dir(cache_dir: &Path, max_files: usize) {
    if cache_dir.as_os_str().is_empty() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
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
        })
        .collect();
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(mtime, _)| *mtime);
    let remove_count = files.len().saturating_sub(max_files);
    for (_, path) in files.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(path);
    }
}

fn fetch_and_cache_remote_art(url: &str, cache_dir: &Path) -> Result<PathBuf, String> {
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

    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(REMOTE_ART_TIMEOUT))
        .max_redirects(3)
        .http_status_as_error(true)
        .build()
        .new_agent();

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

struct MediaState {
    available: bool,
    raw_players: BTreeMap<String, MprisPlayer>,
    selected_key: Option<String>,
    active_audio_apps: Vec<String>,
    art_cache_dir: PathBuf,
    art_cache: HashMap<String, ArtCacheEntry>,
    snapshot: MediaSnapshot,
}

impl MediaState {
    fn new(art_cache_dir: PathBuf) -> Self {
        Self {
            available: false,
            raw_players: BTreeMap::new(),
            selected_key: None,
            active_audio_apps: Vec::new(),
            art_cache_dir,
            art_cache: HashMap::new(),
            snapshot: MediaSnapshot::default(),
        }
    }

    fn resolve_art_url(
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

        if let Some(entry) = self.art_cache.get(trimmed) {
            match entry {
                ArtCacheEntry::Ready(path) if path.is_file() => {
                    return Some(format!("file://{}", path.display()));
                }
                ArtCacheEntry::Ready(_) => {}
                ArtCacheEntry::Pending => return None,
                ArtCacheEntry::Failed(at) if at.elapsed() < REMOTE_ART_RETRY_COOLDOWN => {
                    return None;
                }
                ArtCacheEntry::Failed(_) => {}
            }
        }

        let disk_path = remote_art_cache_path(&self.art_cache_dir, trimmed);
        if disk_path.is_file() {
            self.art_cache
                .insert(trimmed.to_owned(), ArtCacheEntry::Ready(disk_path.clone()));
            return Some(format!("file://{}", disk_path.display()));
        }

        if self.art_cache.len() >= MAX_ART_CACHE_ENTRIES {
            self.art_cache.retain(|_, entry| match entry {
                ArtCacheEntry::Pending => true,
                ArtCacheEntry::Ready(p) => p.is_file(),
                ArtCacheEntry::Failed(at) => at.elapsed() < REMOTE_ART_RETRY_COOLDOWN,
            });
            if self.art_cache.len() >= MAX_ART_CACHE_ENTRIES {
                self.art_cache
                    .retain(|_, entry| matches!(entry, ArtCacheEntry::Pending));
            }
        }
        self.art_cache
            .insert(trimmed.to_owned(), ArtCacheEntry::Pending);
        to_fetch.push(trimmed.to_owned());
        None
    }

    fn rebuild_snapshot_with_pending(&mut self) -> (bool, Vec<String>) {
        let mut pending_art = Vec::new();
        let list: Vec<MprisPlayer> = self
            .raw_players
            .values()
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .map(|mut p| {
                p.art_url = self.resolve_art_url(p.art_url.as_deref(), &mut pending_art);
                p
            })
            .collect();
        let ranked = rank_players(&list, &self.active_audio_apps);
        if let Some(sel) = self.selected_key.as_deref()
            && !ranked.iter().any(|p| p.key == sel || p.bus_name == sel)
        {
            self.selected_key = None;
        }
        let active = choose_active_player(&ranked, self.selected_key.as_deref());
        let active_key = active.as_ref().map(|p| p.key.clone());
        let next = MediaSnapshot {
            available: self.available,
            active_key,
            active,
            players: ranked,
        };
        let changed = if self.snapshot != next {
            self.snapshot = next;
            true
        } else {
            false
        };
        (changed, pending_art)
    }

    fn rebuild_snapshot(&mut self) -> bool {
        self.rebuild_snapshot_with_pending().0
    }
}

struct MediaServiceInner {
    state: RwLock<MediaState>,
    connection: AsyncMutex<Option<Connection>>,
}

/// Reactive MPRIS2 service tracking all desktop media players and routing transport commands.
#[derive(Clone)]
pub struct MediaService {
    inner: Arc<MediaServiceInner>,
}

impl MediaService {
    /// Creates an offline [`MediaService`] without connecting to D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self::offline_with_cache_dir(default_art_cache_dir())
    }

    /// Creates an offline [`MediaService`] backed by an explicit album art cache directory.
    #[must_use]
    pub fn offline_with_cache_dir(art_cache_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(MediaServiceInner {
                state: RwLock::new(MediaState::new(art_cache_dir)),
                connection: AsyncMutex::new(None),
            }),
        }
    }

    fn spawn_art_downloads(
        &self,
        rt: &tokio::runtime::Handle,
        running: &Arc<AtomicBool>,
        on_change: &Arc<dyn Fn(MediaSnapshot) + Send + Sync>,
        urls: Vec<String>,
    ) {
        for url in urls {
            if !running.load(Ordering::Acquire) {
                break;
            }
            let service = self.clone();
            let running = Arc::clone(running);
            let on_change = Arc::clone(on_change);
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
                    on_change(snap);
                }
            });
        }
    }

    /// Returns a cloned copy of the latest [`MediaSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> MediaSnapshot {
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot
            .clone()
    }

    /// Replaces the tracked players directly (useful for headless tests).
    pub fn set_players(&self, players: Vec<MprisPlayer>, available: bool) -> MediaSnapshot {
        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.available = available;
        guard.raw_players.clear();
        for p in players {
            guard.raw_players.insert(p.bus_name.clone(), p);
        }
        guard.rebuild_snapshot();
        guard.snapshot.clone()
    }

    /// Updates active PipeWire playback app names used to boost actively outputting MPRIS players.
    /// Returns `Some(MediaSnapshot)` if the ranking or active player changed.
    pub fn set_active_audio_apps(&self, apps: Vec<String>) -> Option<MediaSnapshot> {
        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.active_audio_apps == apps {
            return None;
        }
        guard.active_audio_apps = apps;
        if guard.rebuild_snapshot() {
            Some(guard.snapshot.clone())
        } else {
            None
        }
    }

    /// Manually selects a player by `key` or `bus_name`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if no matching player exists.
    pub fn select_player(&self, key: &str) -> Result<MediaSnapshot, ServiceError> {
        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_key = guard
            .snapshot
            .players
            .iter()
            .find(|p| p.key == key || p.bus_name == key)
            .map(|p| p.key.clone())
            .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown MPRIS player: {key}")))?;
        guard.selected_key = Some(target_key);
        guard.rebuild_snapshot();
        Ok(guard.snapshot.clone())
    }

    /// Cycles the manually selected player forward through the ranked player list.
    #[must_use]
    pub fn source_next(&self) -> MediaSnapshot {
        self.cycle_source(1)
    }

    /// Cycles the manually selected player backward through the ranked player list.
    #[must_use]
    pub fn source_previous(&self) -> MediaSnapshot {
        self.cycle_source(-1)
    }

    fn cycle_source(&self, delta: isize) -> MediaSnapshot {
        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let len = guard.snapshot.players.len();
        if len > 1 {
            let current_idx = guard
                .snapshot
                .active_key
                .as_deref()
                .and_then(|k| guard.snapshot.players.iter().position(|p| p.key == k))
                .unwrap_or(0);
            let next_idx = if delta >= 0 {
                (current_idx + 1) % len
            } else {
                (current_idx + len - 1) % len
            };
            guard.selected_key = Some(guard.snapshot.players[next_idx].key.clone());
            guard.rebuild_snapshot();
        }
        guard.snapshot.clone()
    }

    /// Starts the async MPRIS2 discovery and `PropertiesChanged` watcher on the session bus.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(MediaSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let rt_handle = rt.clone();
        let on_change: Arc<dyn Fn(MediaSnapshot) + Send + Sync> = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; media service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            let dbus = match DBusProxy::new(&conn).await {
                Ok(p) => p,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to create DBusProxy for MPRIS");
                    return;
                }
            };

            if let Ok(names) = dbus.list_names().await {
                let mut fetched = Vec::new();
                for name in names {
                    let s = name.as_str();
                    if s.starts_with(MPRIS_PREFIX)
                        && let Some(player) = fetch_mpris_player(&conn, s).await
                    {
                        fetched.push(player);
                    }
                }
                let (updated, pending_art) = {
                    let mut guard = service
                        .inner
                        .state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.available = true;
                    guard.raw_players.clear();
                    for p in fetched {
                        guard.raw_players.insert(p.bus_name.clone(), p);
                    }
                    let (changed, pending) = guard.rebuild_snapshot_with_pending();
                    (changed.then(|| guard.snapshot.clone()), pending)
                };
                if let Some(snap) = updated {
                    on_change(snap);
                }
                if !pending_art.is_empty() {
                    service.spawn_art_downloads(&rt_handle, &running, &on_change, pending_art);
                }
            }

            let mut owner_stream = dbus.receive_name_owner_changed().await.ok();
            let mut props_stream = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.DBus.Properties")
                .and_then(|b| b.member("PropertiesChanged"))
                .and_then(|b| b.path(MPRIS_OBJECT_PATH))
            {
                Ok(builder) => MessageStream::for_match_rule(builder.build(), &conn, Some(64))
                    .await
                    .ok(),
                Err(_) => None,
            };

            while running.load(Ordering::Acquire) {
                if owner_stream.is_none() && props_stream.is_none() {
                    break;
                }
                tokio::select! {
                    sig_opt = async {
                        match owner_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(sig) => {
                                if let Ok(args) = sig.args() {
                                    let name = args.name().as_str();
                                    if !name.starts_with(MPRIS_PREFIX) {
                                        continue;
                                    }
                                    let gone = args.new_owner().as_ref().is_none_or(|o| o.is_empty());
                                    if gone {
                                        let updated = {
                                            let mut guard = service
                                                .inner
                                                .state
                                                .write()
                                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                                            guard.raw_players.remove(name);
                                            guard.rebuild_snapshot().then(|| guard.snapshot.clone())
                                        };
                                        if let Some(snap) = updated {
                                            on_change(snap);
                                        }
                                    } else if let Some(player) = fetch_mpris_player(&conn, name).await {
                                        let (updated, pending_art) = {
                                            let mut guard = service
                                                .inner
                                                .state
                                                .write()
                                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                                            guard.raw_players.insert(player.bus_name.clone(), player);
                                            let (changed, pending) = guard.rebuild_snapshot_with_pending();
                                            (changed.then(|| guard.snapshot.clone()), pending)
                                        };
                                        if let Some(snap) = updated {
                                            on_change(snap);
                                        }
                                        if !pending_art.is_empty() {
                                            service.spawn_art_downloads(&rt_handle, &running, &on_change, pending_art);
                                        }
                                    }
                                }
                            }
                            None => {
                                owner_stream = None;
                            }
                        }
                    }
                    msg_opt = async {
                        match props_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match msg_opt {
                            Some(Ok(_msg)) => {
                                let bus_names: Vec<String> = service
                                    .inner
                                    .state
                                    .read()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .raw_players
                                    .keys()
                                    .cloned()
                                    .collect();
                                let mut refreshed = Vec::with_capacity(bus_names.len());
                                for bus in bus_names {
                                    if let Some(p) = fetch_mpris_player(&conn, &bus).await {
                                        refreshed.push(p);
                                    }
                                }
                                let (updated, pending_art) = {
                                    let mut guard = service
                                        .inner
                                        .state
                                        .write()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    guard.raw_players.clear();
                                    for p in refreshed {
                                        guard.raw_players.insert(p.bus_name.clone(), p);
                                    }
                                    let (changed, pending) = guard.rebuild_snapshot_with_pending();
                                    (changed.then(|| guard.snapshot.clone()), pending)
                                };
                                if let Some(snap) = updated {
                                    on_change(snap);
                                }
                                if !pending_art.is_empty() {
                                    service.spawn_art_downloads(&rt_handle, &running, &on_change, pending_art);
                                }
                            }
                            Some(Err(_)) => {}
                            None => {
                                props_stream = None;
                            }
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
        })
    }

    async fn invoke_player_method(&self, method: &str) -> Result<(), ServiceError> {
        let active = self
            .snapshot()
            .active
            .ok_or_else(|| ServiceError::Dbus("no active MPRIS player".to_owned()))?;
        let conn =
            self.inner.connection.lock().await.clone().ok_or_else(|| {
                ServiceError::Dbus("MPRIS session D-Bus not connected".to_owned())
            })?;
        let proxy = Proxy::new(
            &conn,
            active.bus_name,
            MPRIS_OBJECT_PATH,
            MPRIS_PLAYER_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method(method, &())
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Toggles playback (`PlayPause`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn play_pause(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("PlayPause").await
    }

    /// Starts playback (`Play`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn play(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Play").await
    }

    /// Pauses playback (`Pause`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn pause(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Pause").await
    }

    /// Skips to the next track (`Next`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn next(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Next").await
    }

    /// Skips to the previous track (`Previous`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn previous(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Previous").await
    }
}

async fn fetch_mpris_player(conn: &Connection, bus_name: &str) -> Option<MprisPlayer> {
    let props_proxy = PropertiesProxy::builder(conn)
        .destination(bus_name.to_owned())
        .ok()?
        .path(MPRIS_OBJECT_PATH)
        .ok()?
        .build()
        .await
        .ok()?;

    let root_iface = zbus::names::InterfaceName::try_from(MPRIS_ROOT_INTERFACE).ok()?;
    let player_iface = zbus::names::InterfaceName::try_from(MPRIS_PLAYER_INTERFACE).ok()?;

    let root_props = props_proxy.get_all(root_iface).await.unwrap_or_default();
    let player_props = props_proxy.get_all(player_iface).await.ok()?;

    let key = player_key_from_bus_name(bus_name);
    let identity = owned_str(&root_props, "Identity").unwrap_or_else(|| key.clone());
    let playback_status = owned_str(&player_props, "PlaybackStatus")
        .map(|s| PlaybackStatus::parse(&s))
        .unwrap_or(PlaybackStatus::Stopped);

    let metadata: HashMap<String, OwnedValue> = player_props
        .get("Metadata")
        .and_then(|v| HashMap::<String, OwnedValue>::try_from(v.clone()).ok())
        .unwrap_or_default();

    let title = owned_str(&metadata, "xesam:title").unwrap_or_default();
    let album = owned_str(&metadata, "xesam:album").unwrap_or_default();
    let art_url = owned_str(&metadata, "mpris:artUrl").filter(|s| !s.is_empty());
    let artist = metadata
        .get("xesam:artist")
        .and_then(|v| Vec::<String>::try_from(v.clone()).ok())
        .map(|list| {
            list.into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .or_else(|| owned_str(&metadata, "xesam:artist"))
        .unwrap_or_default();

    let can_play = owned_bool(&player_props, "CanPlay").unwrap_or(false);
    let can_pause = owned_bool(&player_props, "CanPause").unwrap_or(false);
    let can_go_next = owned_bool(&player_props, "CanGoNext").unwrap_or(false);
    let can_go_previous = owned_bool(&player_props, "CanGoPrevious").unwrap_or(false);
    let can_control = owned_bool(&player_props, "CanControl").unwrap_or(false);

    Some(MprisPlayer {
        bus_name: bus_name.to_owned(),
        key,
        identity,
        playback_status,
        title,
        artist,
        album,
        art_url,
        can_play,
        can_pause,
        can_go_next,
        can_go_previous,
        can_control,
        is_proxy: is_proxy_player(bus_name),
        has_active_audio_stream: false,
    })
}

fn owned_str(map: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    String::try_from(map.get(key)?.clone()).ok()
}

fn owned_bool(map: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    bool::try_from(map.get(key)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_player(
        bus_name: &str,
        identity: &str,
        status: PlaybackStatus,
        title: &str,
    ) -> MprisPlayer {
        MprisPlayer {
            bus_name: bus_name.to_owned(),
            key: player_key_from_bus_name(bus_name),
            identity: identity.to_owned(),
            playback_status: status,
            title: title.to_owned(),
            artist: "Artist".to_owned(),
            album: String::new(),
            art_url: None,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_control: true,
            is_proxy: is_proxy_player(bus_name),
            has_active_audio_stream: false,
        }
    }

    #[test]
    fn ranks_playing_and_audio_stream_players_and_deprioritizes_playerctld() {
        let players = vec![
            mk_player(
                "org.mpris.MediaPlayer2.playerctld",
                "playerctld",
                PlaybackStatus::Playing,
                "Proxy Track",
            ),
            mk_player(
                "org.mpris.MediaPlayer2.chromium.instance1",
                "Chromium",
                PlaybackStatus::Paused,
                "Video",
            ),
            mk_player(
                "org.mpris.MediaPlayer2.spotify",
                "Spotify",
                PlaybackStatus::Playing,
                "Track A",
            ),
            mk_player(
                "org.mpris.MediaPlayer2.mpv",
                "mpv",
                PlaybackStatus::Playing,
                "Track B",
            ),
        ];

        let ranked = rank_players(&players, &["mpv".to_owned()]);
        assert_eq!(ranked[0].key, "mpv");
        assert!(ranked[0].has_active_audio_stream);
        assert_eq!(ranked[1].key, "spotify");
        assert_eq!(ranked[2].key, "chromium.instance1");
        assert_eq!(ranked[3].key, "playerctld");
        assert!(ranked[3].is_proxy);
    }

    #[test]
    fn supports_manual_selection_and_source_cycling() {
        let svc = MediaService::offline();
        svc.set_players(
            vec![
                mk_player(
                    "org.mpris.MediaPlayer2.spotify",
                    "Spotify",
                    PlaybackStatus::Playing,
                    "Track A",
                ),
                mk_player(
                    "org.mpris.MediaPlayer2.mpv",
                    "mpv",
                    PlaybackStatus::Paused,
                    "Track B",
                ),
            ],
            true,
        );
        assert_eq!(svc.snapshot().active_key.as_deref(), Some("spotify"));
        assert_eq!(svc.source_next().active_key.as_deref(), Some("mpv"));
        assert_eq!(svc.source_previous().active_key.as_deref(), Some("spotify"));
        assert_eq!(
            svc.select_player("mpv")
                .expect("select mpv")
                .active_key
                .as_deref(),
            Some("mpv")
        );
        assert!(svc.select_player("missing").is_err());
    }

    #[test]
    fn remote_art_validation_and_disk_cache_resolution() {
        assert!(validate_remote_art_bytes(b"").is_err());
        assert!(validate_remote_art_bytes(b"<html>not image</html>").is_err());

        let mut png_bytes = Vec::new();
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 128, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .expect("encode png");
        assert!(validate_remote_art_bytes(&png_bytes).is_ok());

        let dir = tempfile::tempdir().expect("tempdir");
        let url = "https://example.invalid/cover.png";
        let cached = remote_art_cache_path(dir.path(), url);
        std::fs::write(&cached, &png_bytes).expect("write cache");

        let svc = MediaService::offline_with_cache_dir(dir.path().to_path_buf());
        let mut player = mk_player(
            "org.mpris.MediaPlayer2.mpv",
            "mpv",
            PlaybackStatus::Playing,
            "Cached Art",
        );
        player.art_url = Some(url.to_owned());
        let snap = svc.set_players(vec![player], true);
        let expected = format!("file://{}", cached.display());
        assert_eq!(
            snap.active.expect("active").art_url.as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn empty_cache_dir_disables_remote_art_disk_lookup_and_writes() {
        let url = "https://example.invalid/empty-cache-dir-cover.png";
        let cwd_candidate = remote_art_cache_path(Path::new(""), url);
        assert!(!cwd_candidate.exists());

        assert!(fetch_and_cache_remote_art(url, Path::new("")).is_err());
        let svc = MediaService::offline_with_cache_dir(PathBuf::new());
        let mut player = mk_player(
            "org.mpris.MediaPlayer2.mpv",
            "mpv",
            PlaybackStatus::Playing,
            "Offline Track",
        );
        player.art_url = Some(url.to_owned());
        let snap = svc.set_players(vec![player], true);
        assert_eq!(snap.active.expect("active").art_url, None);
        assert!(
            !cwd_candidate.exists(),
            "empty art_cache_dir must never write into CWD"
        );
    }
}
