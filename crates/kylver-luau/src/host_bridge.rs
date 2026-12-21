// SPDX-License-Identifier: MIT

//! Capability-gated host abstraction ([`HostBridge`]) connecting sandboxed Luau shell extensions
//! to Kylver's native compositor, shell services, timers, and OS I/O.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use crate::error::{HostError, HostResult};
use crate::ext_manifest::ExtensionCapability;

/// Overlay input capture mode requested by fullscreen HUD extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OverlayInputMode {
    /// Click-through (`OverlayInput::None`).
    None,
    /// Only nodes marked `hit_region = true` capture pointer input (`OverlayInput::Regions`).
    Regions,
    /// Full surface captures pointer input (`OverlayInput::All`).
    All,
}

/// UI and clipboard commands issued by extensions via `shell.ui.*` or `shell.clipboard.*`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiCommand {
    /// Toggles an anchored panel surface.
    TogglePanel {
        /// Optional panel identifier (defaults to the calling extension).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_id: Option<String>,
        /// Optional target monitor name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    /// Opens an anchored panel surface.
    OpenPanel {
        /// Optional panel identifier (defaults to the calling extension).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_id: Option<String>,
        /// Optional target monitor name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    /// Closes an open panel surface.
    ClosePanel {
        /// Optional panel identifier (closes the active panel when `None`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_id: Option<String>,
    },
    /// Toggles an anchored popup card.
    TogglePopup {
        /// Optional popup identifier (defaults to the calling extension).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        popup_id: Option<String>,
        /// Optional target monitor name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    /// Opens an anchored popup card.
    OpenPopup {
        /// Optional popup identifier (defaults to the calling extension).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        popup_id: Option<String>,
        /// Optional target monitor name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    /// Closes an open popup card.
    ClosePopup {
        /// Optional popup identifier (closes the active popup when `None`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        popup_id: Option<String>,
    },
    /// Opens a standalone modal extension surface.
    OpenModal {
        /// Modal extension ID or registered `[modal].commands` alias.
        modal_id: String,
        /// Structured JSON arguments forwarded to `on_open` and `render_modal`.
        #[serde(default)]
        args: serde_json::Value,
        /// Optional target monitor name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    /// Toggles a standalone modal extension surface.
    ToggleModal {
        /// Modal extension ID or registered `[modal].commands` alias.
        modal_id: String,
        /// Structured JSON arguments forwarded to `on_open` and `render_modal`.
        #[serde(default)]
        args: serde_json::Value,
        /// Optional target monitor name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    /// Closes a standalone modal extension surface.
    CloseModal {
        /// Optional modal extension ID (closes the active modal when `None`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        modal_id: Option<String>,
        /// Optional human-readable close reason forwarded to `on_close`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Shows or hides a fullscreen HUD overlay surface.
    SetOverlay {
        /// Whether the overlay should be visible.
        visible: bool,
        /// Optional target monitor name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    /// Updates pointer capture behavior for the calling HUD overlay.
    SetInputMode {
        /// Requested pointer capture policy.
        mode: OverlayInputMode,
    },
    /// Copies UTF-8 text into the session clipboard.
    ClipboardCopy {
        /// Text content to place on the clipboard.
        text: String,
    },
    /// Reads UTF-8 text from the session clipboard.
    ClipboardRead,
    /// Displays a shell tooltip string.
    ShowTooltip {
        /// Tooltip text to display.
        text: String,
    },
    /// Hides any active shell tooltip.
    HideTooltip,
    /// Extensible host-defined UI command.
    Custom {
        /// Command name.
        name: String,
        /// Arbitrary JSON payload.
        #[serde(default)]
        payload: serde_json::Value,
    },
}

/// Minimum interval (ms) allowed for `shell.timer.every_ms`.
pub const MIN_EVERY_MS: u64 = 1000;
/// Minimum step (ms) allowed for `shell.timer.wall_clock`.
pub const MIN_WALL_CLOCK_MS: u64 = 1000;
/// Minimum delay (ms) allowed for `shell.timer.after_ms`.
pub const MIN_AFTER_MS: u64 = 50;
/// Maximum duration (ms) allowed for any `shell.timer.*` call (7 days), preventing timer wheel
/// overflow panics on extreme values such as `u64::MAX`.
pub const MAX_TIMER_MS: u64 = 7 * 86_400_000;
/// Maximum simultaneous active timers permitted per extension.
pub const MAX_TIMERS_PER_EXT: usize = 8;

/// Timer scheduling specification for `shell.timer.*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimerSpec {
    /// Fires once after `delay_ms` milliseconds (clamped to `MIN_AFTER_MS..=MAX_TIMER_MS`).
    AfterMs {
        /// Delay before firing in milliseconds.
        delay_ms: u64,
        /// Event topic delivered when the timer fires.
        topic: String,
    },
    /// Fires repeatedly every `interval_ms` milliseconds (clamped to `MIN_EVERY_MS..=MAX_TIMER_MS`).
    EveryMs {
        /// Repeat interval in milliseconds.
        interval_ms: u64,
        /// Event topic delivered on each tick.
        topic: String,
    },
    /// Fires aligned to wall-clock boundaries (clamped to `MIN_WALL_CLOCK_MS..=MAX_TIMER_MS`).
    WallClock {
        /// Alignment step in milliseconds.
        step_ms: u64,
        /// Event topic delivered on each boundary.
        topic: String,
    },
}

impl TimerSpec {
    /// Clamps timer durations to their policy bounds (`MIN_*..=MAX_TIMER_MS`), logging a warning
    /// with the offending extension ID and topic so third-party scripts never crash or panic
    /// timer wheels while preventing Luau frame-pumping loops.
    #[must_use]
    pub fn clamp_with_warn(self, ext_id: &str) -> Self {
        match self {
            Self::AfterMs { delay_ms, topic } => {
                let clamped = delay_ms.clamp(MIN_AFTER_MS, MAX_TIMER_MS);
                if clamped != delay_ms {
                    tracing::warn!(
                        extension = %ext_id,
                        topic = %topic,
                        requested_ms = delay_ms,
                        clamped_ms = clamped,
                        "clamping shell.timer.after_ms delay to policy bounds"
                    );
                }
                Self::AfterMs {
                    delay_ms: clamped,
                    topic,
                }
            }
            Self::EveryMs { interval_ms, topic } => {
                let clamped = interval_ms.clamp(MIN_EVERY_MS, MAX_TIMER_MS);
                if clamped != interval_ms {
                    tracing::warn!(
                        extension = %ext_id,
                        topic = %topic,
                        requested_ms = interval_ms,
                        clamped_ms = clamped,
                        "clamping shell.timer.every_ms interval to policy bounds"
                    );
                }
                Self::EveryMs {
                    interval_ms: clamped,
                    topic,
                }
            }
            Self::WallClock { step_ms, topic } => {
                let clamped = step_ms.clamp(MIN_WALL_CLOCK_MS, MAX_TIMER_MS);
                if clamped != step_ms {
                    tracing::warn!(
                        extension = %ext_id,
                        topic = %topic,
                        requested_ms = step_ms,
                        clamped_ms = clamped,
                        "clamping shell.timer.wall_clock step to policy bounds"
                    );
                }
                Self::WallClock {
                    step_ms: clamped,
                    topic,
                }
            }
        }
    }

    /// Returns the topic emitted when this timer fires.
    #[must_use]
    pub fn topic(&self) -> &str {
        match self {
            Self::AfterMs { topic, .. }
            | Self::EveryMs { topic, .. }
            | Self::WallClock { topic, .. } => topic,
        }
    }
}

/// Standard XDG directories exposed to extensions via `shell.fs.xdg_paths()`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XdgPaths {
    /// User home directory (`$HOME`).
    pub home: String,
    /// User configuration directory (`$XDG_CONFIG_HOME`).
    pub config_home: String,
    /// User persistent state directory (`$XDG_STATE_HOME`).
    pub state_home: String,
    /// User cache directory (`$XDG_CACHE_HOME`).
    pub cache_home: String,
    /// User data directory (`$XDG_DATA_HOME`).
    pub data_home: String,
    /// Optional runtime directory (`$XDG_RUNTIME_DIR`).
    pub runtime_dir: Option<String>,
}

/// Request payload for `shell.process.run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunRequest {
    /// Executable program name or path.
    pub program: String,
    /// Positional CLI arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional UTF-8 stdin payload written to the child process.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Optional execution timeout in milliseconds.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Optional working directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Extra environment variables merged into the child environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Output payload returned by `shell.process.run`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunOutput {
    /// Child process exit status code.
    pub exit_code: i32,
    /// Captured UTF-8 standard output.
    pub stdout: String,
    /// Captured UTF-8 standard error.
    pub stderr: String,
    /// `true` if the process was terminated due to exceeding `timeout_ms`.
    pub timed_out: bool,
}

/// Request payload for `shell.process.spawn` / `spawn_detached` / `watch_lines`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSpawnRequest {
    /// Executable program name or path.
    pub program: String,
    /// Positional CLI arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Whether the child should be detached from the shell lifecycle.
    #[serde(default)]
    pub detached: bool,
    /// Optional working directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Extra environment variables merged into the child environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional event topic receiving stdout lines when streaming.
    #[serde(default)]
    pub line_topic: Option<String>,
}

/// Request payload for `shell.http.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpRequest {
    /// Target HTTP(S) URL.
    pub url: String,
    /// Extra HTTP request headers.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Optional request timeout in milliseconds.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Response payload returned by `shell.http.get`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpResponse {
    /// HTTP status code (e.g. `200`).
    pub status: u16,
    /// Response body text.
    pub body: String,
    /// Response headers.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// Kylver-native desktop/system host service domain invoked through `shell.<service>.*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceDomain {
    /// Native `kylver` compositor state and control (workspaces, layouts, windows, outputs).
    Compositor,
    /// Theme tokens, presets, and desktop wallpaper management.
    Theme,
    /// Host clock and calendar snapshots.
    Clock,
    /// Shared shell configuration service.
    Config,
    /// Application launcher and start menu providers.
    Launcher,
    /// StatusNotifierItem / DBusMenu system tray.
    Tray,
    /// MPRIS2 media playback control.
    Media,
    /// NetworkManager Wi-Fi, Ethernet, and radio control.
    Network,
    /// UPower battery state and power profiles.
    Power,
    /// PipeWire audio sinks, sources, streams, and meters.
    PipeWire,
    /// Session idle monitoring and inhibition.
    Idle,
    /// Fcitx5 input method state and switching.
    Fcitx5,
    /// BlueZ Bluetooth adapter and device control.
    Bluetooth,
    /// Clipboard history and selection management.
    Clipboard,
    /// Freedesktop desktop notifications and Do Not Disturb mode.
    Notifications,
    /// Native compositor screenshot and screen recording capture.
    Capture,
    /// Native PolicyKit1 authentication agent and LUKS drive unlock prompts.
    Polkit,
    /// XDG Desktop Portal interactive ScreenCast source-picker service.
    Portal,
    /// Session lock status query and lock initiation (never exposes PAM or passwords).
    Lock,
}

impl ServiceDomain {
    /// Returns the manifest [`ExtensionCapability`] required to access this service domain.
    #[must_use]
    pub const fn required_capability(self) -> ExtensionCapability {
        match self {
            Self::Compositor => ExtensionCapability::Compositor,
            Self::Theme => ExtensionCapability::Theme,
            Self::Clock => ExtensionCapability::Clock,
            Self::Config => ExtensionCapability::Config,
            Self::Launcher => ExtensionCapability::Launcher,
            Self::Tray => ExtensionCapability::Tray,
            Self::Media => ExtensionCapability::Media,
            Self::Network => ExtensionCapability::Network,
            Self::Power => ExtensionCapability::Power,
            Self::PipeWire => ExtensionCapability::PipeWire,
            Self::Idle => ExtensionCapability::Idle,
            Self::Fcitx5 => ExtensionCapability::Fcitx5,
            Self::Bluetooth => ExtensionCapability::Bluetooth,
            Self::Clipboard => ExtensionCapability::Clipboard,
            Self::Notifications => ExtensionCapability::Notifications,
            Self::Capture => ExtensionCapability::Capture,
            Self::Polkit => ExtensionCapability::Polkit,
            Self::Portal => ExtensionCapability::Portal,
            Self::Lock => ExtensionCapability::Lock,
        }
    }

    /// Returns the canonical domain name for logs, `shell.<domain>` namespaces, and error messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.required_capability().as_str()
    }
}

/// Host abstraction implemented by `kylver-shell-core` + `kylver-services` (or mocks in tests).
///
/// Keeping this trait inside Layer 1 (`kylver-luau`) preserves strict crate layering while giving
/// extensions typed, capability-checked access to every desktop and OS service.
pub trait HostBridge: Send + Sync + 'static {
    /// Returns the extension's merged configuration object (manifest defaults + user overrides).
    ///
    /// # Errors
    /// Returns [`HostError`] if the host fails to load configuration.
    fn config_get(&self, _ext_id: &str) -> HostResult<serde_json::Value> {
        Ok(serde_json::Value::Object(serde_json::Map::new()))
    }

    /// Atomically patches the extension's inline configuration and returns the updated config.
    ///
    /// # Errors
    /// Returns [`HostError`] if persisting or merging configuration fails.
    fn config_update_self(
        &self,
        _ext_id: &str,
        _patch: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported("config_update_self".to_owned()))
    }

    /// Returns current theme tokens (colors, typography, radii, opacity, motion).
    ///
    /// # Errors
    /// Returns [`HostError`] if theme tokens cannot be serialized.
    fn theme_tokens(&self) -> HostResult<serde_json::Value> {
        Ok(serde_json::Value::Object(serde_json::Map::new()))
    }

    /// Executes a shell UI or clipboard command.
    ///
    /// # Errors
    /// Returns [`HostError`] if the command is unsupported or fails.
    fn ui_command(&self, _ext_id: &str, _command: UiCommand) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported("ui_command".to_owned()))
    }

    /// Registers an IPC target owned by `ext_id`.
    ///
    /// # Errors
    /// Returns [`HostError`] if registration fails or collides.
    fn ipc_register(&self, _ext_id: &str, _target: &str) -> HostResult<()> {
        Ok(())
    }

    /// Invokes an IPC command on `target`.
    ///
    /// # Errors
    /// Returns [`HostError`] if the target is unavailable or fails.
    fn ipc_call(
        &self,
        _ext_id: &str,
        target: &str,
        action: &str,
        _args: Vec<serde_json::Value>,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(format!(
            "ipc_call({target}, {action})"
        )))
    }

    /// Schedules a timer and returns a timer handle ID.
    ///
    /// Returning `Err(HostError::Unsupported(_))` instructs [`crate::ExtensionManager`] to
    /// fall back to its built-in deterministic timer queue driven by
    /// [`crate::ExtensionManager::tick_timers`].
    ///
    /// # Errors
    /// Returns [`HostError`] if scheduling is unsupported or fails.
    fn timer_schedule(&self, _ext_id: &str, _spec: TimerSpec) -> HostResult<String> {
        Err(HostError::Unsupported("timer_schedule".to_owned()))
    }

    /// Cancels a previously scheduled timer owned by `ext_id`.
    ///
    /// # Errors
    /// Returns [`HostError`] if cancellation is unsupported or fails.
    fn timer_cancel(&self, _ext_id: &str, _timer_id: &str) -> HostResult<bool> {
        Err(HostError::Unsupported("timer_cancel".to_owned()))
    }

    /// Cancels all active timers owned by `ext_id`, returning how many were aborted.
    ///
    /// # Errors
    /// Returns [`HostError`] if bulk cancellation fails.
    fn timer_cancel_all(&self, _ext_id: &str) -> HostResult<usize> {
        Ok(0)
    }

    /// Reads a UTF-8 file from disk.
    ///
    /// # Errors
    /// Returns [`HostError`] if reading fails or is unsupported.
    fn fs_read(&self, _ext_id: &str, _path: &str) -> HostResult<String> {
        Err(HostError::Unsupported("fs_read".to_owned()))
    }

    /// Reads raw bytes from disk.
    ///
    /// # Errors
    /// Returns [`HostError`] if reading fails or is unsupported.
    fn fs_read_bytes(&self, ext_id: &str, path: &str) -> HostResult<Vec<u8>> {
        self.fs_read(ext_id, path).map(String::into_bytes)
    }

    /// Atomically writes bytes to `path` (temp file + rename).
    ///
    /// # Errors
    /// Returns [`HostError`] if writing fails or is unsupported.
    fn fs_write_atomic(&self, _ext_id: &str, _path: &str, _data: &[u8]) -> HostResult<()> {
        Err(HostError::Unsupported("fs_write_atomic".to_owned()))
    }

    /// Checks whether `path` exists.
    ///
    /// # Errors
    /// Returns [`HostError`] if checking existence fails or is unsupported.
    fn fs_exists(&self, _ext_id: &str, _path: &str) -> HostResult<bool> {
        Err(HostError::Unsupported("fs_exists".to_owned()))
    }

    /// Watches `path` for filesystem modifications and emits `topic` events.
    ///
    /// # Errors
    /// Returns [`HostError`] if watching fails or is unsupported.
    fn fs_watch(&self, _ext_id: &str, _path: &str, _topic: &str) -> HostResult<String> {
        Err(HostError::Unsupported("fs_watch".to_owned()))
    }

    /// Returns standard XDG directory paths.
    ///
    /// # Errors
    /// Returns [`HostError`] if paths cannot be resolved.
    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths::default())
    }

    /// Runs a child process to completion (with optional stdin and timeout).
    ///
    /// # Errors
    /// Returns [`HostError`] if spawning or execution fails or is unsupported.
    fn process_run(
        &self,
        _ext_id: &str,
        _request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        Err(HostError::Unsupported("process_run".to_owned()))
    }

    /// Spawns a detached or line-streaming child process and returns its PID.
    ///
    /// # Errors
    /// Returns [`HostError`] if spawning fails or is unsupported.
    fn process_spawn(&self, _ext_id: &str, _request: ProcessSpawnRequest) -> HostResult<u32> {
        Err(HostError::Unsupported("process_spawn".to_owned()))
    }

    /// Performs an HTTP GET request.
    ///
    /// # Errors
    /// Returns [`HostError`] if the HTTP request fails or is unsupported.
    fn http_get(&self, _ext_id: &str, _request: HttpRequest) -> HostResult<HttpResponse> {
        Err(HostError::Unsupported("http_get".to_owned()))
    }

    /// Downloads a URL to a disk cache with TTL and returns the local cached file path/handle.
    ///
    /// # Errors
    /// Returns [`HostError`] if downloading fails or is unsupported.
    fn http_download_cached(
        &self,
        _ext_id: &str,
        _url: &str,
        _ttl_secs: u64,
    ) -> HostResult<String> {
        Err(HostError::Unsupported("http_download_cached".to_owned()))
    }

    /// Opens a TCP socket connection and returns an opaque handle ID.
    ///
    /// # Errors
    /// Returns [`HostError`] if connecting fails or is unsupported.
    fn socket_tcp_connect(
        &self,
        _ext_id: &str,
        _host: &str,
        _port: u16,
        _nodelay: bool,
    ) -> HostResult<String> {
        Err(HostError::Unsupported("socket_tcp_connect".to_owned()))
    }

    /// Writes raw bytes (from a Luau `buffer` or `string`) to a TCP socket handle.
    ///
    /// # Errors
    /// Returns [`HostError`] if sending fails or is unsupported.
    fn socket_tcp_send_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _bytes: &[u8],
    ) -> HostResult<usize> {
        Err(HostError::Unsupported("socket_tcp_send_bytes".to_owned()))
    }

    /// Reads raw bytes from a TCP socket handle (returned to Luau as a native `buffer`).
    ///
    /// # Errors
    /// Returns [`HostError`] if receiving fails or is unsupported.
    fn socket_tcp_recv_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _max_bytes: usize,
        _timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        Err(HostError::Unsupported("socket_tcp_recv_bytes".to_owned()))
    }

    /// Closes a TCP socket handle.
    ///
    /// # Errors
    /// Returns [`HostError`] if closing fails or is unsupported.
    fn socket_tcp_close(&self, _ext_id: &str, _handle: &str) -> HostResult<()> {
        Err(HostError::Unsupported("socket_tcp_close".to_owned()))
    }

    /// Opens a Unix domain socket connection and returns an opaque handle ID.
    ///
    /// # Errors
    /// Returns [`HostError`] if connecting fails or is unsupported.
    fn socket_unix_connect(&self, _ext_id: &str, _path: &str) -> HostResult<String> {
        Err(HostError::Unsupported("socket_unix_connect".to_owned()))
    }

    /// Writes raw bytes to a Unix socket handle.
    ///
    /// # Errors
    /// Returns [`HostError`] if sending fails or is unsupported.
    fn socket_unix_send_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _bytes: &[u8],
    ) -> HostResult<usize> {
        Err(HostError::Unsupported("socket_unix_send_bytes".to_owned()))
    }

    /// Reads raw bytes from a Unix socket handle.
    ///
    /// # Errors
    /// Returns [`HostError`] if receiving fails or is unsupported.
    fn socket_unix_recv_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _max_bytes: usize,
        _timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        Err(HostError::Unsupported("socket_unix_recv_bytes".to_owned()))
    }

    /// Closes a Unix socket handle.
    ///
    /// # Errors
    /// Returns [`HostError`] if closing fails or is unsupported.
    fn socket_unix_close(&self, _ext_id: &str, _handle: &str) -> HostResult<()> {
        Err(HostError::Unsupported("socket_unix_close".to_owned()))
    }

    /// Queries native IANA timezone / offset / coordinate data.
    ///
    /// # Errors
    /// Returns [`HostError`] if the timezone query fails or is unsupported.
    fn tz_query(
        &self,
        _ext_id: &str,
        action: &str,
        _params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(format!("tz_query({action})")))
    }

    /// Generic dispatcher for desktop/system service queries and actions.
    ///
    /// # Errors
    /// Returns [`HostError`] if the service call fails or is unsupported.
    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        _params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(format!(
            "service.{}.{}",
            domain.as_str(),
            method
        )))
    }

    /// Invokes a method on the native Kylver [`ServiceDomain::Compositor`] service.
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn compositor_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Compositor, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Theme`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn theme_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Theme, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Clock`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn clock_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Clock, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Config`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn config_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Config, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Launcher`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn launcher_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Launcher, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Tray`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn tray_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Tray, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Media`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn media_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Media, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Network`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn network_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Network, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Power`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn power_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Power, method, params)
    }

    /// Invokes a method on [`ServiceDomain::PipeWire`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn pipewire_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::PipeWire, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Idle`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn idle_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Idle, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Fcitx5`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn fcitx5_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Fcitx5, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Bluetooth`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn bluetooth_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Bluetooth, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Clipboard`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn clipboard_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Clipboard, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Notifications`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn notifications_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Notifications, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Capture`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn capture_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Capture, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Polkit`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn polkit_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Polkit, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Portal`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn portal_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Portal, method, params)
    }

    /// Invokes a method on [`ServiceDomain::Lock`].
    ///
    /// # Errors
    /// Returns [`HostError`] if the call fails or is unsupported.
    fn lock_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Lock, method, params)
    }

    /// Returns native notification daemon status (`owned_dbus`, `owner_name`, `dnd`,
    /// `active_count`, `history_count`, `unread_count`, `muted_apps`).
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_status(&self, _ext_id: &str) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported("notifications_status".to_owned()))
    }

    /// Returns currently active (on-screen) notification items.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_list_active(&self, _ext_id: &str) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(
            "notifications_list_active".to_owned(),
        ))
    }

    /// Returns notification history items (newest first), optionally capped at `limit`.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_list_history(
        &self,
        _ext_id: &str,
        _limit: Option<usize>,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(
            "notifications_list_history".to_owned(),
        ))
    }

    /// Returns whether Do Not Disturb mode is currently enabled.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_is_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_is_dnd".to_owned()))
    }

    /// Sets Do Not Disturb mode and returns the resulting DND state.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_set_dnd(&self, _ext_id: &str, _enabled: bool) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_set_dnd".to_owned()))
    }

    /// Toggles Do Not Disturb mode and returns the resulting DND state.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_toggle_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Err(HostError::Unsupported(
            "notifications_toggle_dnd".to_owned(),
        ))
    }

    /// Dismisses an active notification by `id` (or the newest active when `None`).
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_dismiss(&self, _ext_id: &str, _id: Option<u32>) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_dismiss".to_owned()))
    }

    /// Dismisses all active notifications and returns the count dismissed.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_dismiss_all(&self, _ext_id: &str) -> HostResult<usize> {
        Err(HostError::Unsupported(
            "notifications_dismiss_all".to_owned(),
        ))
    }

    /// Invokes the default action / focuses the sender for notification `id` (or newest when `None`).
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_invoke(&self, _ext_id: &str, _id: Option<u32>) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_invoke".to_owned()))
    }

    /// Invokes a specific action `key` on notification `id`.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_invoke_action(&self, _ext_id: &str, _id: u32, _key: &str) -> HostResult<bool> {
        Err(HostError::Unsupported(
            "notifications_invoke_action".to_owned(),
        ))
    }

    fn notifications_mark_read(&self, _ext_id: &str, _id: u32) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_mark_read".to_owned()))
    }

    fn notifications_mark_read_ids(&self, _ext_id: &str, _ids: &[u32]) -> HostResult<usize> {
        Err(HostError::Unsupported(
            "notifications_mark_read_ids".to_owned(),
        ))
    }

    /// Marks all notifications in history as read (resets `unread_count` to `0`).
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_mark_all_read(&self, _ext_id: &str) -> HostResult<()> {
        Err(HostError::Unsupported(
            "notifications_mark_all_read".to_owned(),
        ))
    }

    /// Removes a single notification entry from history by `id`.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_remove_history(&self, _ext_id: &str, _id: u32) -> HostResult<bool> {
        Err(HostError::Unsupported(
            "notifications_remove_history".to_owned(),
        ))
    }

    /// Clears all entries from notification history.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_clear_history(&self, _ext_id: &str) -> HostResult<()> {
        Err(HostError::Unsupported(
            "notifications_clear_history".to_owned(),
        ))
    }

    /// Sets or clears mute status for notifications from `app_name`.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_set_app_muted(
        &self,
        _ext_id: &str,
        _app_name: &str,
        _muted: bool,
    ) -> HostResult<()> {
        Err(HostError::Unsupported(
            "notifications_set_app_muted".to_owned(),
        ))
    }

    /// Sends a local test notification and returns its assigned notification ID.
    ///
    /// # Errors
    /// Returns [`HostError`] if unsupported or the service fails.
    fn notifications_send_test(&self, _ext_id: &str) -> HostResult<u32> {
        Err(HostError::Unsupported("notifications_send_test".to_owned()))
    }
}

/// Minimal no-op [`HostBridge`] useful for headless tests and dry-run validation.
#[derive(Debug, Default)]
pub struct NoopHostBridge;

impl HostBridge for NoopHostBridge {}
