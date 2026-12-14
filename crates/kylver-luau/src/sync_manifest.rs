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

/// Maximum number of CLI arguments allowed in a command rule prefix or reload command.
pub const MAX_COMMAND_ARGS: usize = 32;

/// Recognized user-scoped path anchors permitted in sync plugin manifests and plans.
const SYNC_ANCHORS: &[(&str, &str)] = &[
    ("$XDG_CONFIG_HOME/", ".config"),
    ("$XDG_DATA_HOME/", ".local/share"),
    ("$XDG_CACHE_HOME/", ".cache"),
    ("$XDG_STATE_HOME/", ".local/state"),
    ("$HOME/", ""),
];

/// Sensitive home-relative subpaths unconditionally blocked from sync plugin reads and writes.
///
/// Matched segment-by-segment (case-sensitive on Linux) after normalizing redundant `/` and `.`
/// path components.
const FORBIDDEN_HOME_SUBPATHS: &[&[&str]] = &[
    // Credentials, keys & security stores
    &[".ssh"],
    &[".gnupg"],
    &[".pki"],
    &[".local", "share", "keyrings"],
    &[".netrc"],
    &[".aws"],
    &[".kube"],
    &[".docker"],
    &[".password-store"],
    // Shell & session startup / persistence hooks
    &[".bashrc"],
    &[".bash_profile"],
    &[".bash_login"],
    &[".bash_logout"],
    &[".profile"],
    &[".zshrc"],
    &[".zshenv"],
    &[".zprofile"],
    &[".zlogin"],
    &[".zlogout"],
    &[".kshrc"],
    &[".cshrc"],
    &[".tcshrc"],
    &[".xprofile"],
    &[".xinitrc"],
    &[".xsession"],
    &[".xsessionrc"],
    &[".pam_environment"],
    // User execution, autostart, systemd, D-Bus activation & desktop entries
    &[".local", "bin"],
    &[".config", "autostart"],
    &[".config", "systemd"],
    &[".config", "environment.d"],
    &[".local", "share", "systemd"],
    &[".local", "share", "dbus-1"],
    &[".local", "share", "applications"],
    // Git config (core.fsmonitor / core.sshCommand / credential helpers)
    &[".gitconfig"],
    &[".config", "git"],
    // Kylver's own configuration, data, state & plugins
    &[".config", "kylver"],
    &[".local", "share", "kylver"],
    &[".local", "state", "kylver"],
];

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

/// Dangerous session D-Bus destinations unconditionally forbidden in `permissions.dbus` and
/// `ReloadAction::Dbus`.
const FORBIDDEN_DBUS_DESTINATIONS: &[&str] = &[
    "org.freedesktop.systemd1",
    "org.freedesktop.secrets",
    "org.freedesktop.Flatpak",
    "org.gnome.Shell",
    "org.kde.KWin",
    "org.freedesktop.DBus",
    "org.kylver.Compositor",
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
        let id = self.id.trim();
        if id.is_empty() {
            return Err(LuauError::InvalidManifest {
                id: "<empty>".to_owned(),
                message: "manifest `id` must not be empty".to_owned(),
            });
        }
        if id != self.id
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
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
        if id == "."
            || id == ".."
            || id.contains("..")
            || id.starts_with('.')
            || id.ends_with('.')
            || !is_single_normal
        {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: "manifest `id` must be a single safe path component without leading/trailing dots or `..`".to_owned(),
            });
        }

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

        validate_relative_plugin_path(&self.id, "entry", &self.entry)?;

        let mut seen_templates = HashSet::new();
        for tmpl in &self.templates {
            validate_relative_plugin_path(&self.id, "templates", tmpl)?;
            if !seen_templates.insert(tmpl.as_str()) {
                return Err(LuauError::InvalidManifest {
                    id: self.id.clone(),
                    message: format!("duplicate template path `{tmpl}`"),
                });
            }
        }

        for path in &self.permissions.writes {
            validate_permission_path(&self.id, "permissions.writes", path, false)?;
        }
        for path in &self.permissions.reads {
            validate_permission_path(&self.id, "permissions.reads", path, true)?;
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
            validate_command_rule(&self.id, rule)?;
        }

        for rule in &self.permissions.dbus {
            validate_dbus_identifiers(&rule.destination, &rule.path, &rule.interface, &rule.method)
                .map_err(|reason| LuauError::InvalidManifest {
                    id: self.id.clone(),
                    message: format!("invalid `permissions.dbus` entry: {reason}"),
                })?;
        }

        for detect_bin in &self.detect.binaries {
            validate_detect_binary(&self.id, detect_bin)?;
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
            validate_detect_flatpak(&self.id, flatpak)?;
        }

        validate_settings_schema(&self.id, &self.settings_schema)?;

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
    let bytes = name.as_bytes();
    let mut split_at = bytes.len();
    while split_at > 0 && (bytes[split_at - 1].is_ascii_digit() || bytes[split_at - 1] == b'.') {
        split_at -= 1;
    }
    if split_at == 0 || split_at == bytes.len() {
        return None;
    }
    let suffix = &name[split_at..];
    if !suffix.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    Some(&name[..split_at])
}

/// Returns `true` if `destination` is a denylisted session/system D-Bus bus name or unique `:`
/// bus connection name.
#[must_use]
pub fn is_forbidden_dbus_destination(destination: &str) -> bool {
    let trimmed = destination.trim();
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return true;
    }
    FORBIDDEN_DBUS_DESTINATIONS.iter().any(|forbidden| {
        trimmed.eq_ignore_ascii_case(forbidden)
            || (trimmed.len() > forbidden.len()
                && trimmed[..forbidden.len()].eq_ignore_ascii_case(forbidden)
                && trimmed.as_bytes()[forbidden.len()] == b'.')
    })
}

/// Returns `true` if `anchor_rel` targets a sensitive home subpath blocked from external sync.
///
/// Accepts either:
/// - a logical anchored path (`$XDG_CONFIG_HOME/...`, `$XDG_DATA_HOME/...`, `$XDG_CACHE_HOME/...`,
///   `$XDG_STATE_HOME/...`, or `$HOME/...`), or
/// - a home-relative path (such as `.ssh/config`, `.config/kylver/theme.toml`, or `.bashrc`).
///
/// Bare anchors (`"$HOME"`, `"$XDG_CONFIG_HOME"`, etc.), unknown `$` variables, tilde paths
/// (`"~"`, `"~/.ssh/..."`), raw absolute `/` paths, NUL bytes, and `..` traversal components are
/// unconditionally treated as forbidden (`true`). Matching is exact-segment and case-sensitive
/// (Linux semantics) after collapsing redundant `/` and `.` segments.
#[must_use]
pub fn is_forbidden_sync_path(anchor_rel: &str) -> bool {
    if anchor_rel.is_empty() || anchor_rel.contains('\0') || anchor_rel.starts_with('~') {
        return true;
    }

    let Some(segments) = home_relative_segments(anchor_rel) else {
        return true;
    };

    if segments.is_empty() {
        return true;
    }

    FORBIDDEN_HOME_SUBPATHS.iter().any(|prefix| {
        segments.len() >= prefix.len()
            && prefix
                .iter()
                .zip(segments.iter())
                .all(|(forbidden, actual)| *forbidden == actual.as_str())
    })
}

fn contains_glob_meta(segment: &str) -> bool {
    segment.contains(['*', '?', '[', ']'])
}

/// Validates and canonically normalizes an anchored logical sync path.
///
/// Accepted anchors:
/// - `$XDG_CONFIG_HOME/<rel>`
/// - `$XDG_DATA_HOME/<rel>`
/// - `$XDG_CACHE_HOME/<rel>`
/// - `$XDG_STATE_HOME/<rel>`
/// - `$HOME/.<dotfile_or_dir>[/<rel>]`
///
/// Rejects raw absolute paths, unanchored relative paths, tilde paths, NUL bytes, `..` traversal
/// segments, non-dotfile paths directly under `$HOME/`, sensitive denylisted subpaths (via
/// [`is_forbidden_sync_path`]), glob metacharacters (`*`, `?`, `[`, `]`) anywhere when
/// `allow_globs` is `false`, and glob metacharacters in top-level app directory segments even when
/// `allow_globs` is `true` (preventing `$HOME/.ss*/*`, `$XDG_CONFIG_HOME/kylve*/*`,
/// `$XDG_DATA_HOME/keyring*/*`, etc.).
///
/// # Errors
/// Returns a descriptive error string explaining why the path was rejected.
pub fn normalize_sync_logical_path(raw: &str, allow_globs: bool) -> Result<String, String> {
    if raw.is_empty() {
        return Err("path must not be empty".to_owned());
    }
    if raw.contains('\0') {
        return Err("path must not contain NUL bytes".to_owned());
    }
    if raw.starts_with('/') {
        return Err(format!(
            "path `{raw}` must use a user-scoped anchor ($XDG_*_HOME/ or $HOME/.<dotfile>), not an absolute root path"
        ));
    }
    if raw.starts_with('~') {
        return Err(format!(
            "path `{raw}` must use an explicit $XDG_*_HOME/ or $HOME/.<dotfile> anchor, not `~`"
        ));
    }
    if !allow_globs && contains_glob_meta(raw) {
        return Err(format!(
            "write path `{raw}` must not contain glob wildcards (`*`, `?`, `[`, or `]`)"
        ));
    }

    let Some((anchor_prefix, _home_prefix)) = SYNC_ANCHORS
        .iter()
        .find(|(prefix, _)| raw.starts_with(prefix))
        .copied()
    else {
        return Err(format!(
            "path `{raw}` must start with $XDG_CONFIG_HOME/, $XDG_DATA_HOME/, $XDG_CACHE_HOME/, $XDG_STATE_HOME/, or $HOME/.<dotfile>"
        ));
    };

    let rest = &raw[anchor_prefix.len()..];
    let normalized_segments = normalize_relative_segments(rest).ok_or_else(|| {
        format!("path `{raw}` contains forbidden `..` traversal or invalid segments")
    })?;

    if normalized_segments.is_empty() {
        return Err(format!(
            "path `{raw}` must specify a file or subpath beneath `{anchor_prefix}`"
        ));
    }

    let first = normalized_segments[0].as_str();
    if anchor_prefix == "$HOME/"
        && (!first.starts_with('.') || first == "." || first == ".." || first.len() <= 1)
    {
        return Err(format!(
            "path `{raw}` under $HOME/ must target a dotfile or dot-directory ($HOME/.<name>)"
        ));
    }

    if allow_globs {
        if contains_glob_meta(first) {
            return Err(format!(
                "read path `{raw}` must not contain glob metacharacters in the top-level directory segment `{first}`"
            ));
        }
        if anchor_prefix == "$HOME/"
            && first == ".config"
            && let Some(sub) = normalized_segments.get(1)
            && contains_glob_meta(sub)
        {
            return Err(format!(
                "read path `{raw}` must not contain glob metacharacters in `.config/{sub}`"
            ));
        }
        if anchor_prefix == "$HOME/" && first == ".local" {
            for idx in [1_usize, 2_usize] {
                if let Some(sub) = normalized_segments.get(idx)
                    && contains_glob_meta(sub)
                {
                    return Err(format!(
                        "read path `{raw}` must not contain glob metacharacters under `.local/{sub}`"
                    ));
                }
            }
        }
    }

    let normalized = format!("{anchor_prefix}{}", normalized_segments.join("/"));

    if is_forbidden_sync_path(&normalized) {
        return Err(format!(
            "path `{raw}` targets a forbidden sensitive location"
        ));
    }

    Ok(normalized)
}

fn home_relative_segments(raw: &str) -> Option<Vec<String>> {
    if raw.contains('\0') || raw.starts_with('~') {
        return None;
    }

    let (prefix_segments, rest): (Vec<String>, &str) = if let Some((anchor_prefix, home_prefix)) =
        SYNC_ANCHORS
            .iter()
            .find(|(prefix, _)| raw.starts_with(prefix))
            .copied()
    {
        let base = if home_prefix.is_empty() {
            Vec::new()
        } else {
            home_prefix.split('/').map(str::to_owned).collect()
        };
        (base, &raw[anchor_prefix.len()..])
    } else if raw.starts_with('$') || raw.starts_with('/') {
        // Bare anchors (`$HOME`, `$XDG_CONFIG_HOME`), unknown `$VAR/...`, or raw `/` paths
        // are never valid home-relative paths.
        return None;
    } else {
        (Vec::new(), raw)
    };

    let rel_segments = normalize_relative_segments(rest)?;
    if raw.starts_with('$') && rel_segments.is_empty() {
        // Anchored path with no subpath beneath it (e.g. `$XDG_CONFIG_HOME/` or `$HOME/.`)
        return None;
    }
    let mut all = prefix_segments;
    all.extend(rel_segments);
    Some(all)
}

fn normalize_relative_segments(rel: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for segment in rel.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || segment.contains('\\') {
            return None;
        }
        out.push(segment.to_owned());
    }
    Some(out)
}

fn validate_relative_plugin_path(plugin_id: &str, field: &str, raw: &str) -> Result<(), LuauError> {
    if raw.trim().is_empty() || raw.contains('\0') || raw.contains('\\') {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!(
                "manifest `{field}` path must be non-empty without NUL bytes or backslashes"
            ),
        });
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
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
                    id: plugin_id.to_owned(),
                    message: format!(
                        "manifest `{field}` path `{raw}` must stay inside the plugin directory"
                    ),
                });
            }
        }
    }
    if !has_normal {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!("manifest `{field}` path `{raw}` must name a file"),
        });
    }
    Ok(())
}

fn validate_permission_path(
    plugin_id: &str,
    field: &str,
    raw: &str,
    allow_globs: bool,
) -> Result<(), LuauError> {
    normalize_sync_logical_path(raw, allow_globs).map_err(|reason| LuauError::InvalidManifest {
        id: plugin_id.to_owned(),
        message: format!("invalid `{field}` entry: {reason}"),
    })?;
    Ok(())
}

pub(crate) fn validate_gsettings_schema_str(schema: &str) -> Result<(), String> {
    let trimmed = schema.trim();
    if trimmed.is_empty()
        || trimmed != schema
        || trimmed.contains('\0')
        || !trimmed.contains('.')
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err(format!("invalid GSettings schema `{schema}`"));
    }
    Ok(())
}

pub(crate) fn validate_signal_process_str(process: &str) -> Result<(), String> {
    let trimmed = process.trim();
    if trimmed.is_empty()
        || trimmed != process
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
    {
        return Err(format!("invalid signal process name `{process}`"));
    }
    Ok(())
}

pub(crate) fn validate_command_program_str(program: &str) -> Result<(), String> {
    let trimmed = program.trim();
    if trimmed.is_empty()
        || trimmed != program
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(format!(
            "invalid command program `{program}` (must be a bare executable name)"
        ));
    }
    if is_forbidden_shell_program(trimmed) {
        return Err(format!(
            "command program `{program}` is a forbidden shell, interpreter, or wrapper"
        ));
    }
    Ok(())
}

fn validate_command_rule(plugin_id: &str, rule: &SyncCommandRule) -> Result<(), LuauError> {
    validate_command_program_str(&rule.program).map_err(|reason| LuauError::InvalidManifest {
        id: plugin_id.to_owned(),
        message: format!("invalid `permissions.commands` entry: {reason}"),
    })?;
    if rule.args_prefix.len() > MAX_COMMAND_ARGS {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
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
                id: plugin_id.to_owned(),
                message: format!(
                    "command rule `{}` args_prefix must not contain NUL bytes",
                    rule.program
                ),
            });
        }
    }
    Ok(())
}

pub(crate) fn validate_dbus_identifiers(
    destination: &str,
    path: &str,
    interface: &str,
    method: &str,
) -> Result<(), String> {
    if is_forbidden_dbus_destination(destination) {
        return Err(format!("D-Bus destination `{destination}` is forbidden"));
    }
    validate_dbus_well_known_name(destination, "destination")?;
    validate_dbus_object_path(path)?;
    validate_dbus_interface_name(interface)?;
    validate_dbus_member_name(method)?;
    Ok(())
}

fn validate_dbus_well_known_name(name: &str, label: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 255 || name.starts_with(':') {
        return Err(format!("invalid D-Bus {label} `{name}`"));
    }
    let elements: Vec<&str> = name.split('.').collect();
    if elements.len() < 2 {
        return Err(format!(
            "D-Bus {label} `{name}` must contain at least two `.`-separated elements"
        ));
    }
    for elem in elements {
        let Some(first) = elem.bytes().next() else {
            return Err(format!("D-Bus {label} `{name}` contains an empty element"));
        };
        if first.is_ascii_digit()
            || !elem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "D-Bus {label} `{name}` contains invalid element `{elem}`"
            ));
        }
    }
    Ok(())
}

fn validate_dbus_object_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') || path.contains('\0') {
        return Err(format!("invalid D-Bus object path `{path}`"));
    }
    if path == "/" {
        return Ok(());
    }
    if path.ends_with('/') {
        return Err(format!("D-Bus object path `{path}` must not end with `/`"));
    }
    for seg in path[1..].split('/') {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(format!(
                "D-Bus object path `{path}` contains invalid segment `{seg}`"
            ));
        }
    }
    Ok(())
}

fn validate_dbus_interface_name(interface: &str) -> Result<(), String> {
    if interface.is_empty() || interface.len() > 255 {
        return Err(format!("invalid D-Bus interface `{interface}`"));
    }
    let elements: Vec<&str> = interface.split('.').collect();
    if elements.len() < 2 {
        return Err(format!(
            "D-Bus interface `{interface}` must contain at least two `.`-separated elements"
        ));
    }
    for elem in elements {
        let Some(first) = elem.bytes().next() else {
            return Err(format!(
                "D-Bus interface `{interface}` contains an empty element"
            ));
        };
        if first.is_ascii_digit() || !elem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(format!(
                "D-Bus interface `{interface}` contains invalid element `{elem}`"
            ));
        }
    }
    Ok(())
}

fn validate_dbus_member_name(method: &str) -> Result<(), String> {
    let Some(first) = method.bytes().next() else {
        return Err("D-Bus method name must not be empty".to_owned());
    };
    if method.len() > 255
        || first.is_ascii_digit()
        || !method
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(format!("invalid D-Bus method name `{method}`"));
    }
    Ok(())
}

fn validate_detect_binary(plugin_id: &str, binary: &str) -> Result<(), LuauError> {
    let trimmed = binary.trim();
    if trimmed.is_empty()
        || trimmed != binary
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!(
                "invalid `detect.binaries` entry `{binary}` (must be a bare executable name)"
            ),
        });
    }
    Ok(())
}

fn validate_detect_flatpak(plugin_id: &str, app_id: &str) -> Result<(), LuauError> {
    let trimmed = app_id.trim();
    if trimmed.is_empty()
        || trimmed != app_id
        || trimmed.contains('\0')
        || !trimmed.contains('.')
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!("invalid `detect.flatpaks` application ID `{app_id}`"),
        });
    }
    Ok(())
}
