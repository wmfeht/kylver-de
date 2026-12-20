// SPDX-License-Identifier: MIT

//! Manifest schema (`manifest.toml`) and static security validation for sandboxed `.luau`
//! external theme & settings sync plugins (`kind = "sync"`).

use std::{
    collections::HashSet,
    fmt,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::LuauError,
    ext_manifest::{SettingFieldSchema, resolve_and_validate_settings, validate_settings_schema},
    manifest::PluginKind,
};

mod dbus;
mod paths;

pub(crate) use dbus::DbusCall;
pub use dbus::is_forbidden_dbus_destination;
pub use paths::{is_forbidden_sync_path, normalize_sync_logical_path};

/// Maximum number of CLI arguments allowed in a command rule prefix or reload command.
pub const MAX_COMMAND_ARGS: usize = 32;

/// Interactive shells, scripting interpreters, command trampolines, privilege escalators, and
/// session/bus wrappers unconditionally forbidden in `permissions.commands` and
/// `ReloadAction::Command` (also matched against versioned suffixes such as `python3.12`,
/// `bash5`, `zsh5`, `ksh93`, `ruby3.3`, `perl5`).
const FORBIDDEN_COMMAND_STEMS: &[&str] = &[
    // Shells
    "sh",
    "bash",
    "dash",
    "zsh",
    "fish",
    "ksh",
    "csh",
    "tcsh",
    "ash",
    "mksh",
    "rbash",
    "yash",
    "rc",
    "elvish",
    "nu",
    "nushell",
    "xonsh",
    "pwsh",
    // General-purpose interpreters & text processors with exec capability
    "python",
    "perl",
    "ruby",
    "node",
    "nodejs",
    "deno",
    "bun",
    "lua",
    "luajit",
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "sed",
    "php",
    "tclsh",
    "wish",
    // Trampolines, wrappers, debuggers, sandboxes & privilege escalation
    "env",
    "busybox",
    "xargs",
    "find",
    "nohup",
    "timeout",
    "setsid",
    "nice",
    "ionice",
    "stdbuf",
    "script",
    "systemd-run",
    "flatpak-spawn",
    "bwrap",
    "unshare",
    "chroot",
    "strace",
    "ltrace",
    "gdb",
    "lldb",
    "sudo",
    "su",
    "doas",
    "pkexec",
    "ssh",
    "scp",
    "sftp",
    "gdbus",
    "busctl",
    "eval",
    "exec",
];

/// Logical category grouping a sync plugin in `kylver-settings` and `kylverctl sync list`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncCategory {
    /// Desktop UI toolkits and standards (GTK, Qt, Xresources).
    Toolkit,
    /// Terminal emulators (Ghostty, Kitty, Alacritty, Foot, WezTerm).
    Terminal,
    /// Text editors and IDEs (Neovim, Zed, VS Code, Helix).
    Editor,
    /// Command-line and TUI applications (btop, tmux, starship).
    Cli,
    /// Web browsers.
    Browser,
    /// General desktop applications and utilities.
    #[default]
    Desktop,
}

impl SyncCategory {
    /// Returns the canonical kebab-case identifier used in `manifest.toml` and wire DTOs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Toolkit => "toolkit",
            Self::Terminal => "terminal",
            Self::Editor => "editor",
            Self::Cli => "cli",
            Self::Browser => "browser",
            Self::Desktop => "desktop",
        }
    }
}

impl fmt::Display for SyncCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Default activation policy for a sync target when the user has not pinned a mode in `sync.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncDefaultMode {
    /// Activate automatically only when host-side `detect` rules match.
    #[default]
    Auto,
    /// Disabled by default until explicitly enabled by the user.
    OptIn,
    /// Active unconditionally unless explicitly disabled by the user.
    Always,
}

impl SyncDefaultMode {
    /// Returns the canonical kebab-case identifier used in `manifest.toml`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::OptIn => "opt-in",
            Self::Always => "always",
        }
    }
}

impl fmt::Display for SyncDefaultMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Allowlisted POSIX reload signals a sync plugin may request for matching same-UID processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SyncSignalKind {
    /// `SIGUSR1` (e.g. Kitty config reload).
    #[serde(rename = "USR1")]
    Usr1,
    /// `SIGUSR2` (e.g. Ghostty / btop config reload).
    #[serde(rename = "USR2")]
    Usr2,
    /// `SIGHUP` (traditional daemon/terminal reload).
    #[serde(rename = "HUP")]
    Hup,
}

impl SyncSignalKind {
    /// Returns the canonical uppercase signal name (`"USR1"`, `"USR2"`, `"HUP"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usr1 => "USR1",
            Self::Usr2 => "USR2",
            Self::Hup => "HUP",
        }
    }

    /// Parses a signal name (`"USR1"`, `"USR2"`, or `"HUP"`).
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "USR1" => Some(Self::Usr1),
            "USR2" => Some(Self::Usr2),
            "HUP" => Some(Self::Hup),
            _ => None,
        }
    }
}

impl fmt::Display for SyncSignalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Static allowlist entry permitting a reload signal to be sent to processes matching `process`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SyncSignalRule {
    /// Exact `/proc/<pid>/comm` process name (no path separators or NUL bytes).
    pub process: String,
    /// Allowlisted POSIX reload signal.
    pub signal: SyncSignalKind,
}

/// Structured command allowlist rule matching a program name and optional leading argv prefix.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SyncCommandRule {
    /// Bare executable name (never a shell interpreter, wrapper, or path).
    pub program: String,
    /// Required leading argument prefix (`args.starts_with(&args_prefix)`).
    #[serde(default)]
    pub args_prefix: Vec<String>,
}

impl SyncCommandRule {
    /// Returns `true` if `(program, args)` satisfies this rule's executable and prefix constraints.
    #[must_use]
    pub fn matches(&self, program: &str, args: &[String]) -> bool {
        self.program == program && args.starts_with(&self.args_prefix)
    }
}

/// Static allowlist entry permitting an exact session D-Bus reload method invocation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SyncDbusRule {
    /// Well-known D-Bus destination bus name (never a unique `:` name or forbidden system bus).
    pub destination: String,
    /// D-Bus object path (e.g. `"/org/example/App"`).
    pub path: String,
    /// D-Bus interface name (e.g. `"org.example.App"`).
    pub interface: String,
    /// D-Bus method member name (e.g. `"Reload"`).
    pub method: String,
}

/// Declarative host-side detection rules (`[detect]`) indicating whether a target app is present.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncDetectSpec {
    /// Executable names probed on `$PATH`.
    pub binaries: Vec<String>,
    /// Anchored user-scoped config/data paths checked for existence.
    pub paths: Vec<String>,
    /// Flatpak application IDs checked in user/system Flatpak installations.
    pub flatpaks: Vec<String>,
}

/// Static security & capability allowlists (`[permissions]`) enforced before any host side effect.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncPermissions {
    /// Exhaustive list of anchored user-scoped file paths this plugin may mutate or remove.
    pub writes: Vec<String>,
    /// Optional read-only user-scoped files preloaded into `ctx.files`.
    pub reads: Vec<String>,
    /// Optional allowlisted GSettings schema IDs (e.g. `"org.gnome.desktop.interface"`).
    pub gsettings_schemas: Vec<String>,
    /// Optional allowlisted same-UID process reload signals.
    pub signals: Vec<SyncSignalRule>,
    /// Optional allowlisted non-shell reload command rules.
    pub commands: Vec<SyncCommandRule>,
    /// Optional allowlisted session D-Bus reload method rules.
    pub dbus: Vec<SyncDbusRule>,
}

fn default_sync_version() -> String {
    "0.1.0".to_owned()
}

fn default_sync_entry() -> String {
    "sync.luau".to_owned()
}

/// Parsed `manifest.toml` describing a sandboxed `.luau` external sync plugin (`kind = "sync"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncManifest {
    /// Reverse-DNS unique target identifier (e.g. `"kylver.kitty"`).
    pub id: String,
    /// Human-readable display name shown in Settings and CLI output.
    pub name: String,
    /// Semantic version string.
    #[serde(default = "default_sync_version")]
    pub version: String,
    /// Must be [`PluginKind::Sync`] (`"sync"`).
    pub kind: PluginKind,
    /// Relative path to the entry `.luau` reducer inside the plugin directory (default `"sync.luau"`).
    #[serde(default = "default_sync_entry")]
    pub entry: String,
    /// Logical app category for Settings grouping.
    #[serde(default)]
    pub category: SyncCategory,
    /// Short human-readable summary of what this sync target updates.
    #[serde(default)]
    pub description: String,
    /// Default activation policy when the user has not pinned a mode in `sync.toml`.
    #[serde(default)]
    pub default_mode: SyncDefaultMode,
    /// Relative paths to static template assets inside the plugin directory.
    #[serde(default)]
    pub templates: Vec<String>,
    /// Host-side detection rules (`[detect]`).
    #[serde(default)]
    pub detect: SyncDetectSpec,
    /// Static filesystem, GSettings, signal, command, and D-Bus allowlists (`[permissions]`).
    #[serde(default)]
    pub permissions: SyncPermissions,
    /// RuneShell-compatible default setting values (`[defaults]`).
    #[serde(default)]
    pub defaults: serde_json::Map<String, serde_json::Value>,
    /// RuneShell-compatible declarative settings schema (`[[settings_schema]]`).
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
}

impl SyncManifest {
    /// Parses and validates a [`SyncManifest`] from TOML text.
    ///
    /// # Errors
    /// Returns [`LuauError::ManifestParse`], [`LuauError::InvalidManifest`], or
    /// [`LuauError::ManifestValidation`].
    pub fn from_toml_str(source: &str, path: &Path) -> Result<Self, LuauError> {
        let manifest: Self = toml::from_str(source).map_err(|source| LuauError::ManifestParse {
            path: path.to_path_buf(),
            source,
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Reads, parses, and validates a sync plugin `manifest.toml` from disk.
    ///
    /// # Errors
    /// Returns [`LuauError::Io`], [`LuauError::ManifestParse`], [`LuauError::InvalidManifest`], or
    /// [`LuauError::ManifestValidation`].
    pub fn from_file(path: &Path) -> Result<Self, LuauError> {
        let raw = std::fs::read_to_string(path).map_err(|source| LuauError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&raw, path)
    }

    /// Validates all static metadata, path-boundary, denylist, capability, detection, and
    /// settings-schema invariants on this manifest.
    ///
    /// # Errors
    /// Returns [`LuauError::InvalidManifest`] or [`LuauError::ManifestValidation`] on violation.
    pub fn validate(&self) -> Result<(), LuauError> {
        self.validate_id()?;
        self.validate_metadata()?;
        self.validate_plugin_files()?;
        self.validate_permissions()?;
        self.validate_detection()?;
        validate_settings_schema(&self.id, &self.settings_schema)
    }

    fn validate_id(&self) -> Result<(), LuauError> {
        let id = self.id.trim();
        if id.is_empty() {
            return Err(LuauError::InvalidManifest {
                id: "<empty>".to_owned(),
                message: "manifest `id` must not be empty".to_owned(),
            });
        }
        if id != self.id || !id.chars().all(is_id_char) {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: "manifest `id` may only contain ASCII letters, digits, '.', '-', and '_'"
                    .to_owned(),
            });
        }
        let mut id_components = Path::new(id).components();
        let is_single_normal = matches!(
            (id_components.next(), id_components.next()),
            (Some(Component::Normal(_)), None)
        );
        if has_unsafe_dots(id) || !is_single_normal {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: "manifest `id` must be a single safe path component without leading/trailing dots or `..`".to_owned(),
            });
        }
        Ok(())
    }

    fn validate_metadata(&self) -> Result<(), LuauError> {
        if self.name.trim().is_empty() {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: "manifest `name` must not be empty".to_owned(),
            });
        }

        if self.version.trim().is_empty() {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: "manifest `version` must not be empty".to_owned(),
            });
        }

        if self.kind != PluginKind::Sync {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!("expected kind = \"sync\", got {:?}", self.kind),
            });
        }
        Ok(())
    }

    fn validate_plugin_files(&self) -> Result<(), LuauError> {
        self.validate_relative_plugin_path("entry", &self.entry)?;

        let mut seen_templates = HashSet::new();
        for tmpl in &self.templates {
            self.validate_relative_plugin_path("templates", tmpl)?;
            if !seen_templates.insert(tmpl.as_str()) {
                return Err(LuauError::InvalidManifest {
                    id: self.id.clone(),
                    message: format!("duplicate template path `{tmpl}`"),
                });
            }
        }
        Ok(())
    }

    fn validate_permissions(&self) -> Result<(), LuauError> {
        for path in &self.permissions.writes {
            self.validate_permission_path("permissions.writes", path, false)?;
        }
        for path in &self.permissions.reads {
            self.validate_permission_path("permissions.reads", path, true)?;
        }

        for schema in &self.permissions.gsettings_schemas {
            validate_gsettings_schema_str(schema).map_err(|reason| LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!("invalid `permissions.gsettings_schemas` entry: {reason}"),
            })?;
        }

        for rule in &self.permissions.signals {
            validate_signal_process_str(&rule.process).map_err(|reason| {
                LuauError::InvalidManifest {
                    id: self.id.clone(),
                    message: format!("invalid `permissions.signals` entry: {reason}"),
                }
            })?;
        }

        for rule in &self.permissions.commands {
            self.validate_command_rule(rule)?;
        }

        for rule in &self.permissions.dbus {
            DbusCall::from(rule)
                .validate()
                .map_err(|reason| LuauError::InvalidManifest {
                    id: self.id.clone(),
                    message: format!("invalid `permissions.dbus` entry: {reason}"),
                })?;
        }
        Ok(())
    }

    fn validate_detection(&self) -> Result<(), LuauError> {
        for detect_bin in &self.detect.binaries {
            self.validate_detect_binary(detect_bin)?;
        }

        for detect_path in &self.detect.paths {
            normalize_sync_logical_path(detect_path, false).map_err(|reason| {
                LuauError::InvalidManifest {
                    id: self.id.clone(),
                    message: format!("invalid `detect.paths` entry: {reason}"),
                }
            })?;
        }

        for flatpak in &self.detect.flatpaks {
            self.validate_detect_flatpak(flatpak)?;
        }
        Ok(())
    }

    /// Resolves the full path to the plugin's entry `.luau` reducer inside `plugin_dir`.
    #[must_use]
    pub fn entry_path(&self, plugin_dir: &Path) -> PathBuf {
        plugin_dir.join(&self.entry)
    }

    /// Merges user setting `overrides` over `self.defaults` and validates/clamps against
    /// `self.settings_schema`.
    #[must_use]
    pub fn resolve_settings(
        &self,
        overrides: &serde_json::Map<String, serde_json::Value>,
    ) -> serde_json::Map<String, serde_json::Value> {
        resolve_and_validate_settings(&self.defaults, &self.settings_schema, overrides)
    }
}

/// Returns `true` if `program` is a disallowed shell interpreter, scripting engine, command
/// trampoline, debugger, sandbox escape, or privilege wrapper.
///
/// Checks both exact ASCII-case-insensitive basename and versioned suffixes (e.g. `python3`,
/// `python3.12`, `bash5`, `zsh5`, `ksh93`, `ruby3.3`, `perl5`).
#[must_use]
pub fn is_forbidden_shell_program(program: &str) -> bool {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return true;
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    if FORBIDDEN_COMMAND_STEMS
        .iter()
        .any(|stem| base.eq_ignore_ascii_case(stem))
    {
        return true;
    }
    if let Some(stem) = strip_version_suffix(base)
        && FORBIDDEN_COMMAND_STEMS
            .iter()
            .any(|forbidden| stem.eq_ignore_ascii_case(forbidden))
    {
        return true;
    }
    false
}

/// Strips a trailing numeric version suffix such as `3`, `3.12`, `5`, `93`, or `8.6` when the
/// suffix begins with an ASCII digit and consists solely of ASCII digits and `.`.
fn strip_version_suffix(name: &str) -> Option<&str> {
    let stem = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if stem.is_empty() || stem.len() == name.len() {
        return None;
    }
    name.as_bytes()[stem.len()].is_ascii_digit().then_some(stem)
}

impl SyncManifest {
    fn validate_relative_plugin_path(&self, field: &str, raw: &str) -> Result<(), LuauError> {
        if raw.trim().is_empty() || raw.contains(['\0', '\\']) {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!(
                    "manifest `{field}` path must be non-empty without NUL bytes or backslashes"
                ),
            });
        }
        let path = Path::new(raw);
        if path.is_absolute() {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!(
                    "manifest `{field}` path `{raw}` must be relative to the plugin directory"
                ),
            });
        }
        let mut has_normal = false;
        for component in path.components() {
            match component {
                Component::Normal(_) => has_normal = true,
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(LuauError::InvalidManifest {
                        id: self.id.clone(),
                        message: format!(
                            "manifest `{field}` path `{raw}` must stay inside the plugin directory"
                        ),
                    });
                }
            }
        }
        if !has_normal {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!("manifest `{field}` path `{raw}` must name a file"),
            });
        }
        Ok(())
    }

    fn validate_permission_path(
        &self,
        field: &str,
        raw: &str,
        allow_globs: bool,
    ) -> Result<(), LuauError> {
        normalize_sync_logical_path(raw, allow_globs).map_err(|reason| {
            LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!("invalid `{field}` entry: {reason}"),
            }
        })?;
        Ok(())
    }

    fn validate_command_rule(&self, rule: &SyncCommandRule) -> Result<(), LuauError> {
        validate_command_program_str(&rule.program).map_err(|reason| {
            LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!("invalid `permissions.commands` entry: {reason}"),
            }
        })?;
        if rule.args_prefix.len() > MAX_COMMAND_ARGS {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!(
                    "command rule `{}` has {} args_prefix entries, exceeding maximum of {MAX_COMMAND_ARGS}",
                    rule.program,
                    rule.args_prefix.len()
                ),
            });
        }
        for arg in &rule.args_prefix {
            if arg.contains('\0') {
                return Err(LuauError::InvalidManifest {
                    id: self.id.clone(),
                    message: format!(
                        "command rule `{}` args_prefix must not contain NUL bytes",
                        rule.program
                    ),
                });
            }
        }
        Ok(())
    }

    fn validate_detect_binary(&self, binary: &str) -> Result<(), LuauError> {
        if !is_bare_name(binary) || binary.chars().any(char::is_whitespace) {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!(
                    "invalid `detect.binaries` entry `{binary}` (must be a bare executable name)"
                ),
            });
        }
        Ok(())
    }

    fn validate_detect_flatpak(&self, app_id: &str) -> Result<(), LuauError> {
        if !is_dotted_id(app_id) {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!("invalid `detect.flatpaks` application ID `{app_id}`"),
            });
        }
        Ok(())
    }
}

fn is_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
}

fn has_unsafe_dots(id: &str) -> bool {
    matches!(id, "." | "..") || id.contains("..") || id.starts_with('.') || id.ends_with('.')
}

fn is_dotted_id(id: &str) -> bool {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed != id {
        return false;
    }
    if id.contains('\0') || !id.contains('.') {
        return false;
    }
    !id.starts_with('.') && !id.ends_with('.') && !id.contains("..") && id.chars().all(is_id_char)
}

pub(crate) fn validate_gsettings_schema_str(schema: &str) -> Result<(), String> {
    if !is_dotted_id(schema) {
        return Err(format!("invalid GSettings schema `{schema}`"));
    }
    Ok(())
}

fn is_bare_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && trimmed == name && !trimmed.contains(['/', '\\', '\0'])
}

pub(crate) fn validate_signal_process_str(process: &str) -> Result<(), String> {
    if !is_bare_name(process) || process.chars().any(char::is_control) {
        return Err(format!("invalid signal process name `{process}`"));
    }
    Ok(())
}

pub(crate) fn validate_command_program_str(program: &str) -> Result<(), String> {
    if !is_program_name(program) {
        return Err(format!(
            "invalid command program `{program}` (must be a bare executable name)"
        ));
    }
    if is_forbidden_shell_program(program) {
        return Err(format!(
            "command program `{program}` is a forbidden shell, interpreter, or wrapper"
        ));
    }
    Ok(())
}

fn is_program_name(program: &str) -> bool {
    let trimmed = program.trim();
    if trimmed.is_empty() || trimmed != program {
        return false;
    }
    !trimmed.chars().any(char::is_whitespace) && !trimmed.contains(['/', '\\', '\0'])
}
