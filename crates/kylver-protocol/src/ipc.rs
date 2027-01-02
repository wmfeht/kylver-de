// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kylver_tokens::{
    AccelProfile, ClickMethod, DEFAULT_CURSOR_SIZE, DEFAULT_REPEAT_DELAY_MS, DEFAULT_REPEAT_RATE,
    GpuConfig, ScrollMethod, TapButtonMap, ThemeTone,
};
pub use kylver_tokens::{WallpaperFit, WallpaperMode, WorkspaceSwitchingMode};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod broker;
mod diagnostics;
mod gpu;
mod hdr;
mod listener;
mod rules;

pub use self::diagnostics::{
    DiagnosticCheck, DiagnosticCounts, DiagnosticReport, DiagnosticRequirement,
    DiagnosticRunOutcome, DiagnosticStatus, RedactionContext, sanitize_diagnostic_text,
};

pub use self::gpu::{
    GpuDeviceClass, GpuRole, GpuSummary, build_gpu_offload_env, pci_bus_id_to_dri_prime,
    resolve_discrete_gpu_offload_env, select_secondary_gpu,
};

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

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("failed to bind IPC socket at {path}: {source}")]
    Bind {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("kylver compositor is not reachable at {path}: {source}")]
    Connect {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("unauthorized IPC peer UID {peer_uid} (expected {expected_uid})")]
    UnauthorizedPeer { peer_uid: u32, expected_uid: u32 },
    #[error("invalid IPC frame: {reason}")]
    InvalidFrame { reason: &'static str },
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LauncherAction {
    Toggle,
    Show,
    Close,
    Refresh,
    Pin,
    Unpin,
}

impl LauncherAction {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarAction {
    Show,
    Hide,
    Toggle,
}

impl BarAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Show => "show",
            Self::Hide => "hide",
            Self::Toggle => "toggle",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CaptureTarget {
    #[default]
    FullScreen,
    Region {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    Window {
        id: u64,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureAudioMode {
    #[default]
    None,
    System,
    Mic,
    Both,
}

impl CaptureAudioMode {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureOverlayMode {
    #[default]
    Screenshot,
    Video,
}

impl CaptureOverlayMode {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum OverviewAction {
    Toggle,
    Open,
    Close {
        #[serde(default = "default_true")]
        confirm: bool,
    },
    ConfirmPull,
    MoveSelection {
        direction: Direction,
    },
    JumpSection {
        delta: i32,
    },
    Scroll {
        delta_y: f32,
    },
    SetFilter {
        #[serde(default)]
        query: String,
    },
    SetStashFilter {
        #[serde(default)]
        enabled: bool,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OverviewSnapshot {
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub workspace: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_window_id: Option<u64>,
    #[serde(default)]
    pub window_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub filter_query: String,
    #[serde(default)]
    pub total_window_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ghost_app_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_ghost_app_id: Option<String>,
    #[serde(default)]
    pub scroll_x: f32,
    #[serde(default)]
    pub scroll_y: f32,
    #[serde(default)]
    pub stashed_window_count: usize,
    #[serde(default)]
    pub stash_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum CaptureAction {
    Overlay {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<CaptureOverlayMode>,
    },
    Screenshot {
        #[serde(default)]
        target: CaptureTarget,
        #[serde(default)]
        include_cursor: bool,
        #[serde(default = "default_true")]
        copy_to_clipboard: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_path: Option<String>,
        #[serde(default)]
        annotate: bool,
    },
    RecordStart {
        #[serde(default)]
        target: CaptureTarget,
        #[serde(default = "default_true")]
        include_cursor: bool,
        #[serde(default)]
        audio: CaptureAudioMode,
        #[serde(default = "default_capture_fps")]
        fps: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_path: Option<String>,
    },
    RecordStop,
    RecordToggle {
        #[serde(default)]
        target: CaptureTarget,
        #[serde(default = "default_true")]
        include_cursor: bool,
        #[serde(default)]
        audio: CaptureAudioMode,
        #[serde(default = "default_capture_fps")]
        fps: u32,
    },
    Status,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureStatusSnapshot {
    #[serde(default)]
    pub recording: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<CaptureTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<[i32; 4]>,
    #[serde(default)]
    pub audio: CaptureAudioMode,
    #[serde(default)]
    pub fps: u32,
    #[serde(default)]
    pub include_cursor: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_unix_ms: Option<u64>,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub frames_written: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_screenshot_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recording_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CaptureEventPayload {
    ScreenshotSaved {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hdr_path: Option<String>,
        width: u32,
        height: u32,
        copied_to_clipboard: bool,
        #[serde(default)]
        annotate: bool,
    },
    RecordingStarted {
        path: String,
        region: [i32; 4],
        fps: u32,
        audio: CaptureAudioMode,
        encoder: String,
    },
    RecordingStopped {
        path: String,
        duration_ms: u64,
        frames: u64,
        width: u32,
        height: u32,
    },
    Error {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum ThemeCommand {
    Get,
    List,
    Reload,
    Set { name: String },
    Roundness { percent: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum DecorationCommand {
    Get,
    List,
    Set { id: String },
    Reload,
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VrrMode {
    #[default]
    Off,
    FullscreenOnly,
    On,
}

impl VrrMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::FullscreenOnly => "fullscreen_only",
            Self::On => "on",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::FullscreenOnly => "Fullscreen only",
            Self::On => "Always on",
        }
    }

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TearingPolicy {
    #[default]
    Off,
    Fullscreen,
    Always,
}

impl TearingPolicy {
    pub const ALL: [Self; 3] = [Self::Off, Self::Fullscreen, Self::Always];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Fullscreen => "fullscreen",
            Self::Always => "always",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Fullscreen => "Fullscreen",
            Self::Always => "Always",
        }
    }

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum MonitorCommand {
    List,
    Get {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    Set {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_mhz: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale_120: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transform: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mirror_of: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vrr: Option<VrrMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tearing: Option<TearingPolicy>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hdr: Option<bool>,
        #[serde(default)]
        confirm: bool,
        #[serde(default)]
        suppress_confirm_popover: bool,
    },
    Confirm {
        name: String,
    },
    Revert {
        name: String,
    },
    ApplyLayout {
        outputs: Vec<MonitorLayoutEntry>,
    },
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum NightLightCommand {
    Get,
    On,
    Off,
    Toggle,
    Set {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        temperature_k: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_minute: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_minute: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        latitude_deg: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        longitude_deg: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transition_mins: Option<u16>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LockAction {
    Lock,
    Status,
    Wake,
}

impl LockAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Status => "status",
            Self::Wake => "wake",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DpmsAction {
    On,
    Off,
    Toggle,
    Status,
}

impl DpmsAction {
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum InputCommand {
    Status,
    Devices,
    Reload,
    LayoutGet,
    LayoutNext,
    LayoutPrev,
    LayoutSet {
        target: String,
    },
    KeyboardSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        options: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repeat_delay: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repeat_rate: Option<i32>,
    },
    TouchpadSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tap: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tap_button_map: Option<TapButtonMap>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        natural_scroll: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        click_method: Option<ClickMethod>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_method: Option<ScrollMethod>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dwt: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accel_speed: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accel_profile: Option<AccelProfile>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        middle_emulation: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left_handed: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_factor: Option<f64>,
    },
    PointerSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accel_speed: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accel_profile: Option<AccelProfile>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        natural_scroll: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left_handed: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        middle_emulation: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_factor: Option<f64>,
    },
    CursorSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        theme: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u32>,
    },
    AppShortcutsList,
    AppShortcutRevoke {
        id: u64,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncTargetMode {
    #[default]
    Auto,
    Enabled,
    Disabled,
}

impl SyncTargetMode {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncToneOverride {
    #[default]
    Inherit,
    Default,
    Darker,
    Lighter,
    Contrast,
}

impl SyncToneOverride {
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum SyncCommand {
    List,
    Status,
    Preview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
    Run {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default)]
        force: bool,
    },
    SetMode {
        target: String,
        mode: SyncTargetMode,
    },
    SetTone {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        tone: SyncToneOverride,
    },
    SetSetting {
        target: String,
        key: String,
        value: serde_json::Value,
    },
    ResetSettings {
        target: String,
    },
    Revert {
        target: String,
        #[serde(default, skip_serializing_if = "SyncRevertMode::is_default")]
        mode: SyncRevertMode,
    },
    Reload,
}

impl SyncCommand {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncTargetState {
    Ok,
    Skipped,
    Conflict,
    Error,
    NotDetected,
    Disabled,
    #[default]
    NeverRun,
}

impl SyncTargetState {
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTargetSummary {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub mode: SyncTargetMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone_override: Option<ThemeTone>,
    #[serde(default)]
    pub effective_tone: ThemeTone,
    #[serde(default)]
    pub detected: bool,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub status: SyncTargetState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_unix: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub conflict_paths: Vec<String>,
    #[serde(default)]
    pub owned_file_count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusSnapshot {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_sync_on_change: bool,
    #[serde(default)]
    pub global_tone: ThemeTone,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_context_hash: Option<String>,
    #[serde(default)]
    pub targets: Vec<SyncTargetSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFileDiff {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub op_kind: String,
    #[serde(default)]
    pub changed: bool,
    #[serde(default)]
    pub conflict: bool,
    #[serde(default)]
    pub unified_diff: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTargetPreview {
    #[serde(default)]
    pub target_id: String,
    #[serde(default)]
    pub detected: bool,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub effective_tone: ThemeTone,
    #[serde(default)]
    pub files: Vec<SyncFileDiff>,
    #[serde(default)]
    pub gsettings: Vec<String>,
    #[serde(default)]
    pub reloads: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPreviewReport {
    #[serde(default)]
    pub global_tone: ThemeTone,
    #[serde(default)]
    pub targets: Vec<SyncTargetPreview>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTargetRunOutcome {
    #[serde(default)]
    pub target_id: String,
    #[serde(default)]
    pub status: SyncTargetState,
    #[serde(default)]
    pub files_written: usize,
    #[serde(default)]
    pub files_unchanged: usize,
    #[serde(default)]
    pub gsettings_changed: usize,
    #[serde(default)]
    pub reloads_fired: usize,
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRunReport {
    #[serde(default)]
    pub targets: Vec<SyncTargetRunOutcome>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
#[expect(
    clippy::large_enum_variant,
    reason = "preserves unboxed ControlRequest::Hdr { command: HdrCommand } wire/API shape specified in §4.4"
)]
pub enum ControlRequest {
    Ping,
    Status,
    SwitchWorkspace {
        id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    LayoutList,
    LayoutGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    LayoutSet {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    LayoutCycle {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    LayoutCommand {
        command: String,
        #[serde(default)]
        args: BTreeMap<String, serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    LayoutReload,
    Overview {
        action: OverviewAction,
    },
    WindowList,
    WindowFocus {
        id: u64,
    },
    WindowClose {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    WindowToggleFloat {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    MinimizeWindow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    RestoreWindow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    StashWindow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    UnstashWindow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    Launcher {
        action: LauncherAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item_id: Option<String>,
    },
    Bar {
        action: BarAction,
    },
    Theme {
        command: ThemeCommand,
    },
    Decoration {
        command: DecorationCommand,
    },
    Wallpaper {
        command: WallpaperCommand,
    },
    Monitor {
        command: MonitorCommand,
    },
    NightLight {
        command: NightLightCommand,
    },
    Lock {
        action: LockAction,
    },
    Dpms {
        action: DpmsAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    ShellList,
    ShellStatus,
    Layers,
    ShellShow {
        id: String,
    },
    ShellHide {
        id: String,
    },
    ShellToggle {
        id: String,
    },
    ShellDispatch {
        target: String,
        action: String,
        #[serde(default)]
        args: Vec<String>,
    },
    ShellReload,
    #[serde(rename = "shell-restart")]
    ShellRestart {
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        wait: bool,
    },
    Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<String>,
    },
    WorkflowReload,
    Capture {
        action: CaptureAction,
    },
    Input {
        command: InputCommand,
    },
    Sync {
        command: SyncCommand,
    },
    Diagnostics,
    Hdr {
        command: HdrCommand,
    },
    Rules {
        command: RuleCommand,
    },
    SetGpuConfig(GpuConfig),
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ControlResponse {
    Ok {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
    },
    Err {
        message: String,
    },
}

impl ControlResponse {
    #[must_use]
    pub fn ok(message: impl Into<String>) -> Self {
        Self::Ok {
            message: Some(message.into()),
            data: None,
        }
    }

    #[must_use]
    pub fn ok_data(message: impl Into<String>, data: serde_json::Value) -> Self {
        Self::Ok {
            message: Some(message.into()),
            data: Some(data),
        }
    }

    #[must_use]
    pub fn err(message: impl Into<String>) -> Self {
        Self::Err {
            message: message.into(),
        }
    }

    #[must_use]
    pub const fn is_ok(&self) -> bool {
        matches!(self, Self::Ok { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub id: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub layout_id: String,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub window_count: usize,
    #[serde(default, skip_serializing_if = "is_false")]
    pub active: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub urgent: bool,
}

const fn is_zero_u64(value: &u64) -> bool {
    *value == 0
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSummary {
    pub id: u64,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub title: String,
    pub workspace_id: u32,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub floating: bool,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub urgent: bool,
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
    #[serde(default)]
    pub stashed: bool,
    #[serde(default)]
    pub minimized: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suspend_state: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output_name: String,
    #[serde(default)]
    pub content_is_hdr: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_transfer: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_primaries: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_max_nits: Option<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hdr_override_source: String,
    #[serde(default)]
    pub has_hdr_override: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl WindowSummary {
    #[must_use]
    pub const fn is_hidden(&self) -> bool {
        self.stashed || self.minimized
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputModeSummary {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub refresh_mhz: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSummary {
    pub name: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub refresh_mhz: u32,
    #[serde(default = "default_scale_120")]
    pub scale_120: u32,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub transform: u8,
    #[serde(default)]
    pub physical_width_mm: u32,
    #[serde(default)]
    pub physical_height_mm: u32,
    #[serde(default)]
    pub internal: bool,
    #[serde(default)]
    pub make: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub serial: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_of: Option<String>,
    #[serde(default)]
    pub available_modes: Vec<OutputModeSummary>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub active_workspace: u32,
    #[serde(default)]
    pub active_layout: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_runtime: Option<String>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper_fit: Option<WallpaperFit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper_source: Option<String>,
    #[serde(default)]
    pub gamma_controlled: bool,
    #[serde(default)]
    pub vrr: VrrMode,
    #[serde(default)]
    pub vrr_capable: bool,
    #[serde(default)]
    pub vrr_active: bool,
    #[serde(default)]
    pub tearing: TearingPolicy,
    #[serde(default, skip_serializing_if = "is_false")]
    pub async_flip_capable: bool,
    #[serde(default)]
    pub hdr_capable: bool,
    #[serde(default)]
    pub hdr_enabled: bool,
    #[serde(default)]
    pub hdr_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_max_luminance_nits: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_max_fall_nits: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_min_luminance_10000th_nits: Option<u32>,
    #[serde(default)]
    pub effective_peak_nits: u32,
    #[serde(default)]
    pub output_bpc: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr_revert_remaining_secs: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive_zones: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable_bounds_logical: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_pci_slot: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub direct_scanout_hits: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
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
            layout_runtime: None,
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
            gpu_pci_slot: None,
            direct_scanout_hits: 0,
            fps: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NightLightSnapshot {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub mode: String,
    #[serde(default = "default_night_light_day_kelvin")]
    pub effective_kelvin: u32,
    #[serde(default = "default_night_light_night_kelvin")]
    pub target_night_kelvin: u32,
    #[serde(default)]
    pub hardware_ctm_active: bool,
    #[serde(default)]
    pub yielded_outputs: Vec<String>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelSummary {
    pub panel_id: String,
    pub role: String,
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    #[serde(default)]
    pub visible: bool,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerSurfaceSummary {
    pub id: u64,
    pub namespace: String,
    pub layer: String,
    pub output_name: String,
    pub mapped: bool,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub exclusive_zone: i32,
    pub keyboard_interactivity: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XkbLayoutEntry {
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub variant: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub short_code: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardLayoutSnapshot {
    #[serde(default)]
    pub active_index: u32,
    #[serde(default)]
    pub active_name: String,
    #[serde(default)]
    pub active_short_code: String,
    #[serde(default)]
    pub layouts: Vec<XkbLayoutEntry>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub options: String,
    #[serde(default = "default_repeat_delay")]
    pub repeat_delay: i32,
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDeviceSummary {
    #[serde(default)]
    pub sysname: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub vendor_id: u32,
    #[serde(default)]
    pub product_id: u32,
    #[serde(default)]
    pub tap_supported: bool,
    #[serde(default)]
    pub natural_scroll_supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped_output: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorSnapshot {
    #[serde(default)]
    pub theme: String,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardLockState {
    #[serde(default)]
    pub caps_lock: bool,
    #[serde(default)]
    pub num_lock: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSnapshot {
    #[serde(default)]
    pub keyboard: KeyboardLayoutSnapshot,
    #[serde(default)]
    pub cursor: CursorSnapshot,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppHotkeySource {
    XxHotkey,
    Portal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppHotkeySummary {
    pub id: u64,
    pub source: AppHotkeySource,
    pub app_id: String,
    #[serde(default)]
    pub shortcut_id: String,
    #[serde(default)]
    pub description: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SceneTarget {
    Window { window_id: u64 },
    Panel { panel_id: String },
    LayerSurface { namespace: String },
    Overview,
    Protected,
}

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
    #[serde(default)]
    pub wayland_display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xwayland_display: Option<String>,
    #[serde(default)]
    pub available_layouts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_window_id: Option<u64>,
    #[serde(default)]
    pub shell_connected: bool,
    #[serde(default)]
    pub theme_name: String,
    #[serde(default = "default_roundness_percent")]
    pub roundness_percent: u16,
    #[serde(default = "default_workspace_count")]
    pub workspace_count: u32,
    #[serde(default)]
    pub workspace_switching: WorkspaceSwitchingMode,
    #[serde(default)]
    pub wallpaper_mode: WallpaperMode,
    #[serde(default)]
    pub windows: Vec<WindowSummary>,
    #[serde(default)]
    pub outputs: Vec<OutputSummary>,
    #[serde(default)]
    pub panels: Vec<PanelSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layer_surfaces: Vec<LayerSurfaceSummary>,
    #[serde(default)]
    pub capture: CaptureStatusSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview: Option<OverviewSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub night_light: Option<NightLightSnapshot>,
    #[serde(default)]
    pub compositor_fps: u32,
    #[serde(default)]
    pub compositor_cpu_tenths: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_ownership_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_disable_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_supervisor_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_restart_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xwayland_restart_count: Option<u32>,
    #[serde(default)]
    pub locked: bool,
    #[serde(default = "default_true")]
    pub dpms_on: bool,
    #[serde(default)]
    pub input: InputSnapshot,
    #[serde(default)]
    pub keyboard_locks: KeyboardLockState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wayland_inhibitors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpus: Vec<GpuSummary>,
    #[serde(default, skip_serializing_if = "GpuConfig::is_default")]
    pub gpu_config: GpuConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_hotkeys: Vec<AppHotkeySummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppCatalogWireEntry {
    pub desktop_id: String,
    pub name: String,
    pub generic_name: String,
    pub app_id: String,
    pub keywords: Vec<String>,
    pub exec_basename: String,
    pub icon_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    pub pinned: bool,
    pub recent_rank: u32,
    pub exec_argv: Vec<String>,
    pub terminal: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivitySnapshot {
    pub active_media_pids: Vec<u32>,
    pub active_media_app_names: Vec<String>,
    pub dbus_service_pids: Vec<u32>,
}

impl ActivitySnapshot {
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
            layer_surfaces: Vec::new(),
            capture: CaptureStatusSnapshot::default(),
            overview: None,
            night_light: None,
            compositor_fps: 0,
            compositor_cpu_tenths: 0,
            shell_ownership_mode: None,
            shell_disable_reason: None,
            shell_supervisor_state: None,
            shell_restart_count: None,
            xwayland_restart_count: None,
            locked: false,
            dpms_on: true,
            input: InputSnapshot::default(),
            keyboard_locks: KeyboardLockState::default(),
            wayland_inhibitors: Vec::new(),
            gpus: Vec::new(),
            gpu_config: GpuConfig::default(),
            app_hotkeys: Vec::new(),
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

#[must_use]
pub fn private_fallback_runtime_dir_with_uid(uid: u32) -> PathBuf {
    std::env::temp_dir().join(format!("kylver-runtime-{uid}"))
}

#[must_use]
pub fn private_fallback_runtime_dir() -> PathBuf {
    private_fallback_runtime_dir_with_uid(rustix::process::geteuid().as_raw())
}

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

pub fn bind_listener(path: &Path) -> Result<UnixListener, IpcError> {
    listener::bind(path).map_err(|source| IpcError::Bind {
        path: path.to_path_buf(),
        source,
    })
}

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
        ControlRequest::Sync { .. }
        | ControlRequest::Diagnostics
        | ControlRequest::ShellRestart { wait: true } => SYNC_IO_TIMEOUT,
        ControlRequest::ShellDispatch { target, action, .. }
            if is_long_running_bluetooth_dispatch(target, action) =>
        {
            SYNC_IO_TIMEOUT
        }
        _ => IO_TIMEOUT,
    }
}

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

pub fn read_request(stream: &UnixStream) -> Result<ControlRequest, IpcError> {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let line = read_bounded_line(stream)?;
    Ok(serde_json::from_str(line.trim())?)
}

pub fn write_response(stream: &mut UnixStream, response: &ControlResponse) -> Result<(), IpcError> {
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut payload = serde_json::to_string(response)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    Ok(())
}

pub fn sd_notify_ready(status: &str) {
    let msg = format!("READY=1\nSTATUS={status}");
    sd_notify(&msg);
}

pub fn sd_notify_status(status: &str) {
    let msg = format_sd_notify_status(status);
    sd_notify(&msg);
}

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
