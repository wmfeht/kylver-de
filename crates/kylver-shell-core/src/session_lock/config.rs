// SPDX-License-Identifier: MIT

//! Lock policy, theme and system metadata.

use std::path::PathBuf;

use kylver_services::{
    BatterySnapshot, LockConfig, current_display_name, current_username, discover_user_avatar,
};
use kylver_tokens::SemanticTokens;

use super::LockMediaInfo;

/// Resolves the local system hostname safely without FFI (`gethostname`).
#[must_use]
pub fn current_hostname() -> String {
    for path in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !trimmed.contains('\0') {
                return trimmed.to_owned();
            }
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

/// Live configuration bundle passed to [`super::NativeSessionLocker`].
#[derive(Clone, Debug)]
pub struct LockRuntimeConfig {
    /// Active Kylver semantic design tokens (drives dark/light look, typography, roundness).
    pub tokens: SemanticTokens,
    /// `[lock]` policy and widget visibility flags from `shell.toml`.
    pub lock_config: LockConfig,
    /// Optional wallpaper image path to blur and composite behind the lock screen.
    pub wallpaper_path: Option<PathBuf>,
    /// Target login username passed to Linux-PAM.
    pub username: String,
    /// Human-readable display name shown on the auth card.
    pub display_name: String,
    /// System hostname displayed in `username@hostname`.
    pub hostname: String,
    /// Optional path to the user's avatar image (`~/.face` or AccountsService icon).
    pub avatar_path: Option<PathBuf>,
    /// Initial battery telemetry (`!is_present` hides battery pill on desktops).
    pub battery: BatterySnapshot,
    /// Optional currently playing media track summary.
    pub media: Option<LockMediaInfo>,
    /// Initial keyboard layout short code before XKB keymap group reporting arrives.
    pub initial_xkb_layout: String,
    /// Optional resolved active window decoration pack snapshot for auth-card chrome inheritance.
    pub decoration: Option<kylver_services::ShellDecorationSnapshot>,
}

impl Default for LockRuntimeConfig {
    fn default() -> Self {
        let tokens = SemanticTokens::dark_default();
        let wallpaper_path = tokens.wallpaper.as_deref().map(PathBuf::from);
        let username = current_username().unwrap_or_else(|| "user".to_owned());
        let display_name = current_display_name().unwrap_or_else(|| username.clone());
        let avatar_path = discover_user_avatar(&username);
        Self {
            tokens,
            lock_config: LockConfig::default(),
            wallpaper_path,
            username,
            display_name,
            hostname: current_hostname(),
            avatar_path,
            battery: BatterySnapshot::default(),
            media: None,
            initial_xkb_layout: "US".to_owned(),
            decoration: None,
        }
    }
}

impl LockRuntimeConfig {
    /// Builds a [`LockRuntimeConfig`] populated from resolved theme tokens, `[lock]` config,
    /// battery telemetry, media summary, and current POSIX user/host metadata.
    #[must_use]
    pub fn from_system(
        tokens: SemanticTokens,
        lock_config: LockConfig,
        battery: BatterySnapshot,
        media: Option<LockMediaInfo>,
    ) -> Self {
        let wallpaper_path = tokens
            .wallpaper
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let username = current_username().unwrap_or_else(|| "user".to_owned());
        let display_name = current_display_name().unwrap_or_else(|| username.clone());
        let avatar_path = discover_user_avatar(&username);
        Self {
            tokens,
            lock_config,
            wallpaper_path,
            username,
            display_name,
            hostname: current_hostname(),
            avatar_path,
            battery,
            media,
            initial_xkb_layout: "US".to_owned(),
            decoration: None,
        }
    }

    /// Attaches a resolved active window decoration pack snapshot to this lock screen runtime.
    #[must_use]
    pub fn with_decoration(
        mut self,
        decoration: Option<kylver_services::ShellDecorationSnapshot>,
    ) -> Self {
        self.decoration = decoration;
        self
    }
}
