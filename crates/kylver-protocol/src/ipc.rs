//! JSON-line Unix domain socket control protocol shared between `kylver`, `kylver-shell`, and
//! `kylverctl`, plus zero-dependency systemd `sd_notify` readiness helpers.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

const DEFAULT_SOCKET_NAME: &str = "kylver.sock";
const SOCKET_ENV: &str = "KYLVER_SOCKET";
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_IPC_LINE_BYTES: u64 = 4 * 1024 * 1024;

/// Errors emitted by control IPC socket operations and framing.
#[derive(Debug, Error)]
pub enum IpcError {
    /// Failed to create parent directories or bind the control socket.
    #[error("failed to bind IPC socket at {path}: {source}")]
    Bind {
        /// Socket path that failed to bind.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Failed to connect to a running `kylver` control socket.
    #[error("kylver compositor is not reachable at {path}: {source}")]
    Connect {
        /// Socket path that could not be reached.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Received an empty stream or a single JSON line exceeding the safety cap.
    #[error("invalid IPC frame: {reason}")]
    InvalidFrame {
        /// Human-readable description of the framing error.
        reason: &'static str,
    },
    /// Underlying socket I/O error.
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON encoding or decoding error.
    #[error("IPC JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Launcher actions relayed from `kylverctl` / compositor keybindings to `kylver-shell`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LauncherAction {
    /// Toggle launcher visibility.
    Toggle,
    /// Show the launcher (optionally navigated to a specific route).
    Show,
    /// Close/hide the launcher.
    Close,
    /// Refresh launcher providers and indexed items.
    Refresh,
    /// Pin a launcher item by identifier.
    Pin,
    /// Unpin a launcher item by identifier.
    Unpin,
}

impl LauncherAction {
    /// Returns the wire string representation used in `kylver_shell_manager_v1.launcher_command`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Toggle => "toggle",
            Self::Show => "show",
            Self::Close => "close",
            Self::Refresh => "refresh",
            Self::Pin => "pin",
            Self::Unpin => "unpin",
        }
    }
}

/// Status bar visibility actions relayed to `kylver-shell`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarAction {
    /// Show the status bar.
    Show,
    /// Hide the status bar.
    Hide,
    /// Toggle status bar visibility.
    Toggle,
}

impl BarAction {
    /// Returns the wire string representation used in `kylver_shell_manager_v1.bar_command`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Show => "show",
            Self::Hide => "hide",
            Self::Toggle => "toggle",
        }
    }
}

/// Target area for a compositor screenshot or screen recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CaptureTarget {
    /// Capture the entire active output.
    #[default]
    FullScreen,
    /// Capture an explicit logical rectangle in output coordinates.
    Region {
        /// Left X offset in logical pixels.
        x: i32,
        /// Top Y offset in logical pixels.
        y: i32,
        /// Region width in logical pixels.
        width: u32,
        /// Region height in logical pixels.
        height: u32,
    },
    /// Capture a specific managed window by compositor window ID.
    Window {
        /// Stable 64-bit compositor window identifier.
        id: u64,
    },
}

/// Audio capture source for compositor screen recordings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureAudioMode {
    /// Video only (no audio track).
    #[default]
    None,
    /// Desktop/system output monitor audio (PipeWire / PulseAudio default sink monitor).
    System,
    /// Microphone input audio (PipeWire / PulseAudio default source).
    Mic,
    /// Mix both system desktop audio and microphone input.
    Both,
}

impl CaptureAudioMode {
    /// Returns the canonical wire/display string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::System => "system",
            Self::Mic => "mic",
            Self::Both => "both",
        }
    }
}

/// Initial mode selected when opening the interactive capture overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureOverlayMode {
    /// Screenshot capture mode (default).
    #[default]
    Screenshot,
    /// Video recording mode.
    Video,
}

impl CaptureOverlayMode {
    /// Returns the canonical wire string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Screenshot => "screenshot",
            Self::Video => "video",
        }
    }
}

const fn default_capture_fps() -> u32 {
    60
}

const fn default_true() -> bool {
    true
}

/// Global horizontal window overview control actions dispatched via IPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum OverviewAction {
    /// Toggle overview mode (confirms if active, opens if inactive).
    Toggle,
    /// Open overview mode if currently inactive.
    Open,
    /// Close overview mode, either confirming the selected window (`confirm: true`) or
    /// cancelling back to the pre-overview workspace and window (`confirm: false`).
    Close {
        /// Whether to focus the selected window (`true`) or restore origin (`false`).
        #[serde(default = "default_true")]
        confirm: bool,
    },
    /// Replace the active overview snippet filter query (empty string clears the filter).
    SetFilter {
        /// New filter query string.
        #[serde(default)]
        query: String,
    },
}

/// Live horizontal window overview state embedded in [`CompositorSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverviewSnapshot {
    /// Whether overview mode is currently active.
    #[serde(default)]
    pub active: bool,
    /// 1-based workspace currently being previewed in overview.
    #[serde(default)]
    pub workspace: u32,
    /// Currently selected window ID in overview, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_window_id: Option<u64>,
    /// Ordered list of window IDs presented horizontally in overview.
    #[serde(default)]
    pub window_ids: Vec<u64>,
    /// Active snippet filter query in overview mode (empty when unfiltered).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub filter_query: String,
    /// Total number of windows on the previewed workspace before filtering.
    #[serde(default)]
    pub total_window_count: usize,
}

/// Screen and video capture control actions dispatched via IPC or `kylver_shell_v1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum CaptureAction {
    /// Open the interactive Rune capture overlay on `kylver-shell`.
    Overlay {
        /// Optional initial overlay mode (`screenshot` or `video`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<CaptureOverlayMode>,
    },
    /// Capture a PNG screenshot natively from the compositor scene.
    Screenshot {
        /// Target area (full screen, explicit region, or managed window).
        #[serde(default)]
        target: CaptureTarget,
        /// Include the compositor cursor in the captured image.
        #[serde(default)]
        include_cursor: bool,
        /// Copy the resulting PNG to the Wayland clipboard via `wl-copy`.
        #[serde(default = "default_true")]
        copy_to_clipboard: bool,
        /// Optional explicit output file path (defaults to `$XDG_PICTURES_DIR/Screenshots/...`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_path: Option<String>,
    },
    /// Start a hardware-accelerated (NVENC/VAAPI/libx264) compositor video recording.
    RecordStart {
        /// Target area (full screen, explicit region, or managed window).
        #[serde(default)]
        target: CaptureTarget,
        /// Include the compositor cursor in the recording.
        #[serde(default = "default_true")]
        include_cursor: bool,
        /// Optional audio source mode.
        #[serde(default)]
        audio: CaptureAudioMode,
        /// Target recording frame rate (e.g. `30` or `60`).
        #[serde(default = "default_capture_fps")]
        fps: u32,
        /// Optional explicit output file path (defaults to `$XDG_VIDEOS_DIR/Recordings/...`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_path: Option<String>,
    },
    /// Stop the active screen recording and finalize the MP4 file.
    RecordStop,
    /// Stop the active screen recording if one is running, otherwise start one with these options.
    RecordToggle {
        /// Target area when starting a new recording.
        #[serde(default)]
        target: CaptureTarget,
        /// Include the compositor cursor when starting a new recording.
        #[serde(default = "default_true")]
        include_cursor: bool,
        /// Optional audio source mode when starting a new recording.
        #[serde(default)]
        audio: CaptureAudioMode,
        /// Target frame rate when starting a new recording.
        #[serde(default = "default_capture_fps")]
        fps: u32,
    },
    /// Query current capture / recording status.
    Status,
}

/// Live screen/video capture state embedded in [`CompositorSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureStatusSnapshot {
    /// Whether a screen recording is currently active.
    #[serde(default)]
    pub recording: bool,
    /// Logical target specification of the active recording, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<CaptureTarget>,
    /// Resolved output-local `[x, y, width, height]` bounds of the active recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<[i32; 4]>,
    /// Active recording audio mode.
    #[serde(default)]
    pub audio: CaptureAudioMode,
    /// Active recording target FPS.
    #[serde(default)]
    pub fps: u32,
    /// Whether the active recording includes the cursor.
    #[serde(default)]
    pub include_cursor: bool,
    /// Destination file path of the active recording, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
    /// Selected video encoder name (e.g. `"h264_nvenc"`, `"h264_vaapi"`, `"libx264"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// Unix epoch timestamp in milliseconds when the active recording started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_unix_ms: Option<u64>,
    /// Elapsed recording duration in milliseconds.
    #[serde(default)]
    pub elapsed_ms: u64,
    /// Number of video frames encoded/queued so far.
    #[serde(default)]
    pub frames_written: u64,
    /// Most recent saved screenshot path in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_screenshot_path: Option<String>,
    /// Most recent saved video recording path in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recording_path: Option<String>,
}

/// Lifecycle notification sent from the compositor to `kylver-shell` over
/// `kylver_shell_manager_v1.capture_event`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CaptureEventPayload {
    /// A screenshot finished encoding and was saved to disk.
    ScreenshotSaved {
        /// Saved PNG file path.
        path: String,
        /// Captured image width in pixels.
        width: u32,
        /// Captured image height in pixels.
        height: u32,
        /// Whether the PNG image was also copied to the Wayland clipboard.
        copied_to_clipboard: bool,
    },
    /// A screen recording started successfully.
    RecordingStarted {
        /// Destination MP4 file path.
        path: String,
        /// Resolved capture bounds `[x, y, width, height]`.
        region: [i32; 4],
        /// Target recording FPS.
        fps: u32,
        /// Selected audio source mode.
        audio: CaptureAudioMode,
        /// Selected encoder name (e.g. `"h264_nvenc"`).
        encoder: String,
    },
    /// A screen recording stopped and finalized cleanly.
    RecordingStopped {
        /// Finalized MP4 file path.
        path: String,
        /// Recorded duration in milliseconds.
        duration_ms: u64,
        /// Total frames written.
        frames: u64,
        /// Video width in pixels.
        width: u32,
        /// Video height in pixels.
        height: u32,
    },
    /// A capture operation failed.
    Error {
        /// Human-readable failure reason.
        message: String,
    },
}

/// Theme inspection and live update subcommands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum ThemeCommand {
    /// Return the active theme metadata and token summary.
    Get,
    /// List all available themes (built-in presets plus custom `.toml` themes).
    List,
    /// Reload theme TOML files from disk and broadcast updates.
    Reload,
    /// Switch to a named theme preset.
    Set {
        /// Preset or theme name.
        name: String,
    },
    /// Update the `0–200%` parametric roundness multiplier.
    Roundness {
        /// Parametric roundness percentage (`0..=200`).
        percent: u16,
    },
}

/// Window decoration pack inspection and live update subcommands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum DecorationCommand {
    /// Return the active window decoration pack ID and status.
    Get,
    /// List all discovered `.luau` window decoration packs.
    List,
    /// Switch to a named window decoration pack (e.g. `"kylver.default"`, `"kylver.neon"`).
    Set {
        /// Decoration pack identifier.
        id: String,
    },
    /// Rescan and reload all `.luau` window decoration packs from disk.
    Reload,
}

/// Wallpaper inspection, switching, and picker subcommands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum WallpaperCommand {
    /// Return the active wallpaper path, fit mode, and active theme.
    Get,
    /// List discovered Kylver wallpapers for the active theme and global folders.
    List {
        /// Include wallpapers from other theme subdirectories as well.
        #[serde(default)]
        all: bool,
    },
    /// Set the active theme's wallpaper to `path` (with optional `fit` mode:
    /// `"cover"`, `"contain"`, `"stretch"`, `"center"`).
    Set {
        /// Filesystem path to a supported still image.
        path: String,
        /// Optional fit mode override.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fit: Option<String>,
    },
    /// Cycle forward to the next discovered wallpaper.
    Next,
    /// Cycle backward to the previous discovered wallpaper.
    Prev,
    /// Clear the active theme's wallpaper back to the solid theme backdrop (`surface.base`).
    Clear,
    /// Toggle the interactive `kylver-shell` wallpaper picker modal.
    Picker,
}

/// Display monitor inspection and live reconfiguration subcommands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum MonitorCommand {
    /// List all connected display outputs with available modes and geometry.
    List,
    /// Query a single output by connector name (or the focused/primary output when omitted).
    Get {
        /// Optional Wayland connector name (e.g. `"DP-1"`, `"eDP-1"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Apply and persist display mode, fractional scale, rotation, position, or mirroring.
    Set {
        /// Target connector name (e.g. `"DP-1"`, `"eDP-1"`).
        name: String,
        /// Optional physical mode width in pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        /// Optional physical mode height in pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
        /// Optional refresh rate in millihertz (e.g. `144_000` for 144 Hz).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_mhz: Option<u32>,
        /// Optional fractional scale numerator in 1/120th units (`120` = 1.0x, `150` = 1.25x).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale_120: Option<u32>,
        /// Optional quarter-turn rotation (`0` = 0°, `1` = 90°, `2` = 180°, `3` = 270°).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transform: Option<u8>,
        /// Optional horizontal logical layout coordinate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        /// Optional vertical logical layout coordinate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        /// Optional mirror target connector name (empty string clears mirroring).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mirror_of: Option<String>,
        /// Optional enabled flag (`Some(false)` disables the head without physically unplugging it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
    },
}

/// Night Light inspection and live configuration subcommands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum NightLightCommand {
    /// Return the current Night Light configuration and active color temperature status.
    Get,
    /// Enable Night Light.
    On,
    /// Disable Night Light and restore neutral 6500K color temperature.
    Off,
    /// Toggle Night Light enabled state.
    Toggle,
    /// Update one or more Night Light configuration parameters.
    Set {
        /// Optional nighttime target color temperature in Kelvin (`1700..=6500`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        temperature_k: Option<u32>,
        /// Optional scheduling mode (`"off"`, `"manual"`, `"schedule"`, `"auto-solar"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
        /// Optional fixed schedule start time in minutes since local midnight (`0..1440`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_minute: Option<u16>,
        /// Optional fixed schedule end time in minutes since local midnight (`0..1440`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_minute: Option<u16>,
        /// Optional observer latitude in degrees (`-90.0..=90.0`) for `auto-solar` mode.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        latitude_deg: Option<f64>,
        /// Optional observer longitude in degrees (`-180.0..=180.0`) for `auto-solar` mode.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        longitude_deg: Option<f64>,
        /// Optional twilight transition duration in minutes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transition_mins: Option<u16>,
    },
}

/// Session lock control actions dispatched via IPC (`kylverctl lock`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LockAction {
    /// Lock the session immediately.
    Lock,
    /// Query current session lock status.
    Status,
    /// Wake display outputs from DPMS sleep without unlocking the session.
    Wake,
}

impl LockAction {
    /// Returns the canonical wire/display string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Status => "status",
            Self::Wake => "wake",
        }
    }
}

/// Display power management (DPMS) actions dispatched via IPC (`kylverctl dpms`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DpmsAction {
    /// Power output(s) on.
    On,
    /// Power output(s) off.
    Off,
    /// Toggle current output power state.
    Toggle,
    /// Query current DPMS power status.
    Status,
}

impl DpmsAction {
    /// Returns the canonical wire/display string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Toggle => "toggle",
            Self::Status => "status",
        }
    }
}

/// Control request sent over the `kylver` Unix domain socket (typically by `kylverctl`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum ControlRequest {
    /// Health check.
    Ping,
    /// Query a structured [`CompositorSnapshot`].
    Status,
    /// Switch focus to a 1-based workspace identifier.
    SwitchWorkspace {
        /// 1-based workspace ID.
        id: u32,
    },
    /// List all registered layout plugin IDs.
    LayoutList,
    /// Query the active workspace's layout plugin ID.
    LayoutGet,
    /// Set a named layout plugin on the active workspace.
    LayoutSet {
        /// Layout plugin ID (e.g. `"master"`, `"dwindle"`, `"scroll"`, `"floating"`).
        id: String,
    },
    /// Cycle the active workspace to the next registered layout.
    LayoutCycle,
    /// Dispatch a named layout command with optional JSON arguments to the active layout plugin.
    LayoutCommand {
        /// Command name understood by the active layout plugin (e.g. `"set_column_width"`).
        command: String,
        /// Optional key-value JSON arguments forwarded to the layout plugin.
        #[serde(default)]
        args: BTreeMap<String, serde_json::Value>,
    },
    /// Open, close, or toggle the global horizontal window overview.
    Overview {
        /// Overview operation to execute.
        action: OverviewAction,
    },
    /// List open top-level windows.
    WindowList,
    /// Focus a window by 64-bit compositor ID.
    WindowFocus {
        /// Stable compositor window ID.
        id: u64,
    },
    /// Close a specific window ID, or the currently focused window when `id` is `None`.
    WindowClose {
        /// Optional window ID (`None` targets the focused window).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    /// Toggle floating mode on a specific window ID, or the focused window when `id` is `None`.
    WindowToggleFloat {
        /// Optional window ID (`None` targets the focused window).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    /// Dispatch a launcher command to `kylver-shell`.
    Launcher {
        /// Launcher action to execute.
        action: LauncherAction,
        /// Optional route path (used with [`LauncherAction::Show`] or [`LauncherAction::Toggle`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<String>,
        /// Optional launcher item ID (used with [`LauncherAction::Pin`] / [`LauncherAction::Unpin`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item_id: Option<String>,
    },
    /// Dispatch a status bar visibility command to `kylver-shell`.
    Bar {
        /// Bar visibility action.
        action: BarAction,
    },
    /// Query or mutate the active theme.
    Theme {
        /// Theme operation.
        command: ThemeCommand,
    },
    /// Query, switch, or reload `.luau` window decoration packs.
    Decoration {
        /// Decoration operation.
        command: DecorationCommand,
    },
    /// Query, switch, cycle, or open the picker for desktop wallpapers.
    Wallpaper {
        /// Wallpaper operation.
        command: WallpaperCommand,
    },
    /// Query or reconfigure connected display monitors.
    Monitor {
        /// Monitor operation.
        command: MonitorCommand,
    },
    /// Query or configure compositor Night Light color temperature and schedule.
    NightLight {
        /// Night Light operation.
        command: NightLightCommand,
    },
    /// Lock the session, wake displays, or query session lock status.
    Lock {
        /// Session lock action to execute.
        action: LockAction,
    },
    /// Power display outputs on/off, toggle DPMS, or query DPMS status.
    Dpms {
        /// DPMS action to execute.
        action: DpmsAction,
        /// Optional target Wayland output connector name (`None` targets all outputs).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// List shell panels registered by `kylver-shell`.
    ShellList,
    /// Show a shell panel by stable panel ID.
    ShellShow {
        /// Registered panel identifier.
        id: String,
    },
    /// Hide a shell panel by stable panel ID.
    ShellHide {
        /// Registered panel identifier.
        id: String,
    },
    /// Toggle a shell panel by stable panel ID.
    ShellToggle {
        /// Registered panel identifier.
        id: String,
    },
    /// Relay a generic target/action command to `kylver-shell`.
    ShellDispatch {
        /// Target component or panel identifier.
        target: String,
        /// Action name to execute on `target`.
        action: String,
        /// Positional string arguments.
        #[serde(default)]
        args: Vec<String>,
    },
    /// Ask `kylver-shell` to reload its configuration and extensions.
    ShellReload,
    /// Reset any open shell supervisor circuit breaker and respawn `kylver-shell` in
    /// compositor-owned mode (or report systemd restart guidance in external-systemd mode).
    #[serde(rename = "shell-restart")]
    ShellRestart,
    /// Open or focus the Kylver Desktop Settings window, optionally navigating to `page`.
    Settings {
        /// Optional settings page slug (e.g. `"appearance"`, `"bar"`, `"notifications"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<String>,
    },
    /// Reload `.luau` keybind/workflow plugins and `keybinds.toml` overrides from disk.
    WorkflowReload,
    /// Execute a screen/video capture command or open the capture overlay.
    Capture {
        /// Capture operation to execute.
        action: CaptureAction,
    },
    /// Shut down the compositor session cleanly.
    Quit,
}

/// Reply returned by the compositor control socket for a single [`ControlRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ControlResponse {
    /// Request succeeded.
    Ok {
        /// Optional short human-readable summary.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// Optional structured JSON payload.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
    },
    /// Request failed.
    Err {
        /// Human-readable error message.
        message: String,
    },
}

impl ControlResponse {
    /// Creates an affirmative response with a short human-readable message.
    #[must_use]
    pub fn ok(message: impl Into<String>) -> Self {
        Self::Ok {
            message: Some(message.into()),
            data: None,
        }
    }

    /// Creates an affirmative response carrying structured JSON data.
    #[must_use]
    pub fn ok_data(message: impl Into<String>, data: serde_json::Value) -> Self {
        Self::Ok {
            message: Some(message.into()),
            data: Some(data),
        }
    }

    /// Creates an error response.
    #[must_use]
    pub fn err(message: impl Into<String>) -> Self {
        Self::Err {
            message: message.into(),
        }
    }

    /// Returns `true` when this response is [`ControlResponse::Ok`].
    #[must_use]
    pub const fn is_ok(&self) -> bool {
        matches!(self, Self::Ok { .. })
    }
}

/// Snapshot of a single workspace in [`CompositorSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    /// 1-based workspace identifier.
    pub id: u32,
    /// Human-readable workspace name.
    #[serde(default)]
    pub name: String,
    /// Active layout plugin ID on this workspace.
    #[serde(default)]
    pub layout_id: String,
    /// Number of windows currently placed on this workspace.
    #[serde(default)]
    pub window_count: usize,
    /// Whether this workspace is currently active.
    #[serde(default)]
    pub active: bool,
    /// Whether any window on this workspace is marked urgent.
    #[serde(default)]
    pub urgent: bool,
}

/// Summary of an open top-level window in [`CompositorSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSummary {
    /// Stable compositor window identifier.
    pub id: u64,
    /// Application identifier (`app_id` or X11 class).
    #[serde(default)]
    pub app_id: String,
    /// Window title.
    #[serde(default)]
    pub title: String,
    /// Workspace identifier containing this window.
    pub workspace_id: u32,
    /// Whether this window currently holds focus.
    #[serde(default)]
    pub focused: bool,
    /// Whether this window is floating rather than tiled.
    #[serde(default)]
    pub floating: bool,
    /// Whether this window is currently fullscreen.
    #[serde(default)]
    pub fullscreen: bool,
    /// Current logical on-screen bounds `[x, y, width, height]` in output coordinates.
    #[serde(default)]
    pub geometry: [i32; 4],
}

/// Single supported display mode reported for an output.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputModeSummary {
    /// Physical mode width in pixels.
    pub width: u32,
    /// Physical mode height in pixels.
    pub height: u32,
    /// Refresh rate in millihertz (e.g. `144_000` for 144 Hz).
    #[serde(default)]
    pub refresh_mhz: u32,
}

/// Summary of a connected display output in [`CompositorSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSummary {
    /// Wayland output connector name (e.g. `"DP-1"`).
    pub name: String,
    /// Physical mode width in pixels.
    pub width: u32,
    /// Physical mode height in pixels.
    pub height: u32,
    /// Refresh rate in millihertz (e.g. `120_000` for 120 Hz).
    #[serde(default)]
    pub refresh_mhz: u32,
    /// Fractional scale numerator in 1/120th units (`120` = 1.0x).
    #[serde(default = "default_scale_120")]
    pub scale_120: u32,
    /// Whether this output currently holds pointer/workspace focus.
    #[serde(default)]
    pub focused: bool,
    /// Logical X coordinate in the multi-monitor desktop layout.
    #[serde(default)]
    pub x: i32,
    /// Logical Y coordinate in the multi-monitor desktop layout.
    #[serde(default)]
    pub y: i32,
    /// Quarter-turn rotation (`0` = 0°, `1` = 90°, `2` = 180°, `3` = 270°).
    #[serde(default)]
    pub transform: u8,
    /// Physical panel width in millimeters (from EDID / DRM connector), if known.
    #[serde(default)]
    pub physical_width_mm: u32,
    /// Physical panel height in millimeters (from EDID / DRM connector), if known.
    #[serde(default)]
    pub physical_height_mm: u32,
    /// Whether this connector is an integrated/internal panel (`eDP-*`, `LVDS-*`, `DSI-*`).
    #[serde(default)]
    pub internal: bool,
    /// Optional monitor manufacturer string.
    #[serde(default)]
    pub make: String,
    /// Optional monitor model string.
    #[serde(default)]
    pub model: String,
    /// Optional monitor serial string parsed from EDID.
    #[serde(default)]
    pub serial: String,
    /// Human-readable display description.
    #[serde(default)]
    pub description: String,
    /// Connector name being mirrored when mirror mode is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_of: Option<String>,
    /// Supported display modes reported by the backend.
    #[serde(default)]
    pub available_modes: Vec<OutputModeSummary>,
    /// Whether this output is enabled and participating in the active desktop layout.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 1-based workspace ID currently displayed on this output (`0` when disabled/mirrored).
    #[serde(default)]
    pub active_workspace: u32,
    /// Whether an external `zwlr_gamma_control_v1` client currently owns this output's gamma LUT.
    #[serde(default)]
    pub gamma_controlled: bool,
}

impl Default for OutputSummary {
    fn default() -> Self {
        Self {
            name: String::new(),
            width: 0,
            height: 0,
            refresh_mhz: 0,
            scale_120: default_scale_120(),
            focused: false,
            x: 0,
            y: 0,
            transform: 0,
            physical_width_mm: 0,
            physical_height_mm: 0,
            internal: false,
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            description: String::new(),
            mirror_of: None,
            available_modes: Vec::new(),
            enabled: true,
            active_workspace: 0,
            gamma_controlled: false,
        }
    }
}

/// Live Night Light color-temperature status embedded in [`CompositorSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NightLightSnapshot {
    /// Whether Night Light is enabled in configuration.
    #[serde(default)]
    pub enabled: bool,
    /// Whether Night Light is currently actively warming the display.
    #[serde(default)]
    pub active: bool,
    /// Active scheduling mode name (`"off"`, `"manual"`, `"schedule"`, `"auto-solar"`).
    #[serde(default)]
    pub mode: String,
    /// Effective color temperature currently applied in Kelvin (`1700..=6500`).
    #[serde(default = "default_night_light_day_kelvin")]
    pub effective_kelvin: u32,
    /// Configured nighttime target color temperature in Kelvin (`1700..=6500`).
    #[serde(default = "default_night_light_night_kelvin")]
    pub target_night_kelvin: u32,
    /// Whether hardware CRTC CTM offload is currently active on at least one output.
    #[serde(default)]
    pub hardware_ctm_active: bool,
    /// Connector names currently yielded to an external `zwlr_gamma_control_v1` client.
    #[serde(default)]
    pub yielded_outputs: Vec<String>,
    /// UTC unix timestamp of the next scheduled transition boundary, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_transition_unix: Option<i64>,
}

impl Default for NightLightSnapshot {
    fn default() -> Self {
        Self {
            enabled: false,
            active: false,
            mode: "off".to_owned(),
            effective_kelvin: default_night_light_day_kelvin(),
            target_night_kelvin: default_night_light_night_kelvin(),
            hardware_ctm_active: false,
            yielded_outputs: Vec::new(),
            next_transition_unix: None,
        }
    }
}

/// Summary of a registered `kylver_shell_panel_v1` surface in [`CompositorSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelSummary {
    /// Stable shell panel identifier (e.g. `"bar:DP-1"`, `"launcher"`).
    pub panel_id: String,
    /// Panel role name (`"bar"`, `"launcher"`, `"panel"`, `"modal"`, `"hud"`, `"notification"`).
    pub role: String,
    /// Panel Z-order layer name (`"background"`, `"bottom"`, `"bar"`, `"top"`, `"overlay"`).
    pub layer: String,
    /// Target output connector name, if pinned to a specific output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    /// Whether the panel is currently visible.
    #[serde(default)]
    pub visible: bool,
    /// Logical width in pixels.
    #[serde(default)]
    pub width: u32,
    /// Logical height in pixels.
    #[serde(default)]
    pub height: u32,
}

/// Live compositor state snapshot shared over `kylver_shell_v1.state_snapshot` and
/// `kylverctl status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompositorSnapshot {
    /// Active Wayland display socket name (e.g. `"wayland-1"`).
    #[serde(default)]
    pub wayland_display: String,
    /// Active XWayland `DISPLAY` string (e.g. `":0"`), if XWayland is ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xwayland_display: Option<String>,
    /// Currently active 1-based workspace ID.
    #[serde(default)]
    pub active_workspace: u32,
    /// Active layout plugin ID on the active workspace.
    #[serde(default)]
    pub active_layout: String,
    /// Available layout plugin IDs registered in the compositor.
    #[serde(default)]
    pub available_layouts: Vec<String>,
    /// Focused window ID, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_window_id: Option<u64>,
    /// Whether the trusted out-of-process `kylver-shell` client is connected.
    #[serde(default)]
    pub shell_connected: bool,
    /// Active theme name.
    #[serde(default)]
    pub theme_name: String,
    /// Active parametric roundness percentage (`0..=200`).
    #[serde(default = "default_roundness_percent")]
    pub roundness_percent: u16,
    /// Known workspaces.
    #[serde(default)]
    pub workspaces: Vec<WorkspaceSnapshot>,
    /// Open top-level windows.
    #[serde(default)]
    pub windows: Vec<WindowSummary>,
    /// Connected outputs.
    #[serde(default)]
    pub outputs: Vec<OutputSummary>,
    /// Registered shell panels.
    #[serde(default)]
    pub panels: Vec<PanelSummary>,
    /// Live screen/video capture state.
    #[serde(default)]
    pub capture: CaptureStatusSnapshot,
    /// Live horizontal window overview state, present when overview mode is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview: Option<OverviewSnapshot>,
    /// Live Night Light color-temperature status, when reported by the compositor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub night_light: Option<NightLightSnapshot>,
    /// Recent compositor presented frame rate (frames per second).
    #[serde(default)]
    pub compositor_fps: u32,
    /// Recent `kylver` compositor process CPU load in tenths of a percent (`34` = `3.4%`).
    #[serde(default)]
    pub compositor_cpu_tenths: u32,
    /// Active shell ownership mode (`"compositor-owned"`, `"external-systemd"`, or `"disabled"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_ownership_mode: Option<String>,
    /// Live shell supervisor state (`"running"`, `"backoff"`, `"circuit-open"`, `"external"`, or
    /// `"disabled"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_supervisor_state: Option<String>,
    /// Number of times the compositor has restarted `kylver-shell` in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_restart_count: Option<u32>,
    /// Number of times the compositor has restarted XWayland in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xwayland_restart_count: Option<u32>,
    /// Whether the compositor session is currently locked.
    #[serde(default)]
    pub locked: bool,
    /// Whether display outputs are currently powered on (DPMS active).
    #[serde(default = "default_true")]
    pub dpms_on: bool,
}

impl Default for CompositorSnapshot {
    fn default() -> Self {
        Self {
            wayland_display: String::new(),
            xwayland_display: None,
            active_workspace: 0,
            active_layout: String::new(),
            available_layouts: Vec::new(),
            focused_window_id: None,
            shell_connected: false,
            theme_name: String::new(),
            roundness_percent: 0,
            workspaces: Vec::new(),
            windows: Vec::new(),
            outputs: Vec::new(),
            panels: Vec::new(),
            capture: CaptureStatusSnapshot::default(),
            overview: None,
            night_light: None,
            compositor_fps: 0,
            compositor_cpu_tenths: 0,
            shell_ownership_mode: None,
            shell_supervisor_state: None,
            shell_restart_count: None,
            xwayland_restart_count: None,
            locked: false,
            dpms_on: true,
        }
    }
}

const fn default_scale_120() -> u32 {
    120
}

const fn default_roundness_percent() -> u16 {
    100
}

const fn default_night_light_day_kelvin() -> u32 {
    6500
}

const fn default_night_light_night_kelvin() -> u32 {
    4000
}

/// Computes the compositor control socket path for an optional runtime directory and
/// `WAYLAND_DISPLAY` name.
///
/// When `wayland_display` is `Some(non_empty)`, the filename is `kylver-<display>.sock`
/// (with path separators normalized to `_`); otherwise it falls back to `kylver.sock`.
/// When `runtime_dir` is `None` or empty, `/tmp` is used.
#[must_use]
pub fn socket_path_for_display(
    runtime_dir: Option<&Path>,
    wayland_display: Option<&str>,
) -> PathBuf {
    let base = runtime_dir
        .filter(|dir| !dir.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), Path::to_path_buf);

    let file_name = match wayland_display.filter(|disp| !disp.is_empty()) {
        Some(disp) => {
            let safe_disp = disp.replace('/', "_");
            format!("kylver-{safe_disp}.sock")
        }
        None => DEFAULT_SOCKET_NAME.to_owned(),
    };
    base.join(file_name)
}

/// Resolves the default `kylver` control socket path, honoring `KYLVER_SOCKET` first and then
/// `$XDG_RUNTIME_DIR/kylver-<WAYLAND_DISPLAY>.sock`.
#[must_use]
pub fn default_socket_path() -> PathBuf {
    if let Some(explicit) = std::env::var_os(SOCKET_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(explicit);
    }
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let wayland_display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|v| !v.is_empty());
    socket_path_for_display(runtime_dir.as_deref(), wayland_display.as_deref())
}

/// Binds a Unix domain socket listener, cleaning up stale unowned sockets first while refusing
/// to clobber an active listener.
///
/// # Errors
/// Returns [`IpcError::Bind`] if parent directories cannot be created, another live daemon owns
/// the socket, or binding fails.
pub fn bind_listener(path: &Path) -> Result<UnixListener, IpcError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| IpcError::Bind {
            path: path.to_path_buf(),
            source,
        })?;
    }
    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            return Err(IpcError::Bind {
                path: path.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    "another kylver instance is already listening on this socket",
                ),
            });
        }
        let _ = fs::remove_file(path);
    }
    UnixListener::bind(path).map_err(|source| IpcError::Bind {
        path: path.to_path_buf(),
        source,
    })
}

/// Sends a single [`ControlRequest`] to `path` and awaits its [`ControlResponse`].
///
/// # Errors
/// Returns an [`IpcError`] if connecting, writing, reading, or JSON decoding fails.
pub fn send_request(path: &Path, request: &ControlRequest) -> Result<ControlResponse, IpcError> {
    let mut stream = UnixStream::connect(path).map_err(|source| IpcError::Connect {
        path: path.to_path_buf(),
        source,
    })?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut payload = serde_json::to_string(request)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let line = read_bounded_line(&stream)?;
    Ok(serde_json::from_str(line.trim())?)
}

/// Reads a single JSON-line [`ControlRequest`] from an accepted client stream.
///
/// # Errors
/// Returns an [`IpcError`] if reading, line bounds validation, or JSON decoding fails.
pub fn read_request(stream: &UnixStream) -> Result<ControlRequest, IpcError> {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let line = read_bounded_line(stream)?;
    Ok(serde_json::from_str(line.trim())?)
}

/// Writes a single JSON-line [`ControlResponse`] to a client stream.
///
/// # Errors
/// Returns an [`IpcError`] if JSON encoding or writing fails.
pub fn write_response(stream: &mut UnixStream, response: &ControlResponse) -> Result<(), IpcError> {
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut payload = serde_json::to_string(response)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    Ok(())
}

/// Notifies systemd (`NOTIFY_SOCKET`) that the daemon is ready.
pub fn sd_notify_ready(status: &str) {
    let msg = format!("READY=1\nSTATUS={status}");
    sd_notify(&msg);
}

/// Updates systemd (`NOTIFY_SOCKET`) service status text without changing readiness state.
pub fn sd_notify_status(status: &str) {
    let msg = format_sd_notify_status(status);
    sd_notify(&msg);
}

/// Notifies systemd (`NOTIFY_SOCKET`) that the daemon is shutting down.
pub fn sd_notify_stopping() {
    sd_notify("STOPPING=1");
}

fn format_sd_notify_status(status: &str) -> String {
    format!("STATUS={status}")
}

fn read_bounded_line(stream: &UnixStream) -> Result<String, IpcError> {
    let mut line = String::new();
    let mut reader = BufReader::new(stream.take(MAX_IPC_LINE_BYTES + 1));
    let read_bytes = reader.read_line(&mut line)?;
    if read_bytes == 0 {
        return Err(IpcError::InvalidFrame {
            reason: "unexpected EOF before receiving JSON line",
        });
    }
    if (read_bytes as u64) > MAX_IPC_LINE_BYTES {
        return Err(IpcError::InvalidFrame {
            reason: "JSON line exceeded maximum frame size",
        });
    }
    Ok(line)
}

fn sd_notify(payload: &str) {
    let Some(raw) = std::env::var_os("NOTIFY_SOCKET").filter(|v| !v.is_empty()) else {
        return;
    };
    sd_notify_to(&raw, payload);
}

fn sd_notify_to(target: &std::ffi::OsStr, payload: &str) {
    let Ok(sock) = UnixDatagram::unbound() else {
        return;
    };
    if let Some(abstract_name) = target.to_str().and_then(|s| s.strip_prefix('@')) {
        if let Ok(addr) = SocketAddr::from_abstract_name(abstract_name.as_bytes()) {
            let _ = sock.send_to_addr(payload.as_bytes(), &addr);
        }
        return;
    }
    let _ = sock.send_to(payload.as_bytes(), PathBuf::from(target));
}

#[cfg(test)]
mod tests {
    use std::thread;

    use serde_json::json;

    use super::*;

    #[test]
    fn socket_path_for_display_formats_cleanly() {
        let dir = Path::new("/run/user/1000");
        assert_eq!(
            socket_path_for_display(Some(dir), Some("wayland-1")),
            PathBuf::from("/run/user/1000/kylver-wayland-1.sock")
        );
        assert_eq!(
            socket_path_for_display(Some(dir), None),
            PathBuf::from("/run/user/1000/kylver.sock")
        );
        assert_eq!(
            socket_path_for_display(Some(dir), Some("")),
            PathBuf::from("/run/user/1000/kylver.sock")
        );
        assert_eq!(
            socket_path_for_display(None, Some("wayland-0")),
            PathBuf::from("/tmp/kylver-wayland-0.sock")
        );
        assert_eq!(
            socket_path_for_display(Some(dir), Some("nested/wayland-2")),
            PathBuf::from("/run/user/1000/kylver-nested_wayland-2.sock")
        );
    }

    #[test]
    fn control_request_and_response_serde_round_trip() {
        let requests = vec![
            ControlRequest::Ping,
            ControlRequest::Status,
            ControlRequest::SwitchWorkspace { id: 3 },
            ControlRequest::LayoutList,
            ControlRequest::LayoutGet,
            ControlRequest::LayoutSet {
                id: "dwindle".to_owned(),
            },
            ControlRequest::LayoutCycle,
            ControlRequest::LayoutCommand {
                command: "maximize_column".to_owned(),
                args: BTreeMap::new(),
            },
            ControlRequest::LayoutCommand {
                command: "set_column_width".to_owned(),
                args: BTreeMap::from([
                    ("spec".to_owned(), json!("+10%")),
                    ("animate".to_owned(), json!(true)),
                    ("count".to_owned(), json!(2)),
                ]),
            },
            ControlRequest::Overview {
                action: OverviewAction::Toggle,
            },
            ControlRequest::Overview {
                action: OverviewAction::Open,
            },
            ControlRequest::Overview {
                action: OverviewAction::Close { confirm: true },
            },
            ControlRequest::Overview {
                action: OverviewAction::Close { confirm: false },
            },
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "firefox".to_owned(),
                },
            },
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: String::new(),
                },
            },
            ControlRequest::WindowList,
            ControlRequest::WindowFocus { id: 42 },
            ControlRequest::WindowClose { id: None },
            ControlRequest::WindowClose { id: Some(99) },
            ControlRequest::WindowToggleFloat { id: None },
            ControlRequest::WindowToggleFloat { id: Some(7) },
            ControlRequest::Launcher {
                action: LauncherAction::Show,
                route: Some("apps".to_owned()),
                item_id: None,
            },
            ControlRequest::Launcher {
                action: LauncherAction::Pin,
                route: None,
                item_id: Some("org.mozilla.firefox".to_owned()),
            },
            ControlRequest::Bar {
                action: BarAction::Toggle,
            },
            ControlRequest::Theme {
                command: ThemeCommand::Get,
            },
            ControlRequest::Theme {
                command: ThemeCommand::Reload,
            },
            ControlRequest::Theme {
                command: ThemeCommand::Set {
                    name: "nord".to_owned(),
                },
            },
            ControlRequest::Theme {
                command: ThemeCommand::Roundness { percent: 150 },
            },
            ControlRequest::Monitor {
                command: MonitorCommand::List,
            },
            ControlRequest::Monitor {
                command: MonitorCommand::Get {
                    name: Some("DP-1".to_owned()),
                },
            },
            ControlRequest::Monitor {
                command: MonitorCommand::Set {
                    name: "DP-1".to_owned(),
                    width: Some(2560),
                    height: Some(1440),
                    refresh_mhz: Some(144_000),
                    scale_120: Some(150),
                    transform: Some(1),
                    x: Some(0),
                    y: Some(0),
                    mirror_of: None,
                    enabled: Some(true),
                },
            },
            ControlRequest::NightLight {
                command: NightLightCommand::Get,
            },
            ControlRequest::NightLight {
                command: NightLightCommand::On,
            },
            ControlRequest::NightLight {
                command: NightLightCommand::Off,
            },
            ControlRequest::NightLight {
                command: NightLightCommand::Toggle,
            },
            ControlRequest::NightLight {
                command: NightLightCommand::Set {
                    temperature_k: Some(3800),
                    mode: Some("auto-solar".to_owned()),
                    start_minute: Some(21 * 60),
                    end_minute: Some(7 * 60),
                    latitude_deg: Some(51.5074),
                    longitude_deg: Some(-0.1278),
                    transition_mins: Some(30),
                },
            },
            ControlRequest::Lock {
                action: LockAction::Lock,
            },
            ControlRequest::Lock {
                action: LockAction::Status,
            },
            ControlRequest::Lock {
                action: LockAction::Wake,
            },
            ControlRequest::Dpms {
                action: DpmsAction::On,
                output: None,
            },
            ControlRequest::Dpms {
                action: DpmsAction::Off,
                output: Some("DP-1".to_owned()),
            },
            ControlRequest::Dpms {
                action: DpmsAction::Toggle,
                output: None,
            },
            ControlRequest::Dpms {
                action: DpmsAction::Status,
                output: Some("eDP-1".to_owned()),
            },
            ControlRequest::ShellList,
            ControlRequest::ShellShow {
                id: "bar:DP-1".to_owned(),
            },
            ControlRequest::ShellHide {
                id: "bar:DP-1".to_owned(),
            },
            ControlRequest::ShellToggle {
                id: "launcher".to_owned(),
            },
            ControlRequest::ShellDispatch {
                target: "launcher".to_owned(),
                action: "toggle".to_owned(),
                args: vec!["apps".to_owned()],
            },
            ControlRequest::ShellReload,
            ControlRequest::ShellRestart,
            ControlRequest::Settings { page: None },
            ControlRequest::Settings {
                page: Some("notifications".to_owned()),
            },
            ControlRequest::WorkflowReload,
            ControlRequest::Quit,
        ];

        assert_eq!(LockAction::Lock.as_str(), "lock");
        assert_eq!(LockAction::Status.as_str(), "status");
        assert_eq!(LockAction::Wake.as_str(), "wake");
        assert_eq!(DpmsAction::On.as_str(), "on");
        assert_eq!(DpmsAction::Off.as_str(), "off");
        assert_eq!(DpmsAction::Toggle.as_str(), "toggle");
        assert_eq!(DpmsAction::Status.as_str(), "status");

        for req in requests {
            let encoded = serde_json::to_string(&req).expect("serialize request");
            let decoded: ControlRequest =
                serde_json::from_str(&encoded).expect("deserialize request");
            assert_eq!(decoded, req);
        }

        assert_eq!(
            serde_json::to_string(&ControlRequest::ShellRestart).expect("serialize shell-restart"),
            r#"{"cmd":"shell-restart"}"#
        );
        assert_eq!(
            serde_json::from_str::<ControlRequest>(r#"{"cmd":"shell-restart"}"#)
                .expect("deserialize shell-restart"),
            ControlRequest::ShellRestart
        );

        let responses = vec![
            ControlResponse::ok("pong"),
            ControlResponse::ok_data("status", json!({ "active_workspace": 2 })),
            ControlResponse::err("unknown layout"),
        ];

        for resp in responses {
            let encoded = serde_json::to_string(&resp).expect("serialize response");
            let decoded: ControlResponse =
                serde_json::from_str(&encoded).expect("deserialize response");
            assert_eq!(decoded, resp);
        }
    }

    #[test]
    fn compositor_snapshot_serde_round_trip() {
        let snapshot = CompositorSnapshot {
            wayland_display: "wayland-1".to_owned(),
            xwayland_display: Some(":0".to_owned()),
            active_workspace: 2,
            active_layout: "master".to_owned(),
            available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
            focused_window_id: Some(1001),
            shell_connected: true,
            theme_name: "kylver-dark".to_owned(),
            roundness_percent: 120,
            workspaces: vec![WorkspaceSnapshot {
                id: 2,
                name: "2".to_owned(),
                layout_id: "master".to_owned(),
                window_count: 1,
                active: true,
                urgent: false,
            }],
            windows: vec![WindowSummary {
                id: 1001,
                app_id: "foot".to_owned(),
                title: "Terminal".to_owned(),
                workspace_id: 2,
                focused: true,
                floating: false,
                fullscreen: false,
                geometry: [12, 42, 1260, 1386],
            }],
            outputs: vec![OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                refresh_mhz: 240_000,
                scale_120: 120,
                focused: true,
                serial: "SN-4242".to_owned(),
                active_workspace: 2,
                gamma_controlled: false,
                available_modes: vec![OutputModeSummary {
                    width: 2560,
                    height: 1440,
                    refresh_mhz: 240_000,
                }],
                ..OutputSummary::default()
            }],
            panels: vec![PanelSummary {
                panel_id: "bar:DP-1".to_owned(),
                role: "bar".to_owned(),
                layer: "bar".to_owned(),
                output_name: Some("DP-1".to_owned()),
                visible: true,
                width: 2560,
                height: 30,
            }],
            capture: CaptureStatusSnapshot::default(),
            overview: Some(OverviewSnapshot {
                active: true,
                workspace: 2,
                selected_window_id: Some(1001),
                window_ids: vec![1001, 1002],
                filter_query: "term".to_owned(),
                total_window_count: 5,
            }),
            night_light: Some(NightLightSnapshot {
                enabled: true,
                active: true,
                mode: "auto-solar".to_owned(),
                effective_kelvin: 4100,
                target_night_kelvin: 4000,
                hardware_ctm_active: true,
                yielded_outputs: vec!["HDMI-A-1".to_owned()],
                next_transition_unix: Some(1_742_500_000),
            }),
            compositor_fps: 144,
            compositor_cpu_tenths: 34,
            shell_ownership_mode: Some("compositor-owned".to_owned()),
            shell_supervisor_state: Some("running".to_owned()),
            shell_restart_count: Some(1),
            xwayland_restart_count: Some(0),
            locked: true,
            dpms_on: false,
        };

        let json_str = serde_json::to_string(&snapshot).expect("serialize snapshot");
        let parsed: CompositorSnapshot =
            serde_json::from_str(&json_str).expect("deserialize snapshot");
        assert_eq!(parsed, snapshot);

        let inactive = CompositorSnapshot {
            overview: None,
            night_light: None,
            shell_ownership_mode: None,
            shell_supervisor_state: None,
            shell_restart_count: None,
            xwayland_restart_count: None,
            ..snapshot
        };
        let inactive_json = serde_json::to_string(&inactive).expect("serialize inactive snapshot");
        assert!(
            !inactive_json.contains("\"overview\""),
            "inactive overview must be omitted from JSON"
        );
        for omitted_key in [
            "\"night_light\"",
            "\"shell_ownership_mode\"",
            "\"shell_supervisor_state\"",
            "\"shell_restart_count\"",
            "\"xwayland_restart_count\"",
        ] {
            assert!(
                !inactive_json.contains(omitted_key),
                "optional telemetry field {omitted_key} must be omitted when None"
            );
        }
        let parsed_inactive: CompositorSnapshot =
            serde_json::from_str(&inactive_json).expect("deserialize inactive snapshot");
        assert_eq!(parsed_inactive, inactive);

        // Legacy CompositorSnapshot and OutputSummary JSON omitting new multi-output / night_light
        // / lock / dpms fields must deserialize cleanly with backwards-compatible defaults.
        let legacy_json = r#"{
            "wayland_display": "wayland-1",
            "active_workspace": 1,
            "active_layout": "master",
            "shell_connected": true,
            "theme_name": "kylver-dark",
            "roundness_percent": 100,
            "outputs": [{
                "name": "DP-1",
                "width": 1920,
                "height": 1080
            }]
        }"#;
        let legacy: CompositorSnapshot =
            serde_json::from_str(legacy_json).expect("deserialize legacy snapshot");
        assert_eq!(legacy.wayland_display, "wayland-1");
        assert_eq!(legacy.active_workspace, 1);
        assert!(legacy.shell_connected);
        assert_eq!(legacy.night_light, None);
        assert_eq!(legacy.shell_ownership_mode, None);
        assert_eq!(legacy.shell_supervisor_state, None);
        assert_eq!(legacy.shell_restart_count, None);
        assert_eq!(legacy.xwayland_restart_count, None);
        assert!(!legacy.locked);
        assert!(legacy.dpms_on);
        assert_eq!(legacy.outputs.len(), 1);
        assert!(legacy.outputs[0].enabled);
        assert_eq!(legacy.outputs[0].serial, "");
        assert_eq!(legacy.outputs[0].active_workspace, 0);
        assert!(!legacy.outputs[0].gamma_controlled);
    }

    #[test]
    fn overview_and_layout_command_defaults_deserialize_cleanly() {
        let close_default: OverviewAction =
            serde_json::from_str(r#"{"op":"close"}"#).expect("close defaults confirm=true");
        assert_eq!(close_default, OverviewAction::Close { confirm: true });

        let close_cancel: OverviewAction =
            serde_json::from_str(r#"{"op":"close","confirm":false}"#).expect("close cancel");
        assert_eq!(close_cancel, OverviewAction::Close { confirm: false });

        let cmd_no_args: ControlRequest =
            serde_json::from_str(r#"{"cmd":"layout-command","command":"center_column"}"#)
                .expect("layout-command without args");
        assert_eq!(
            cmd_no_args,
            ControlRequest::LayoutCommand {
                command: "center_column".to_owned(),
                args: BTreeMap::new(),
            }
        );

        let overview_req: ControlRequest =
            serde_json::from_str(r#"{"cmd":"overview","action":{"op":"toggle"}}"#)
                .expect("overview toggle request");
        assert_eq!(
            overview_req,
            ControlRequest::Overview {
                action: OverviewAction::Toggle,
            }
        );

        let set_filter_default: OverviewAction =
            serde_json::from_str(r#"{"op":"set-filter"}"#).expect("set-filter defaults query");
        assert_eq!(
            set_filter_default,
            OverviewAction::SetFilter {
                query: String::new(),
            }
        );

        let set_filter_req: ControlRequest = serde_json::from_str(
            r#"{"cmd":"overview","action":{"op":"set-filter","query":"firefox"}}"#,
        )
        .expect("overview set-filter request");
        assert_eq!(
            set_filter_req,
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "firefox".to_owned(),
                },
            }
        );

        // Legacy OverviewSnapshot JSON without filter_query or total_window_count must deserialize cleanly.
        let legacy_overview: OverviewSnapshot = serde_json::from_str(
            r#"{"active":true,"workspace":2,"selected_window_id":1001,"window_ids":[1001,1002]}"#,
        )
        .expect("legacy overview snapshot");
        assert_eq!(
            legacy_overview,
            OverviewSnapshot {
                active: true,
                workspace: 2,
                selected_window_id: Some(1001),
                window_ids: vec![1001, 1002],
                filter_query: String::new(),
                total_window_count: 0,
            }
        );

        // Empty filter_query must be omitted when serializing OverviewSnapshot.
        let unfiltered_json =
            serde_json::to_string(&legacy_overview).expect("serialize unfiltered overview");
        assert!(
            !unfiltered_json.contains("\"filter_query\""),
            "empty filter_query must be omitted from JSON"
        );
    }

    #[test]
    fn settings_and_workflow_reload_serde_wire_format() {
        let bare = ControlRequest::Settings { page: None };
        let bare_json = serde_json::to_string(&bare).expect("serialize bare settings");
        assert_eq!(bare_json, r#"{"cmd":"settings"}"#);
        assert_eq!(
            serde_json::from_str::<ControlRequest>(&bare_json).expect("decode bare settings"),
            bare
        );

        let paged = ControlRequest::Settings {
            page: Some("keybinds".to_owned()),
        };
        let paged_json = serde_json::to_string(&paged).expect("serialize paged settings");
        assert_eq!(paged_json, r#"{"cmd":"settings","page":"keybinds"}"#);
        assert_eq!(
            serde_json::from_str::<ControlRequest>(&paged_json).expect("decode paged settings"),
            paged
        );

        let reload = ControlRequest::WorkflowReload;
        let reload_json = serde_json::to_string(&reload).expect("serialize workflow reload");
        assert_eq!(reload_json, r#"{"cmd":"workflow-reload"}"#);
        assert_eq!(
            serde_json::from_str::<ControlRequest>(&reload_json).expect("decode workflow reload"),
            reload
        );
    }

    #[test]
    fn unix_socket_round_trip_and_stale_socket_cleanup() {
        let temp = tempfile::tempdir().expect("create tempdir");
        let sock_path = temp.path().join("nested").join("kylver-test.sock");

        // Plant a stale regular file at the socket path and ensure bind_listener replaces it.
        fs::create_dir_all(sock_path.parent().expect("parent")).expect("create parent");
        fs::write(&sock_path, b"stale").expect("write stale file");

        let listener = bind_listener(&sock_path).expect("bind after stale cleanup");

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let req = read_request(&stream).expect("read request");
            assert_eq!(req, ControlRequest::SwitchWorkspace { id: 4 });
            write_response(&mut stream, &ControlResponse::ok("switched")).expect("write response");
        });

        let resp = send_request(&sock_path, &ControlRequest::SwitchWorkspace { id: 4 })
            .expect("send request");
        assert_eq!(resp, ControlResponse::ok("switched"));
        assert!(resp.is_ok());

        server.join().expect("server thread finished");
    }

    #[test]
    fn bind_listener_refuses_to_clobber_active_socket() {
        let temp = tempfile::tempdir().expect("create tempdir");
        let sock_path = temp.path().join("active.sock");
        let _active = bind_listener(&sock_path).expect("bind active listener");

        assert!(matches!(
            bind_listener(&sock_path),
            Err(IpcError::Bind { source, .. }) if source.kind() == std::io::ErrorKind::AddrInUse
        ));
    }

    #[test]
    fn action_as_str_matches_wire_names() {
        assert_eq!(LauncherAction::Toggle.as_str(), "toggle");
        assert_eq!(LauncherAction::Show.as_str(), "show");
        assert_eq!(LauncherAction::Close.as_str(), "close");
        assert_eq!(LauncherAction::Refresh.as_str(), "refresh");
        assert_eq!(LauncherAction::Pin.as_str(), "pin");
        assert_eq!(LauncherAction::Unpin.as_str(), "unpin");
        assert_eq!(BarAction::Show.as_str(), "show");
        assert_eq!(BarAction::Hide.as_str(), "hide");
        assert_eq!(BarAction::Toggle.as_str(), "toggle");
    }

    #[test]
    fn ipc_error_paths_cover_missing_socket_and_eof() {
        let temp = tempfile::tempdir().expect("tempdir");
        let missing = temp.path().join("does-not-exist.sock");
        assert!(matches!(
            send_request(&missing, &ControlRequest::Ping),
            Err(IpcError::Connect { .. })
        ));

        let (client, server) = UnixStream::pair().expect("unix stream pair");
        drop(client);
        assert!(matches!(
            read_request(&server),
            Err(IpcError::InvalidFrame { .. })
        ));
    }

    #[test]
    fn sd_notify_delivers_datagram_to_socket_path() {
        let temp = tempfile::tempdir().expect("tempdir");
        let notify_path = temp.path().join("notify.sock");
        let receiver = UnixDatagram::bind(&notify_path).expect("bind notify datagram");
        receiver
            .set_read_timeout(Some(Duration::from_secs(1)))
            .expect("set read timeout");

        sd_notify_to(notify_path.as_os_str(), "READY=1\nSTATUS=kylver ready");

        let mut buf = [0_u8; 64];
        let n = receiver.recv(&mut buf).expect("recv notify datagram");
        assert_eq!(&buf[..n], b"READY=1\nSTATUS=kylver ready");

        let status_payload = format_sd_notify_status("xwayland ready on :0");
        sd_notify_to(notify_path.as_os_str(), &status_payload);
        let n = receiver.recv(&mut buf).expect("recv status datagram");
        assert_eq!(&buf[..n], b"STATUS=xwayland ready on :0");
    }
}
