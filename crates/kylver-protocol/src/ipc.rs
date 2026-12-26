// SPDX-License-Identifier: MIT

//! JSON-line Unix domain socket control protocol shared between `kylver`, `kylver-shell`, and
//! `kylverctl`, plus zero-dependency systemd `sd_notify` readiness helpers.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kylver_tokens::{
    AccelProfile, ClickMethod, DEFAULT_CURSOR_SIZE, DEFAULT_REPEAT_DELAY_MS, DEFAULT_REPEAT_RATE,
    ScrollMethod, TapButtonMap, ThemeTone,
};
pub use kylver_tokens::{WallpaperFit, WallpaperMode, WorkspaceSwitchingMode};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod broker;
mod hdr;
mod listener;
mod rules;

pub use self::hdr::{
    CalibrationPatchEncoding, HdrCommand, HdrPopoverAction, HdrPopoverStateSnapshot,
    HdrPresetTarget, HdrRevertPendingSnapshot, HdrSaveScope,
};
pub use self::rules::{RuleCommand, WindowRuleSummary};

const DEFAULT_SOCKET_NAME: &str = "kylver.sock";
const SOCKET_ENV: &str = "KYLVER_SOCKET";
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const SYNC_IO_TIMEOUT: Duration = Duration::from_secs(15);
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
    SetStashFilter {
        #[serde(default)]
        enabled: bool,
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
    #[serde(default)]
    pub stash_only: bool,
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
        #[serde(default)]
        annotate: bool,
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
        /// Optional companion 16-bit ST 2084 PQ HDR PNG file path when `screenshot_mode = "both"`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hdr_path: Option<String>,
        /// Captured image width in pixels.
        width: u32,
        /// Captured image height in pixels.
        height: u32,
        /// Whether the PNG image was also copied to the Wayland clipboard.
        copied_to_clipboard: bool,
        #[serde(default)]
        annotate: bool,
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
    Get,
    List {
        #[serde(default)]
        all: bool,
    },
    Set {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
    },
    Mode {
        mode: String,
    },
    Next {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    Prev {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    Clear {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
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
        /// Optional binary HDR mode toggle (`Some(true)` enables HDR with 15s revert guard unless
        /// `confirm` is set).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hdr: Option<bool>,
        /// Skip the 15-second revert confirmation guard when enabling HDR (CLI `--confirm` or
        /// restoring already-confirmed settings).
        #[serde(default)]
        confirm: bool,
        /// Suppress opening `HdrPopoverSurface` on HDR enable (used by `kylver-settings` which
        /// renders its own confirmation banner).
        #[serde(default)]
        suppress_confirm_popover: bool,
    },
    /// Confirm a pending 15-second HDR display confirmation and persist `monitors.toml`.
    Confirm {
        /// Target connector name (e.g. `"DP-1"`).
        name: String,
    },
    /// Immediately revert a pending 15-second HDR display confirmation back to SDR.
    Revert {
        /// Target connector name (e.g. `"DP-1"`).
        name: String,
    },
    /// Atomically validate and apply multiple output configurations together.
    ApplyLayout { outputs: Vec<MonitorLayoutEntry> },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorLayoutEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_120: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vrr: Option<VrrMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tearing: Option<TearingPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<bool>,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub suppress_confirm_popover: bool,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncRevertMode {
    #[default]
    Safe,
    Force,
    Keep,
}

impl SyncRevertMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Force => "force",
            Self::Keep => "keep",
        }
    }

    const fn is_default(&self) -> bool {
        matches!(self, Self::Safe)
    }
}

impl fmt::Display for SyncRevertMode {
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
        #[serde(default, skip_serializing_if = "SyncRevertMode::is_default")]
        mode: SyncRevertMode,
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
#[expect(
    clippy::large_enum_variant,
    reason = "preserves unboxed ControlRequest::Hdr { command: HdrCommand } wire/API shape specified in §4.4"
)]
pub enum ControlRequest {
    /// Health check.
    Ping,
    /// Query a structured [`CompositorSnapshot`].
    Status,
    /// Switch focus to a 1-based workspace identifier (on `output` when provided).
    SwitchWorkspace {
        /// 1-based workspace ID.
        id: u32,
        /// Optional target output connector name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// List all registered layout plugin IDs.
    LayoutList,
    /// Query the active workspace's layout plugin ID (on `output` when provided).
    LayoutGet {
        /// Optional target output connector name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// Set a named layout plugin on the active workspace (on `output` when provided).
    LayoutSet {
        /// Layout plugin ID (e.g. `"master"`, `"dwindle"`, `"scroll"`, `"floating"`).
        id: String,
        /// Optional target output connector name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// Cycle the active workspace to the next registered layout (on `output` when provided).
    LayoutCycle {
        /// Optional target output connector name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// Dispatch a named layout command with optional JSON arguments to the active layout plugin.
    LayoutCommand {
        /// Command name understood by the active layout plugin (e.g. `"set_column_width"`).
        command: String,
        /// Optional key-value JSON arguments forwarded to the layout plugin.
        #[serde(default)]
        args: BTreeMap<String, serde_json::Value>,
        /// Optional target output connector name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// Rescan and reload `.luau` layout plugins from disk, preserving workspace state snapshots.
    LayoutReload,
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
    ShellRestart {
        /// When `true` (default), wait for spawn failure, replacement reconnect, or timeout.
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        wait: bool,
    },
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
    /// Query or mutate per-output/per-window HDR settings, rules, presets, and capture mode.
    Hdr {
        /// HDR operation to execute.
        command: HdrCommand,
    },
    /// Inspect, reload, or mutate unified `rules/*.toml` window rules.
    Rules {
        /// Rule operation to execute.
        command: RuleCommand,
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Active layout plugin ID on this workspace.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub layout_id: String,
    /// Number of windows currently placed on this workspace.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub window_count: usize,
    /// Whether this workspace is currently active.
    #[serde(default, skip_serializing_if = "is_false")]
    pub active: bool,
    /// Whether any window on this workspace is marked urgent.
    #[serde(default, skip_serializing_if = "is_false")]
    pub urgent: bool,
}

const fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

const fn is_false(value: &bool) -> bool {
    !*value
}

const fn is_true(value: &bool) -> bool {
    *value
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desired_bounds_logical: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_bounds_logical: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoration_insets: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_bounds_logical: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal_parent: Option<u64>,
    #[serde(default)]
    pub settling: bool,
    /// Whether this window currently resides in the hidden Window Stash.
    #[serde(default)]
    pub stashed: bool,
    /// Effective suspension state (`"active"`, `"stashed_exempt"`, `"wayland_suspended"`, or
    /// `"process_frozen"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suspend_state: String,
    /// Connector name of the primary output displaying this window.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output_name: String,
    /// Whether this window currently submits native HDR content.
    #[serde(default)]
    pub content_is_hdr: bool,
    /// Surface transfer function label (e.g. `"PQ"`, `"HLG"`, `"scRGB"`, `"sRGB"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_transfer: String,
    /// Surface primaries label (e.g. `"BT.2020"`, `"Display-P3"`, `"Rec.709"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_primaries: String,
    /// Surface-declared peak luminance in cd/m², when provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_max_nits: Option<u32>,
    /// Active HDR override source (`"output-default"`, `"saved-rule"`, or `"session-override"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hdr_override_source: String,
    /// Whether this window has a saved rule or live session HDR override active.
    #[serde(default)]
    pub has_hdr_override: bool,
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
    /// Active layout plugin ID on this output's active workspace.
    #[serde(default)]
    pub active_layout: String,
    /// Workspaces owned by this independent output.
    #[serde(default)]
    pub workspaces: Vec<WorkspaceSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper_fit: Option<WallpaperFit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper_source: Option<String>,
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
    /// Whether this output supports binary HDR scanout (EDID CTA-861 or `force_hdr_capable`).
    #[serde(default)]
    pub hdr_capable: bool,
    /// Whether binary HDR mode is enabled on this output.
    #[serde(default)]
    pub hdr_enabled: bool,
    /// Whether 10-bit ST 2084 PQ HDR scanout is actively running on this output.
    #[serde(default)]
    pub hdr_active: bool,
    /// EDID CTA-861 maximum display luminance in cd/m², if advertised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_max_luminance_nits: Option<u32>,
    /// EDID CTA-861 maximum frame-average luminance (`MaxFALL`) in cd/m², if advertised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_max_fall_nits: Option<u32>,
    /// EDID CTA-861 minimum display luminance in ten-thousandths of a nit (`0.0001 cd/m²`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_min_luminance_10000th_nits: Option<u32>,
    /// Effective calibrated peak luminance in cd/m² (`0` when unreported/SDR).
    #[serde(default)]
    pub effective_peak_nits: u32,
    /// Active output bit depth per channel (e.g. `8`, `10`, or `12`).
    #[serde(default)]
    pub output_bpc: u8,
    /// Remaining seconds on a pending compositor-authoritative HDR revert timer, if active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr_revert_remaining_secs: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive_zones: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable_bounds_logical: Option<[i32; 4]>,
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
            active_layout: String::new(),
            workspaces: Vec::new(),
            wallpaper: None,
            wallpaper_fit: None,
            wallpaper_source: None,
            gamma_controlled: false,
            vrr: VrrMode::Off,
            vrr_capable: false,
            vrr_active: false,
            tearing: TearingPolicy::Off,
            async_flip_capable: false,
            hdr_capable: false,
            hdr_enabled: false,
            hdr_active: false,
            edid_max_luminance_nits: None,
            edid_max_fall_nits: None,
            edid_min_luminance_10000th_nits: None,
            effective_peak_nits: 0,
            output_bpc: 0,
            hdr_revert_remaining_secs: None,
            exclusive_zones: None,
            usable_bounds_logical: None,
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeybindSummary {
    #[serde(default)]
    pub id: String,
    pub chord: String,
    #[serde(default)]
    pub default_chord: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub overridden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SceneTarget {
    Window { window_id: u64 },
    Panel { panel_id: String },
    Overview,
    Protected,
}

/// Live compositor state snapshot shared over `kylver_shell_v1.state_snapshot` and
/// `kylverctl status`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompositorSnapshot {
    #[serde(default)]
    pub structural_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard_owner: Option<SceneTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_target: Option<SceneTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_modal: Option<SceneTarget>,
    #[serde(default)]
    pub settling: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_outcome_strength: Option<crate::automation::OutcomeStrength>,
    /// Active Wayland display socket name (e.g. `"wayland-1"`).
    #[serde(default)]
    pub wayland_display: String,
    /// Active XWayland `DISPLAY` string (e.g. `":0"`), if XWayland is ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xwayland_display: Option<String>,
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
    /// Per-monitor workspace switching mode (`"independent"` or `"linked"`).
    #[serde(default)]
    pub workspace_switching: WorkspaceSwitchingMode,
    #[serde(default)]
    pub wallpaper_mode: WallpaperMode,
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
    /// Distinct labels of visible Wayland idle inhibitors, for the trusted shell only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wayland_inhibitors: Vec<String>,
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
            structural_revision: 0,
            keyboard_owner: None,
            pointer_target: None,
            blocking_modal: None,
            settling: false,
            max_outcome_strength: None,
            wayland_display: String::new(),
            xwayland_display: None,
            available_layouts: Vec::new(),
            focused_window_id: None,
            shell_connected: false,
            theme_name: String::new(),
            roundness_percent: 0,
            workspace_count: default_workspace_count(),
            workspace_switching: WorkspaceSwitchingMode::default(),
            wallpaper_mode: WallpaperMode::default(),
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
            wayland_inhibitors: Vec::new(),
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
    listener::bind(path).map_err(|source| IpcError::Bind {
        path: path.to_path_buf(),
        source,
    })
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

#[must_use]
pub fn is_long_running_bluetooth_dispatch(target: &str, action: &str) -> bool {
    target == "settings"
        && matches!(
            action,
            "bluetooth-pair"
                | "bluetooth-connect"
                | "bluetooth-remove"
                | "bluetooth-cancel-pairing"
        )
}

fn request_read_timeout(request: &ControlRequest) -> Duration {
    match request {
        ControlRequest::Sync { .. } | ControlRequest::ShellRestart { wait: true } => {
            SYNC_IO_TIMEOUT
        }
        ControlRequest::ShellDispatch { target, action, .. }
            if is_long_running_bluetooth_dispatch(target, action) =>
        {
            SYNC_IO_TIMEOUT
        }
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
mod tests;
