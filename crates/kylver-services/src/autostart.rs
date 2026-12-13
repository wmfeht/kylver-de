//! Pure-Rust Freedesktop Desktop Application Autostart Specification manager.
//!
//! Manages XDG autostart `.desktop` entries across per-user (`$XDG_CONFIG_HOME/autostart` /
//! `~/.config/autostart`) and system (`$XDG_CONFIG_DIRS` + `/autostart`, defaulting to
//! `/etc/xdg/autostart`) directories with atomic writes and zero external subprocesses.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::write_file_atomic;
use crate::launcher::apps::slugify;

/// Desktop environment identifier matched case-insensitively against `OnlyShowIn=` / `NotShowIn=`.
const KYLVER_DESKTOP_NAME: &str = "Kylver";

/// Default system XDG config directory used when `$XDG_CONFIG_DIRS` is unset or empty.
const DEFAULT_SYSTEM_CONFIG_DIR: &str = "/etc/xdg";

/// Origin of a discovered XDG autostart `.desktop` entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutostartSource {
    /// Defined only in the user's autostart directory (`~/.config/autostart/`).
    User,
    /// Defined in a system autostart directory (`/etc/xdg/autostart/`) with no user override.
    System,
    /// System entry shadowed by a matching `<id>.desktop` file in the user's autostart directory.
    SystemOverridden,
}

/// Parsed Freedesktop Desktop Application Autostart entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartEntry {
    /// Filename stem without the `.desktop` suffix (e.g. `"nm-applet"`).
    pub id: String,
    /// Human-readable display name (`Name=`).
    pub name: String,
    /// Optional description (`Comment=`).
    pub comment: String,
    /// Command line executed at session login (`Exec=`).
    pub exec: String,
    /// Icon theme name or filesystem path (`Icon=`).
    pub icon: String,
    /// Effective enabled state (`!hidden && x_gnome_autostart_enabled`).
    pub enabled: bool,
    /// Whether the entry requests execution inside a terminal (`Terminal=true`).
    pub terminal: bool,
    /// Whether the entry originates from user config, system config, or a user override.
    pub source: AutostartSource,
    /// Effective `.desktop` file path (the user file for [`AutostartSource::User`] and
    /// [`AutostartSource::SystemOverridden`], or the winning system file for
    /// [`AutostartSource::System`]).
    pub desktop_path: PathBuf,
    /// Desktop environments listed in `OnlyShowIn=` (empty means unrestricted).
    pub only_show_in: Vec<String>,
    /// Desktop environments listed in `NotShowIn=`.
    pub not_show_in: Vec<String>,
}

/// Specification for creating a new user-owned XDG autostart `.desktop` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAutostartSpec {
    /// Human-readable display name written to `Name=`.
    pub name: String,
    /// Command line written to `Exec=`.
    pub exec: String,
    /// Optional description written to `Comment=`.
    #[serde(default)]
    pub comment: String,
    /// Optional icon theme name or path written to `Icon=`.
    #[serde(default)]
    pub icon: String,
    /// Whether `Terminal=true` should be set.
    #[serde(default)]
    pub terminal: bool,
}

/// Resolves the default per-user XDG autostart directory (`$XDG_CONFIG_HOME/autostart` or
/// `$HOME/.config/autostart`).
#[must_use]
pub fn default_user_autostart_dir() -> Option<PathBuf> {
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    resolve_user_autostart_dir(xdg_config_home.as_deref(), home.as_deref())
}

fn resolve_user_autostart_dir(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(config_home) = xdg_config_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(config_home).join("autostart"));
    }
    home.filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".config/autostart"))
}

/// Resolves the ordered list of system XDG autostart directories from `$XDG_CONFIG_DIRS` (each
/// entry suffixed with `/autostart`), defaulting to `["/etc/xdg/autostart"]`.
///
/// Earlier directories have higher precedence per the XDG Base Directory Specification.
#[must_use]
pub fn default_system_autostart_dirs() -> Vec<PathBuf> {
    let xdg_config_dirs = std::env::var_os("XDG_CONFIG_DIRS");
    resolve_system_autostart_dirs(xdg_config_dirs.as_deref())
}

fn resolve_system_autostart_dirs(xdg_config_dirs: Option<&OsStr>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    if let Some(raw) = xdg_config_dirs.filter(|v| !v.is_empty()) {
        for base in std::env::split_paths(raw) {
            if base.as_os_str().is_empty() {
                continue;
            }
            let candidate = base.join("autostart");
            if seen.insert(candidate.clone()) {
                dirs.push(candidate);
            }
        }
    }

    if dirs.is_empty() {
        dirs.push(PathBuf::from(DEFAULT_SYSTEM_CONFIG_DIR).join("autostart"));
    }
    dirs
}

/// Validates an autostart entry ID (`.desktop` filename stem) to ensure it cannot escape the
/// target autostart directory.
///
/// Rejects empty strings, leading/trailing whitespace, leading dots (`.`, `..`, `.hidden`),
/// `.desktop` suffixes (case-insensitive), path separators (`/` or `\`), `..` substrings, NUL
/// bytes, and ASCII/Unicode control characters.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `id` is not a safe single filename stem.
pub fn validate_autostart_id(id: &str) -> Result<&str, ServiceError> {
    let has_desktop_suffix = id.len() >= 8
        && id.is_char_boundary(id.len() - 8)
        && id[id.len() - 8..].eq_ignore_ascii_case(".desktop");
    if id.is_empty()
        || id.trim() != id
        || id.starts_with('.')
        || has_desktop_suffix
        || id.contains("..")
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
        || id.chars().any(char::is_control)
    {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid autostart entry id `{id}`"
        )));
    }

    let mut components = Path::new(id).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(part)), None) if part == OsStr::new(id) => Ok(id),
        _ => Err(ServiceError::InvalidArgs(format!(
            "invalid autostart entry id `{id}`"
        ))),
    }
}

/// Returns `true` when an entry's `OnlyShowIn=` / `NotShowIn=` desktop environment filters allow
/// it to run in Kylver.
///
/// Per the Freedesktop Desktop Application Autostart Specification:
/// - Excluded if `not_show_in` contains `"Kylver"` (case-insensitive).
/// - Excluded if `only_show_in` is non-empty and does **not** contain `"Kylver"`
///   (case-insensitive), filtering out GNOME/KDE/XFCE-only autostart entries.
#[must_use]
pub fn is_applicable_to_kylver(only_show_in: &[String], not_show_in: &[String]) -> bool {
    if not_show_in
        .iter()
        .any(|de| de.eq_ignore_ascii_case(KYLVER_DESKTOP_NAME))
    {
        return false;
    }
    if !only_show_in.is_empty()
        && !only_show_in
            .iter()
            .any(|de| de.eq_ignore_ascii_case(KYLVER_DESKTOP_NAME))
    {
        return false;
    }
    true
}

/// Lists all applicable XDG autostart entries from the default user and system directories.
#[must_use]
pub fn list_autostart_entries() -> Vec<AutostartEntry> {
    let system_dirs = default_system_autostart_dirs();
    let Some(user_dir) = default_user_autostart_dir() else {
        return list_autostart_entries_in(Path::new(""), &system_dirs);
    };
    list_autostart_entries_in(&user_dir, &system_dirs)
}

/// Lists all applicable XDG autostart entries merged across `system_dirs` (earlier directory wins)
/// and `user_dir` (user overrides system).
///
/// - Parses only the `[Desktop Entry]` group (ignoring `[Desktop Action ...]` and other groups).
/// - Computes `enabled = !hidden && x_gnome_autostart_enabled` (`Hidden` defaults to `false`,
///   `X-GNOME-Autostart-enabled` defaults to `true`).
/// - Filters entries excluded for Kylver via [`is_applicable_to_kylver`].
/// - Skips malformed entries missing `Name` or `Exec`, except minimal user shadow overrides (e.g.
///   `Hidden=true`) which inherit metadata from the shadowed system entry so disabled system apps
///   remain visible with `enabled: false` and [`AutostartSource::SystemOverridden`].
#[must_use]
pub fn list_autostart_entries_in(user_dir: &Path, system_dirs: &[PathBuf]) -> Vec<AutostartEntry> {
    let system_map = scan_system_entries(system_dirs);
    let user_map = scan_user_entries(user_dir);

    let mut entries = Vec::new();
    let mut overridden_ids = HashSet::new();

    for (id, (user_path, user_parsed)) in user_map {
        if let Some((_, sys_parsed)) = system_map.get(&id) {
            overridden_ids.insert(id.clone());
            if let Some(entry) = build_overridden_entry(&id, &user_path, &user_parsed, sys_parsed) {
                entries.push(entry);
            }
        } else if let Some(entry) =
            build_standalone_entry(&id, &user_path, &user_parsed, AutostartSource::User)
        {
            entries.push(entry);
        }
    }

    for (id, (sys_path, sys_parsed)) in system_map {
        if overridden_ids.contains(&id) {
            continue;
        }
        if let Some(entry) =
            build_standalone_entry(&id, &sys_path, &sys_parsed, AutostartSource::System)
        {
            entries.push(entry);
        }
    }

    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    entries
}

/// Enables or disables the autostart entry identified by `id` in the default user and system
/// directories.
///
/// # Errors
/// Returns [`ServiceError`] if the user autostart directory cannot be resolved, `id` is invalid or
/// not found, or atomic file persistence fails.
pub fn set_autostart_enabled(id: &str, enabled: bool) -> Result<AutostartEntry, ServiceError> {
    let user_dir = default_user_autostart_dir().ok_or_else(|| {
        ServiceError::Config("unable to resolve user XDG autostart directory".to_owned())
    })?;
    let system_dirs = default_system_autostart_dirs();
    set_autostart_enabled_in(&user_dir, &system_dirs, id, enabled)
}

/// Enables or disables the autostart entry `id` within explicit `user_dir` and `system_dirs`.
///
/// - Disabling a [`AutostartSource::System`] entry writes an atomic user shadow file at
///   `user_dir/<id>.desktop` copying essential fields with `Hidden=true` and
///   `X-GNOME-Autostart-enabled=false`.
/// - Re-enabling a [`AutostartSource::SystemOverridden`] entry removes the user shadow file when
///   it only toggled `Hidden`/`X-GNOME-Autostart-enabled` and the underlying system entry is
///   enabled; otherwise updates `Hidden=false` and `X-GNOME-Autostart-enabled=true` atomically in
///   place while preserving custom keys and sections.
/// - Toggling a [`AutostartSource::User`] entry updates `Hidden=` and `X-GNOME-Autostart-enabled=`
///   atomically in place while preserving unrelated keys and sections.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `id` is invalid, [`ServiceError::Config`] if no entry
/// with `id` exists, or [`ServiceError::Io`] if disk persistence fails.
pub fn set_autostart_enabled_in(
    user_dir: &Path,
    system_dirs: &[PathBuf],
    id: &str,
    enabled: bool,
) -> Result<AutostartEntry, ServiceError> {
    let id = validate_autostart_id(id)?;
    let system_map = scan_system_entries(system_dirs);
    let user_path = user_dir.join(format!("{id}.desktop"));
    let user_raw = match fs::read_to_string(&user_path) {
        Ok(raw) => Some(raw),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(ServiceError::Io(err)),
    };
    let sys_entry = system_map.get(id);

    match (user_raw, sys_entry) {
        (Some(raw), Some((sys_path, sys_parsed))) => {
            let user_parsed = parse_desktop_content(&raw);
            if !user_parsed.has_desktop_entry {
                return Err(ServiceError::Config(format!(
                    "malformed user autostart entry `{id}` missing [Desktop Entry]"
                )));
            }

            if enabled
                && sys_parsed.effective_enabled()
                && user_is_toggle_only_shadow(&user_parsed, sys_parsed)
            {
                let entry =
                    build_standalone_entry(id, sys_path, sys_parsed, AutostartSource::System)
                        .ok_or_else(|| {
                            ServiceError::Config(format!(
                                "system autostart entry `{id}` is not valid for Kylver"
                            ))
                        })?;
                fs::remove_file(&user_path)?;
                return Ok(entry);
            }

            let updated = update_desktop_enabled_keys(&raw, enabled);
            let reparsed = parse_desktop_content(&updated);
            let entry =
                build_overridden_entry(id, &user_path, &reparsed, sys_parsed).ok_or_else(|| {
                    ServiceError::Config(format!("autostart entry `{id}` is not valid for Kylver"))
                })?;
            write_file_atomic(&user_path, updated.as_bytes())?;
            Ok(entry)
        }
        (Some(raw), None) => {
            let user_parsed = parse_desktop_content(&raw);
            if !user_parsed.has_desktop_entry {
                return Err(ServiceError::Config(format!(
                    "malformed user autostart entry `{id}` missing [Desktop Entry]"
                )));
            }
            let updated = update_desktop_enabled_keys(&raw, enabled);
            let reparsed = parse_desktop_content(&updated);
            let entry = build_standalone_entry(id, &user_path, &reparsed, AutostartSource::User)
                .ok_or_else(|| {
                    ServiceError::Config(format!(
                        "autostart entry `{id}` is missing Name/Exec or is not valid for Kylver"
                    ))
                })?;
            write_file_atomic(&user_path, updated.as_bytes())?;
            Ok(entry)
        }
        (None, Some((sys_path, sys_parsed))) => {
            if enabled && sys_parsed.effective_enabled() {
                return build_standalone_entry(id, sys_path, sys_parsed, AutostartSource::System)
                    .ok_or_else(|| {
                        ServiceError::Config(format!(
                            "system autostart entry `{id}` is not valid for Kylver"
                        ))
                    });
            }

            let shadow_content = render_system_shadow_desktop(sys_parsed, enabled);
            let reparsed = parse_desktop_content(&shadow_content);
            let entry =
                build_overridden_entry(id, &user_path, &reparsed, sys_parsed).ok_or_else(|| {
                    ServiceError::Config(format!(
                        "system autostart entry `{id}` is not valid for Kylver"
                    ))
                })?;
            write_file_atomic(&user_path, shadow_content.as_bytes())?;
            Ok(entry)
        }
        (None, None) => Err(ServiceError::Config(format!(
            "autostart entry `{id}` not found"
        ))),
    }
}

/// Creates a new user-owned `.desktop` autostart entry in the default user autostart directory.
///
/// # Errors
/// Returns [`ServiceError`] if the user autostart directory cannot be resolved, validation fails,
/// or atomic file persistence fails.
pub fn create_autostart_entry(spec: &NewAutostartSpec) -> Result<AutostartEntry, ServiceError> {
    let user_dir = default_user_autostart_dir().ok_or_else(|| {
        ServiceError::Config("unable to resolve user XDG autostart directory".to_owned())
    })?;
    create_autostart_entry_in(&user_dir, spec)
}

/// Creates a new user-owned `.desktop` autostart entry inside `user_dir` atomically.
///
/// Validates non-empty trimmed `name` and `exec`, rejects CR/LF/NUL/control characters across all
/// fields to prevent `.desktop` key injection, and selects a collision-free `<slug>.desktop`
/// filename (`slug`, `slug-2`, `slug-3`, ...).
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if validation fails, or [`ServiceError::Io`] if atomic
/// writing fails.
pub fn create_autostart_entry_in(
    user_dir: &Path,
    spec: &NewAutostartSpec,
) -> Result<AutostartEntry, ServiceError> {
    let name = validate_desktop_field("name", &spec.name, true)?;
    let exec = validate_desktop_field("exec", &spec.exec, true)?;
    let comment = validate_desktop_field("comment", &spec.comment, false)?;
    let icon = validate_desktop_field("icon", &spec.icon, false)?;

    let id = allocate_unique_slug(user_dir, name);
    let desktop_path = user_dir.join(format!("{id}.desktop"));

    let mut content = String::new();
    content.push_str("[Desktop Entry]\n");
    content.push_str("Type=Application\n");
    content.push_str("Version=1.0\n");
    content.push_str(&format!("Name={name}\n"));
    if !comment.is_empty() {
        content.push_str(&format!("Comment={comment}\n"));
    }
    content.push_str(&format!("Exec={exec}\n"));
    if !icon.is_empty() {
        content.push_str(&format!("Icon={icon}\n"));
    }
    content.push_str(&format!(
        "Terminal={}\n",
        if spec.terminal { "true" } else { "false" }
    ));
    content.push_str("Hidden=false\n");
    content.push_str("X-GNOME-Autostart-enabled=true\n");

    write_file_atomic(&desktop_path, content.as_bytes())?;

    Ok(AutostartEntry {
        id,
        name: name.to_owned(),
        comment: comment.to_owned(),
        exec: exec.to_owned(),
        icon: icon.to_owned(),
        enabled: true,
        terminal: spec.terminal,
        source: AutostartSource::User,
        desktop_path,
        only_show_in: Vec::new(),
        not_show_in: Vec::new(),
    })
}

/// Removes a user-owned `.desktop` autostart entry from the default user autostart directory.
///
/// Refuses to remove pure system entries.
///
/// # Errors
/// Returns [`ServiceError`] if the user autostart directory cannot be resolved, `id` is invalid,
/// the entry is system-owned, the entry does not exist, or file deletion fails.
pub fn remove_autostart_entry(id: &str) -> Result<(), ServiceError> {
    let user_dir = default_user_autostart_dir().ok_or_else(|| {
        ServiceError::Config("unable to resolve user XDG autostart directory".to_owned())
    })?;
    let system_dirs = default_system_autostart_dirs();
    remove_autostart_entry_in(&user_dir, &system_dirs, id)
}

/// Removes a user-owned `.desktop` autostart entry (`user_dir/<id>.desktop`).
///
/// Refuses to delete pure [`AutostartSource::System`] entries, returning
/// [`ServiceError::PermissionDenied`] directing callers to disable the entry instead.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `id` is invalid, [`ServiceError::PermissionDenied`] if
/// `id` exists only in `system_dirs`, [`ServiceError::Config`] if `id` does not exist, or
/// [`ServiceError::Io`] if deletion fails.
pub fn remove_autostart_entry_in(
    user_dir: &Path,
    system_dirs: &[PathBuf],
    id: &str,
) -> Result<(), ServiceError> {
    let id = validate_autostart_id(id)?;
    let user_path = user_dir.join(format!("{id}.desktop"));

    if fs::symlink_metadata(&user_path).is_ok() {
        fs::remove_file(&user_path)?;
        return Ok(());
    }

    let system_map = scan_system_entries(system_dirs);
    if system_map.contains_key(id) {
        return Err(ServiceError::PermissionDenied(format!(
            "cannot delete system autostart entry `{id}`; disable it instead to create a user override"
        )));
    }

    Err(ServiceError::Config(format!(
        "autostart entry `{id}` not found"
    )))
}

#[derive(Clone, Debug, Default)]
struct ParsedDesktopEntry {
    has_desktop_entry: bool,
    entry_type: Option<String>,
    name: Option<String>,
    comment: Option<String>,
    exec: Option<String>,
    icon: Option<String>,
    terminal: Option<bool>,
    hidden: Option<bool>,
    x_gnome_autostart_enabled: Option<bool>,
    only_show_in: Option<Vec<String>>,
    not_show_in: Option<Vec<String>>,
    has_extra_keys_or_groups: bool,
}

impl ParsedDesktopEntry {
    fn is_application(&self) -> bool {
        self.entry_type
            .as_deref()
            .is_none_or(|kind| kind == "Application")
    }

    fn effective_enabled(&self) -> bool {
        let hidden = self.hidden.unwrap_or(false);
        let gnome_enabled = self.x_gnome_autostart_enabled.unwrap_or(true);
        !hidden && gnome_enabled
    }
}

fn parse_desktop_content(content: &str) -> ParsedDesktopEntry {
    let mut parsed = ParsedDesktopEntry::default();
    let mut in_entry = false;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[Desktop Entry]" {
                in_entry = true;
                parsed.has_desktop_entry = true;
            } else {
                in_entry = false;
                parsed.has_extra_keys_or_groups = true;
            }
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Type" => parsed.entry_type = Some(value.to_owned()),
            "Version" => {}
            "Name" => parsed.name = Some(value.to_owned()),
            "Comment" => parsed.comment = Some(value.to_owned()),
            "Exec" => parsed.exec = Some(value.to_owned()),
            "Icon" => parsed.icon = Some(value.to_owned()),
            "Terminal" => parsed.terminal = Some(value.eq_ignore_ascii_case("true")),
            "Hidden" => parsed.hidden = Some(value.eq_ignore_ascii_case("true")),
            "X-GNOME-Autostart-enabled" => {
                parsed.x_gnome_autostart_enabled = Some(value.eq_ignore_ascii_case("true"));
            }
            "OnlyShowIn" => parsed.only_show_in = Some(split_semicolon_list(value)),
            "NotShowIn" => parsed.not_show_in = Some(split_semicolon_list(value)),
            _ => {
                parsed.has_extra_keys_or_groups = true;
            }
        }
    }

    parsed
}

fn split_semicolon_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn scan_desktop_dir(dir: &Path) -> Vec<(String, PathBuf, ParsedDesktopEntry)> {
    if dir.as_os_str().is_empty() {
        return Vec::new();
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = read_dir
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(OsStr::to_str) == Some("desktop"))
        .collect();
    paths.sort();

    let mut out = Vec::new();
    for path in paths {
        let Some(stem) = path.file_stem().and_then(OsStr::to_str) else {
            continue;
        };
        if validate_autostart_id(stem).is_err() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let parsed = parse_desktop_content(&raw);
        if !parsed.has_desktop_entry {
            continue;
        }
        out.push((stem.to_owned(), path, parsed));
    }
    out
}

fn scan_system_entries(system_dirs: &[PathBuf]) -> BTreeMap<String, (PathBuf, ParsedDesktopEntry)> {
    let mut map = BTreeMap::new();
    for dir in system_dirs {
        for (id, path, parsed) in scan_desktop_dir(dir) {
            if map.contains_key(&id) {
                continue;
            }
            if !parsed.is_application() {
                continue;
            }
            let has_name = parsed.name.as_deref().is_some_and(|s| !s.is_empty());
            let has_exec = parsed.exec.as_deref().is_some_and(|s| !s.is_empty());
            if !has_name || !has_exec {
                continue;
            }
            map.insert(id, (path, parsed));
        }
    }
    map
}

fn scan_user_entries(user_dir: &Path) -> BTreeMap<String, (PathBuf, ParsedDesktopEntry)> {
    let mut map = BTreeMap::new();
    for (id, path, parsed) in scan_desktop_dir(user_dir) {
        map.entry(id).or_insert((path, parsed));
    }
    map
}

fn build_standalone_entry(
    id: &str,
    path: &Path,
    parsed: &ParsedDesktopEntry,
    source: AutostartSource,
) -> Option<AutostartEntry> {
    if !parsed.is_application() {
        return None;
    }
    let name = parsed.name.as_deref().filter(|s| !s.is_empty())?.to_owned();
    let exec = parsed.exec.as_deref().filter(|s| !s.is_empty())?.to_owned();
    let only_show_in = parsed.only_show_in.clone().unwrap_or_default();
    let not_show_in = parsed.not_show_in.clone().unwrap_or_default();
    if !is_applicable_to_kylver(&only_show_in, &not_show_in) {
        return None;
    }

    Some(AutostartEntry {
        id: id.to_owned(),
        name,
        comment: parsed.comment.clone().unwrap_or_default(),
        exec,
        icon: parsed.icon.clone().unwrap_or_default(),
        enabled: parsed.effective_enabled(),
        terminal: parsed.terminal.unwrap_or(false),
        source,
        desktop_path: path.to_path_buf(),
        only_show_in,
        not_show_in,
    })
}

fn build_overridden_entry(
    id: &str,
    user_path: &Path,
    user: &ParsedDesktopEntry,
    system: &ParsedDesktopEntry,
) -> Option<AutostartEntry> {
    if !user.is_application() {
        return None;
    }
    let name = user
        .name
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| system.name.as_deref().filter(|s| !s.is_empty()))?
        .to_owned();
    let exec = user
        .exec
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| system.exec.as_deref().filter(|s| !s.is_empty()))?
        .to_owned();
    let comment = user
        .comment
        .clone()
        .or_else(|| system.comment.clone())
        .unwrap_or_default();
    let icon = user
        .icon
        .clone()
        .or_else(|| system.icon.clone())
        .unwrap_or_default();
    let terminal = user.terminal.or(system.terminal).unwrap_or(false);
    let only_show_in = user
        .only_show_in
        .clone()
        .or_else(|| system.only_show_in.clone())
        .unwrap_or_default();
    let not_show_in = user
        .not_show_in
        .clone()
        .or_else(|| system.not_show_in.clone())
        .unwrap_or_default();

    if !is_applicable_to_kylver(&only_show_in, &not_show_in) {
        return None;
    }

    Some(AutostartEntry {
        id: id.to_owned(),
        name,
        comment,
        exec,
        icon,
        enabled: user.effective_enabled(),
        terminal,
        source: AutostartSource::SystemOverridden,
        desktop_path: user_path.to_path_buf(),
        only_show_in,
        not_show_in,
    })
}

fn user_is_toggle_only_shadow(user: &ParsedDesktopEntry, system: &ParsedDesktopEntry) -> bool {
    if user.has_extra_keys_or_groups {
        return false;
    }
    if user
        .entry_type
        .as_deref()
        .is_some_and(|v| v != system.entry_type.as_deref().unwrap_or("Application"))
    {
        return false;
    }
    if user
        .name
        .as_deref()
        .is_some_and(|v| Some(v) != system.name.as_deref())
    {
        return false;
    }
    if user
        .exec
        .as_deref()
        .is_some_and(|v| Some(v) != system.exec.as_deref())
    {
        return false;
    }
    if user
        .comment
        .as_deref()
        .is_some_and(|v| v != system.comment.as_deref().unwrap_or(""))
    {
        return false;
    }
    if user
        .icon
        .as_deref()
        .is_some_and(|v| v != system.icon.as_deref().unwrap_or(""))
    {
        return false;
    }
    if user
        .terminal
        .is_some_and(|v| v != system.terminal.unwrap_or(false))
    {
        return false;
    }
    if user
        .only_show_in
        .as_deref()
        .is_some_and(|v| v != system.only_show_in.as_deref().unwrap_or(&[]))
    {
        return false;
    }
    if user
        .not_show_in
        .as_deref()
        .is_some_and(|v| v != system.not_show_in.as_deref().unwrap_or(&[]))
    {
        return false;
    }
    true
}

fn sanitize_desktop_value(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !matches!(ch, '\r' | '\n' | '\0') && !ch.is_control())
        .collect()
}

fn render_system_shadow_desktop(system: &ParsedDesktopEntry, enabled: bool) -> String {
    let mut out = String::new();
    out.push_str("[Desktop Entry]\n");
    out.push_str("Type=Application\n");
    if let Some(name) = system.name.as_deref().map(sanitize_desktop_value)
        && !name.is_empty()
    {
        out.push_str(&format!("Name={name}\n"));
    }
    if let Some(comment) = system.comment.as_deref().map(sanitize_desktop_value)
        && !comment.is_empty()
    {
        out.push_str(&format!("Comment={comment}\n"));
    }
    if let Some(exec) = system.exec.as_deref().map(sanitize_desktop_value)
        && !exec.is_empty()
    {
        out.push_str(&format!("Exec={exec}\n"));
    }
    if let Some(icon) = system.icon.as_deref().map(sanitize_desktop_value)
        && !icon.is_empty()
    {
        out.push_str(&format!("Icon={icon}\n"));
    }
    if system.terminal.unwrap_or(false) {
        out.push_str("Terminal=true\n");
    }
    if let Some(only) = system.only_show_in.as_deref() {
        let cleaned: Vec<String> = only
            .iter()
            .map(|item| sanitize_desktop_value(item))
            .filter(|item| !item.is_empty())
            .collect();
        if !cleaned.is_empty() {
            out.push_str(&format!("OnlyShowIn={};\n", cleaned.join(";")));
        }
    }
    if let Some(not_in) = system.not_show_in.as_deref() {
        let cleaned: Vec<String> = not_in
            .iter()
            .map(|item| sanitize_desktop_value(item))
            .filter(|item| !item.is_empty())
            .collect();
        if !cleaned.is_empty() {
            out.push_str(&format!("NotShowIn={};\n", cleaned.join(";")));
        }
    }
    out.push_str(&format!(
        "Hidden={}\n",
        if enabled { "false" } else { "true" }
    ));
    out.push_str(&format!(
        "X-GNOME-Autostart-enabled={}\n",
        if enabled { "true" } else { "false" }
    ));
    out
}

fn insert_before_trailing_blanks(out: &mut Vec<String>, line: String) {
    let mut insert_at = out.len();
    while insert_at > 0 && out[insert_at - 1].trim().is_empty() {
        insert_at -= 1;
    }
    out.insert(insert_at, line);
}

fn update_desktop_enabled_keys(raw: &str, enabled: bool) -> String {
    let hidden_line = format!("Hidden={}", if enabled { "false" } else { "true" });
    let gnome_line = format!(
        "X-GNOME-Autostart-enabled={}",
        if enabled { "true" } else { "false" }
    );

    let mut out: Vec<String> = Vec::new();
    let mut in_entry = false;
    let mut wrote_hidden = false;
    let mut wrote_gnome = false;

    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_entry {
                if !wrote_hidden {
                    insert_before_trailing_blanks(&mut out, hidden_line.clone());
                    wrote_hidden = true;
                }
                if !wrote_gnome {
                    insert_before_trailing_blanks(&mut out, gnome_line.clone());
                    wrote_gnome = true;
                }
            }
            in_entry = trimmed == "[Desktop Entry]";
            out.push(raw_line.to_owned());
            continue;
        }

        if in_entry
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && let Some((key, _)) = trimmed.split_once('=')
        {
            match key.trim() {
                "Hidden" => {
                    if !wrote_hidden {
                        out.push(hidden_line.clone());
                        wrote_hidden = true;
                    }
                    continue;
                }
                "X-GNOME-Autostart-enabled" => {
                    if !wrote_gnome {
                        out.push(gnome_line.clone());
                        wrote_gnome = true;
                    }
                    continue;
                }
                _ => {}
            }
        }

        out.push(raw_line.to_owned());
    }

    if in_entry {
        if !wrote_hidden {
            insert_before_trailing_blanks(&mut out, hidden_line);
        }
        if !wrote_gnome {
            insert_before_trailing_blanks(&mut out, gnome_line);
        }
    }

    let mut joined = out.join("\n");
    if !joined.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

fn validate_desktop_field<'a>(
    field: &str,
    raw: &'a str,
    required: bool,
) -> Result<&'a str, ServiceError> {
    if raw.chars().any(char::is_control) {
        return Err(ServiceError::InvalidArgs(format!(
            "autostart field `{field}` must not contain control characters or newlines"
        )));
    }
    let trimmed = raw.trim();
    if required && trimmed.is_empty() {
        return Err(ServiceError::InvalidArgs(format!(
            "autostart field `{field}` must not be empty"
        )));
    }
    Ok(trimmed)
}

fn allocate_unique_slug(user_dir: &Path, name: &str) -> String {
    let base = slugify(name);
    if !user_dir.join(format!("{base}.desktop")).exists() {
        return base;
    }
    for suffix in 2u32.. {
        let candidate = format!("{base}-{suffix}");
        if !user_dir.join(format!("{candidate}.desktop")).exists() {
            return candidate;
        }
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(path, body).expect("write fixture file");
    }

    #[test]
    fn resolves_default_user_and_system_autostart_dirs() {
        assert_eq!(
            resolve_user_autostart_dir(
                Some(OsStr::new("/tmp/xdg-cfg")),
                Some(OsStr::new("/home/u"))
            ),
            Some(PathBuf::from("/tmp/xdg-cfg/autostart"))
        );
        assert_eq!(
            resolve_user_autostart_dir(Some(OsStr::new("")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/autostart"))
        );
        assert_eq!(resolve_user_autostart_dir(None, None), None);

        assert_eq!(
            resolve_system_autostart_dirs(None),
            vec![PathBuf::from("/etc/xdg/autostart")]
        );
        assert_eq!(
            resolve_system_autostart_dirs(Some(OsStr::new("/etc/custom:/etc/xdg:/etc/custom"))),
            vec![
                PathBuf::from("/etc/custom/autostart"),
                PathBuf::from("/etc/xdg/autostart"),
            ]
        );
    }

    #[test]
    fn validates_autostart_ids_strictly_against_traversal() {
        assert_eq!(
            validate_autostart_id("nm-applet").expect("valid"),
            "nm-applet"
        );
        assert_eq!(
            validate_autostart_id("org.example.MyApp_1").expect("valid"),
            "org.example.MyApp_1"
        );

        for bad in [
            "",
            "   ",
            " lead",
            "trail ",
            ".",
            "..",
            ".hidden",
            "foo.desktop",
            "FOO.DESKTOP",
            "../evil",
            "a/b",
            "a\\b",
            "foo..bar",
            "foo\0bar",
            "foo\nbar",
        ] {
            assert!(
                validate_autostart_id(bad).is_err(),
                "expected id `{bad:?}` to be rejected"
            );
        }
    }

    #[test]
    fn lists_merges_filters_ignores_actions_and_handles_minimal_hidden_shadow() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let sys_high = tmp.path().join("sys-high");
        let sys_low = tmp.path().join("sys-low");
        let user_dir = tmp.path().join("user");

        // System entry present in both sys_high and sys_low -> sys_high wins.
        write_file(
            &sys_high.join("nm-applet.desktop"),
            "[Desktop Entry]\nType=Application\nName=Network Manager\nComment=Tray network applet\nExec=nm-applet\nIcon=network-wireless\n\n[Desktop Action Quit]\nName=Should Not Override Name\nExec=false\n",
        );
        write_file(
            &sys_low.join("nm-applet.desktop"),
            "[Desktop Entry]\nType=Application\nName=Lower Precedence NM\nExec=nm-applet-old\n",
        );

        // System entry disabled via minimal user shadow file (only `Hidden=true`).
        write_file(
            &sys_high.join("tracker.desktop"),
            "[Desktop Entry]\nType=Application\nName=File Indexer\nComment=Indexes files\nExec=tracker-miner\nIcon=system-search\n",
        );
        write_file(
            &user_dir.join("tracker.desktop"),
            "[Desktop Entry]\nHidden=true\n",
        );

        // System entry disabled via X-GNOME-Autostart-enabled=false.
        write_file(
            &sys_high.join("bluetooth-applet.desktop"),
            "[Desktop Entry]\nType=Application\nName=Bluetooth Applet\nExec=blueman-applet\nX-GNOME-Autostart-enabled=false\n",
        );

        // Filtered out: NotShowIn=Kylver and OnlyShowIn=GNOME.
        write_file(
            &sys_high.join("skip-not-kylver.desktop"),
            "[Desktop Entry]\nType=Application\nName=Skip Not Kylver\nExec=skip1\nNotShowIn=KDE;kylver;\n",
        );
        write_file(
            &sys_high.join("skip-gnome-only.desktop"),
            "[Desktop Entry]\nType=Application\nName=GNOME Only\nExec=gnome-tool\nOnlyShowIn=GNOME;\n",
        );
        // Included: OnlyShowIn includes Kylver.
        write_file(
            &sys_high.join("kylver-only.desktop"),
            "[Desktop Entry]\nType=Application\nName=Kylver Companion\nExec=kylver-companion\nOnlyShowIn=Kylver;\n",
        );

        // Malformed user entry missing Exec (must be skipped).
        write_file(
            &user_dir.join("broken.desktop"),
            "[Desktop Entry]\nType=Application\nName=Broken Entry\n",
        );

        // Valid user-only entry.
        write_file(
            &user_dir.join("syncthing.desktop"),
            "[Desktop Entry]\nType=Application\nName=Syncthing\nExec=syncthing serve\nTerminal=true\n",
        );

        let entries = list_autostart_entries_in(&user_dir, &[sys_high.clone(), sys_low]);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "bluetooth-applet",
                "tracker",
                "kylver-only",
                "nm-applet",
                "syncthing",
            ]
        );

        let nm = entries.iter().find(|e| e.id == "nm-applet").expect("nm");
        assert_eq!(nm.name, "Network Manager");
        assert_eq!(nm.exec, "nm-applet");
        assert!(nm.enabled);
        assert_eq!(nm.source, AutostartSource::System);
        assert_eq!(nm.desktop_path, sys_high.join("nm-applet.desktop"));

        let tracker = entries.iter().find(|e| e.id == "tracker").expect("tracker");
        assert_eq!(tracker.name, "File Indexer");
        assert_eq!(tracker.exec, "tracker-miner");
        assert!(!tracker.enabled);
        assert_eq!(tracker.source, AutostartSource::SystemOverridden);
        assert_eq!(tracker.desktop_path, user_dir.join("tracker.desktop"));

        let bt = entries
            .iter()
            .find(|e| e.id == "bluetooth-applet")
            .expect("bt");
        assert!(!bt.enabled);
        assert_eq!(bt.source, AutostartSource::System);

        let sync = entries
            .iter()
            .find(|e| e.id == "syncthing")
            .expect("syncthing");
        assert!(sync.enabled);
        assert!(sync.terminal);
        assert_eq!(sync.source, AutostartSource::User);
    }

    #[test]
    fn full_lifecycle_toggle_system_shadow_custom_override_create_and_remove() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let sys_dir = tmp.path().join("etc-xdg-autostart");
        let user_dir = tmp.path().join("user-autostart");
        let system_dirs = vec![sys_dir.clone()];

        write_file(
            &sys_dir.join("nm-applet.desktop"),
            "[Desktop Entry]\nType=Application\nName=Network Manager\nComment=Wi-Fi tray\nExec=nm-applet\nIcon=network-wireless\n",
        );

        // 1. Disabling a System entry writes an atomic Hidden=true shadow in user_dir.
        let disabled = set_autostart_enabled_in(&user_dir, &system_dirs, "nm-applet", false)
            .expect("disable system entry");
        assert!(!disabled.enabled);
        assert_eq!(disabled.source, AutostartSource::SystemOverridden);
        assert_eq!(disabled.desktop_path, user_dir.join("nm-applet.desktop"));
        let shadow_raw = fs::read_to_string(&disabled.desktop_path).expect("read shadow");
        assert!(shadow_raw.contains("Hidden=true"));
        assert!(shadow_raw.contains("X-GNOME-Autostart-enabled=false"));

        // 2. Re-enabling a toggle-only shadow cleanly removes the shadow file back to System.
        let reenabled = set_autostart_enabled_in(&user_dir, &system_dirs, "nm-applet", true)
            .expect("re-enable system entry");
        assert!(reenabled.enabled);
        assert_eq!(reenabled.source, AutostartSource::System);
        assert_eq!(reenabled.desktop_path, sys_dir.join("nm-applet.desktop"));
        assert!(!user_dir.join("nm-applet.desktop").exists());

        // 3. Re-enabling a customized SystemOverridden entry preserves custom fields in-place.
        write_file(
            &user_dir.join("nm-applet.desktop"),
            "[Desktop Entry]\nType=Application\nName=Network Manager\nExec=nm-applet --indicator\nX-Custom-Key=keep-me\nHidden=true\n\n[Desktop Action Custom]\nName=Custom Action\nExec=true\n",
        );
        let custom_enabled = set_autostart_enabled_in(&user_dir, &system_dirs, "nm-applet", true)
            .expect("enable customized override");
        assert!(custom_enabled.enabled);
        assert_eq!(custom_enabled.source, AutostartSource::SystemOverridden);
        assert_eq!(custom_enabled.exec, "nm-applet --indicator");
        let preserved = fs::read_to_string(&custom_enabled.desktop_path).expect("read override");
        assert!(preserved.contains("X-Custom-Key=keep-me"));
        assert!(preserved.contains("[Desktop Action Custom]"));
        assert!(preserved.contains("Hidden=false"));
        assert!(preserved.contains("X-GNOME-Autostart-enabled=true"));

        // Remove the user override (exposing the underlying System entry again).
        remove_autostart_entry_in(&user_dir, &system_dirs, "nm-applet")
            .expect("remove user override");
        assert!(!user_dir.join("nm-applet.desktop").exists());

        // 4. Attempting to remove the pure System entry is refused.
        let err = remove_autostart_entry_in(&user_dir, &system_dirs, "nm-applet")
            .expect_err("must refuse deleting pure system entry");
        assert!(matches!(err, ServiceError::PermissionDenied(_)));
        assert!(sys_dir.join("nm-applet.desktop").exists());

        // 5. Creating custom user entries generates collision-free slugs and rejects control chars.
        let spec = NewAutostartSpec {
            name: "My Tool!".to_owned(),
            exec: "my-tool --tray".to_owned(),
            comment: "Starts my tool".to_owned(),
            icon: "terminal".to_owned(),
            terminal: false,
        };
        let first = create_autostart_entry_in(&user_dir, &spec).expect("create first");
        assert_eq!(first.id, "my-tool");
        assert_eq!(first.source, AutostartSource::User);
        assert!(first.enabled);

        let second = create_autostart_entry_in(&user_dir, &spec).expect("create collision");
        assert_eq!(second.id, "my-tool-2");

        // Toggle user entry off and back on preserving unrelated keys.
        write_file(
            &first.desktop_path,
            "[Desktop Entry]\nType=Application\nName=My Tool!\nExec=my-tool --tray\nX-Keep=yes\n",
        );
        let user_off = set_autostart_enabled_in(&user_dir, &system_dirs, &first.id, false)
            .expect("disable user entry");
        assert!(!user_off.enabled);
        let user_off_raw = fs::read_to_string(&first.desktop_path).expect("read user off");
        assert!(user_off_raw.contains("X-Keep=yes"));
        assert!(user_off_raw.contains("Hidden=true"));

        // Remove user-owned entry succeeds.
        remove_autostart_entry_in(&user_dir, &system_dirs, &first.id).expect("remove user entry");
        assert!(!first.desktop_path.exists());

        // Rejects empty name/exec and newline/NUL injection.
        assert!(
            create_autostart_entry_in(
                &user_dir,
                &NewAutostartSpec {
                    name: "  ".to_owned(),
                    exec: "true".to_owned(),
                    ..NewAutostartSpec::default()
                },
            )
            .is_err()
        );
        assert!(
            create_autostart_entry_in(
                &user_dir,
                &NewAutostartSpec {
                    name: "Safe".to_owned(),
                    exec: "true\nHidden=false".to_owned(),
                    ..NewAutostartSpec::default()
                },
            )
            .is_err()
        );
    }

    #[test]
    fn set_autostart_enabled_validates_before_mutating_disk_and_preserves_custom_type_overrides() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let sys_dir = tmp.path().join("etc-xdg-autostart");
        let user_dir = tmp.path().join("user-autostart");
        let system_dirs = vec![sys_dir.clone()];

        // 1. Disabling NotShowIn=Kylver or OnlyShowIn=GNOME system entries must fail WITHOUT
        //    creating user_dir or writing any shadow files.
        write_file(
            &sys_dir.join("not-kylver.desktop"),
            "[Desktop Entry]\nType=Application\nName=Not Kylver\nExec=not-kylver\nNotShowIn=Kylver;\n",
        );
        write_file(
            &sys_dir.join("gnome-only.desktop"),
            "[Desktop Entry]\nType=Application\nName=GNOME Only\nExec=gnome-only\nOnlyShowIn=GNOME;\n",
        );

        assert!(set_autostart_enabled_in(&user_dir, &system_dirs, "not-kylver", false).is_err());
        assert!(set_autostart_enabled_in(&user_dir, &system_dirs, "gnome-only", false).is_err());
        assert!(
            !user_dir.exists(),
            "failed toggles on non-Kylver entries must not create or mutate user_dir"
        );

        // 2. A custom user override with Type=Link must NOT be treated as a toggle-only shadow or
        //    deleted/mutated on re-enable.
        write_file(
            &sys_dir.join("nm-applet.desktop"),
            "[Desktop Entry]\nType=Application\nName=Network Manager\nExec=nm-applet\n",
        );
        let custom_link_content =
            "[Desktop Entry]\nType=Link\nName=Network Manager\nExec=nm-applet\nHidden=true\n";
        let user_override = user_dir.join("nm-applet.desktop");
        write_file(&user_override, custom_link_content);

        assert!(set_autostart_enabled_in(&user_dir, &system_dirs, "nm-applet", true).is_err());
        assert!(
            user_override.exists(),
            "Type=Link custom user override must not be deleted on re-enable"
        );
        assert_eq!(
            fs::read_to_string(&user_override).expect("read unchanged override"),
            custom_link_content
        );

        // 3. Toggling a malformed user-only entry missing Exec must fail without mutating the file.
        let malformed_content = "[Desktop Entry]\nType=Application\nName=Missing Exec\n";
        let malformed_path = user_dir.join("broken.desktop");
        write_file(&malformed_path, malformed_content);
        assert!(set_autostart_enabled_in(&user_dir, &system_dirs, "broken", false).is_err());
        assert_eq!(
            fs::read_to_string(&malformed_path).expect("read unchanged malformed"),
            malformed_content
        );
    }

    #[test]
    fn update_desktop_enabled_keys_preserves_action_sections_and_handles_missing_trailing_newline()
    {
        // Input deliberately has NO trailing newline and a [Desktop Action] with its own
        // `Hidden=true` key plus duplicate `Hidden=` inside `[Desktop Entry]`.
        let raw = concat!(
            "[Desktop Entry]\n",
            "Type=Application\n",
            "Name=Example App\n",
            "Exec=example-app\n",
            "Hidden=true\n",
            "Hidden=true\n",
            "X-Keep=1\n",
            "\n",
            "[Desktop Action Secondary]\n",
            "Name=Secondary\n",
            "Exec=example-app --secondary\n",
            "Hidden=true"
        );

        let updated = update_desktop_enabled_keys(raw, true);
        assert!(updated.ends_with('\n'));

        let expected = concat!(
            "[Desktop Entry]\n",
            "Type=Application\n",
            "Name=Example App\n",
            "Exec=example-app\n",
            "Hidden=false\n",
            "X-Keep=1\n",
            "X-GNOME-Autostart-enabled=true\n",
            "\n",
            "[Desktop Action Secondary]\n",
            "Name=Secondary\n",
            "Exec=example-app --secondary\n",
            "Hidden=true\n"
        );
        assert_eq!(updated, expected);

        // Also ensure render_system_shadow_desktop strips control characters safely.
        let dirty = ParsedDesktopEntry {
            has_desktop_entry: true,
            entry_type: Some("Application".to_owned()),
            name: Some("App\r\nInjected=1\0".to_owned()),
            exec: Some("app-bin\nExec=evil".to_owned()),
            ..ParsedDesktopEntry::default()
        };
        let rendered = render_system_shadow_desktop(&dirty, false);
        assert!(rendered.contains("Name=AppInjected=1\n"));
        assert!(rendered.contains("Exec=app-binExec=evil\n"));
        assert!(!rendered.contains('\0'));
        assert!(!rendered.contains('\r'));
    }
}
