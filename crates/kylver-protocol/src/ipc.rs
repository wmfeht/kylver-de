//! JSON-line Unix domain socket control protocol shared between `kylver`, `kylver-shell`, and
//! `kylverctl`, plus zero-dependency systemd `sd_notify` readiness helpers.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kylver_tokens::{
    AccelProfile, ClickMethod, DEFAULT_CURSOR_SIZE, DEFAULT_REPEAT_DELAY_MS, DEFAULT_REPEAT_RATE,
    ScrollMethod, TapButtonMap, ThemeTone,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const DEFAULT_SOCKET_NAME: &str = "kylver.sock";
const SOCKET_ENV: &str = "KYLVER_SOCKET";
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const SYNC_IO_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_IPC_LINE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_UNIX_SOCKET_PATH_BYTES: usize = 104;
static BIND_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    /// Connected IPC peer UID does not match the compositor's effective user ID.
    #[error("unauthorized IPC peer UID {peer_uid} (expected {expected_uid})")]
    UnauthorizedPeer {
        /// Peer UID reported by `SO_PEERCRED`.
        peer_uid: u32,
        /// Expected effective UID of the listening process.
        expected_uid: u32,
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

/// Cardinal navigation direction for overview selection movement IPC commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Direction {
    /// Move left in reading order / filtered row.
    Left,
    /// Move right in reading order / filtered row.
    Right,
    /// Move up one row in unfiltered grid mode (or left in filtered row mode).
    Up,
    /// Move down one row in unfiltered grid mode (or right in filtered row mode).
    Down,
}

impl Direction {
    /// Returns the canonical lowercase string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}

/// Global window overview control actions dispatched via IPC.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum OverviewAction {
    /// Toggle overview mode (cancels if active, opens if inactive).
    Toggle,
    /// Open overview mode if currently inactive.
    Open,
    /// Close overview mode, either confirming the selected item (`confirm: true`) or
    /// cancelling back to the pre-overview workspace and window (`confirm: false`).
    Close {
        /// Whether to confirm the selected item (`true`) or restore origin (`false`).
        #[serde(default = "default_true")]
        confirm: bool,
    },
    /// Close overview mode and pull the selected window into the origin workspace at primary
    /// slot `0` (programmatic `Shift+Enter`; launches the selected ghost app if a ghost card is
    /// selected).
    ConfirmPull,
    /// Move overview selection in a cardinal 2D grid / centered row direction.
    MoveSelection {
        /// Cardinal navigation direction (`left`, `right`, `up`, `down`).
        direction: Direction,
    },
    /// Jump overview selection to an adjacent workspace or Stash section (`-1` up, `+1` down).
    JumpSection {
        /// Signed section delta (`-1` for previous section, `+1` for next section).
        delta: i32,
    },
    /// Scroll the unfiltered overview grid vertically by `delta_y` logical pixels.
    Scroll {
        /// Signed vertical scroll offset delta in logical pixels.
        delta_y: f32,
    },
    /// Replace the active overview filter query (empty string clears the filter).
    SetFilter {
        /// New filter query string.
        #[serde(default)]
        query: String,
    },
}

/// Live global window overview state embedded in [`CompositorSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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
    /// Ordered list of window IDs currently visible in overview.
    #[serde(default)]
    pub window_ids: Vec<u64>,
    /// Active fuzzy filter query in overview mode (empty when unfiltered).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub filter_query: String,
    /// Total number of windows across all workspaces and Stash before filtering.
    #[serde(default)]
    pub total_window_count: usize,
    /// Ordered desktop entry IDs of active ghost launcher cards shown in overview.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ghost_app_ids: Vec<String>,
    /// Currently selected ghost launcher card desktop entry ID, if a ghost card is selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_ghost_app_id: Option<String>,
    /// Current horizontal overview camera offset in logical pixels.
    #[serde(default)]
    pub scroll_x: f32,
    /// Current vertical overview camera offset in logical pixels.
    #[serde(default)]
    pub scroll_y: f32,
    /// Number of stashed windows currently residing in the hidden Window Stash.
    #[serde(default)]
    pub stashed_window_count: usize,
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

/// Per-output Variable Refresh Rate (VRR / Adaptive Sync) policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VrrMode {
    /// Adaptive Sync disabled (fixed refresh rate; default).
    #[default]
    Off,
    /// Enable VRR automatically when an unobstructed fullscreen surface is active on this output.
    FullscreenOnly,
    /// Keep VRR continuously enabled on this output whenever supported by the hardware.
    On,
}

impl VrrMode {
    /// Returns the canonical snake_case configuration string (`"off"`, `"fullscreen_only"`, or
    /// `"on"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::FullscreenOnly => "fullscreen_only",
            Self::On => "on",
        }
    }

    /// Returns a human-readable label suitable for UI controls.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::FullscreenOnly => "Fullscreen only",
            Self::On => "Always on",
        }
    }

    /// Parses a user-facing VRR mode string (case-insensitive, accepting `"off"`,
    /// `"fullscreen_only"`, `"fullscreen-only"`, `"fullscreen"`, or `"on"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" | "false" => Some(Self::Off),
            "fullscreen_only" | "fullscreen-only" | "fullscreen" | "auto" => {
                Some(Self::FullscreenOnly)
            }
            "on" | "always" | "enabled" | "true" => Some(Self::On),
            _ => None,
        }
    }
}

impl fmt::Display for VrrMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// User-configured asynchronous page-flip (tearing) policy for a display output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TearingPolicy {
    /// Always synchronize presentation to VBlank (tearing disabled).
    #[default]
    Off,
    /// Allow asynchronous tearing flips during unobstructed fullscreen Direct Scanout when the
    /// client requests `wp_tearing_control_v1::PresentationHint::Async`.
    Fullscreen,
    /// Always allow asynchronous tearing flips during unobstructed fullscreen Direct Scanout
    /// regardless of the client's `wp_tearing_control_v1` presentation hint.
    Always,
}

impl TearingPolicy {
    /// All tearing policies in UI display order.
    pub const ALL: [Self; 3] = [Self::Off, Self::Fullscreen, Self::Always];

    /// Returns the canonical lowercase configuration/wire string (`"off"`, `"fullscreen"`, or
    /// `"always"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Fullscreen => "fullscreen",
            Self::Always => "always",
        }
    }

    /// Returns the human-readable label for UI controls (`"Off"`, `"Fullscreen"`, or `"Always"`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Fullscreen => "Fullscreen",
            Self::Always => "Always",
        }
    }

    /// Parses a case-insensitive policy name (`"off"`, `"fullscreen"`, or `"always"`).
    #[must_use]
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "fullscreen" => Some(Self::Fullscreen),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

impl fmt::Display for TearingPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for TearingPolicy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str_opt(s).ok_or_else(|| {
            format!("invalid tearing policy `{s}` (expected `off`, `fullscreen`, or `always`)")
        })
    }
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
    /// Apply and persist display mode, fractional scale, rotation, position, mirroring, VRR, or
    /// tearing.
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
        /// Optional Variable Refresh Rate (VRR / Adaptive Sync) mode (`"off"`, `"fullscreen_only"`,
        /// or `"on"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vrr: Option<VrrMode>,
        /// Optional asynchronous page-flip (tearing) policy (`"off"`, `"fullscreen"`, or `"always"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tearing: Option<TearingPolicy>,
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

/// Input device, keyboard layout, touchpad, pointer, and cursor inspection/configuration
/// subcommands dispatched via IPC (`kylverctl input`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum InputCommand {
    /// Return a complete [`InputSnapshot`] (keyboard layout, cursor, and connected devices).
    Status,
    /// List connected `libinput` devices with hardware metadata and capabilities.
    Devices,
    /// Reload `input.toml` layers from disk and re-apply settings live.
    Reload,
    /// Query the currently active XKB keyboard layout and repeat parameters.
    LayoutGet,
    /// Cycle forward to the next configured XKB keyboard layout (`+1`).
    LayoutNext,
    /// Cycle backward to the previous configured XKB keyboard layout (`-1`).
    LayoutPrev,
    /// Activate a specific XKB keyboard layout by 0-based index or layout code (e.g. `"de"`).
    LayoutSet {
        /// Zero-based layout index string (e.g. `"1"`) or XKB layout code / short code.
        target: String,
    },
    /// Update and persist `[keyboard]` configuration fields in `~/.config/kylver/input.toml`.
    KeyboardSet {
        /// Optional comma-separated XKB layouts (e.g. `"us,de,jp"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<String>,
        /// Optional comma-separated XKB layout variants.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variant: Option<String>,
        /// Optional XKB keyboard model (e.g. `"pc105"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Optional comma-separated XKB options (e.g. `"grp:win_space_toggle"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        options: Option<String>,
        /// Optional repeat delay in milliseconds (`100..=2000`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repeat_delay: Option<i32>,
        /// Optional repeat rate in characters per second (`0..=200`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repeat_rate: Option<i32>,
    },
    /// Update and persist `[touchpad]` configuration fields in `~/.config/kylver/input.toml`.
    TouchpadSet {
        /// Optional tap-to-click toggle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tap: Option<bool>,
        /// Optional multi-finger tap button map (`lrm` or `lmr`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tap_button_map: Option<TapButtonMap>,
        /// Optional natural scroll toggle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        natural_scroll: Option<bool>,
        /// Optional clickpad click method (`button-areas`, `clickfinger`, or `none`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        click_method: Option<ClickMethod>,
        /// Optional scroll method (`two-finger`, `edge`, `on-button-down`, or `no-scroll`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_method: Option<ScrollMethod>,
        /// Optional disable-while-typing toggle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dwt: Option<bool>,
        /// Optional acceleration speed (`-1.0..=1.0`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accel_speed: Option<f64>,
        /// Optional acceleration profile (`adaptive` or `flat`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accel_profile: Option<AccelProfile>,
        /// Optional middle-click emulation toggle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        middle_emulation: Option<bool>,
        /// Optional left-handed button swap toggle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left_handed: Option<bool>,
        /// Optional scroll multiplier (`0.1..=10.0`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_factor: Option<f64>,
    },
    /// Update and persist `[pointer]` configuration fields in `~/.config/kylver/input.toml`.
    PointerSet {
        /// Optional acceleration speed (`-1.0..=1.0`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accel_speed: Option<f64>,
        /// Optional acceleration profile (`adaptive` or `flat`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accel_profile: Option<AccelProfile>,
        /// Optional natural scroll toggle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        natural_scroll: Option<bool>,
        /// Optional left-handed button swap toggle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left_handed: Option<bool>,
        /// Optional middle-click emulation toggle.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        middle_emulation: Option<bool>,
        /// Optional scroll multiplier (`0.1..=10.0`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_factor: Option<f64>,
    },
    /// Update and persist `[cursor]` theme/size fields in `~/.config/kylver/input.toml`.
    CursorSet {
        /// Optional XCursor theme name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        theme: Option<String>,
        /// Optional cursor logical size in pixels (`16..=64`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u32>,
    },
}

/// Activation mode for an external theme and settings sync target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncTargetMode {
    /// Sync automatically when the target application is detected on the host.
    #[default]
    Auto,
    /// Force-enable syncing for this target regardless of auto-detection.
    Enabled,
    /// Disable syncing for this target.
    Disabled,
}

impl SyncTargetMode {
    /// Returns the canonical kebab-case wire/display string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
        }
    }
}

impl fmt::Display for SyncTargetMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Tone/contrast override value accepted by [`SyncCommand::SetTone`].
///
/// Serializes as `"inherit" | "default" | "darker" | "lighter" | "contrast"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncToneOverride {
    /// Clear a per-target tone override and inherit the global tone.
    #[default]
    Inherit,
    /// Apply [`ThemeTone::Default`] (unmodified base theme tokens).
    Default,
    /// Apply [`ThemeTone::Darker`] (deeper surface luminance ramp).
    Darker,
    /// Apply [`ThemeTone::Lighter`] (lifted, softer surface luminance ramp).
    Lighter,
    /// Apply [`ThemeTone::Contrast`] (boosted WCAG surface/ink/border separation).
    Contrast,
}

impl SyncToneOverride {
    /// Returns the canonical kebab-case wire/display string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Default => "default",
            Self::Darker => "darker",
            Self::Lighter => "lighter",
            Self::Contrast => "contrast",
        }
    }

    /// Converts this override into an optional [`ThemeTone`] (`None` for [`Self::Inherit`]).
    #[must_use]
    pub const fn as_tone(self) -> Option<ThemeTone> {
        match self {
            Self::Inherit => None,
            Self::Default => Some(ThemeTone::Default),
            Self::Darker => Some(ThemeTone::Darker),
            Self::Lighter => Some(ThemeTone::Lighter),
            Self::Contrast => Some(ThemeTone::Contrast),
        }
    }

    /// Constructs a [`SyncToneOverride`] from an optional [`ThemeTone`] (`None` maps to
    /// [`Self::Inherit`]).
    #[must_use]
    pub const fn from_option(tone: Option<ThemeTone>) -> Self {
        match tone {
            None => Self::Inherit,
            Some(ThemeTone::Default) => Self::Default,
            Some(ThemeTone::Darker) => Self::Darker,
            Some(ThemeTone::Lighter) => Self::Lighter,
            Some(ThemeTone::Contrast) => Self::Contrast,
        }
    }
}

impl From<ThemeTone> for SyncToneOverride {
    fn from(tone: ThemeTone) -> Self {
        Self::from_option(Some(tone))
    }
}

impl From<Option<ThemeTone>> for SyncToneOverride {
    fn from(tone: Option<ThemeTone>) -> Self {
        Self::from_option(tone)
    }
}

impl fmt::Display for SyncToneOverride {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// External theme and settings sync subcommands dispatched via IPC (`kylverctl sync`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum SyncCommand {
    /// List all discovered sync targets, detection states, tones, and modes.
    List,
    /// Return a full [`SyncStatusSnapshot`] including global tone, context hash, and per-target
    /// reconciliation states.
    Status,
    /// Run reducers in dry-run mode and return a [`SyncPreviewReport`] with unified diffs and
    /// planned GSettings/reload actions without touching disk.
    Preview {
        /// Optional target plugin ID (`None` previews all active targets).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
    /// Execute sync immediately and return a [`SyncRunReport`].
    Run {
        /// Optional target plugin ID (`None` syncs all active targets).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        /// Overwrite conflicting Kylver-owned files instead of pausing with conflict status.
        #[serde(default)]
        force: bool,
    },
    /// Update a target's activation mode (`auto`, `enabled`, or `disabled`) in `sync.toml` and
    /// reconcile.
    SetMode {
        /// Target plugin ID (e.g. `"kylver.kitty"`).
        target: String,
        /// Desired activation mode.
        mode: SyncTargetMode,
    },
    /// Set the global [`ThemeTone`] (when `target` is `None`) or set/clear a per-target tone
    /// override (when `target` is `Some(id)`, including [`SyncToneOverride::Inherit`]).
    ///
    /// Note that [`SyncToneOverride::Inherit`] is only valid when `target` is `Some(_)`; call
    /// [`SyncCommand::validate`] to enforce this invariant on decoded requests.
    SetTone {
        /// Optional target plugin ID (`None` updates the global tone; `Some(id)` updates that
        /// target's override).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        /// Requested tone or `"inherit"` override.
        tone: SyncToneOverride,
    },
    /// Update a single RuneShell-style per-target plugin setting validated against the target's
    /// `[[settings_schema]]`.
    SetSetting {
        /// Target plugin ID.
        target: String,
        /// Setting key declared in the target manifest's `[[settings_schema]]`.
        key: String,
        /// New JSON value for `key`.
        value: serde_json::Value,
    },
    /// Reset all user setting overrides for `target` back to manifest `[defaults]`.
    ResetSettings {
        /// Target plugin ID whose settings should be reset.
        target: String,
    },
    /// Cleanly revert all Kylver-managed changes for `target` using the state ledger and backups.
    Revert {
        /// Target plugin ID to revert.
        target: String,
    },
    /// Re-discover sync manifests, reducers, and templates from disk.
    Reload,
}

impl SyncCommand {
    /// Validates semantic invariants on a [`SyncCommand`] that cannot be expressed solely by JSON
    /// schema typing.
    ///
    /// # Errors
    /// Returns a static diagnostic string if [`SyncCommand::SetTone`] specifies
    /// [`SyncToneOverride::Inherit`] without a target ID (`target: None`), because `"inherit"` is
    /// only valid for a per-target override and not for the global tone.
    pub const fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::SetTone {
                target: None,
                tone: SyncToneOverride::Inherit,
            } => Err("tone \"inherit\" is only valid for a specific target, not the global tone"),
            _ => Ok(()),
        }
    }
}

/// Last reconciliation or execution state reported for a sync target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncTargetState {
    /// Target synced cleanly.
    Ok,
    /// Target was evaluated and skipped with no changes needed.
    Skipped,
    /// One or more Kylver-owned files were manually modified on disk.
    Conflict,
    /// Reducer evaluation or execution failed.
    Error,
    /// Target is in `auto` mode and the host application was not detected.
    NotDetected,
    /// Target is disabled in configuration.
    Disabled,
    /// Target has not been executed yet.
    #[default]
    NeverRun,
}

impl SyncTargetState {
    /// Returns the canonical kebab-case wire/display string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Skipped => "skipped",
            Self::Conflict => "conflict",
            Self::Error => "error",
            Self::NotDetected => "not-detected",
            Self::Disabled => "disabled",
            Self::NeverRun => "never-run",
        }
    }
}

impl fmt::Display for SyncTargetState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Summary of a single discovered external sync target in [`SyncStatusSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTargetSummary {
    /// Unique reverse-DNS target plugin identifier (e.g. `"kylver.kitty"`).
    #[serde(default)]
    pub id: String,
    /// Human-readable target display name (e.g. `"Kitty Terminal"`).
    #[serde(default)]
    pub name: String,
    /// Target category slug (e.g. `"toolkit"`, `"terminal"`, `"editor"`, `"cli"`).
    #[serde(default)]
    pub category: String,
    /// Discovery layer source (e.g. `"bundled"`, `"user"`).
    #[serde(default)]
    pub source: String,
    /// Configured activation mode (`auto`, `enabled`, or `disabled`).
    #[serde(default)]
    pub mode: SyncTargetMode,
    /// Optional per-target [`ThemeTone`] override (`None` inherits the global tone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone_override: Option<ThemeTone>,
    /// Resolved [`ThemeTone`] applied when evaluating this target.
    #[serde(default)]
    pub effective_tone: ThemeTone,
    /// Whether host application detection rules matched.
    #[serde(default)]
    pub detected: bool,
    /// Whether this target is effectively active under its current `mode` and detection state.
    #[serde(default)]
    pub active: bool,
    /// Most recent reconciliation state for this target.
    #[serde(default)]
    pub status: SyncTargetState,
    /// Unix epoch timestamp in seconds of the most recent sync run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_unix: Option<u64>,
    /// Most recent error message for this target, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Filesystem paths currently paused due to manual user edits.
    #[serde(default)]
    pub conflict_paths: Vec<String>,
    /// Number of files currently tracked as Kylver-owned for this target in the state ledger.
    #[serde(default)]
    pub owned_file_count: usize,
}

/// Global external sync status snapshot returned for [`SyncCommand::Status`] and
/// [`SyncCommand::List`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusSnapshot {
    /// Master toggle controlling whether external theme/settings sync is enabled.
    #[serde(default)]
    pub enabled: bool,
    /// Whether changes to theme, wallpaper, input, or sync config trigger automatic sync passes.
    #[serde(default)]
    pub auto_sync_on_change: bool,
    /// Global [`ThemeTone`] applied to targets without a per-target override.
    #[serde(default)]
    pub global_tone: ThemeTone,
    /// Content hash of the most recently reconciled `SyncContext`, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_context_hash: Option<String>,
    /// Per-target summaries in deterministic discovery order.
    #[serde(default)]
    pub targets: Vec<SyncTargetSummary>,
}

/// Planned filesystem diff for a single file operation in [`SyncTargetPreview`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFileDiff {
    /// Expanded target filesystem path.
    #[serde(default)]
    pub path: String,
    /// Operation kind slug (e.g. `"write"`, `"managed_block"`, `"merge_json"`, `"merge_toml"`,
    /// `"merge_ini"`, `"symlink"`, `"remove"`).
    #[serde(default)]
    pub op_kind: String,
    /// Whether applying this operation would modify the on-disk file.
    #[serde(default)]
    pub changed: bool,
    /// Whether the on-disk file differs from the ledger hash and requires `--force`.
    #[serde(default)]
    pub conflict: bool,
    /// Unified diff showing planned line changes (empty when unchanged).
    #[serde(default)]
    pub unified_diff: String,
}

/// Dry-run preview output for a single target in [`SyncPreviewReport`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTargetPreview {
    /// Target plugin identifier.
    #[serde(default)]
    pub target_id: String,
    /// Whether host application detection rules matched.
    #[serde(default)]
    pub detected: bool,
    /// Whether this target is effectively active.
    #[serde(default)]
    pub active: bool,
    /// Effective [`ThemeTone`] used during preview evaluation.
    #[serde(default)]
    pub effective_tone: ThemeTone,
    /// Planned file diffs for this target.
    #[serde(default)]
    pub files: Vec<SyncFileDiff>,
    /// Planned GSettings mutations formatted as human-readable descriptions.
    #[serde(default)]
    pub gsettings: Vec<String>,
    /// Planned reload signals or allowlisted commands formatted as human-readable descriptions.
    #[serde(default)]
    pub reloads: Vec<String>,
    /// Evaluation or validation error message, if previewing this target failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Structured dry-run preview report returned for [`SyncCommand::Preview`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPreviewReport {
    /// Active global [`ThemeTone`] used during preview evaluation.
    #[serde(default)]
    pub global_tone: ThemeTone,
    /// Per-target dry-run previews.
    #[serde(default)]
    pub targets: Vec<SyncTargetPreview>,
}

/// Execution result for a single target in [`SyncRunReport`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTargetRunOutcome {
    /// Target plugin identifier.
    #[serde(default)]
    pub target_id: String,
    /// Final reconciliation status for this run.
    #[serde(default)]
    pub status: SyncTargetState,
    /// Number of files written, patched, symlinked, or removed.
    #[serde(default)]
    pub files_written: usize,
    /// Number of files skipped because on-disk contents already matched.
    #[serde(default)]
    pub files_unchanged: usize,
    /// Number of GSettings keys updated.
    #[serde(default)]
    pub gsettings_changed: usize,
    /// Number of reload signals or commands dispatched.
    #[serde(default)]
    pub reloads_fired: usize,
    /// Filesystem paths skipped due to manual user edits.
    #[serde(default)]
    pub conflicts: Vec<String>,
    /// Error message if executing this target failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Structured execution report returned for [`SyncCommand::Run`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRunReport {
    /// Per-target execution outcomes.
    #[serde(default)]
    pub targets: Vec<SyncTargetRunOutcome>,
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
    /// Stash a specific window ID into the hidden Window Stash, or the focused window when `id` is
    /// `None`.
    StashWindow {
        /// Optional window ID (`None` targets the currently focused window).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    /// Unstash a specific window ID into the active workspace, or the most recently stashed window
    /// when `id` is `None`.
    UnstashWindow {
        /// Optional window ID (`None` targets the most recently stashed window).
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
    /// Query or mutate keyboard layouts, touchpad/pointer settings, cursor, or input devices.
    Input {
        /// Input operation to execute.
        command: InputCommand,
    },
    /// Query, preview, execute, configure, or revert external theme/settings sync targets.
    Sync {
        /// Sync operation to execute.
        command: SyncCommand,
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Whether this window is currently maximized.
    #[serde(default)]
    pub maximized: bool,
    /// Whether this window currently demands attention (urgent).
    #[serde(default)]
    pub urgent: bool,
    /// Current logical on-screen bounds `[x, y, width, height]` in output coordinates.
    #[serde(default)]
    pub geometry: [i32; 4],
    /// Whether this window currently resides in the hidden Window Stash.
    #[serde(default)]
    pub stashed: bool,
    /// Effective suspension state (`"active"`, `"stashed_exempt"`, `"wayland_suspended"`, or
    /// `"process_frozen"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suspend_state: String,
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
    /// Configured Variable Refresh Rate (VRR / Adaptive Sync) mode for this output.
    #[serde(default)]
    pub vrr: VrrMode,
    /// Whether this output's connector and CRTC advertise hardware VRR capability (`vrr_capable`).
    #[serde(default)]
    pub vrr_capable: bool,
    /// Whether hardware `VRR_ENABLED` is currently active on this output's CRTC.
    #[serde(default)]
    pub vrr_active: bool,
    /// Configured asynchronous page-flip (tearing) policy for this output (`"off"`, `"fullscreen"`,
    /// or `"always"`; defaults to `"off"`).
    #[serde(default)]
    pub tearing: TearingPolicy,
    /// Whether the active DRM/KMS driver and surface support asynchronous tearing page flips on
    /// this output (`DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` / `DRM_CAP_ASYNC_PAGE_FLIP`).
    #[serde(default)]
    pub async_flip_capable: bool,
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
            vrr: VrrMode::Off,
            vrr_capable: false,
            vrr_active: false,
            tearing: TearingPolicy::Off,
            async_flip_capable: false,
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

/// Summary of a single configured XKB keyboard layout slot in [`KeyboardLayoutSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XkbLayoutEntry {
    /// Zero-based XKB layout group index.
    #[serde(default)]
    pub index: u32,
    /// Configured XKB layout code (e.g. `"us"`, `"de"`, `"jp"`).
    #[serde(default)]
    pub code: String,
    /// Configured XKB layout variant for this slot (empty when default).
    #[serde(default)]
    pub variant: String,
    /// Human-readable XKB layout name (e.g. `"English (US)"`).
    #[serde(default)]
    pub name: String,
    /// Short uppercase indicator badge code (e.g. `"US"`, `"DE"`, `"JP"`).
    #[serde(default)]
    pub short_code: String,
}

/// Live XKB keyboard layout and repeat state embedded in [`InputSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardLayoutSnapshot {
    /// Currently active zero-based XKB layout group index.
    #[serde(default)]
    pub active_index: u32,
    /// Human-readable name of the active XKB layout.
    #[serde(default)]
    pub active_name: String,
    /// Short uppercase badge code of the active XKB layout (e.g. `"US"`).
    #[serde(default)]
    pub active_short_code: String,
    /// Ordered list of configured XKB layout slots.
    #[serde(default)]
    pub layouts: Vec<XkbLayoutEntry>,
    /// Active XKB keyboard model (empty for system default).
    #[serde(default)]
    pub model: String,
    /// Active XKB options string (e.g. `"grp:win_space_toggle"`).
    #[serde(default)]
    pub options: String,
    /// Key repeat delay in milliseconds.
    #[serde(default = "default_repeat_delay")]
    pub repeat_delay: i32,
    /// Key repeat rate in characters per second (`0` disables repeat).
    #[serde(default = "default_repeat_rate")]
    pub repeat_rate: i32,
}

impl Default for KeyboardLayoutSnapshot {
    fn default() -> Self {
        Self {
            active_index: 0,
            active_name: String::new(),
            active_short_code: String::new(),
            layouts: Vec::new(),
            model: String::new(),
            options: String::new(),
            repeat_delay: default_repeat_delay(),
            repeat_rate: default_repeat_rate(),
        }
    }
}

/// Summary of a connected `libinput` input device embedded in [`InputSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDeviceSummary {
    /// Kernel sysfs device name (e.g. `"event3"`).
    #[serde(default)]
    pub sysname: String,
    /// Human-readable hardware device name.
    #[serde(default)]
    pub name: String,
    /// Classified device kind (e.g. `"keyboard"`, `"touchpad"`, `"pointer"`, `"touch"`, `"tablet"`).
    #[serde(default)]
    pub kind: String,
    /// USB/PCI vendor identifier (`0` when unknown).
    #[serde(default)]
    pub vendor_id: u32,
    /// USB/PCI product identifier (`0` when unknown).
    #[serde(default)]
    pub product_id: u32,
    /// Whether the device supports tap-to-click configuration.
    #[serde(default)]
    pub tap_supported: bool,
    /// Whether the device supports natural scrolling configuration.
    #[serde(default)]
    pub natural_scroll_supported: bool,
    /// Optional Wayland output connector name mapped for touchscreen/tablet input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped_output: Option<String>,
}

/// Live compositor cursor theme and logical size embedded in [`InputSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorSnapshot {
    /// Active XCursor theme name (e.g. `"Adwaita"`).
    #[serde(default)]
    pub theme: String,
    /// Active cursor logical size in pixels.
    #[serde(default = "default_cursor_size")]
    pub size: u32,
}

impl Default for CursorSnapshot {
    fn default() -> Self {
        Self {
            theme: String::new(),
            size: default_cursor_size(),
        }
    }
}

/// Live Caps Lock and Num Lock keyboard modifier indicator state embedded in
/// [`CompositorSnapshot`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardLockState {
    /// Whether Caps Lock is currently active.
    #[serde(default)]
    pub caps_lock: bool,
    /// Whether Num Lock is currently active.
    #[serde(default)]
    pub num_lock: bool,
}

/// Live compositor input, keyboard layout, cursor, and device state embedded in
/// [`CompositorSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSnapshot {
    /// Active XKB keyboard layout and key-repeat state.
    #[serde(default)]
    pub keyboard: KeyboardLayoutSnapshot,
    /// Active cursor theme and logical size.
    #[serde(default)]
    pub cursor: CursorSnapshot,
    /// Connected input devices tracked by the compositor.
    #[serde(default)]
    pub devices: Vec<InputDeviceSummary>,
}

/// Live compositor state snapshot shared over `kylver_shell_v1.state_snapshot` and
/// `kylverctl status`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    /// Configured minimum number of workspace slots (`1..=10`, default `5`).
    #[serde(default = "default_workspace_count")]
    pub workspace_count: u32,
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
    /// Live keyboard layout, cursor, and connected input device state.
    #[serde(default)]
    pub input: InputSnapshot,
    /// Live Caps Lock and Num Lock keyboard modifier indicator state.
    #[serde(default)]
    pub keyboard_locks: KeyboardLockState,
}

/// Compact Start Menu application catalog entry pushed from `kylver-shell` to `kylver` over
/// `kylver_shell_manager_v1.sync_app_catalog_fd` (protocol v6) for 0 ms ghost-card fuzzy matching
/// and disconnected-shell fallback execution.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppCatalogWireEntry {
    /// Canonical `.desktop` entry ID (file stem without `.desktop`, e.g. `"org.gimp.GIMP"`).
    pub desktop_id: String,
    /// Localized display name (e.g. `"GIMP"` or `"Firefox"`).
    pub name: String,
    /// Optional generic application description (e.g. `"Web Browser"`).
    pub generic_name: String,
    /// Wayland `app_id` / `StartupWMClass` when known.
    pub app_id: String,
    /// Searchable `.desktop` keywords.
    pub keywords: Vec<String>,
    /// Basename of the `.desktop` executable (e.g. `"gimp"`, `"firefox"`).
    pub exec_basename: String,
    /// Raw icon theme name from `.desktop` `Icon=`.
    pub icon_name: String,
    /// Pre-resolved absolute path to PNG/SVG icon file when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    /// Whether this application is pinned in the Start Menu.
    pub pinned: bool,
    /// Recency score (higher means more recently used; `0` means unused).
    pub recent_rank: u32,
    /// Parsed fallback command argv used when `kylver-shell` is disconnected.
    pub exec_argv: Vec<String>,
    /// Whether the `.desktop` entry specifies `Terminal=true` (must run inside a terminal emulator).
    pub terminal: bool,
}

/// Live desktop media, audio/video stream, and D-Bus service owner snapshot pushed from
/// `kylver-shell` to `kylver` over `kylver_shell_manager_v1.sync_activity_snapshot` (protocol v6)
/// to drive Window Stash keep-active exemptions and `FreezeUnit` D-Bus owner protection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivitySnapshot {
    /// Kernel-verified PipeWire `pipewire.sec.pid` values for running audio/video streams plus
    /// D-Bus owner PIDs of actively `Playing` MPRIS2 players.
    pub active_media_pids: Vec<u32>,
    /// Normalized lowercase fallback application names and desktop entry IDs for active media or
    /// PipeWire streams.
    pub active_media_app_names: Vec<String>,
    /// D-Bus owner PIDs of all live MPRIS2 players (`Playing`, `Paused`, `Stopped`) and all live
    /// StatusNotifierItem (`tray`) icon owners so the compositor never freezes active D-Bus
    /// servers.
    pub dbus_service_pids: Vec<u32>,
}

impl ActivitySnapshot {
    /// Normalizes all lists into deterministic sorted, deduplicated form (filtering out PID `0`
    /// and empty app names, and lowercasing/trimming `active_media_app_names`).
    pub fn normalize(&mut self) {
        self.active_media_pids.retain(|&pid| pid > 0);
        self.active_media_pids.sort_unstable();
        self.active_media_pids.dedup();

        let mut normalized_names: Vec<String> = self
            .active_media_app_names
            .drain(..)
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        normalized_names.sort();
        normalized_names.dedup();
        self.active_media_app_names = normalized_names;

        self.dbus_service_pids.retain(|&pid| pid > 0);
        self.dbus_service_pids.sort_unstable();
        self.dbus_service_pids.dedup();
    }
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
            workspace_count: default_workspace_count(),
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
            input: InputSnapshot::default(),
            keyboard_locks: KeyboardLockState::default(),
        }
    }
}

const fn default_repeat_delay() -> i32 {
    DEFAULT_REPEAT_DELAY_MS
}

const fn default_repeat_rate() -> i32 {
    DEFAULT_REPEAT_RATE
}

const fn default_cursor_size() -> u32 {
    DEFAULT_CURSOR_SIZE
}

const fn default_scale_120() -> u32 {
    120
}

const fn default_roundness_percent() -> u16 {
    100
}

const fn default_workspace_count() -> u32 {
    5
}

const fn default_night_light_day_kelvin() -> u32 {
    6500
}

const fn default_night_light_night_kelvin() -> u32 {
    4000
}

fn is_non_empty_runtime_dir(dir: &Path) -> bool {
    dir.to_str()
        .map_or_else(|| !dir.as_os_str().is_empty(), |s| !s.trim().is_empty())
}

/// Returns the per-UID private fallback runtime directory (`$TMPDIR/kylver-runtime-<uid>`)
/// used when `XDG_RUNTIME_DIR` is unset or empty so control sockets are never placed directly
/// inside world-writable `/tmp`.
#[must_use]
pub fn private_fallback_runtime_dir_with_uid(uid: u32) -> PathBuf {
    std::env::temp_dir().join(format!("kylver-runtime-{uid}"))
}

/// Returns the per-UID private fallback runtime directory for the current process effective UID.
#[must_use]
pub fn private_fallback_runtime_dir() -> PathBuf {
    private_fallback_runtime_dir_with_uid(rustix::process::geteuid().as_raw())
}

/// Deterministic helper for [`socket_path_for_display`] accepting an explicit `uid` for the
/// private fallback runtime directory.
#[must_use]
pub fn socket_path_for_display_with_uid(
    runtime_dir: Option<&Path>,
    wayland_display: Option<&str>,
    uid: u32,
) -> PathBuf {
    let base = runtime_dir
        .filter(|dir| is_non_empty_runtime_dir(dir))
        .map_or_else(
            || private_fallback_runtime_dir_with_uid(uid),
            Path::to_path_buf,
        );

    let file_name = match wayland_display.filter(|disp| !disp.is_empty()) {
        Some(disp) => {
            let safe_disp = disp.replace('/', "_");
            format!("kylver-{safe_disp}.sock")
        }
        None => DEFAULT_SOCKET_NAME.to_owned(),
    };
    base.join(file_name)
}

/// Computes the compositor control socket path for an optional runtime directory and
/// `WAYLAND_DISPLAY` name.
///
/// When `wayland_display` is `Some(non_empty)`, the filename is `kylver-<display>.sock`
/// (with path separators normalized to `_`); otherwise it falls back to `kylver.sock`.
/// When `runtime_dir` is `None`, empty, or whitespace-only, [`private_fallback_runtime_dir`] is
/// used instead of world-writable `/tmp`.
#[must_use]
pub fn socket_path_for_display(
    runtime_dir: Option<&Path>,
    wayland_display: Option<&str>,
) -> PathBuf {
    socket_path_for_display_with_uid(
        runtime_dir,
        wayland_display,
        rustix::process::geteuid().as_raw(),
    )
}

/// Resolves the default `kylver` control socket path, honoring `KYLVER_SOCKET` first and then
/// `$XDG_RUNTIME_DIR/kylver-<WAYLAND_DISPLAY>.sock`.
#[must_use]
pub fn default_socket_path() -> PathBuf {
    if let Some(explicit) = std::env::var_os(SOCKET_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(explicit);
    }
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| is_non_empty_runtime_dir(dir));
    let wayland_display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|v| !v.is_empty());
    socket_path_for_display(runtime_dir.as_deref(), wayland_display.as_deref())
}

/// Binds a hardened Unix domain socket listener with `0o600` permissions, verifying directory
/// ownership/non-symlink invariants, cleaning up stale unowned Unix sockets only, and refusing
/// to clobber active listeners, regular files, or symlinks.
///
/// # Errors
/// Returns [`IpcError::Bind`] if parent directories cannot be created or fail ownership/symlink
/// validation, another live daemon owns the socket, `path` is a symlink or non-socket file, or
/// binding/permission hardening fails.
pub fn bind_listener(path: &Path) -> Result<UnixListener, IpcError> {
    let expected_uid = rustix::process::geteuid().as_raw();
    let mut parent_is_private = false;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let is_fallback = parent == private_fallback_runtime_dir_with_uid(expected_uid);
        let existed = fs::symlink_metadata(parent).is_ok();
        if !existed {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|source| IpcError::Bind {
                    path: path.to_path_buf(),
                    source,
                })?;
        }
        let parent_meta = fs::symlink_metadata(parent).map_err(|source| IpcError::Bind {
            path: path.to_path_buf(),
            source,
        })?;
        if parent_meta.file_type().is_symlink() || !parent_meta.file_type().is_dir() {
            return Err(IpcError::Bind {
                path: path.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "IPC socket parent directory must be a real directory, not a symlink",
                ),
            });
        }
        if is_fallback || !existed {
            if parent_meta.uid() != expected_uid {
                return Err(IpcError::Bind {
                    path: path.to_path_buf(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!(
                            "IPC socket parent directory is owned by UID {}, expected {expected_uid}",
                            parent_meta.uid()
                        ),
                    ),
                });
            }
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|source| {
                IpcError::Bind {
                    path: path.to_path_buf(),
                    source,
                }
            })?;
            parent_is_private = true;
        } else {
            parent_is_private =
                parent_meta.uid() == expected_uid && (parent_meta.mode() & 0o077) == 0;
        }
    }

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
                return Err(IpcError::Bind {
                    path: path.to_path_buf(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "refusing to remove non-socket path (symlink or regular file)",
                    ),
                });
            }
            if UnixStream::connect(path).is_ok() {
                return Err(IpcError::Bind {
                    path: path.to_path_buf(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::AddrInUse,
                        "another kylver instance is already listening on this socket",
                    ),
                });
            }
            fs::remove_file(path).map_err(|source| IpcError::Bind {
                path: path.to_path_buf(),
                source,
            })?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(IpcError::Bind {
                path: path.to_path_buf(),
                source,
            });
        }
    }

    if !parent_is_private
        && let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let seq = BIND_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let stage_dir = parent.join(format!(".k-{pid}-{seq}"));
        let stage_sock = stage_dir.join("s");
        if stage_sock.as_os_str().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&stage_dir)
                .map_err(|source| IpcError::Bind {
                    path: path.to_path_buf(),
                    source,
                })?;
            let listener = match UnixListener::bind(&stage_sock) {
                Ok(listener) => listener,
                Err(source) => {
                    let _ = fs::remove_dir(&stage_dir);
                    return Err(IpcError::Bind {
                        path: path.to_path_buf(),
                        source,
                    });
                }
            };
            if let Err(source) = fs::set_permissions(&stage_sock, fs::Permissions::from_mode(0o600))
            {
                let _ = fs::remove_file(&stage_sock);
                let _ = fs::remove_dir(&stage_dir);
                return Err(IpcError::Bind {
                    path: path.to_path_buf(),
                    source,
                });
            }
            if let Err(source) = fs::rename(&stage_sock, path) {
                let _ = fs::remove_file(&stage_sock);
                let _ = fs::remove_dir(&stage_dir);
                return Err(IpcError::Bind {
                    path: path.to_path_buf(),
                    source,
                });
            }
            let _ = fs::remove_dir(&stage_dir);
            return Ok(listener);
        }
    }

    let listener = UnixListener::bind(path).map_err(|source| IpcError::Bind {
        path: path.to_path_buf(),
        source,
    })?;
    if let Err(source) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(path);
        return Err(IpcError::Bind {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(listener)
}

/// Verifies via `SO_PEERCRED` that the connected peer on `stream` shares the current process's
/// effective user ID, returning the verified UID on success.
///
/// # Errors
/// Returns [`IpcError::UnauthorizedPeer`] if the peer's UID differs from the current effective
/// UID, or [`IpcError::Io`] if querying `SO_PEERCRED` fails.
pub fn verify_peer_uid(stream: &UnixStream) -> Result<u32, IpcError> {
    let cred = rustix::net::sockopt::socket_peercred(stream).map_err(std::io::Error::from)?;
    let expected_uid = rustix::process::geteuid().as_raw();
    check_peer_uid(cred.uid.as_raw(), expected_uid)
}

const fn check_peer_uid(peer_uid: u32, expected_uid: u32) -> Result<u32, IpcError> {
    if peer_uid == expected_uid {
        Ok(peer_uid)
    } else {
        Err(IpcError::UnauthorizedPeer {
            peer_uid,
            expected_uid,
        })
    }
}

const fn request_read_timeout(request: &ControlRequest) -> Duration {
    match request {
        ControlRequest::Sync { .. } => SYNC_IO_TIMEOUT,
        _ => IO_TIMEOUT,
    }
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
    let _ = stream.set_read_timeout(Some(request_read_timeout(request)));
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
            socket_path_for_display_with_uid(None, Some("wayland-0"), 1042),
            std::env::temp_dir()
                .join("kylver-runtime-1042")
                .join("kylver-wayland-0.sock")
        );
        assert_eq!(
            socket_path_for_display_with_uid(Some(Path::new("")), None, 1042),
            std::env::temp_dir()
                .join("kylver-runtime-1042")
                .join("kylver.sock")
        );
        assert_eq!(
            socket_path_for_display_with_uid(Some(Path::new("   ")), Some("wayland-0"), 1042),
            std::env::temp_dir()
                .join("kylver-runtime-1042")
                .join("kylver-wayland-0.sock")
        );
        assert_eq!(
            socket_path_for_display(None, Some("wayland-0")),
            private_fallback_runtime_dir().join("kylver-wayland-0.sock")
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
                    vrr: Some(VrrMode::FullscreenOnly),
                    tearing: Some(TearingPolicy::Fullscreen),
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
            ControlRequest::Input {
                command: InputCommand::Status,
            },
            ControlRequest::Input {
                command: InputCommand::Devices,
            },
            ControlRequest::Input {
                command: InputCommand::Reload,
            },
            ControlRequest::Input {
                command: InputCommand::LayoutGet,
            },
            ControlRequest::Input {
                command: InputCommand::LayoutNext,
            },
            ControlRequest::Input {
                command: InputCommand::LayoutPrev,
            },
            ControlRequest::Input {
                command: InputCommand::LayoutSet {
                    target: "de".to_owned(),
                },
            },
            ControlRequest::Input {
                command: InputCommand::KeyboardSet {
                    layout: Some("us,de,jp".to_owned()),
                    variant: Some(",nodeadkeys,".to_owned()),
                    model: Some("pc105".to_owned()),
                    options: Some("grp:win_space_toggle".to_owned()),
                    repeat_delay: Some(250),
                    repeat_rate: Some(40),
                },
            },
            ControlRequest::Input {
                command: InputCommand::TouchpadSet {
                    tap: Some(true),
                    tap_button_map: Some(TapButtonMap::Lmr),
                    natural_scroll: Some(true),
                    click_method: Some(ClickMethod::Clickfinger),
                    scroll_method: Some(ScrollMethod::TwoFinger),
                    dwt: Some(true),
                    accel_speed: Some(0.25),
                    accel_profile: Some(AccelProfile::Adaptive),
                    middle_emulation: Some(false),
                    left_handed: Some(false),
                    scroll_factor: Some(1.2),
                },
            },
            ControlRequest::Input {
                command: InputCommand::PointerSet {
                    accel_speed: Some(-0.2),
                    accel_profile: Some(AccelProfile::Flat),
                    natural_scroll: Some(false),
                    left_handed: Some(false),
                    middle_emulation: Some(true),
                    scroll_factor: Some(1.5),
                },
            },
            ControlRequest::Input {
                command: InputCommand::CursorSet {
                    theme: Some("Adwaita".to_owned()),
                    size: Some(32),
                },
            },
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
            workspace_count: 5,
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
                maximized: true,
                urgent: true,
                geometry: [12, 42, 1260, 1386],
                stashed: true,
                suspend_state: "wayland_suspended".to_owned(),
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
                ghost_app_ids: vec!["org.gimp.GIMP".to_owned()],
                selected_ghost_app_id: None,
                scroll_x: -48.0,
                scroll_y: 120.0,
                stashed_window_count: 2,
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
            input: InputSnapshot {
                keyboard: KeyboardLayoutSnapshot {
                    active_index: 1,
                    active_name: "German".to_owned(),
                    active_short_code: "DE".to_owned(),
                    layouts: vec![
                        XkbLayoutEntry {
                            index: 0,
                            code: "us".to_owned(),
                            variant: String::new(),
                            name: "English (US)".to_owned(),
                            short_code: "US".to_owned(),
                        },
                        XkbLayoutEntry {
                            index: 1,
                            code: "de".to_owned(),
                            variant: "nodeadkeys".to_owned(),
                            name: "German".to_owned(),
                            short_code: "DE".to_owned(),
                        },
                    ],
                    model: "pc105".to_owned(),
                    options: "grp:win_space_toggle".to_owned(),
                    repeat_delay: 250,
                    repeat_rate: 35,
                },
                cursor: CursorSnapshot {
                    theme: "Adwaita".to_owned(),
                    size: 24,
                },
                devices: vec![InputDeviceSummary {
                    sysname: "event3".to_owned(),
                    name: "Logitech MX Master 3S".to_owned(),
                    kind: "pointer".to_owned(),
                    vendor_id: 0x046d,
                    product_id: 0x4082,
                    tap_supported: false,
                    natural_scroll_supported: true,
                    mapped_output: Some("DP-1".to_owned()),
                }],
            },
            keyboard_locks: KeyboardLockState {
                caps_lock: true,
                num_lock: false,
            },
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
        // / lock / dpms / input fields must deserialize cleanly with backwards-compatible defaults.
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
        assert_eq!(legacy.workspace_count, 5);
        assert!(legacy.shell_connected);
        assert_eq!(legacy.night_light, None);
        assert_eq!(legacy.shell_ownership_mode, None);
        assert_eq!(legacy.shell_supervisor_state, None);
        assert_eq!(legacy.shell_restart_count, None);
        assert_eq!(legacy.xwayland_restart_count, None);
        assert!(!legacy.locked);
        assert!(legacy.dpms_on);
        assert_eq!(legacy.input, InputSnapshot::default());
        assert_eq!(legacy.input.keyboard.repeat_delay, DEFAULT_REPEAT_DELAY_MS);
        assert_eq!(legacy.input.keyboard.repeat_rate, DEFAULT_REPEAT_RATE);
        assert_eq!(legacy.input.cursor.size, DEFAULT_CURSOR_SIZE);
        assert!(legacy.input.devices.is_empty());
        assert_eq!(legacy.outputs.len(), 1);
        assert!(legacy.outputs[0].enabled);
        assert_eq!(legacy.outputs[0].serial, "");
        assert_eq!(legacy.outputs[0].active_workspace, 0);
        assert!(!legacy.outputs[0].gamma_controlled);
        assert_eq!(legacy.outputs[0].vrr, VrrMode::Off);
        assert!(!legacy.outputs[0].vrr_capable);
        assert!(!legacy.outputs[0].vrr_active);
        assert_eq!(legacy.outputs[0].tearing, TearingPolicy::Off);
        assert!(!legacy.outputs[0].async_flip_capable);

        let with_ws_count = CompositorSnapshot {
            workspace_count: 8,
            ..CompositorSnapshot::default()
        };
        let encoded_ws =
            serde_json::to_string(&with_ws_count).expect("serialize snapshot with workspace_count");
        let decoded_ws: CompositorSnapshot =
            serde_json::from_str(&encoded_ws).expect("deserialize snapshot with workspace_count");
        assert_eq!(decoded_ws.workspace_count, 8);
    }

    #[test]
    fn vrr_mode_serde_and_parse_round_trip() {
        for (mode, expected_json) in [
            (VrrMode::Off, "\"off\""),
            (VrrMode::FullscreenOnly, "\"fullscreen_only\""),
            (VrrMode::On, "\"on\""),
        ] {
            let encoded = serde_json::to_string(&mode).expect("serialize VrrMode");
            assert_eq!(encoded, expected_json);
            let decoded: VrrMode = serde_json::from_str(&encoded).expect("deserialize VrrMode");
            assert_eq!(decoded, mode);
            assert_eq!(VrrMode::parse(mode.as_str()), Some(mode));
            assert_eq!(mode.to_string(), mode.as_str());
        }
        assert_eq!(
            VrrMode::parse("fullscreen-only"),
            Some(VrrMode::FullscreenOnly)
        );
        assert_eq!(VrrMode::parse("fullscreen"), Some(VrrMode::FullscreenOnly));
        assert_eq!(VrrMode::parse("always"), Some(VrrMode::On));
        assert_eq!(VrrMode::parse("invalid"), None);

        // Legacy MonitorCommand::Set payload omitting `vrr` and `tearing` must deserialize with None.
        let legacy_set: ControlRequest = serde_json::from_str(
            r#"{"cmd":"monitor","command":{"op":"set","name":"DP-1","width":2560,"height":1440}}"#,
        )
        .expect("deserialize legacy MonitorCommand::Set");
        assert_eq!(
            legacy_set,
            ControlRequest::Monitor {
                command: MonitorCommand::Set {
                    name: "DP-1".to_owned(),
                    width: Some(2560),
                    height: Some(1440),
                    refresh_mhz: None,
                    scale_120: None,
                    transform: None,
                    x: None,
                    y: None,
                    mirror_of: None,
                    enabled: None,
                    vrr: None,
                    tearing: None,
                },
            }
        );

        // TearingPolicy string parsing and serde round-trip.
        for (raw, expected) in [
            ("off", TearingPolicy::Off),
            ("fullscreen", TearingPolicy::Fullscreen),
            ("always", TearingPolicy::Always),
        ] {
            assert_eq!(
                raw.parse::<TearingPolicy>().expect("parse tearing"),
                expected
            );
            assert_eq!(expected.as_str(), raw);
            let encoded = serde_json::to_string(&expected).expect("encode tearing");
            assert_eq!(encoded, format!("\"{raw}\""));
            let decoded: TearingPolicy = serde_json::from_str(&encoded).expect("decode tearing");
            assert_eq!(decoded, expected);
        }
        assert!("invalid".parse::<TearingPolicy>().is_err());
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

        // Legacy OverviewSnapshot JSON without filter_query, total_window_count, or v2 fields must deserialize cleanly.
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
                ghost_app_ids: Vec::new(),
                selected_ghost_app_id: None,
                scroll_x: 0.0,
                scroll_y: 0.0,
                stashed_window_count: 0,
            }
        );

        // New OverviewAction variants & StashWindow/UnstashWindow round-trip cleanly.
        for req in [
            ControlRequest::Overview {
                action: OverviewAction::ConfirmPull,
            },
            ControlRequest::Overview {
                action: OverviewAction::MoveSelection {
                    direction: Direction::Down,
                },
            },
            ControlRequest::Overview {
                action: OverviewAction::JumpSection { delta: -1 },
            },
            ControlRequest::Overview {
                action: OverviewAction::Scroll { delta_y: 120.5 },
            },
            ControlRequest::StashWindow { id: None },
            ControlRequest::StashWindow { id: Some(42) },
            ControlRequest::UnstashWindow { id: None },
            ControlRequest::UnstashWindow { id: Some(42) },
        ] {
            let encoded = serde_json::to_string(&req).expect("serialize v2 request");
            let decoded: ControlRequest =
                serde_json::from_str(&encoded).expect("deserialize v2 request");
            assert_eq!(decoded, req);
        }

        // AppCatalogWireEntry round-trip & partial-JSON defaults.
        let wire_entry = AppCatalogWireEntry {
            desktop_id: "org.gimp.GIMP".to_owned(),
            name: "GIMP".to_owned(),
            generic_name: "Image Editor".to_owned(),
            app_id: "gimp".to_owned(),
            keywords: vec!["photo".to_owned(), "draw".to_owned()],
            exec_basename: "gimp".to_owned(),
            icon_name: "gimp".to_owned(),
            icon_path: Some("/usr/share/icons/hicolor/128x128/apps/gimp.png".to_owned()),
            pinned: true,
            recent_rank: 5,
            exec_argv: vec!["gimp".to_owned(), "--new-instance".to_owned()],
            terminal: false,
        };
        let encoded_entry = serde_json::to_string(&wire_entry).expect("serialize wire entry");
        let decoded_entry: AppCatalogWireEntry =
            serde_json::from_str(&encoded_entry).expect("deserialize wire entry");
        assert_eq!(decoded_entry, wire_entry);

        let partial_entry: AppCatalogWireEntry =
            serde_json::from_str(r#"{"desktop_id":"foot","name":"Foot"}"#)
                .expect("partial wire entry defaults");
        assert_eq!(partial_entry.desktop_id, "foot");
        assert_eq!(partial_entry.name, "Foot");
        assert!(partial_entry.keywords.is_empty());
        assert!(partial_entry.exec_argv.is_empty());
        assert_eq!(partial_entry.icon_path, None);
        assert!(!partial_entry.pinned);
        assert_eq!(partial_entry.recent_rank, 0);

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
        let nested_dir = temp.path().join("nested");
        let sock_path = nested_dir.join("kylver-test.sock");

        // Plant a stale Unix socket (listener bound then dropped) and ensure bind_listener replaces it.
        fs::create_dir_all(&nested_dir).expect("create parent");
        {
            let _stale = UnixListener::bind(&sock_path).expect("bind stale socket");
        }
        assert!(
            fs::symlink_metadata(&sock_path)
                .expect("stale socket metadata")
                .file_type()
                .is_socket()
        );

        let listener = bind_listener(&sock_path).expect("bind after stale cleanup");
        let sock_mode = fs::symlink_metadata(&sock_path)
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(sock_mode, 0o600, "bound IPC socket must be mode 0600");

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let uid = verify_peer_uid(&stream).expect("same-UID peer must pass SO_PEERCRED");
            assert_eq!(uid, rustix::process::geteuid().as_raw());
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
    fn bind_listener_enforces_0700_new_parent_and_0600_socket_modes() {
        let temp = tempfile::tempdir().expect("create tempdir");
        let new_parent = temp.path().join("fresh-runtime");
        let sock_path = new_parent.join("kylver.sock");

        let _listener = bind_listener(&sock_path).expect("bind in newly created dir");
        let dir_mode = fs::symlink_metadata(&new_parent)
            .expect("parent metadata")
            .permissions()
            .mode()
            & 0o777;
        let sock_mode = fs::symlink_metadata(&sock_path)
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            dir_mode, 0o700,
            "newly created parent dir must be mode 0700"
        );
        assert_eq!(sock_mode, 0o600, "bound socket must be mode 0600");

        // Also test binding inside a pre-existing 0755 directory (exercises 0700 staging dir + rename path).
        let shared_dir = temp.path().join("shared-dir");
        fs::create_dir(&shared_dir).expect("create shared dir");
        fs::set_permissions(&shared_dir, fs::Permissions::from_mode(0o755))
            .expect("chmod 0755 shared dir");
        let shared_sock = shared_dir.join("kylver-shared.sock");
        let shared_listener = bind_listener(&shared_sock).expect("bind in 0755 dir");
        let shared_mode = fs::symlink_metadata(&shared_sock)
            .expect("shared socket metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            shared_mode, 0o600,
            "renamed staged socket must be mode 0600"
        );
        // Ensure the temporary 0700 staging directory was removed cleanly after rename.
        let entries: Vec<_> = fs::read_dir(&shared_dir)
            .expect("read shared dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            entries,
            vec![std::ffi::OsString::from("kylver-shared.sock")]
        );
        // Ensure connections to the renamed socket still reach the bound listener.
        let _client = UnixStream::connect(&shared_sock).expect("connect to staged socket");
        let (accepted, _) = shared_listener.accept().expect("accept staged connection");
        assert_eq!(
            verify_peer_uid(&accepted).expect("staged peercred"),
            rustix::process::geteuid().as_raw()
        );
    }

    #[test]
    fn bind_listener_refuses_regular_file_and_symlinks() {
        let temp = tempfile::tempdir().expect("create tempdir");

        // Regular file at socket path must NOT be unlinked or overwritten.
        let regular_path = temp.path().join("regular.sock");
        fs::write(&regular_path, b"do-not-delete").expect("write regular file");
        assert!(matches!(
            bind_listener(&regular_path),
            Err(IpcError::Bind { source, .. }) if source.kind() == std::io::ErrorKind::InvalidInput
        ));
        assert_eq!(
            fs::read(&regular_path).expect("regular file intact"),
            b"do-not-delete"
        );

        // Symlink at socket path (even dangling) must be refused.
        let symlink_path = temp.path().join("link.sock");
        std::os::unix::fs::symlink(temp.path().join("nonexistent-target"), &symlink_path)
            .expect("create dangling symlink");
        assert!(matches!(
            bind_listener(&symlink_path),
            Err(IpcError::Bind { source, .. }) if source.kind() == std::io::ErrorKind::InvalidInput
        ));
        assert!(
            fs::symlink_metadata(&symlink_path)
                .expect("symlink intact")
                .file_type()
                .is_symlink()
        );

        // Symlink as parent directory must be refused.
        let real_dir = temp.path().join("real-dir");
        fs::create_dir(&real_dir).expect("create real dir");
        let parent_link = temp.path().join("link-dir");
        std::os::unix::fs::symlink(&real_dir, &parent_link).expect("create parent symlink");
        let under_link = parent_link.join("kylver.sock");
        assert!(matches!(
            bind_listener(&under_link),
            Err(IpcError::Bind { source, .. }) if source.kind() == std::io::ErrorKind::InvalidInput
        ));
    }

    #[test]
    fn verify_peer_uid_accepts_same_uid_and_rejects_mismatch() {
        let (client, server) = UnixStream::pair().expect("unix stream pair");
        let my_uid = rustix::process::geteuid().as_raw();
        assert_eq!(verify_peer_uid(&server).expect("server peercred"), my_uid);
        assert_eq!(verify_peer_uid(&client).expect("client peercred"), my_uid);

        let mismatch_uid = my_uid.wrapping_add(1);
        assert!(matches!(
            check_peer_uid(mismatch_uid, my_uid),
            Err(IpcError::UnauthorizedPeer {
                peer_uid,
                expected_uid,
            }) if peer_uid == mismatch_uid && expected_uid == my_uid
        ));
    }

    #[test]
    fn legacy_window_summary_json_defaults_maximized_and_urgent_to_false() {
        let legacy: WindowSummary = serde_json::from_str(
            r#"{"id":7,"app_id":"foot","title":"sh","workspace_id":1,"focused":true,"floating":false,"fullscreen":false,"geometry":[0,0,800,600]}"#,
        )
        .expect("deserialize legacy WindowSummary");
        assert!(!legacy.maximized);
        assert!(!legacy.urgent);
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

    #[test]
    fn compositor_snapshot_keyboard_locks_defaults_and_round_trips() {
        let legacy: CompositorSnapshot =
            serde_json::from_str(r#"{"wayland_display":"wayland-1","active_workspace":1}"#)
                .expect("legacy CompositorSnapshot without keyboard_locks");
        assert_eq!(legacy.keyboard_locks, KeyboardLockState::default());
        assert!(!legacy.keyboard_locks.caps_lock);
        assert!(!legacy.keyboard_locks.num_lock);

        let snap = CompositorSnapshot {
            wayland_display: "wayland-1".to_owned(),
            keyboard_locks: KeyboardLockState {
                caps_lock: true,
                num_lock: false,
            },
            ..CompositorSnapshot::default()
        };
        let encoded = serde_json::to_string(&snap).expect("serialize snapshot");
        let decoded: CompositorSnapshot =
            serde_json::from_str(&encoded).expect("deserialize snapshot");
        assert_eq!(decoded.keyboard_locks, snap.keyboard_locks);
        assert!(decoded.keyboard_locks.caps_lock);
        assert!(!decoded.keyboard_locks.num_lock);
    }

    #[test]
    fn sync_mode_tone_and_state_wire_strings_round_trip() {
        let modes = [
            (SyncTargetMode::Auto, "auto"),
            (SyncTargetMode::Enabled, "enabled"),
            (SyncTargetMode::Disabled, "disabled"),
        ];
        assert_eq!(SyncTargetMode::default(), SyncTargetMode::Auto);
        for (mode, expected) in modes {
            assert_eq!(mode.as_str(), expected);
            assert_eq!(mode.to_string(), expected);
            let encoded = serde_json::to_string(&mode).expect("serialize SyncTargetMode");
            assert_eq!(encoded, format!(r#""{expected}""#));
            let decoded: SyncTargetMode =
                serde_json::from_str(&encoded).expect("deserialize SyncTargetMode");
            assert_eq!(decoded, mode);
        }

        let tones = [
            (SyncToneOverride::Inherit, "inherit", None),
            (
                SyncToneOverride::Default,
                "default",
                Some(ThemeTone::Default),
            ),
            (SyncToneOverride::Darker, "darker", Some(ThemeTone::Darker)),
            (
                SyncToneOverride::Lighter,
                "lighter",
                Some(ThemeTone::Lighter),
            ),
            (
                SyncToneOverride::Contrast,
                "contrast",
                Some(ThemeTone::Contrast),
            ),
        ];
        assert_eq!(SyncToneOverride::default(), SyncToneOverride::Inherit);
        for (override_val, expected, expected_tone) in tones {
            assert_eq!(override_val.as_str(), expected);
            assert_eq!(override_val.to_string(), expected);
            assert_eq!(override_val.as_tone(), expected_tone);
            assert_eq!(SyncToneOverride::from_option(expected_tone), override_val);
            assert_eq!(SyncToneOverride::from(expected_tone), override_val);
            if let Some(tone) = expected_tone {
                assert_eq!(SyncToneOverride::from(tone), override_val);
            }
            let encoded = serde_json::to_string(&override_val).expect("serialize SyncToneOverride");
            assert_eq!(encoded, format!(r#""{expected}""#));
            let decoded: SyncToneOverride =
                serde_json::from_str(&encoded).expect("deserialize SyncToneOverride");
            assert_eq!(decoded, override_val);
        }
        assert!(serde_json::from_str::<SyncToneOverride>(r#""neon""#).is_err());

        let states = [
            (SyncTargetState::Ok, "ok"),
            (SyncTargetState::Skipped, "skipped"),
            (SyncTargetState::Conflict, "conflict"),
            (SyncTargetState::Error, "error"),
            (SyncTargetState::NotDetected, "not-detected"),
            (SyncTargetState::Disabled, "disabled"),
            (SyncTargetState::NeverRun, "never-run"),
        ];
        assert_eq!(SyncTargetState::default(), SyncTargetState::NeverRun);
        for (state, expected) in states {
            assert_eq!(state.as_str(), expected);
            assert_eq!(state.to_string(), expected);
            let encoded = serde_json::to_string(&state).expect("serialize SyncTargetState");
            assert_eq!(encoded, format!(r#""{expected}""#));
            let decoded: SyncTargetState =
                serde_json::from_str(&encoded).expect("deserialize SyncTargetState");
            assert_eq!(decoded, state);
        }
    }

    #[test]
    fn sync_command_and_control_request_serde_round_trip() {
        let commands = vec![
            SyncCommand::List,
            SyncCommand::Status,
            SyncCommand::Preview { target: None },
            SyncCommand::Preview {
                target: Some("kylver.kitty".to_owned()),
            },
            SyncCommand::Run {
                target: None,
                force: false,
            },
            SyncCommand::Run {
                target: Some("kylver.gtk".to_owned()),
                force: true,
            },
            SyncCommand::SetMode {
                target: "kylver.kitty".to_owned(),
                mode: SyncTargetMode::Auto,
            },
            SyncCommand::SetMode {
                target: "kylver.zed".to_owned(),
                mode: SyncTargetMode::Disabled,
            },
            SyncCommand::SetMode {
                target: "kylver.ghostty".to_owned(),
                mode: SyncTargetMode::Enabled,
            },
            SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Default,
            },
            SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Darker,
            },
            SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Lighter,
            },
            SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Contrast,
            },
            SyncCommand::SetTone {
                target: Some("kylver.kitty".to_owned()),
                tone: SyncToneOverride::Inherit,
            },
            SyncCommand::SetSetting {
                target: "kylver.kitty".to_owned(),
                key: "sync_font".to_owned(),
                value: json!(true),
            },
            SyncCommand::SetSetting {
                target: "kylver.kitty".to_owned(),
                key: "opacity_override".to_owned(),
                value: json!(0.85),
            },
            SyncCommand::SetSetting {
                target: "kylver.kitty".to_owned(),
                key: "palette_style".to_owned(),
                value: json!("muted"),
            },
            SyncCommand::SetSetting {
                target: "kylver.zed".to_owned(),
                key: "extra_keys".to_owned(),
                value: json!(["a", "b"]),
            },
            SyncCommand::SetSetting {
                target: "kylver.zed".to_owned(),
                key: "overrides".to_owned(),
                value: json!({ "nested": 42 }),
            },
            SyncCommand::ResetSettings {
                target: "kylver.kitty".to_owned(),
            },
            SyncCommand::Revert {
                target: "kylver.kitty".to_owned(),
            },
            SyncCommand::Reload,
        ];

        for command in commands {
            assert!(
                command.validate().is_ok(),
                "valid SyncCommand must pass validate(): {command:?}"
            );
            let cmd_json = serde_json::to_string(&command).expect("serialize SyncCommand");
            let decoded_cmd: SyncCommand =
                serde_json::from_str(&cmd_json).expect("deserialize SyncCommand");
            assert_eq!(decoded_cmd, command);

            let req = ControlRequest::Sync { command };
            let req_json = serde_json::to_string(&req).expect("serialize ControlRequest::Sync");
            let decoded_req: ControlRequest =
                serde_json::from_str(&req_json).expect("deserialize ControlRequest::Sync");
            assert_eq!(decoded_req, req);
        }

        // Verify `SyncCommand::validate` rejects global `"inherit"` tone while allowing per-target `"inherit"`.
        let invalid_global_inherit = SyncCommand::SetTone {
            target: None,
            tone: SyncToneOverride::Inherit,
        };
        assert!(
            invalid_global_inherit.validate().is_err(),
            "global SetTone with Inherit must fail validate()"
        );
        let valid_target_inherit = SyncCommand::SetTone {
            target: Some("kylver.kitty".to_owned()),
            tone: SyncToneOverride::Inherit,
        };
        assert!(
            valid_target_inherit.validate().is_ok(),
            "per-target SetTone with Inherit must pass validate()"
        );

        // Verify exact wire format and optional/default field behavior.
        assert_eq!(
            serde_json::to_string(&ControlRequest::Sync {
                command: SyncCommand::List,
            })
            .expect("serialize sync list"),
            r#"{"cmd":"sync","command":{"op":"list"}}"#
        );
        assert_eq!(
            serde_json::to_string(&ControlRequest::Sync {
                command: SyncCommand::Preview { target: None },
            })
            .expect("serialize sync preview"),
            r#"{"cmd":"sync","command":{"op":"preview"}}"#
        );
        assert_eq!(
            serde_json::to_string(&ControlRequest::Sync {
                command: SyncCommand::SetTone {
                    target: None,
                    tone: SyncToneOverride::Contrast,
                },
            })
            .expect("serialize global set-tone"),
            r#"{"cmd":"sync","command":{"op":"set-tone","tone":"contrast"}}"#
        );
        assert_eq!(
            serde_json::to_string(&ControlRequest::Sync {
                command: SyncCommand::SetTone {
                    target: Some("kylver.kitty".to_owned()),
                    tone: SyncToneOverride::Inherit,
                },
            })
            .expect("serialize per-target inherit set-tone"),
            r#"{"cmd":"sync","command":{"op":"set-tone","target":"kylver.kitty","tone":"inherit"}}"#
        );
        assert_eq!(
            serde_json::from_str::<ControlRequest>(r#"{"cmd":"sync","command":{"op":"run"}}"#)
                .expect("deserialize sync run with omitted defaults"),
            ControlRequest::Sync {
                command: SyncCommand::Run {
                    target: None,
                    force: false,
                },
            }
        );
    }

    #[test]
    fn sync_response_dtos_serde_round_trip() {
        let status_snapshot = SyncStatusSnapshot {
            enabled: true,
            auto_sync_on_change: true,
            global_tone: ThemeTone::Darker,
            last_context_hash: Some("sha256:abcdef0123456789".to_owned()),
            targets: vec![
                SyncTargetSummary {
                    id: "kylver.kitty".to_owned(),
                    name: "Kitty Terminal".to_owned(),
                    category: "terminal".to_owned(),
                    source: "bundled".to_owned(),
                    mode: SyncTargetMode::Auto,
                    tone_override: Some(ThemeTone::Contrast),
                    effective_tone: ThemeTone::Contrast,
                    detected: true,
                    active: true,
                    status: SyncTargetState::Ok,
                    last_run_unix: Some(1_797_200_000),
                    last_error: None,
                    conflict_paths: Vec::new(),
                    owned_file_count: 2,
                },
                SyncTargetSummary {
                    id: "kylver.zed".to_owned(),
                    name: "Zed Editor".to_owned(),
                    category: "editor".to_owned(),
                    source: "user".to_owned(),
                    mode: SyncTargetMode::Enabled,
                    tone_override: None,
                    effective_tone: ThemeTone::Darker,
                    detected: true,
                    active: true,
                    status: SyncTargetState::Conflict,
                    last_run_unix: Some(1_797_200_050),
                    last_error: Some("manual edit detected".to_owned()),
                    conflict_paths: vec!["/home/user/.config/zed/settings.json".to_owned()],
                    owned_file_count: 1,
                },
            ],
        };

        let status_json =
            serde_json::to_string(&status_snapshot).expect("serialize SyncStatusSnapshot");
        let parsed_status: SyncStatusSnapshot =
            serde_json::from_str(&status_json).expect("deserialize SyncStatusSnapshot");
        assert_eq!(parsed_status, status_snapshot);
        assert!(
            !serde_json::to_string(&status_snapshot.targets[0])
                .expect("serialize first target")
                .contains("\"last_error\""),
            "None last_error must be omitted from JSON"
        );
        assert!(
            !serde_json::to_string(&status_snapshot.targets[1])
                .expect("serialize second target")
                .contains("\"tone_override\""),
            "None tone_override must be omitted from JSON"
        );

        let empty_status: SyncStatusSnapshot =
            serde_json::from_str("{}").expect("empty SyncStatusSnapshot defaults cleanly");
        assert_eq!(empty_status, SyncStatusSnapshot::default());

        let preview_report = SyncPreviewReport {
            global_tone: ThemeTone::Lighter,
            targets: vec![
                SyncTargetPreview {
                    target_id: "kylver.kitty".to_owned(),
                    detected: true,
                    active: true,
                    effective_tone: ThemeTone::Lighter,
                    files: vec![SyncFileDiff {
                        path: "/home/user/.config/kitty/kylver-theme.conf".to_owned(),
                        op_kind: "write".to_owned(),
                        changed: true,
                        conflict: false,
                        unified_diff: "--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n".to_owned(),
                    }],
                    gsettings: Vec::new(),
                    reloads: vec!["signal:kitty:USR1".to_owned()],
                    error: None,
                },
                SyncTargetPreview {
                    target_id: "kylver.gtk".to_owned(),
                    detected: true,
                    active: true,
                    effective_tone: ThemeTone::Contrast,
                    files: Vec::new(),
                    gsettings: vec![
                        "org.gnome.desktop.interface color-scheme=prefer-dark".to_owned(),
                    ],
                    reloads: Vec::new(),
                    error: Some("sandbox validation failed".to_owned()),
                },
            ],
        };

        let preview_json =
            serde_json::to_string(&preview_report).expect("serialize SyncPreviewReport");
        let parsed_preview: SyncPreviewReport =
            serde_json::from_str(&preview_json).expect("deserialize SyncPreviewReport");
        assert_eq!(parsed_preview, preview_report);

        let run_report = SyncRunReport {
            targets: vec![
                SyncTargetRunOutcome {
                    target_id: "kylver.kitty".to_owned(),
                    status: SyncTargetState::Ok,
                    files_written: 1,
                    files_unchanged: 1,
                    gsettings_changed: 0,
                    reloads_fired: 1,
                    conflicts: Vec::new(),
                    error: None,
                },
                SyncTargetRunOutcome {
                    target_id: "kylver.zed".to_owned(),
                    status: SyncTargetState::Conflict,
                    files_written: 0,
                    files_unchanged: 0,
                    gsettings_changed: 0,
                    reloads_fired: 0,
                    conflicts: vec!["/home/user/.config/zed/settings.json".to_owned()],
                    error: None,
                },
            ],
        };

        let run_json = serde_json::to_string(&run_report).expect("serialize SyncRunReport");
        let parsed_run: SyncRunReport =
            serde_json::from_str(&run_json).expect("deserialize SyncRunReport");
        assert_eq!(parsed_run, run_report);

        // Verify wrapping DTOs inside ControlResponse::ok_data round-trips cleanly.
        let resp = ControlResponse::ok_data(
            "sync run complete",
            serde_json::to_value(&run_report).expect("run report to Value"),
        );
        let resp_json = serde_json::to_string(&resp).expect("serialize ControlResponse");
        let decoded_resp: ControlResponse =
            serde_json::from_str(&resp_json).expect("deserialize ControlResponse");
        assert_eq!(decoded_resp, resp);
        if let ControlResponse::Ok {
            data: Some(value), ..
        } = decoded_resp
        {
            let round_tripped: SyncRunReport =
                serde_json::from_value(value).expect("decode SyncRunReport from response data");
            assert_eq!(round_tripped, run_report);
        } else {
            panic!("expected ControlResponse::Ok with data");
        }
    }

    #[test]
    fn sync_requests_use_extended_client_read_timeout() {
        assert_eq!(request_read_timeout(&ControlRequest::Ping), IO_TIMEOUT);
        assert_eq!(request_read_timeout(&ControlRequest::Status), IO_TIMEOUT);
        assert_eq!(
            request_read_timeout(&ControlRequest::Sync {
                command: SyncCommand::Run {
                    target: None,
                    force: false,
                },
            }),
            SYNC_IO_TIMEOUT
        );
        assert_eq!(SYNC_IO_TIMEOUT, Duration::from_secs(15));
    }
}
