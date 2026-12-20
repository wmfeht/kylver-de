// SPDX-License-Identifier: MIT

//! Staged FHS tree and Arch Linux `.pkg.tar.*` archive manifest verification.
//!
//! Implements:
//! - [`run_verify_staging`] (`xtask verify-staging`): validates a staged `--destdir` tree
//!   produced by `xtask install --destdir` before packaging.
//! - [`run_verify_arch_pkg`] (`xtask verify-arch-pkg`): validates a built Arch Linux
//!   `.pkg.tar.zst` / `.pkg.tar.xz` / `.pkg.tar.gz` / `.pkg.tar` archive's `.PKGINFO`,
//!   `.INSTALL`, permissions, and FHS payload using the system `tar` binary with zero extra
//!   crate dependencies.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;

use crate::fs_ops::{MODE_DATA_FILE, MODE_EXECUTABLE, join_destdir};
use crate::{BINARIES, BUNDLED_ASSET_DIRS, DBUS_TEMPLATES, SYSTEMD_UNITS};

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

mod archive;
mod json;
mod plugins;
mod runtime;
mod staged;

use json::validate_emojis_json;
use plugins::PluginKind;
use runtime::Runtime;
use staged::{
    check_staged_file, check_staged_non_empty_dir, check_staged_plugins, read_staged_text_file,
};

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

    let kylver_share = check_staged_layout(&staged_prefix, &mut errors);
    let verified_ext_count =
        verify_staged_kind(PluginKind::Extension, &kylver_share, args, &mut errors);
    let verified_sync_count =
        verify_staged_kind(PluginKind::Sync, &kylver_share, args, &mut errors);

    let emojis_path = kylver_share.join("emojis/emojis.json");
    if let Some(content) = read_staged_text_file(&emojis_path, MODE_DATA_FILE, &mut errors) {
        validate_emojis_json(&emojis_path.display().to_string(), &content, &mut errors);
    }

    let input_toml_path = kylver_share.join("input.toml");
    check_staged_file(&input_toml_path, MODE_DATA_FILE, &mut errors);

    let pam_path = join_destdir(&args.destdir, Path::new("/etc/pam.d/kylver-lock"));
    Runtime {
        needles: &leaked_destdir_needles,
        errors: &mut errors,
    }
    .verify(&staged_prefix, &pam_path, |path, errors| {
        read_staged_text_file(path, MODE_DATA_FILE, errors)
    });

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

fn check_staged_layout(staged_prefix: &Path, errors: &mut Vec<String>) -> PathBuf {
    let licenses = staged_prefix.join(crate::PACKAGE_LICENSE_DIR);
    for name in crate::LICENSE_DOCS {
        check_staged_file(&licenses.join(name), MODE_DATA_FILE, errors);
    }
    check_staged_non_empty_dir(&licenses.join(crate::LICENSE_TEXTS), errors);

    // All 5 binaries under `<destdir>/<prefix>/bin/<bin>` (regular file, non-empty, 0755).
    let bin_dir = staged_prefix.join("bin");
    for bin in BINARIES {
        let path = bin_dir.join(bin);
        check_staged_file(&path, MODE_EXECUTABLE, errors);
    }

    // All bundled asset directories under `<destdir>/<prefix>/share/kylver/<dest>`,
    //    bundled `extensions/kylver.*/manifest.toml`, `sync/kylver.*/{manifest.toml,sync.luau}`,
    //    `emojis/emojis.json`, and `input.toml`.
    let kylver_share = staged_prefix.join("share/kylver");
    for (_, dest_subdir) in BUNDLED_ASSET_DIRS {
        let dir = kylver_share.join(dest_subdir);
        check_staged_non_empty_dir(&dir, errors);
    }

    kylver_share
}

fn verify_staged_kind(
    kind: PluginKind,
    share: &Path,
    args: &VerifyStagingArgs,
    errors: &mut Vec<String>,
) -> usize {
    let expected = kind.expected(args.repo_root.as_deref(), errors);
    check_staged_plugins(
        kind,
        &share.join(kind.subdir()),
        expected.as_deref(),
        errors,
    )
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

    let archive = archive::Archive::open(&args.package)?;
    let mut errors = Vec::new();
    let expected_extensions =
        PluginKind::Extension.expected(args.repo_root.as_deref(), &mut errors);
    let expected_sync_targets = PluginKind::Sync.expected(args.repo_root.as_deref(), &mut errors);

    archive.verify_payload(&mut errors);
    let verified_ext_count = archive.plugins(
        PluginKind::Extension,
        expected_extensions.as_deref(),
        &mut errors,
    );
    let verified_sync_count = archive.plugins(
        PluginKind::Sync,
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
    let collapsed = collapse_slashes(&raw);
    let trimmed = collapsed.trim_end_matches('/').trim_start_matches("./");
    if trimmed.is_empty() && raw.starts_with('/') {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn collapse_slashes(raw: &str) -> String {
    let mut prev_slash = false;
    raw.chars()
        .filter(|&ch| {
            let repeated = ch == '/' && prev_slash;
            prev_slash = ch == '/';
            !repeated
        })
        .collect()
}

fn collect_destdir_leak_needles(destdir: &Path, runtime_prefix: &Path) -> Vec<String> {
    let mut needles = Vec::new();
    let runtime_trimmed = normalize_needle_str(runtime_prefix);
    let canonical_destdir = fs::canonicalize(destdir).ok();

    let mut push_unique = |candidate: String| {
        if matches!(candidate.as_str(), "" | "/" | ".") || candidate == runtime_trimmed {
            return;
        }
        if !needles.contains(&candidate) {
            needles.push(candidate);
        }
    };

    // Always track normalized `<destdir>/<runtime_prefix>` (both raw and canonicalized) so
    // relative destdirs like `kylver` or ancestor destdirs like `/opt` with prefix `/opt/kylver`
    // still catch leaks (`kylver/usr/...`, `/opt/opt/kylver/...`) without colliding with valid
    // runtime paths.
    let roots = std::iter::once(destdir).chain(canonical_destdir.as_deref());
    for root in roots.clone() {
        push_unique(normalize_needle_str(&join_destdir(root, runtime_prefix)));
    }

    // Only track bare `destdir` / `canonical` when it is absolute, distinct from `runtime_prefix`,
    // and NOT a path-component ancestor of `runtime_prefix`.
    roots
        .filter_map(|path| bare_destdir(path, &runtime_trimmed))
        .for_each(push_unique);
    needles
}

fn bare_destdir(path: &Path, runtime: &str) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let trimmed = normalize_needle_str(path);
    if trimmed.len() <= 1 || trimmed == runtime {
        return None;
    }
    (!runtime.starts_with(&format!("{trimmed}/"))).then_some(trimmed)
}

fn left_boundary(prefix: &[u8], absolute: bool) -> bool {
    match prefix.last() {
        None | Some(b' ' | b'\t' | b'"' | b'\'' | b'=') => true,
        Some(b'/') if !absolute => true,
        _ => {
            absolute
                && prefix
                    .iter()
                    .all(|b| matches!(b, b'-' | b'@' | b':' | b'+' | b'!'))
        }
    }
}

fn right_boundary(next: Option<&u8>) -> bool {
    matches!(next, None | Some(b'/' | b' ' | b'\t' | b'"' | b'\''))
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

        let left_ok = left_boundary(&bytes[..match_start], needle_is_abs);
        let right_ok = right_boundary(bytes.get(match_end));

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

#[cfg(test)]
mod tests;
