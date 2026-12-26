// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

pub const DEFAULT_NOTIFICATION_WIDTH: u32 = 344;
pub const MIN_NOTIFICATION_WIDTH: u32 = 300;
pub const MAX_NOTIFICATION_WIDTH: u32 = 440;
pub const DEFAULT_NOTIFICATION_MAX_VISIBLE: usize = 4;
pub const MIN_NOTIFICATION_MAX_VISIBLE: usize = 1;
pub const MAX_NOTIFICATION_MAX_VISIBLE: usize = 8;
pub const DEFAULT_NOTIFICATION_TIMEOUT_MS: u32 = 8_000;
pub const DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS: u32 = 5_000;
pub const DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS: u32 = 0;
pub const MIN_NOTIFICATION_TIMEOUT_MS: u32 = 1_000;
pub const MAX_NOTIFICATION_TIMEOUT_MS: u32 = 30_000;
pub const DEFAULT_NOTIFICATION_HISTORY_LIMIT: usize = 100;
pub const MIN_NOTIFICATION_HISTORY_LIMIT: usize = 20;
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationAnchor {
    #[default]
    TopRight,
    TopCenter,
    TopLeft,
    BottomRight,
    BottomCenter,
    BottomLeft,
}

impl NotificationAnchor {
    pub const ALL: [Self; 6] = [
        Self::TopRight,
        Self::TopCenter,
        Self::TopLeft,
        Self::BottomRight,
        Self::BottomCenter,
        Self::BottomLeft,
    ];

    #[must_use]
    pub const fn is_top(self) -> bool {
        matches!(self, Self::TopRight | Self::TopCenter | Self::TopLeft)
    }

    #[must_use]
    pub const fn is_bottom(self) -> bool {
        !self.is_top()
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationUrgency {
    Low,
    #[default]
    Normal,
    Critical,
}

impl NotificationUrgency {
    #[must_use]
    pub const fn from_dbus_byte(raw: u8) -> Self {
        match raw {
            0 => Self::Low,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }

    #[must_use]
    pub const fn as_dbus_byte(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::Normal => 1,
            Self::Critical => 2,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRule {
    #[serde(default, alias = "app_name", skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(
        default,
        alias = "desktop_entry",
        skip_serializing_if = "Option::is_none"
    )]
    pub desktop_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency: Option<NotificationUrgency>,
    #[serde(
        default,
        alias = "summary_contains",
        skip_serializing_if = "Option::is_none"
    )]
    pub summary_contains: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mute: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore: bool,
    #[serde(default, alias = "bypass_dnd", skip_serializing_if = "is_false")]
    pub bypass_dnd: bool,
    #[serde(default, alias = "timeout_ms", skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
    #[serde(
        default,
        alias = "urgency_override",
        skip_serializing_if = "Option::is_none"
    )]
    pub urgency_override: Option<NotificationUrgency>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationsConfig {
    #[serde(default)]
    pub anchor: NotificationAnchor,
    #[serde(default = "default_notif_width")]
    pub width: u32,
    #[serde(default = "default_notif_max_visible", alias = "max_visible")]
    pub max_visible: usize,
    #[serde(default = "default_notif_timeout_ms", alias = "default_timeout_ms")]
    pub default_timeout_ms: u32,
    #[serde(default = "default_notif_low_timeout_ms", alias = "low_timeout_ms")]
    pub low_timeout_ms: u32,
    #[serde(
        default = "default_notif_critical_timeout_ms",
        alias = "critical_timeout_ms"
    )]
    pub critical_timeout_ms: u32,
    #[serde(default = "default_true", alias = "pause_on_hover")]
    pub pause_on_hover: bool,
    #[serde(default = "default_true", alias = "quiet_on_fullscreen")]
    pub quiet_on_fullscreen: bool,
    #[serde(default = "default_true", alias = "critical_bypasses_dnd")]
    pub critical_bypasses_dnd: bool,
    #[serde(default = "default_true", alias = "group_by_app")]
    pub group_by_app: bool,
    #[serde(default, alias = "sound_enabled")]
    pub sound_enabled: bool,
    #[serde(default = "default_notif_history_limit", alias = "history_limit")]
    pub history_limit: usize,
    #[serde(default = "default_true", alias = "persist_history")]
    pub persist_history: bool,
    #[serde(default, alias = "muted_apps")]
    pub muted_apps: Vec<String>,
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
