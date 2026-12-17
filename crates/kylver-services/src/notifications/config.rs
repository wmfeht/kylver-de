// SPDX-License-Identifier: MIT

//! Notification configuration, defaults, and bounds.

use serde::{Deserialize, Serialize};

/// Default notification toast card width in logical pixels.
pub const DEFAULT_NOTIFICATION_WIDTH: u32 = 344;
/// Minimum allowed toast width in logical pixels.
pub const MIN_NOTIFICATION_WIDTH: u32 = 300;
/// Maximum allowed toast width in logical pixels.
pub const MAX_NOTIFICATION_WIDTH: u32 = 440;
/// Default maximum simultaneously visible toast cards.
pub const DEFAULT_NOTIFICATION_MAX_VISIBLE: usize = 4;
/// Minimum allowed visible toast card count.
pub const MIN_NOTIFICATION_MAX_VISIBLE: usize = 1;
/// Maximum allowed visible toast card count.
pub const MAX_NOTIFICATION_MAX_VISIBLE: usize = 8;
/// Default auto-expiry timeout for normal-urgency notifications (ms).
pub const DEFAULT_NOTIFICATION_TIMEOUT_MS: u32 = 8_000;
/// Default auto-expiry timeout for low-urgency notifications (ms).
pub const DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS: u32 = 5_000;
/// Default auto-expiry timeout for critical notifications (`0` = sticky).
pub const DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS: u32 = 0;
/// Minimum clamped auto-expiry timeout (ms).
pub const MIN_NOTIFICATION_TIMEOUT_MS: u32 = 1_000;
/// Maximum clamped auto-expiry timeout (ms).
pub const MAX_NOTIFICATION_TIMEOUT_MS: u32 = 30_000;
/// Default persistent Notification Center history capacity.
pub const DEFAULT_NOTIFICATION_HISTORY_LIMIT: usize = 100;
/// Minimum allowed history capacity.
pub const MIN_NOTIFICATION_HISTORY_LIMIT: usize = 20;
/// Maximum allowed history capacity.
pub const MAX_NOTIFICATION_HISTORY_LIMIT: usize = 500;

const fn default_true() -> bool {
    true
}

const fn default_notif_width() -> u32 {
    DEFAULT_NOTIFICATION_WIDTH
}

const fn default_notif_max_visible() -> usize {
    DEFAULT_NOTIFICATION_MAX_VISIBLE
}

const fn default_notif_timeout_ms() -> u32 {
    DEFAULT_NOTIFICATION_TIMEOUT_MS
}

const fn default_notif_low_timeout_ms() -> u32 {
    DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS
}

const fn default_notif_critical_timeout_ms() -> u32 {
    DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS
}

const fn default_notif_history_limit() -> usize {
    DEFAULT_NOTIFICATION_HISTORY_LIMIT
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Screen corner or edge where notification toast cards are anchored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationAnchor {
    /// Top-right screen corner.
    #[default]
    TopRight,
    /// Top-center screen edge.
    TopCenter,
    /// Top-left screen corner.
    TopLeft,
    /// Bottom-right screen corner.
    BottomRight,
    /// Bottom-center screen edge.
    BottomCenter,
    /// Bottom-left screen corner.
    BottomLeft,
}

impl NotificationAnchor {
    /// All six supported toast anchor positions.
    pub const ALL: [Self; 6] = [
        Self::TopRight,
        Self::TopCenter,
        Self::TopLeft,
        Self::BottomRight,
        Self::BottomCenter,
        Self::BottomLeft,
    ];

    /// Returns `true` when toasts stack downward from the top edge.
    #[must_use]
    pub const fn is_top(self) -> bool {
        matches!(self, Self::TopRight | Self::TopCenter | Self::TopLeft)
    }

    /// Returns `true` when toasts stack upward from the bottom edge.
    #[must_use]
    pub const fn is_bottom(self) -> bool {
        !self.is_top()
    }
}

/// Freedesktop notification urgency level (`0 = low`, `1 = normal`, `2 = critical`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationUrgency {
    /// Low urgency (`0`).
    Low,
    /// Normal urgency (`1`).
    #[default]
    Normal,
    /// Critical urgency (`2`).
    Critical,
}

impl NotificationUrgency {
    /// Converts a Freedesktop D-Bus `urgency` byte (`0`, `1`, `2`) into [`Self`].
    #[must_use]
    pub const fn from_dbus_byte(raw: u8) -> Self {
        match raw {
            0 => Self::Low,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }

    /// Converts [`Self`] into its Freedesktop D-Bus `urgency` byte (`0`, `1`, `2`).
    #[must_use]
    pub const fn as_dbus_byte(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::Normal => 1,
            Self::Critical => 2,
        }
    }
}

/// Ordered per-app / pattern notification matching rule.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRule {
    /// Case-insensitive glob matched against `app_name`.
    #[serde(default, alias = "app_name", skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    /// Case-insensitive glob matched against `desktop-entry`.
    #[serde(
        default,
        alias = "desktop_entry",
        skip_serializing_if = "Option::is_none"
    )]
    pub desktop_entry: Option<String>,
    /// Case-insensitive glob matched against Freedesktop `category`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Exact urgency filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency: Option<NotificationUrgency>,
    /// Case-insensitive substring matched against `summary`.
    #[serde(
        default,
        alias = "summary_contains",
        skip_serializing_if = "Option::is_none"
    )]
    pub summary_contains: Option<String>,
    /// Drop matching notifications silently.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mute: bool,
    /// Drop matching notifications without recording history.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore: bool,
    /// Allow matching notifications to show even during DND or fullscreen quiet.
    #[serde(default, alias = "bypass_dnd", skip_serializing_if = "is_false")]
    pub bypass_dnd: bool,
    /// Optional explicit auto-expiry timeout override (`Some(0)` = never expire).
    #[serde(default, alias = "timeout_ms", skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
    /// Optional urgency override applied to matching notifications.
    #[serde(
        default,
        alias = "urgency_override",
        skip_serializing_if = "Option::is_none"
    )]
    pub urgency_override: Option<NotificationUrgency>,
}

/// Native notification daemon & toast overlay configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationsConfig {
    /// Screen corner/edge anchor for toast cards.
    #[serde(default)]
    pub anchor: NotificationAnchor,
    /// Toast card width in logical pixels (`300..=440`).
    #[serde(default = "default_notif_width")]
    pub width: u32,
    /// Maximum simultaneously visible toast cards (`1..=8`).
    #[serde(default = "default_notif_max_visible", alias = "max_visible")]
    pub max_visible: usize,
    /// Default auto-expiry timeout for normal notifications in ms.
    #[serde(default = "default_notif_timeout_ms", alias = "default_timeout_ms")]
    pub default_timeout_ms: u32,
    /// Default auto-expiry timeout for low-urgency notifications in ms.
    #[serde(default = "default_notif_low_timeout_ms", alias = "low_timeout_ms")]
    pub low_timeout_ms: u32,
    /// Default auto-expiry timeout for critical notifications in ms (`0` = sticky).
    #[serde(
        default = "default_notif_critical_timeout_ms",
        alias = "critical_timeout_ms"
    )]
    pub critical_timeout_ms: u32,
    /// Whether hovering over toast cards pauses auto-expiry countdowns.
    #[serde(default = "default_true", alias = "pause_on_hover")]
    pub pause_on_hover: bool,
    /// Whether non-critical toasts are silenced while a fullscreen window is active.
    #[serde(default = "default_true", alias = "quiet_on_fullscreen")]
    pub quiet_on_fullscreen: bool,
    /// Whether critical notifications bypass Do Not Disturb.
    #[serde(default = "default_true", alias = "critical_bypasses_dnd")]
    pub critical_bypasses_dnd: bool,
    /// Whether Notification Center groups history entries by application.
    #[serde(default = "default_true", alias = "group_by_app")]
    pub group_by_app: bool,
    /// Whether alert chimes are enabled for visible toasts.
    #[serde(default, alias = "sound_enabled")]
    pub sound_enabled: bool,
    /// Maximum number of persistent Notification Center history records (`20..=500`).
    #[serde(default = "default_notif_history_limit", alias = "history_limit")]
    pub history_limit: usize,
    /// Whether non-transient history is persisted across restarts.
    #[serde(default = "default_true", alias = "persist_history")]
    pub persist_history: bool,
    /// Configured list of muted app names / globs.
    #[serde(default, alias = "muted_apps")]
    pub muted_apps: Vec<String>,
    /// Ordered matching rules evaluated top-to-bottom.
    #[serde(default)]
    pub rules: Vec<NotificationRule>,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            anchor: NotificationAnchor::TopRight,
            width: DEFAULT_NOTIFICATION_WIDTH,
            max_visible: DEFAULT_NOTIFICATION_MAX_VISIBLE,
            default_timeout_ms: DEFAULT_NOTIFICATION_TIMEOUT_MS,
            low_timeout_ms: DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS,
            critical_timeout_ms: DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS,
            pause_on_hover: true,
            quiet_on_fullscreen: true,
            critical_bypasses_dnd: true,
            group_by_app: true,
            sound_enabled: false,
            history_limit: DEFAULT_NOTIFICATION_HISTORY_LIMIT,
            persist_history: true,
            muted_apps: Vec::new(),
            rules: Vec::new(),
        }
    }
}

impl NotificationsConfig {
    /// Returns a copy with all numeric knobs clamped to their approved safe bounds.
    #[must_use]
    pub fn clamped(&self) -> Self {
        let mut out = self.clone();
        out.width = out
            .width
            .clamp(MIN_NOTIFICATION_WIDTH, MAX_NOTIFICATION_WIDTH);
        out.max_visible = out
            .max_visible
            .clamp(MIN_NOTIFICATION_MAX_VISIBLE, MAX_NOTIFICATION_MAX_VISIBLE);
        out.default_timeout_ms = out
            .default_timeout_ms
            .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS);
        out.low_timeout_ms = out
            .low_timeout_ms
            .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS);
        out.critical_timeout_ms = if out.critical_timeout_ms == 0 {
            0
        } else {
            out.critical_timeout_ms
                .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS)
        };
        out.history_limit = out.history_limit.clamp(
            MIN_NOTIFICATION_HISTORY_LIMIT,
            MAX_NOTIFICATION_HISTORY_LIMIT,
        );
        out
    }
}
