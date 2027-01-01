// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use kylver_core::Rect;
use rustix::{
    fs::{AtFlags, CWD, Mode, OFlags, openat, renameat, unlinkat},
    process::geteuid,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

pub const MAX_SESSIONS: usize = 256;
pub const MAX_SESSIONS_PER_SANDBOX_NAMESPACE: usize = 32;
pub const MAX_ACTIVE_SESSIONS_PER_CLIENT: usize = 16;
pub const MAX_TOPLEVELS_PER_SESSION: usize = 64;
pub const SESSION_TTL_SECS: u64 = 30 * 24 * 60 * 60;
pub const SESSION_DEBOUNCE_DELAY: Duration = Duration::from_millis(500);
pub const MAX_SESSION_ID_BYTES: usize = 256;
pub const MAX_TOPLEVEL_NAME_BYTES: usize = 256;
pub const MAX_NAMESPACE_COMPONENT_BYTES: usize = 256;
pub const MAX_ENCODED_NAMESPACE_COMPONENT_BYTES: usize = 16 * 1024;
pub const MAX_SESSION_FILE_BYTES: u64 = 256 * 1024;
pub const SESSION_SCHEMA_VERSION: u32 = 1;
pub const SESSION_DIR_MODE: u32 = 0o700;
pub const SESSION_FILE_MODE: u32 = 0o600;
const SESSION_ID_BYTES: usize = 16;
const GENERATED_SESSION_ID_LEN: usize = SESSION_ID_BYTES * 2;
const MIN_TILED_WEIGHT: f32 = 0.1;
const MAX_TILED_WEIGHT: f32 = 100.0;
const STALE_TMP_AGE: Duration = Duration::from_secs(60);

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
    MissingClientState,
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
    pub fn is_valid_encoded(&self) -> bool {
        match self {
            Self::Unsandboxed | Self::MissingClientState => true,
            Self::Sandboxed {
                sandbox_engine,
                app_id,
            } => {
                is_valid_sanitized_component(sandbox_engine) && is_valid_sanitized_component(app_id)
            }
        }
    }

    #[must_use]
    const fn max_sessions(&self) -> usize {
        match self {
            Self::Unsandboxed => MAX_SESSIONS,
            Self::Sandboxed { .. } | Self::MissingClientState => MAX_SESSIONS_PER_SANDBOX_NAMESPACE,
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
    pub fn from_raw_output(mut self, output_serial: &str, output_name: &str) -> Self {
        self.output_serial = sanitize_namespace_component(output_serial.trim());
        self.output_name = sanitize_namespace_component(output_name.trim());
        self.normalized_fields()
    }

    #[must_use]
    pub fn normalized_fields(mut self) -> Self {
        self.workspace = self.workspace.max(1);
        self.floating_rect = self
            .floating_rect
            .and_then(|r| SavedRect::from_rect(Rect::new(r.x, r.y, r.width, r.height)));
        self.tiled_weight = sanitize_tiled_weight(self.tiled_weight);
        self
    }

    #[must_use]
    pub fn has_valid_encoded_outputs(&self) -> bool {
        is_valid_sanitized_component(&self.output_serial)
            && is_valid_sanitized_component(&self.output_name)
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

fn is_upper_hex_digit(b: u8) -> bool {
    b.is_ascii_digit() || (b'A'..=b'F').contains(&b)
}

#[must_use]
pub fn is_valid_sanitized_component(encoded: &str) -> bool {
    if encoded.len() > MAX_ENCODED_NAMESPACE_COMPONENT_BYTES
        || encoded.contains("..")
        || encoded.contains('/')
        || encoded.contains('\\')
        || encoded.chars().any(char::is_control)
    {
        return false;
    }
    let bytes = encoded.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !is_upper_hex_digit(bytes[i + 1])
                || !is_upper_hex_digit(bytes[i + 2])
            {
                return false;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    true
}

#[must_use]
pub fn sanitize_namespace_component(raw: &str) -> String {
    // Percent-escape control chars, `%`, path separators, and `..` without truncating so encoding stays injective.
    let mut out = String::with_capacity(raw.len().min(MAX_NAMESPACE_COMPONENT_BYTES));
    let mut chars = raw.chars().peekable();
    let mut utf8_buf = [0u8; 4];
    while let Some(ch) = chars.next() {
        if ch == '.' && chars.peek() == Some(&'.') {
            chars.next();
            out.push_str("%2E%2E");
        } else if ch.is_control() || matches!(ch, '%' | '/' | '\\') {
            for &byte in ch.encode_utf8(&mut utf8_buf).as_bytes() {
                push_percent_byte(&mut out, byte);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn push_percent_byte(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(HEX[usize::from(byte >> 4)] as char);
    out.push(HEX[usize::from(byte & 0x0f)] as char);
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

fn is_owner_only_dir(meta: &fs::Metadata) -> bool {
    meta.file_type().is_dir()
        && meta.uid() == geteuid().as_raw()
        && (meta.permissions().mode() & 0o077) == 0
}

fn is_owner_only_file(meta: &fs::Metadata) -> bool {
    meta.file_type().is_file()
        && meta.uid() == geteuid().as_raw()
        && (meta.permissions().mode() & 0o077) == 0
}

fn open_dir_nofollow(dir: &Path) -> io::Result<File> {
    let fd = openat(
        CWD,
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let file = File::from(fd);
    let meta = file.metadata()?;
    if !meta.file_type().is_dir() || meta.uid() != geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "session store path is not a user-owned directory",
        ));
    }
    Ok(file)
}

fn ensure_private_dir_fd(dir: &Path) -> io::Result<File> {
    match DirBuilder::new()
        .recursive(true)
        .mode(SESSION_DIR_MODE)
        .create(dir)
    {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let dir_file = open_dir_nofollow(dir)?;
    dir_file.set_permissions(fs::Permissions::from_mode(SESSION_DIR_MODE))?;
    Ok(dir_file)
}

fn session_file_name(session_id: &str) -> io::Result<String> {
    if !is_valid_generated_session_id(session_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing filesystem path for non-generated session_id",
        ));
    }
    Ok(format!("{session_id}.json"))
}

fn is_stale_tmp_file_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('.') else {
        return false;
    };
    let Some((stem, _suffix)) = rest.split_once(".tmp.") else {
        return false;
    };
    is_valid_generated_session_id(stem)
}

fn cleanup_stale_tmp_files(dir_fd: &File, file_names: &[String]) {
    let now = SystemTime::now();
    for name in file_names {
        if !is_stale_tmp_file_name(name) {
            continue;
        }
        let Ok(fd) = openat(
            dir_fd,
            name.as_str(),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            continue;
        };
        let file = File::from(fd);
        let Ok(meta) = file.metadata() else {
            continue;
        };
        if !meta.file_type().is_file() || meta.uid() != geteuid().as_raw() {
            continue;
        }
        let is_old = meta
            .modified()
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age >= STALE_TMP_AGE);
        if is_old {
            let _ = unlinkat(dir_fd, name.as_str(), AtFlags::empty());
        }
    }
}

fn write_session_file_atomic(dir: &Path, session: &PersistedSession) -> io::Result<()> {
    let final_name = session_file_name(&session.session_id)?;
    let bytes = serde_json::to_vec(session)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if bytes.len() as u64 > MAX_SESSION_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "serialized session exceeds maximum size",
        ));
    }
    let dir_fd = ensure_private_dir_fd(dir)?;
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{}.tmp.{}.{seq}", session.session_id, std::process::id());
    let write_res = (|| -> io::Result<()> {
        let fd = openat(
            &dir_fd,
            tmp_name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(SESSION_FILE_MODE),
        )
        .map_err(io::Error::from)?;
        let mut file = File::from(fd);
        file.set_permissions(fs::Permissions::from_mode(SESSION_FILE_MODE))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
        return Err(err);
    }
    if let Err(err) =
        renameat(&dir_fd, tmp_name.as_str(), &dir_fd, final_name.as_str()).map_err(io::Error::from)
    {
        let _ = unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
        return Err(err);
    }
    dir_fd.sync_all()?;
    Ok(())
}

fn delete_session_file(dir: &Path, session_id: &str) -> io::Result<()> {
    let file_name = session_file_name(session_id)?;
    let dir_fd = match open_dir_nofollow(dir) {
        Ok(fd) => fd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    delete_session_file_in_dir(&dir_fd, &file_name)
}

fn delete_session_file_in_dir(dir_fd: &File, file_name: &str) -> io::Result<()> {
    match unlinkat(dir_fd, file_name, AtFlags::empty()).map_err(io::Error::from) {
        Ok(()) => {
            dir_fd.sync_all()?;
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn parse_session_file(dir_fd: &File, file_name: &str, stem: &str) -> Option<PersistedSession> {
    let fd = openat(
        dir_fd,
        file_name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let file = File::from(fd);
    let meta = file.metadata().ok()?;
    if !is_owner_only_file(&meta) || meta.len() > MAX_SESSION_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(4096));
    file.take(MAX_SESSION_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_SESSION_FILE_BYTES {
        return None;
    }
    let mut parsed: PersistedSession = serde_json::from_slice(&bytes).ok()?;
    if parsed.version != SESSION_SCHEMA_VERSION
        || parsed.session_id != stem
        || !parsed.namespace.is_valid_encoded()
    {
        return None;
    }
    parsed.toplevels = parsed
        .toplevels
        .into_iter()
        .filter(|(name, state)| is_valid_toplevel_name(name) && state.has_valid_encoded_outputs())
        .map(|(name, state)| (name, state.normalized_fields()))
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
    id_to_key: HashMap<String, SessionKey>,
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
    pub fn namespace_session_count(&self, namespace: &SessionNamespace) -> usize {
        self.sessions
            .keys()
            .filter(|key| &key.namespace == namespace)
            .count()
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
        self.id_to_key.clear();
        self.dirty_ids.clear();
        self.debounce_deadline = None;
        self.reload(now_secs);
    }

    fn reload(&mut self, now_secs: u64) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        let dir_fd = match open_dir_nofollow(&dir) {
            Ok(fd) => fd,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(err) => {
                warn!(path = %dir.display(), error = %err, "refusing to load sessions directory");
                return;
            }
        };
        let Ok(dir_meta) = dir_fd.metadata() else {
            return;
        };
        if !is_owner_only_dir(&dir_meta) {
            warn!(path = %dir.display(), mode = format_args!("{:o}", dir_meta.permissions().mode() & 0o777), "refusing to load sessions from non-private directory");
            return;
        }
        let Ok(path_meta) = fs::symlink_metadata(&dir) else {
            return;
        };
        if path_meta.dev() != dir_meta.dev() || path_meta.ino() != dir_meta.ino() {
            warn!(path = %dir.display(), "session store directory changed during reload");
            return;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        let file_names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        cleanup_stale_tmp_files(&dir_fd, &file_names);
        for file_name in file_names {
            let Some(stem) = file_name.strip_suffix(".json") else {
                continue;
            };
            if !is_valid_generated_session_id(stem) {
                continue;
            }
            let Some(mut session) = parse_session_file(&dir_fd, &file_name, stem) else {
                continue;
            };
            if is_expired(session.last_used_epoch_secs, now_secs) {
                let _ = delete_session_file_in_dir(&dir_fd, &file_name);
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
            self.id_to_key.insert(id.clone(), key.clone());
            self.sessions.insert(key, session);
            if !pruned.is_empty() {
                self.mark_dirty(&id, Instant::now());
            }
        }
        self.enforce_reload_limits(&dir_fd);
    }

    fn enforce_reload_limits(&mut self, dir_fd: &File) {
        let empty_active = HashSet::new();
        let namespaces: Vec<SessionNamespace> = self
            .sessions
            .keys()
            .map(|k| k.namespace.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        for ns in namespaces {
            let limit = ns.max_sessions();
            for evicted in self.evict_inactive_over_limit(Some(&ns), limit, &empty_active) {
                if let Ok(name) = session_file_name(&evicted.session_id) {
                    let _ = delete_session_file_in_dir(dir_fd, &name);
                }
            }
        }
        for evicted in self.evict_inactive_over_limit(None, MAX_SESSIONS, &empty_active) {
            if let Ok(name) = session_file_name(&evicted.session_id) {
                let _ = delete_session_file_in_dir(dir_fd, &name);
            }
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
            self.remove_session_record(key);
            if let Some(dir) = self.dir.as_deref()
                && let Err(err) = delete_session_file(dir, &key.session_id)
            {
                warn!(error = %err, session_id = %key.session_id, "failed to delete expired session file");
            }
        }
        expired
    }

    fn remove_session_record(&mut self, key: &SessionKey) -> Option<PersistedSession> {
        let removed = self.sessions.remove(key)?;
        self.id_to_key.remove(&key.session_id);
        self.dirty_ids.remove(&key.session_id);
        if self.dirty_ids.is_empty() {
            self.debounce_deadline = None;
        }
        Some(removed)
    }

    fn oldest_inactive_session_key(
        &self,
        namespace: Option<&SessionNamespace>,
        active_keys: &HashSet<SessionKey>,
    ) -> Option<SessionKey> {
        self.sessions
            .iter()
            .filter(|(key, _)| {
                namespace.is_none_or(|ns| &key.namespace == ns) && !active_keys.contains(*key)
            })
            .min_by_key(|(key, s)| (s.last_used_epoch_secs, key.session_id.as_str()))
            .map(|(key, _)| key.clone())
    }

    fn count_matching(&self, namespace: Option<&SessionNamespace>) -> usize {
        match namespace {
            Some(ns) => self.namespace_session_count(ns),
            None => self.sessions.len(),
        }
    }

    fn evict_inactive_over_limit(
        &mut self,
        namespace: Option<&SessionNamespace>,
        limit: usize,
        active_keys: &HashSet<SessionKey>,
    ) -> Vec<SessionKey> {
        let mut evicted = Vec::new();
        while self.count_matching(namespace) > limit {
            let Some(victim) = self.oldest_inactive_session_key(namespace, active_keys) else {
                break;
            };
            self.remove_session_record(&victim);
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
            if !self.id_to_key.contains_key(&candidate) {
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
        if !namespace.is_valid_encoded() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid encoded session namespace",
            ));
        }
        let session_id = self.generate_unique_session_id()?;
        let ns_limit = namespace.max_sessions();
        let mut evicted = self.prune_expired(now_secs, active_keys);
        if self.namespace_session_count(&namespace) >= ns_limit
            && self
                .oldest_inactive_session_key(Some(&namespace), active_keys)
                .is_none()
        {
            return Err(io::Error::new(
                io::ErrorKind::QuotaExceeded,
                "namespace active session quota reached",
            ));
        }
        if self.sessions.len() >= MAX_SESSIONS
            && self
                .oldest_inactive_session_key(None, active_keys)
                .is_none()
        {
            return Err(io::Error::new(
                io::ErrorKind::QuotaExceeded,
                "global active session quota reached",
            ));
        }
        evicted.extend(self.evict_inactive_over_limit(
            Some(&namespace),
            ns_limit.saturating_sub(1),
            active_keys,
        ));
        evicted.extend(self.evict_inactive_over_limit(
            None,
            MAX_SESSIONS.saturating_sub(1),
            active_keys,
        ));
        let key = SessionKey {
            namespace: namespace.clone(),
            session_id: session_id.clone(),
        };
        self.id_to_key.insert(session_id.clone(), key.clone());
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
        session.toplevels.insert(name, entry.normalized_fields());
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
        let mut updated = next.normalized_fields();
        let changed = match session.toplevels.get(name) {
            Some(prev) => !prev.same_window_state(&updated),
            None => true,
        };
        if !changed {
            return false;
        }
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
        if self.remove_session_record(key).is_none() {
            return false;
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

    fn session_by_id(&self, session_id: &str) -> Option<&PersistedSession> {
        let key = self.id_to_key.get(session_id)?;
        self.sessions.get(key)
    }

    fn flush_single(&mut self, session_id: &str) {
        let Some(dir) = self.dir.as_deref() else {
            self.dirty_ids.remove(session_id);
            if self.dirty_ids.is_empty() {
                self.debounce_deadline = None;
            }
            return;
        };
        let Some(session) = self.session_by_id(session_id) else {
            self.dirty_ids.remove(session_id);
            if self.dirty_ids.is_empty() {
                self.debounce_deadline = None;
            }
            return;
        };
        match write_session_file_atomic(dir, session) {
            Ok(()) => {
                self.dirty_ids.remove(session_id);
                if self.dirty_ids.is_empty() {
                    self.debounce_deadline = None;
                }
            }
            Err(err) => {
                self.mark_dirty(session_id, Instant::now());
                warn!(error = %err, session_id, "failed to persist session file; keeping dirty for retry");
            }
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
        if self.dirty_ids.is_empty() {
            self.debounce_deadline = None;
            return 0;
        }
        let Some(dir) = self.dir.as_deref() else {
            self.dirty_ids.clear();
            self.debounce_deadline = None;
            return 0;
        };
        let ids: Vec<String> = self.dirty_ids.iter().cloned().collect();
        let mut written = 0;
        let mut remaining = HashSet::new();
        for session_id in ids {
            let Some(session) = self.session_by_id(&session_id) else {
                continue;
            };
            match write_session_file_atomic(dir, session) {
                Ok(()) => written += 1,
                Err(err) => {
                    warn!(error = %err, session_id = %session_id, "failed to flush session file; keeping dirty for retry");
                    remaining.insert(session_id);
                }
            }
        }
        self.dirty_ids = remaining;
        self.debounce_deadline =
            (!self.dirty_ids.is_empty()).then(|| Instant::now() + SESSION_DEBOUNCE_DELAY);
        written
    }
}
