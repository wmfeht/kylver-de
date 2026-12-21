// SPDX-License-Identifier: MIT

//! Lock policy, theme and system metadata.

use std::collections::BTreeMap;
use std::path::PathBuf;

use kylver_services::{
    BatterySnapshot, LockConfig, current_display_name, current_username, discover_user_avatar,
};
use kylver_tokens::{NormalizedRect, SemanticTokens, WallpaperFit};

use super::LockMediaInfo;

#[derive(Clone, Debug, PartialEq)]
pub struct LockOutputWallpaper {
    pub path: PathBuf,
    pub fit: WallpaperFit,
    pub span_crop: Option<NormalizedRect>,
    pub span_bbox_size: Option<(f64, f64)>,
}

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
    pub wallpaper_fit: WallpaperFit,
    pub output_wallpapers: BTreeMap<String, LockOutputWallpaper>,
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
        let wallpaper_fit = tokens.wallpaper_fit;
        let username = current_username().unwrap_or_else(|| "user".to_owned());
        let display_name = current_display_name().unwrap_or_else(|| username.clone());
        let avatar_path = discover_user_avatar(&username);
        Self {
            tokens,
            lock_config: LockConfig::default(),
            wallpaper_path,
            wallpaper_fit,
            output_wallpapers: BTreeMap::new(),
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
        let wallpaper_fit = tokens.wallpaper_fit;
        let username = current_username().unwrap_or_else(|| "user".to_owned());
        let display_name = current_display_name().unwrap_or_else(|| username.clone());
        let avatar_path = discover_user_avatar(&username);
        Self {
            tokens,
            lock_config,
            wallpaper_path,
            wallpaper_fit,
            output_wallpapers: BTreeMap::new(),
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

    pub fn apply_wallpaper_status_from_ipc(&mut self) {
        if let Ok(kylver_protocol::ipc::ControlResponse::Ok {
            data: Some(data), ..
        }) = kylver_protocol::ipc::send_request(
            &kylver_protocol::ipc::default_socket_path(),
            &kylver_protocol::ipc::ControlRequest::Wallpaper {
                command: kylver_protocol::ipc::WallpaperCommand::Get,
            },
        ) {
            self.apply_wallpaper_status_json(&data);
        }
    }

    pub fn apply_wallpaper_status_json(&mut self, data: &serde_json::Value) {
        let Some(outputs) = data.get("outputs").and_then(serde_json::Value::as_array) else {
            return;
        };
        for item in outputs {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(name) = obj
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(path) = obj
                .get("path")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let fit = obj
                .get("fit")
                .and_then(serde_json::Value::as_str)
                .and_then(WallpaperFit::parse_str)
                .unwrap_or(self.wallpaper_fit);
            let span_crop = parse_crop_rect(obj.get("crop"));
            let span_bbox_size = parse_bbox_size(obj.get("bbox"));
            self.output_wallpapers.insert(
                name.to_owned(),
                LockOutputWallpaper {
                    path: PathBuf::from(path),
                    fit,
                    span_crop,
                    span_bbox_size,
                },
            );
        }
    }

    #[must_use]
    pub fn with_output_wallpaper(
        mut self,
        output_name: impl Into<String>,
        wallpaper: LockOutputWallpaper,
    ) -> Self {
        self.output_wallpapers.insert(output_name.into(), wallpaper);
        self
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

fn parse_crop_rect(value: Option<&serde_json::Value>) -> Option<NormalizedRect> {
    let obj = value?.as_object()?;
    let get = |key: &str| {
        obj.get(key)
            .and_then(serde_json::Value::as_f64)
            .map(|v| v as f32)
    };
    Some(NormalizedRect::new(get("x")?, get("y")?, get("width")?, get("height")?).clamped())
}

fn parse_bbox_size(value: Option<&serde_json::Value>) -> Option<(f64, f64)> {
    let obj = value?.as_object()?;
    let w = obj.get("width").and_then(serde_json::Value::as_f64)?;
    let h = obj.get("height").and_then(serde_json::Value::as_f64)?;
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
}
