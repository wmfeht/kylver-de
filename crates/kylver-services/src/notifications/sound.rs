// SPDX-License-Identifier: MIT

//! Optional non-blocking notification alert chime playback with rate-limiting and hint validation.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::images::is_safe_local_file_path;

/// Default freedesktop sound theme event name used when no `sound-name` hint is supplied.
pub const DEFAULT_SOUND_NAME: &str = "message-new-instant";
/// Minimum interval between consecutive alert chimes to prevent burst spam.
pub const DEFAULT_SOUND_COOLDOWN: Duration = Duration::from_millis(500);
const MAX_SOUND_NAME_LEN: usize = 64;
const MAX_SOUND_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Validated sound playback request emitted by [`SoundPlayer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundRequest {
    /// Validated freedesktop sound theme event name.
    pub sound_name: Option<String>,
    /// Validated local audio file path.
    pub sound_file: Option<PathBuf>,
}

/// Validates a freedesktop sound theme event name (`[a-zA-Z0-9_-]`, 1..=64 bytes, no leading `-`).
#[must_use]
pub fn validate_sound_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !(1..=MAX_SOUND_NAME_LEN).contains(&trimmed.len()) || trimmed.starts_with('-') {
        return None;
    }
    trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        .then(|| trimmed.to_owned())
}

fn local_sound_path(raw: &str) -> Option<&Path> {
    let trimmed = raw.trim();
    if !(1..=4096).contains(&trimmed.len()) {
        return None;
    }
    if trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return None;
    }
    let path = Path::new(trimmed);
    is_safe_local_file_path(path).then_some(path)
}

/// Validates a local audio file path from a `sound-file` hint against traversal and system paths.
#[must_use]
pub fn validate_sound_file(raw: &str) -> Option<PathBuf> {
    let canonical = fs::canonicalize(local_sound_path(raw)?).ok()?;
    if !is_safe_local_file_path(&canonical) {
        return None;
    }
    let meta = fs::metadata(&canonical).ok()?;
    if !meta.is_file() || !(1..=MAX_SOUND_FILE_BYTES).contains(&meta.len()) {
        return None;
    }
    Some(canonical)
}

/// Resolves a freedesktop theme sound file (e.g. `/usr/share/sounds/freedesktop/stereo/<name>.oga`)
/// as a fallback for `pw-play` when `canberra-gtk-play` is absent.
#[must_use]
pub fn resolve_freedesktop_sound_file(sound_name: &str) -> Option<PathBuf> {
    let valid_name = validate_sound_name(sound_name)?;
    let search_dirs = [
        Path::new("/usr/share/sounds/freedesktop/stereo"),
        Path::new("/usr/local/share/sounds/freedesktop/stereo"),
    ];
    let exts = ["oga", "ogg", "wav"];
    search_dirs.into_iter().find_map(|dir| {
        exts.into_iter()
            .map(|ext| dir.join(format!("{valid_name}.{ext}")))
            .find(|candidate| candidate.is_file())
    })
}

type MockSoundHook = Arc<dyn Fn(&SoundRequest) + Send + Sync>;

#[derive(Clone)]
enum SoundBackend {
    Disabled,
    System,
    Mock(MockSoundHook),
}

/// Rate-limited, non-blocking notification alert chime controller.
#[derive(Clone)]
pub struct SoundPlayer {
    backend: SoundBackend,
    cooldown: Duration,
    last_played: Arc<Mutex<Option<Instant>>>,
}

impl SoundPlayer {
    /// Creates a system sound player spawning `canberra-gtk-play` or `pw-play` in detached
    /// background helpers without blocking D-Bus or UI threads.
    #[must_use]
    pub fn system() -> Self {
        Self {
            backend: SoundBackend::System,
            cooldown: DEFAULT_SOUND_COOLDOWN,
            last_played: Arc::new(Mutex::new(None)),
        }
    }

    /// Creates a disabled sound player that never spawns subprocesses (used by offline services).
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            backend: SoundBackend::Disabled,
            cooldown: DEFAULT_SOUND_COOLDOWN,
            last_played: Arc::new(Mutex::new(None)),
        }
    }

    /// Creates a mock sound player invoking `hook` whenever a chime passes suppression and
    /// cooldown checks (for deterministic offline tests).
    #[must_use]
    pub fn mock(cooldown: Duration, hook: impl Fn(&SoundRequest) + Send + Sync + 'static) -> Self {
        Self {
            backend: SoundBackend::Mock(Arc::new(hook)),
            cooldown,
            last_played: Arc::new(Mutex::new(None)),
        }
    }

    /// Plays an alert chime if `sound_enabled` is true, `suppressed` is false, and the cooldown
    /// window has elapsed since the previous chime. Returns `true` when playback was dispatched.
    pub fn maybe_play(
        &self,
        sound_enabled: bool,
        suppressed: bool,
        sound_name: Option<&str>,
        sound_file: Option<&str>,
        now: Instant,
    ) -> bool {
        if !sound_enabled || suppressed {
            return false;
        }
        if matches!(self.backend, SoundBackend::Disabled) {
            return false;
        }

        if !self.reserve_chime(now) {
            return false;
        }

        let validated_file = sound_file.and_then(validate_sound_file);
        let validated_name = sound_name.and_then(validate_sound_name).or_else(|| {
            validated_file
                .is_none()
                .then(|| DEFAULT_SOUND_NAME.to_owned())
        });

        let req = SoundRequest {
            sound_name: validated_name,
            sound_file: validated_file,
        };

        self.backend.dispatch(req)
    }

    fn reserve_chime(&self, now: Instant) -> bool {
        let mut last = self
            .last_played
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if last.is_some_and(|prev| now.saturating_duration_since(prev) < self.cooldown) {
            return false;
        }
        *last = Some(now);
        true
    }
}

impl SoundBackend {
    fn dispatch(&self, req: SoundRequest) -> bool {
        match self {
            SoundBackend::Disabled => false,
            SoundBackend::Mock(hook) => {
                hook(&req);
                true
            }
            SoundBackend::System => {
                spawn_system_chime(req);
                true
            }
        }
    }
}

fn spawn_system_chime(req: SoundRequest) {
    let _ = std::thread::Builder::new()
        .name("kylver-chime".to_owned())
        .spawn(move || {
            play_system_chime_blocking(&req);
        });
}

fn try_run_detached(program: &str, args: &[&str]) -> bool {
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        Err(err) => {
            tracing::debug!(program, error = %err, "notification sound helper unavailable");
            false
        }
    }
}

fn play_system_chime_blocking(req: &SoundRequest) {
    if let Some(ref file) = req.sound_file
        && let Some(path_str) = file.to_str()
    {
        if try_run_detached("canberra-gtk-play", &["-f", path_str]) {
            return;
        }
        let _ = try_run_detached("pw-play", &[path_str]);
        return;
    }

    let name = req.sound_name.as_deref().unwrap_or(DEFAULT_SOUND_NAME);
    if try_run_detached("canberra-gtk-play", &["-i", name]) {
        return;
    }
    if let Some(fallback_file) = resolve_freedesktop_sound_file(name)
        && let Some(path_str) = fallback_file.to_str()
    {
        let _ = try_run_detached("pw-play", &[path_str]);
    }
}
