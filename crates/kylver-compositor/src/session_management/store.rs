// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use kylver_core::Rect;
use serde::{Deserialize, Serialize};
use tracing::warn;

pub const MAX_SESSIONS: usize = 256;
pub const MAX_TOPLEVELS_PER_SESSION: usize = 64;
pub const SESSION_TTL_SECS: u64 = 30 * 24 * 60 * 60;
pub const SESSION_DEBOUNCE_DELAY: Duration = Duration::from_millis(500);
pub const MAX_SESSION_ID_BYTES: usize = 256;
pub const MAX_TOPLEVEL_NAME_BYTES: usize = 256;
pub const MAX_NAMESPACE_COMPONENT_BYTES: usize = 256;
pub const MAX_SESSION_FILE_BYTES: u64 = 256 * 1024;
pub const SESSION_SCHEMA_VERSION: u32 = 1;
pub const SESSION_DIR_MODE: u32 = 0o700;
pub const SESSION_FILE_MODE: u32 = 0o600;
const SESSION_ID_BYTES: usize = 16;
const GENERATED_SESSION_ID_LEN: usize = SESSION_ID_BYTES * 2;
const MIN_TILED_WEIGHT: f32 = 0.1;
const MAX_TILED_WEIGHT: f32 = 100.0;

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const fn default_workspace() -> u32 {
    1
}

#[must_use]
pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[must_use]
pub fn default_session_store_dir() -> Option<PathBuf> {
    kylver_tokens::paths::XdgEnv::from_env()
        .kylver_state_dir()
        .map(|dir| dir.join("sessions"))
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionNamespace {
    Unsandboxed,
    Sandboxed {
        sandbox_engine: String,
        app_id: String,
    },
}

impl SessionNamespace {
    #[must_use]
    pub fn sandboxed(sandbox_engine: Option<&str>, app_id: Option<&str>) -> Self {
        Self::Sandboxed {
            sandbox_engine: sanitize_namespace_component(sandbox_engine.unwrap_or("")),
            app_id: sanitize_namespace_component(app_id.unwrap_or("")),
        }
    }

    #[must_use]
    fn sanitized(self) -> Self {
        match self {
            Self::Unsandboxed => Self::Unsandboxed,
            Self::Sandboxed {
                sandbox_engine,
                app_id,
            } => Self::Sandboxed {
                sandbox_engine: sanitize_namespace_component(&sandbox_engine),
                app_id: sanitize_namespace_component(&app_id),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionKey {
    pub namespace: SessionNamespace,
    pub session_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SavedRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl SavedRect {
    #[must_use]
    pub fn from_rect(rect: Rect) -> Option<Self> {
        let valid = rect.x.is_finite()
            && rect.y.is_finite()
            && rect.width.is_finite()
            && rect.height.is_finite()
            && rect.width > 0.0
            && rect.height > 0.0;
        valid.then_some(Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        })
    }

    #[must_use]
    pub fn to_rect(self) -> Option<Rect> {
        let valid = self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0;
        valid.then_some(Rect::new(self.x, self.y, self.width, self.height))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedToplevelState {
    #[serde(default)]
    pub has_saved_state: bool,
    #[serde(default)]
    pub output_serial: String,
    #[serde(default)]
    pub output_name: String,
    #[serde(default = "default_workspace")]
    pub workspace: u32,
    #[serde(default)]
    pub floating: bool,
    #[serde(default)]
    pub floating_rect: Option<SavedRect>,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub tiled_weight: Option<f32>,
    #[serde(default)]
    pub last_used_epoch_secs: u64,
}

impl PersistedToplevelState {
    #[must_use]
    pub fn empty(now_secs: u64) -> Self {
        Self {
            workspace: 1,
            last_used_epoch_secs: now_secs,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.output_serial = sanitize_namespace_component(&self.output_serial);
        self.output_name = sanitize_namespace_component(&self.output_name);
        self.workspace = self.workspace.max(1);
        self.floating_rect = self
            .floating_rect
            .and_then(|r| SavedRect::from_rect(Rect::new(r.x, r.y, r.width, r.height)));
        self.tiled_weight = sanitize_tiled_weight(self.tiled_weight);
        self
    }

    #[must_use]
    pub fn same_window_state(&self, other: &Self) -> bool {
        self.has_saved_state == other.has_saved_state
            && self.output_serial == other.output_serial
            && self.output_name == other.output_name
            && self.workspace == other.workspace
            && self.floating == other.floating
            && self.floating_rect == other.floating_rect
            && self.maximized == other.maximized
            && self.fullscreen == other.fullscreen
            && self.tiled_weight == other.tiled_weight
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedSession {
    pub version: u32,
    pub session_id: String,
    pub namespace: SessionNamespace,
    pub last_used_epoch_secs: u64,
    #[serde(default)]
    pub toplevels: BTreeMap<String, PersistedToplevelState>,
}

#[must_use]
pub fn sanitize_tiled_weight(weight: Option<f32>) -> Option<f32> {
    weight
        .filter(|w| w.is_finite())
        .map(|w| w.clamp(MIN_TILED_WEIGHT, MAX_TILED_WEIGHT))
}

fn is_valid_identifier(raw: &str, max_bytes: usize) -> bool {
    !raw.is_empty()
        && raw.len() <= max_bytes
        && raw != "."
        && !raw.contains("..")
        && !raw.contains('/')
        && !raw.contains('\\')
        && !raw.chars().any(char::is_control)
}

#[must_use]
pub fn is_valid_session_id(raw: &str) -> bool {
    is_valid_identifier(raw, MAX_SESSION_ID_BYTES)
}

#[must_use]
pub fn is_valid_toplevel_name(raw: &str) -> bool {
    is_valid_identifier(raw, MAX_TOPLEVEL_NAME_BYTES)
}

#[must_use]
pub fn is_valid_generated_session_id(raw: &str) -> bool {
    raw.len() == GENERATED_SESSION_ID_LEN
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[must_use]
pub fn sanitize_namespace_component(raw: &str) -> String {
    // Percent-escape control chars, `%`, path separators, and `..` so sanitization stays injective.
    let mut out = String::with_capacity(raw.len().min(MAX_NAMESPACE_COMPONENT_BYTES));
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        let mut encoded = String::new();
        let next_piece = if ch == '.' && chars.peek() == Some(&'.') {
            chars.next();
            "%2E%2E"
        } else if ch.is_control() || matches!(ch, '%' | '/' | '\\') {
            for byte in ch.to_string().bytes() {
                encoded.push_str(&format!("%{byte:02X}"));
            }
            encoded.as_str()
        } else {
            encoded.push(ch);
            encoded.as_str()
        };
        if out.len() + next_piece.len() > MAX_NAMESPACE_COMPONENT_BYTES {
            break;
        }
        out.push_str(next_piece);
    }
    out
}

fn read_urandom_128() -> io::Result<[u8; SESSION_ID_BYTES]> {
    let mut buf = [0u8; SESSION_ID_BYTES];
    let mut file = File::open("/dev/urandom")?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn encode_hex_128(bytes: [u8; SESSION_ID_BYTES]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(GENERATED_SESSION_ID_LEN);
    for b in bytes {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    out
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        DirBuilder::new()
            .recursive(true)
            .mode(SESSION_DIR_MODE)
            .create(dir)?;
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "session store path is not a regular directory",
        ));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(SESSION_DIR_MODE))?;
    Ok(())
}

fn session_file_path(dir: &Path, session_id: &str) -> io::Result<PathBuf> {
    if !is_valid_generated_session_id(session_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing filesystem path for non-generated session_id",
        ));
    }
    Ok(dir.join(format!("{session_id}.json")))
}

fn write_session_file_atomic(dir: &Path, session: &PersistedSession) -> io::Result<()> {
    let final_path = session_file_path(dir, &session.session_id)?;
    ensure_private_dir(dir)?;
    let bytes = serde_json::to_vec(session)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if bytes.len() as u64 > MAX_SESSION_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "serialized session exceeds maximum size",
        ));
    }
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(
        ".{}.tmp.{}.{seq}",
        session.session_id,
        std::process::id()
    ));
    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(SESSION_FILE_MODE)
            .open(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn delete_session_file(dir: &Path, session_id: &str) -> io::Result<()> {
    let path = session_file_path(dir, session_id)?;
    if !dir.exists() {
        return Ok(());
    }
    let dir_meta = fs::symlink_metadata(dir)?;
    if !dir_meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "session store path is not a regular directory",
        ));
    }
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn parse_session_file(path: &Path, stem: &str) -> Option<PersistedSession> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_SESSION_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let mut parsed: PersistedSession = serde_json::from_slice(&bytes).ok()?;
    if parsed.version != SESSION_SCHEMA_VERSION || parsed.session_id != stem {
        return None;
    }
    parsed.namespace = parsed.namespace.sanitized();
    parsed.toplevels = parsed
        .toplevels
        .into_iter()
        .filter(|(name, _)| is_valid_toplevel_name(name))
        .map(|(name, state)| (name, state.sanitized()))
        .collect();
    Some(parsed)
}

fn is_expired(last_used_epoch_secs: u64, now_epoch_secs: u64) -> bool {
    now_epoch_secs.saturating_sub(last_used_epoch_secs) > SESSION_TTL_SECS
}

fn oldest_toplevel_name(
    toplevels: &BTreeMap<String, PersistedToplevelState>,
    live_names: &HashSet<String>,
) -> Option<String> {
    let unattached = toplevels
        .iter()
        .filter(|(name, _)| !live_names.contains(*name))
        .min_by_key(|(name, state)| (state.last_used_epoch_secs, name.as_str()))
        .map(|(name, _)| name.clone());
    unattached.or_else(|| {
        toplevels
            .iter()
            .min_by_key(|(name, state)| (state.last_used_epoch_secs, name.as_str()))
            .map(|(name, _)| name.clone())
    })
}

fn prune_toplevels_over_limit(
    toplevels: &mut BTreeMap<String, PersistedToplevelState>,
    live_names: &HashSet<String>,
    limit: usize,
) -> Vec<String> {
    let mut evicted = Vec::new();
    while toplevels.len() > limit {
        let Some(victim) = oldest_toplevel_name(toplevels, live_names) else {
            break;
        };
        toplevels.remove(&victim);
        evicted.push(victim);
    }
    evicted
}

#[derive(Debug, Default)]
pub struct SessionStore {
    dir: Option<PathBuf>,
    sessions: HashMap<SessionKey, PersistedSession>,
    used_ids: HashSet<String>,
    dirty_ids: HashSet<String>,
    debounce_deadline: Option<Instant>,
}

impl SessionStore {
    #[must_use]
    pub fn in_memory() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn load_from_dir(dir: Option<PathBuf>, now_secs: u64) -> Self {
        let mut store = Self {
            dir,
            ..Self::default()
        };
        store.reload(now_secs);
        store
    }

    #[must_use]
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    #[must_use]
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    #[must_use]
    pub fn dirty_count(&self) -> usize {
        self.dirty_ids.len()
    }

    #[must_use]
    pub fn get(&self, key: &SessionKey) -> Option<&PersistedSession> {
        self.sessions.get(key)
    }

    #[must_use]
    pub fn get_mut(&mut self, key: &SessionKey) -> Option<&mut PersistedSession> {
        self.sessions.get_mut(key)
    }

    pub fn set_dir_and_reload(&mut self, dir: Option<PathBuf>, now_secs: u64) {
        self.dir = dir;
        self.sessions.clear();
        self.used_ids.clear();
        self.dirty_ids.clear();
        self.debounce_deadline = None;
        self.reload(now_secs);
    }

    fn reload(&mut self, now_secs: u64) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        if !dir.exists() {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(&dir) else {
            return;
        };
        if !meta.file_type().is_dir() {
            warn!(path = %dir.display(), "refusing to load sessions from non-directory path");
            return;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(stem) = file_name.strip_suffix(".json") else {
                continue;
            };
            if !is_valid_generated_session_id(stem) {
                continue;
            }
            let Some(mut session) = parse_session_file(&path, stem) else {
                continue;
            };
            if is_expired(session.last_used_epoch_secs, now_secs) {
                let _ = delete_session_file(&dir, stem);
                continue;
            }
            let empty_live = HashSet::new();
            let pruned = prune_toplevels_over_limit(
                &mut session.toplevels,
                &empty_live,
                MAX_TOPLEVELS_PER_SESSION,
            );
            let id = session.session_id.clone();
            let key = SessionKey {
                namespace: session.namespace.clone(),
                session_id: id.clone(),
            };
            self.used_ids.insert(id.clone());
            self.sessions.insert(key, session);
            if !pruned.is_empty() {
                self.mark_dirty(&id, Instant::now());
            }
        }
        let empty_active = HashSet::new();
        for evicted in self.evict_sessions_over_limit(MAX_SESSIONS, &empty_active) {
            let _ = delete_session_file(&dir, &evicted.session_id);
        }
    }

    pub fn prune_expired(
        &mut self,
        now_secs: u64,
        active_keys: &HashSet<SessionKey>,
    ) -> Vec<SessionKey> {
        let expired: Vec<SessionKey> = self
            .sessions
            .iter()
            .filter(|(key, session)| {
                !active_keys.contains(*key) && is_expired(session.last_used_epoch_secs, now_secs)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in &expired {
            self.sessions.remove(key);
            self.used_ids.remove(&key.session_id);
            self.dirty_ids.remove(&key.session_id);
            if let Some(dir) = self.dir.as_deref()
                && let Err(err) = delete_session_file(dir, &key.session_id)
            {
                warn!(error = %err, session_id = %key.session_id, "failed to delete expired session file");
            }
        }
        expired
    }

    fn oldest_session_key(&self, active_keys: &HashSet<SessionKey>) -> Option<SessionKey> {
        let inactive = self
            .sessions
            .iter()
            .filter(|(key, _)| !active_keys.contains(*key))
            .min_by_key(|(key, s)| (s.last_used_epoch_secs, key.session_id.as_str()))
            .map(|(key, _)| key.clone());
        inactive.or_else(|| {
            self.sessions
                .iter()
                .min_by_key(|(key, s)| (s.last_used_epoch_secs, key.session_id.as_str()))
                .map(|(key, _)| key.clone())
        })
    }

    fn evict_sessions_over_limit(
        &mut self,
        limit: usize,
        active_keys: &HashSet<SessionKey>,
    ) -> Vec<SessionKey> {
        let mut evicted = Vec::new();
        while self.sessions.len() > limit {
            let Some(victim) = self.oldest_session_key(active_keys) else {
                break;
            };
            self.sessions.remove(&victim);
            self.used_ids.remove(&victim.session_id);
            self.dirty_ids.remove(&victim.session_id);
            if let Some(dir) = self.dir.as_deref()
                && let Err(err) = delete_session_file(dir, &victim.session_id)
            {
                warn!(error = %err, session_id = %victim.session_id, "failed to delete evicted session file");
            }
            evicted.push(victim);
        }
        evicted
    }

    fn generate_unique_session_id(&self) -> io::Result<String> {
        for _ in 0..8 {
            let candidate = encode_hex_128(read_urandom_128()?);
            if !self.used_ids.contains(&candidate) {
                return Ok(candidate);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to generate unique session id",
        ))
    }

    pub fn create_session(
        &mut self,
        namespace: SessionNamespace,
        active_keys: &HashSet<SessionKey>,
        now_secs: u64,
        now_instant: Instant,
    ) -> io::Result<(SessionKey, Vec<SessionKey>)> {
        let mut evicted = self.prune_expired(now_secs, active_keys);
        evicted.extend(self.evict_sessions_over_limit(MAX_SESSIONS.saturating_sub(1), active_keys));
        let session_id = self.generate_unique_session_id()?;
        let namespace = namespace.sanitized();
        let key = SessionKey {
            namespace: namespace.clone(),
            session_id: session_id.clone(),
        };
        self.used_ids.insert(session_id.clone());
        self.sessions.insert(
            key.clone(),
            PersistedSession {
                version: SESSION_SCHEMA_VERSION,
                session_id: session_id.clone(),
                namespace,
                last_used_epoch_secs: now_secs,
                toplevels: BTreeMap::new(),
            },
        );
        self.mark_dirty(&session_id, now_instant);
        Ok((key, evicted))
    }

    pub fn touch_session(&mut self, key: &SessionKey, now_secs: u64, now_instant: Instant) {
        if let Some(session) = self.sessions.get_mut(key)
            && session.last_used_epoch_secs != now_secs
        {
            session.last_used_epoch_secs = now_secs;
            let id = session.session_id.clone();
            self.mark_dirty(&id, now_instant);
        }
    }

    pub fn insert_toplevel_entry(
        &mut self,
        key: &SessionKey,
        name: String,
        entry: PersistedToplevelState,
        live_names: &HashSet<String>,
        now_secs: u64,
        now_instant: Instant,
    ) -> Vec<String> {
        let Some(session) = self.sessions.get_mut(key) else {
            return Vec::new();
        };
        let evicted = if session.toplevels.contains_key(&name) {
            Vec::new()
        } else {
            prune_toplevels_over_limit(
                &mut session.toplevels,
                live_names,
                MAX_TOPLEVELS_PER_SESSION.saturating_sub(1),
            )
        };
        session.toplevels.insert(name, entry);
        session.last_used_epoch_secs = now_secs;
        let id = session.session_id.clone();
        self.mark_dirty(&id, now_instant);
        evicted
    }

    pub fn update_toplevel_state(
        &mut self,
        key: &SessionKey,
        name: &str,
        next: PersistedToplevelState,
        now_secs: u64,
        now_instant: Instant,
    ) -> bool {
        let Some(session) = self.sessions.get_mut(key) else {
            return false;
        };
        let changed = match session.toplevels.get(name) {
            Some(prev) => !prev.same_window_state(&next),
            None => true,
        };
        if !changed {
            return false;
        }
        let mut updated = next.sanitized();
        updated.last_used_epoch_secs = now_secs;
        session.toplevels.insert(name.to_owned(), updated);
        session.last_used_epoch_secs = now_secs;
        let id = session.session_id.clone();
        self.mark_dirty(&id, now_instant);
        true
    }

    pub fn rename_toplevel(
        &mut self,
        key: &SessionKey,
        old_name: &str,
        new_name: String,
        now_secs: u64,
        now_instant: Instant,
    ) -> bool {
        let Some(session) = self.sessions.get_mut(key) else {
            return false;
        };
        if session.toplevels.contains_key(&new_name) {
            return false;
        }
        let Some(mut entry) = session.toplevels.remove(old_name) else {
            return false;
        };
        entry.last_used_epoch_secs = now_secs;
        session.toplevels.insert(new_name, entry);
        session.last_used_epoch_secs = now_secs;
        let id = session.session_id.clone();
        self.mark_dirty(&id, now_instant);
        true
    }

    pub fn remove_toplevel_immediately(
        &mut self,
        key: &SessionKey,
        name: &str,
        now_secs: u64,
    ) -> bool {
        let Some(session) = self.sessions.get_mut(key) else {
            return false;
        };
        if session.toplevels.remove(name).is_none() {
            return false;
        }
        session.last_used_epoch_secs = now_secs;
        let id = session.session_id.clone();
        self.flush_single(&id);
        true
    }

    pub fn remove_session_immediately(&mut self, key: &SessionKey) -> bool {
        let Some(_removed) = self.sessions.remove(key) else {
            return false;
        };
        self.used_ids.remove(&key.session_id);
        self.dirty_ids.remove(&key.session_id);
        if self.dirty_ids.is_empty() {
            self.debounce_deadline = None;
        }
        if let Some(dir) = self.dir.as_deref()
            && let Err(err) = delete_session_file(dir, &key.session_id)
        {
            warn!(error = %err, session_id = %key.session_id, "failed to remove session file");
        }
        true
    }

    fn mark_dirty(&mut self, session_id: &str, now_instant: Instant) {
        self.dirty_ids.insert(session_id.to_owned());
        self.debounce_deadline
            .get_or_insert(now_instant + SESSION_DEBOUNCE_DELAY);
    }

    fn flush_single(&mut self, session_id: &str) {
        self.dirty_ids.remove(session_id);
        if self.dirty_ids.is_empty() {
            self.debounce_deadline = None;
        }
        let Some(dir) = self.dir.as_deref() else {
            return;
        };
        let Some(session) = self.sessions.values().find(|s| s.session_id == session_id) else {
            return;
        };
        if let Err(err) = write_session_file_atomic(dir, session) {
            warn!(error = %err, session_id, "failed to persist session file");
        }
    }

    pub fn flush_due(&mut self, now_instant: Instant) -> usize {
        let Some(deadline) = self.debounce_deadline else {
            return 0;
        };
        if now_instant < deadline {
            return 0;
        }
        self.flush_all()
    }

    pub fn flush_all(&mut self) -> usize {
        self.debounce_deadline = None;
        if self.dirty_ids.is_empty() {
            return 0;
        }
        let ids: Vec<String> = self.dirty_ids.drain().collect();
        let Some(dir) = self.dir.as_deref() else {
            return 0;
        };
        let mut written = 0;
        for session_id in ids {
            let Some(session) = self.sessions.values().find(|s| s.session_id == session_id) else {
                continue;
            };
            match write_session_file_atomic(dir, session) {
                Ok(()) => written += 1,
                Err(err) => {
                    warn!(error = %err, session_id = %session_id, "failed to flush session file");
                }
            }
        }
        written
    }
}
