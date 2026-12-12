//! Shell extension manifest schema (`manifest.toml`), capability declarations, modal
//! specifications, and declarative settings schemas.

use std::{
    collections::HashSet,
    fmt,
    path::{Component, Path},
};

use serde::{Deserialize, Serialize};

use crate::error::LuauError;

/// Origin of a discovered shell extension manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestSource {
    /// Shipped with `kylver-de` in the bundled extensions directory.
    Bundled,
    /// Installed or overridden by the user in `~/.config/kylver/extensions/`.
    User,
}

/// Surface or background roles a shell extension can participate in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExtensionKind {
    /// Renders an item inside one of the 5 bar zones or tray drawer.
    #[serde(
        rename = "bar",
        alias = "bar-widget",
        alias = "bar_widget",
        alias = "Bar",
        alias = "BarWidget"
    )]
    Bar,
    /// Renders an anchored popup card or keyboard-interactive panel.
    #[serde(alias = "Panel")]
    Panel,
    /// Renders a standalone, bar-independent command/picker modal surface.
    #[serde(
        alias = "Modal",
        alias = "picker",
        alias = "command_surface",
        alias = "command-surface"
    )]
    Modal,
    /// Renders a fullscreen HUD overlay.
    #[serde(rename = "hud", alias = "overlay", alias = "Hud", alias = "Overlay")]
    Hud,
    /// Runs as a background logic/service extension without owning a visible surface.
    #[serde(alias = "Service")]
    Service,
}

/// Host capabilities declared in a shell extension's `manifest.toml` and enforced at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExtensionCapability {
    /// Query and control the native `kylver` compositor state (workspaces, layouts, windows).
    #[serde(rename = "compositor", alias = "Compositor")]
    Compositor,
    /// Query and switch desktop themes, backgrounds, and appearance settings.
    #[serde(rename = "theme", alias = "Theme")]
    Theme,
    /// Query host clock and calendar state.
    #[serde(rename = "clock", alias = "Clock")]
    Clock,
    /// Query or update shared shell configuration state.
    #[serde(rename = "config", alias = "Config")]
    Config,
    /// Query or control the application launcher / start menu.
    #[serde(rename = "launcher", alias = "Launcher")]
    Launcher,
    /// Access StatusNotifierItem / DBusMenu system tray items.
    #[serde(rename = "tray", alias = "Tray")]
    Tray,
    /// Control MPRIS2 media players.
    #[serde(rename = "media", alias = "Media", alias = "mpris", alias = "Mpris")]
    Media,
    /// Query and configure NetworkManager connections and radios.
    #[serde(rename = "network", alias = "Network")]
    Network,
    /// Access UPower battery state and power profiles.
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
    /// Control PipeWire audio sinks, sources, streams, and peak meters.
    #[serde(rename = "pipewire", alias = "PipeWire", alias = "pipe_wire")]
    PipeWire,
    /// Query and inhibit desktop idle state.
    #[serde(rename = "idle", alias = "Idle")]
    Idle,
    /// Query and cycle Fcitx5 input methods.
    #[serde(rename = "fcitx5", alias = "Fcitx5")]
    Fcitx5,
    /// Query and manage BlueZ Bluetooth devices.
    #[serde(rename = "bluetooth", alias = "Bluetooth")]
    Bluetooth,
    /// Read, write, and inspect clipboard history.
    #[serde(rename = "clipboard", alias = "Clipboard")]
    Clipboard,
    /// Inspect, dismiss, invoke, and configure desktop notifications and DND mode.
    #[serde(rename = "notifications", alias = "Notifications")]
    Notifications,
    /// Perform HTTP GET and cached download requests via the host.
    #[serde(rename = "http", alias = "Http")]
    Http,
    /// Run or spawn child processes via the host.
    #[serde(rename = "process", alias = "Process")]
    Process,
    /// Read, atomically write, stat, or watch files via the host.
    #[serde(rename = "fs", alias = "Fs")]
    Fs,
    /// Open and exchange bytes over host-managed TCP sockets.
    #[serde(
        rename = "socket.tcp",
        alias = "socket_tcp",
        alias = "socket-tcp",
        alias = "SocketTcp"
    )]
    SocketTcp,
    /// Open and exchange bytes over host-managed Unix domain sockets.
    #[serde(
        rename = "socket.unix",
        alias = "socket_unix",
        alias = "socket-unix",
        alias = "SocketUnix"
    )]
    SocketUnix,
    /// Query native IANA timezone, offset, and coordinate metadata.
    #[serde(rename = "tz", alias = "Tz")]
    Tz,
    /// Register and invoke cross-extension / CLI IPC targets.
    #[serde(rename = "ipc", alias = "Ipc")]
    Ipc,
    /// Schedule one-shot, periodic, and wall-clock-aligned timers.
    #[serde(rename = "timer", alias = "Timer")]
    Timer,
    /// Issue shell UI commands (open/close panels, popups, modals, overlays, tooltips).
    #[serde(rename = "ui", alias = "Ui")]
    Ui,
    /// Invoke and monitor native compositor screen/video capture.
    #[serde(rename = "capture", alias = "Capture")]
    Capture,
    /// Authenticate PolicyKit1 prompts and LUKS drive unlock requests.
    #[serde(rename = "polkit", alias = "Polkit")]
    Polkit,
    /// Interact with XDG Desktop Portal ScreenCast source-picker requests.
    #[serde(rename = "portal", alias = "Portal")]
    Portal,
    /// Query session lock status and request compositor-supervised session lock.
    #[serde(rename = "lock", alias = "Lock")]
    Lock,
}

impl ExtensionCapability {
    /// Returns the canonical string identifier for diagnostics, manifests, and error messages.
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
        }
    }
}

impl fmt::Display for ExtensionCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Option entry for [`SettingFieldKind::Enum`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumOption {
    /// Wire/config value stored in extension settings.
    pub value: String,
    /// Human-readable label rendered in the Settings UI.
    pub label: String,
    /// Optional explanatory subtitle.
    #[serde(default)]
    pub description: Option<String>,
}

/// Typed field definition for a declarative extension setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SettingFieldKind {
    /// Boolean toggle switch.
    Bool,
    /// Integer slider or numeric input field.
    Int {
        /// Optional minimum allowed integer value.
        #[serde(default)]
        min: Option<i64>,
        /// Optional maximum allowed integer value.
        #[serde(default)]
        max: Option<i64>,
        /// Optional positive step increment.
        #[serde(default)]
        step: Option<i64>,
        /// Optional display unit suffix (e.g. `"px"`, `"ms"`).
        #[serde(default)]
        unit: Option<String>,
    },
    /// Floating-point slider or numeric input field.
    Float {
        /// Optional minimum allowed floating-point value.
        #[serde(default)]
        min: Option<f64>,
        /// Optional maximum allowed floating-point value.
        #[serde(default)]
        max: Option<f64>,
        /// Optional positive step increment.
        #[serde(default)]
        step: Option<f64>,
        /// Optional display unit suffix.
        #[serde(default)]
        unit: Option<String>,
    },
    /// Choice menu or segmented picker.
    Enum {
        /// Non-empty list of selectable enum options.
        options: Vec<EnumOption>,
    },
    /// Single-line text or secret input.
    String {
        /// Optional placeholder hint shown when empty.
        #[serde(default)]
        placeholder: Option<String>,
        /// Masks input characters when `true`.
        #[serde(default)]
        secret: bool,
    },
    /// Editable ordered list of strings.
    StringList,
    /// Editable list of structured objects whose fields are defined recursively.
    ObjectList {
        /// Non-empty list of schemas for each object entry.
        item_fields: Vec<SettingFieldSchema>,
    },
}

/// Declarative schema for one configurable setting exposed by an extension in `manifest.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingFieldSchema {
    /// Config key inside the extension's inline settings object.
    pub key: String,
    /// Human-readable field title shown in the Settings UI.
    pub label: String,
    /// Optional helper text shown below the control.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional section header grouping related controls.
    #[serde(default)]
    pub section: Option<String>,
    /// Typed control specification.
    #[serde(flatten)]
    pub kind: SettingFieldKind,
}

/// Placement strategy for a standalone [`ExtensionKind::Modal`] surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModalPlacement {
    /// Centered over the active monitor.
    #[default]
    Center,
    /// Docked to the bottom edge of the active monitor.
    #[serde(alias = "bottom_dock")]
    BottomDock,
    /// Docked to the top edge of the active monitor.
    #[serde(alias = "top_dock")]
    TopDock,
    /// Spans the entire active monitor.
    Fullscreen,
}

/// Keyboard grab policy for a standalone [`ExtensionKind::Modal`] surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModalKeyPolicy {
    /// Grabs exclusive keyboard focus while open.
    #[default]
    Exclusive,
    /// Accepts keyboard input on demand (when focused/clicked).
    #[serde(alias = "on_demand")]
    OnDemand,
    /// Does not accept keyboard focus.
    None,
}

/// Outer chrome styling applied by the host around an [`ExtensionKind::Modal`] surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModalChrome {
    /// Extension renders its own container styling with no host frame.
    #[default]
    Frameless,
    /// Host wraps the modal in a standard elevated card frame.
    Card,
}

/// Optional `[modal]` table in `manifest.toml` configuring [`ExtensionKind::Modal`] surfaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModalSpec {
    /// Screen placement strategy for the modal.
    pub placement: ModalPlacement,
    /// Optional explicit modal width in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    /// Optional explicit modal height in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    /// Maximum modal width as a fraction of monitor width in `(0.0, 1.0]`.
    pub max_width_fraction: f32,
    /// Maximum modal height as a fraction of monitor height in `(0.0, 1.0]`.
    pub max_height_fraction: f32,
    /// Keyboard interactivity policy while open.
    pub keys: ModalKeyPolicy,
    /// Whether the host renders a dimmed scrim behind the modal.
    pub backdrop_dim: bool,
    /// Whether clicking outside the modal bounds dismisses it.
    pub dismiss_on_outside_click: bool,
    /// Whether pressing Escape dismisses the modal.
    pub dismiss_on_escape: bool,
    /// Outer chrome framing applied by the host.
    pub chrome: ModalChrome,
    /// Whether the host should pre-instantiate the modal on startup.
    pub preload_on_start: bool,
    /// IPC/CLI command aliases resolving to this modal extension (must be non-empty and unique).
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
            preload_on_start: false,
            commands: Vec::new(),
        }
    }
}

fn default_entry() -> String {
    "init.luau".to_owned()
}

/// Parsed `manifest.toml` describing a `.luau` shell extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    /// Globally unique extension identifier (e.g. `"kylver.clock"`, `"kylver.workspaces"`).
    pub id: String,
    /// Display name shown in Settings and diagnostics.
    pub name: String,
    /// Semantic or calendar version string.
    pub version: String,
    /// Short summary of what the extension provides.
    #[serde(default)]
    pub description: String,
    /// Entry-point `.luau` script relative to the extension directory.
    #[serde(default = "default_entry")]
    pub entry: String,
    /// Surface or service roles implemented by this extension.
    #[serde(default)]
    pub kinds: Vec<ExtensionKind>,
    /// Host capabilities requested by this extension.
    #[serde(default)]
    pub capabilities: Vec<ExtensionCapability>,
    /// Default inline configuration values merged under user overrides.
    #[serde(default)]
    pub defaults: serde_json::Map<String, serde_json::Value>,
    /// Declarative schema used by the Settings UI to render native controls.
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
    /// Optional modal surface configuration for [`ExtensionKind::Modal`] extensions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal: Option<ModalSpec>,
}

impl ExtensionManifest {
    /// Parses and validates an [`ExtensionManifest`] from TOML source text.
    ///
    /// # Errors
    /// Returns [`LuauError::ManifestParse`] or [`LuauError::ManifestValidation`].
    pub fn from_toml_str(source: &str, path: &Path) -> Result<Self, LuauError> {
        let manifest: Self = toml::from_str(source).map_err(|source| LuauError::ManifestParse {
            path: path.to_path_buf(),
            source,
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Reads, parses, and validates a `manifest.toml` file from disk.
    ///
    /// # Errors
    /// Returns [`LuauError::Io`], [`LuauError::ManifestParse`], or
    /// [`LuauError::ManifestValidation`].
    pub fn from_file(path: &Path) -> Result<Self, LuauError> {
        let raw = std::fs::read_to_string(path).map_err(|source| LuauError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&raw, path)
    }

    /// Returns `true` if this manifest declares `capability`.
    #[must_use]
    pub fn has_capability(&self, capability: ExtensionCapability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// Returns `true` if this manifest participates in `kind`.
    #[must_use]
    pub fn has_kind(&self, kind: ExtensionKind) -> bool {
        self.kinds.contains(&kind)
    }

    /// Returns the effective [`ModalSpec`] when this manifest declares [`ExtensionKind::Modal`],
    /// falling back to [`ModalSpec::default()`] when `[modal]` is omitted.
    #[must_use]
    pub fn effective_modal_spec(&self) -> Option<ModalSpec> {
        if self.has_kind(ExtensionKind::Modal) {
            Some(self.modal.clone().unwrap_or_default())
        } else {
            None
        }
    }

    /// Validates structural invariants of the manifest.
    ///
    /// # Errors
    /// Returns [`LuauError::ManifestValidation`] if any field violates manifest invariants.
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
        validate_schema_fields(&self.id, &self.settings_schema)?;
        if let Some(modal) = &self.modal {
            validate_modal_spec(&self.id, modal)?;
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

fn validate_schema_fields(
    extension_id: &str,
    fields: &[SettingFieldSchema],
) -> Result<(), LuauError> {
    let mut seen_keys = HashSet::new();
    for field in fields {
        if field.key.trim().is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: "settings_schema field 'key' must not be empty".to_owned(),
            });
        }
        if !seen_keys.insert(field.key.as_str()) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!("duplicate settings_schema key '{}'", field.key),
            });
        }
        if field.label.trim().is_empty() {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!(
                    "settings_schema field '{}' must have a non-empty 'label'",
                    field.key
                ),
            });
        }

        match &field.kind {
            SettingFieldKind::Int { min, max, step, .. } => {
                if let (Some(min_val), Some(max_val)) = (min, max)
                    && min_val > max_val
                {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema field '{}' has min ({min_val}) > max ({max_val})",
                            field.key
                        ),
                    });
                }
                if let Some(step_val) = step
                    && *step_val <= 0
                {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema field '{}' has non-positive step ({step_val})",
                            field.key
                        ),
                    });
                }
            }
            SettingFieldKind::Float { min, max, step, .. } => {
                for (name, val) in [("min", min), ("max", max), ("step", step)] {
                    if let Some(v) = val
                        && !v.is_finite()
                    {
                        return Err(LuauError::ManifestValidation {
                            extension_id: extension_id.to_owned(),
                            message: format!(
                                "settings_schema field '{}' has non-finite {name} ({v})",
                                field.key
                            ),
                        });
                    }
                }
                if let (Some(min_val), Some(max_val)) = (min, max)
                    && min_val > max_val
                {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema field '{}' has min ({min_val}) > max ({max_val})",
                            field.key
                        ),
                    });
                }
                if let Some(step_val) = step
                    && *step_val <= 0.0
                {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema field '{}' has non-positive step ({step_val})",
                            field.key
                        ),
                    });
                }
            }
            SettingFieldKind::Enum { options } if options.is_empty() => {
                return Err(LuauError::ManifestValidation {
                    extension_id: extension_id.to_owned(),
                    message: format!(
                        "settings_schema enum field '{}' must define at least one option",
                        field.key
                    ),
                });
            }
            SettingFieldKind::ObjectList { item_fields } => {
                if item_fields.is_empty() {
                    return Err(LuauError::ManifestValidation {
                        extension_id: extension_id.to_owned(),
                        message: format!(
                            "settings_schema object_list field '{}' must define at least one item_field",
                            field.key
                        ),
                    });
                }
                validate_schema_fields(extension_id, item_fields)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_modal_spec(extension_id: &str, spec: &ModalSpec) -> Result<(), LuauError> {
    if let Some(width) = spec.width
        && (!width.is_finite() || width <= 0.0)
    {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!("modal 'width' must be finite and > 0.0, got {width}"),
        });
    }
    if let Some(height) = spec.height
        && (!height.is_finite() || height <= 0.0)
    {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!("modal 'height' must be finite and > 0.0, got {height}"),
        });
    }
    if !spec.max_width_fraction.is_finite()
        || spec.max_width_fraction <= 0.0
        || spec.max_width_fraction > 1.0
    {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!(
                "modal 'max_width_fraction' must be finite and in (0.0, 1.0], got {}",
                spec.max_width_fraction
            ),
        });
    }
    if !spec.max_height_fraction.is_finite()
        || spec.max_height_fraction <= 0.0
        || spec.max_height_fraction > 1.0
    {
        return Err(LuauError::ManifestValidation {
            extension_id: extension_id.to_owned(),
            message: format!(
                "modal 'max_height_fraction' must be finite and in (0.0, 1.0], got {}",
                spec.max_height_fraction
            ),
        });
    }
    let mut seen_commands = HashSet::new();
    for cmd in &spec.commands {
        let trimmed = cmd.trim();
        if trimmed.is_empty() || trimmed != cmd || trimmed.chars().any(char::is_whitespace) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!(
                    "modal command alias '{cmd}' must be non-empty without whitespace"
                ),
            });
        }
        if !seen_commands.insert(trimmed) {
            return Err(LuauError::ManifestValidation {
                extension_id: extension_id.to_owned(),
                message: format!("duplicate modal command alias '{cmd}'"),
            });
        }
    }
    Ok(())
}
