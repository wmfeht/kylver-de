// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use rustix::{
    fs::{Mode, OFlags, fchmod, open as rustix_open},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, warn};

pub const RESTORE_TOKEN_SCHEMA_VERSION: u32 = 1;

pub const MAX_RESTORE_TOKENS: usize = 128;

pub const MAX_STORE_FILE_BYTES: u64 = 512 * 1024;

pub const RESTORE_TOKEN_TTL_MS: u64 = 90 * 24 * 60 * 60 * 1_000;

pub const PERSIST_MODE_NONE: u32 = 0;

pub const PERSIST_MODE_APPLICATION: u32 = 1;

pub const PERSIST_MODE_PERSISTENT: u32 = 2;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum PersistMode {
    #[default]
    DoNotPersist = PERSIST_MODE_NONE,
    Application = PERSIST_MODE_APPLICATION,
    Persistent = PERSIST_MODE_PERSISTENT,
}

impl PersistMode {
    #[must_use]
    pub const fn from_portal_u32(raw: u32) -> Option<Self> {
        match raw {
            PERSIST_MODE_NONE => Some(Self::DoNotPersist),
            PERSIST_MODE_APPLICATION => Some(Self::Application),
            PERSIST_MODE_PERSISTENT => Some(Self::Persistent),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestoreTargetKind {
    Monitor,
    Window,
    RemoteDesktop,
    InputCapture,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreTargetSpec {
    pub target_kind: RestoreTargetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreTokenRecord {
    pub target_kind: RestoreTargetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_targets: Vec<RestoreTargetSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_device_types: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_capture_capabilities: Option<u32>,
    pub cursor_mode: u32,
    pub persist_mode: u32,
    pub updated_unix_ms: u64,
}

impl RestoreTokenRecord {
    #[must_use]
    pub fn all_targets(&self) -> Vec<RestoreTargetSpec> {
        let mut out = Vec::with_capacity(1 + self.extra_targets.len());
        out.push(RestoreTargetSpec {
            target_kind: self.target_kind,
            connector_name: self.connector_name.clone(),
            target_app_id: self.target_app_id.clone(),
            window_title_hint: self.window_title_hint.clone(),
        });
        out.extend(self.extra_targets.iter().cloned());
        out
    }

    #[must_use]
    pub fn from_targets(
        targets: &[RestoreTargetSpec],
        cursor_mode: u32,
        persist_mode: PersistMode,
        updated_unix_ms: u64,
    ) -> Option<Self> {
        let first = targets.first()?;
        let extra = if targets.len() > 1 {
            targets[1..].to_vec()
        } else {
            Vec::new()
        };
        Some(Self {
            target_kind: first.target_kind,
            connector_name: first.connector_name.clone(),
            target_app_id: first.target_app_id.clone(),
            window_title_hint: first.window_title_hint.clone(),
            extra_targets: extra,
            remote_device_types: None,
            input_capture_capabilities: None,
            cursor_mode,
            persist_mode: persist_mode.as_u32(),
            updated_unix_ms,
        })
    }

    #[must_use]
    pub fn for_remote_desktop(
        device_types: u32,
        targets: &[RestoreTargetSpec],
        cursor_mode: u32,
        persist_mode: PersistMode,
        updated_unix_ms: u64,
    ) -> Self {
        if let Some(mut rec) =
            Self::from_targets(targets, cursor_mode, persist_mode, updated_unix_ms)
        {
            rec.remote_device_types = Some(device_types);
            return rec;
        }
        Self {
            target_kind: RestoreTargetKind::RemoteDesktop,
            connector_name: None,
            target_app_id: None,
            window_title_hint: None,
            extra_targets: Vec::new(),
            remote_device_types: Some(device_types),
            input_capture_capabilities: None,
            cursor_mode,
            persist_mode: persist_mode.as_u32(),
            updated_unix_ms,
        }
    }

    #[must_use]
    pub fn for_input_capture(
        capabilities: u32,
        persist_mode: PersistMode,
        updated_unix_ms: u64,
    ) -> Self {
        Self {
            target_kind: RestoreTargetKind::InputCapture,
            connector_name: None,
            target_app_id: None,
            window_title_hint: None,
            extra_targets: Vec::new(),
            remote_device_types: None,
            input_capture_capabilities: Some(capabilities),
            cursor_mode: 1,
            persist_mode: persist_mode.as_u32(),
            updated_unix_ms,
        }
    }
}

#[derive(Debug, Error)]
pub enum RestoreTokenError {
    #[error("invalid ScreenCast persist_mode: {0}")]
    InvalidPersistMode(u32),
    #[error("failed to read CSPRNG bytes from /dev/urandom: {0}")]
    Rng(#[source] io::Error),
    #[error("refusing symlink path for restore token store: {0}")]
    SymlinkRefused(PathBuf),
    #[error("restore token store I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("restore token store JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedEntry {
    app_id: String,
    token: String,
    record: RestoreTokenRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedStoreFile {
    version: u32,
    entries: Vec<PersistedEntry>,
}

#[must_use]
pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|dur| u64::try_from(dur.as_millis()).ok())
        .unwrap_or(0)
}

#[must_use]
pub fn default_restore_tokens_path() -> Option<PathBuf> {
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME")
        && !state_home.is_empty()
    {
        return Some(
            PathBuf::from(state_home)
                .join("kylver")
                .join("portal-restore-tokens.json"),
        );
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("kylver")
                .join("portal-restore-tokens.json")
        })
}

pub fn generate_restore_token() -> Result<String, RestoreTokenError> {
    let mut bytes = [0_u8; 16];
    let mut rng = File::open("/dev/urandom").map_err(RestoreTokenError::Rng)?;
    rng.read_exact(&mut bytes).map_err(RestoreTokenError::Rng)?;

    // Set RFC 4122 version 4 and variant 1 bits.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    ))
}

#[derive(Debug, Clone)]
pub struct RestoreTokenStore {
    path: Option<PathBuf>,
    entries: HashMap<(String, String), RestoreTokenRecord>,
    max_entries: usize,
    ttl_ms: u64,
}

impl RestoreTokenStore {
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            path: None,
            entries: HashMap::new(),
            max_entries: MAX_RESTORE_TOKENS,
            ttl_ms: RESTORE_TOKEN_TTL_MS,
        }
    }

    #[must_use]
    pub fn load_default() -> Self {
        let Some(path) = default_restore_tokens_path() else {
            return Self::in_memory();
        };
        Self::load_from_path(path, current_unix_ms())
    }

    #[must_use]
    pub fn load_from_path(path: PathBuf, now_unix_ms: u64) -> Self {
        let mut store = Self {
            path: Some(path.clone()),
            ..Self::in_memory()
        };
        let Some(parsed) = PersistedStoreFile::load(&path) else {
            return store;
        };
        for entry in parsed.entries {
            if entry.token.is_empty() || entry.record.persist_mode != PERSIST_MODE_PERSISTENT {
                continue;
            }
            if is_expired(entry.record.updated_unix_ms, now_unix_ms, store.ttl_ms) {
                continue;
            }
            store
                .entries
                .insert((entry.app_id, entry.token), entry.record);
        }
        let _ = store.evict_lru_if_needed();
        store
    }
}

impl PersistedStoreFile {
    fn open_regular_file(path: &Path) -> Option<File> {
        if let Some(parent) = path.parent()
            && has_symlink_component(parent).is_some()
        {
            warn!(
                path = %path.display(),
                "refusing restore token store inside symlinked directory; starting empty"
            );
            return None;
        }

        let fd = match rustix_open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return None,
            Err(Errno::LOOP) => {
                warn!(
                    path = %path.display(),
                    "refusing symlinked restore token store; starting empty"
                );
                return None;
            }
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %io::Error::from(err),
                    "failed to open restore token store"
                );
                return None;
            }
        };

        let file = File::from(fd);
        let meta = match file.metadata() {
            Ok(meta) => meta,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to fstat restore token store");
                return None;
            }
        };
        if !meta.is_file() {
            warn!(
                path = %path.display(),
                "refusing non-regular file (e.g. FIFO/directory) for restore token store; starting empty"
            );
            return None;
        }
        if meta.len() > MAX_STORE_FILE_BYTES {
            warn!(
                path = %path.display(),
                size = meta.len(),
                "restore token store exceeds maximum allowed size; starting empty"
            );
            return None;
        }
        Some(file)
    }

    fn load(path: &Path) -> Option<Self> {
        let file = Self::open_regular_file(path)?;
        let mut raw = String::new();
        if let Err(err) = file.take(MAX_STORE_FILE_BYTES + 1).read_to_string(&mut raw) {
            warn!(path = %path.display(), error = %err, "failed to read restore token store");
            return None;
        }
        if raw.len() as u64 > MAX_STORE_FILE_BYTES {
            warn!(
                path = %path.display(),
                size = raw.len(),
                "restore token store exceeded maximum allowed read size; starting empty"
            );
            return None;
        }

        let parsed: PersistedStoreFile = match serde_json::from_str(&raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to parse restore token store JSON");
                return None;
            }
        };

        if parsed.version != RESTORE_TOKEN_SCHEMA_VERSION {
            warn!(
                path = %path.display(),
                version = parsed.version,
                expected = RESTORE_TOKEN_SCHEMA_VERSION,
                "ignoring restore token store with unsupported schema version"
            );
            return None;
        }
        Some(parsed)
    }
}

impl RestoreTokenStore {
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn issue(
        &mut self,
        app_id: &str,
        record: RestoreTokenRecord,
        now_unix_ms: u64,
    ) -> Result<Option<String>, RestoreTokenError> {
        self.rotate(app_id, None, record, now_unix_ms)
    }

    pub fn rotate(
        &mut self,
        app_id: &str,
        old_token: Option<&str>,
        mut new_record: RestoreTokenRecord,
        now_unix_ms: u64,
    ) -> Result<Option<String>, RestoreTokenError> {
        let mode = PersistMode::from_portal_u32(new_record.persist_mode).ok_or(
            RestoreTokenError::InvalidPersistMode(new_record.persist_mode),
        )?;

        let mut disk_dirty = old_token
            .filter(|token| !token.is_empty())
            .and_then(|token| self.entries.remove(&(app_id.to_owned(), token.to_owned())))
            .is_some_and(|record| record.persist_mode == PERSIST_MODE_PERSISTENT);

        if mode == PersistMode::DoNotPersist {
            if disk_dirty {
                self.save_persistent_to_disk()?;
            }
            return Ok(None);
        }

        disk_dirty |= self.prune_expired_tracking_persistent(now_unix_ms);
        new_record.updated_unix_ms = now_unix_ms;

        let token = generate_restore_token()?;
        self.entries
            .insert((app_id.to_owned(), token.clone()), new_record);
        disk_dirty |= self.evict_lru_if_needed();

        if mode == PersistMode::Persistent || disk_dirty {
            self.save_persistent_to_disk()?;
        }
        Ok(Some(token))
    }

    pub fn redeem_if<T>(
        &mut self,
        app_id: &str,
        token: &str,
        now_unix_ms: u64,
        validate: impl FnOnce(&RestoreTokenRecord) -> Option<T>,
    ) -> Option<T> {
        self.redeem_if_inner(app_id, token, now_unix_ms, false, validate)
    }

    pub fn redeem_and_consume_if<T>(
        &mut self,
        app_id: &str,
        token: &str,
        now_unix_ms: u64,
        validate: impl FnOnce(&RestoreTokenRecord) -> Option<T>,
    ) -> Option<T> {
        self.redeem_if_inner(app_id, token, now_unix_ms, true, validate)
    }

    fn redeem_if_inner<T>(
        &mut self,
        app_id: &str,
        token: &str,
        now_unix_ms: u64,
        consume_on_match: bool,
        validate: impl FnOnce(&RestoreTokenRecord) -> Option<T>,
    ) -> Option<T> {
        if token.is_empty() {
            return None;
        }
        let key = (app_id.to_owned(), token.to_owned());
        let expired_or_valid = self.entries.get(&key).map(|rec| {
            (
                is_expired(rec.updated_unix_ms, now_unix_ms, self.ttl_ms),
                rec.persist_mode == PERSIST_MODE_PERSISTENT,
            )
        });

        match expired_or_valid {
            None => None,
            Some((true, was_persistent)) => {
                let _ = self.entries.remove(&key);
                if was_persistent && let Err(err) = self.save_persistent_to_disk() {
                    debug!(error = %err, "failed to flush expired restore token removal");
                }
                None
            }
            Some((false, was_persistent)) => {
                let result = {
                    let rec = self.entries.get(&key)?;
                    validate(rec)?
                };
                if consume_on_match {
                    let _ = self.entries.remove(&key);
                } else if let Some(rec) = self.entries.get_mut(&key) {
                    rec.updated_unix_ms = now_unix_ms;
                }
                if was_persistent && let Err(err) = self.save_persistent_to_disk() {
                    debug!(
                        error = %err,
                        consumed = consume_on_match,
                        "failed to flush restore token update"
                    );
                }
                Some(result)
            }
        }
    }

    pub fn redeem(
        &mut self,
        app_id: &str,
        token: &str,
        now_unix_ms: u64,
    ) -> Option<RestoreTokenRecord> {
        let mut updated = self.redeem_if(app_id, token, now_unix_ms, |rec| Some(rec.clone()))?;
        updated.updated_unix_ms = now_unix_ms;
        Some(updated)
    }

    pub fn revoke(&mut self, app_id: &str, token: &str) -> Result<bool, RestoreTokenError> {
        let key = (app_id.to_owned(), token.to_owned());
        let removed = self.entries.remove(&key);
        if let Some(rec) = removed {
            if rec.persist_mode == PERSIST_MODE_PERSISTENT {
                self.save_persistent_to_disk()?;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn prune_expired(&mut self, now_unix_ms: u64) -> usize {
        let before = self.entries.len();
        let ttl_ms = self.ttl_ms;
        self.entries
            .retain(|_, rec| !is_expired(rec.updated_unix_ms, now_unix_ms, ttl_ms));
        before.saturating_sub(self.entries.len())
    }

    fn prune_expired_tracking_persistent(&mut self, now_unix_ms: u64) -> bool {
        let ttl_ms = self.ttl_ms;
        let mut removed_persistent = false;
        self.entries.retain(|_, rec| {
            let keep = !is_expired(rec.updated_unix_ms, now_unix_ms, ttl_ms);
            if !keep && rec.persist_mode == PERSIST_MODE_PERSISTENT {
                removed_persistent = true;
            }
            keep
        });
        removed_persistent
    }

    fn evict_lru_if_needed(&mut self) -> bool {
        let mut evicted_persistent = false;
        while self.entries.len() > self.max_entries {
            let oldest_key = self
                .entries
                .iter()
                .min_by(|(k_a, r_a), (k_b, r_b)| {
                    r_a.updated_unix_ms
                        .cmp(&r_b.updated_unix_ms)
                        .then_with(|| k_a.cmp(k_b))
                })
                .map(|(k, _)| k.clone());
            if let Some(key) = oldest_key {
                if let Some(evicted) = self.entries.remove(&key)
                    && evicted.persist_mode == PERSIST_MODE_PERSISTENT
                {
                    evicted_persistent = true;
                }
            } else {
                break;
            }
        }
        evicted_persistent
    }

    fn save_persistent_to_disk(&self) -> Result<(), RestoreTokenError> {
        let Some(target_path) = self.path.as_deref() else {
            return Ok(());
        };
        let parent = target_path.parent().ok_or_else(|| {
            RestoreTokenError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "restore token path has no parent directory",
            ))
        })?;

        ensure_private_dir_strict(parent).map_err(RestoreTokenError::from)?;

        if let Ok(meta) = fs::symlink_metadata(target_path)
            && meta.file_type().is_symlink()
        {
            return Err(RestoreTokenError::SymlinkRefused(target_path.to_path_buf()));
        }

        let mut persisted: Vec<PersistedEntry> = self
            .entries
            .iter()
            .filter(|(_, rec)| rec.persist_mode == PERSIST_MODE_PERSISTENT)
            .map(|((app_id, token), rec)| PersistedEntry {
                app_id: app_id.clone(),
                token: token.clone(),
                record: rec.clone(),
            })
            .collect();
        persisted.sort_by(|a, b| {
            a.record
                .updated_unix_ms
                .cmp(&b.record.updated_unix_ms)
                .then_with(|| a.app_id.cmp(&b.app_id))
                .then_with(|| a.token.cmp(&b.token))
        });

        #[derive(Serialize)]
        struct PersistedStoreFileRef<'a> {
            version: u32,
            entries: &'a [PersistedEntry],
        }
        let serialize_slice = |entries: &[PersistedEntry]| -> Result<Vec<u8>, RestoreTokenError> {
            Ok(serde_json::to_vec_pretty(&PersistedStoreFileRef {
                version: RESTORE_TOKEN_SCHEMA_VERSION,
                entries,
            })?)
        };
        let full_bytes = serialize_slice(&persisted)?;
        let json_bytes = if full_bytes.len() as u64 <= MAX_STORE_FILE_BYTES {
            full_bytes
        } else {
            let mut lo = 1usize;
            let mut hi = persisted.len();
            let mut best: Option<Vec<u8>> = None;
            while lo <= hi {
                let mid = lo + (hi - lo) / 2;
                let candidate = serialize_slice(&persisted[mid..])?;
                if candidate.len() as u64 <= MAX_STORE_FILE_BYTES {
                    best = Some(candidate);
                    if mid == 0 {
                        break;
                    }
                    hi = mid - 1;
                } else {
                    lo = mid + 1;
                }
            }
            best.ok_or_else(|| {
                RestoreTokenError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "restore token store exceeds maximum serialized size",
                ))
            })?
        };

        let suffix = generate_restore_token()?;
        let tmp_name = format!(
            ".portal-restore-tokens.{}.{}.tmp",
            std::process::id(),
            suffix
        );
        let tmp_path = parent.join(tmp_name);

        let write_result = (|| -> Result<(), RestoreTokenError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp_path)?;
            file.write_all(&json_bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, target_path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }
}

const fn is_expired(updated_unix_ms: u64, now_unix_ms: u64, ttl_ms: u64) -> bool {
    now_unix_ms.saturating_sub(updated_unix_ms) > ttl_ms
}

#[derive(Debug)]
pub(crate) enum PrivateDirError {
    Symlink(PathBuf),
    Io(io::Error),
}

impl From<PrivateDirError> for RestoreTokenError {
    fn from(err: PrivateDirError) -> Self {
        match err {
            PrivateDirError::Symlink(path) => Self::SymlinkRefused(path),
            PrivateDirError::Io(io_err) => Self::Io(io_err),
        }
    }
}

pub(crate) fn has_symlink_component(path: &Path) -> Option<PathBuf> {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&cur)
            && meta.file_type().is_symlink()
        {
            return Some(cur);
        }
    }
    None
}

fn ensure_directory_component(path: &Path) -> Result<(), PrivateDirError> {
    let (meta, create_error) = match fs::symlink_metadata(path) {
        Ok(meta) => (meta, None),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let Err(err) = DirBuilder::new().mode(0o700).create(path) else {
                return Ok(());
            };
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(PrivateDirError::Io(err));
            }
            // Another creator won the race. Check what appeared without following links.
            let meta = fs::symlink_metadata(path).map_err(PrivateDirError::Io)?;
            (meta, Some(err))
        }
        Err(err) => return Err(PrivateDirError::Io(err)),
    };
    if meta.file_type().is_symlink() {
        return Err(PrivateDirError::Symlink(path.to_path_buf()));
    }
    if !meta.is_dir() {
        return Err(PrivateDirError::Io(create_error.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "path component exists and is not a directory",
            )
        })));
    }
    Ok(())
}

pub(crate) fn ensure_private_dir_strict(dir: &Path) -> Result<(), PrivateDirError> {
    let mut cur = PathBuf::new();
    for comp in dir.components() {
        cur.push(comp);
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        ensure_directory_component(&cur)?;
    }

    let dir_fd = rustix_open(
        dir,
        OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|errno| {
        if errno == Errno::LOOP {
            PrivateDirError::Symlink(dir.to_path_buf())
        } else {
            PrivateDirError::Io(io::Error::from(errno))
        }
    })?;

    fchmod(&dir_fd, Mode::RWXU).map_err(|errno| PrivateDirError::Io(io::Error::from(errno)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(tag: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kylver-portal-restore-test-{}-{}-{seq}",
                std::process::id(),
                tag
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn monitor_record(connector: &str, persist_mode: u32, ts: u64) -> RestoreTokenRecord {
        RestoreTokenRecord {
            target_kind: RestoreTargetKind::Monitor,
            connector_name: Some(connector.to_owned()),
            target_app_id: None,
            window_title_hint: None,
            extra_targets: Vec::new(),
            remote_device_types: None,
            input_capture_capabilities: None,
            cursor_mode: 2,
            persist_mode,
            updated_unix_ms: ts,
        }
    }

    #[test]
    fn generates_distinct_uuidv4_csprng_tokens() {
        let t1 = generate_restore_token().expect("generate token 1");
        let t2 = generate_restore_token().expect("generate token 2");
        assert_ne!(t1, t2);
        assert_eq!(t1.len(), 36);
        assert_eq!(t1.as_bytes()[8], b'-');
        assert_eq!(t1.as_bytes()[13], b'-');
        assert_eq!(t1.as_bytes()[14], b'4');
        assert_eq!(t1.as_bytes()[18], b'-');
        assert_eq!(t1.as_bytes()[23], b'-');
    }

    #[test]
    fn enforces_strict_app_isolation_without_revoking_owner_token() {
        let mut store = RestoreTokenStore::in_memory();
        let now = 1_700_000_000_000_u64;
        let token = store
            .issue("com.obsproject.Studio", monitor_record("DP-1", 1, now), now)
            .expect("issue token")
            .expect("persist_mode=1 returns token");

        // App B cannot redeem App A's token.
        assert!(
            store
                .redeem("org.mozilla.firefox", &token, now + 10)
                .is_none()
        );
        // App A's rightful token remains completely intact and redeemable.
        let redeemed = store
            .redeem("com.obsproject.Studio", &token, now + 20)
            .expect("owner must still redeem token");
        assert_eq!(redeemed.connector_name.as_deref(), Some("DP-1"));
        assert_eq!(redeemed.updated_unix_ms, now + 20);
    }

    #[test]
    fn handles_persist_modes_0_1_2_and_atomic_0600_disk_round_trip() {
        let tmp = TestTempDir::new("persist-modes");
        let store_path = tmp.path.join("state").join("portal-restore-tokens.json");
        let now = 1_700_000_000_000_u64;

        let mut store = RestoreTokenStore::load_from_path(store_path.clone(), now);

        // persist_mode = 0: never saved, returns None.
        let tok0 = store
            .issue("app.none", monitor_record("DP-1", 0, now), now)
            .expect("mode 0 ok");
        assert!(tok0.is_none());
        assert!(store.is_empty());
        assert!(!store_path.exists());

        // persist_mode = 1: kept in memory only, NOT written to disk.
        let tok1 = store
            .issue("app.mem", monitor_record("DP-1", 1, now), now)
            .expect("mode 1 ok")
            .expect("mode 1 token");
        assert!(!store_path.exists());
        assert!(store.redeem("app.mem", &tok1, now + 5).is_some());

        // persist_mode = 2: persisted atomically with 0o600 file and 0o700 parent dir.
        let tok2 = store
            .issue("app.disk", monitor_record("HDMI-A-1", 2, now), now)
            .expect("mode 2 ok")
            .expect("mode 2 token");
        assert!(store_path.exists());

        let parent_mode = fs::metadata(store_path.parent().expect("parent"))
            .expect("parent meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(parent_mode, 0o700);

        let file_mode = fs::metadata(&store_path)
            .expect("file meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);

        // Reload from disk: mode 2 survives, mode 1 does not.
        let mut reloaded = RestoreTokenStore::load_from_path(store_path, now + 100);
        assert_eq!(reloaded.len(), 1);
        assert!(reloaded.redeem("app.mem", &tok1, now + 100).is_none());
        let rec = reloaded
            .redeem("app.disk", &tok2, now + 100)
            .expect("mode 2 restored from disk");
        assert_eq!(rec.connector_name.as_deref(), Some("HDMI-A-1"));

        // Invalid persist_mode rejected cleanly.
        assert!(matches!(
            reloaded.issue("app.bad", monitor_record("DP-1", 9, now), now),
            Err(RestoreTokenError::InvalidPersistMode(9))
        ));
    }

    #[test]
    fn evicts_lru_entries_beyond_max_128_and_drops_expired_tokens() {
        let mut store = RestoreTokenStore::in_memory();
        let base_ts = 1_700_000_000_000_u64;
        let mut issued = Vec::new();

        for i in 0..(MAX_RESTORE_TOKENS + 5) {
            let ts = base_ts + u64::try_from(i).expect("idx") * 10;
            let token = store
                .issue(&format!("app.{i}"), monitor_record("DP-1", 1, ts), ts)
                .expect("issue")
                .expect("token");
            issued.push((format!("app.{i}"), token));
        }

        assert_eq!(store.len(), MAX_RESTORE_TOKENS);
        // Oldest 5 entries were evicted.
        for (app, tok) in &issued[..5] {
            assert!(store.redeem(app, tok, base_ts + 50_000).is_none());
        }
        // Newest entry is retained.
        let (last_app, last_tok) = issued.last().expect("last entry");
        assert!(store.redeem(last_app, last_tok, base_ts + 50_000).is_some());

        // Expired token (> 90 days) is dropped cleanly upon redemption.
        let after_expiry = base_ts + 50_000 + RESTORE_TOKEN_TTL_MS + 1;
        assert!(store.redeem(last_app, last_tok, after_expiry).is_none());
    }

    #[test]
    fn refuses_symlink_store_and_revokes_tokens_cleanly() {
        let tmp = TestTempDir::new("symlink-and-revoke");
        let real_target = tmp.path.join("real.json");
        fs::write(&real_target, "{}").expect("write real file");
        let link_path = tmp.path.join("link-store.json");
        std::os::unix::fs::symlink(&real_target, &link_path).expect("create symlink");

        let now = 1_700_000_000_000_u64;
        let mut store = RestoreTokenStore::load_from_path(link_path.clone(), now);
        assert!(store.is_empty());

        let err = store
            .issue("app.sym", monitor_record("DP-1", 2, now), now)
            .expect_err("symlink target must be refused on save");
        assert!(matches!(err, RestoreTokenError::SymlinkRefused(_)));

        // Revocation removes persistent token from disk cleanly.
        let clean_path = tmp.path.join("clean").join("portal-restore-tokens.json");
        let mut clean = RestoreTokenStore::load_from_path(clean_path.clone(), now);
        let tok = clean
            .issue("app.rev", monitor_record("DP-1", 2, now), now)
            .expect("issue")
            .expect("token");
        assert!(clean.revoke("app.rev", &tok).expect("revoke"));
        assert!(!clean.revoke("app.rev", &tok).expect("second revoke false"));
        let mut reloaded = RestoreTokenStore::load_from_path(clean_path, now + 10);
        assert!(reloaded.redeem("app.rev", &tok, now + 10).is_none());
    }

    #[test]
    fn rotates_redeemed_tokens_without_leaking_entries_and_flushes_evicted_persistent_tokens() {
        let tmp = TestTempDir::new("rotate-and-evict");
        let store_path = tmp.path.join("state").join("portal-restore-tokens.json");
        let base_ts = 1_700_000_000_000_u64;

        let mut store = RestoreTokenStore::load_from_path(store_path.clone(), base_ts);
        let mut current = store
            .issue(
                "com.obsproject.Studio",
                monitor_record("DP-1", 2, base_ts),
                base_ts,
            )
            .expect("initial issue")
            .expect("token");
        assert_eq!(store.len(), 1);

        // Rotate 5 times: old token becomes unredeemable and store.len() stays strictly 1.
        for step in 1_u64..=5 {
            let ts = base_ts + step * 100;
            let prev = current.clone();
            assert!(store.redeem("com.obsproject.Studio", &prev, ts).is_some());
            current = store
                .rotate(
                    "com.obsproject.Studio",
                    Some(&prev),
                    monitor_record("DP-1", 2, ts),
                    ts,
                )
                .expect("rotate")
                .expect("replacement token");
            assert_ne!(current, prev);
            assert_eq!(store.len(), 1);
            assert!(
                store
                    .redeem("com.obsproject.Studio", &prev, ts + 1)
                    .is_none()
            );
        }

        // Reloading from disk confirms only the latest rotated token survived.
        let mut reloaded = RestoreTokenStore::load_from_path(store_path.clone(), base_ts + 1_000);
        assert_eq!(reloaded.len(), 1);
        assert!(
            reloaded
                .redeem("com.obsproject.Studio", &current, base_ts + 1_000)
                .is_some()
        );

        // Fill remaining slots with persist_mode = 1 entries so the oldest persistent entry gets
        // evicted by LRU; disk must be updated to drop the evicted persistent entry!
        for i in 0..MAX_RESTORE_TOKENS {
            let ts = base_ts + 2_000 + u64::try_from(i).expect("idx") * 10;
            let _ = reloaded
                .issue(&format!("mem.app.{i}"), monitor_record("DP-1", 1, ts), ts)
                .expect("issue mem");
        }
        assert_eq!(reloaded.len(), MAX_RESTORE_TOKENS);
        let reloaded_after_evict = RestoreTokenStore::load_from_path(store_path, base_ts + 10_000);
        assert_eq!(
            reloaded_after_evict.len(),
            0,
            "evicted persistent token must be flushed from disk even when triggered by mode=1 insert"
        );
    }

    #[test]
    fn ignores_fifo_special_file_without_blocking() {
        let tmp = TestTempDir::new("fifo-store");
        let fifo_path = tmp.path.join("portal-restore-tokens.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("spawn mkfifo");
        assert!(status.success(), "mkfifo must succeed");

        let store = RestoreTokenStore::load_from_path(fifo_path, 1_700_000_000_000);
        assert!(store.is_empty());
    }

    #[test]
    fn redeem_if_leaves_timestamp_unchanged_on_predicate_reject() {
        let mut store = RestoreTokenStore::in_memory();
        let issued = store
            .issue("com.example.App", monitor_record("DP-1", 1, 100), 100)
            .expect("issue")
            .expect("token");
        let rejected: Option<u32> = store.redeem_if("com.example.App", &issued, 999, |_| None);
        assert!(rejected.is_none());
        let entry = store
            .entries
            .get(&("com.example.App".to_owned(), issued))
            .expect("entry preserved");
        assert_eq!(entry.updated_unix_ms, 100);
    }

    #[test]
    fn save_evicts_oldest_entries_to_stay_under_max_store_file_bytes() {
        let dir = TestTempDir::new("evict_max_bytes");
        let path = dir.path.join("tokens.json");
        let now = 1_700_000_000_000_u64;
        let mut store = RestoreTokenStore::load_from_path(path.clone(), now);
        let long_conn = "b".repeat(40_000);
        for idx in 0..16_u64 {
            let rec = RestoreTokenRecord::from_targets(
                &[RestoreTargetSpec {
                    target_kind: RestoreTargetKind::Monitor,
                    connector_name: Some(format!("{long_conn}-{idx}")),
                    target_app_id: None,
                    window_title_hint: None,
                }],
                1,
                PersistMode::Persistent,
                now + idx,
            )
            .expect("record");
            let _ = store
                .issue(&format!("org.example.Evict{idx}"), rec, now + idx)
                .expect("issue");
        }
        let raw = fs::read_to_string(&path).expect("read");
        assert!(raw.len() as u64 <= MAX_STORE_FILE_BYTES);
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("json");
        let count = parsed["entries"].as_array().expect("entries").len();
        assert!((1..16).contains(&count), "unexpected count {count}");
    }

    #[test]
    fn redeem_and_consume_if_preserves_on_reject_and_deletes_on_match() {
        let dir = TestTempDir::new("redeem_consume");
        let path = dir.path.join("tokens.json");
        let mut store = RestoreTokenStore::load_from_path(path.clone(), 100);
        let issued = store
            .issue(
                "com.example.App",
                monitor_record("DP-1", PERSIST_MODE_PERSISTENT, 100),
                100,
            )
            .expect("issue")
            .expect("token");

        let rejected: Option<u32> =
            store.redeem_and_consume_if("com.example.App", &issued, 200, |_| None);
        assert!(rejected.is_none());
        let entry = store
            .entries
            .get(&("com.example.App".to_owned(), issued.clone()))
            .expect("entry preserved");
        assert_eq!(entry.updated_unix_ms, 100);
        assert!(
            RestoreTokenStore::load_from_path(path.clone(), 200)
                .entries
                .contains_key(&("com.example.App".to_owned(), issued.clone()))
        );

        let matched = store
            .redeem_and_consume_if("com.example.App", &issued, 300, |rec| Some(rec.cursor_mode));
        assert_eq!(matched, Some(2));
        assert!(
            !store
                .entries
                .contains_key(&("com.example.App".to_owned(), issued.clone()))
        );
        assert!(
            !RestoreTokenStore::load_from_path(path, 300)
                .entries
                .contains_key(&("com.example.App".to_owned(), issued))
        );
    }
}
