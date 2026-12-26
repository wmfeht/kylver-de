// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use crate::error::{HostError, HostResult};
use crate::ext_manifest::ExtensionCapability;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OverlayInputMode {
    None,
    Regions,
    All,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiCommand {
    TogglePanel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    OpenPanel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    ClosePanel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel_id: Option<String>,
    },
    TogglePopup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        popup_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    OpenPopup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        popup_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    ClosePopup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        popup_id: Option<String>,
    },
    OpenModal {
        modal_id: String,
        #[serde(default)]
        args: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    ToggleModal {
        modal_id: String,
        #[serde(default)]
        args: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    CloseModal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        modal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    SetOverlay {
        visible: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    SetInputMode {
        mode: OverlayInputMode,
    },
    ClipboardCopy {
        text: String,
    },
    ClipboardRead,
    ShowTooltip {
        text: String,
    },
    HideTooltip,
    Custom {
        name: String,
        #[serde(default)]
        payload: serde_json::Value,
    },
}

pub const MIN_EVERY_MS: u64 = 1000;
pub const MIN_WALL_CLOCK_MS: u64 = 1000;
pub const MIN_AFTER_MS: u64 = 50;
pub const MAX_TIMER_MS: u64 = 7 * 86_400_000;
pub const MAX_TIMERS_PER_EXT: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimerSpec {
    AfterMs { delay_ms: u64, topic: String },
    EveryMs { interval_ms: u64, topic: String },
    WallClock { step_ms: u64, topic: String },
}

impl TimerSpec {
    #[must_use]
    pub fn clamp_with_warn(self, ext_id: &str) -> Self {
        match self {
            Self::AfterMs { delay_ms, topic } => {
                let clamped = delay_ms.clamp(MIN_AFTER_MS, MAX_TIMER_MS);
                if clamped != delay_ms {
                    tracing::warn!(
                        extension = %ext_id,
                        topic = %topic,
                        requested_ms = delay_ms,
                        clamped_ms = clamped,
                        "clamping shell.timer.after_ms delay to policy bounds"
                    );
                }
                Self::AfterMs {
                    delay_ms: clamped,
                    topic,
                }
            }
            Self::EveryMs { interval_ms, topic } => {
                let clamped = interval_ms.clamp(MIN_EVERY_MS, MAX_TIMER_MS);
                if clamped != interval_ms {
                    tracing::warn!(
                        extension = %ext_id,
                        topic = %topic,
                        requested_ms = interval_ms,
                        clamped_ms = clamped,
                        "clamping shell.timer.every_ms interval to policy bounds"
                    );
                }
                Self::EveryMs {
                    interval_ms: clamped,
                    topic,
                }
            }
            Self::WallClock { step_ms, topic } => {
                let clamped = step_ms.clamp(MIN_WALL_CLOCK_MS, MAX_TIMER_MS);
                if clamped != step_ms {
                    tracing::warn!(
                        extension = %ext_id,
                        topic = %topic,
                        requested_ms = step_ms,
                        clamped_ms = clamped,
                        "clamping shell.timer.wall_clock step to policy bounds"
                    );
                }
                Self::WallClock {
                    step_ms: clamped,
                    topic,
                }
            }
        }
    }

    #[must_use]
    pub fn topic(&self) -> &str {
        match self {
            Self::AfterMs { topic, .. }
            | Self::EveryMs { topic, .. }
            | Self::WallClock { topic, .. } => topic,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XdgPaths {
    pub home: String,
    pub config_home: String,
    pub state_home: String,
    pub cache_home: String,
    pub data_home: String,
    pub runtime_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunRequest {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub stdin: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSpawnRequest {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub detached: bool,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub line_topic: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpRequest {
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceDomain {
    Compositor,
    Theme,
    Clock,
    Config,
    Launcher,
    Tray,
    Media,
    Network,
    Power,
    PipeWire,
    Idle,
    Fcitx5,
    Bluetooth,
    Clipboard,
    Notifications,
    Capture,
    Polkit,
    Portal,
    Lock,
}

impl ServiceDomain {
    #[must_use]
    pub const fn required_capability(self) -> ExtensionCapability {
        match self {
            Self::Compositor => ExtensionCapability::Compositor,
            Self::Theme => ExtensionCapability::Theme,
            Self::Clock => ExtensionCapability::Clock,
            Self::Config => ExtensionCapability::Config,
            Self::Launcher => ExtensionCapability::Launcher,
            Self::Tray => ExtensionCapability::Tray,
            Self::Media => ExtensionCapability::Media,
            Self::Network => ExtensionCapability::Network,
            Self::Power => ExtensionCapability::Power,
            Self::PipeWire => ExtensionCapability::PipeWire,
            Self::Idle => ExtensionCapability::Idle,
            Self::Fcitx5 => ExtensionCapability::Fcitx5,
            Self::Bluetooth => ExtensionCapability::Bluetooth,
            Self::Clipboard => ExtensionCapability::Clipboard,
            Self::Notifications => ExtensionCapability::Notifications,
            Self::Capture => ExtensionCapability::Capture,
            Self::Polkit => ExtensionCapability::Polkit,
            Self::Portal => ExtensionCapability::Portal,
            Self::Lock => ExtensionCapability::Lock,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.required_capability().as_str()
    }
}

pub trait HostBridge: Send + Sync + 'static {
    fn config_get(&self, _ext_id: &str) -> HostResult<serde_json::Value> {
        Ok(serde_json::Value::Object(serde_json::Map::new()))
    }

    fn config_update_self(
        &self,
        _ext_id: &str,
        _patch: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported("config_update_self".to_owned()))
    }

    fn theme_tokens(&self) -> HostResult<serde_json::Value> {
        Ok(serde_json::Value::Object(serde_json::Map::new()))
    }

    fn ui_command(&self, _ext_id: &str, _command: UiCommand) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported("ui_command".to_owned()))
    }

    fn ipc_register(&self, _ext_id: &str, _target: &str) -> HostResult<()> {
        Ok(())
    }

    fn ipc_call(
        &self,
        _ext_id: &str,
        target: &str,
        action: &str,
        _args: Vec<serde_json::Value>,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(format!(
            "ipc_call({target}, {action})"
        )))
    }

    fn timer_schedule(&self, _ext_id: &str, _spec: TimerSpec) -> HostResult<String> {
        Err(HostError::Unsupported("timer_schedule".to_owned()))
    }

    fn timer_cancel(&self, _ext_id: &str, _timer_id: &str) -> HostResult<bool> {
        Err(HostError::Unsupported("timer_cancel".to_owned()))
    }

    fn timer_cancel_all(&self, _ext_id: &str) -> HostResult<usize> {
        Ok(0)
    }

    fn fs_read(&self, _ext_id: &str, _path: &str) -> HostResult<String> {
        Err(HostError::Unsupported("fs_read".to_owned()))
    }

    fn fs_read_bytes(&self, ext_id: &str, path: &str) -> HostResult<Vec<u8>> {
        self.fs_read(ext_id, path).map(String::into_bytes)
    }

    fn fs_write_atomic(&self, _ext_id: &str, _path: &str, _data: &[u8]) -> HostResult<()> {
        Err(HostError::Unsupported("fs_write_atomic".to_owned()))
    }

    fn fs_exists(&self, _ext_id: &str, _path: &str) -> HostResult<bool> {
        Err(HostError::Unsupported("fs_exists".to_owned()))
    }

    fn fs_watch(&self, _ext_id: &str, _path: &str, _topic: &str) -> HostResult<String> {
        Err(HostError::Unsupported("fs_watch".to_owned()))
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths::default())
    }

    fn process_run(
        &self,
        _ext_id: &str,
        _request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        Err(HostError::Unsupported("process_run".to_owned()))
    }

    fn process_spawn(&self, _ext_id: &str, _request: ProcessSpawnRequest) -> HostResult<u32> {
        Err(HostError::Unsupported("process_spawn".to_owned()))
    }

    fn http_get(&self, _ext_id: &str, _request: HttpRequest) -> HostResult<HttpResponse> {
        Err(HostError::Unsupported("http_get".to_owned()))
    }

    fn http_download_cached(
        &self,
        _ext_id: &str,
        _url: &str,
        _ttl_secs: u64,
    ) -> HostResult<String> {
        Err(HostError::Unsupported("http_download_cached".to_owned()))
    }

    fn socket_tcp_connect(
        &self,
        _ext_id: &str,
        _host: &str,
        _port: u16,
        _nodelay: bool,
    ) -> HostResult<String> {
        Err(HostError::Unsupported("socket_tcp_connect".to_owned()))
    }

    fn socket_tcp_send_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _bytes: &[u8],
    ) -> HostResult<usize> {
        Err(HostError::Unsupported("socket_tcp_send_bytes".to_owned()))
    }

    fn socket_tcp_recv_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _max_bytes: usize,
        _timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        Err(HostError::Unsupported("socket_tcp_recv_bytes".to_owned()))
    }

    fn socket_tcp_close(&self, _ext_id: &str, _handle: &str) -> HostResult<()> {
        Err(HostError::Unsupported("socket_tcp_close".to_owned()))
    }

    fn socket_unix_connect(&self, _ext_id: &str, _path: &str) -> HostResult<String> {
        Err(HostError::Unsupported("socket_unix_connect".to_owned()))
    }

    fn socket_unix_send_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _bytes: &[u8],
    ) -> HostResult<usize> {
        Err(HostError::Unsupported("socket_unix_send_bytes".to_owned()))
    }

    fn socket_unix_recv_bytes(
        &self,
        _ext_id: &str,
        _handle: &str,
        _max_bytes: usize,
        _timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        Err(HostError::Unsupported("socket_unix_recv_bytes".to_owned()))
    }

    fn socket_unix_close(&self, _ext_id: &str, _handle: &str) -> HostResult<()> {
        Err(HostError::Unsupported("socket_unix_close".to_owned()))
    }

    fn tz_query(
        &self,
        _ext_id: &str,
        action: &str,
        _params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(format!("tz_query({action})")))
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        _params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(format!(
            "service.{}.{}",
            domain.as_str(),
            method
        )))
    }

    fn compositor_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Compositor, method, params)
    }

    fn theme_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Theme, method, params)
    }

    fn clock_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Clock, method, params)
    }

    fn config_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Config, method, params)
    }

    fn launcher_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Launcher, method, params)
    }

    fn tray_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Tray, method, params)
    }

    fn media_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Media, method, params)
    }

    fn network_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Network, method, params)
    }

    fn power_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Power, method, params)
    }

    fn pipewire_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::PipeWire, method, params)
    }

    fn idle_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Idle, method, params)
    }

    fn fcitx5_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Fcitx5, method, params)
    }

    fn bluetooth_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Bluetooth, method, params)
    }

    fn clipboard_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Clipboard, method, params)
    }

    fn notifications_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Notifications, method, params)
    }

    fn capture_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Capture, method, params)
    }

    fn polkit_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Polkit, method, params)
    }

    fn portal_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Portal, method, params)
    }

    fn lock_call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> HostResult<serde_json::Value> {
        self.service_call(ext_id, ServiceDomain::Lock, method, params)
    }

    fn notifications_status(&self, _ext_id: &str) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported("notifications_status".to_owned()))
    }

    fn notifications_list_active(&self, _ext_id: &str) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(
            "notifications_list_active".to_owned(),
        ))
    }

    fn notifications_list_history(
        &self,
        _ext_id: &str,
        _limit: Option<usize>,
    ) -> HostResult<serde_json::Value> {
        Err(HostError::Unsupported(
            "notifications_list_history".to_owned(),
        ))
    }

    fn notifications_is_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_is_dnd".to_owned()))
    }

    fn notifications_set_dnd(&self, _ext_id: &str, _enabled: bool) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_set_dnd".to_owned()))
    }

    fn notifications_toggle_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Err(HostError::Unsupported(
            "notifications_toggle_dnd".to_owned(),
        ))
    }

    fn notifications_dismiss(&self, _ext_id: &str, _id: Option<u32>) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_dismiss".to_owned()))
    }

    fn notifications_dismiss_all(&self, _ext_id: &str) -> HostResult<usize> {
        Err(HostError::Unsupported(
            "notifications_dismiss_all".to_owned(),
        ))
    }

    fn notifications_invoke(&self, _ext_id: &str, _id: Option<u32>) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_invoke".to_owned()))
    }

    fn notifications_invoke_action(&self, _ext_id: &str, _id: u32, _key: &str) -> HostResult<bool> {
        Err(HostError::Unsupported(
            "notifications_invoke_action".to_owned(),
        ))
    }

    fn notifications_mark_read(&self, _ext_id: &str, _id: u32) -> HostResult<bool> {
        Err(HostError::Unsupported("notifications_mark_read".to_owned()))
    }

    fn notifications_mark_read_ids(&self, _ext_id: &str, _ids: &[u32]) -> HostResult<usize> {
        Err(HostError::Unsupported(
            "notifications_mark_read_ids".to_owned(),
        ))
    }

    fn notifications_mark_all_read(&self, _ext_id: &str) -> HostResult<()> {
        Err(HostError::Unsupported(
            "notifications_mark_all_read".to_owned(),
        ))
    }

    fn notifications_remove_history(&self, _ext_id: &str, _id: u32) -> HostResult<bool> {
        Err(HostError::Unsupported(
            "notifications_remove_history".to_owned(),
        ))
    }

    fn notifications_clear_history(&self, _ext_id: &str) -> HostResult<()> {
        Err(HostError::Unsupported(
            "notifications_clear_history".to_owned(),
        ))
    }

    fn notifications_set_app_muted(
        &self,
        _ext_id: &str,
        _app_name: &str,
        _muted: bool,
    ) -> HostResult<()> {
        Err(HostError::Unsupported(
            "notifications_set_app_muted".to_owned(),
        ))
    }

    fn notifications_send_test(&self, _ext_id: &str) -> HostResult<u32> {
        Err(HostError::Unsupported("notifications_send_test".to_owned()))
    }
}

#[derive(Debug, Default)]
pub struct NoopHostBridge;

impl HostBridge for NoopHostBridge {}
