// SPDX-License-Identifier: MIT

use std::{
    collections::HashSet,
    fmt,
    path::{Component, Path},
};

use serde::{Deserialize, Serialize};

use crate::error::LuauError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestSource {
    Bundled,
    User,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExtensionKind {
    #[serde(
        rename = "bar",
        alias = "bar-widget",
        alias = "bar_widget",
        alias = "Bar",
        alias = "BarWidget"
    )]
    Bar,
    #[serde(alias = "Panel")]
    Panel,
    #[serde(
        alias = "Modal",
        alias = "picker",
        alias = "command_surface",
        alias = "command-surface"
    )]
    Modal,
    #[serde(rename = "hud", alias = "overlay", alias = "Hud", alias = "Overlay")]
    Hud,
    #[serde(alias = "Service")]
    Service,
    #[serde(alias = "Desktop")]
    Desktop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExtensionCapability {
    #[serde(rename = "compositor", alias = "Compositor")]
    Compositor,
    #[serde(rename = "theme", alias = "Theme")]
    Theme,
    #[serde(rename = "clock", alias = "Clock")]
    Clock,
    #[serde(rename = "config", alias = "Config")]
    Config,
    #[serde(rename = "launcher", alias = "Launcher")]
    Launcher,
    #[serde(rename = "tray", alias = "Tray")]
    Tray,
    #[serde(rename = "media", alias = "Media", alias = "mpris", alias = "Mpris")]
    Media,
    #[serde(rename = "network", alias = "Network")]
    Network,
    #[serde(
        rename = "power",
        alias = "Power",
        alias = "upower",
        alias = "UPower",
        alias = "power_profiles",
        alias = "power-profiles",
        alias = "power.profiles"
    )]
    Power,
    #[serde(rename = "pipewire", alias = "PipeWire", alias = "pipe_wire")]
    PipeWire,
    #[serde(rename = "idle", alias = "Idle")]
    Idle,
    #[serde(rename = "fcitx5", alias = "Fcitx5")]
    Fcitx5,
    #[serde(rename = "bluetooth", alias = "Bluetooth")]
    Bluetooth,
    #[serde(rename = "clipboard", alias = "Clipboard")]
    Clipboard,
    #[serde(rename = "notifications", alias = "Notifications")]
    Notifications,
    #[serde(rename = "http", alias = "Http")]
    Http,
    #[serde(rename = "process", alias = "Process")]
    Process,
    #[serde(rename = "fs", alias = "Fs")]
    Fs,
    #[serde(
        rename = "socket.tcp",
        alias = "socket_tcp",
        alias = "socket-tcp",
        alias = "SocketTcp"
    )]
    SocketTcp,
    #[serde(
        rename = "socket.unix",
        alias = "socket_unix",
        alias = "socket-unix",
        alias = "SocketUnix"
    )]
    SocketUnix,
    #[serde(rename = "tz", alias = "Tz")]
    Tz,
    #[serde(rename = "ipc", alias = "Ipc")]
    Ipc,
    #[serde(rename = "timer", alias = "Timer")]
    Timer,
    #[serde(rename = "ui", alias = "Ui")]
    Ui,
    #[serde(rename = "capture", alias = "Capture")]
    Capture,
    #[serde(rename = "polkit", alias = "Polkit")]
    Polkit,
    #[serde(rename = "portal", alias = "Portal")]
    Portal,
    #[serde(rename = "lock", alias = "Lock")]
    Lock,
    #[serde(rename = "system", alias = "System")]
    System,
}

impl ExtensionCapability {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compositor => "compositor",
            Self::Theme => "theme",
            Self::Clock => "clock",
            Self::Config => "config",
            Self::Launcher => "launcher",
            Self::Tray => "tray",
            Self::Media => "media",
            Self::Network => "network",
            Self::Power => "power",
            Self::PipeWire => "pipewire",
            Self::Idle => "idle",
            Self::Fcitx5 => "fcitx5",
            Self::Bluetooth => "bluetooth",
            Self::Clipboard => "clipboard",
            Self::Notifications => "notifications",
            Self::Http => "http",
            Self::Process => "process",
            Self::Fs => "fs",
            Self::SocketTcp => "socket.tcp",
            Self::SocketUnix => "socket.unix",
            Self::Tz => "tz",
            Self::Ipc => "ipc",
            Self::Timer => "timer",
            Self::Ui => "ui",
            Self::Capture => "capture",
            Self::Polkit => "polkit",
            Self::Portal => "portal",
            Self::Lock => "lock",
            Self::System => "system",
        }
    }
}

impl fmt::Display for ExtensionCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumOption {
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SettingFieldKind {
    Bool,
    Int {
        #[serde(default)]
        min: Option<i64>,
        #[serde(default)]
        max: Option<i64>,
        #[serde(default)]
        step: Option<i64>,
        #[serde(default)]
        unit: Option<String>,
    },
    Float {
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
        #[serde(default)]
        step: Option<f64>,
        #[serde(default)]
        unit: Option<String>,
    },
    Enum {
        options: Vec<EnumOption>,
    },
    String {
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        secret: bool,
    },
    StringList,
    ObjectList {
        item_fields: Vec<SettingFieldSchema>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingFieldSchema {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(flatten)]
    pub kind: SettingFieldKind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModalPlacement {
    #[default]
    Center,
    #[serde(alias = "bottom_dock")]
    BottomDock,
    #[serde(alias = "top_dock")]
    TopDock,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModalKeyPolicy {
    #[default]
    Exclusive,
    #[serde(alias = "on_demand")]
    OnDemand,
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModalChrome {
    #[default]
    Frameless,
    Card,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModalSpec {
    pub placement: ModalPlacement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    pub max_width_fraction: f32,
    pub max_height_fraction: f32,
    pub keys: ModalKeyPolicy,
    pub backdrop_dim: bool,
    pub dismiss_on_outside_click: bool,
    pub dismiss_on_escape: bool,
    pub chrome: ModalChrome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_padding: Option<f32>,
    pub preload_on_start: bool,
    pub commands: Vec<String>,
}

impl Default for ModalSpec {
    fn default() -> Self {
        Self {
            placement: ModalPlacement::Center,
            width: None,
            height: None,
            max_width_fraction: 0.92,
            max_height_fraction: 0.85,
            keys: ModalKeyPolicy::Exclusive,
            backdrop_dim: true,
            dismiss_on_outside_click: true,
            dismiss_on_escape: true,
            chrome: ModalChrome::Frameless,
            card_padding: None,
            preload_on_start: false,
            commands: Vec::new(),
        }
    }
}

fn default_entry() -> String {
    "init.luau".to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_entry")]
    pub entry: String,
    #[serde(default)]
    pub kinds: Vec<ExtensionKind>,
    #[serde(default)]
    pub core: bool,
    #[serde(default)]
    pub capabilities: Vec<ExtensionCapability>,
    #[serde(default)]
    pub defaults: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal: Option<ModalSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<DesktopPermissions>,
}

impl ExtensionManifest {
    pub fn from_toml_str(source: &str, path: &Path) -> Result<Self, LuauError> {
        let manifest: Self = toml::from_str(source).map_err(|source| LuauError::ManifestParse {
            path: path.to_path_buf(),
            source,
        })?;
        if manifest.has_kind(ExtensionKind::Desktop) {
            desktop_validate::reject_unknown_desktop_top_level_keys(&manifest.id, source)?;
        }
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn from_file(path: &Path) -> Result<Self, LuauError> {
        let raw = std::fs::read_to_string(path).map_err(|source| LuauError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&raw, path)
    }

    #[must_use]
    pub fn has_capability(&self, capability: ExtensionCapability) -> bool {
        self.capabilities.contains(&capability)
    }

    #[must_use]
    pub fn has_kind(&self, kind: ExtensionKind) -> bool {
        self.kinds.contains(&kind)
    }

    #[must_use]
    pub fn effective_modal_spec(&self) -> Option<ModalSpec> {
        if self.has_kind(ExtensionKind::Modal) {
            Some(self.modal.clone().unwrap_or_default())
        } else {
            None
        }
    }

    pub fn validate(&self) -> Result<(), LuauError> {
        let id = self.id.trim();
        if id.is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: self.id.clone(),
                message: "manifest 'id' must not be empty".to_owned(),
            });
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            return Err(LuauError::ManifestValidation {
                extension_id: self.id.clone(),
                message: "manifest 'id' may only contain ASCII letters, digits, '.', '-', and '_'"
                    .to_owned(),
            });
        }

        if self.name.trim().is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: self.id.clone(),
                message: "manifest 'name' must not be empty".to_owned(),
            });
        }

        if self.version.trim().is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: self.id.clone(),
                message: "manifest 'version' must not be empty".to_owned(),
            });
        }

        validate_entry_path(&self.id, &self.entry)?;
        validate_settings_schema(&self.id, &self.settings_schema)?;
        if let Some(modal) = &self.modal {
            validate_modal_spec(&self.id, modal)?;
        }
        self.validate_desktop_section()
    }

    fn validate_desktop_section(&self) -> Result<(), LuauError> {
        if self.has_kind(ExtensionKind::Desktop) {
            return desktop_validate::validate_desktop_manifest(self);
        }
        if self.desktop.is_some() || self.permissions.is_some() {
            return Err(LuauError::ManifestValidation {
                extension_id: self.id.clone(),
                message: "[desktop] and [permissions] sections require kinds = [\"desktop\"]"
                    .to_owned(),
            });
        }
        Ok(())
    }
}

fn validate_entry_path(extension_id: &str, entry: &str) -> Result<(), LuauError> {
    if entry.trim().is_empty() {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: "manifest 'entry' must not be empty".to_owned(),
        });
    }
    let path = Path::new(entry);
    if path.is_absolute() {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!("manifest 'entry' must be a relative path, got '{entry}'"),
        });
    }
    for component in path.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!("manifest 'entry' must not escape extension dir: '{entry}'"),
            });
        }
    }
    Ok(())
}

pub const MAX_SCHEMA_DEPTH: usize = 8;

pub fn validate_settings_schema(
    plugin_id: &str,
    fields: &[SettingFieldSchema],
) -> Result<(), LuauError> {
    schema::validate(fields, 0).map_err(|message| LuauError::ManifestValidation {
        extension_id: plugin_id.to_owned(),
        message,
    })
}

mod desktop;
mod desktop_digest;
mod desktop_validate;
mod schema;
mod settings;
pub use desktop::{
    ALLOWED_DESKTOP_CAPABILITIES, ALLOWED_SERVICE_SCOPES, ArgSchema, CompiledDesktopRule,
    DESKTOP_API_VERSION, DesktopAspect, DesktopPermissionTable, DesktopPermissions,
    DesktopRuleDescriptor, DesktopRuleKind, DesktopSpec, IpcCallRule, IpcCallTrigger,
    IpcPermissions, IpcReceiveRule, MAX_DESKTOP_OUTPUT_BYTES, MAX_DESKTOP_TIMEOUT_MS,
    ProcessPermissions, ProcessRunRule, ProcessTrigger, ServicesPermissions,
};
pub use desktop_digest::compute_package_digest;
pub(crate) use desktop_digest::{read_bounded, relative_utf8_path, verify_contained_symlink};
pub use desktop_validate::compile_desktop_permissions;
pub use settings::resolve_and_validate_settings;

fn positive_dimension(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

fn valid_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    !trimmed.is_empty() && trimmed == cmd && !trimmed.chars().any(char::is_whitespace)
}

fn validate_modal_size(spec: &ModalSpec) -> Result<(), String> {
    for (name, value) in [("width", spec.width), ("height", spec.height)] {
        if let Some(size) = value
            && !positive_dimension(size)
        {
            return Err(format!(
                "modal '{name}' must be finite and > 0.0, got {size}"
            ));
        }
    }
    validate_modal_fractions(spec)
}

fn validate_modal_fractions(spec: &ModalSpec) -> Result<(), String> {
    for (name, value) in [
        ("max_width_fraction", spec.max_width_fraction),
        ("max_height_fraction", spec.max_height_fraction),
    ] {
        if !positive_dimension(value) || value > 1.0 {
            return Err(format!(
                "modal '{name}' must be finite and in (0.0, 1.0], got {value}"
            ));
        }
    }
    Ok(())
}

fn validate_modal_spec(extension_id: &str, spec: &ModalSpec) -> Result<(), LuauError> {
    validate_modal_size(spec).map_err(|message| LuauError::ManifestValidation {
        extension_id: extension_id.to_owned(),
        message,
    })?;
    let mut seen_commands = HashSet::new();
    for cmd in &spec.commands {
        if !valid_command(cmd) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!(
                    "modal command alias '{cmd}' must be non-empty without whitespace"
                ),
            });
        }
        if !seen_commands.insert(cmd.as_str()) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!("duplicate modal command alias '{cmd}'"),
            });
        }
    }
    Ok(())
}
