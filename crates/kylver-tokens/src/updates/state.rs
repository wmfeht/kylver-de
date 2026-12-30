// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

use super::build_info::BuildInfo;
use super::install_source::InstallSource;
use super::version::{BuildKind, Channel};

pub const UPDATE_CHECK_CACHE_FILENAME: &str = "update-check.toml";
pub const RELEASE_NOTES_CACHE_FILENAME: &str = "release-notes.toml";
pub const UPDATE_STATE_FILENAME: &str = "update-state.toml";

const fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatesConfig {
    pub auto_check: bool,
    #[serde(default = "default_true")]
    pub notify: bool,
    #[serde(default = "default_true")]
    pub show_indicator: bool,
    pub channel: Channel,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self {
            auto_check: false,
            notify: true,
            show_indicator: true,
            channel: Channel::Stable,
        }
    }
}

impl UpdatesConfig {
    #[must_use]
    pub const fn normalized(self) -> Self {
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_notified_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_installed_tag: Option<String>,
}

impl UpdateState {
    #[must_use]
    pub fn is_skipped(&self, tag: &str) -> bool {
        self.skipped_tag.as_deref() == Some(tag)
    }

    #[must_use]
    pub fn was_notified(&self, tag: &str) -> bool {
        self.last_notified_tag.as_deref() == Some(tag)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum UpdateNetworkError {
    Status { code: u16 },
    Timeout,
    Offline,
    Transport { detail: String },
}

impl UpdateNetworkError {
    #[must_use]
    pub fn user_message(&self) -> String {
        match self {
            Self::Status { code: 403 | 429 } => "GitHub API rate limit reached".to_owned(),
            Self::Status { code } => format!("Update server returned HTTP {code}"),
            Self::Timeout => "Update check timed out".to_owned(),
            Self::Offline => "No network connection".to_owned(),
            Self::Transport { detail } => format!("Network request failed: {detail}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedRelease {
    pub tag: String,
    pub draft: bool,
    pub prerelease: bool,
    #[serde(default)]
    pub has_signed_manifest: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckCache {
    pub channel: String,
    pub checked_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default)]
    pub releases: Vec<CachedRelease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<UpdateNetworkError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_unix_secs: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedReleaseNotes {
    pub tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableReleaseInfo {
    pub version: String,
    pub tag: String,
    pub url: String,
    pub kind: BuildKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub returns_to_stable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum UpdateCheckStatus {
    #[default]
    Idle,
    Disabled,
    Checking,
    UpToDate,
    Available {
        release: Box<AvailableReleaseInfo>,
    },
    Failed {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSnapshot {
    pub build_info: BuildInfo,
    pub install_source: InstallSource,
    pub binary_replaced_on_disk: bool,
    pub effective_channel: Channel,
    pub status: UpdateCheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_unix_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_succeeded_unix_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_release_notes: Option<String>,
}

impl Default for UpdateSnapshot {
    fn default() -> Self {
        let build_info = BuildInfo::current();
        let status = if build_info.updater_enabled {
            UpdateCheckStatus::Idle
        } else {
            UpdateCheckStatus::Disabled
        };
        Self {
            build_info,
            install_source: InstallSource::Unmanaged,
            binary_replaced_on_disk: false,
            effective_channel: Channel::Stable,
            status,
            last_checked_unix_secs: None,
            last_succeeded_unix_secs: None,
            skipped_tag: None,
            current_release_notes: None,
        }
    }
}

impl UpdateSnapshot {
    #[must_use]
    pub fn available_release(&self) -> Option<&AvailableReleaseInfo> {
        match &self.status {
            UpdateCheckStatus::Available { release } => Some(release),
            _ => None,
        }
    }

    #[must_use]
    pub fn has_visible_update(&self) -> bool {
        let Some(release) = self.available_release() else {
            return false;
        };
        self.build_info.updater_enabled && self.skipped_tag.as_deref() != Some(release.tag.as_str())
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ShellUpdatesOnly {
    updates: UpdatesConfig,
}

#[must_use]
pub fn parse_update_state_toml(raw: &str) -> Option<UpdateState> {
    toml::from_str(raw).ok()
}

pub fn render_update_state_toml(state: &UpdateState) -> Result<String, toml::ser::Error> {
    let mut rendered = toml::to_string_pretty(state)?;
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
}

#[must_use]
pub fn parse_update_check_cache_toml(raw: &str) -> Option<UpdateCheckCache> {
    toml::from_str(raw).ok()
}

#[must_use]
pub fn parse_shell_updates_config_toml(raw: &str) -> Option<UpdatesConfig> {
    toml::from_str::<ShellUpdatesOnly>(raw)
        .ok()
        .map(|s| s.updates.normalized())
}
