// SPDX-License-Identifier: MIT

use super::images::extract_image_dimensions;
use super::{
    ClipboardEntry, ClipboardEntryType, ClipboardHistoryInner, MAX_IMAGE_BYTES, MAX_PINNED_ENTRIES,
    ServiceError, Subscriber, images, offers_sensitive_mime, sha256_hex,
};
use crate::config::write_file_atomic_private;
use chrono::Local;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

fn image_extension_for_mime(mime: &str) -> Option<&'static str> {
    let normalized = mime.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/bmp" => Some("bmp"),
        "image/tiff" => Some("tiff"),
        _ => None,
    }
}

/// Stably partitions entries so pinned items precede unpinned items while preserving relative
/// recency within each partition, capping pinned entries at `MAX_PINNED_ENTRIES.min(max_entries)`
/// and evicting oldest unpinned entries first to stay within `max_entries`.
pub(super) fn partition_and_trim(
    entries: Vec<ClipboardEntry>,
    max_entries: usize,
) -> Vec<ClipboardEntry> {
    if max_entries == 0 {
        return Vec::new();
    }
    let pin_limit = MAX_PINNED_ENTRIES.min(max_entries);
    let mut pinned = Vec::new();
    let mut unpinned = Vec::new();
    for mut entry in entries {
        if entry.pinned && pinned.len() < pin_limit {
            pinned.push(entry);
        } else {
            entry.pinned = false;
            unpinned.push(entry);
        }
    }
    let unpinned_cap = max_entries.saturating_sub(pinned.len());
    unpinned.truncate(unpinned_cap);
    pinned.extend(unpinned);
    pinned
}

impl ClipboardHistoryInner {
    fn ensure_dirs(&self) -> Result<(), ServiceError> {
        fs::create_dir_all(&self.paths.state_dir)?;
        fs::create_dir_all(&self.paths.image_dir)?;
        let _ = fs::set_permissions(&self.paths.image_dir, Permissions::from_mode(0o700));
        Ok(())
    }

    // Callers hold write_lock until any orphan cleanup is complete.
    pub(super) fn commit_entries_locked(
        &self,
        entries: &[ClipboardEntry],
    ) -> Result<(), ServiceError> {
        self.persist_entries_locked(entries)?;
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = entries.to_vec();
        Ok(())
    }

    fn persist_entries_locked(&self, entries: &[ClipboardEntry]) -> Result<(), ServiceError> {
        if !self.persist_to_disk {
            return Ok(());
        }
        self.ensure_dirs()?;
        let mut payload = serde_json::to_string_pretty(entries)?;
        payload.push('\n');
        write_file_atomic_private(&self.paths.history_file, payload.as_bytes())?;
        Ok(())
    }

    pub(super) fn notify_subscribers(&self, entries: &[ClipboardEntry]) {
        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in listeners {
            cb(entries);
        }
    }

    pub(super) fn cleanup_orphaned_images<'a>(
        &self,
        candidates: impl Iterator<Item = &'a ClipboardEntry>,
        next: &[ClipboardEntry],
        sweep_dir: bool,
    ) {
        if self.persist_to_disk {
            images::cleanup(&self.paths.image_dir, candidates, next, sweep_dir);
        }
    }

    fn insert_entry_locked(
        &self,
        mut entry: ClipboardEntry,
    ) -> Result<(ClipboardEntry, Vec<ClipboardEntry>), ServiceError> {
        let key = entry.dedup_key();
        let previous = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        if previous
            .iter()
            .any(|existing| existing.dedup_key() == key && existing.pinned)
        {
            entry.pinned = true;
        }

        let mut combined = Vec::with_capacity(previous.len() + 1);
        combined.push(entry.clone());
        for existing in &previous {
            if existing.dedup_key() == key {
                continue;
            }
            combined.push(existing.clone());
        }
        let updated = partition_and_trim(combined, self.max_entries);

        self.commit_entries_locked(&updated)?;
        self.cleanup_orphaned_images(previous.iter().chain(Some(&entry)), &updated, false);
        Ok((entry, updated))
    }

    fn insert_entry(&self, entry: ClipboardEntry) -> Result<ClipboardEntry, ServiceError> {
        let (entry, updated) = {
            let _tx = self
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.insert_entry_locked(entry)?
        };
        self.notify_subscribers(&updated);
        Ok(entry)
    }

    fn check_pin_limit(&self, previous: &[ClipboardEntry]) -> Result<(), ServiceError> {
        let pin_limit = MAX_PINNED_ENTRIES.min(self.max_entries);
        let current_pinned = previous.iter().filter(|e| e.pinned).count();
        if current_pinned >= pin_limit {
            return Err(ServiceError::InvalidArgs(format!(
                "cannot pin more than {pin_limit} clipboard entries"
            )));
        }
        Ok(())
    }

    pub(super) fn mutate_pin(
        &self,
        id: &str,
        action: PinAction,
    ) -> Result<(bool, Option<Vec<ClipboardEntry>>), ServiceError> {
        let _tx = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let previous = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let Some(pos) = previous.iter().position(|e| e.id == id) else {
            return Ok((false, None));
        };

        let was_pinned = previous[pos].pinned;
        let target_pinned = match action {
            PinAction::Set(p) => p,
            PinAction::Toggle => !was_pinned,
        };

        if target_pinned == was_pinned {
            return Ok((
                match action {
                    PinAction::Set(_) => false,
                    PinAction::Toggle => was_pinned,
                },
                None,
            ));
        }

        if target_pinned {
            self.check_pin_limit(&previous)?;
        }

        let mut next = previous;
        next[pos].pinned = target_pinned;
        let next = partition_and_trim(next, self.max_entries);

        self.commit_entries_locked(&next)?;

        let ret = match action {
            PinAction::Set(_) => true,
            PinAction::Toggle => target_pinned,
        };
        Ok((ret, Some(next)))
    }

    pub(super) fn record_text<S: AsRef<str>>(
        &self,
        text: &str,
        offered_mimes: &[S],
    ) -> Result<Option<ClipboardEntry>, ServiceError> {
        if offers_sensitive_mime(offered_mimes) {
            return Ok(None);
        }
        if text.trim().is_empty() {
            return Ok(None);
        }
        let mut entry = ClipboardEntry {
            id: String::new(),
            entry_type: ClipboardEntryType::Text,
            text: Some(text.to_owned()),
            path: None,
            mime: None,
            captured_at: Some(Local::now().format("%A %H:%M").to_string()),
            inode: None,
            generation: None,
            pinned: false,
            width: None,
            height: None,
            size_bytes: None,
        };
        entry.id = entry.compute_id();
        Ok(Some(self.insert_entry(entry)?))
    }

    fn has_image(&self, path: &str) -> bool {
        let entries = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        references_image(&entries, path)
    }

    fn store_blob(&self, path: &Path, bytes: &[u8]) -> Result<Option<String>, ServiceError> {
        if !self.persist_to_disk {
            return Ok(None);
        }
        self.ensure_dirs()?;
        write_file_atomic_private(path, bytes)?;
        Ok(fs::metadata(path).ok().map(|m| m.ino().to_string()))
    }

    pub(super) fn record_image<S: AsRef<str>>(
        &self,
        mime: &str,
        bytes: &[u8],
        offered_mimes: &[S],
    ) -> Result<Option<ClipboardEntry>, ServiceError> {
        let Some(ext) = accepted_image_extension(mime, bytes, offered_mimes) else {
            return Ok(None);
        };
        let hash = sha256_hex(bytes);
        let file_path = self.paths.image_dir.join(format!("{hash}.{ext}"));
        let dimensions = extract_image_dimensions(bytes, Some(mime));
        let (width, height) = match dimensions {
            Some((w, h)) => (Some(w), Some(h)),
            None => (None, None),
        };
        let size_bytes = u64::try_from(bytes.len()).ok().filter(|&n| n > 0);

        let path_str = file_path.to_string_lossy().into_owned();
        let (entry, updated) = {
            let _tx = self
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let was_referenced = self.has_image(&path_str);
            let inode = self.store_blob(&file_path, bytes)?;
            let next_generation = self
                .generation
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .saturating_add(1);

            let mut entry = ClipboardEntry {
                id: String::new(),
                entry_type: ClipboardEntryType::Image,
                text: None,
                path: Some(path_str.clone()),
                mime: Some(mime.trim().to_owned()),
                captured_at: Some(Local::now().format("%A %H:%M").to_string()),
                inode,
                generation: Some(next_generation),
                pinned: false,
                width,
                height,
                size_bytes,
            };
            entry.id = entry.compute_id();
            let result = self.insert_entry_locked(entry);
            if result.is_ok() {
                *self
                    .generation
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = next_generation;
            }
            let new_blob = self.persist_to_disk && !was_referenced;
            if new_blob
                && !result
                    .as_ref()
                    .is_ok_and(|(_, updated)| references_image(updated, &path_str))
            {
                let _ = fs::remove_file(&file_path);
            }
            result?
        };
        self.notify_subscribers(&updated);
        Ok(Some(entry))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum PinAction {
    Set(bool),
    Toggle,
}

fn accepted_image_extension<S: AsRef<str>>(
    mime: &str,
    bytes: &[u8],
    offered_mimes: &[S],
) -> Option<&'static str> {
    if offers_sensitive_mime(offered_mimes) {
        return None;
    }
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    image_extension_for_mime(mime)
}

fn references_image(entries: &[ClipboardEntry], path: &str) -> bool {
    entries
        .iter()
        .any(|e| e.entry_type == ClipboardEntryType::Image && e.path.as_deref() == Some(path))
}
