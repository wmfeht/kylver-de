// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::backup::{BackupStore, MAX_CONFIG_BYTES, read_bounded_string};
use super::render::has_sddm_autologin_section;
use super::{LoginManagerEnv, ManagerArg, SystemProbe, TargetArg};

// Prioritize greetd over sddm so migrated Omarchy 4.6+ systems never select stale SDDM units.
const KNOWN_DMS: &[&str] = &["greetd", "sddm", "gdm", "ly"];
pub(crate) const SDDM_MAIN_REL: &str = "/etc/sddm.conf";
pub(crate) const SDDM_DIR_REL: &str = "/etc/sddm.conf.d";
pub(crate) const SDDM_NEW_AUTOLOGIN_REL: &str = "/etc/sddm.conf.d/99-kylver-autologin.conf";
pub(crate) const GREETD_CONFIG_REL: &str = "/etc/greetd/config.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetProfile {
    Arch,
    Omarchy,
}

impl TargetProfile {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Arch => "arch",
            Self::Omarchy => "omarchy",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DetectedTarget {
    pub(crate) profile: TargetProfile,
    pub(crate) reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoginManager {
    Greetd,
    Sddm,
    Other(String),
    None,
}

impl LoginManager {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Greetd => "greetd",
            Self::Sddm => "sddm",
            Self::Other(name) => name.as_str(),
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SddmTargetFile {
    pub(crate) rel_path: String,
    pub(crate) abs_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DetectionState {
    pub(crate) target: DetectedTarget,
    pub(crate) enabled_dm: Option<String>,
    pub(crate) active_manager: LoginManager,
    pub(crate) greetd_config_exists: bool,
    pub(crate) tuigreet_available: bool,
    pub(crate) sddm_autologin_files: Vec<SddmTargetFile>,
    pub(crate) sddm_backup_present: bool,
    pub(crate) greetd_backup_present: bool,
}

pub(crate) fn join_root(root: &Path, abs_path: &str) -> PathBuf {
    let trimmed = abs_path.trim_start_matches('/');
    if root == Path::new("/") {
        PathBuf::from("/").join(trimmed)
    } else {
        root.join(trimmed)
    }
}

pub(crate) fn normalize_root(root: &Path) -> PathBuf {
    if root.as_os_str().is_empty() || root == Path::new("/") {
        return PathBuf::from("/");
    }
    let raw = root.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        PathBuf::from("/")
    } else {
        PathBuf::from(trimmed)
    }
}

pub(crate) fn detect_state(
    env: &LoginManagerEnv,
    probe: &dyn SystemProbe,
    target_arg: TargetArg,
    manager_arg: ManagerArg,
) -> Result<DetectionState> {
    let target = detect_target(env, probe, target_arg);
    let enabled_dm = detect_enabled_dm(env, probe);
    let sddm_store = BackupStore::sddm(env.root.clone(), env.state_dir.clone());
    let greetd_store = BackupStore::greetd(env.root.clone(), env.state_dir.clone());
    let sddm_autologin_files = find_sddm_autologin_files(&env.root, &sddm_store)?;
    let greetd_config_exists = join_root(&env.root, GREETD_CONFIG_REL).is_file();
    let active_manager = resolve_login_manager(
        manager_arg,
        enabled_dm.as_deref(),
        target.profile,
        greetd_config_exists,
        sddm_autologin_files.is_empty(),
    );
    let tuigreet_available = detect_tuigreet(env, probe);

    Ok(DetectionState {
        target,
        enabled_dm,
        active_manager,
        greetd_config_exists,
        tuigreet_available,
        sddm_autologin_files,
        sddm_backup_present: sddm_store.has_manifest(),
        greetd_backup_present: greetd_store.has_manifest(),
    })
}

pub(crate) fn detect_target(
    env: &LoginManagerEnv,
    probe: &dyn SystemProbe,
    target_arg: TargetArg,
) -> DetectedTarget {
    match target_arg {
        TargetArg::Arch => {
            return DetectedTarget {
                profile: TargetProfile::Arch,
                reason: "explicit --target=arch".to_owned(),
            };
        }
        TargetArg::Omarchy => {
            return DetectedTarget {
                profile: TargetProfile::Omarchy,
                reason: "explicit --target=omarchy".to_owned(),
            };
        }
        TargetArg::Auto => {}
    }

    let os_release =
        read_bounded_string(&join_root(&env.root, "/etc/os-release"), MAX_CONFIG_BYTES)
            .unwrap_or_default();
    let id = read_os_release_field(&os_release, "ID");
    let id_like = read_os_release_field(&os_release, "ID_LIKE");
    let arch_compatible = id.as_deref() == Some("omarchy")
        || id.as_deref() == Some("arch")
        || id_like
            .as_deref()
            .is_some_and(|val| val.split_whitespace().any(|tok| tok == "arch"))
        || join_root(&env.root, "/etc/arch-release").is_file();

    if let Some(reason) = detect_omarchy_reason(env, probe, id.as_deref())
        && arch_compatible
    {
        return DetectedTarget {
            profile: TargetProfile::Omarchy,
            reason,
        };
    }

    if let Some(id_val) = id.filter(|s| s == "arch") {
        return DetectedTarget {
            profile: TargetProfile::Arch,
            reason: format!("os-release ID={id_val}"),
        };
    }
    if join_root(&env.root, "/etc/arch-release").is_file() {
        return DetectedTarget {
            profile: TargetProfile::Arch,
            reason: "found /etc/arch-release".to_owned(),
        };
    }

    DetectedTarget {
        profile: TargetProfile::Arch,
        reason: "default (no Omarchy or Arch marker found)".to_owned(),
    }
}

fn detect_omarchy_reason(
    env: &LoginManagerEnv,
    probe: &dyn SystemProbe,
    os_id: Option<&str>,
) -> Option<String> {
    if os_id == Some("omarchy") {
        return Some("os-release ID=omarchy".to_owned());
    }
    if join_root(&env.root, "/etc/sddm.conf.d/99-omarchy-login.conf").is_file() {
        return Some("found /etc/sddm.conf.d/99-omarchy-login.conf".to_owned());
    }
    if join_root(&env.root, "/usr/share/omarchy").is_dir() {
        return Some("found /usr/share/omarchy".to_owned());
    }
    if let Some(home) = env.user_home.as_deref()
        && home.join(".local/share/omarchy").is_dir()
    {
        return Some("found ~/.local/share/omarchy".to_owned());
    }
    if env.is_live_root()
        && (probe.pkg_installed("omarchy-settings") || probe.pkg_installed("omarchy"))
    {
        return Some("detected installed omarchy package".to_owned());
    }
    None
}

pub(crate) fn detect_enabled_dm(env: &LoginManagerEnv, probe: &dyn SystemProbe) -> Option<String> {
    let dm_link = join_root(&env.root, "/etc/systemd/system/display-manager.service");
    if let Ok(target) = fs::read_link(&dm_link)
        && target != Path::new("/dev/null")
        && let Some(name) = target.file_name().and_then(|n| n.to_str())
    {
        return Some(name.strip_suffix(".service").unwrap_or(name).to_owned());
    }

    let systemd_dir = join_root(&env.root, "/etc/systemd/system");
    let wants_dirs = collect_wants_dirs(&systemd_dir);
    for dm in KNOWN_DMS {
        let unit = format!("{dm}.service");
        if wants_dirs.iter().any(|dir| {
            let link = dir.join(&unit);
            let Ok(meta) = fs::symlink_metadata(&link) else {
                return false;
            };
            if meta.file_type().is_symlink() {
                return fs::read_link(&link).is_ok_and(|target| target != Path::new("/dev/null"));
            }
            true
        }) {
            return Some((*dm).to_owned());
        }
    }

    if env.is_live_root() {
        for dm in KNOWN_DMS {
            if probe.unit_enabled(&format!("{dm}.service")) {
                return Some((*dm).to_owned());
            }
        }
    }

    None
}

fn collect_wants_dirs(systemd_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(systemd_dir) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().ends_with(".wants") && entry.path().is_dir() {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    dirs
}

pub(crate) fn resolve_login_manager(
    manager_arg: ManagerArg,
    enabled_dm: Option<&str>,
    target: TargetProfile,
    greetd_config_exists: bool,
    no_sddm_autologin: bool,
) -> LoginManager {
    match manager_arg {
        ManagerArg::Greetd => return LoginManager::Greetd,
        ManagerArg::Sddm => return LoginManager::Sddm,
        ManagerArg::Auto => {}
    }

    match enabled_dm {
        Some("greetd") => LoginManager::Greetd,
        Some("sddm") => LoginManager::Sddm,
        Some(other) => LoginManager::Other(other.to_owned()),
        None if target == TargetProfile::Omarchy => {
            if greetd_config_exists && no_sddm_autologin {
                LoginManager::Greetd
            } else {
                LoginManager::Sddm
            }
        }
        None => LoginManager::None,
    }
}

pub(crate) fn find_sddm_autologin_files(
    root: &Path,
    sddm_store: &BackupStore,
) -> Result<Vec<SddmTargetFile>> {
    let mut seen = BTreeSet::new();
    let mut files = Vec::new();

    let main_abs = join_root(root, SDDM_MAIN_REL);
    if file_has_autologin(&main_abs) && seen.insert(SDDM_MAIN_REL.to_owned()) {
        files.push(SddmTargetFile {
            rel_path: SDDM_MAIN_REL.to_owned(),
            abs_path: main_abs,
        });
    }

    let conf_dir = join_root(root, SDDM_DIR_REL);
    if conf_dir.is_dir() {
        let mut dropins = Vec::new();
        for entry in fs::read_dir(&conf_dir)? {
            let entry = entry?;
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if name.chars().any(char::is_control) || !name.ends_with(".conf") {
                continue;
            }
            dropins.push((format!("{SDDM_DIR_REL}/{name}"), entry.path()));
        }
        dropins.sort_by(|a, b| a.0.cmp(&b.0));
        for (rel_path, abs_path) in dropins {
            if file_has_autologin(&abs_path) && seen.insert(rel_path.clone()) {
                files.push(SddmTargetFile { rel_path, abs_path });
            }
        }
    }

    // Include files whose original [Autologin] section was previously commented out in picker mode.
    for (rel_path, abs_path) in sddm_store.modified_sddm_paths_with_autologin()? {
        if seen.insert(rel_path.clone()) {
            files.push(SddmTargetFile { rel_path, abs_path });
        }
    }

    Ok(files)
}

pub(crate) fn detect_tuigreet(env: &LoginManagerEnv, probe: &dyn SystemProbe) -> bool {
    let bin = join_root(&env.root, "/usr/bin/tuigreet");
    if let Ok(meta) = fs::metadata(&bin)
        && meta.is_file()
        && (meta.permissions().mode() & 0o111) != 0
    {
        return true;
    }
    env.is_live_root() && probe.pkg_installed("greetd-tuigreet")
}

fn file_has_autologin(path: &Path) -> bool {
    read_bounded_string(path, MAX_CONFIG_BYTES)
        .ok()
        .is_some_and(|content| has_sddm_autologin_section(&content))
}

fn read_os_release_field(content: &str, key: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(key) else {
            continue;
        };
        let Some(val) = rest.strip_prefix('=') else {
            continue;
        };
        let unquoted = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(val);
        return Some(unquoted.to_owned());
    }
    None
}
