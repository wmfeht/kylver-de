//! MPRIS2 media player service (`org.mpris.MediaPlayer2.*`) over `zbus` with bounded remote
//! album-art caching.

use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;
use crate::config::{kylver_cache_dir, write_file_atomic};

type MediaChangeCallback = Arc<dyn Fn(MediaSnapshot) + Send + Sync>;

/// Well-known D-Bus name prefix for MPRIS2 media players.
pub const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
/// Standard MPRIS2 D-Bus object path.
pub const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
/// Root MPRIS2 D-Bus interface name.
pub const MPRIS_ROOT_INTERFACE: &str = "org.mpris.MediaPlayer2";
/// MPRIS2 Player D-Bus interface name.
pub const MPRIS_PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
/// Sentinel `mpris:trackid` object path defined by the MPRIS2 specification when no track is
/// active.
pub const MPRIS_NO_TRACK_ID: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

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
    /// Optional `.desktop` basename (`org.mpris.MediaPlayer2.DesktopEntry`, e.g. `"spotify"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_entry: Option<String>,
    /// D-Bus connection owner Unix PID resolved via `org.freedesktop.DBus.GetConnectionUnixProcessID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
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
    /// Current track D-Bus object path (`mpris:trackid`), if advertised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
    /// Track duration in microseconds (`mpris:length`), if known and positive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_us: Option<u64>,
    /// Cached playback position in microseconds (`org.mpris.MediaPlayer2.Player.Position`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_us: Option<u64>,
    /// Unix epoch timestamp in milliseconds when `position_us` was last observed or updated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_updated_at_ms: Option<u64>,
    /// Whether the player accepts `Play`.
    pub can_play: bool,
    /// Whether the player accepts `Pause`.
    pub can_pause: bool,
    /// Whether the player accepts `Next`.
    pub can_go_next: bool,
    /// Whether the player accepts `Previous`.
    pub can_go_previous: bool,
    /// Whether the player accepts `Seek` and `SetPosition` (`CanSeek`).
    #[serde(default)]
    pub can_seek: bool,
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

/// Clamps a signed MPRIS2 microsecond position to `0..=length_us` when `length_us` is known,
/// or `>= 0` otherwise.
#[must_use]
pub fn clamp_position_us(position_us: i64, length_us: Option<u64>) -> u64 {
    let non_neg = u64::try_from(position_us).unwrap_or(0);
    match length_us {
        Some(len) => non_neg.min(len),
        None => non_neg,
    }
}

/// Computes the signed microsecond delta (`clamped_target_us - current_position_us`) for falling
/// back from absolute `SetPosition` to relative `Seek`.
#[must_use]
pub fn compute_seek_offset_us(clamped_target_us: u64, current_position_us: Option<u64>) -> i64 {
    let current = current_position_us.unwrap_or(0);
    if clamped_target_us >= current {
        i64::try_from(clamped_target_us - current).unwrap_or(i64::MAX)
    } else {
        let backward = current - clamped_target_us;
        i64::try_from(backward).map(|d| -d).unwrap_or(i64::MIN)
    }
}

/// Applies a signed microsecond `offset_us` to `current_position_us` (treating `None` as `0`)
/// and clamps the result to `0..=length_us` when duration is known (or `>= 0` otherwise).
#[must_use]
pub fn apply_relative_seek_us(
    current_position_us: Option<u64>,
    offset_us: i64,
    length_us: Option<u64>,
) -> u64 {
    let current = current_position_us.unwrap_or(0);
    let raw = if offset_us >= 0 {
        current.saturating_add(u64::try_from(offset_us).unwrap_or(0))
    } else {
        current.saturating_sub(offset_us.unsigned_abs())
    };
    match length_us {
        Some(len) => raw.min(len),
        None => raw,
    }
}

/// Estimates a player's current playback position at `now_ms`, advancing `position_us` by
/// elapsed milliseconds while `playback_status == PlaybackStatus::Playing` and clamping to
/// `0..=length_us` when duration is known.
#[must_use]
pub fn estimate_current_position_us(
    position_us: Option<u64>,
    position_updated_at_ms: Option<u64>,
    playback_status: PlaybackStatus,
    length_us: Option<u64>,
    now_ms: u64,
) -> Option<u64> {
    let base = position_us?;
    let advanced = if playback_status == PlaybackStatus::Playing
        && let Some(updated_ms) = position_updated_at_ms
    {
        let elapsed_ms = now_ms.saturating_sub(updated_ms);
        base.saturating_add(elapsed_ms.saturating_mul(1_000))
    } else {
        base
    };
    Some(match length_us {
        Some(len) => advanced.min(len),
        None => advanced,
    })
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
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
    bus_owners: HashMap<String, String>,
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
            bus_owners: HashMap::new(),
            selected_key: None,
            active_audio_apps: Vec::new(),
            art_cache_dir,
            art_cache: HashMap::new(),
            snapshot: MediaSnapshot::default(),
        }
    }

    fn matching_bus_names_for_sender(&self, sender: &str) -> Vec<String> {
        let mut matches: Vec<String> = self
            .bus_owners
            .iter()
            .filter(|&(bus, owner)| owner == sender && self.raw_players.contains_key(bus))
            .map(|(bus, _)| bus.clone())
            .collect();
        if self.raw_players.contains_key(sender) && !matches.iter().any(|b| b == sender) {
            matches.push(sender.to_owned());
        }
        matches
    }

    fn apply_seeked(
        &mut self,
        sender: &str,
        position_us: i64,
        now_ms: u64,
    ) -> Option<MediaSnapshot> {
        let targets = self.matching_bus_names_for_sender(sender);
        if targets.is_empty() {
            return None;
        }
        for bus in targets {
            if let Some(player) = self.raw_players.get_mut(&bus) {
                let clamped = clamp_position_us(position_us, player.length_us);
                player.position_us = Some(clamped);
                player.position_updated_at_ms = Some(now_ms);
            }
        }
        self.rebuild_snapshot().then(|| self.snapshot.clone())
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
    on_change: Mutex<Option<MediaChangeCallback>>,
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
                on_change: Mutex::new(None),
            }),
        }
    }

    fn notify_change(&self, snap: MediaSnapshot) {
        let cb = self
            .inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cb) = cb {
            cb(snap);
        }
    }

    fn update_player_position(&self, bus_name: &str, position_us: u64, now_ms: u64) {
        let updated = {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(player) = guard.raw_players.get_mut(bus_name) else {
                return;
            };
            let clamped = match player.length_us {
                Some(len) => position_us.min(len),
                None => position_us,
            };
            player.position_us = Some(clamped);
            player.position_updated_at_ms = Some(now_ms);
            guard.rebuild_snapshot().then(|| guard.snapshot.clone())
        };
        if let Some(snap) = updated {
            self.notify_change(snap);
        }
    }

    fn finalize_seek_position(
        &self,
        before_seek: &MprisPlayer,
        offset_us: i64,
        authoritative_pos: Option<u64>,
        now_ms: u64,
    ) {
        if let Some(pos) = authoritative_pos {
            self.update_player_position(&before_seek.bus_name, pos, now_ms);
            return;
        }

        let updated = {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(player) = guard.raw_players.get_mut(&before_seek.bus_name) else {
                return;
            };
            // Preserve any position update delivered by a concurrent `Seeked` signal or
            // `PropertiesChanged` refresh while the `Seek` RPC was in flight.
            if player.position_us != before_seek.position_us
                || player.position_updated_at_ms != before_seek.position_updated_at_ms
            {
                return;
            }
            let adjusted_base = estimate_current_position_us(
                before_seek.position_us,
                before_seek.position_updated_at_ms,
                before_seek.playback_status,
                player.length_us,
                now_ms,
            );
            let estimated = apply_relative_seek_us(adjusted_base, offset_us, player.length_us);
            player.position_us = Some(estimated);
            player.position_updated_at_ms = Some(now_ms);
            guard.rebuild_snapshot().then(|| guard.snapshot.clone())
        };
        if let Some(snap) = updated {
            self.notify_change(snap);
        }
    }

    /// Applies an incoming MPRIS2 `Seeked(position_us)` signal from D-Bus `sender` (either a
    /// tracked unique bus name such as `:1.42` or a well-known `org.mpris.MediaPlayer2.*` bus
    /// name), clamping to `0..=length_us`, updating `position_updated_at_ms`, and notifying any
    /// registered change listener when the snapshot changes.
    pub fn apply_seeked_signal(
        &self,
        sender: &str,
        position_us: i64,
        now_ms: u64,
    ) -> Option<MediaSnapshot> {
        let updated = {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.apply_seeked(sender, position_us, now_ms)
        };
        if let Some(snap) = updated.clone() {
            self.notify_change(snap);
        }
        updated
    }

    async fn ensure_missing_bus_owners(&self, dbus: &DBusProxy<'_>) {
        let missing: Vec<String> = {
            let guard = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .raw_players
                .keys()
                .filter(|bus| !guard.bus_owners.contains_key(*bus))
                .cloned()
                .collect()
        };
        if missing.is_empty() {
            return;
        }
        let mut resolved = Vec::with_capacity(missing.len());
        for bus in missing {
            if let Ok(bus_name) = zbus::names::BusName::try_from(bus.as_str())
                && let Ok(owner) = dbus.get_name_owner(bus_name).await
            {
                resolved.push((bus, owner.as_str().to_owned()));
            }
        }
        if !resolved.is_empty() {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (bus, owner) in resolved {
                if guard.raw_players.contains_key(&bus) {
                    guard.bus_owners.insert(bus, owner);
                }
            }
        }
    }

    fn spawn_art_downloads(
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
        guard.bus_owners.clear();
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
        let (snapshot, changed) = {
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
            let changed = guard.rebuild_snapshot();
            (guard.snapshot.clone(), changed)
        };
        if changed {
            self.notify_change(snapshot.clone());
        }
        Ok(snapshot)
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
        let (snapshot, changed) = {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let len = guard.snapshot.players.len();
            let mut changed = false;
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
                changed = guard.rebuild_snapshot();
            }
            (guard.snapshot.clone(), changed)
        };
        if changed {
            self.notify_change(snapshot.clone());
        }
        snapshot
    }

    /// Starts the async MPRIS2 discovery, `PropertiesChanged`, and `Seeked` watcher on the session
    /// bus.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(MediaSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let rt_handle = rt.clone();
        let on_change: MediaChangeCallback = Arc::new(on_change);
        *self
            .inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(on_change);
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
                        && let Some(player) = fetch_mpris_player(&conn, Some(&dbus), s, true).await
                    {
                        let owner = dbus
                            .get_name_owner(name.as_ref())
                            .await
                            .ok()
                            .map(|o| o.as_str().to_owned());
                        fetched.push((player, owner));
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
                    guard.bus_owners.clear();
                    for (p, owner) in fetched {
                        if let Some(unique) = owner {
                            guard.bus_owners.insert(p.bus_name.clone(), unique);
                        }
                        guard.raw_players.insert(p.bus_name.clone(), p);
                    }
                    let (changed, pending) = guard.rebuild_snapshot_with_pending();
                    (changed.then(|| guard.snapshot.clone()), pending)
                };
                if let Some(snap) = updated {
                    service.notify_change(snap);
                }
                if !pending_art.is_empty() {
                    service.spawn_art_downloads(&rt_handle, &running, pending_art);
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
            let mut seeked_stream = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(MPRIS_PLAYER_INTERFACE)
                .and_then(|b| b.member("Seeked"))
                .and_then(|b| b.path(MPRIS_OBJECT_PATH))
            {
                Ok(builder) => MessageStream::for_match_rule(builder.build(), &conn, Some(64))
                    .await
                    .ok(),
                Err(_) => None,
            };

            while running.load(Ordering::Acquire) {
                if owner_stream.is_none() && props_stream.is_none() && seeked_stream.is_none() {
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
                                    let new_owner = args
                                        .new_owner()
                                        .as_ref()
                                        .map(|o| o.as_str().to_owned())
                                        .filter(|o| !o.is_empty());
                                    if let Some(owner) = new_owner {
                                        if let Some(player) =
                                            fetch_mpris_player(&conn, Some(&dbus), name, true).await
                                        {
                                            let (updated, pending_art) = {
                                                let mut guard = service
                                                    .inner
                                                    .state
                                                    .write()
                                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                guard.bus_owners.insert(player.bus_name.clone(), owner);
                                                guard.raw_players.insert(player.bus_name.clone(), player);
                                                let (changed, pending) = guard.rebuild_snapshot_with_pending();
                                                (changed.then(|| guard.snapshot.clone()), pending)
                                            };
                                            if let Some(snap) = updated {
                                                service.notify_change(snap);
                                            }
                                            if !pending_art.is_empty() {
                                                service.spawn_art_downloads(&rt_handle, &running, pending_art);
                                            }
                                        } else {
                                            let updated = {
                                                let mut guard = service
                                                    .inner
                                                    .state
                                                    .write()
                                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                guard.raw_players.remove(name);
                                                guard.bus_owners.remove(name);
                                                guard.rebuild_snapshot().then(|| guard.snapshot.clone())
                                            };
                                            if let Some(snap) = updated {
                                                service.notify_change(snap);
                                            }
                                        }
                                    } else {
                                        let updated = {
                                            let mut guard = service
                                                .inner
                                                .state
                                                .write()
                                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                                            guard.raw_players.remove(name);
                                            guard.bus_owners.remove(name);
                                            guard.rebuild_snapshot().then(|| guard.snapshot.clone())
                                        };
                                        if let Some(snap) = updated {
                                            service.notify_change(snap);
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
                            Some(Ok(msg)) => {
                                let (relevant, force_position) = properties_changed_needs_position_refresh(&msg);
                                if !relevant {
                                    continue;
                                }
                                let sender = msg.header().sender().map(|s| s.as_str().to_owned());
                                service.ensure_missing_bus_owners(&dbus).await;
                                let target_buses: Vec<String> = {
                                    let guard = service
                                        .inner
                                        .state
                                        .read()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    let matched = sender
                                        .as_deref()
                                        .map(|s| guard.matching_bus_names_for_sender(s))
                                        .unwrap_or_default();
                                    if matched.is_empty() {
                                        guard.raw_players.keys().cloned().collect()
                                    } else {
                                        matched
                                    }
                                };
                                let mut refreshed = Vec::with_capacity(target_buses.len());
                                for bus in target_buses {
                                    let player =
                                        fetch_mpris_player(&conn, Some(&dbus), &bus, force_position)
                                            .await;
                                    refreshed.push((bus, player));
                                }
                                let (updated, pending_art) = {
                                    let mut guard = service
                                        .inner
                                        .state
                                        .write()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    for (bus, maybe_player) in refreshed {
                                        if let Some(p) = maybe_player {
                                            guard.raw_players.insert(p.bus_name.clone(), p);
                                        } else {
                                            guard.raw_players.remove(&bus);
                                            guard.bus_owners.remove(&bus);
                                        }
                                    }
                                    let (changed, pending) = guard.rebuild_snapshot_with_pending();
                                    (changed.then(|| guard.snapshot.clone()), pending)
                                };
                                if let Some(snap) = updated {
                                    service.notify_change(snap);
                                }
                                if !pending_art.is_empty() {
                                    service.spawn_art_downloads(&rt_handle, &running, pending_art);
                                }
                            }
                            Some(Err(_)) => {}
                            None => {
                                props_stream = None;
                            }
                        }
                    }
                    seek_opt = async {
                        match seeked_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match seek_opt {
                            Some(Ok(msg)) => {
                                if let Ok(position_us) = msg.body().deserialize::<i64>()
                                    && let Some(sender) = msg.header().sender().map(|s| s.as_str().to_owned())
                                {
                                    service.ensure_missing_bus_owners(&dbus).await;
                                    let _ = service.apply_seeked_signal(
                                        &sender,
                                        position_us,
                                        now_epoch_ms(),
                                    );
                                }
                            }
                            Some(Err(_)) => {}
                            None => {
                                seeked_stream = None;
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

    /// Stops playback (`Stop`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn stop(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Stop").await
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

    /// Seeks the active player to an absolute playback position in microseconds.
    ///
    /// Clamps `position_us` to `0..=length_us` when track duration is known (or `>= 0` otherwise).
    /// When `track_id` is a valid D-Bus object path, invokes
    /// `org.mpris.MediaPlayer2.Player.SetPosition(track_id, clamped_position_us)`; if `track_id`
    /// is absent/invalid or the player rejects `SetPosition`, falls back to relative
    /// `Seek(clamped_target - current_position_us)`. Updates cached `position_us` and
    /// `position_updated_at_ms` and notifies registered change listeners on success.
    ///
    /// # Errors
    /// Returns [`ServiceError::Dbus`] if no player is active, the service is offline, or D-Bus
    /// rejects the call; returns [`ServiceError::InvalidArgs`] if the active player reports
    /// `can_seek == false`.
    pub async fn set_position(&self, position_us: i64) -> Result<(), ServiceError> {
        let active = self
            .snapshot()
            .active
            .ok_or_else(|| ServiceError::Dbus("no active MPRIS player".to_owned()))?;
        if !active.can_seek {
            return Err(ServiceError::InvalidArgs(format!(
                "active MPRIS player `{}` does not support seeking",
                active.key
            )));
        }
        let conn =
            self.inner.connection.lock().await.clone().ok_or_else(|| {
                ServiceError::Dbus("MPRIS session D-Bus not connected".to_owned())
            })?;

        let clamped_u64 = clamp_position_us(position_us, active.length_us);
        let clamped_i64 = i64::try_from(clamped_u64).unwrap_or(i64::MAX);

        let proxy = Proxy::new(
            &conn,
            active.bus_name.clone(),
            MPRIS_OBJECT_PATH,
            MPRIS_PLAYER_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;

        let mut used_set_position = false;
        if let Some(track_id) = active.track_id.as_deref()
            && let Ok(track_path) = ObjectPath::try_from(track_id)
        {
            match proxy
                .call_method("SetPosition", &(track_path, clamped_i64))
                .await
            {
                Ok(_) => {
                    used_set_position = true;
                }
                Err(err) => {
                    tracing::debug!(
                        player = %active.key,
                        error = %err,
                        "MPRIS SetPosition failed; falling back to relative Seek"
                    );
                }
            }
        }

        if !used_set_position {
            let current = fetch_player_position_raw(&conn, &active.bus_name)
                .await
                .ok()
                .and_then(|raw| parse_position_value(&raw, active.length_us))
                .or_else(|| {
                    estimate_current_position_us(
                        active.position_us,
                        active.position_updated_at_ms,
                        active.playback_status,
                        active.length_us,
                        now_epoch_ms(),
                    )
                });
            let offset_us = compute_seek_offset_us(clamped_u64, current);
            proxy
                .call_method("Seek", &(offset_us,))
                .await
                .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        }

        self.update_player_position(&active.bus_name, clamped_u64, now_epoch_ms());
        Ok(())
    }

    /// Seeks the active player by a relative signed offset in microseconds (`Seek(offset_us)`).
    ///
    /// After `Seek` succeeds, queries the authoritative `Position` property when supported; if
    /// reading `Position` fails and no concurrent `Seeked` signal updated the player in the
    /// meantime, writes an elapsed-time-adjusted estimate clamped to `0..=length_us` (or `>= 0`)
    /// and notifies registered change listeners.
    ///
    /// # Errors
    /// Returns [`ServiceError::Dbus`] if no player is active, the service is offline, or D-Bus
    /// rejects the call; returns [`ServiceError::InvalidArgs`] if the active player reports
    /// `can_seek == false`.
    pub async fn seek(&self, offset_us: i64) -> Result<(), ServiceError> {
        let active = self
            .snapshot()
            .active
            .ok_or_else(|| ServiceError::Dbus("no active MPRIS player".to_owned()))?;
        if !active.can_seek {
            return Err(ServiceError::InvalidArgs(format!(
                "active MPRIS player `{}` does not support seeking",
                active.key
            )));
        }
        let conn =
            self.inner.connection.lock().await.clone().ok_or_else(|| {
                ServiceError::Dbus("MPRIS session D-Bus not connected".to_owned())
            })?;

        let proxy = Proxy::new(
            &conn,
            active.bus_name.clone(),
            MPRIS_OBJECT_PATH,
            MPRIS_PLAYER_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;

        proxy
            .call_method("Seek", &(offset_us,))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;

        let authoritative_pos = fetch_player_position_raw(&conn, &active.bus_name)
            .await
            .ok()
            .and_then(|raw| parse_position_value(&raw, active.length_us));
        self.finalize_seek_position(&active, offset_us, authoritative_pos, now_epoch_ms());
        Ok(())
    }

    /// Performs a lightweight on-demand `org.mpris.MediaPlayer2.Player.Position` property read for
    /// the active player, updating cached `position_us` and `position_updated_at_ms` and notifying
    /// listeners on change.
    ///
    /// In offline mode (no active session D-Bus connection), returns the cached `position_us`
    /// without performing any D-Bus I/O. Returns `Ok(None)` when no player is active.
    ///
    /// # Errors
    /// Returns [`ServiceError::Dbus`] if reading `Position` over D-Bus fails.
    pub async fn refresh_position(&self) -> Result<Option<u64>, ServiceError> {
        let Some(active) = self.snapshot().active else {
            return Ok(None);
        };
        let Some(conn) = self.inner.connection.lock().await.clone() else {
            return Ok(active.position_us);
        };
        let raw = fetch_player_position_raw(&conn, &active.bus_name).await?;
        let parsed = parse_position_value(&raw, active.length_us);
        if let Some(pos) = parsed {
            self.update_player_position(&active.bus_name, pos, now_epoch_ms());
        }
        Ok(parsed)
    }
}

fn properties_changed_needs_position_refresh(msg: &zbus::Message) -> (bool, bool) {
    match msg
        .body()
        .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
    {
        Ok((iface, changed, invalidated)) => {
            let relevant = iface == MPRIS_PLAYER_INTERFACE || iface == MPRIS_ROOT_INTERFACE;
            let force_position = changed.contains_key("PlaybackStatus")
                || changed.contains_key("Metadata")
                || invalidated
                    .iter()
                    .any(|k| k == "PlaybackStatus" || k == "Metadata" || k == "Position");
            (relevant, force_position)
        }
        Err(_) => (true, true),
    }
}

async fn fetch_player_position_raw(
    conn: &Connection,
    bus_name: &str,
) -> Result<OwnedValue, ServiceError> {
    let props_proxy = PropertiesProxy::builder(conn)
        .destination(bus_name.to_owned())
        .map_err(|e| ServiceError::Dbus(e.to_string()))?
        .path(MPRIS_OBJECT_PATH)
        .map_err(|e| ServiceError::Dbus(e.to_string()))?
        .build()
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;
    let player_iface = zbus::names::InterfaceName::try_from(MPRIS_PLAYER_INTERFACE)
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;
    props_proxy
        .get(player_iface, "Position")
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))
}

async fn resolve_dbus_owner_pid(dbus: &DBusProxy<'_>, bus_name: &str) -> Option<u32> {
    let parsed = zbus::names::BusName::try_from(bus_name).ok()?;
    dbus.get_connection_unix_process_id(parsed)
        .await
        .ok()
        .filter(|&pid| pid > 0)
}

async fn fetch_mpris_player(
    conn: &Connection,
    dbus: Option<&DBusProxy<'_>>,
    bus_name: &str,
    force_position_read: bool,
) -> Option<MprisPlayer> {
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
    let player_props = props_proxy.get_all(player_iface.clone()).await.ok()?;

    let explicit_position = if force_position_read || !player_props.contains_key("Position") {
        props_proxy.get(player_iface, "Position").await.ok()
    } else {
        None
    };

    let owner_pid = match dbus {
        Some(proxy) => resolve_dbus_owner_pid(proxy, bus_name).await,
        None => match DBusProxy::new(conn).await {
            Ok(proxy) => resolve_dbus_owner_pid(&proxy, bus_name).await,
            Err(_) => None,
        },
    };

    let mut player = parse_mpris_player_props(
        bus_name,
        &root_props,
        &player_props,
        explicit_position.as_ref(),
        now_epoch_ms(),
    );
    player.owner_pid = owner_pid;
    Some(player)
}

fn parse_mpris_player_props(
    bus_name: &str,
    root_props: &HashMap<String, OwnedValue>,
    player_props: &HashMap<String, OwnedValue>,
    explicit_position: Option<&OwnedValue>,
    now_ms: u64,
) -> MprisPlayer {
    let key = player_key_from_bus_name(bus_name);
    let identity = owned_str(root_props, "Identity").unwrap_or_else(|| key.clone());
    let desktop_entry = owned_str(root_props, "DesktopEntry")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let playback_status = owned_str(player_props, "PlaybackStatus")
        .map(|s| PlaybackStatus::parse(&s))
        .unwrap_or(PlaybackStatus::Stopped);

    let metadata: HashMap<String, OwnedValue> = player_props
        .get("Metadata")
        .and_then(|v| HashMap::<String, OwnedValue>::try_from(v.clone()).ok())
        .unwrap_or_default();

    let title = owned_str(&metadata, "xesam:title").unwrap_or_default();
    let album = owned_str(&metadata, "xesam:album").unwrap_or_default();
    let art_url = owned_str(&metadata, "mpris:artUrl").filter(|s| !s.is_empty());
    let track_id = parse_track_id(&metadata);
    let length_us = parse_length_us(&metadata);
    let position_us = explicit_position
        .and_then(|v| parse_position_value(v, length_us))
        .or_else(|| {
            player_props
                .get("Position")
                .and_then(|v| parse_position_value(v, length_us))
        });
    let position_updated_at_ms = position_us.map(|_| now_ms);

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

    let can_play = owned_bool(player_props, "CanPlay").unwrap_or(false);
    let can_pause = owned_bool(player_props, "CanPause").unwrap_or(false);
    let can_go_next = owned_bool(player_props, "CanGoNext").unwrap_or(false);
    let can_go_previous = owned_bool(player_props, "CanGoPrevious").unwrap_or(false);
    let can_seek = owned_bool(player_props, "CanSeek").unwrap_or(false);
    let can_control = owned_bool(player_props, "CanControl").unwrap_or(false);

    MprisPlayer {
        bus_name: bus_name.to_owned(),
        key,
        identity,
        desktop_entry,
        owner_pid: None,
        playback_status,
        title,
        artist,
        album,
        art_url,
        track_id,
        length_us,
        position_us,
        position_updated_at_ms,
        can_play,
        can_pause,
        can_go_next,
        can_go_previous,
        can_seek,
        can_control,
        is_proxy: is_proxy_player(bus_name),
        has_active_audio_stream: false,
    }
}

fn unwrap_value<'a>(mut val: &'a Value<'a>) -> &'a Value<'a> {
    while let Value::Value(inner) = val {
        val = inner.as_ref();
    }
    val
}

fn parse_track_id(metadata: &HashMap<String, OwnedValue>) -> Option<String> {
    let raw = metadata.get("mpris:trackid")?;
    let candidate = match unwrap_value(raw) {
        Value::ObjectPath(path) => path.as_str(),
        Value::Str(s) => s.as_str(),
        _ => return None,
    };
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed == MPRIS_NO_TRACK_ID {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn parse_length_us(metadata: &HashMap<String, OwnedValue>) -> Option<u64> {
    let raw = metadata.get("mpris:length")?;
    let val = match unwrap_value(raw) {
        Value::I64(n) if *n > 0 => u64::try_from(*n).ok()?,
        Value::U64(n) if *n > 0 => *n,
        Value::I32(n) if *n > 0 => u64::try_from(*n).ok()?,
        Value::U32(n) if *n > 0 => u64::from(*n),
        _ => return None,
    };
    Some(val)
}

fn parse_position_value(raw: &OwnedValue, length_us: Option<u64>) -> Option<u64> {
    let clamped = match unwrap_value(raw) {
        Value::I64(n) => clamp_position_us(*n, length_us),
        Value::U64(n) => match length_us {
            Some(len) => (*n).min(len),
            None => *n,
        },
        Value::I32(n) => clamp_position_us(i64::from(*n), length_us),
        Value::U32(n) => {
            let n = u64::from(*n);
            match length_us {
                Some(len) => n.min(len),
                None => n,
            }
        }
        _ => return None,
    };
    Some(clamped)
}

fn owned_str(map: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    String::try_from(map.get(key)?.clone()).ok()
}

fn owned_bool(map: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    bool::try_from(map.get(key)?).ok()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use zbus::zvariant::{OwnedObjectPath, Str};

    use super::*;
    use crate::{ServiceSlice, SliceRevisions};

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
            desktop_entry: None,
            owner_pid: None,
            playback_status: status,
            title: title.to_owned(),
            artist: "Artist".to_owned(),
            album: String::new(),
            art_url: None,
            track_id: None,
            length_us: None,
            position_us: None,
            position_updated_at_ms: None,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: false,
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

    #[test]
    fn extracts_length_track_id_can_seek_and_position_metadata() {
        // mpris:length variants
        let mut meta = HashMap::new();
        assert_eq!(parse_length_us(&meta), None);

        meta.insert("mpris:length".to_owned(), OwnedValue::from(180_000_000_i64));
        assert_eq!(parse_length_us(&meta), Some(180_000_000));

        meta.insert("mpris:length".to_owned(), OwnedValue::from(240_000_000_u64));
        assert_eq!(parse_length_us(&meta), Some(240_000_000));

        meta.insert("mpris:length".to_owned(), OwnedValue::from(90_000_000_i32));
        assert_eq!(parse_length_us(&meta), Some(90_000_000));

        meta.insert("mpris:length".to_owned(), OwnedValue::from(60_000_000_u32));
        assert_eq!(parse_length_us(&meta), Some(60_000_000));

        for invalid in [
            OwnedValue::from(0_i64),
            OwnedValue::from(-1_000_i64),
            OwnedValue::from(0_u64),
            OwnedValue::from(0_i32),
            OwnedValue::from(-5_i32),
            OwnedValue::from(0_u32),
            OwnedValue::from(Str::from("180000000")),
        ] {
            meta.insert("mpris:length".to_owned(), invalid);
            assert_eq!(parse_length_us(&meta), None);
        }

        // mpris:trackid variants (ObjectPath, Str, empty/whitespace, wrong type)
        meta.clear();
        assert_eq!(parse_track_id(&meta), None);

        let obj_path =
            OwnedObjectPath::try_from("/org/mpris/MediaPlayer2/Track/42").expect("valid path");
        meta.insert(
            "mpris:trackid".to_owned(),
            OwnedValue::try_from(Value::from(obj_path)).expect("trackid value"),
        );
        assert_eq!(
            parse_track_id(&meta).as_deref(),
            Some("/org/mpris/MediaPlayer2/Track/42")
        );

        meta.insert(
            "mpris:trackid".to_owned(),
            OwnedValue::from(Str::from("  /spotify/track/abc  ")),
        );
        assert_eq!(parse_track_id(&meta).as_deref(), Some("/spotify/track/abc"));

        meta.insert("mpris:trackid".to_owned(), OwnedValue::from(Str::from("")));
        assert_eq!(parse_track_id(&meta), None);

        meta.insert(
            "mpris:trackid".to_owned(),
            OwnedValue::from(Str::from("   ")),
        );
        assert_eq!(parse_track_id(&meta), None);

        meta.insert("mpris:trackid".to_owned(), OwnedValue::from(42_i64));
        assert_eq!(parse_track_id(&meta), None);

        let no_track_path = OwnedObjectPath::try_from(MPRIS_NO_TRACK_ID).expect("valid path");
        meta.insert(
            "mpris:trackid".to_owned(),
            OwnedValue::try_from(Value::from(no_track_path)).expect("no-track path value"),
        );
        assert_eq!(parse_track_id(&meta), None);

        meta.insert(
            "mpris:trackid".to_owned(),
            OwnedValue::from(Str::from(MPRIS_NO_TRACK_ID)),
        );
        assert_eq!(parse_track_id(&meta), None);

        // Full parse_mpris_player_props with CanSeek, Position clamping, and explicit Position override
        let mut root_props = HashMap::new();
        root_props.insert(
            "Identity".to_owned(),
            OwnedValue::from(Str::from("Spotify")),
        );

        let mut player_meta = HashMap::new();
        player_meta.insert(
            "xesam:title".to_owned(),
            OwnedValue::from(Str::from("Track One")),
        );
        player_meta.insert(
            "mpris:trackid".to_owned(),
            OwnedValue::try_from(Value::from(
                OwnedObjectPath::try_from("/org/mpris/MediaPlayer2/Track/7").expect("valid path"),
            ))
            .expect("trackid value"),
        );
        player_meta.insert("mpris:length".to_owned(), OwnedValue::from(200_000_000_i64));

        let mut player_props = HashMap::new();
        player_props.insert(
            "PlaybackStatus".to_owned(),
            OwnedValue::from(Str::from("Playing")),
        );
        player_props.insert("CanPlay".to_owned(), OwnedValue::from(true));
        player_props.insert("CanPause".to_owned(), OwnedValue::from(true));
        player_props.insert("CanGoNext".to_owned(), OwnedValue::from(true));
        player_props.insert("CanGoPrevious".to_owned(), OwnedValue::from(true));
        player_props.insert("CanSeek".to_owned(), OwnedValue::from(true));
        player_props.insert("CanControl".to_owned(), OwnedValue::from(true));
        player_props.insert("Position".to_owned(), OwnedValue::from(-500_i64));
        player_props.insert(
            "Metadata".to_owned(),
            OwnedValue::try_from(Value::from(player_meta)).expect("metadata dict"),
        );

        // Negative Position from GetAll clamps to 0.
        let parsed = parse_mpris_player_props(
            "org.mpris.MediaPlayer2.spotify",
            &root_props,
            &player_props,
            None,
            1_700_000_000_000,
        );
        assert_eq!(
            parsed.track_id.as_deref(),
            Some("/org/mpris/MediaPlayer2/Track/7")
        );
        assert_eq!(parsed.length_us, Some(200_000_000));
        assert_eq!(parsed.position_us, Some(0));
        assert_eq!(parsed.position_updated_at_ms, Some(1_700_000_000_000));
        assert!(parsed.can_seek);

        // Explicit Position override takes precedence and clamps > length_us to length_us.
        let explicit = OwnedValue::from(350_000_000_i64);
        let parsed_explicit = parse_mpris_player_props(
            "org.mpris.MediaPlayer2.spotify",
            &root_props,
            &player_props,
            Some(&explicit),
            1_700_000_005_000,
        );
        assert_eq!(parsed_explicit.position_us, Some(200_000_000));
        assert_eq!(
            parsed_explicit.position_updated_at_ms,
            Some(1_700_000_005_000)
        );

        // Unparseable explicit_position falls back cleanly to player_props["Position"].
        player_props.insert("Position".to_owned(), OwnedValue::from(75_000_000_i64));
        let invalid_explicit = OwnedValue::from(Str::from("not-a-position"));
        let parsed_fallback = parse_mpris_player_props(
            "org.mpris.MediaPlayer2.spotify",
            &root_props,
            &player_props,
            Some(&invalid_explicit),
            1_700_000_007_000,
        );
        assert_eq!(parsed_fallback.position_us, Some(75_000_000));
        assert_eq!(
            parsed_fallback.position_updated_at_ms,
            Some(1_700_000_007_000)
        );

        // Missing CanSeek and Position default cleanly to false / None.
        player_props.remove("CanSeek");
        player_props.remove("Position");
        let parsed_minimal = parse_mpris_player_props(
            "org.mpris.MediaPlayer2.spotify",
            &root_props,
            &player_props,
            None,
            1_700_000_009_000,
        );
        assert!(!parsed_minimal.can_seek);
        assert_eq!(parsed_minimal.position_us, None);
        assert_eq!(parsed_minimal.position_updated_at_ms, None);
    }

    #[test]
    fn seeked_signal_clamps_position_updates_timestamp_and_bumps_media_revision() {
        let svc = MediaService::offline();
        let mut player = mk_player(
            "org.mpris.MediaPlayer2.spotify",
            "Spotify",
            PlaybackStatus::Playing,
            "Seekable Track",
        );
        player.length_us = Some(180_000_000);
        player.position_us = Some(10_000_000);
        player.position_updated_at_ms = Some(1_700_000_000_000);
        player.can_seek = true;
        svc.set_players(vec![player], true);

        {
            let mut guard = svc
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.bus_owners.insert(
                "org.mpris.MediaPlayer2.spotify".to_owned(),
                ":1.77".to_owned(),
            );
        }

        let revisions = Arc::new(Mutex::new(SliceRevisions::initial()));
        let calls = Arc::new(AtomicUsize::new(0));
        {
            let revisions_cb = Arc::clone(&revisions);
            let calls_cb = Arc::clone(&calls);
            *svc.inner
                .on_change
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(Arc::new(move |_snap| {
                    calls_cb.fetch_add(1, Ordering::SeqCst);
                    revisions_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .bump(ServiceSlice::Media);
                }));
        }

        // Normal seek within track duration.
        let snap1 = svc
            .apply_seeked_signal(":1.77", 45_000_000, 1_700_000_001_000)
            .expect("seeked should update snapshot");
        let active1 = snap1.active.expect("active player");
        assert_eq!(active1.position_us, Some(45_000_000));
        assert_eq!(active1.position_updated_at_ms, Some(1_700_000_001_000));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            revisions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(ServiceSlice::Media),
            2
        );

        // Negative position clamps to 0.
        let snap2 = svc
            .apply_seeked_signal(":1.77", -25_000_000, 1_700_000_002_000)
            .expect("negative seeked should clamp to 0");
        let active2 = snap2.active.expect("active player");
        assert_eq!(active2.position_us, Some(0));
        assert_eq!(active2.position_updated_at_ms, Some(1_700_000_002_000));
        assert_eq!(
            revisions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(ServiceSlice::Media),
            3
        );

        // Position beyond length_us clamps to length_us.
        let snap3 = svc
            .apply_seeked_signal(":1.77", 500_000_000, 1_700_000_003_000)
            .expect("overshoot seeked should clamp to length_us");
        let active3 = snap3.active.expect("active player");
        assert_eq!(active3.position_us, Some(180_000_000));
        assert_eq!(active3.position_updated_at_ms, Some(1_700_000_003_000));
        assert_eq!(
            revisions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(ServiceSlice::Media),
            4
        );

        // Unknown sender is ignored without bumping revision.
        assert!(
            svc.apply_seeked_signal(":1.999", 10_000_000, 1_700_000_004_000)
                .is_none()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(
            revisions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(ServiceSlice::Media),
            4
        );

        // Player with unknown length_us clamps negative to 0 and keeps positive values unclamped.
        let mut live_stream = mk_player(
            "org.mpris.MediaPlayer2.mpv",
            "mpv",
            PlaybackStatus::Playing,
            "Live Stream",
        );
        live_stream.length_us = None;
        svc.set_players(vec![live_stream], true);
        let snap_live = svc
            .apply_seeked_signal("org.mpris.MediaPlayer2.mpv", 999_000_000, 1_700_000_005_000)
            .expect("live stream seeked");
        assert_eq!(
            snap_live.active.expect("active").position_us,
            Some(999_000_000)
        );
    }

    #[test]
    fn set_position_clamping_and_fallback_seek_offset_math() {
        // Clamping with known length
        assert_eq!(clamp_position_us(-1, Some(100_000_000)), 0);
        assert_eq!(clamp_position_us(i64::MIN, Some(100_000_000)), 0);
        assert_eq!(clamp_position_us(0, Some(100_000_000)), 0);
        assert_eq!(clamp_position_us(42_000_000, Some(100_000_000)), 42_000_000);
        assert_eq!(
            clamp_position_us(250_000_000, Some(100_000_000)),
            100_000_000
        );
        // Clamping without length
        assert_eq!(clamp_position_us(-50, None), 0);
        assert_eq!(clamp_position_us(500_000_000, None), 500_000_000);

        // Fallback relative Seek(clamped_target - current) offset computation
        assert_eq!(
            compute_seek_offset_us(60_000_000, Some(15_000_000)),
            45_000_000
        );
        assert_eq!(
            compute_seek_offset_us(15_000_000, Some(60_000_000)),
            -45_000_000
        );
        assert_eq!(compute_seek_offset_us(30_000_000, Some(30_000_000)), 0);
        assert_eq!(compute_seek_offset_us(30_000_000, None), 30_000_000);
        assert_eq!(compute_seek_offset_us(u64::MAX, Some(0)), i64::MAX);
        assert_eq!(compute_seek_offset_us(0, Some(u64::MAX)), i64::MIN);

        // Relative seek estimation and clamping
        assert_eq!(
            apply_relative_seek_us(Some(30_000_000), 15_000_000, Some(100_000_000)),
            45_000_000
        );
        assert_eq!(
            apply_relative_seek_us(Some(90_000_000), 30_000_000, Some(100_000_000)),
            100_000_000
        );
        assert_eq!(
            apply_relative_seek_us(Some(10_000_000), -30_000_000, Some(100_000_000)),
            0
        );
        assert_eq!(
            apply_relative_seek_us(Some(10_000_000), i64::MIN, Some(100_000_000)),
            0
        );
        assert_eq!(apply_relative_seek_us(None, 25_000_000, None), 25_000_000);
        assert_eq!(apply_relative_seek_us(None, -25_000_000, None), 0);
    }

    #[tokio::test]
    async fn offline_seek_set_position_and_refresh_position_avoid_dbus_io() {
        let svc = MediaService::offline();

        // No active player
        assert!(matches!(
            svc.set_position(10_000_000).await,
            Err(ServiceError::Dbus(_))
        ));
        assert!(matches!(
            svc.seek(5_000_000).await,
            Err(ServiceError::Dbus(_))
        ));
        assert_eq!(
            svc.refresh_position()
                .await
                .expect("offline refresh with no player"),
            None
        );

        // Active player with can_seek == false
        let mut non_seekable = mk_player(
            "org.mpris.MediaPlayer2.radio",
            "Radio",
            PlaybackStatus::Playing,
            "Live Radio",
        );
        non_seekable.can_seek = false;
        non_seekable.position_us = Some(12_000_000);
        svc.set_players(vec![non_seekable], true);

        assert!(matches!(
            svc.set_position(30_000_000).await,
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            svc.seek(5_000_000).await,
            Err(ServiceError::InvalidArgs(_))
        ));
        assert_eq!(
            svc.refresh_position()
                .await
                .expect("offline refresh returns cached position"),
            Some(12_000_000)
        );

        // Active player with can_seek == true while offline
        let mut seekable = mk_player(
            "org.mpris.MediaPlayer2.spotify",
            "Spotify",
            PlaybackStatus::Playing,
            "Seekable Song",
        );
        seekable.can_seek = true;
        seekable.track_id = Some("/org/mpris/MediaPlayer2/Track/1".to_owned());
        seekable.length_us = Some(180_000_000);
        seekable.position_us = Some(25_000_000);
        svc.set_players(vec![seekable], true);

        assert!(matches!(
            svc.set_position(40_000_000).await,
            Err(ServiceError::Dbus(_))
        ));
        assert!(matches!(
            svc.seek(-5_000_000).await,
            Err(ServiceError::Dbus(_))
        ));
        assert_eq!(
            svc.refresh_position()
                .await
                .expect("offline refresh returns cached position without D-Bus"),
            Some(25_000_000)
        );
    }

    #[test]
    fn mpris_player_backwards_compatible_json_deserialization() {
        let legacy_json = r#"{
            "bus_name": "org.mpris.MediaPlayer2.spotify",
            "key": "spotify",
            "identity": "Spotify",
            "playback_status": "playing",
            "title": "Legacy Track",
            "artist": "Legacy Artist",
            "album": "Legacy Album",
            "can_play": true,
            "can_pause": true,
            "can_go_next": true,
            "can_go_previous": true,
            "can_control": true,
            "is_proxy": false,
            "has_active_audio_stream": true
        }"#;

        let parsed: MprisPlayer =
            serde_json::from_str(legacy_json).expect("deserialize legacy MprisPlayer");
        assert_eq!(parsed.key, "spotify");
        assert_eq!(parsed.art_url, None);
        assert_eq!(parsed.track_id, None);
        assert_eq!(parsed.length_us, None);
        assert_eq!(parsed.position_us, None);
        assert_eq!(parsed.position_updated_at_ms, None);
        assert!(!parsed.can_seek);

        let mut full = parsed;
        full.track_id = Some("/org/mpris/MediaPlayer2/Track/9".to_owned());
        full.length_us = Some(210_000_000);
        full.position_us = Some(42_000_000);
        full.position_updated_at_ms = Some(1_700_000_123_456);
        full.can_seek = true;

        let roundtrip: MprisPlayer = serde_json::from_str(
            &serde_json::to_string(&full).expect("serialize full MprisPlayer"),
        )
        .expect("deserialize full MprisPlayer");
        assert_eq!(roundtrip, full);
    }

    #[test]
    fn finalize_seek_position_interpolates_playing_vs_paused_and_preserves_concurrent_seeked() {
        // 1. Elapsed-time-adjusted estimation while Playing vs Paused/Stopped.
        assert_eq!(
            estimate_current_position_us(
                Some(30_000_000),
                Some(1_000_000),
                PlaybackStatus::Playing,
                Some(180_000_000),
                1_010_000,
            ),
            Some(40_000_000)
        );
        assert_eq!(
            estimate_current_position_us(
                Some(30_000_000),
                Some(1_000_000),
                PlaybackStatus::Paused,
                Some(180_000_000),
                1_010_000,
            ),
            Some(30_000_000)
        );
        assert_eq!(
            estimate_current_position_us(
                Some(30_000_000),
                Some(1_000_000),
                PlaybackStatus::Stopped,
                Some(180_000_000),
                1_010_000,
            ),
            Some(30_000_000)
        );
        // Playing past track length clamps to length_us.
        assert_eq!(
            estimate_current_position_us(
                Some(170_000_000),
                Some(1_000_000),
                PlaybackStatus::Playing,
                Some(180_000_000),
                1_030_000,
            ),
            Some(180_000_000)
        );

        let svc = MediaService::offline();
        let mut playing = mk_player(
            "org.mpris.MediaPlayer2.spotify",
            "Spotify",
            PlaybackStatus::Playing,
            "Playing Track",
        );
        playing.can_seek = true;
        playing.length_us = Some(180_000_000);
        playing.position_us = Some(30_000_000);
        playing.position_updated_at_ms = Some(1_000_000);
        svc.set_players(vec![playing.clone()], true);

        // Fallback while Playing advances by 10s elapsed (30s -> 40s) before adding +5s -> 45s.
        svc.finalize_seek_position(&playing, 5_000_000, None, 1_010_000);
        let after_playing = svc.snapshot().active.expect("active playing");
        assert_eq!(after_playing.position_us, Some(45_000_000));
        assert_eq!(after_playing.position_updated_at_ms, Some(1_010_000));

        // Fallback while Paused does NOT advance elapsed time (30s + 5s -> 35s).
        let mut paused = playing.clone();
        paused.playback_status = PlaybackStatus::Paused;
        svc.set_players(vec![paused.clone()], true);
        svc.finalize_seek_position(&paused, 5_000_000, None, 1_010_000);
        let after_paused = svc.snapshot().active.expect("active paused");
        assert_eq!(after_paused.position_us, Some(35_000_000));
        assert_eq!(after_paused.position_updated_at_ms, Some(1_010_000));

        // 2. A concurrent Seeked signal landing during Seek MUST NOT be overwritten by fallback.
        svc.set_players(vec![playing.clone()], true);
        {
            let mut guard = svc
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.bus_owners.insert(
                "org.mpris.MediaPlayer2.spotify".to_owned(),
                ":1.77".to_owned(),
            );
        }
        let notify_count = Arc::new(AtomicUsize::new(0));
        {
            let notify_cb = Arc::clone(&notify_count);
            *svc.inner
                .on_change
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(Arc::new(move |_snap| {
                    notify_cb.fetch_add(1, Ordering::SeqCst);
                }));
        }

        // Simulate Seeked arriving while Seek RPC is in flight.
        svc.apply_seeked_signal(":1.77", 92_500_000, 1_010_050)
            .expect("concurrent seeked applied");
        assert_eq!(notify_count.load(Ordering::SeqCst), 1);

        // Now Seek finishes without authoritative Position: must preserve 92_500_000 @ 1_010_050!
        svc.finalize_seek_position(&playing, 5_000_000, None, 1_010_100);
        let preserved = svc
            .snapshot()
            .active
            .expect("active after concurrent seeked");
        assert_eq!(preserved.position_us, Some(92_500_000));
        assert_eq!(preserved.position_updated_at_ms, Some(1_010_050));
        assert_eq!(notify_count.load(Ordering::SeqCst), 1);

        // 3. When authoritative post-seek Position succeeds, it IS applied (clamped to length_us).
        svc.finalize_seek_position(&playing, 5_000_000, Some(250_000_000), 1_010_200);
        let authoritative = svc.snapshot().active.expect("active after authoritative");
        assert_eq!(authoritative.position_us, Some(180_000_000));
        assert_eq!(authoritative.position_updated_at_ms, Some(1_010_200));
        assert_eq!(notify_count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn seeked_signal_updates_multiple_players_for_same_unique_sender_with_per_player_clamping() {
        let svc = MediaService::offline();
        let mut alpha = mk_player(
            "org.mpris.MediaPlayer2.alpha",
            "Alpha",
            PlaybackStatus::Playing,
            "Short Clip",
        );
        alpha.length_us = Some(60_000_000);
        alpha.position_us = Some(5_000_000);

        let mut beta = mk_player(
            "org.mpris.MediaPlayer2.beta",
            "Beta",
            PlaybackStatus::Paused,
            "Long Podcast",
        );
        beta.length_us = Some(240_000_000);
        beta.position_us = Some(10_000_000);

        let mut unrelated = mk_player(
            "org.mpris.MediaPlayer2.gamma",
            "Gamma",
            PlaybackStatus::Paused,
            "Other Player",
        );
        unrelated.length_us = Some(300_000_000);
        unrelated.position_us = Some(20_000_000);

        svc.set_players(vec![alpha, beta, unrelated], true);
        {
            let mut guard = svc
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.bus_owners.insert(
                "org.mpris.MediaPlayer2.alpha".to_owned(),
                ":1.77".to_owned(),
            );
            guard
                .bus_owners
                .insert("org.mpris.MediaPlayer2.beta".to_owned(), ":1.77".to_owned());
            guard.bus_owners.insert(
                "org.mpris.MediaPlayer2.gamma".to_owned(),
                ":1.88".to_owned(),
            );
        }

        let snap = svc
            .apply_seeked_signal(":1.77", 150_000_000, 1_700_000_010_000)
            .expect("shared sender seeked updates both owned players");
        let find = |key: &str| {
            snap.players
                .iter()
                .find(|p| p.key == key)
                .expect("player present")
        };

        // Alpha is clamped to its 60s length; Beta accepts full 150s; Gamma is untouched.
        assert_eq!(find("alpha").position_us, Some(60_000_000));
        assert_eq!(
            find("alpha").position_updated_at_ms,
            Some(1_700_000_010_000)
        );
        assert_eq!(find("beta").position_us, Some(150_000_000));
        assert_eq!(find("beta").position_updated_at_ms, Some(1_700_000_010_000));
        assert_eq!(find("gamma").position_us, Some(20_000_000));
        assert_eq!(find("gamma").position_updated_at_ms, None);
    }

    #[tokio::test]
    async fn stop_returns_dbus_error_when_no_player_or_offline() {
        let svc = MediaService::offline();
        let no_player = svc.stop().await.expect_err("no active player");
        assert!(matches!(no_player, ServiceError::Dbus(_)));

        let player = mk_player(
            "org.mpris.MediaPlayer2.spotify",
            "Spotify",
            PlaybackStatus::Playing,
            "Track",
        );
        svc.set_players(vec![player], true);

        let offline_err = svc.stop().await.expect_err("offline D-Bus error");
        assert!(matches!(offline_err, ServiceError::Dbus(_)));
    }
}
