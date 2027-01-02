// SPDX-License-Identifier: MIT

use super::plugins::{PluginKind, SyncManifestAssets, merge_plugins, parse_plugin_manifest_assets};
use super::{
    ARCH_PAM_BACKUP_PATH, ARCH_PKGNAME, REQUIRED_ARCH_DEPENDS, Runtime, validate_emojis_json,
};
use crate::{BINARIES, BUNDLED_ASSET_DIRS, LICENSE_DOCS, LICENSE_TEXTS, PACKAGE_LICENSE_DIR};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone)]
pub(super) struct ArchiveEntry {
    pub(super) mode: String,
    pub(super) size: u64,
    pub(super) raw_path: String,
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

    pub(super) fn has_special_mode_bits(&self) -> bool {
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

pub(super) fn parse_tar_tv_line(line: &str) -> Option<(String, ArchiveEntry)> {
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

    let raw_path = member_path(&mode, raw_member);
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

fn member_path(mode: &str, raw_member: &str) -> String {
    if mode.starts_with('l') {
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
    }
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

pub(super) struct Archive<'a> {
    path: &'a Path,
    entries: BTreeMap<String, ArchiveEntry>,
}

impl<'a> Archive<'a> {
    pub(super) fn open(path: &'a Path) -> Result<Self> {
        Ok(Self {
            path,
            entries: list_tar_archive(path)?,
        })
    }

    fn text(
        &self,
        member: &str,
        expected_mode: Option<&str>,
        errors: &mut Vec<String>,
    ) -> Option<String> {
        let entry = check_archive_regular_file(&self.entries, member, expected_mode, errors)?;
        self.extract(entry, errors)
    }

    fn extract(&self, entry: &ArchiveEntry, errors: &mut Vec<String>) -> Option<String> {
        match extract_tar_member(self.path, &entry.raw_path) {
            Ok(content) => Some(content),
            Err(err) => {
                errors.push(err.to_string());
                None
            }
        }
    }

    pub(super) fn verify_payload(&self, errors: &mut Vec<String>) {
        if let Some(pkginfo) = self.text(".PKGINFO", None, errors) {
            validate_pkginfo(&pkginfo, errors);
        }
        check_archive_regular_file(&self.entries, ".INSTALL", None, errors);
        for bin in BINARIES {
            let member = format!("usr/bin/{bin}");
            check_archive_regular_file(&self.entries, &member, Some("-rwxr-xr-x"), errors);
        }
        Runtime {
            needles: &[],
            errors,
        }
        .verify(
            Path::new("usr"),
            Path::new(ARCH_PAM_BACKUP_PATH),
            |path, errors| self.text(&path.to_string_lossy(), Some("-rw-r--r--"), errors),
        );
        self.verify_assets(errors);
    }

    fn verify_assets(&self, errors: &mut Vec<String>) {
        for name in LICENSE_DOCS {
            let member = format!("usr/{PACKAGE_LICENSE_DIR}/{name}");
            check_archive_regular_file(&self.entries, &member, Some("-rw-r--r--"), errors);
        }
        check_archive_regular_file(
            &self.entries,
            "usr/share/kylver/input.toml",
            Some("-rw-r--r--"),
            errors,
        );
        check_archive_regular_file(
            &self.entries,
            "usr/share/kylver/types/kylver-desktop.d.luau",
            Some("-rw-r--r--"),
            errors,
        );
        let emojis_member = "usr/share/kylver/emojis/emojis.json";
        if let Some(content) = self.text(emojis_member, Some("-rw-r--r--"), errors) {
            validate_emojis_json(emojis_member, &content, errors);
        }
        let licenses = format!("usr/{PACKAGE_LICENSE_DIR}/{LICENSE_TEXTS}/");
        let assets = BUNDLED_ASSET_DIRS
            .iter()
            .map(|(_, dir)| format!("usr/share/kylver/{dir}/"));
        for prefix in assets.chain([licenses]) {
            let has_payload = self
                .entries
                .iter()
                .any(|(path, entry)| path.starts_with(&prefix) && entry.is_regular_file());
            if !has_payload {
                errors.push(format!(
                    "archive missing bundled asset files under `{prefix}`"
                ));
            }
        }
    }

    pub(super) fn plugins(
        &self,
        kind: PluginKind,
        expected: Option<&[String]>,
        errors: &mut Vec<String>,
    ) -> usize {
        let prefix = format!("usr/share/kylver/{}/", kind.subdir());
        let discovered = self
            .entries
            .iter()
            .filter_map(|(path, entry)| plugin_name(path, &prefix, entry))
            .collect();
        let names = merge_plugins(
            discovered,
            expected,
            || format!("archive missing bundled `{prefix}kylver.*/manifest.toml` entries"),
            errors,
        );
        for name in &names {
            let dir = format!("{prefix}{name}");
            let manifest = format!("{dir}/manifest.toml");
            let entry = self.plugin_file(&manifest, errors);
            if matches!(kind, PluginKind::Sync | PluginKind::SearchProvider) {
                let default_entry = kind.default_entry();
                let assets = entry
                    .and_then(|entry| self.extract(entry, errors))
                    .map_or_else(
                        || SyncManifestAssets::default_entry(default_entry),
                        |content| {
                            parse_plugin_manifest_assets(
                                kind.label(),
                                &manifest,
                                &content,
                                default_entry,
                                errors,
                            )
                        },
                    );
                self.plugin_assets(&dir, kind, assets, errors);
            }
        }
        names.len()
    }

    fn plugin_file(&self, member: &str, errors: &mut Vec<String>) -> Option<&ArchiveEntry> {
        let entry = check_archive_regular_file(&self.entries, member, None, errors)?;
        check_archive_plugin_file_perms(member, entry, errors);
        Some(entry)
    }

    fn plugin_assets(
        &self,
        dir: &str,
        kind: PluginKind,
        assets: SyncManifestAssets,
        errors: &mut Vec<String>,
    ) {
        let templates = if matches!(kind, PluginKind::Sync) {
            assets.templates
        } else {
            Vec::new()
        };
        for path in assets.entry.into_iter().chain(templates) {
            self.plugin_file(&format!("{dir}/{path}"), errors);
        }
    }
}

fn plugin_name(path: &str, prefix: &str, entry: &ArchiveEntry) -> Option<String> {
    let (name, file) = path.strip_prefix(prefix)?.split_once('/')?;
    let manifest =
        name.starts_with("kylver.") && file == "manifest.toml" && entry.is_regular_file();
    manifest.then(|| name.to_owned())
}

type Fields = BTreeMap<String, Vec<String>>;

fn pkginfo_fields(content: &str) -> Fields {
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

    values
}

fn validate_pkginfo(content: &str, errors: &mut Vec<String>) {
    let values = pkginfo_fields(content);
    check_name(&values, errors);
    check_version(&values, errors);
    check_arch(&values, errors);
    check_requirements(&values, errors);
}

fn check_name(values: &Fields, errors: &mut Vec<String>) {
    match values.get("pkgname").and_then(|v| v.first()) {
        Some(name) if name == ARCH_PKGNAME => {}
        Some(other) => errors.push(format!(
            ".PKGINFO: `pkgname` is `{other}`, expected `{ARCH_PKGNAME}`"
        )),
        None => errors.push(format!(
            ".PKGINFO: missing required `pkgname = {ARCH_PKGNAME}`"
        )),
    }
}

fn check_version(values: &Fields, errors: &mut Vec<String>) {
    match values.get("pkgver").and_then(|v| v.first()) {
        Some(ver) if is_valid_arch_pkginfo_pkgver(ver) => {}
        Some(invalid) => errors.push(format!(".PKGINFO: invalid Arch `pkgver` value `{invalid}`")),
        None => errors.push(".PKGINFO: missing required `pkgver`".to_owned()),
    }
}

fn valid_arch(arch: &str) -> bool {
    !arch.is_empty() && arch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn check_arch(values: &Fields, errors: &mut Vec<String>) {
    match values.get("arch").and_then(|v| v.first()) {
        Some(arch) if valid_arch(arch) => {}
        Some(invalid) => errors.push(format!(".PKGINFO: invalid `arch` value `{invalid}`")),
        None => errors.push(".PKGINFO: missing required `arch`".to_owned()),
    }
}

fn check_requirements(values: &Fields, errors: &mut Vec<String>) {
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

pub(super) fn is_valid_arch_pkginfo_pkgver(raw: &str) -> bool {
    if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }

    let Some(rest) = without_epoch(raw) else {
        return false;
    };
    let (ver, rel) = rest
        .split_once('-')
        .map_or((rest, None), |(ver, rel)| (ver, Some(rel)));
    valid_version(ver) && rel.is_none_or(valid_release)
}

fn without_epoch(raw: &str) -> Option<&str> {
    let Some((epoch, after)) = raw.split_once(':') else {
        return Some(raw);
    };
    if epoch.is_empty() || !epoch.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(after)
}

fn valid_version(ver: &str) -> bool {
    !ver.is_empty()
        && !ver.starts_with('.')
        && ver
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+'))
}

fn valid_release(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('.')
        && !rel.ends_with('.')
        && !rel.contains("..")
        && rel.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}
