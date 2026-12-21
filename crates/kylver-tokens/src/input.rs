// SPDX-License-Identifier: MIT

//! Declarative `input.toml` schema, layered system/user loading, range clamping, wildcard device
//! matching, and atomic [`InputConfigStore`] persistence.

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::error::TokenError;
use crate::paths::{XdgEnv, kylver_data_file_candidates};

/// Immutable distribution-level input defaults file path.
pub const SYSTEM_INPUT_PATH: &str = "/usr/share/kylver/input.toml";

/// Minimum allowed keyboard repeat delay in milliseconds.
pub const MIN_REPEAT_DELAY_MS: i32 = 100;
/// Maximum allowed keyboard repeat delay in milliseconds.
pub const MAX_REPEAT_DELAY_MS: i32 = 2000;
/// Default keyboard repeat delay in milliseconds.
pub const DEFAULT_REPEAT_DELAY_MS: i32 = 250;

/// Minimum allowed keyboard repeat rate in characters per second (`0` disables repeat).
pub const MIN_REPEAT_RATE: i32 = 0;
/// Maximum allowed keyboard repeat rate in characters per second.
pub const MAX_REPEAT_RATE: i32 = 200;
/// Default keyboard repeat rate in characters per second.
pub const DEFAULT_REPEAT_RATE: i32 = 35;

/// Minimum allowed pointer/touchpad acceleration speed (`libinput` range).
pub const MIN_ACCEL_SPEED: f64 = -1.0;
/// Maximum allowed pointer/touchpad acceleration speed (`libinput` range).
pub const MAX_ACCEL_SPEED: f64 = 1.0;
/// Default pointer/touchpad acceleration speed.
pub const DEFAULT_ACCEL_SPEED: f64 = 0.0;

/// Minimum allowed scroll speed multiplier.
pub const MIN_SCROLL_FACTOR: f64 = 0.1;
/// Maximum allowed scroll speed multiplier.
pub const MAX_SCROLL_FACTOR: f64 = 10.0;
/// Default scroll speed multiplier.
pub const DEFAULT_SCROLL_FACTOR: f64 = 1.0;

/// Minimum allowed cursor logical size in pixels.
pub const MIN_CURSOR_SIZE: u32 = 16;
/// Maximum allowed cursor logical size in pixels.
pub const MAX_CURSOR_SIZE: u32 = 64;
/// Default cursor logical size in pixels when neither `input.toml` nor `$XCURSOR_SIZE` specifies
/// one.
pub const DEFAULT_CURSOR_SIZE: u32 = 24;

/// Default multi-finger swipe count for compositor workspace switching.
pub const DEFAULT_WORKSPACE_SWIPE_FINGERS: u32 = 3;
/// Default multi-finger swipe count for compositor overview toggling.
pub const DEFAULT_OVERVIEW_SWIPE_FINGERS: u32 = 4;

static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolves the per-user input override path using the provided [`XdgEnv`]
/// (`$XDG_CONFIG_HOME/kylver/input.toml` or `~/.config/kylver/input.toml`).
#[must_use]
pub fn user_input_path_with_env(env: &XdgEnv) -> Option<PathBuf> {
    env.kylver_config_dir().map(|dir| dir.join("input.toml"))
}

/// Resolves the per-user input override path from the current process environment
/// (`$XDG_CONFIG_HOME/kylver/input.toml` or `~/.config/kylver/input.toml`).
#[must_use]
pub fn user_input_path() -> Option<PathBuf> {
    user_input_path_with_env(&XdgEnv::from_env())
}

/// Touchpad multi-finger tap button mapping (`libinput` tap button map).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TapButtonMap {
    /// 1 finger = left, 2 fingers = right, 3 fingers = middle (default).
    #[default]
    Lrm,
    /// 1 finger = left, 2 fingers = middle, 3 fingers = right.
    Lmr,
}

impl TapButtonMap {
    /// Returns the canonical kebab-case TOML/wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lrm => "lrm",
            Self::Lmr => "lmr",
        }
    }

    /// Parses a tap button map string (`"lrm"` or `"lmr"`, case-insensitive).
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lrm" => Some(Self::Lrm),
            "lmr" => Some(Self::Lmr),
            _ => None,
        }
    }
}

impl fmt::Display for TapButtonMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TapButtonMap {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s)
            .ok_or_else(|| format!("invalid tap_button_map `{s}` (expected `lrm` or `lmr`)"))
    }
}

/// Touchpad physical click method (`libinput` click method).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClickMethod {
    /// Software button areas along the bottom edge of the clickpad.
    ButtonAreas,
    /// Multi-finger click detection (1 = left, 2 = right, 3 = middle).
    #[default]
    Clickfinger,
    /// Disable software click methods.
    None,
}

impl ClickMethod {
    /// Returns the canonical kebab-case TOML/wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ButtonAreas => "button-areas",
            Self::Clickfinger => "clickfinger",
            Self::None => "none",
        }
    }

    /// Parses a click method string (`"button-areas"`, `"clickfinger"`, or `"none"`).
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "button-areas" => Some(Self::ButtonAreas),
            "clickfinger" => Some(Self::Clickfinger),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

impl fmt::Display for ClickMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ClickMethod {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| {
            format!(
                "invalid click_method `{s}` (expected `button-areas`, `clickfinger`, or `none`)"
            )
        })
    }
}

/// Touchpad or pointer scroll trigger method (`libinput` scroll method).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScrollMethod {
    /// Two-finger touchpad scrolling (default).
    #[default]
    TwoFinger,
    /// Single-finger edge scrolling along the touchpad border.
    Edge,
    /// Hold a designated button and move the pointer to scroll.
    OnButtonDown,
    /// Disable virtual scrolling.
    NoScroll,
}

impl ScrollMethod {
    /// Returns the canonical kebab-case TOML/wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TwoFinger => "two-finger",
            Self::Edge => "edge",
            Self::OnButtonDown => "on-button-down",
            Self::NoScroll => "no-scroll",
        }
    }

    /// Parses a scroll method string (`"two-finger"`, `"edge"`, `"on-button-down"`, or
    /// `"no-scroll"`).
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "two-finger" => Some(Self::TwoFinger),
            "edge" => Some(Self::Edge),
            "on-button-down" => Some(Self::OnButtonDown),
            "no-scroll" => Some(Self::NoScroll),
            _ => None,
        }
    }
}

impl fmt::Display for ScrollMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScrollMethod {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| {
            format!(
                "invalid scroll_method `{s}` (expected `two-finger`, `edge`, `on-button-down`, or `no-scroll`)"
            )
        })
    }
}

/// Pointer/touchpad motion acceleration profile (`libinput` acceleration profile).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccelProfile {
    /// Velocity-dependent pointer acceleration (default).
    #[default]
    Adaptive,
    /// Linear 1:1 unaccelerated pointer motion.
    Flat,
}

impl AccelProfile {
    /// Returns the canonical kebab-case TOML/wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Adaptive => "adaptive",
            Self::Flat => "flat",
        }
    }

    /// Parses an acceleration profile string (`"adaptive"` or `"flat"`).
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "adaptive" => Some(Self::Adaptive),
            "flat" => Some(Self::Flat),
            _ => None,
        }
    }
}

impl fmt::Display for AccelProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AccelProfile {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s)
            .ok_or_else(|| format!("invalid accel_profile `{s}` (expected `adaptive` or `flat`)"))
    }
}

/// Resolved keyboard XKB and key-repeat configuration (`[keyboard]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyboardConfig {
    /// XKB rules name (empty uses `xkbcommon` system default, typically `"evdev"`).
    pub rules: String,
    /// XKB keyboard model (e.g. `"pc105"`, empty for default).
    pub model: String,
    /// Comma-separated XKB layout codes (e.g. `"us"`, `"us,de,jp"`).
    pub layout: String,
    /// Comma-separated XKB layout variants matching layout slots (e.g. `",nodeadkeys,"`).
    pub variant: String,
    /// Comma-separated XKB options (e.g. `"grp:win_space_toggle,caps:escape"`).
    pub options: String,
    /// Delay before key repeat starts in milliseconds (clamped to `100..=2000`).
    pub repeat_delay: i32,
    /// Key repeat rate in characters per second (clamped to `0..=200`; `0` disables repeat).
    pub repeat_rate: i32,
    /// Whether NumLock should be enabled automatically when the session starts.
    pub numlock_by_default: bool,
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            rules: String::new(),
            model: String::new(),
            layout: "us".to_owned(),
            variant: String::new(),
            options: String::new(),
            repeat_delay: DEFAULT_REPEAT_DELAY_MS,
            repeat_rate: DEFAULT_REPEAT_RATE,
            numlock_by_default: false,
        }
    }
}

impl KeyboardConfig {
    /// Returns a normalized copy with trimmed strings and numeric ranges clamped safely.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            rules: self.rules.trim().to_owned(),
            model: self.model.trim().to_owned(),
            layout: self.layout.trim().to_owned(),
            variant: self.variant.trim().to_owned(),
            options: self.options.trim().to_owned(),
            repeat_delay: self
                .repeat_delay
                .clamp(MIN_REPEAT_DELAY_MS, MAX_REPEAT_DELAY_MS),
            repeat_rate: self.repeat_rate.clamp(MIN_REPEAT_RATE, MAX_REPEAT_RATE),
            numlock_by_default: self.numlock_by_default,
        }
    }
}

/// Resolved touchpad configuration (`[touchpad]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TouchpadConfig {
    /// Enable tap-to-click.
    pub tap: bool,
    /// Multi-finger tap button mapping (`lrm` or `lmr`).
    pub tap_button_map: TapButtonMap,
    /// Enable tap-and-drag gestures.
    pub tap_and_drag: bool,
    /// Keep drag locked briefly between consecutive finger lifts.
    pub tap_drag_lock: bool,
    /// Invert scroll direction to match touch content movement.
    pub natural_scroll: bool,
    /// Clickpad physical click method (`button-areas`, `clickfinger`, or `none`).
    pub click_method: ClickMethod,
    /// Touchpad scroll method (`two-finger`, `edge`, `on-button-down`, or `no-scroll`).
    pub scroll_method: ScrollMethod,
    /// Disable touchpad while typing on an internal keyboard.
    pub dwt: bool,
    /// Disable touchpad while using a trackpoint.
    pub dwtp: bool,
    /// Pointer acceleration speed (clamped to `-1.0..=1.0`).
    pub accel_speed: f64,
    /// Pointer acceleration profile (`adaptive` or `flat`).
    pub accel_profile: AccelProfile,
    /// Emulate middle click via simultaneous left+right click.
    pub middle_emulation: bool,
    /// Swap left and right primary mouse buttons.
    pub left_handed: bool,
    /// Scroll delta multiplier (clamped to `0.1..=10.0`).
    pub scroll_factor: f64,
}

impl Default for TouchpadConfig {
    fn default() -> Self {
        Self {
            tap: true,
            tap_button_map: TapButtonMap::Lrm,
            tap_and_drag: true,
            tap_drag_lock: false,
            natural_scroll: true,
            click_method: ClickMethod::Clickfinger,
            scroll_method: ScrollMethod::TwoFinger,
            dwt: true,
            dwtp: true,
            accel_speed: DEFAULT_ACCEL_SPEED,
            accel_profile: AccelProfile::Adaptive,
            middle_emulation: false,
            left_handed: false,
            scroll_factor: DEFAULT_SCROLL_FACTOR,
        }
    }
}

impl TouchpadConfig {
    /// Returns a normalized copy with non-finite floats sanitized and ranges clamped safely.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            accel_speed: clamp_finite_f64(
                self.accel_speed,
                MIN_ACCEL_SPEED,
                MAX_ACCEL_SPEED,
                DEFAULT_ACCEL_SPEED,
            ),
            scroll_factor: clamp_finite_f64(
                self.scroll_factor,
                MIN_SCROLL_FACTOR,
                MAX_SCROLL_FACTOR,
                DEFAULT_SCROLL_FACTOR,
            ),
            ..self
        }
    }
}

/// Resolved mouse / trackball / external pointer configuration (`[pointer]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointerConfig {
    /// Pointer acceleration speed (clamped to `-1.0..=1.0`).
    pub accel_speed: f64,
    /// Pointer acceleration profile (`adaptive` or `flat`).
    pub accel_profile: AccelProfile,
    /// Invert vertical/horizontal scroll direction.
    pub natural_scroll: bool,
    /// Swap primary left and right buttons.
    pub left_handed: bool,
    /// Emulate middle click via simultaneous left+right click.
    pub middle_emulation: bool,
    /// Scroll delta multiplier (clamped to `0.1..=10.0`).
    pub scroll_factor: f64,
}

impl Default for PointerConfig {
    fn default() -> Self {
        Self {
            accel_speed: DEFAULT_ACCEL_SPEED,
            accel_profile: AccelProfile::Adaptive,
            natural_scroll: false,
            left_handed: false,
            middle_emulation: false,
            scroll_factor: DEFAULT_SCROLL_FACTOR,
        }
    }
}

impl PointerConfig {
    /// Returns a normalized copy with non-finite floats sanitized and ranges clamped safely.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            accel_speed: clamp_finite_f64(
                self.accel_speed,
                MIN_ACCEL_SPEED,
                MAX_ACCEL_SPEED,
                DEFAULT_ACCEL_SPEED,
            ),
            scroll_factor: clamp_finite_f64(
                self.scroll_factor,
                MIN_SCROLL_FACTOR,
                MAX_SCROLL_FACTOR,
                DEFAULT_SCROLL_FACTOR,
            ),
            ..self
        }
    }
}

/// Resolved cursor theme, size, and auto-hide configuration (`[cursor]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CursorConfig {
    /// Explicit XCursor theme name (`None` lets `$XCURSOR_THEME` apply).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Explicit cursor logical size in pixels clamped to `16..=64` (`None` lets `$XCURSOR_SIZE`
    /// apply).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    /// Hide the pointer cursor while typing on a keyboard.
    pub hide_when_typing: bool,
    /// Auto-hide cursor after inactivity in milliseconds (`0` disables auto-hide).
    pub inactive_timeout_ms: u64,
}

impl CursorConfig {
    /// Returns a normalized copy with trimmed theme name (empty becomes `None`) and size clamped
    /// into `16..=64`.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            theme: trim_non_empty(self.theme),
            size: self.size.map(|s| s.clamp(MIN_CURSOR_SIZE, MAX_CURSOR_SIZE)),
            hide_when_typing: self.hide_when_typing,
            inactive_timeout_ms: self.inactive_timeout_ms,
        }
    }
}

/// Resolved compositor multi-touch / trackpad gesture configuration (`[gestures]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GesturesConfig {
    /// Finger count for compositor workspace swipe (`0` disables compositor workspace swipe).
    pub workspace_swipe_fingers: u32,
    /// Finger count for compositor overview swipe (`0` disables compositor overview swipe).
    pub overview_swipe_fingers: u32,
    /// Invert horizontal direction of workspace swipe gestures.
    pub workspace_swipe_invert: bool,
    /// Forward pinch gestures directly to the focused Wayland client.
    pub pinch_to_client: bool,
}

impl Default for GesturesConfig {
    fn default() -> Self {
        Self {
            workspace_swipe_fingers: DEFAULT_WORKSPACE_SWIPE_FINGERS,
            overview_swipe_fingers: DEFAULT_OVERVIEW_SWIPE_FINGERS,
            workspace_swipe_invert: false,
            pinch_to_client: true,
        }
    }
}

impl GesturesConfig {
    /// Returns a normalized copy of the gesture configuration.
    #[must_use]
    pub const fn normalized(self) -> Self {
        self
    }
}

/// Per-device configuration override block (`[[device]]`), evaluated in declaration order where
/// later matching blocks override earlier blocks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceOverrideConfig {
    /// Exact device name or case-insensitive wildcard pattern (`*` / `?`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_name: Option<String>,
    /// Exact kernel sysfs name (e.g. `"event4"`) or wildcard pattern.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sysname: Option<String>,
    /// Optional USB/PCI vendor identifier (e.g. `1133` / `0x046d`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor_id: Option<u32>,
    /// Optional USB/PCI product identifier (e.g. `16514` / `0x4082`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_id: Option<u32>,
    /// Optional tap-to-click override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap: Option<bool>,
    /// Optional multi-finger tap button map override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap_button_map: Option<TapButtonMap>,
    /// Optional tap-and-drag override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap_and_drag: Option<bool>,
    /// Optional tap-drag-lock override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap_drag_lock: Option<bool>,
    /// Optional natural scrolling override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub natural_scroll: Option<bool>,
    /// Optional clickpad click method override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub click_method: Option<ClickMethod>,
    /// Optional scroll method override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_method: Option<ScrollMethod>,
    /// Optional disable-while-typing override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dwt: Option<bool>,
    /// Optional disable-while-trackpointing override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dwtp: Option<bool>,
    /// Optional acceleration speed override (clamped to `-1.0..=1.0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accel_speed: Option<f64>,
    /// Optional acceleration profile override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accel_profile: Option<AccelProfile>,
    /// Optional middle-button emulation override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub middle_emulation: Option<bool>,
    /// Optional left-handed button swap override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_handed: Option<bool>,
    /// Optional scroll delta multiplier override (clamped to `0.1..=10.0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_factor: Option<f64>,
    /// Optional Wayland output connector name mapped to this touchscreen or graphics tablet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mapped_output: Option<String>,
    /// Optional 2×3 affine touch calibration matrix `[a, b, c, d, e, f]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calibration_matrix: Option<[f32; 6]>,
}

impl DeviceOverrideConfig {
    /// Returns a normalized copy with strings trimmed, numeric knobs clamped, and non-finite
    /// calibration matrices rejected cleanly.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            match_name: trim_non_empty(self.match_name),
            sysname: trim_non_empty(self.sysname),
            vendor_id: self.vendor_id,
            product_id: self.product_id,
            tap: self.tap,
            tap_button_map: self.tap_button_map,
            tap_and_drag: self.tap_and_drag,
            tap_drag_lock: self.tap_drag_lock,
            natural_scroll: self.natural_scroll,
            click_method: self.click_method,
            scroll_method: self.scroll_method,
            dwt: self.dwt,
            dwtp: self.dwtp,
            accel_speed: self.accel_speed.map(|v| {
                clamp_finite_f64(v, MIN_ACCEL_SPEED, MAX_ACCEL_SPEED, DEFAULT_ACCEL_SPEED)
            }),
            accel_profile: self.accel_profile,
            middle_emulation: self.middle_emulation,
            left_handed: self.left_handed,
            scroll_factor: self.scroll_factor.map(|v| {
                clamp_finite_f64(
                    v,
                    MIN_SCROLL_FACTOR,
                    MAX_SCROLL_FACTOR,
                    DEFAULT_SCROLL_FACTOR,
                )
            }),
            mapped_output: trim_non_empty(self.mapped_output),
            calibration_matrix: self
                .calibration_matrix
                .filter(|matrix| matrix.iter().all(|v| v.is_finite())),
        }
    }
}

/// Complete resolved Kylver input configuration loaded from `input.toml` layers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    /// XKB keyboard layout and repeat configuration.
    pub keyboard: KeyboardConfig,
    /// Touchpad settings.
    pub touchpad: TouchpadConfig,
    /// External pointer / mouse settings.
    pub pointer: PointerConfig,
    /// Cursor theme, size, and auto-hide settings.
    pub cursor: CursorConfig,
    /// Compositor multi-finger gesture settings.
    pub gestures: GesturesConfig,
    /// Per-device override blocks (`[[device]]`), evaluated in declaration order.
    #[serde(
        default,
        rename = "device",
        alias = "devices",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub devices: Vec<DeviceOverrideConfig>,
}

impl InputConfig {
    /// Returns a normalized copy with all strings trimmed and numeric fields clamped into safe
    /// compositor ranges.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            keyboard: self.keyboard.normalized(),
            touchpad: self.touchpad.normalized(),
            pointer: self.pointer.normalized(),
            cursor: self.cursor.normalized(),
            gestures: self.gestures.normalized(),
            devices: self
                .devices
                .into_iter()
                .map(DeviceOverrideConfig::normalized)
                .collect(),
        }
    }

    /// Parses a complete (or partially defaulted) [`InputConfig`] from a TOML string and
    /// normalizes all fields.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] if the TOML syntax or field types are invalid.
    pub fn from_toml_str(raw: &str) -> Result<Self, TokenError> {
        let parsed: Self =
            toml::from_str(raw).map_err(|err| TokenError::InvalidToml(err.to_string()))?;
        Ok(parsed.normalized())
    }

    /// Reads, parses, and normalizes an [`InputConfig`] from disk.
    ///
    /// # Errors
    /// Returns [`TokenError::Io`] if reading fails, or [`TokenError::InvalidToml`] if parsing
    /// fails.
    pub fn from_toml_file(path: &Path) -> Result<Self, TokenError> {
        let raw = fs::read_to_string(path).map_err(|err| TokenError::Io {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        Self::from_toml_str(&raw)
    }

    /// Serializes this [`InputConfig`] to a human-readable TOML document.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] if TOML serialization fails.
    pub fn to_toml_string_pretty(&self) -> Result<String, TokenError> {
        toml::to_string_pretty(self).map_err(|err| TokenError::InvalidToml(err.to_string()))
    }
}

/// Sparse `[keyboard]` override table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyboardConfigOverride {
    /// Optional override for `keyboard.rules`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<String>,
    /// Optional override for `keyboard.model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional override for `keyboard.layout`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// Optional override for `keyboard.variant`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Optional override for `keyboard.options`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<String>,
    /// Optional override for `keyboard.repeat_delay`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_delay: Option<i32>,
    /// Optional override for `keyboard.repeat_rate`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_rate: Option<i32>,
    /// Optional override for `keyboard.numlock_by_default`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub numlock_by_default: Option<bool>,
}

/// Sparse `[touchpad]` override table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TouchpadConfigOverride {
    /// Optional override for `touchpad.tap`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap: Option<bool>,
    /// Optional override for `touchpad.tap_button_map`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap_button_map: Option<TapButtonMap>,
    /// Optional override for `touchpad.tap_and_drag`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap_and_drag: Option<bool>,
    /// Optional override for `touchpad.tap_drag_lock`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap_drag_lock: Option<bool>,
    /// Optional override for `touchpad.natural_scroll`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub natural_scroll: Option<bool>,
    /// Optional override for `touchpad.click_method`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub click_method: Option<ClickMethod>,
    /// Optional override for `touchpad.scroll_method`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_method: Option<ScrollMethod>,
    /// Optional override for `touchpad.dwt`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dwt: Option<bool>,
    /// Optional override for `touchpad.dwtp`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dwtp: Option<bool>,
    /// Optional override for `touchpad.accel_speed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accel_speed: Option<f64>,
    /// Optional override for `touchpad.accel_profile`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accel_profile: Option<AccelProfile>,
    /// Optional override for `touchpad.middle_emulation`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub middle_emulation: Option<bool>,
    /// Optional override for `touchpad.left_handed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_handed: Option<bool>,
    /// Optional override for `touchpad.scroll_factor`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_factor: Option<f64>,
}

/// Sparse `[pointer]` override table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointerConfigOverride {
    /// Optional override for `pointer.accel_speed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accel_speed: Option<f64>,
    /// Optional override for `pointer.accel_profile`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accel_profile: Option<AccelProfile>,
    /// Optional override for `pointer.natural_scroll`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub natural_scroll: Option<bool>,
    /// Optional override for `pointer.left_handed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_handed: Option<bool>,
    /// Optional override for `pointer.middle_emulation`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub middle_emulation: Option<bool>,
    /// Optional override for `pointer.scroll_factor`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_factor: Option<f64>,
}

/// Sparse `[cursor]` override table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CursorConfigOverride {
    /// Optional override for `cursor.theme` (an empty string clears a lower-layer theme override).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Optional override for `cursor.size` (clamped to `16..=64`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    /// Optional override for `cursor.hide_when_typing`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hide_when_typing: Option<bool>,
    /// Optional override for `cursor.inactive_timeout_ms`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inactive_timeout_ms: Option<u64>,
}

/// Sparse `[gestures]` override table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GesturesConfigOverride {
    /// Optional override for `gestures.workspace_swipe_fingers`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_swipe_fingers: Option<u32>,
    /// Optional override for `gestures.overview_swipe_fingers`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview_swipe_fingers: Option<u32>,
    /// Optional override for `gestures.workspace_swipe_invert`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_swipe_invert: Option<bool>,
    /// Optional override for `gestures.pinch_to_client`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinch_to_client: Option<bool>,
}

/// Sparse TOML input override document layered on top of system defaults.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfigOverride {
    /// Sparse keyboard overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyboard: Option<KeyboardConfigOverride>,
    /// Sparse touchpad overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touchpad: Option<TouchpadConfigOverride>,
    /// Sparse pointer overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer: Option<PointerConfigOverride>,
    /// Sparse cursor overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<CursorConfigOverride>,
    /// Sparse gesture overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gestures: Option<GesturesConfigOverride>,
    /// Per-device override blocks (`[[device]]`) appended in precedence order.
    #[serde(
        default,
        rename = "device",
        alias = "devices",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub devices: Vec<DeviceOverrideConfig>,
}

impl InputConfigOverride {
    /// Parses a sparse [`InputConfigOverride`] from a TOML string.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] if the TOML syntax or field types are invalid.
    pub fn from_toml_str(raw: &str) -> Result<Self, TokenError> {
        toml::from_str(raw).map_err(|err| TokenError::InvalidToml(err.to_string()))
    }

    /// Reads and parses a sparse [`InputConfigOverride`] from disk.
    ///
    /// # Errors
    /// Returns [`TokenError::Io`] if reading fails, or [`TokenError::InvalidToml`] if parsing
    /// fails.
    pub fn from_toml_file(path: &Path) -> Result<Self, TokenError> {
        let raw = fs::read_to_string(path).map_err(|err| TokenError::Io {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        Self::from_toml_str(&raw)
    }

    /// Returns a normalized copy with strings trimmed, numeric ranges clamped, non-finite floats
    /// sanitized, and per-device overrides normalized.
    ///
    /// An explicit empty or whitespace-only `cursor.theme` is preserved as `Some(String::new())`
    /// so user overrides can intentionally clear a lower-layer theme setting.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            keyboard: self.keyboard.map(|kb| KeyboardConfigOverride {
                rules: kb.rules.map(|v| v.trim().to_owned()),
                model: kb.model.map(|v| v.trim().to_owned()),
                layout: kb.layout.map(|v| v.trim().to_owned()),
                variant: kb.variant.map(|v| v.trim().to_owned()),
                options: kb.options.map(|v| v.trim().to_owned()),
                repeat_delay: kb
                    .repeat_delay
                    .map(|v| v.clamp(MIN_REPEAT_DELAY_MS, MAX_REPEAT_DELAY_MS)),
                repeat_rate: kb
                    .repeat_rate
                    .map(|v| v.clamp(MIN_REPEAT_RATE, MAX_REPEAT_RATE)),
                numlock_by_default: kb.numlock_by_default,
            }),
            touchpad: self.touchpad.map(|tp| TouchpadConfigOverride {
                accel_speed: tp.accel_speed.map(|v| {
                    clamp_finite_f64(v, MIN_ACCEL_SPEED, MAX_ACCEL_SPEED, DEFAULT_ACCEL_SPEED)
                }),
                scroll_factor: tp.scroll_factor.map(|v| {
                    clamp_finite_f64(
                        v,
                        MIN_SCROLL_FACTOR,
                        MAX_SCROLL_FACTOR,
                        DEFAULT_SCROLL_FACTOR,
                    )
                }),
                ..tp
            }),
            pointer: self.pointer.map(|ptr| PointerConfigOverride {
                accel_speed: ptr.accel_speed.map(|v| {
                    clamp_finite_f64(v, MIN_ACCEL_SPEED, MAX_ACCEL_SPEED, DEFAULT_ACCEL_SPEED)
                }),
                scroll_factor: ptr.scroll_factor.map(|v| {
                    clamp_finite_f64(
                        v,
                        MIN_SCROLL_FACTOR,
                        MAX_SCROLL_FACTOR,
                        DEFAULT_SCROLL_FACTOR,
                    )
                }),
                ..ptr
            }),
            cursor: self.cursor.map(|cur| CursorConfigOverride {
                theme: cur.theme.map(|v| v.trim().to_owned()),
                size: cur.size.map(|s| s.clamp(MIN_CURSOR_SIZE, MAX_CURSOR_SIZE)),
                hide_when_typing: cur.hide_when_typing,
                inactive_timeout_ms: cur.inactive_timeout_ms,
            }),
            gestures: self.gestures,
            devices: self
                .devices
                .into_iter()
                .map(DeviceOverrideConfig::normalized)
                .collect(),
        }
    }

    /// Serializes this sparse [`InputConfigOverride`] to a human-readable TOML document.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] if TOML serialization fails.
    pub fn to_toml_string_pretty(&self) -> Result<String, TokenError> {
        toml::to_string_pretty(self).map_err(|err| TokenError::InvalidToml(err.to_string()))
    }

    /// Applies all present (`Some`) override fields onto `target`, appends any `[[device]]`
    /// blocks, and normalizes `target` in place.
    pub fn apply_to(&self, target: &mut InputConfig) {
        if let Some(kb) = &self.keyboard {
            kb.apply_to(&mut target.keyboard);
        }
        if let Some(tp) = &self.touchpad {
            tp.apply_to(&mut target.touchpad);
        }
        if let Some(ptr) = &self.pointer {
            ptr.apply_to(&mut target.pointer);
        }
        if let Some(cur) = &self.cursor {
            cur.apply_to(&mut target.cursor);
        }
        if let Some(gest) = &self.gestures {
            gest.apply_to(&mut target.gestures);
        }

        if !self.devices.is_empty() {
            target.devices.extend(self.devices.iter().cloned());
        }

        *target = std::mem::take(target).normalized();
    }
}

fn apply_if_present<T: Clone>(value: &Option<T>, target: &mut T) {
    if let Some(value) = value {
        target.clone_from(value);
    }
}

impl KeyboardConfigOverride {
    fn apply_to(&self, target: &mut KeyboardConfig) {
        apply_if_present(&self.rules, &mut target.rules);
        apply_if_present(&self.model, &mut target.model);
        apply_if_present(&self.layout, &mut target.layout);
        apply_if_present(&self.variant, &mut target.variant);
        apply_if_present(&self.options, &mut target.options);
        apply_if_present(&self.repeat_delay, &mut target.repeat_delay);
        apply_if_present(&self.repeat_rate, &mut target.repeat_rate);
        apply_if_present(&self.numlock_by_default, &mut target.numlock_by_default);
    }
}

impl TouchpadConfigOverride {
    fn apply_to(&self, target: &mut TouchpadConfig) {
        apply_if_present(&self.tap, &mut target.tap);
        apply_if_present(&self.tap_button_map, &mut target.tap_button_map);
        apply_if_present(&self.tap_and_drag, &mut target.tap_and_drag);
        apply_if_present(&self.tap_drag_lock, &mut target.tap_drag_lock);
        apply_if_present(&self.natural_scroll, &mut target.natural_scroll);
        apply_if_present(&self.click_method, &mut target.click_method);
        apply_if_present(&self.scroll_method, &mut target.scroll_method);
        apply_if_present(&self.dwt, &mut target.dwt);
        apply_if_present(&self.dwtp, &mut target.dwtp);
        apply_if_present(&self.accel_speed, &mut target.accel_speed);
        apply_if_present(&self.accel_profile, &mut target.accel_profile);
        apply_if_present(&self.middle_emulation, &mut target.middle_emulation);
        apply_if_present(&self.left_handed, &mut target.left_handed);
        apply_if_present(&self.scroll_factor, &mut target.scroll_factor);
    }
}

impl PointerConfigOverride {
    fn apply_to(&self, target: &mut PointerConfig) {
        apply_if_present(&self.accel_speed, &mut target.accel_speed);
        apply_if_present(&self.accel_profile, &mut target.accel_profile);
        apply_if_present(&self.natural_scroll, &mut target.natural_scroll);
        apply_if_present(&self.left_handed, &mut target.left_handed);
        apply_if_present(&self.middle_emulation, &mut target.middle_emulation);
        apply_if_present(&self.scroll_factor, &mut target.scroll_factor);
    }
}

impl CursorConfigOverride {
    fn apply_to(&self, target: &mut CursorConfig) {
        if let Some(theme) = &self.theme {
            let trimmed = theme.trim();
            target.theme = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if let Some(size) = self.size {
            target.size = Some(size);
        }
        apply_if_present(&self.hide_when_typing, &mut target.hide_when_typing);
        apply_if_present(&self.inactive_timeout_ms, &mut target.inactive_timeout_ms);
    }
}

impl GesturesConfigOverride {
    fn apply_to(&self, target: &mut GesturesConfig) {
        apply_if_present(
            &self.workspace_swipe_fingers,
            &mut target.workspace_swipe_fingers,
        );
        apply_if_present(
            &self.overview_swipe_fingers,
            &mut target.overview_swipe_fingers,
        );
        apply_if_present(
            &self.workspace_swipe_invert,
            &mut target.workspace_swipe_invert,
        );
        apply_if_present(&self.pinch_to_client, &mut target.pinch_to_client);
    }
}

/// Immutable snapshot of the resolved input configuration published by [`InputConfigStore`].
#[derive(Debug, Clone, PartialEq)]
pub struct InputConfigSnapshot {
    /// Normalized, merged input configuration.
    pub config: InputConfig,
    /// Monotonically increasing revision counter bumped on changes or user override updates.
    pub revision: u64,
}

/// Thread-safe layered `input.toml` store supporting XDG system/user layering, live reload, and
/// atomic write-temp-rename user override persistence.
#[derive(Debug, Clone)]
pub struct InputConfigStore {
    snapshot: Arc<RwLock<InputConfigSnapshot>>,
    write_lock: Arc<Mutex<()>>,
    system_paths: Vec<PathBuf>,
    user_path: Option<PathBuf>,
}

impl Default for InputConfigStore {
    fn default() -> Self {
        Self::in_memory(InputConfig::default())
    }
}

impl InputConfigStore {
    /// Loads the layered input configuration from ascending `$XDG_DATA_DIRS` / `$XDG_DATA_HOME`
    /// `input.toml` candidates and [`user_input_path`].
    ///
    /// Missing or malformed files at startup are skipped gracefully so the compositor always boots
    /// with a valid normalized configuration.
    #[must_use]
    pub fn load_default() -> Self {
        Self::load_default_with_env(&XdgEnv::from_env())
    }

    /// Deterministic helper backing [`Self::load_default`] for isolated unit tests.
    #[must_use]
    pub fn load_default_with_env(env: &XdgEnv) -> Self {
        let system_paths = kylver_data_file_candidates(env, "input.toml");
        let user_path = user_input_path_with_env(env);
        Self::load_from_layers(system_paths, user_path)
    }

    /// Loads the layered input configuration from explicit optional system and user paths.
    ///
    /// Missing or malformed files at startup are skipped gracefully.
    #[must_use]
    pub fn load_from_paths(system_path: Option<PathBuf>, user_path: Option<PathBuf>) -> Self {
        let system_paths: Vec<PathBuf> = system_path.into_iter().collect();
        Self::load_from_layers(system_paths, user_path)
    }

    /// Loads the layered input configuration from ascending system/data `input.toml` layers and an
    /// optional user override path.
    ///
    /// Missing or malformed files at startup are skipped gracefully.
    #[must_use]
    pub fn load_from_layers(system_paths: Vec<PathBuf>, user_path: Option<PathBuf>) -> Self {
        let config = load_merged_input_config_graceful(&system_paths, user_path.as_deref());
        Self {
            snapshot: Arc::new(RwLock::new(InputConfigSnapshot {
                config,
                revision: 1,
            })),
            write_lock: Arc::new(Mutex::new(())),
            system_paths,
            user_path,
        }
    }

    /// Creates an in-memory store seeded with `config` and no backing filesystem paths.
    #[must_use]
    pub fn in_memory(config: InputConfig) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(InputConfigSnapshot {
                config: config.normalized(),
                revision: 1,
            })),
            write_lock: Arc::new(Mutex::new(())),
            system_paths: Vec::new(),
            user_path: None,
        }
    }

    /// Loads and validates a single user `input.toml` override file without ignoring errors.
    ///
    /// Returns `Ok(None)` when `path` does not exist.
    ///
    /// # Errors
    /// Returns [`TokenError::Io`] or [`TokenError::InvalidToml`] if reading or parsing fails.
    pub fn load_user_override(path: &Path) -> Result<Option<InputConfigOverride>, TokenError> {
        read_override_if_exists(path)
    }

    /// Returns the primary configured system defaults path, if any.
    #[must_use]
    pub fn system_path(&self) -> Option<&Path> {
        self.system_paths.first().map(PathBuf::as_path)
    }

    /// Returns all ascending-precedence system/data `input.toml` paths.
    #[must_use]
    pub fn system_paths(&self) -> &[PathBuf] {
        &self.system_paths
    }

    /// Returns the configured per-user `input.toml` override path, if any.
    #[must_use]
    pub fn user_path(&self) -> Option<&Path> {
        self.user_path.as_deref()
    }

    /// Returns a cloned copy of the current [`InputConfigSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> InputConfigSnapshot {
        let guard = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clone()
    }

    /// Returns the current monotonic revision counter.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.snapshot().revision
    }

    /// Reloads all configured system and user `input.toml` layers from disk.
    ///
    /// Missing files are ignored; existing files that fail to read or parse return `Err` while
    /// preserving the last known-good snapshot. Returns `Ok(true)` when the effective normalized
    /// [`InputConfig`] changed (bumping `revision`), or `Ok(false)` when unchanged.
    ///
    /// # Errors
    /// Returns [`TokenError::Io`] or [`TokenError::InvalidToml`] if an existing `input.toml` file
    /// cannot be read or parsed.
    pub fn reload(&self) -> Result<bool, TokenError> {
        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.system_paths.is_empty() && self.user_path.is_none() {
            return Ok(false);
        }
        let next_config =
            load_merged_input_config_strict(&self.system_paths, self.user_path.as_deref())?;
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.config == next_config {
            return Ok(false);
        }
        guard.config = next_config;
        guard.revision = guard.revision.saturating_add(1);
        Ok(true)
    }

    /// Atomically reads, mutates, persists (via temp file + rename), and re-merges the per-user
    /// `input.toml` override, bumping [`InputConfigSnapshot::revision`] and returning the updated
    /// snapshot.
    ///
    /// For [`Self::in_memory`] stores where [`Self::user_path`] is `None`, mutates a fresh
    /// [`InputConfigOverride`], applies it in memory onto the current configuration, bumps
    /// `revision`, and returns the updated snapshot without touching the filesystem.
    ///
    /// # Errors
    /// Returns [`TokenError::Io`] or [`TokenError::InvalidToml`] if reading the existing user
    /// file, serializing the updated override, or atomically writing the file fails.
    pub fn update_user_override(
        &self,
        mutate: impl FnOnce(&mut InputConfigOverride),
    ) -> Result<InputConfigSnapshot, TokenError> {
        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let Some(user_path) = self.user_path.as_deref() else {
            let mut ov = InputConfigOverride::default();
            mutate(&mut ov);
            let mut guard = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut next = guard.config.clone();
            ov.apply_to(&mut next);
            guard.config = next;
            guard.revision = guard.revision.saturating_add(1);
            return Ok(guard.clone());
        };

        let mut ov = read_override_if_exists(user_path)?.unwrap_or_default();
        mutate(&mut ov);
        ov = ov.normalized();

        let serialized = ov.to_toml_string_pretty()?;
        atomic_write_string(user_path, &serialized)?;

        let mut next = load_merged_input_config_graceful(&self.system_paths, None);
        ov.apply_to(&mut next);

        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.config = next;
        guard.revision = guard.revision.saturating_add(1);
        Ok(guard.clone())
    }
}

/// Pure case-insensitive wildcard matcher supporting `*` (zero or more characters) and `?` (any
/// single character) in guaranteed `O(n * m)` worst-case time with zero regex dependencies.
#[must_use]
pub fn device_pattern_matches(pattern: &str, device_name: &str) -> bool {
    let pat: Vec<char> = pattern.to_lowercase().chars().collect();
    let txt: Vec<char> = device_name.to_lowercase().chars().collect();

    let mut pi = 0_usize;
    let mut ti = 0_usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0_usize;

    while ti < txt.len() {
        let token = pat.get(pi).copied();
        if token.is_some_and(|ch| ch == '?' || ch == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if token == Some('*') {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    pat[pi..].iter().all(|&token| token == '*')
}

fn clamp_finite_f64(value: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

fn trim_non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn read_override_if_exists(path: &Path) -> Result<Option<InputConfigOverride>, TokenError> {
    match fs::read_to_string(path) {
        Ok(raw) => InputConfigOverride::from_toml_str(&raw).map(Some),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(TokenError::Io {
            path: path.display().to_string(),
            message: err.to_string(),
        }),
    }
}

fn load_merged_input_config_graceful(
    system_paths: &[PathBuf],
    user_path: Option<&Path>,
) -> InputConfig {
    let mut config = InputConfig::default();
    for path in system_paths {
        if let Ok(ov) = InputConfigOverride::from_toml_file(path) {
            ov.apply_to(&mut config);
        }
    }
    if let Some(path) = user_path
        && let Ok(ov) = InputConfigOverride::from_toml_file(path)
    {
        ov.apply_to(&mut config);
    }
    config.normalized()
}

fn load_merged_input_config_strict(
    system_paths: &[PathBuf],
    user_path: Option<&Path>,
) -> Result<InputConfig, TokenError> {
    let mut config = InputConfig::default();
    for path in system_paths {
        if let Some(ov) = read_override_if_exists(path)? {
            ov.apply_to(&mut config);
        }
    }
    if let Some(path) = user_path
        && let Some(ov) = read_override_if_exists(path)?
    {
        ov.apply_to(&mut config);
    }
    Ok(config.normalized())
}

fn atomic_write_string(path: &Path, content: &str) -> Result<(), TokenError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| TokenError::Io {
            path: parent.display().to_string(),
            message: err.to_string(),
        })?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("input.toml");
    let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let mut open_opts = fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o600);
    }

    let mut file = open_opts.open(&tmp_path).map_err(|err| TokenError::Io {
        path: tmp_path.display().to_string(),
        message: err.to_string(),
    })?;

    if let Err(err) = file
        .write_all(content.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(TokenError::Io {
            path: tmp_path.display().to_string(),
            message: err.to_string(),
        });
    }
    drop(file);

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(TokenError::Io {
            path: path.display().to_string(),
            message: err.to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn bundled_data_input_toml_parses_cleanly_and_matches_defaults() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/input.toml");
        let parsed =
            InputConfig::from_toml_file(&path).expect("data/input.toml must parse cleanly");
        assert_eq!(parsed, InputConfig::default());

        let ov = InputConfigOverride::from_toml_file(&path)
            .expect("data/input.toml must also parse as sparse override");
        let mut applied = InputConfig::default();
        ov.apply_to(&mut applied);
        assert_eq!(applied, InputConfig::default());
    }

    #[test]
    fn sparse_toml_merge_layers_system_and_user_overrides() {
        let dir = TempDir::new().expect("tempdir");
        let sys_path = dir.path().join("system-input.toml");
        let user_path = dir.path().join("user-input.toml");

        fs::write(
            &sys_path,
            r#"
[keyboard]
layout = "us,de"
repeat_delay = 300
numlock_by_default = true

[touchpad]
natural_scroll = false
click_method = "button-areas"

[cursor]
theme = "Breeze"
size = 32

[[device]]
match_name = "*Synaptics*"
scroll_factor = 1.4
"#,
        )
        .expect("write system input.toml");

        fs::write(
            &user_path,
            r#"
[keyboard]
options = "grp:win_space_toggle"

[touchpad]
tap_button_map = "lmr"

[pointer]
accel_profile = "flat"
accel_speed = -0.35

[cursor]
size = 24

[[device]]
match_name = "*Logitech*MX Master*"
vendor_id = 1133
product_id = 16514
accel_profile = "flat"
scroll_factor = 1.5
mapped_output = "DP-1"
calibration_matrix = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
"#,
        )
        .expect("write user input.toml");

        let store = InputConfigStore::load_from_paths(Some(sys_path), Some(user_path));
        let snap = store.snapshot();
        assert_eq!(snap.revision, 1);

        let cfg = snap.config;
        assert_inherited_settings(&cfg);
        assert_user_settings(&cfg);
        assert_eq!(cfg.keyboard.repeat_rate, DEFAULT_REPEAT_RATE);
        assert_eq!(cfg.gestures.workspace_swipe_fingers, 3);
        assert_layered_devices(&cfg);
    }

    fn assert_inherited_settings(cfg: &InputConfig) {
        assert_eq!(cfg.keyboard.layout, "us,de");
        assert_eq!(cfg.keyboard.repeat_delay, 300);
        assert!(cfg.keyboard.numlock_by_default);
        let touchpad = &cfg.touchpad;
        assert!(!touchpad.natural_scroll);
        assert_eq!(touchpad.click_method, ClickMethod::ButtonAreas);
        assert_eq!(cfg.cursor.theme.as_deref(), Some("Breeze"));
    }

    fn assert_user_settings(cfg: &InputConfig) {
        assert_eq!(cfg.keyboard.options, "grp:win_space_toggle");
        assert_eq!(cfg.touchpad.tap_button_map, TapButtonMap::Lmr);
        let pointer = &cfg.pointer;
        assert_eq!(pointer.accel_profile, AccelProfile::Flat);
        assert!((pointer.accel_speed - (-0.35)).abs() < 1e-9);
        assert_eq!(cfg.cursor.size, Some(24));
    }

    fn assert_layered_devices(cfg: &InputConfig) {
        // Device blocks preserve ascending declaration order (system first, then user):
        assert_eq!(cfg.devices.len(), 2);
        assert_eq!(cfg.devices[0].match_name.as_deref(), Some("*Synaptics*"));
        let mouse = &cfg.devices[1];
        assert_eq!(mouse.match_name.as_deref(), Some("*Logitech*MX Master*"));
        assert_eq!(mouse.vendor_id, Some(1133));
        assert_eq!(mouse.product_id, Some(16514));
        assert_mouse_mapping(mouse);
    }

    fn assert_mouse_mapping(mouse: &DeviceOverrideConfig) {
        assert_eq!(mouse.mapped_output.as_deref(), Some("DP-1"));
        assert_eq!(
            mouse.calibration_matrix,
            Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
        );
    }

    #[test]
    fn normalization_clamps_ranges_sanitizes_non_finite_and_trims_strings() {
        let cfg = InputConfig {
            keyboard: KeyboardConfig {
                rules: "  evdev  ".to_owned(),
                model: " pc105 ".to_owned(),
                layout: " us,de ".to_owned(),
                variant: " ,nodeadkeys ".to_owned(),
                options: " caps:escape ".to_owned(),
                repeat_delay: 15,
                repeat_rate: 999,
                numlock_by_default: true,
            },
            touchpad: TouchpadConfig {
                accel_speed: 5.0,
                scroll_factor: f64::NAN,
                ..TouchpadConfig::default()
            },
            pointer: PointerConfig {
                accel_speed: f64::NEG_INFINITY,
                scroll_factor: 0.001,
                ..PointerConfig::default()
            },
            cursor: CursorConfig {
                theme: Some("   ".to_owned()),
                size: Some(4),
                hide_when_typing: true,
                inactive_timeout_ms: 5000,
            },
            gestures: GesturesConfig::default(),
            devices: vec![DeviceOverrideConfig {
                match_name: Some("  *Mouse*  ".to_owned()),
                sysname: Some("  ".to_owned()),
                accel_speed: Some(-4.5),
                scroll_factor: Some(99.0),
                mapped_output: Some("  HDMI-A-1 ".to_owned()),
                calibration_matrix: Some([1.0, f32::NAN, 0.0, 0.0, 1.0, 0.0]),
                ..DeviceOverrideConfig::default()
            }],
        }
        .normalized();
        assert_normalized_keyboard(&cfg.keyboard);
        assert_normalized_motion(&cfg);
        assert_eq!(cfg.cursor.theme, None);
        assert_eq!(cfg.cursor.size, Some(MIN_CURSOR_SIZE));
        assert_normalized_device(&cfg.devices[0]);
    }

    fn assert_normalized_keyboard(kb: &KeyboardConfig) {
        for (actual, expected) in [
            (&kb.rules, "evdev"),
            (&kb.model, "pc105"),
            (&kb.layout, "us,de"),
            (&kb.variant, ",nodeadkeys"),
            (&kb.options, "caps:escape"),
        ] {
            assert_eq!(actual, expected);
        }
        assert_eq!(kb.repeat_delay, MIN_REPEAT_DELAY_MS);
        assert_eq!(kb.repeat_rate, MAX_REPEAT_RATE);
    }

    fn assert_normalized_motion(cfg: &InputConfig) {
        assert_eq!(cfg.touchpad.accel_speed, MAX_ACCEL_SPEED);
        assert_eq!(cfg.touchpad.scroll_factor, DEFAULT_SCROLL_FACTOR);
        let pointer = &cfg.pointer;
        assert_eq!(pointer.accel_speed, DEFAULT_ACCEL_SPEED);
        assert_eq!(pointer.scroll_factor, MIN_SCROLL_FACTOR);
    }

    fn assert_normalized_device(mouse: &DeviceOverrideConfig) {
        assert_eq!(mouse.match_name.as_deref(), Some("*Mouse*"));
        assert_eq!(mouse.sysname, None);
        assert_device_motion(mouse, MIN_ACCEL_SPEED, MAX_SCROLL_FACTOR);
        assert_eq!(mouse.mapped_output.as_deref(), Some("HDMI-A-1"));
        assert_eq!(mouse.calibration_matrix, None);
    }

    fn assert_device_motion(device: &DeviceOverrideConfig, speed: f64, scroll: f64) {
        assert_eq!(device.accel_speed, Some(speed));
        assert_eq!(device.scroll_factor, Some(scroll));
    }

    #[test]
    fn normalization_handles_opposite_bounds_and_infinite_touchpad_speed() {
        let high = InputConfig {
            keyboard: KeyboardConfig {
                repeat_delay: 9999,
                repeat_rate: -10,
                ..KeyboardConfig::default()
            },
            touchpad: TouchpadConfig {
                accel_speed: f64::INFINITY,
                scroll_factor: 50.0,
                ..TouchpadConfig::default()
            },
            cursor: CursorConfig {
                theme: Some(" Adwaita ".to_owned()),
                size: Some(256),
                ..CursorConfig::default()
            },
            ..InputConfig::default()
        }
        .normalized();
        assert_eq!(high.keyboard.repeat_delay, MAX_REPEAT_DELAY_MS);
        assert_eq!(high.keyboard.repeat_rate, MIN_REPEAT_RATE);
        assert_touchpad_limits(&high.touchpad);
        assert_eq!(high.cursor.theme.as_deref(), Some("Adwaita"));
        assert_eq!(high.cursor.size, Some(MAX_CURSOR_SIZE));
    }

    fn assert_touchpad_limits(touchpad: &TouchpadConfig) {
        assert_eq!(touchpad.accel_speed, DEFAULT_ACCEL_SPEED);
        assert_eq!(touchpad.scroll_factor, MAX_SCROLL_FACTOR);
    }

    #[test]
    fn device_pattern_matches_handles_wildcards_case_insensitivity_and_adversarial_inputs() {
        for (pattern, name, expected) in [
            ("*Logitech*MX Master*", "Logitech MX Master 3S", true),
            ("*logitech*mx master*", "LOGITECH USB MX MASTER 3", true),
            ("event?", "event4", true),
            ("event?", "event14", false),
            ("*", "", true),
            ("***", "anything", true),
            ("", "", true),
            ("", "Mouse", false),
            ("*Trackpad", "Trackpad Pro", false),
            ("Wacom ?ntuos*", "wacom intuos pro m", true),
            // Multi-byte UTF-8 case folding and `?` single-codepoint matching:
            ("Mäuse*日本語?", "mäuse Pro 日本語A", true),
            ("MÄUSE*日本語?", "mäuse 日本語5", true),
            ("Mäuse*日本語?", "mäuse 日本語AB", false),
            ("Mäuse*日本語?", "mäuse 日本語", false),
        ] {
            assert_eq!(
                device_pattern_matches(pattern, name),
                expected,
                "{pattern:?} against {name:?}"
            );
        }

        // Adversarial ReDoS-style pattern must finish in linear/polynomial time without hanging.
        let evil_pat = "*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*b";
        let evil_txt = "a".repeat(256);
        assert!(!device_pattern_matches(evil_pat, &evil_txt));
        let matching_txt = format!("{evil_txt}b");
        assert!(device_pattern_matches(evil_pat, &matching_txt));
    }

    #[test]
    fn input_config_store_atomic_update_and_reload_bump_revisions() {
        let dir = TempDir::new().expect("tempdir");
        let sys_path = dir.path().join("sys/input.toml");
        let user_path = dir.path().join("user/input.toml");
        fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
        fs::write(&sys_path, "[keyboard]\nlayout = \"us\"\n").expect("write sys");

        let store = InputConfigStore::load_from_paths(Some(sys_path), Some(user_path.clone()));
        assert_eq!(store.revision(), 1);
        assert_eq!(store.snapshot().config.keyboard.layout, "us");

        assert_unchanged_reload(&store, 1, "unchanged reload");

        // Atomic user override creates missing parent directory and bumps revision.
        let updated = store
            .update_user_override(|ov| {
                let kb = ov.keyboard.get_or_insert_default();
                kb.layout = Some("us,de,jp".to_owned());
                kb.repeat_delay = Some(200);
                let cur = ov.cursor.get_or_insert_default();
                cur.theme = Some("Adwaita".to_owned());
                cur.size = Some(32);
            })
            .expect("atomic update_user_override");
        assert_eq!(updated.revision, 2);
        assert_eq!(updated.config.keyboard.layout, "us,de,jp");
        assert_eq!(updated.config.keyboard.repeat_delay, 200);
        assert_cursor(&updated.config.cursor, "Adwaita", 32);
        assert!(user_path.exists());

        // Second mutation preserves previously saved user keys.
        let updated2 = store
            .update_user_override(|ov| {
                let ptr = ov.pointer.get_or_insert_default();
                ptr.accel_profile = Some(AccelProfile::Flat);
            })
            .expect("second update");
        assert_eq!(updated2.revision, 3);
        assert_eq!(updated2.config.keyboard.layout, "us,de,jp");
        assert_eq!(updated2.config.pointer.accel_profile, AccelProfile::Flat);

        // External edit on disk triggers reload -> Ok(true) and bumps revision.
        fs::write(
            &user_path,
            "[keyboard]\nlayout = \"fr\"\n[gestures]\nworkspace_swipe_fingers = 0\n",
        )
        .expect("write external edit");
        assert!(store.reload().expect("changed reload"));
        assert_external_layout(&store);
        assert_eq!(store.snapshot().config.gestures.workspace_swipe_fingers, 0);

        // Malformed edit returns Err and preserves last known-good snapshot.
        fs::write(&user_path, "[[[invalid toml").expect("write broken toml");
        assert!(matches!(store.reload(), Err(TokenError::InvalidToml(_))));
        assert_external_layout(&store);
    }

    fn assert_external_layout(store: &InputConfigStore) {
        assert_eq!(store.revision(), 4);
        assert_eq!(store.snapshot().config.keyboard.layout, "fr");
    }

    fn assert_unchanged_reload(store: &InputConfigStore, revision: u64, context: &str) {
        assert!(!store.reload().expect(context));
        assert_eq!(store.revision(), revision);
    }

    fn assert_cursor(cursor: &CursorConfig, theme: &str, size: u32) {
        assert_eq!(cursor.theme.as_deref(), Some(theme));
        assert_eq!(cursor.size, Some(size));
    }

    #[test]
    fn xdg_layered_input_config_store_respects_precedence() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_share = tmp.path().join("usr/share");
        let local_share = tmp.path().join("usr/local/share");
        let home = tmp.path().join("home/alice");
        let config_home = home.join(".config");

        fs::create_dir_all(sys_share.join("kylver")).expect("mkdir sys");
        fs::create_dir_all(local_share.join("kylver")).expect("mkdir local");
        fs::create_dir_all(config_home.join("kylver")).expect("mkdir config");

        fs::write(
            sys_share.join("kylver/input.toml"),
            "[keyboard]\nlayout = \"us\"\nrepeat_delay = 400\n",
        )
        .expect("write sys");
        fs::write(
            local_share.join("kylver/input.toml"),
            "[keyboard]\nrepeat_delay = 300\n[touchpad]\ndwt = false\n",
        )
        .expect("write local");
        fs::write(
            config_home.join("kylver/input.toml"),
            "[keyboard]\nlayout = \"de\"\n",
        )
        .expect("write user");

        let env = XdgEnv {
            home: Some(home),
            xdg_data_dirs: Some(format!("{}:{}", local_share.display(), sys_share.display())),
            ..XdgEnv::default()
        };
        assert_eq!(
            user_input_path_with_env(&env),
            Some(config_home.join("kylver/input.toml"))
        );

        let store = InputConfigStore::load_default_with_env(&env);
        let cfg = store.snapshot().config;
        assert_eq!(cfg.keyboard.layout, "de");
        assert_eq!(cfg.keyboard.repeat_delay, 300);
        assert!(!cfg.touchpad.dwt);
    }

    #[test]
    fn enum_parse_and_display_round_trip() {
        for v in [TapButtonMap::Lrm, TapButtonMap::Lmr] {
            assert_eq!(v.to_string().parse::<TapButtonMap>().ok(), Some(v));
        }
        for v in [
            ClickMethod::ButtonAreas,
            ClickMethod::Clickfinger,
            ClickMethod::None,
        ] {
            assert_eq!(v.to_string().parse::<ClickMethod>().ok(), Some(v));
        }
        for v in [
            ScrollMethod::TwoFinger,
            ScrollMethod::Edge,
            ScrollMethod::OnButtonDown,
            ScrollMethod::NoScroll,
        ] {
            assert_eq!(v.to_string().parse::<ScrollMethod>().ok(), Some(v));
        }
        for v in [AccelProfile::Adaptive, AccelProfile::Flat] {
            assert_eq!(v.to_string().parse::<AccelProfile>().ok(), Some(v));
        }
        assert_invalid_enum::<TapButtonMap>();
        assert_invalid_enum::<ClickMethod>();
        assert_invalid_enum::<ScrollMethod>();
        assert_invalid_enum::<AccelProfile>();
    }

    fn assert_invalid_enum<T: FromStr>() {
        assert!("bogus".parse::<T>().is_err());
    }

    #[test]
    fn in_memory_store_update_and_reload_preserve_state() {
        let initial = InputConfig {
            keyboard: KeyboardConfig {
                layout: "us,de".to_owned(),
                repeat_delay: 50,
                ..KeyboardConfig::default()
            },
            ..InputConfig::default()
        };
        let store = InputConfigStore::in_memory(initial);
        assert_no_backing_files(&store);
        assert_eq!(store.revision(), 1);
        assert_eq!(
            store.snapshot().config.keyboard.repeat_delay,
            MIN_REPEAT_DELAY_MS
        );

        // Reloading an in-memory store with no disk backing is a no-op and preserves state.
        assert_unchanged_reload(&store, 1, "in-memory reload");
        assert_eq!(store.snapshot().config.keyboard.layout, "us,de");

        let updated = store
            .update_user_override(|ov| {
                let cur = ov.cursor.get_or_insert_default();
                cur.theme = Some("Breeze".to_owned());
                cur.size = Some(48);
            })
            .expect("in-memory update");
        assert_eq!(updated.revision, 2);
        assert_cursor(&updated.config.cursor, "Breeze", 48);

        // Setting cursor.theme to empty string clears a lower-layer theme override cleanly.
        let cleared = store
            .update_user_override(|ov| {
                ov.cursor.get_or_insert_default().theme = Some("   ".to_owned());
            })
            .expect("clear cursor theme");
        assert_eq!(cleared.revision, 3);
        assert_eq!(cleared.config.cursor.theme, None);
        assert_eq!(cleared.config.cursor.size, Some(48));

        // Reload still preserves the in-memory snapshot.
        assert_unchanged_reload(&store, 3, "in-memory reload after update");
        assert_eq!(store.snapshot().config.cursor.size, Some(48));
    }

    fn assert_no_backing_files(store: &InputConfigStore) {
        assert_eq!(store.system_path(), None);
        assert_eq!(store.user_path(), None);
    }

    #[test]
    fn toml_pretty_round_trip_and_atomic_write_leaves_no_temp_files() {
        let dir = TempDir::new().expect("tempdir");
        let user_path = dir.path().join("input.toml");
        let store = InputConfigStore::load_from_paths(None, Some(user_path.clone()));
        let snap = store
            .update_user_override(|ov| {
                ov.keyboard.get_or_insert_default().layout = Some("us,jp".to_owned());
                ov.devices.push(DeviceOverrideConfig {
                    match_name: Some("*Trackball*".to_owned()),
                    accel_profile: Some(AccelProfile::Flat),
                    scroll_factor: Some(2.0),
                    ..DeviceOverrideConfig::default()
                });
            })
            .expect("atomic write");

        let rendered = snap
            .config
            .to_toml_string_pretty()
            .expect("pretty serialize InputConfig");
        let reparsed = InputConfig::from_toml_str(&rendered).expect("reparse InputConfig");
        assert_eq!(reparsed, snap.config);

        let entries: Vec<String> = fs::read_dir(dir.path())
            .expect("read_dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["input.toml".to_owned()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&user_path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn update_user_override_normalizes_values_on_disk_and_preserves_empty_cursor_theme() {
        let dir = TempDir::new().expect("tempdir");
        let sys_path = dir.path().join("sys/input.toml");
        let user_path = dir.path().join("user/input.toml");
        fs::create_dir_all(sys_path.parent().expect("sys parent")).expect("mkdir sys");
        fs::write(&sys_path, "[cursor]\ntheme = \"Breeze\"\n").expect("write sys");

        let store = InputConfigStore::load_from_paths(Some(sys_path), Some(user_path.clone()));
        assert_eq!(
            store.snapshot().config.cursor.theme.as_deref(),
            Some("Breeze")
        );

        let snap = store
            .update_user_override(|ov| {
                let kb = ov.keyboard.get_or_insert_default();
                kb.layout = Some("  us,de  ".to_owned());
                kb.repeat_delay = Some(10);
                kb.repeat_rate = Some(999);

                let tp = ov.touchpad.get_or_insert_default();
                tp.accel_speed = Some(f64::NAN);
                tp.scroll_factor = Some(50.0);

                let ptr = ov.pointer.get_or_insert_default();
                ptr.accel_speed = Some(-5.0);
                ptr.scroll_factor = Some(f64::INFINITY);

                let cur = ov.cursor.get_or_insert_default();
                cur.theme = Some("   ".to_owned());
                cur.size = Some(4);

                ov.devices.push(DeviceOverrideConfig {
                    match_name: Some("  *Mouse*  ".to_owned()),
                    accel_speed: Some(f64::NEG_INFINITY),
                    scroll_factor: Some(0.01),
                    calibration_matrix: Some([1.0, f32::NAN, 0.0, 0.0, 1.0, 0.0]),
                    ..DeviceOverrideConfig::default()
                });
            })
            .expect("normalized update_user_override");

        // In-memory snapshot reflects normalized values and clears system cursor.theme.
        assert_eq!(snap.config.cursor.theme, None);
        assert_eq!(snap.config.cursor.size, Some(MIN_CURSOR_SIZE));

        // Persisted TOML on disk must also contain strictly normalized, finite values and an
        // explicit empty `cursor.theme = ""` so reloading continues to clear the system layer.
        let disk_ov =
            InputConfigOverride::from_toml_file(&user_path).expect("parse persisted override");
        let kb = disk_ov.keyboard.expect("keyboard override");
        assert_eq!(kb.layout.as_deref(), Some("us,de"));
        assert_eq!(kb.repeat_delay, Some(MIN_REPEAT_DELAY_MS));
        assert_eq!(kb.repeat_rate, Some(MAX_REPEAT_RATE));

        let tp = disk_ov.touchpad.expect("touchpad override");
        assert_eq!(tp.accel_speed, Some(DEFAULT_ACCEL_SPEED));
        assert_eq!(tp.scroll_factor, Some(MAX_SCROLL_FACTOR));

        let ptr = disk_ov.pointer.expect("pointer override");
        assert_eq!(ptr.accel_speed, Some(MIN_ACCEL_SPEED));
        assert_eq!(ptr.scroll_factor, Some(DEFAULT_SCROLL_FACTOR));

        let cur = disk_ov.cursor.expect("cursor override");
        assert_eq!(cur.theme.as_deref(), Some(""));
        assert_eq!(cur.size, Some(MIN_CURSOR_SIZE));

        assert_persisted_mouse(&disk_ov.devices);
    }

    fn assert_persisted_mouse(devices: &[DeviceOverrideConfig]) {
        assert_eq!(devices.len(), 1);
        let mouse = &devices[0];
        assert_eq!(mouse.match_name.as_deref(), Some("*Mouse*"));
        assert_device_motion(mouse, DEFAULT_ACCEL_SPEED, MIN_SCROLL_FACTOR);
        assert_eq!(mouse.calibration_matrix, None);
    }

    #[test]
    fn non_not_found_read_errors_propagate_without_clobbering() {
        let dir = TempDir::new().expect("tempdir");
        // Point `user_path` at an existing directory so `fs::read_to_string` fails with a
        // non-`NotFound` error (EISDIR) rather than being treated as an absent file.
        let user_dir_as_file = dir.path().join("input.toml");
        fs::create_dir(&user_dir_as_file).expect("mkdir directory at user_path");

        let store = InputConfigStore::load_from_paths(None, Some(user_dir_as_file.clone()));
        assert!(matches!(store.reload(), Err(TokenError::Io { .. })));
        let update = store.update_user_override(|ov| {
            ov.keyboard.get_or_insert_default().layout = Some("de".to_owned());
        });
        assert!(matches!(update, Err(TokenError::Io { .. })));
        assert!(user_dir_as_file.is_dir());
    }
}
