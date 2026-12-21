// SPDX-License-Identifier: MIT

//! MPRIS2 media player service (`org.mpris.MediaPlayer2.*`) over `zbus` with bounded remote
//! album-art caching.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

use crate::ServiceError;

mod artwork;
mod watcher;
use artwork::{ArtCacheEntry, default_art_cache_dir};
pub use artwork::{is_remote_art_url, remote_art_cache_path};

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
    fn matches_key(&self, key: &str) -> bool {
        self.key == key || self.bus_name == key
    }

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
                || overlaps(&app_lower, &key_base)
                || (!ident_lower.is_empty() && overlaps(&app_lower, &ident_lower)))
    })
}

fn overlaps(app: &str, player: &str) -> bool {
    app.contains(player) || player.contains(app)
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
    selected_key
        .and_then(|wanted| ranked.iter().find(|p| p.matches_key(wanted)))
        .or_else(|| ranked.first())
        .cloned()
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
            && !ranked.iter().any(|p| p.matches_key(sel))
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

struct SeekResult {
    offset_us: i64,
    authoritative_pos: Option<u64>,
    now_ms: u64,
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

    fn finalize_seek_position(&self, before_seek: &MprisPlayer, result: SeekResult) {
        let SeekResult {
            offset_us,
            authoritative_pos,
            now_ms,
        } = result;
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

    async fn invoke_player_method(&self, method: &str) -> Result<(), ServiceError> {
        let active = self
            .snapshot()
            .active
            .ok_or_else(|| ServiceError::Dbus("no active MPRIS player".to_owned()))?;
        self.invoke_player_method_on(active.bus_name, method).await
    }

    async fn invoke_player_method_on(
        &self,
        bus_name: String,
        method: &str,
    ) -> Result<(), ServiceError> {
        let conn =
            self.inner.connection.lock().await.clone().ok_or_else(|| {
                ServiceError::Dbus("MPRIS session D-Bus not connected".to_owned())
            })?;
        let proxy = Proxy::new(&conn, bus_name, MPRIS_OBJECT_PATH, MPRIS_PLAYER_INTERFACE)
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

    /// Toggles playback (`PlayPause`) on a specific player bus name.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if D-Bus is disconnected or rejects the call.
    pub async fn play_pause_on(&self, bus_name: &str) -> Result<(), ServiceError> {
        self.invoke_player_method_on(bus_name.to_owned(), "PlayPause")
            .await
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

    /// Skips to the next track (`Next`) on a specific player bus name.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if D-Bus is disconnected or rejects the call.
    pub async fn next_on(&self, bus_name: &str) -> Result<(), ServiceError> {
        self.invoke_player_method_on(bus_name.to_owned(), "Next")
            .await
    }

    /// Skips to the previous track (`Previous`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn previous(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Previous").await
    }

    /// Skips to the previous track (`Previous`) on a specific player bus name.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if D-Bus is disconnected or rejects the call.
    pub async fn previous_on(&self, bus_name: &str) -> Result<(), ServiceError> {
        self.invoke_player_method_on(bus_name.to_owned(), "Previous")
            .await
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
        self.finalize_seek_position(
            &active,
            SeekResult {
                offset_us,
                authoritative_pos,
                now_ms: now_epoch_ms(),
            },
        );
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
        PlayerProperties {
            root: &root_props,
            player: &player_props,
        },
        explicit_position.as_ref(),
        now_epoch_ms(),
    );
    player.owner_pid = owner_pid;
    Some(player)
}

struct PlayerProperties<'a> {
    root: &'a HashMap<String, OwnedValue>,
    player: &'a HashMap<String, OwnedValue>,
}

fn parse_artist(metadata: &HashMap<String, OwnedValue>) -> String {
    metadata
        .get("xesam:artist")
        .and_then(|v| Vec::<String>::try_from(v.clone()).ok())
        .map(|list| {
            list.into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .or_else(|| owned_str(metadata, "xesam:artist"))
        .unwrap_or_default()
}

fn parse_mpris_player_props(
    bus_name: &str,
    properties: PlayerProperties<'_>,
    explicit_position: Option<&OwnedValue>,
    now_ms: u64,
) -> MprisPlayer {
    let PlayerProperties {
        root: root_props,
        player: player_props,
    } = properties;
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

    let artist = parse_artist(&metadata);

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
mod tests;
