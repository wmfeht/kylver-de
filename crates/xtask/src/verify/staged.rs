// SPDX-License-Identifier: MIT

use super::plugins::{PluginKind, SyncManifestAssets, merge_plugins, parse_plugin_manifest_assets};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub(super) fn check_staged_file(
    path: &Path,
    expected_mode: u32,
    errors: &mut Vec<String>,
) -> Option<()> {
    let meta = staged_metadata(path, errors)?;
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

    Some(())
}

fn staged_metadata(path: &Path, errors: &mut Vec<String>) -> Option<fs::Metadata> {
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

    Some(meta)
}

pub(super) fn read_staged_text_file(
    path: &Path,
    expected_mode: u32,
    errors: &mut Vec<String>,
) -> Option<String> {
    check_staged_file(path, expected_mode, errors)?;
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

pub(super) fn check_staged_non_empty_dir(dir: &Path, errors: &mut Vec<String>) {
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

    check_contents(dir, errors);
}

fn check_contents(dir: &Path, errors: &mut Vec<String>) {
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

pub(super) fn check_staged_plugins(
    kind: PluginKind,
    dir: &Path,
    expected: Option<&[String]>,
    errors: &mut Vec<String>,
) -> usize {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return 0;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return 0;
    }
    let discovered = discover_plugins(dir);
    let names = merge_plugins(
        discovered,
        expected,
        || {
            format!(
                "no `kylver.*` {} directories found under {}",
                kind.label(),
                dir.display()
            )
        },
        errors,
    );
    for name in &names {
        check_plugin_dir(kind, &dir.join(name), errors);
    }
    names.len()
}

fn discover_plugins(dir: &Path) -> std::collections::BTreeSet<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("kylver."))
        .collect()
}

fn check_plugin_dir(kind: PluginKind, ext_dir: &Path, errors: &mut Vec<String>) {
    let label = kind.label();
    let meta = match fs::symlink_metadata(ext_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            errors.push(format!(
                "missing bundled {label} directory: {}",
                ext_dir.display()
            ));
            return;
        }
        Err(err) => {
            errors.push(format!(
                "failed to stat bundled {label} directory {}: {err}",
                ext_dir.display()
            ));
            return;
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        errors.push(format!(
            "bundled {label} path must be a real directory (not symlink or file): {}",
            ext_dir.display()
        ));
        return;
    }
    let manifest = ext_dir.join("manifest.toml");
    match kind {
        PluginKind::Extension => check_extension_dir(ext_dir, &manifest, errors),
        PluginKind::Sync => check_entry_and_templates(ext_dir, &manifest, kind, errors),
        PluginKind::SearchProvider => check_entry_and_templates(ext_dir, &manifest, kind, errors),
    }
}

fn is_desktop_manifest(content: &str) -> bool {
    content.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("kinds") && trimmed.contains("\"desktop\"")
    })
}

fn check_desktop_entry(ext_dir: &Path, manifest: &Path, content: &str, errors: &mut Vec<String>) {
    let assets = parse_plugin_manifest_assets(
        PluginKind::Extension.label(),
        &manifest.display().to_string(),
        content,
        PluginKind::Extension.default_entry(),
        errors,
    );
    if let Some(entry_rel) = assets.entry {
        check_staged_plugin_file(&ext_dir.join(entry_rel), "desktop widget entry", errors);
    }
}

fn check_extension_dir(ext_dir: &Path, manifest: &Path, errors: &mut Vec<String>) {
    if !check_staged_plugin_file(manifest, "extension manifest", errors) {
        return;
    }
    if let Ok(content) = fs::read_to_string(manifest)
        && is_desktop_manifest(&content)
    {
        check_desktop_entry(ext_dir, manifest, &content, errors);
    }
}

fn check_entry_and_templates(
    target_dir: &Path,
    manifest_path: &Path,
    kind: PluginKind,
    errors: &mut Vec<String>,
) {
    let assets = read_plugin_assets(manifest_path, kind, errors);
    let label = kind.label();
    if let Some(entry_rel) = assets.entry {
        let entry_path = target_dir.join(entry_rel);
        check_staged_plugin_file(&entry_path, &format!("{label} entry"), errors);
    }
    if matches!(kind, PluginKind::Sync) {
        for tmpl_rel in assets.templates {
            let tmpl_path = target_dir.join(tmpl_rel);
            check_staged_plugin_file(&tmpl_path, "sync template", errors);
        }
    }
}

fn read_plugin_assets(
    manifest_path: &Path,
    kind: PluginKind,
    errors: &mut Vec<String>,
) -> SyncManifestAssets {
    let label = kind.label();
    let default_entry = kind.default_entry();
    if !check_staged_plugin_file(manifest_path, &format!("{label} manifest"), errors) {
        return SyncManifestAssets::default_entry(default_entry);
    }

    match fs::read_to_string(manifest_path) {
        Ok(content) => parse_plugin_manifest_assets(
            label,
            &manifest_path.display().to_string(),
            &content,
            default_entry,
            errors,
        ),
        Err(err) => {
            errors.push(format!(
                "failed to read {label} manifest {}: {err}",
                manifest_path.display()
            ));
            SyncManifestAssets::default_entry(default_entry)
        }
    }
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

    check_permissions(path, label, &meta, errors);
    true
}

fn check_permissions(path: &Path, label: &str, meta: &fs::Metadata, errors: &mut Vec<String>) {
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
}
