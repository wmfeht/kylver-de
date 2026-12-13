//! Staged FHS tree and Arch Linux `.pkg.tar.*` archive manifest verification.
//!
//! Implements:
//! - [`run_verify_staging`] (`xtask verify-staging`): validates a staged `--destdir` tree
//!   produced by `xtask install --destdir` before packaging.
//! - [`run_verify_arch_pkg`] (`xtask verify-arch-pkg`): validates a built Arch Linux
//!   `.pkg.tar.zst` / `.pkg.tar.xz` / `.pkg.tar.gz` / `.pkg.tar` archive's `.PKGINFO`,
//!   `.INSTALL`, permissions, and FHS payload using the system `tar` binary with zero extra
//!   crate dependencies.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::Args;

use crate::fs_ops::{MODE_DATA_FILE, MODE_EXECUTABLE, join_destdir};
use crate::{BINARIES, BUNDLED_ASSET_DIRS, DBUS_TEMPLATES, SYSTEMD_UNITS, resolve_repo_root};

/// Required Arch Linux `depend` package names verified inside `.PKGINFO`.
pub const REQUIRED_ARCH_DEPENDS: &[&str] = &[
    "libinput",
    "mesa",
    "pam",
    "pipewire",
    "seatd",
    "xdg-desktop-portal",
    "libxkbcommon",
    "vulkan-icd-loader",
    "wayland",
    "polkit",
    "dbus",
];

/// Expected Arch package name in `.PKGINFO`.
pub const ARCH_PKGNAME: &str = "kylver-de";

/// Expected PAM backup entry in `.PKGINFO` (relative to package root, without leading `/`).
pub const ARCH_PAM_BACKUP_PATH: &str = "etc/pam.d/kylver-lock";

const FORBIDDEN_BUILD_PATH_FRAGMENTS: &[&str] = &["/pkg/", "pkgdir", "srcdir", "/home/", "/tmp/"];

const UNEXPANDED_PLACEHOLDERS: &[&str] = &[
    "@KYLVER_BIN@",
    "@SHELL_BIN@",
    "@PORTAL_BIN@",
    "@BIN_DIR@",
    "@DATA_DIR@",
];

const JSON_MAX_DEPTH: usize = 64;

/// CLI arguments for `xtask verify-staging`.
#[derive(Debug, Clone, Args)]
pub struct VerifyStagingArgs {
    /// Staging root directory populated by `xtask install --destdir <DIR>`.
    #[arg(long, value_name = "DIR")]
    pub destdir: PathBuf,

    /// FHS install prefix inside `--destdir` (defaults to `/usr`).
    #[arg(long, value_name = "PATH", default_value = "/usr")]
    pub prefix: PathBuf,

    /// Optional workspace root used to cross-check every bundled `extensions/kylver.*` directory.
    ///
    /// When omitted, `xtask` attempts to auto-detect the workspace root and falls back to
    /// validating the staged `extensions/` tree directly when run outside a checkout.
    #[arg(long, value_name = "DIR")]
    pub repo_root: Option<PathBuf>,
}

/// CLI arguments for `xtask verify-arch-pkg`.
#[derive(Debug, Clone, Args)]
pub struct VerifyArchPkgArgs {
    /// Path to the Arch Linux package archive (`.pkg.tar.zst`, `.pkg.tar.xz`, `.pkg.tar.gz`,
    /// or `.pkg.tar`).
    #[arg(value_name = "PACKAGE")]
    pub package: PathBuf,

    /// Optional workspace root used to cross-check every bundled `extensions/kylver.*` directory.
    ///
    /// When omitted, `xtask` attempts to auto-detect the workspace root and falls back to
    /// validating the packaged `usr/share/kylver/extensions/` entries directly.
    #[arg(long, value_name = "DIR")]
    pub repo_root: Option<PathBuf>,
}

/// Executes `xtask verify-staging`, accumulating every staging defect found and returning an
/// error listing all failures if any check fails.
pub fn run_verify_staging(args: &VerifyStagingArgs, out: &mut dyn Write) -> Result<()> {
    if !args.destdir.is_dir() {
        bail!(
            "staging destdir does not exist or is not a directory: {}",
            args.destdir.display()
        );
    }

    let mut errors = Vec::new();
    let runtime_prefix = normalize_runtime_prefix(&args.prefix);
    let staged_prefix = join_destdir(&args.destdir, &args.prefix);
    let leaked_destdir_needles = collect_destdir_leak_needles(&args.destdir, &runtime_prefix);

    // 1. All 5 binaries under `<destdir>/<prefix>/bin/<bin>` (regular file, non-empty, 0755).
    let bin_dir = staged_prefix.join("bin");
    for bin in BINARIES {
        let path = bin_dir.join(bin);
        check_staged_file(&path, MODE_EXECUTABLE, true, &mut errors);
    }

    // 2. All bundled asset directories under `<destdir>/<prefix>/share/kylver/<dest>`,
    //    bundled `extensions/kylver.*/manifest.toml`, `sync/kylver.*/{manifest.toml,sync.luau}`,
    //    `emojis/emojis.json`, and `input.toml`.
    let kylver_share = staged_prefix.join("share/kylver");
    for (_, dest_subdir) in BUNDLED_ASSET_DIRS {
        let dir = kylver_share.join(dest_subdir);
        check_staged_non_empty_dir(&dir, &mut errors);
    }

    let expected_extensions = resolve_expected_extensions(args.repo_root.as_deref(), &mut errors);
    let staged_extensions_dir = kylver_share.join("extensions");
    let verified_ext_count = check_staged_extensions(
        &staged_extensions_dir,
        expected_extensions.as_deref(),
        &mut errors,
    );

    let expected_sync_targets =
        resolve_expected_sync_targets(args.repo_root.as_deref(), &mut errors);
    let staged_sync_dir = kylver_share.join("sync");
    let verified_sync_count = check_staged_sync_targets(
        &staged_sync_dir,
        expected_sync_targets.as_deref(),
        &mut errors,
    );

    let emojis_path = kylver_share.join("emojis/emojis.json");
    if let Some(content) = read_staged_text_file(&emojis_path, MODE_DATA_FILE, &mut errors) {
        validate_emojis_json(&emojis_path.display().to_string(), &content, &mut errors);
    }

    let input_toml_path = kylver_share.join("input.toml");
    check_staged_file(&input_toml_path, MODE_DATA_FILE, true, &mut errors);

    // 3. All 4 systemd user units under `<destdir>/<prefix>/lib/systemd/user/`.
    let systemd_dir = staged_prefix.join("lib/systemd/user");
    for (_, unit_name, _) in SYSTEMD_UNITS {
        let path = systemd_dir.join(unit_name);
        if let Some(content) = read_staged_text_file(&path, MODE_DATA_FILE, &mut errors) {
            validate_systemd_unit(
                unit_name,
                &path.display().to_string(),
                &content,
                &leaked_destdir_needles,
                &mut errors,
            );
        }
    }

    // 4. All 3 D-Bus service files under `<destdir>/<prefix>/share/dbus-1/services/`.
    let dbus_dir = staged_prefix.join("share/dbus-1/services");
    for (_, dbus_name) in DBUS_TEMPLATES {
        let path = dbus_dir.join(dbus_name);
        if let Some(content) = read_staged_text_file(&path, MODE_DATA_FILE, &mut errors) {
            validate_dbus_service(
                &path.display().to_string(),
                &content,
                &leaked_destdir_needles,
                &mut errors,
            );
        }
    }

    // 5. Portal descriptors and desktop entries.
    let portal_desc = staged_prefix.join("share/xdg-desktop-portal/portals/kylver.portal");
    if let Some(content) = read_staged_text_file(&portal_desc, MODE_DATA_FILE, &mut errors) {
        validate_portal_descriptor(&portal_desc.display().to_string(), &content, &mut errors);
    }

    let portal_conf = staged_prefix.join("share/xdg-desktop-portal/kylver-portals.conf");
    if let Some(content) = read_staged_text_file(&portal_conf, MODE_DATA_FILE, &mut errors) {
        validate_portal_config(&portal_conf.display().to_string(), &content, &mut errors);
    }

    let wayland_desktop = staged_prefix.join("share/wayland-sessions/kylver.desktop");
    if let Some(content) = read_staged_text_file(&wayland_desktop, MODE_DATA_FILE, &mut errors) {
        validate_wayland_session_desktop(
            &wayland_desktop.display().to_string(),
            &content,
            &leaked_destdir_needles,
            &mut errors,
        );
    }

    let settings_desktop = staged_prefix.join("share/applications/kylver-settings.desktop");
    if let Some(content) = read_staged_text_file(&settings_desktop, MODE_DATA_FILE, &mut errors) {
        validate_settings_desktop(
            &settings_desktop.display().to_string(),
            &content,
            &leaked_destdir_needles,
            &mut errors,
        );
    }

    // 6. PAM lock-screen policy at `<destdir>/etc/pam.d/kylver-lock`.
    let pam_path = join_destdir(&args.destdir, Path::new("/etc/pam.d/kylver-lock"));
    if let Some(content) = read_staged_text_file(&pam_path, MODE_DATA_FILE, &mut errors) {
        validate_pam_policy(&pam_path.display().to_string(), &content, &mut errors);
    }

    if !errors.is_empty() {
        bail!("{}", format_error_report("staging verification", &errors));
    }

    writeln!(
        out,
        "Staging verification passed for {} (prefix {}): {} binaries, {} asset dirs, {} extensions, {} sync targets, {} systemd units, {} D-Bus services, portal/desktop entries, and PAM policy verified.",
        args.destdir.display(),
        runtime_prefix.display(),
        BINARIES.len(),
        BUNDLED_ASSET_DIRS.len(),
        verified_ext_count,
        verified_sync_count,
        SYSTEMD_UNITS.len(),
        DBUS_TEMPLATES.len()
    )?;
    Ok(())
}

/// Executes `xtask verify-arch-pkg`, inspecting a built Arch Linux `.pkg.tar.*` archive via `tar`
/// and returning an error listing all accumulated defects if any check fails.
pub fn run_verify_arch_pkg(args: &VerifyArchPkgArgs, out: &mut dyn Write) -> Result<()> {
    let meta = fs::metadata(&args.package).with_context(|| {
        format!(
            "cannot read Arch package archive {}",
            args.package.display()
        )
    })?;
    if !meta.is_file() {
        bail!(
            "Arch package path is not a regular file: {}",
            args.package.display()
        );
    }

    let entries = list_tar_archive(&args.package)?;
    let mut errors = Vec::new();
    let expected_extensions = resolve_expected_extensions(args.repo_root.as_deref(), &mut errors);
    let expected_sync_targets =
        resolve_expected_sync_targets(args.repo_root.as_deref(), &mut errors);

    // 1. `.PKGINFO` metadata verification.
    if let Some(pkginfo) =
        extract_archive_text_file(&args.package, &entries, ".PKGINFO", None, &mut errors)
    {
        validate_pkginfo(&pkginfo, &mut errors);
    }

    // 2. `.INSTALL` scriptlet presence.
    check_archive_regular_file(&entries, ".INSTALL", None, &mut errors);

    // 3. All 5 binaries under `usr/bin/*` with `-rwxr-xr-x`.
    for bin in BINARIES {
        let member = format!("usr/bin/{bin}");
        check_archive_regular_file(&entries, &member, Some("-rwxr-xr-x"), &mut errors);
    }

    // 4. All 4 systemd user units under `usr/lib/systemd/user/`.
    for (_, unit_name, _) in SYSTEMD_UNITS {
        let member = format!("usr/lib/systemd/user/{unit_name}");
        if let Some(content) = extract_archive_text_file(
            &args.package,
            &entries,
            &member,
            Some("-rw-r--r--"),
            &mut errors,
        ) {
            validate_systemd_unit(unit_name, &member, &content, &[], &mut errors);
        }
    }

    // 5. All 3 D-Bus services under `usr/share/dbus-1/services/`.
    for (_, dbus_name) in DBUS_TEMPLATES {
        let member = format!("usr/share/dbus-1/services/{dbus_name}");
        if let Some(content) = extract_archive_text_file(
            &args.package,
            &entries,
            &member,
            Some("-rw-r--r--"),
            &mut errors,
        ) {
            validate_dbus_service(&member, &content, &[], &mut errors);
        }
    }

    // 6. Portal descriptors & desktop entries.
    let portal_desc = "usr/share/xdg-desktop-portal/portals/kylver.portal";
    if let Some(content) = extract_archive_text_file(
        &args.package,
        &entries,
        portal_desc,
        Some("-rw-r--r--"),
        &mut errors,
    ) {
        validate_portal_descriptor(portal_desc, &content, &mut errors);
    }

    let portal_conf = "usr/share/xdg-desktop-portal/kylver-portals.conf";
    if let Some(content) = extract_archive_text_file(
        &args.package,
        &entries,
        portal_conf,
        Some("-rw-r--r--"),
        &mut errors,
    ) {
        validate_portal_config(portal_conf, &content, &mut errors);
    }

    let wayland_desktop = "usr/share/wayland-sessions/kylver.desktop";
    if let Some(content) = extract_archive_text_file(
        &args.package,
        &entries,
        wayland_desktop,
        Some("-rw-r--r--"),
        &mut errors,
    ) {
        validate_wayland_session_desktop(wayland_desktop, &content, &[], &mut errors);
    }

    let settings_desktop = "usr/share/applications/kylver-settings.desktop";
    if let Some(content) = extract_archive_text_file(
        &args.package,
        &entries,
        settings_desktop,
        Some("-rw-r--r--"),
        &mut errors,
    ) {
        validate_settings_desktop(settings_desktop, &content, &[], &mut errors);
    }

    // 7. PAM lock-screen policy (`etc/pam.d/kylver-lock`, `#%PAM-1.0` on line 1).
    if let Some(content) = extract_archive_text_file(
        &args.package,
        &entries,
        ARCH_PAM_BACKUP_PATH,
        Some("-rw-r--r--"),
        &mut errors,
    ) {
        validate_pam_policy(ARCH_PAM_BACKUP_PATH, &content, &mut errors);
    }

    // 8. Bundled data assets (`input.toml`, `emojis/emojis.json`, asset dirs, and extensions).
    check_archive_regular_file(
        &entries,
        "usr/share/kylver/input.toml",
        Some("-rw-r--r--"),
        &mut errors,
    );

    let emojis_member = "usr/share/kylver/emojis/emojis.json";
    if let Some(content) = extract_archive_text_file(
        &args.package,
        &entries,
        emojis_member,
        Some("-rw-r--r--"),
        &mut errors,
    ) {
        validate_emojis_json(emojis_member, &content, &mut errors);
    }

    for (_, dest_subdir) in BUNDLED_ASSET_DIRS {
        let prefix = format!("usr/share/kylver/{dest_subdir}/");
        let has_payload = entries
            .iter()
            .any(|(path, entry)| path.starts_with(&prefix) && entry.is_regular_file());
        if !has_payload {
            errors.push(format!(
                "archive missing bundled asset files under `{prefix}`"
            ));
        }
    }

    let verified_ext_count =
        check_archive_extensions(&entries, expected_extensions.as_deref(), &mut errors);
    let verified_sync_count = check_archive_sync_targets(
        &args.package,
        &entries,
        expected_sync_targets.as_deref(),
        &mut errors,
    );

    if !errors.is_empty() {
        bail!(
            "{}",
            format_error_report("Arch package verification", &errors)
        );
    }

    writeln!(
        out,
        "Arch package verification passed for {}: .PKGINFO, .INSTALL, {} binaries, {} asset dirs, {} extensions, {} sync targets, {} systemd units, {} D-Bus services, portal/desktop entries, and PAM policy verified.",
        args.package.display(),
        BINARIES.len(),
        BUNDLED_ASSET_DIRS.len(),
        verified_ext_count,
        verified_sync_count,
        SYSTEMD_UNITS.len(),
        DBUS_TEMPLATES.len()
    )?;
    Ok(())
}

fn format_error_report(label: &str, errors: &[String]) -> String {
    let mut out = format!("{label} failed with {} error(s):", errors.len());
    for (idx, err) in errors.iter().enumerate() {
        out.push_str(&format!("\n  {}. {err}", idx + 1));
    }
    out
}

fn normalize_runtime_prefix(raw_prefix: &Path) -> PathBuf {
    if raw_prefix.is_absolute() {
        raw_prefix.to_path_buf()
    } else {
        Path::new("/").join(raw_prefix)
    }
}

fn normalize_needle_str(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_slash = false;
    for ch in raw.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
            }
            prev_slash = true;
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    let mut trimmed = collapsed.trim_end_matches('/');
    while let Some(stripped) = trimmed.strip_prefix("./") {
        trimmed = stripped;
    }
    if trimmed.is_empty() && raw.starts_with('/') {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn collect_destdir_leak_needles(destdir: &Path, runtime_prefix: &Path) -> Vec<String> {
    let mut needles = Vec::new();
    let runtime_trimmed = normalize_needle_str(runtime_prefix);
    let canonical_destdir = fs::canonicalize(destdir).ok();

    let mut push_unique = |candidate: String| {
        if candidate.is_empty()
            || candidate == "/"
            || candidate == "."
            || candidate == runtime_trimmed
        {
            return;
        }
        if !needles.iter().any(|existing| existing == &candidate) {
            needles.push(candidate);
        }
    };

    // Always track normalized `<destdir>/<runtime_prefix>` (both raw and canonicalized) so
    // relative destdirs like `kylver` or ancestor destdirs like `/opt` with prefix `/opt/kylver`
    // still catch leaks (`kylver/usr/...`, `/opt/opt/kylver/...`) without colliding with valid
    // runtime paths.
    let raw_staged = join_destdir(destdir, runtime_prefix);
    push_unique(normalize_needle_str(&raw_staged));
    if let Some(canonical) = &canonical_destdir {
        let canonical_staged = join_destdir(canonical, runtime_prefix);
        push_unique(normalize_needle_str(&canonical_staged));
    }

    // Only track bare `destdir` / `canonical` when it is absolute, distinct from `runtime_prefix`,
    // and NOT a path-component ancestor of `runtime_prefix`.
    let mut push_bare_destdir = |path: &Path| {
        if !path.is_absolute() {
            return;
        }
        let trimmed = normalize_needle_str(path);
        if trimmed.len() <= 1 || trimmed == runtime_trimmed {
            return;
        }
        let ancestor_prefix = format!("{trimmed}/");
        if runtime_trimmed.starts_with(&ancestor_prefix) {
            return;
        }
        push_unique(trimmed);
    };

    push_bare_destdir(destdir);
    if let Some(canonical) = &canonical_destdir {
        push_bare_destdir(canonical);
    }

    needles
}

/// Returns `true` iff `haystack` contains `needle` aligned on valid path/argument boundaries
/// (preventing `/opt` from falsely matching `/opt-kylver`, while still matching `/opt/bin/...`,
/// `"/opt/bin/..."`, `-/opt/bin/...`, `kylver/usr/...`, or `./kylver/usr/...`).
fn contains_path_needle(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let needle_is_abs = needle.starts_with('/');
    let mut search_start = 0usize;

    while let Some(rel) = haystack.get(search_start..).and_then(|s| s.find(needle)) {
        let match_start = search_start + rel;
        let match_end = match_start + needle.len();

        let left_ok = if match_start == 0 {
            true
        } else {
            let prev = bytes.get(match_start - 1).copied();
            matches!(prev, Some(b' ' | b'\t' | b'"' | b'\'' | b'='))
                || (!needle_is_abs && prev == Some(b'/'))
                || (needle_is_abs
                    && haystack.get(..match_start).is_some_and(|prefix| {
                        prefix
                            .bytes()
                            .all(|b| matches!(b, b'-' | b'@' | b':' | b'+' | b'!'))
                    }))
        };

        let right_ok = match bytes.get(match_end).copied() {
            None => true,
            Some(b'/' | b' ' | b'\t' | b'"' | b'\'') => true,
            Some(_) => false,
        };

        if left_ok && right_ok {
            return true;
        }

        // Advance safely to the next UTF-8 character boundary.
        let step = haystack
            .get(match_start..)
            .and_then(|s| s.chars().next())
            .map_or(1, char::len_utf8);
        search_start = match_start + step;
    }

    false
}

fn resolve_expected_extensions(
    explicit_repo_root: Option<&Path>,
    errors: &mut Vec<String>,
) -> Option<Vec<String>> {
    resolve_expected_kylver_packages(explicit_repo_root, "extensions", "extensions", errors)
}

fn resolve_expected_sync_targets(
    explicit_repo_root: Option<&Path>,
    errors: &mut Vec<String>,
) -> Option<Vec<String>> {
    resolve_expected_kylver_packages(explicit_repo_root, "sync", "sync targets", errors)
}

fn resolve_expected_kylver_packages(
    explicit_repo_root: Option<&Path>,
    subdir: &str,
    label: &str,
    errors: &mut Vec<String>,
) -> Option<Vec<String>> {
    let repo_root = match explicit_repo_root {
        Some(path) => {
            if !path.is_dir() {
                let msg = format!(
                    "explicit --repo-root does not exist or is not a directory: {}",
                    path.display()
                );
                if !errors.iter().any(|existing| existing == &msg) {
                    errors.push(msg);
                }
                return None;
            }
            path.to_path_buf()
        }
        None => match resolve_repo_root(None) {
            Ok(root) => root,
            Err(_) => return None,
        },
    };

    let pkg_root = repo_root.join(subdir);
    if !pkg_root.is_dir() {
        if explicit_repo_root.is_some() {
            errors.push(format!(
                "explicit --repo-root is missing {subdir} directory: {}",
                pkg_root.display()
            ));
        }
        return None;
    }

    let entries = match fs::read_dir(&pkg_root) {
        Ok(entries) => entries,
        Err(err) => {
            errors.push(format!(
                "failed to read repository {subdir} directory {}: {err}",
                pkg_root.display()
            ));
            return None;
        }
    };

    let mut names = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                errors.push(format!(
                    "failed to iterate repository {subdir} directory {}: {err}",
                    pkg_root.display()
                ));
                continue;
            }
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("kylver.") {
            names.push(name);
        }
    }
    names.sort();

    if names.is_empty() {
        errors.push(format!(
            "no `kylver.*` bundled {label} discovered under {}",
            pkg_root.display()
        ));
        return None;
    }
    Some(names)
}

fn check_staged_file(
    path: &Path,
    expected_mode: u32,
    require_non_empty: bool,
    errors: &mut Vec<String>,
) -> bool {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            errors.push(format!("missing required staged file: {}", path.display()));
            return false;
        }
        Err(err) => {
            errors.push(format!(
                "failed to stat staged file {}: {err}",
                path.display()
            ));
            return false;
        }
    };

    if meta.file_type().is_symlink() || !meta.is_file() {
        errors.push(format!(
            "staged path must be a regular file (not symlink or directory): {}",
            path.display()
        ));
        return false;
    }

    let mut ok = true;
    if require_non_empty && meta.len() == 0 {
        errors.push(format!(
            "staged file is empty (0 bytes): {}",
            path.display()
        ));
        ok = false;
    }

    let actual_mode = meta.permissions().mode() & 0o7777;
    if actual_mode != expected_mode {
        errors.push(format!(
            "staged file {} has mode {:04o}, expected {:04o}",
            path.display(),
            actual_mode,
            expected_mode
        ));
        ok = false;
    }
    ok
}

fn read_staged_text_file(
    path: &Path,
    expected_mode: u32,
    errors: &mut Vec<String>,
) -> Option<String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            errors.push(format!("missing required staged file: {}", path.display()));
            return None;
        }
        Err(err) => {
            errors.push(format!(
                "failed to stat staged file {}: {err}",
                path.display()
            ));
            return None;
        }
    };

    if meta.file_type().is_symlink() || !meta.is_file() {
        errors.push(format!(
            "staged path must be a regular file (not symlink or directory): {}",
            path.display()
        ));
        return None;
    }

    if meta.len() == 0 {
        errors.push(format!(
            "staged file is empty (0 bytes): {}",
            path.display()
        ));
    }

    let actual_mode = meta.permissions().mode() & 0o7777;
    if actual_mode != expected_mode {
        errors.push(format!(
            "staged file {} has mode {:04o}, expected {:04o}",
            path.display(),
            actual_mode,
            expected_mode
        ));
    }

    match fs::read_to_string(path) {
        Ok(content) => Some(content),
        Err(err) => {
            errors.push(format!(
                "failed to read staged UTF-8 file {}: {err}",
                path.display()
            ));
            None
        }
    }
}

fn check_staged_non_empty_dir(dir: &Path, errors: &mut Vec<String>) {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            errors.push(format!(
                "missing required bundled asset directory: {}",
                dir.display()
            ));
            return;
        }
        Err(err) => {
            errors.push(format!(
                "failed to stat bundled asset directory {}: {err}",
                dir.display()
            ));
            return;
        }
    };

    if meta.file_type().is_symlink() || !meta.is_dir() {
        errors.push(format!(
            "bundled asset path must be a directory: {}",
            dir.display()
        ));
        return;
    }

    let mode = meta.permissions().mode() & 0o7777;
    if (mode & 0o002) != 0 {
        errors.push(format!(
            "bundled asset directory {} is world-writable (mode {:04o})",
            dir.display(),
            mode
        ));
    }

    match fs::read_dir(dir) {
        Ok(mut entries) => {
            if entries.next().is_none() {
                errors.push(format!(
                    "bundled asset directory is empty: {}",
                    dir.display()
                ));
            }
        }
        Err(err) => {
            errors.push(format!(
                "failed to read bundled asset directory {}: {err}",
                dir.display()
            ));
        }
    }
}

fn check_staged_extensions(
    staged_extensions_dir: &Path,
    expected_extensions: Option<&[String]>,
    errors: &mut Vec<String>,
) -> usize {
    let Ok(dir_meta) = fs::symlink_metadata(staged_extensions_dir) else {
        return 0;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return 0;
    }

    let mut discovered = BTreeSet::new();
    if let Ok(entries) = fs::read_dir(staged_extensions_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("kylver.") {
                discovered.insert(name);
            }
        }
    }

    let to_verify: BTreeSet<String> = match expected_extensions {
        Some(expected) => {
            let mut merged: BTreeSet<String> = expected.iter().cloned().collect();
            merged.extend(discovered.iter().cloned());
            merged
        }
        None => {
            if discovered.is_empty() {
                errors.push(format!(
                    "no `kylver.*` extension directories found under {}",
                    staged_extensions_dir.display()
                ));
            }
            discovered
        }
    };

    for ext_name in &to_verify {
        let ext_dir = staged_extensions_dir.join(ext_name);
        let meta = match fs::symlink_metadata(&ext_dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                errors.push(format!(
                    "missing bundled extension directory: {}",
                    ext_dir.display()
                ));
                continue;
            }
            Err(err) => {
                errors.push(format!(
                    "failed to stat bundled extension directory {}: {err}",
                    ext_dir.display()
                ));
                continue;
            }
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            errors.push(format!(
                "bundled extension path must be a real directory (not symlink or file): {}",
                ext_dir.display()
            ));
            continue;
        }
        let manifest = ext_dir.join("manifest.toml");
        check_staged_manifest_file(&manifest, errors);
    }

    to_verify.len()
}

fn check_staged_manifest_file(path: &Path, errors: &mut Vec<String>) {
    check_staged_plugin_file(path, "extension manifest", errors);
}

fn check_staged_plugin_file(path: &Path, label: &str, errors: &mut Vec<String>) -> bool {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            errors.push(format!("missing {label}: {}", path.display()));
            return false;
        }
        Err(err) => {
            errors.push(format!("failed to stat {label} {}: {err}", path.display()));
            return false;
        }
    };

    if meta.file_type().is_symlink() || !meta.is_file() {
        errors.push(format!(
            "{label} must be a regular file: {}",
            path.display()
        ));
        return false;
    }

    if meta.len() == 0 {
        errors.push(format!("{label} is empty: {}", path.display()));
    }

    let mode = meta.permissions().mode() & 0o7777;
    if (mode & 0o002) != 0 {
        errors.push(format!(
            "{label} {} is world-writable (mode {:04o})",
            path.display(),
            mode
        ));
    }
    if (mode & 0o7000) != 0 {
        errors.push(format!(
            "{label} {} has special permission bits set (mode {:04o})",
            path.display(),
            mode
        ));
    }
    if (mode & 0o444) != 0o444 {
        errors.push(format!(
            "{label} {} is not world-readable (mode {:04o})",
            path.display(),
            mode
        ));
    }
    true
}

fn check_staged_sync_targets(
    staged_sync_dir: &Path,
    expected_sync_targets: Option<&[String]>,
    errors: &mut Vec<String>,
) -> usize {
    let Ok(dir_meta) = fs::symlink_metadata(staged_sync_dir) else {
        return 0;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return 0;
    }

    let mut discovered = BTreeSet::new();
    if let Ok(entries) = fs::read_dir(staged_sync_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("kylver.") {
                discovered.insert(name);
            }
        }
    }

    let to_verify: BTreeSet<String> = match expected_sync_targets {
        Some(expected) => {
            let mut merged: BTreeSet<String> = expected.iter().cloned().collect();
            merged.extend(discovered.iter().cloned());
            merged
        }
        None => {
            if discovered.is_empty() {
                errors.push(format!(
                    "no `kylver.*` sync target directories found under {}",
                    staged_sync_dir.display()
                ));
            }
            discovered
        }
    };

    for target_name in &to_verify {
        let target_dir = staged_sync_dir.join(target_name);
        let meta = match fs::symlink_metadata(&target_dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                errors.push(format!(
                    "missing bundled sync target directory: {}",
                    target_dir.display()
                ));
                continue;
            }
            Err(err) => {
                errors.push(format!(
                    "failed to stat bundled sync target directory {}: {err}",
                    target_dir.display()
                ));
                continue;
            }
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            errors.push(format!(
                "bundled sync target path must be a real directory (not symlink or file): {}",
                target_dir.display()
            ));
            continue;
        }

        let manifest_path = target_dir.join("manifest.toml");
        let assets = if check_staged_plugin_file(&manifest_path, "sync manifest", errors) {
            match fs::read_to_string(&manifest_path) {
                Ok(content) => parse_sync_manifest_assets(
                    &manifest_path.display().to_string(),
                    &content,
                    errors,
                ),
                Err(err) => {
                    errors.push(format!(
                        "failed to read sync manifest {}: {err}",
                        manifest_path.display()
                    ));
                    SyncManifestAssets::default_entry()
                }
            }
        } else {
            SyncManifestAssets::default_entry()
        };

        if let Some(entry_rel) = assets.entry {
            let entry_path = target_dir.join(entry_rel);
            check_staged_plugin_file(&entry_path, "sync entry reducer", errors);
        }
        for tmpl_rel in assets.templates {
            let tmpl_path = target_dir.join(tmpl_rel);
            check_staged_plugin_file(&tmpl_path, "sync template", errors);
        }
    }

    to_verify.len()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SyncManifestAssets {
    entry: Option<String>,
    templates: Vec<String>,
}

impl SyncManifestAssets {
    fn default_entry() -> Self {
        Self {
            entry: Some("sync.luau".to_owned()),
            templates: Vec::new(),
        }
    }
}

/// Validates a canonical relative plugin file path (rejecting absolute paths, `..` traversal,
/// `./` current-dir components, backslashes, redundant slashes, and NUL bytes).
fn validate_canonical_plugin_rel_path(
    label: &str,
    field: &str,
    raw: &str,
    errors: &mut Vec<String>,
) -> Option<String> {
    let trimmed = raw.trim();
    let path = Path::new(raw);
    let has_disallowed_component = path.components().any(|c| {
        matches!(
            c,
            std::path::Component::CurDir
                | std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    });
    let has_normal = path
        .components()
        .any(|c| matches!(c, std::path::Component::Normal(_)));

    if trimmed.is_empty()
        || trimmed != raw
        || raw.contains('\0')
        || raw.contains('\\')
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains("//")
        || path.is_absolute()
        || has_disallowed_component
        || !has_normal
    {
        errors.push(format!(
            "{label}: sync manifest `{field}` path `{raw}` must be a canonical relative path inside the plugin directory"
        ));
        return None;
    }

    Some(raw.to_owned())
}

fn unquote_toml_string(raw: &str) -> Option<&str> {
    raw.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
}

/// Extracts and validates root-level `entry` (defaulting to `"sync.luau"`) and `templates = [...]`
/// paths from a sync plugin `manifest.toml`.
fn parse_sync_manifest_assets(
    label: &str,
    manifest_content: &str,
    errors: &mut Vec<String>,
) -> SyncManifestAssets {
    let mut in_root = true;
    let mut entry_value: Option<String> = None;
    let mut entry_invalid = false;
    let mut templates_raw_buf: Option<String> = None;
    let mut templates_done = false;
    let mut templates = Vec::new();

    for raw_line in manifest_content.lines() {
        if let Some(buf) = templates_raw_buf.as_mut() {
            let cleaned = strip_toml_inline_comment(raw_line).trim();
            if !cleaned.is_empty() {
                buf.push(' ');
                buf.push_str(cleaned);
            }
            if contains_unquoted_char(cleaned, ']') {
                let completed = templates_raw_buf.take().unwrap_or_default();
                parse_templates_array(label, &completed, &mut templates, errors);
                templates_done = true;
            }
            continue;
        }

        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_root = false;
            continue;
        }
        if !in_root {
            continue;
        }

        let Some((key, raw_val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let without_comment = strip_toml_inline_comment(raw_val).trim();

        if key == "entry" && entry_value.is_none() && !entry_invalid {
            match unquote_toml_string(without_comment) {
                Some(val) if !val.trim().is_empty() => {
                    entry_value = Some(val.to_owned());
                }
                _ => {
                    errors.push(format!(
                        "{label}: invalid `entry` value `{without_comment}`"
                    ));
                    entry_invalid = true;
                }
            }
        } else if key == "templates" && !templates_done {
            if !without_comment.starts_with('[') {
                errors.push(format!(
                    "{label}: `templates` must be a TOML array of strings, found `{without_comment}`"
                ));
                templates_done = true;
            } else if contains_unquoted_char(without_comment, ']') {
                parse_templates_array(label, without_comment, &mut templates, errors);
                templates_done = true;
            } else {
                templates_raw_buf = Some(without_comment.to_owned());
            }
        }
    }

    if templates_raw_buf.is_some() {
        errors.push(format!("{label}: unterminated `templates` array"));
    }

    let entry = if entry_invalid {
        None
    } else {
        let raw_entry = entry_value.unwrap_or_else(|| "sync.luau".to_owned());
        validate_canonical_plugin_rel_path(label, "entry", &raw_entry, errors)
    };

    SyncManifestAssets { entry, templates }
}

fn contains_unquoted_char(raw: &str, target: char) -> bool {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else if ch == '"' {
            in_double = true;
        } else if ch == '\'' {
            in_single = true;
        } else if ch == target {
            return true;
        }
    }
    false
}

fn parse_templates_array(
    label: &str,
    raw_array: &str,
    out: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    let trimmed = raw_array.trim();
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        errors.push(format!("{label}: invalid `templates` array `{trimmed}`"));
        return;
    };

    let mut items = Vec::new();
    let mut start = 0usize;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                ',' => {
                    items.push(inner[start..idx].trim());
                    start = idx + 1;
                }
                _ => {}
            }
        }
    }
    items.push(inner[start..].trim());

    for item in items {
        if item.is_empty() {
            continue;
        }
        match unquote_toml_string(item) {
            Some(val) => {
                if let Some(valid) =
                    validate_canonical_plugin_rel_path(label, "templates", val, errors)
                {
                    out.push(valid);
                }
            }
            None => {
                errors.push(format!(
                    "{label}: invalid non-string `templates` entry `{item}`"
                ));
            }
        }
    }
}

/// Extracts the relative `entry` path declared in a sync plugin `manifest.toml` (defaulting to
/// `"sync.luau"` when omitted) and verifies it stays safely within the plugin directory.
#[cfg(test)]
fn parse_sync_manifest_entry(
    label: &str,
    manifest_content: &str,
    errors: &mut Vec<String>,
) -> Option<String> {
    parse_sync_manifest_assets(label, manifest_content, errors).entry
}

fn strip_toml_inline_comment(raw: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &raw[..idx],
                _ => {}
            }
        }
    }
    raw
}

fn check_path_leaks(
    label: &str,
    key: &str,
    value: &str,
    leaked_destdir_needles: &[String],
    errors: &mut Vec<String>,
) {
    let mut matched_destdir_needle: Option<&str> = None;
    for needle in leaked_destdir_needles {
        if contains_path_needle(value, needle.as_str()) {
            errors.push(format!(
                "{label}: `{key}` leaks staging destdir `{needle}` in `{value}`"
            ));
            matched_destdir_needle = Some(needle.as_str());
            break;
        }
    }

    for fragment in FORBIDDEN_BUILD_PATH_FRAGMENTS {
        if value.contains(fragment)
            && !matched_destdir_needle.is_some_and(|needle| needle.contains(fragment))
        {
            errors.push(format!(
                "{label}: `{key}` leaks forbidden build/staging path fragment `{fragment}` in `{value}`"
            ));
        }
    }

    for placeholder in UNEXPANDED_PLACEHOLDERS {
        if value.contains(placeholder) {
            errors.push(format!(
                "{label}: `{key}` contains unexpanded template placeholder `{placeholder}` in `{value}`"
            ));
        }
    }
}

fn systemd_exec_is_absolute(value: &str) -> bool {
    let rest = value.trim_start_matches(['-', '@', ':', '+', '!']);
    rest.starts_with('/') || rest.starts_with("\"/") || rest.starts_with("'/")
}

fn validate_systemd_unit(
    unit_name: &str,
    label: &str,
    content: &str,
    leaked_destdir_needles: &[String],
    errors: &mut Vec<String>,
) {
    let mut has_unit = false;
    let mut has_service = false;
    let mut has_exec_start = false;
    let mut in_service = false;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if trimmed == "[Unit]" {
                has_unit = true;
            } else if trimmed == "[Service]" {
                has_service = true;
            }
            in_service = trimmed == "[Service]";
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let key = key.trim();
            let value = value.trim();
            if key == "ExecStart" {
                if value.is_empty() {
                    errors.push(format!("{label}: `ExecStart=` directive is empty"));
                } else {
                    if in_service {
                        has_exec_start = true;
                    }
                    if !systemd_exec_is_absolute(value) {
                        errors.push(format!(
                            "{label}: `ExecStart=` must invoke an absolute runtime path, found `{value}`"
                        ));
                    }
                    check_path_leaks(label, "ExecStart=", value, leaked_destdir_needles, errors);
                }
            } else if key.starts_with("Exec") && !value.is_empty() {
                check_path_leaks(
                    label,
                    &format!("{key}="),
                    value,
                    leaked_destdir_needles,
                    errors,
                );
            }
        }
    }

    if !has_unit {
        errors.push(format!("{label}: missing required `[Unit]` section header"));
    }
    if unit_name.ends_with(".service") {
        if !has_service {
            errors.push(format!(
                "{label}: missing required `[Service]` section header"
            ));
        }
        if !has_exec_start {
            errors.push(format!(
                "{label}: missing required `ExecStart=` directive inside `[Service]`"
            ));
        }
    }
}

fn validate_dbus_service(
    label: &str,
    content: &str,
    leaked_destdir_needles: &[String],
    errors: &mut Vec<String>,
) {
    let mut has_exact_header = false;
    let mut wrong_case_header: Option<String> = None;
    let mut has_name = false;
    let mut has_exec = false;
    let mut has_systemd_service = false;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == "[D-BUS Service]" {
            has_exact_header = true;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("[D-BUS Service]") {
            wrong_case_header = Some(trimmed.to_owned());
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let key = key.trim();
            let value = value.trim();
            match key {
                "Name" if !value.is_empty() => has_name = true,
                "SystemdService" if !value.is_empty() => has_systemd_service = true,
                "Exec" => {
                    if value.is_empty() {
                        errors.push(format!("{label}: `Exec=` directive is empty"));
                    } else {
                        has_exec = true;
                        let is_abs = value.starts_with('/')
                            || value.starts_with("'/")
                            || value.starts_with("\"/");
                        if !is_abs {
                            errors.push(format!(
                                "{label}: `Exec=` must invoke an absolute runtime path, found `{value}`"
                            ));
                        }
                        check_path_leaks(label, "Exec=", value, leaked_destdir_needles, errors);
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(wrong) = wrong_case_header {
        errors.push(format!(
            "{label}: invalid D-Bus section header `{wrong}`; must be exact `[D-BUS Service]`"
        ));
    } else if !has_exact_header {
        errors.push(format!(
            "{label}: missing required exact `[D-BUS Service]` header"
        ));
    }
    if !has_name {
        errors.push(format!("{label}: missing required `Name=` key"));
    }
    if !has_exec {
        errors.push(format!("{label}: missing required `Exec=` key"));
    }
    if !has_systemd_service {
        errors.push(format!("{label}: missing required `SystemdService=` key"));
    }
}

fn validate_portal_descriptor(label: &str, content: &str, errors: &mut Vec<String>) {
    let mut has_portal_section = false;
    let mut has_dbus_name = false;
    let mut has_use_in = false;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == "[portal]" {
            has_portal_section = true;
        } else if trimmed == "DBusName=org.freedesktop.impl.portal.desktop.kylver" {
            has_dbus_name = true;
        } else if let Some(val) = trimmed.strip_prefix("UseIn=")
            && val.split(';').any(|item| item.trim() == "kylver")
            && val.contains("kylver;")
        {
            has_use_in = true;
        }
    }

    if !has_portal_section {
        errors.push(format!("{label}: missing required `[portal]` section"));
    }
    if !has_dbus_name {
        errors.push(format!(
            "{label}: missing required `DBusName=org.freedesktop.impl.portal.desktop.kylver`"
        ));
    }
    if !has_use_in {
        errors.push(format!("{label}: missing required `UseIn=kylver;`"));
    }
}

fn validate_portal_config(label: &str, content: &str, errors: &mut Vec<String>) {
    let has_preferred = content.lines().any(|line| line.trim() == "[preferred]");
    if !has_preferred {
        errors.push(format!("{label}: missing required `[preferred]` section"));
    }
}

fn validate_wayland_session_desktop(
    label: &str,
    content: &str,
    leaked_destdir_needles: &[String],
    errors: &mut Vec<String>,
) {
    let mut has_desktop_entry = false;
    let mut has_exec = false;
    let mut has_desktop_names = false;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == "[Desktop Entry]" {
            has_desktop_entry = true;
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let key = key.trim();
            let value = value.trim();
            match key {
                "Exec" => {
                    if value.is_empty() {
                        errors.push(format!("{label}: `Exec=` key is empty"));
                    } else {
                        has_exec = true;
                        check_path_leaks(label, "Exec=", value, leaked_destdir_needles, errors);
                    }
                }
                "TryExec" if !value.is_empty() => {
                    check_path_leaks(label, "TryExec=", value, leaked_destdir_needles, errors);
                }
                "DesktopNames" if value.split(';').any(|name| name.trim() == "kylver") => {
                    has_desktop_names = true;
                }
                _ => {}
            }
        }
    }

    if !has_desktop_entry {
        errors.push(format!(
            "{label}: missing required `[Desktop Entry]` section"
        ));
    }
    if !has_exec {
        errors.push(format!("{label}: missing required `Exec=` key"));
    }
    if !has_desktop_names {
        errors.push(format!("{label}: missing required `DesktopNames=kylver`"));
    }
}

fn validate_settings_desktop(
    label: &str,
    content: &str,
    leaked_destdir_needles: &[String],
    errors: &mut Vec<String>,
) {
    let mut has_desktop_entry = false;
    let mut has_exec = false;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == "[Desktop Entry]" {
            has_desktop_entry = true;
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let key = key.trim();
            let value = value.trim();
            if key == "Exec" {
                if value.is_empty() {
                    errors.push(format!("{label}: `Exec=` key is empty"));
                } else {
                    has_exec = true;
                    check_path_leaks(label, "Exec=", value, leaked_destdir_needles, errors);
                }
            }
        }
    }

    if !has_desktop_entry {
        errors.push(format!(
            "{label}: missing required `[Desktop Entry]` section"
        ));
    }
    if !has_exec {
        errors.push(format!("{label}: missing required `Exec=` key"));
    }
}

fn validate_pam_policy(label: &str, content: &str, errors: &mut Vec<String>) {
    match content.lines().next() {
        Some(first_line) if first_line.starts_with("#%PAM-1.0") => {}
        Some(first_line) => {
            errors.push(format!(
                "{label}: first line must start with `#%PAM-1.0`, found `{first_line}`"
            ));
        }
        None => {
            errors.push(format!(
                "{label}: PAM policy file is empty (first line must start with `#%PAM-1.0`)"
            ));
        }
    }
}

fn validate_emojis_json(label: &str, content: &str, errors: &mut Vec<String>) {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        errors.push(format!("{label}: emojis JSON file is empty"));
        return;
    }

    if let Err(err) = validate_non_empty_json_container(trimmed) {
        errors.push(format!("{label}: invalid emojis JSON ({err})"));
    }
}

/// Validates RFC 8259 JSON syntax with zero external dependencies and ensures the root value is a
/// non-empty JSON array or object.
fn validate_non_empty_json_container(input: &str) -> std::result::Result<(), String> {
    let mut parser = JsonValidator {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    match parser.peek() {
        Some(b'[') => {
            let count = parser.parse_array(0)?;
            if count == 0 {
                return Err("top-level JSON array must not be empty".to_owned());
            }
        }
        Some(b'{') => {
            let count = parser.parse_object(0)?;
            if count == 0 {
                return Err("top-level JSON object must not be empty".to_owned());
            }
        }
        Some(other) => {
            return Err(format!(
                "expected top-level JSON array `[` or object `{{`, found byte 0x{other:02x} at offset {}",
                parser.pos
            ));
        }
        None => return Err("unexpected empty input".to_owned()),
    }
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing characters at byte offset {}", parser.pos));
    }
    Ok(())
}

struct JsonValidator<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl JsonValidator<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let byte = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        Some(byte)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> std::result::Result<(), String> {
        if depth > JSON_MAX_DEPTH {
            return Err(format!("JSON nesting exceeds limit ({JSON_MAX_DEPTH})"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => {
                self.parse_object(depth + 1)?;
                Ok(())
            }
            Some(b'[') => {
                self.parse_array(depth + 1)?;
                Ok(())
            }
            Some(b'"') => self.parse_string(),
            Some(b't') => self.expect_literal(b"true"),
            Some(b'f') => self.expect_literal(b"false"),
            Some(b'n') => self.expect_literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(other) => Err(format!(
                "unexpected byte 0x{other:02x} at offset {}",
                self.pos
            )),
            None => Err(format!("unexpected EOF at offset {}", self.pos)),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> std::result::Result<(), String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("invalid JSON literal at offset {}", self.pos))
        }
    }

    fn parse_object(&mut self, depth: usize) -> std::result::Result<usize, String> {
        if self.next_byte() != Some(b'{') {
            return Err(format!("expected `{{` at offset {}", self.pos));
        }
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(0);
        }
        let mut count = 0usize;
        loop {
            self.skip_ws();
            self.parse_string()?;
            self.skip_ws();
            if self.next_byte() != Some(b':') {
                return Err(format!("expected `:` at offset {}", self.pos));
            }
            self.parse_value(depth)?;
            count += 1;
            self.skip_ws();
            match self.next_byte() {
                Some(b',') => continue,
                Some(b'}') => return Ok(count),
                _ => return Err(format!("expected `,` or `}}` at offset {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> std::result::Result<usize, String> {
        if self.next_byte() != Some(b'[') {
            return Err(format!("expected `[` at offset {}", self.pos));
        }
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(0);
        }
        let mut count = 0usize;
        loop {
            self.parse_value(depth)?;
            count += 1;
            self.skip_ws();
            match self.next_byte() {
                Some(b',') => continue,
                Some(b']') => return Ok(count),
                _ => return Err(format!("expected `,` or `]` at offset {}", self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> std::result::Result<(), String> {
        if self.next_byte() != Some(b'"') {
            return Err(format!("expected `\"` at offset {}", self.pos));
        }
        while let Some(b) = self.next_byte() {
            match b {
                b'"' => return Ok(()),
                b'\\' => match self.next_byte() {
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {}
                    Some(b'u') => {
                        for _ in 0..4 {
                            match self.next_byte() {
                                Some(h) if h.is_ascii_hexdigit() => {}
                                _ => {
                                    return Err(format!(
                                        "invalid \\uXXXX escape at offset {}",
                                        self.pos
                                    ));
                                }
                            }
                        }
                    }
                    _ => return Err(format!("invalid string escape at offset {}", self.pos)),
                },
                0x00..=0x1f => {
                    return Err(format!(
                        "unescaped control character in JSON string at offset {}",
                        self.pos
                    ));
                }
                _ => {}
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_number(&mut self) -> std::result::Result<(), String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.next_byte() {
            Some(b'0') => {}
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid JSON number at offset {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.next_byte(), Some(b'0'..=b'9')) {
                return Err(format!(
                    "expected fractional digit in JSON number at offset {}",
                    self.pos
                ));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.next_byte(), Some(b'0'..=b'9')) {
                return Err(format!(
                    "expected exponent digit in JSON number at offset {}",
                    self.pos
                ));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct ArchiveEntry {
    mode: String,
    size: u64,
    raw_path: String,
}

impl ArchiveEntry {
    fn is_regular_file(&self) -> bool {
        self.mode.starts_with('-')
    }

    fn is_world_writable(&self) -> bool {
        self.mode.as_bytes().get(8) == Some(&b'w')
    }

    fn is_world_readable(&self) -> bool {
        self.mode.as_bytes().get(7) == Some(&b'r')
    }

    fn has_special_mode_bits(&self) -> bool {
        let bytes = self.mode.as_bytes();
        matches!(bytes.get(3), Some(b's' | b'S'))
            || matches!(bytes.get(6), Some(b's' | b'S'))
            || matches!(bytes.get(9), Some(b't' | b'T'))
    }
}

fn is_zstd_archive(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zst"))
}

fn build_tar_base_command(archive: &Path) -> Command {
    let mut cmd = Command::new("tar");
    cmd.env("LC_ALL", "C").env("TZ", "UTC");
    cmd.arg("--force-local");
    if is_zstd_archive(archive) {
        cmd.arg("--zstd");
    }
    let mut file_arg = OsString::from("--file=");
    file_arg.push(archive.as_os_str());
    cmd.arg(file_arg);
    cmd
}

fn format_tar_failure(action: &str, archive: &Path, stderr: &[u8]) -> String {
    let stderr_text = String::from_utf8_lossy(stderr).trim().to_owned();
    let zstd_hint = if is_zstd_archive(archive) && stderr_text.to_ascii_lowercase().contains("zstd")
    {
        " (ensure `zstd` is installed on PATH to inspect `.zst` archives)"
    } else {
        ""
    };
    format!(
        "failed to {action} Arch package archive {}: {stderr_text}{zstd_hint}",
        archive.display()
    )
}

fn list_tar_archive(archive: &Path) -> Result<BTreeMap<String, ArchiveEntry>> {
    let mut cmd = build_tar_base_command(archive);
    cmd.arg("-tv");
    let output = cmd
        .output()
        .with_context(|| format!("invoke `tar` to list {}", archive.display()))?;
    if !output.status.success() {
        bail!("{}", format_tar_failure("list", archive, &output.stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut entries = BTreeMap::new();
    for line in stdout.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            continue;
        }
        let Some((normalized_path, entry)) = parse_tar_tv_line(trimmed) else {
            bail!(
                "unable to parse `tar -tv` entry line from {}: `{trimmed}`",
                archive.display()
            );
        };
        entries.insert(normalized_path, entry);
    }
    Ok(entries)
}

fn parse_tar_tv_line(line: &str) -> Option<(String, ArchiveEntry)> {
    let tokens = split_whitespace_with_spans(line);
    if tokens.len() < 6 {
        return None;
    }

    let raw_mode = tokens.first()?.0;
    if raw_mode.len() < 10 {
        return None;
    }
    let mode = raw_mode.get(..10)?.to_owned();

    // GNU `tar -tv`: `<mode> <user/group> <size> <YYYY-MM-DD> <HH:MM[:SS]> <path>`
    // BSD `tar -tv`: `<mode> <nlink> <user> <group> <size> <Mon> <DD> <HH:MM|YYYY> <path>`
    let (size_token, path_start) =
        if tokens.get(1)?.0.contains('/') && looks_like_iso_date(tokens.get(3)?.0) {
            let time_end = tokens.get(4)?.2;
            (tokens.get(2)?.0, time_end)
        } else if tokens.len() >= 9 {
            let time_end = tokens.get(7)?.2;
            (tokens.get(4)?.0, time_end)
        } else {
            return None;
        };

    let size = size_token.parse::<u64>().unwrap_or(0);
    let remainder = line.get(path_start..)?;
    let raw_member = remainder
        .strip_prefix(' ')
        .unwrap_or_else(|| remainder.trim_start());
    if raw_member.is_empty() {
        return None;
    }

    let raw_path = if mode.starts_with('l') {
        raw_member
            .split_once(" -> ")
            .map_or(raw_member, |(lhs, _)| lhs)
            .to_owned()
    } else if mode.starts_with('h') {
        raw_member
            .split_once(" link to ")
            .map_or(raw_member, |(lhs, _)| lhs)
            .to_owned()
    } else {
        raw_member.to_owned()
    };

    let normalized_path = normalize_archive_member_path(&raw_path);
    Some((
        normalized_path,
        ArchiveEntry {
            mode,
            size,
            raw_path,
        },
    ))
}

fn split_whitespace_with_spans(line: &str) -> Vec<(&str, usize, usize)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }
        let start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if let Some(slice) = line.get(start..idx) {
            out.push((slice, start, idx));
        }
    }
    out
}

fn looks_like_iso_date(token: &str) -> bool {
    let b = token.as_bytes();
    b.len() == 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn normalize_archive_member_path(raw: &str) -> String {
    let mut path = raw;
    while let Some(stripped) = path.strip_prefix("./") {
        path = stripped;
    }
    while let Some(stripped) = path.strip_prefix('/') {
        path = stripped;
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        ".".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn extract_tar_member(archive: &Path, raw_member: &str) -> Result<String> {
    let mut cmd = build_tar_base_command(archive);
    cmd.args(["--no-wildcards", "-xO", "--", raw_member]);
    let output = cmd.output().with_context(|| {
        format!(
            "invoke `tar` to extract `{raw_member}` from {}",
            archive.display()
        )
    })?;
    if !output.status.success() {
        bail!(
            "{}",
            format_tar_failure(
                &format!("extract `{raw_member}` from"),
                archive,
                &output.stderr
            )
        );
    }
    String::from_utf8(output.stdout).with_context(|| {
        format!(
            "archive member `{raw_member}` in {} is not valid UTF-8",
            archive.display()
        )
    })
}

fn check_archive_regular_file<'a>(
    entries: &'a BTreeMap<String, ArchiveEntry>,
    member: &str,
    expected_mode: Option<&str>,
    errors: &mut Vec<String>,
) -> Option<&'a ArchiveEntry> {
    let Some(entry) = entries.get(member) else {
        errors.push(format!("archive missing required file `{member}`"));
        return None;
    };
    if !entry.is_regular_file() {
        errors.push(format!(
            "archive member `{member}` must be a regular file, found mode `{}`",
            entry.mode
        ));
        return None;
    }
    if entry.size == 0 {
        errors.push(format!("archive member `{member}` is empty (0 bytes)"));
    }
    if let Some(expected) = expected_mode
        && entry.mode != expected
    {
        errors.push(format!(
            "archive member `{member}` has mode `{}`, expected `{expected}`",
            entry.mode
        ));
    }
    Some(entry)
}

fn extract_archive_text_file(
    archive: &Path,
    entries: &BTreeMap<String, ArchiveEntry>,
    member: &str,
    expected_mode: Option<&str>,
    errors: &mut Vec<String>,
) -> Option<String> {
    let entry = check_archive_regular_file(entries, member, expected_mode, errors)?;
    match extract_tar_member(archive, &entry.raw_path) {
        Ok(content) => Some(content),
        Err(err) => {
            errors.push(err.to_string());
            None
        }
    }
}

fn check_archive_extensions(
    entries: &BTreeMap<String, ArchiveEntry>,
    expected_extensions: Option<&[String]>,
    errors: &mut Vec<String>,
) -> usize {
    let mut discovered = BTreeSet::new();
    for (path, entry) in entries {
        if let Some(rest) = path.strip_prefix("usr/share/kylver/extensions/")
            && let Some((ext_name, file_part)) = rest.split_once('/')
            && ext_name.starts_with("kylver.")
            && file_part == "manifest.toml"
            && entry.is_regular_file()
        {
            discovered.insert(ext_name.to_owned());
        }
    }

    let to_verify: BTreeSet<String> = match expected_extensions {
        Some(expected) => {
            let mut merged: BTreeSet<String> = expected.iter().cloned().collect();
            merged.extend(discovered.iter().cloned());
            merged
        }
        None => {
            if discovered.is_empty() {
                errors.push(
                    "archive missing bundled `usr/share/kylver/extensions/kylver.*/manifest.toml` entries"
                        .to_owned(),
                );
            }
            discovered
        }
    };

    for ext_name in &to_verify {
        let member = format!("usr/share/kylver/extensions/{ext_name}/manifest.toml");
        if let Some(entry) = check_archive_regular_file(entries, &member, None, errors) {
            check_archive_plugin_file_perms(&member, entry, errors);
        }
    }

    to_verify.len()
}

fn check_archive_plugin_file_perms(member: &str, entry: &ArchiveEntry, errors: &mut Vec<String>) {
    if entry.is_world_writable() {
        errors.push(format!(
            "archive member `{member}` is world-writable (`{}`)",
            entry.mode
        ));
    }
    if entry.has_special_mode_bits() {
        errors.push(format!(
            "archive member `{member}` has special permission bits set (`{}`)",
            entry.mode
        ));
    }
    if !entry.is_world_readable() {
        errors.push(format!(
            "archive member `{member}` is not world-readable (`{}`)",
            entry.mode
        ));
    }
}

fn check_archive_sync_targets(
    archive: &Path,
    entries: &BTreeMap<String, ArchiveEntry>,
    expected_sync_targets: Option<&[String]>,
    errors: &mut Vec<String>,
) -> usize {
    let mut discovered = BTreeSet::new();
    for (path, entry) in entries {
        if let Some(rest) = path.strip_prefix("usr/share/kylver/sync/")
            && let Some((target_name, file_part)) = rest.split_once('/')
            && target_name.starts_with("kylver.")
            && file_part == "manifest.toml"
            && entry.is_regular_file()
        {
            discovered.insert(target_name.to_owned());
        }
    }

    let to_verify: BTreeSet<String> = match expected_sync_targets {
        Some(expected) => {
            let mut merged: BTreeSet<String> = expected.iter().cloned().collect();
            merged.extend(discovered.iter().cloned());
            merged
        }
        None => {
            if discovered.is_empty() {
                errors.push(
                    "archive missing bundled `usr/share/kylver/sync/kylver.*/manifest.toml` entries"
                        .to_owned(),
                );
            }
            discovered
        }
    };

    for target_name in &to_verify {
        let manifest_member = format!("usr/share/kylver/sync/{target_name}/manifest.toml");
        let assets = if let Some(entry) =
            check_archive_regular_file(entries, &manifest_member, None, errors)
        {
            check_archive_plugin_file_perms(&manifest_member, entry, errors);
            match extract_tar_member(archive, &entry.raw_path) {
                Ok(content) => parse_sync_manifest_assets(&manifest_member, &content, errors),
                Err(err) => {
                    errors.push(err.to_string());
                    SyncManifestAssets::default_entry()
                }
            }
        } else {
            SyncManifestAssets::default_entry()
        };

        if let Some(entry_rel) = assets.entry {
            let entry_member = format!("usr/share/kylver/sync/{target_name}/{entry_rel}");
            if let Some(entry) = check_archive_regular_file(entries, &entry_member, None, errors) {
                check_archive_plugin_file_perms(&entry_member, entry, errors);
            }
        }

        for tmpl_rel in assets.templates {
            let tmpl_member = format!("usr/share/kylver/sync/{target_name}/{tmpl_rel}");
            if let Some(entry) = check_archive_regular_file(entries, &tmpl_member, None, errors) {
                check_archive_plugin_file_perms(&tmpl_member, entry, errors);
            }
        }
    }

    to_verify.len()
}

fn validate_pkginfo(content: &str, errors: &mut Vec<String>) {
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            values
                .entry(key.trim().to_owned())
                .or_default()
                .push(value.trim().to_owned());
        }
    }

    match values.get("pkgname").and_then(|v| v.first()) {
        Some(name) if name == ARCH_PKGNAME => {}
        Some(other) => errors.push(format!(
            ".PKGINFO: `pkgname` is `{other}`, expected `{ARCH_PKGNAME}`"
        )),
        None => errors.push(format!(
            ".PKGINFO: missing required `pkgname = {ARCH_PKGNAME}`"
        )),
    }

    match values.get("pkgver").and_then(|v| v.first()) {
        Some(ver) if is_valid_arch_pkginfo_pkgver(ver) => {}
        Some(invalid) => errors.push(format!(".PKGINFO: invalid Arch `pkgver` value `{invalid}`")),
        None => errors.push(".PKGINFO: missing required `pkgver`".to_owned()),
    }

    match values.get("arch").and_then(|v| v.first()) {
        Some(arch)
            if !arch.is_empty() && arch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
        }
        Some(invalid) => errors.push(format!(".PKGINFO: invalid `arch` value `{invalid}`")),
        None => errors.push(".PKGINFO: missing required `arch`".to_owned()),
    }

    let backups = values.get("backup").map(Vec::as_slice).unwrap_or(&[]);
    if !backups.iter().any(|b| b == ARCH_PAM_BACKUP_PATH) {
        errors.push(format!(
            ".PKGINFO: missing required `backup = {ARCH_PAM_BACKUP_PATH}`"
        ));
    }

    let depends: BTreeSet<&str> = values
        .get("depend")
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .map(|dep| {
            dep.split(['>', '<', '='])
                .next()
                .map_or(dep.as_str(), str::trim)
        })
        .collect();

    for req in REQUIRED_ARCH_DEPENDS {
        if !depends.contains(req) {
            errors.push(format!(".PKGINFO: missing required `depend = {req}`"));
        }
    }
}

/// Validates an Arch Linux `.PKGINFO` `pkgver` string (`[epoch:]<ver>[-<pkgrel>]`).
fn is_valid_arch_pkginfo_pkgver(raw: &str) -> bool {
    if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }

    let rest = match raw.split_once(':') {
        Some((epoch, after)) => {
            if epoch.is_empty() || !epoch.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            after
        }
        None => raw,
    };

    let (ver, rel) = match rest.split_once('-') {
        Some((ver, rel)) => (ver, Some(rel)),
        None => (rest, None),
    };

    let ver_valid = !ver.is_empty()
        && !ver.starts_with('.')
        && ver
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+'));
    if !ver_valid {
        return false;
    }

    if let Some(rel) = rel {
        if rel.is_empty() || rel.starts_with('.') || rel.ends_with('.') || rel.contains("..") {
            return false;
        }
        if !rel.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_pkgver_validation_accepts_valid_and_rejects_malformed_versions() {
        for valid in [
            "0.1.0-1",
            "0.1.0.r42.g1a2b3c4-1",
            "1:0.1.0-1.2",
            "0.1.0+git1-1",
            "0.1.0",
        ] {
            assert!(
                is_valid_arch_pkginfo_pkgver(valid),
                "expected valid Arch pkgver: {valid}"
            );
        }

        for invalid in [
            "",
            "0.1.0-rc1-1",
            "0.1.0-",
            "-1",
            "0.1.0 1",
            "abc:0.1.0-1",
            ".0.1.0-1",
            "0.1.0-1..2",
        ] {
            assert!(
                !is_valid_arch_pkginfo_pkgver(invalid),
                "expected invalid Arch pkgver: {invalid}"
            );
        }
    }

    #[test]
    fn json_validator_accepts_containers_and_rejects_invalid_or_empty() {
        assert!(validate_non_empty_json_container(r#"[{"glyph":"😀","name":"grin"}]"#).is_ok());
        assert!(validate_non_empty_json_container(r#"{"emojis":[{"code":"1F600"}]}"#).is_ok());

        for bad in [
            "",
            "[]",
            "{}",
            "123",
            "\"hello\"",
            r#"[{"glyph":"😀"}"#,
            r#"[{"glyph":"😀",}]"#,
            r#"[{"glyph":"😀"}] trailing"#,
            r#"[{"glyph":"\x20"}]"#,
        ] {
            assert!(
                validate_non_empty_json_container(bad).is_err(),
                "expected JSON validation failure for `{bad}`"
            );
        }
    }

    #[test]
    fn tar_tv_line_parser_handles_gnu_and_bsd_formats() {
        let gnu = "-rwxr-xr-x root/root 12345 2026-12-13 16:12 usr/bin/kylver";
        let (path, entry) = parse_tar_tv_line(gnu).expect("parse GNU tar line");
        assert_eq!(path, "usr/bin/kylver");
        assert_eq!(entry.mode, "-rwxr-xr-x");
        assert_eq!(entry.size, 12345);

        let gnu_dot = "-rw-r--r-- root/root 64 2026-12-13 16:12 ./etc/pam.d/kylver-lock";
        let (path, entry) = parse_tar_tv_line(gnu_dot).expect("parse ./ prefixed GNU tar line");
        assert_eq!(path, "etc/pam.d/kylver-lock");
        assert_eq!(entry.raw_path, "./etc/pam.d/kylver-lock");

        let bsd = "-rwxr-xr-x  0 root   root    4096 Dec 13 16:12 usr/bin/kylver-portal";
        let (path, entry) = parse_tar_tv_line(bsd).expect("parse BSD tar line");
        assert_eq!(path, "usr/bin/kylver-portal");
        assert_eq!(entry.mode, "-rwxr-xr-x");
        assert_eq!(entry.size, 4096);
    }

    #[test]
    fn path_boundary_matcher_prevents_sibling_prefix_false_positives() {
        assert!(!contains_path_needle("/opt-kylver/bin/kylver", "/opt"));
        assert!(!contains_path_needle("/usr/bin/kylver", "kylver/usr"));
        assert!(contains_path_needle("/opt/bin/kylver", "/opt"));
        assert!(contains_path_needle(
            "/opt/opt/kylver/bin/kylver",
            "/opt/opt/kylver"
        ));
        assert!(contains_path_needle("\"/opt/bin/kylver\"", "/opt"));
        assert!(contains_path_needle("-/opt/bin/kylver", "/opt"));
        assert!(contains_path_needle("kylver/usr/bin/kylver", "kylver/usr"));
        assert!(contains_path_needle(
            "./kylver/usr/bin/kylver",
            "kylver/usr"
        ));
    }

    #[test]
    fn systemd_exec_is_absolute_handles_prefixes_and_quotes() {
        assert!(systemd_exec_is_absolute("/usr/bin/kylver --external-shell"));
        assert!(systemd_exec_is_absolute("-/usr/bin/kylver"));
        assert!(systemd_exec_is_absolute("+@-/usr/bin/kylver"));
        assert!(systemd_exec_is_absolute("\"/opt/my bin/kylver-shell\""));
        assert!(systemd_exec_is_absolute("-\"/opt/my bin/kylver-shell\""));
        assert!(!systemd_exec_is_absolute("kylver-shell"));
        assert!(!systemd_exec_is_absolute("-kylver-shell"));
        assert!(!systemd_exec_is_absolute("kylver/usr/bin/kylver"));
    }

    #[test]
    fn archive_entry_detects_special_permission_bits() {
        for special in [
            "-rwsr-xr-x",
            "-rwSr--r--",
            "-rwxr-sr-x",
            "-rw-r-Sr--",
            "-rwxr-xr-t",
            "-rw-r--r-T",
        ] {
            let entry = ArchiveEntry {
                mode: special.to_owned(),
                size: 16,
                raw_path: "usr/share/kylver/extensions/kylver.clock/manifest.toml".to_owned(),
            };
            assert!(
                entry.has_special_mode_bits(),
                "expected special bits detected for `{special}`"
            );
        }
        let normal = ArchiveEntry {
            mode: "-rw-r--r--".to_owned(),
            size: 16,
            raw_path: "usr/share/kylver/extensions/kylver.clock/manifest.toml".to_owned(),
        };
        assert!(!normal.has_special_mode_bits());
    }

    #[test]
    fn collect_destdir_leak_needles_handles_ancestor_sibling_and_trailing_slash_destdirs() {
        // Ancestor destdir `/opt` (and `/opt/`) with runtime prefix `/opt/kylver`:
        // must NOT push bare `/opt`, MUST push `/opt/opt/kylver`.
        for raw_destdir in ["/opt", "/opt/"] {
            let needles =
                collect_destdir_leak_needles(Path::new(raw_destdir), Path::new("/opt/kylver"));
            assert!(
                needles.iter().any(|n| n == "/opt/opt/kylver"),
                "expected staged_prefix needle for `{raw_destdir}`, got: {needles:?}"
            );
            assert!(
                !needles.iter().any(|n| n == "/opt"),
                "ancestor destdir `{raw_destdir}` must not push bare `/opt`: {needles:?}"
            );

            let valid_unit = "[Unit]\n[Service]\nExecStart=/opt/kylver/bin/kylver\n";
            let mut valid_errors = Vec::new();
            validate_systemd_unit(
                "kylver.service",
                "kylver.service",
                valid_unit,
                &needles,
                &mut valid_errors,
            );
            assert!(
                valid_errors.is_empty(),
                "valid runtime path under ancestor destdir failed: {valid_errors:?}"
            );

            let leaked_unit = "[Unit]\n[Service]\nExecStart=/opt/opt/kylver/bin/kylver\n";
            let mut leak_errors = Vec::new();
            validate_systemd_unit(
                "kylver.service",
                "kylver.service",
                leaked_unit,
                &needles,
                &mut leak_errors,
            );
            assert!(
                leak_errors
                    .iter()
                    .any(|e| e.contains("leaks staging destdir `/opt/opt/kylver`")),
                "expected leaked staged_prefix error, got: {leak_errors:?}"
            );
        }

        // Sibling destdir `/opt` with runtime prefix `/opt-kylver`:
        // `/opt` IS pushed, and path-boundary matching ensures `/opt-kylver/bin/kylver` passes
        // while `/opt/bin/kylver` and `/opt/opt-kylver/bin/kylver` fail.
        let sibling_needles =
            collect_destdir_leak_needles(Path::new("/opt"), Path::new("/opt-kylver"));
        assert!(sibling_needles.iter().any(|n| n == "/opt"));
        assert!(sibling_needles.iter().any(|n| n == "/opt/opt-kylver"));

        let mut sibling_ok = Vec::new();
        validate_systemd_unit(
            "kylver.service",
            "kylver.service",
            "[Unit]\n[Service]\nExecStart=/opt-kylver/bin/kylver\n",
            &sibling_needles,
            &mut sibling_ok,
        );
        assert!(
            sibling_ok.is_empty(),
            "sibling prefix `/opt-kylver` must not falsely match `/opt`: {sibling_ok:?}"
        );

        let mut sibling_leak = Vec::new();
        validate_systemd_unit(
            "kylver.service",
            "kylver.service",
            "[Unit]\n[Service]\nExecStart=/opt/bin/kylver\n",
            &sibling_needles,
            &mut sibling_leak,
        );
        assert!(
            sibling_leak
                .iter()
                .any(|e| e.contains("leaks staging destdir `/opt`")),
            "expected `/opt` leak error, got: {sibling_leak:?}"
        );
    }

    #[test]
    fn parse_sync_manifest_entry_defaults_and_rejects_traversal_and_curdir() {
        let mut errors = Vec::new();
        assert_eq!(
            parse_sync_manifest_entry(
                "manifest.toml",
                "id = \"kylver.kitty\"\nkind = \"sync\"\n",
                &mut errors,
            ),
            Some("sync.luau".to_owned())
        );
        assert!(errors.is_empty());

        assert_eq!(
            parse_sync_manifest_entry(
                "manifest.toml",
                "id = \"kylver.kitty\"\nentry = \"custom/reducer.luau\" # comment\n[defaults]\nentry = \"ignored\"\n",
                &mut errors,
            ),
            Some("custom/reducer.luau".to_owned())
        );
        assert!(errors.is_empty());

        assert_eq!(
            parse_sync_manifest_entry("manifest.toml", "entry = \"../escape.luau\"\n", &mut errors),
            None
        );
        assert!(
            errors
                .iter()
                .any(|e| e.contains("must be a canonical relative path")),
            "expected traversal error, got: {errors:?}"
        );

        let mut curdir_errors = Vec::new();
        assert_eq!(
            parse_sync_manifest_entry(
                "manifest.toml",
                "entry = \"./sync.luau\"\n",
                &mut curdir_errors,
            ),
            None
        );
        assert!(
            curdir_errors
                .iter()
                .any(|e| e.contains("must be a canonical relative path")),
            "expected `./` CurDir rejection error, got: {curdir_errors:?}"
        );
    }

    #[test]
    fn parse_sync_manifest_templates_parses_multiline_and_rejects_curdir_or_traversal() {
        let mut errors = Vec::new();
        let manifest = r#"
id = "kylver.demo"
kind = "sync"
entry = "sync.luau"
templates = [
    "templates/a.tmpl", # first
    "templates/b.tmpl",
]
[permissions]
writes = ["$XDG_CONFIG_HOME/demo/out"]
"#;
        let assets = parse_sync_manifest_assets("manifest.toml", manifest, &mut errors);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(assets.entry.as_deref(), Some("sync.luau"));
        assert_eq!(
            assets.templates,
            vec!["templates/a.tmpl".to_owned(), "templates/b.tmpl".to_owned()]
        );

        let mut bad_errors = Vec::new();
        let bad_manifest = r#"
id = "kylver.demo"
kind = "sync"
templates = ["./templates/a.tmpl", "../escape.tmpl"]
"#;
        let bad_assets = parse_sync_manifest_assets("manifest.toml", bad_manifest, &mut bad_errors);
        assert!(bad_assets.templates.is_empty());
        assert_eq!(
            bad_errors.len(),
            2,
            "expected errors for both `./` and `..` template paths, got: {bad_errors:?}"
        );
    }

    #[test]
    fn check_staged_sync_targets_catches_missing_declared_template() {
        let temp = tempfile::tempdir().expect("create tempdir");
        let sync_dir = temp.path().join("sync");
        let target_dir = sync_dir.join("kylver.demo");
        fs::create_dir_all(&target_dir).expect("create sync target dir");

        let manifest_path = target_dir.join("manifest.toml");
        fs::write(
            &manifest_path,
            "id = \"kylver.demo\"\nkind = \"sync\"\nentry = \"sync.luau\"\ntemplates = [\n    \"templates/missing.tmpl\",\n]\n",
        )
        .expect("write manifest");
        fs::set_permissions(&manifest_path, fs::Permissions::from_mode(MODE_DATA_FILE))
            .expect("chmod manifest");

        let entry_path = target_dir.join("sync.luau");
        fs::write(&entry_path, "--!strict\nreturn {}\n").expect("write sync.luau");
        fs::set_permissions(&entry_path, fs::Permissions::from_mode(MODE_DATA_FILE))
            .expect("chmod sync.luau");

        let mut errors = Vec::new();
        let count = check_staged_sync_targets(&sync_dir, None, &mut errors);
        assert_eq!(count, 1);
        assert!(
            errors.iter().any(
                |e| e.contains("missing sync template") && e.contains("templates/missing.tmpl")
            ),
            "expected missing sync template error, got: {errors:?}"
        );
    }
}
