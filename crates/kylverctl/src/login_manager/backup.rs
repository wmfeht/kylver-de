// SPDX-License-Identifier: MIT

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use rustix::fs::{Gid, Mode, OFlags, Uid, fchown, open};

use super::detect::join_root;
use super::render::has_sddm_autologin_section;

const MANIFEST_FILENAME: &str = "manifest.tsv";
const DEFAULT_CONFIG_MODE: u32 = 0o644;
pub(crate) const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackupKind {
    Modified {
        backup_rel: String,
        owner: Option<(u32, u32)>,
        mode: Option<u32>,
    },
    Created,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackupEntry {
    pub(crate) kind: BackupKind,
    pub(crate) rel_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RestoreManagerReport {
    pub(crate) manager: String,
    pub(crate) found_manifest: bool,
    pub(crate) restored: Vec<PathBuf>,
    pub(crate) removed: Vec<PathBuf>,
    pub(crate) warnings: Vec<String>,
    pub(crate) dry_run: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct BackupStore {
    manager: &'static str,
    root: PathBuf,
    state_dir: PathBuf,
    backup_dir: PathBuf,
    manifest_path: PathBuf,
    allowed_prefixes: &'static [&'static str],
}

impl BackupStore {
    pub(crate) fn sddm(root: PathBuf, state_dir: PathBuf) -> Self {
        let backup_dir = state_dir.join("sddm-backup");
        let manifest_path = backup_dir.join(MANIFEST_FILENAME);
        Self {
            manager: "sddm",
            root,
            state_dir,
            backup_dir,
            manifest_path,
            allowed_prefixes: &["/etc/sddm.conf", "/etc/sddm.conf.d/"],
        }
    }

    pub(crate) fn greetd(root: PathBuf, state_dir: PathBuf) -> Self {
        let backup_dir = state_dir.join("greetd-backup");
        let manifest_path = backup_dir.join(MANIFEST_FILENAME);
        Self {
            manager: "greetd",
            root,
            state_dir,
            backup_dir,
            manifest_path,
            allowed_prefixes: &["/etc/greetd/"],
        }
    }

    pub(crate) fn backup_dir(&self) -> &Path {
        &self.backup_dir
    }

    pub(crate) fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }

    pub(crate) fn backup_file_for(&self, rel_path: &str) -> PathBuf {
        self.backup_dir
            .join("files")
            .join(rel_path.trim_start_matches('/'))
    }

    pub(crate) fn has_manifest(&self) -> bool {
        fs::symlink_metadata(&self.manifest_path).is_ok_and(|meta| meta.file_type().is_file())
    }

    pub(crate) fn load_entries(&self) -> Result<Vec<BackupEntry>> {
        let raw = match read_optional_bounded_string(&self.manifest_path, MAX_CONFIG_BYTES)? {
            Some(raw) => raw,
            None => return Ok(Vec::new()),
        };
        parse_manifest_entries(&raw, &self.manifest_path, self.allowed_prefixes)
    }

    pub(crate) fn modified_sddm_paths_with_autologin(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut paths = Vec::new();
        for entry in self.load_entries()? {
            let BackupKind::Modified { backup_rel, .. } = entry.kind else {
                continue;
            };
            let backup_file = self.backup_dir.join(&backup_rel);
            let Ok(content) = read_bounded_string(&backup_file, MAX_CONFIG_BYTES) else {
                continue;
            };
            if has_sddm_autologin_section(&content) {
                let abs = join_root(&self.root, &entry.rel_path);
                paths.push((entry.rel_path, abs));
            }
        }
        Ok(paths)
    }

    pub(crate) fn backup_once(&self, abs_target: &Path, rel_path: &str) -> Result<BackupEntry> {
        validate_rel_path(rel_path, self.allowed_prefixes)?;
        let mut entries = self.load_entries()?;
        if let Some(existing) = entries.iter().find(|entry| entry.rel_path == rel_path) {
            return Ok(existing.clone());
        }

        let entry = match open_regular_nofollow(abs_target) {
            Ok((file, meta)) => {
                let bytes = read_file_bounded(file, MAX_CONFIG_BYTES, abs_target)?;
                let mode = meta.permissions().mode() & 0o777;
                let owner = (meta.uid(), meta.gid());
                let backup_file = self.backup_file_for(rel_path);
                atomic_write(&backup_file, &bytes, mode)?;
                BackupEntry {
                    kind: BackupKind::Modified {
                        backup_rel: format!("files{rel_path}"),
                        owner: Some(owner),
                        mode: Some(mode),
                    },
                    rel_path: rel_path.to_owned(),
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => BackupEntry {
                kind: BackupKind::Created,
                rel_path: rel_path.to_owned(),
            },
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "refusing to back up non-regular or unreadable file {}",
                        abs_target.display()
                    )
                });
            }
        };

        entries.push(entry.clone());
        let rendered = render_manifest(&entries);
        atomic_write(
            &self.manifest_path,
            rendered.as_bytes(),
            DEFAULT_CONFIG_MODE,
        )?;
        Ok(entry)
    }

    pub(crate) fn write_attrs_for(
        &self,
        abs_target: &Path,
        entry: &BackupEntry,
    ) -> Result<(u32, Option<(u32, u32)>)> {
        let (manifest_owner, manifest_mode) = match entry.kind {
            BackupKind::Modified { owner, mode, .. } => (owner, mode),
            BackupKind::Created => (None, None),
        };
        if let (Some(owner), Some(mode)) = (manifest_owner, manifest_mode) {
            return Ok((mode, Some(owner)));
        }
        let (live_mode, live_owner) = match open_regular_nofollow(abs_target) {
            Ok((_, meta)) => (
                meta.permissions().mode() & 0o777,
                Some((meta.uid(), meta.gid())),
            ),
            Err(err) if err.kind() == ErrorKind::NotFound => (DEFAULT_CONFIG_MODE, None),
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed to inspect {}", abs_target.display()));
            }
        };
        Ok((
            manifest_mode.unwrap_or(live_mode),
            manifest_owner.or(live_owner),
        ))
    }

    pub(crate) fn original_or_current_text(
        &self,
        abs_target: &Path,
        rel_path: &str,
    ) -> Result<String> {
        let backup_file = self.backup_file_for(rel_path);
        match read_optional_bounded_string(&backup_file, MAX_CONFIG_BYTES)? {
            Some(content) => Ok(content),
            None => read_bounded_string(abs_target, MAX_CONFIG_BYTES),
        }
    }

    pub(crate) fn restore(&self, dry_run: bool) -> Result<RestoreManagerReport> {
        let mut report = RestoreManagerReport {
            manager: self.manager.to_owned(),
            found_manifest: false,
            restored: Vec::new(),
            removed: Vec::new(),
            warnings: Vec::new(),
            dry_run,
        };
        let Some(raw_manifest) =
            read_optional_bounded_string(&self.manifest_path, MAX_CONFIG_BYTES)?
        else {
            return Ok(report);
        };
        report.found_manifest = true;

        let entries =
            parse_manifest_entries(&raw_manifest, &self.manifest_path, self.allowed_prefixes)?;
        let mut complete = true;
        for entry in &entries {
            let abs_target = join_root(&self.root, &entry.rel_path);
            match &entry.kind {
                BackupKind::Modified {
                    backup_rel,
                    owner,
                    mode,
                } => {
                    if !restore_modified_entry(
                        &self.backup_dir.join(backup_rel),
                        &abs_target,
                        *owner,
                        *mode,
                        dry_run,
                        &mut report,
                    )? {
                        complete = false;
                    }
                }
                BackupKind::Created => {
                    restore_created_entry(&abs_target, dry_run, &mut report)?;
                }
            }
        }

        if complete && !dry_run {
            fs::remove_dir_all(&self.backup_dir).with_context(|| {
                format!(
                    "failed to remove backup directory {}",
                    self.backup_dir.display()
                )
            })?;
            // Only removes state_dir when empty so sibling manifests/state remain intact.
            let _ = fs::remove_dir(&self.state_dir);
        }

        Ok(report)
    }
}

fn restore_modified_entry(
    backup_file: &Path,
    abs_target: &Path,
    owner: Option<(u32, u32)>,
    mode: Option<u32>,
    dry_run: bool,
    report: &mut RestoreManagerReport,
) -> Result<bool> {
    let (file, meta) = match open_regular_nofollow(backup_file) {
        Ok(opened) => opened,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            report.warnings.push(format!(
                "backup file missing for {}: {}",
                abs_target.display(),
                backup_file.display()
            ));
            return Ok(false);
        }
        Err(err) => {
            report.warnings.push(format!(
                "backup entry is not a regular file ({err}): {}",
                backup_file.display()
            ));
            return Ok(false);
        }
    };
    if !dry_run {
        let bytes = read_file_bounded(file, MAX_CONFIG_BYTES, backup_file)?;
        let (restore_mode, restore_owner) = resolve_restore_attrs(
            owner,
            mode,
            (meta.uid(), meta.gid()),
            meta.permissions().mode() & 0o777,
        );
        atomic_write_with_owner(abs_target, &bytes, restore_mode, restore_owner)?;
    }
    report.restored.push(abs_target.to_path_buf());
    Ok(true)
}

pub(super) fn resolve_restore_attrs(
    owner: Option<(u32, u32)>,
    mode: Option<u32>,
    backup_owner: (u32, u32),
    backup_mode: u32,
) -> (u32, Option<(u32, u32)>) {
    let restore_mode = mode.unwrap_or(backup_mode);
    let restore_owner = owner.or(Some(backup_owner));
    (restore_mode, restore_owner)
}

fn restore_created_entry(
    abs_target: &Path,
    dry_run: bool,
    report: &mut RestoreManagerReport,
) -> Result<()> {
    if dry_run {
        if fs::symlink_metadata(abs_target).is_ok() {
            report.removed.push(abs_target.to_path_buf());
        }
        return Ok(());
    }
    match fs::remove_file(abs_target) {
        Ok(()) => report.removed.push(abs_target.to_path_buf()),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("failed to remove {}", abs_target.display()));
        }
    }
    Ok(())
}

pub(crate) fn open_regular_nofollow(path: &Path) -> std::io::Result<(fs::File, fs::Metadata)> {
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    let file = fs::File::from(fd);
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok((file, meta))
}

fn read_file_bounded(file: fs::File, max_bytes: u64, path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .with_context(|| format!("failed to read {}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        bail!("file exceeds {max_bytes} byte limit: {}", path.display());
    }
    Ok(bytes)
}

pub(crate) fn read_bounded_string(path: &Path, max_bytes: u64) -> Result<String> {
    let (file, _) = open_regular_nofollow(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let bytes = read_file_bounded(file, max_bytes, path)?;
    String::from_utf8(bytes).with_context(|| format!("invalid UTF-8 in {}", path.display()))
}

fn read_optional_bounded_string(path: &Path, max_bytes: u64) -> Result<Option<String>> {
    let (file, _) = match open_regular_nofollow(path) {
        Ok(opened) => opened,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to open {}", path.display()));
        }
    };
    let bytes = read_file_bounded(file, max_bytes, path)?;
    let text =
        String::from_utf8(bytes).with_context(|| format!("invalid UTF-8 in {}", path.display()))?;
    Ok(Some(text))
}

pub(crate) fn atomic_write(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    atomic_write_with_owner(path, content, mode, None)
}

pub(crate) fn atomic_write_with_owner(
    path: &Path,
    content: &[u8],
    mode: u32,
    owner: Option<(u32, u32)>,
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .with_context(|| format!("path has no parent directory: {}", path.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("tmp");
    let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        // Create temp files private until content is flushed and final owner/mode are applied.
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(content)?;
        file.sync_all()?;
        if let Some((uid, gid)) = owner {
            fchown(&file, Some(Uid::from_raw(uid)), Some(Gid::from_raw(gid)))
                .map_err(std::io::Error::from)?;
        }
        // Apply mode after fchown because ownership changes can clear special permission bits.
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("failed to write {}", tmp.display()));
    }

    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("failed to replace {}", path.display()));
    }

    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn parse_manifest_entries(
    raw: &str,
    manifest_path: &Path,
    allowed_prefixes: &[&str],
) -> Result<Vec<BackupEntry>> {
    let mut entries = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let entry = parse_manifest_line(line, allowed_prefixes).with_context(|| {
            format!(
                "invalid manifest entry on line {} of {}",
                idx + 1,
                manifest_path.display()
            )
        })?;
        entries.push(entry);
    }
    Ok(entries)
}

fn parse_manifest_line(line: &str, allowed_prefixes: &[&str]) -> Result<BackupEntry> {
    let mut parts = line.split('\t');
    let kind = parts.next().context("missing entry kind")?;
    let rel_path = parts.next().context("missing target path")?;
    let backup_rel = parts.next().context("missing backup path")?;
    let uid_raw = parts.next();
    let gid_raw = parts.next();
    let mode_raw = parts.next();
    if parts.next().is_some() {
        bail!("unexpected extra tab-separated fields");
    }

    validate_rel_path(rel_path, allowed_prefixes)?;
    let kind = match kind {
        "modified" => {
            validate_backup_rel(backup_rel)?;
            let owner = parse_optional_owner(uid_raw, gid_raw)?;
            let mode = parse_optional_mode(mode_raw, owner.is_some())?;
            BackupKind::Modified {
                backup_rel: backup_rel.to_owned(),
                owner,
                mode,
            }
        }
        "created" => {
            if uid_raw.is_some() || gid_raw.is_some() || mode_raw.is_some() {
                bail!("unexpected extra fields for created entry");
            }
            if backup_rel != "-" {
                bail!("expected `-` backup field for created entry, got `{backup_rel}`");
            }
            BackupKind::Created
        }
        other => bail!("unknown entry kind `{other}`"),
    };

    Ok(BackupEntry {
        kind,
        rel_path: rel_path.to_owned(),
    })
}

fn parse_optional_owner(
    uid_raw: Option<&str>,
    gid_raw: Option<&str>,
) -> Result<Option<(u32, u32)>> {
    match (uid_raw, gid_raw) {
        (None, None) => Ok(None),
        (Some(uid), Some(gid)) => {
            let uid = uid
                .parse::<u32>()
                .with_context(|| format!("invalid manifest uid `{uid}`"))?;
            let gid = gid
                .parse::<u32>()
                .with_context(|| format!("invalid manifest gid `{gid}`"))?;
            Ok(Some((uid, gid)))
        }
        _ => bail!("manifest ownership requires both uid and gid columns"),
    }
}

fn parse_optional_mode(mode_raw: Option<&str>, has_owner: bool) -> Result<Option<u32>> {
    let Some(raw) = mode_raw else {
        return Ok(None);
    };
    if !has_owner {
        bail!("manifest mode column requires uid and gid columns");
    }
    let parsed = u32::from_str_radix(raw, 8)
        .with_context(|| format!("invalid octal manifest mode `{raw}`"))?;
    if parsed > 0o777 {
        bail!("manifest mode `{raw}` exceeds 0777");
    }
    Ok(Some(parsed))
}

fn has_forbidden_path_chars(raw: &str) -> bool {
    raw.ends_with('/') || raw.chars().any(char::is_control)
}

fn validate_rel_path(rel_path: &str, allowed_prefixes: &[&str]) -> Result<()> {
    if !rel_path.starts_with('/') || has_forbidden_path_chars(rel_path) {
        bail!("unsafe target path `{rel_path}`");
    }
    let path = Path::new(rel_path);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        bail!("target path must not contain relative segments: `{rel_path}`");
    }
    let allowed = allowed_prefixes.iter().any(|prefix| {
        if prefix.ends_with('/') {
            rel_path.starts_with(prefix)
        } else {
            rel_path == *prefix
        }
    });
    if !allowed {
        bail!("target path `{rel_path}` is outside managed login-manager config paths");
    }
    Ok(())
}

fn validate_backup_rel(backup_rel: &str) -> Result<()> {
    if !backup_rel.starts_with("files/") || has_forbidden_path_chars(backup_rel) {
        bail!("unsafe backup path `{backup_rel}`");
    }
    let path = Path::new(backup_rel);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        bail!("backup path must stay under backup directory: `{backup_rel}`");
    }
    Ok(())
}

fn render_manifest(entries: &[BackupEntry]) -> String {
    let mut out = String::new();
    for entry in entries {
        match &entry.kind {
            BackupKind::Modified {
                backup_rel,
                owner,
                mode,
            } => {
                out.push_str("modified\t");
                out.push_str(&entry.rel_path);
                out.push('\t');
                out.push_str(backup_rel);
                if let Some((uid, gid)) = owner {
                    out.push('\t');
                    out.push_str(&uid.to_string());
                    out.push('\t');
                    out.push_str(&gid.to_string());
                    if let Some(m) = mode {
                        out.push('\t');
                        out.push_str(&format!("{m:04o}"));
                    }
                }
                out.push('\n');
            }
            BackupKind::Created => {
                out.push_str("created\t");
                out.push_str(&entry.rel_path);
                out.push_str("\t-\n");
            }
        }
    }
    out
}
