// SPDX-License-Identifier: MIT

//! Persistent launcher pins (`~/.config/kylver/pins.toml`) supporting flat items, collapsible
//! folders, atomic saves, and fallback default seeding.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::{kylver_config_dir, write_file_atomic};
use crate::launcher::app_overrides::{AppOverrideStore, normalize_display_name};
use crate::launcher::apps::slugify;
use crate::launcher::model::{DesktopApp, MenuKind, MenuTree};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PinsFile {
    #[serde(default)]
    version: u32,
    /// Legacy v1 flat list of pinned item IDs (migrated automatically into `entries`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pinned: Vec<String>,
    /// Structured v2 list of top-level pinned items and collapsible folders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    entries: Vec<PinEntry>,
}

/// Child application or action filed inside a [`PinEntry::Folder`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedChild {
    /// Target launcher item ID (e.g. `"apps.foot"`).
    pub id: String,
    /// Optional custom display label override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Top-level entry inside the launcher's pinned section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PinEntry {
    /// Single pinned launcher item.
    Item {
        /// Target launcher item ID (e.g. `"apps.firefox"`).
        id: String,
        /// Optional custom display label override.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Named collapsible folder grouping multiple pinned items.
    Folder {
        /// Stable folder identifier (e.g. `"folder.infra"`).
        id: String,
        /// Human-readable folder title.
        name: String,
        /// Whether the folder is currently expanded.
        #[serde(default)]
        expanded: bool,
        /// Ordered child items stored inside this folder.
        #[serde(default)]
        items: Vec<PinnedChild>,
    },
}

/// Address of a specific row inside [`PinStore`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovedPin {
    pub id: String,
    pub label: Option<String>,
    pub folder_id: Option<String>,
    pub index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PinTarget {
    /// Top-level entry at `entries[idx]`.
    TopLevel(usize),
    /// Child inside a top-level folder.
    FolderChild {
        /// Top-level index of the enclosing folder.
        folder_idx: usize,
        /// Index of the child inside the folder's `items`.
        child_idx: usize,
    },
}

pub use super::pin_slots::{
    MAX_PIN_SHORTCUT_SLOTS, PIN_SLOT_DIGITS, PIN_SLOT_LABELS, assign_pin_shortcut_slots,
    digit_to_pin_index, pin_slot_digit, pin_slot_label, pin_slot_shortcut,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPin {
    pub id: String,
    pub label: String,
    pub original_label: Option<String>,
    pub icon_override: Option<String>,
    pub color_override: Option<String>,
    pub folder_id: Option<String>,
    pub folder_name: Option<String>,
    pub available: bool,
    pub shortcut_slot: Option<u8>,
}

/// Resolves the default user pins path (`$XDG_CONFIG_HOME/kylver/pins.toml` or
/// `~/.config/kylver/pins.toml`).
#[must_use]
pub fn default_pins_path() -> Option<PathBuf> {
    kylver_config_dir().map(|dir| dir.join("pins.toml"))
}

/// Persistent ordered store of pinned launcher items and collapsible folders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinStore {
    entries: Vec<PinEntry>,
    loaded_from_disk: bool,
}

fn valid_item_id(id: &str) -> bool {
    !id.is_empty() && id != "root"
}

#[derive(Default)]
struct PinIds {
    items: HashSet<String>,
    folders: HashSet<String>,
}

impl PinIds {
    fn item(&mut self, id: &str, label: Option<String>) -> Option<PinnedChild> {
        let id = id.trim();
        if !valid_item_id(id) || !self.items.insert(id.to_owned()) {
            return None;
        }
        Some(PinnedChild {
            id: id.to_owned(),
            label: normalize_optional_label(label),
        })
    }

    fn folder_id(&mut self, id: &str, name: &str) -> String {
        let mut id = match id.trim() {
            "" => format!("folder.{}", slugify(name)),
            id => id.to_owned(),
        };
        while !self.folders.insert(id.clone()) {
            id.push('-');
        }
        id
    }

    fn normalize(&mut self, entry: PinEntry) -> Option<PinEntry> {
        match entry {
            PinEntry::Item { id, label } => {
                let PinnedChild { id, label } = self.item(&id, label)?;
                Some(PinEntry::Item { id, label })
            }
            PinEntry::Folder {
                id,
                name,
                expanded,
                items,
            } => {
                let name = match name.trim() {
                    "" => "Folder",
                    name => name,
                };
                Some(PinEntry::Folder {
                    id: self.folder_id(&id, name),
                    name: name.to_owned(),
                    expanded,
                    items: items
                        .into_iter()
                        .filter_map(|child| self.item(&child.id, child.label))
                        .collect(),
                })
            }
        }
    }
}

impl PinStore {
    /// Creates a store from a flat list of item IDs, preserving order and deduplicating.
    #[must_use]
    pub fn from_ids(ids: impl IntoIterator<Item = String>) -> Self {
        let mut store = Self::default();
        for id in ids {
            store.pin(&id);
        }
        store
    }

    /// Creates a store directly from structured entries, deduplicating item IDs and folder IDs.
    #[must_use]
    pub fn from_entries(entries: Vec<PinEntry>) -> Self {
        let mut ids = PinIds::default();
        let mut cleaned = Vec::with_capacity(entries.len());
        cleaned.extend(entries.into_iter().filter_map(|entry| ids.normalize(entry)));

        Self {
            entries: cleaned,
            loaded_from_disk: false,
        }
    }

    /// Loads pinned entries from `path`, supporting both v1 (`pinned = [...]`) and v2 (`entries`).
    /// Returns an empty store with `was_loaded_from_disk() == false` when the file does not exist.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] or [`ServiceError::Toml`] if reading or parsing fails.
    pub fn load(path: &Path) -> Result<Self, ServiceError> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => return Err(ServiceError::Io(source)),
        };
        let parsed: PinsFile = toml::from_str(&raw)?;
        let mut store = if !parsed.entries.is_empty() {
            Self::from_entries(parsed.entries)
        } else {
            Self::from_ids(parsed.pinned)
        };
        store.loaded_from_disk = true;
        Ok(store)
    }

    /// Loads pinned entries from `path`, falling back to an empty store if the file is missing or
    /// malformed.
    #[must_use]
    pub fn load_or_default(path: &Path) -> Self {
        match Self::load(path) {
            Ok(store) => store,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to load pins.toml; falling back to defaults"
                );
                Self::default()
            }
        }
    }

    #[must_use]
    pub fn load_effective(path: Option<&Path>, apps: &[DesktopApp]) -> Self {
        let mut store = path.map(Self::load_or_default).unwrap_or_default();
        store.seed_defaults_from_apps(apps);
        store
    }

    #[must_use]
    pub fn label_for(&self, id: &str) -> Option<&str> {
        for entry in &self.entries {
            match entry {
                PinEntry::Item {
                    id: existing,
                    label,
                } if existing == id => {
                    return label.as_deref();
                }
                PinEntry::Folder { items, .. } => {
                    if let Some(child) = items.iter().find(|c| c.id == id) {
                        return child.label.as_deref();
                    }
                }
                PinEntry::Item { .. } => {}
            }
        }
        None
    }

    #[must_use]
    pub fn resolve_entries(&self, tree: &MenuTree) -> Vec<ResolvedPin> {
        self.resolve_entries_with_overrides(tree, &AppOverrideStore::default())
    }

    #[must_use]
    pub fn resolve_entries_with_overrides(
        &self,
        tree: &MenuTree,
        overrides: &AppOverrideStore,
    ) -> Vec<ResolvedPin> {
        let mut next_slot = 1usize;
        let mut out = Vec::new();
        for entry in &self.entries {
            match entry {
                PinEntry::Item { id, label } => {
                    out.push(resolve_pin_item(
                        tree,
                        overrides,
                        PinRef {
                            id,
                            custom_label: label.as_deref(),
                            folder: None,
                        },
                        &mut next_slot,
                    ));
                }
                PinEntry::Folder {
                    id: folder_id,
                    name,
                    items,
                    ..
                } => {
                    let folder = Some((folder_id.as_str(), name.as_str()));
                    for child in items {
                        out.push(resolve_pin_item(
                            tree,
                            overrides,
                            PinRef {
                                id: &child.id,
                                custom_label: child.label.as_deref(),
                                folder,
                            },
                            &mut next_slot,
                        ));
                    }
                }
            }
        }
        out
    }

    #[must_use]
    pub fn available_count(&self, tree: &MenuTree) -> usize {
        self.resolve_entries(tree)
            .into_iter()
            .filter(|pin| pin.available)
            .count()
    }

    #[must_use]
    pub fn can_pin_on_shelf(&self, tree: &MenuTree) -> bool {
        self.available_count(tree) < MAX_PIN_SHORTCUT_SLOTS
    }

    /// Saves pinned entries atomically to `path` in v2 TOML format.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if serialization or atomic file replacement fails.
    pub fn save(&self, path: &Path) -> Result<(), ServiceError> {
        let mut body = toml::to_string_pretty(&PinsFile {
            version: 2,
            pinned: Vec::new(),
            entries: self.entries.clone(),
        })?;
        if !body.ends_with('\n') {
            body.push('\n');
        }
        write_file_atomic(path, body.as_bytes())
    }

    /// Returns `true` if this store was loaded from an existing `pins.toml` on disk.
    #[must_use]
    pub const fn was_loaded_from_disk(&self) -> bool {
        self.loaded_from_disk
    }

    /// Structured top-level pinned items and collapsible folders.
    #[must_use]
    pub fn entries(&self) -> &[PinEntry] {
        &self.entries
    }

    /// Flattened ordered list of all pinned item IDs (including items inside folders).
    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        for entry in &self.entries {
            match entry {
                PinEntry::Item { id, .. } => out.push(id.clone()),
                PinEntry::Folder { items, .. } => {
                    for child in items {
                        out.push(child.id.clone());
                    }
                }
            }
        }
        out
    }

    /// Returns `true` if `id` is currently pinned (at top level or inside any folder).
    #[must_use]
    pub fn is_pinned(&self, id: &str) -> bool {
        self.find_item(id).is_some()
    }

    /// Finds the [`PinTarget`] of an item ID anywhere in the store.
    #[must_use]
    pub fn find_item(&self, id: &str) -> Option<PinTarget> {
        for (idx, entry) in self.entries.iter().enumerate() {
            match entry {
                PinEntry::Item { id: existing, .. } if existing == id => {
                    return Some(PinTarget::TopLevel(idx));
                }
                PinEntry::Folder { items, .. } => {
                    if let Some(child_idx) = items.iter().position(|c| c.id == id) {
                        return Some(PinTarget::FolderChild {
                            folder_idx: idx,
                            child_idx,
                        });
                    }
                }
                PinEntry::Item { .. } => {}
            }
        }
        None
    }

    /// Finds the top-level index of a folder by its `folder_id`.
    #[must_use]
    pub fn find_folder(&self, folder_id: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| matches!(entry, PinEntry::Folder { id, .. } if id == folder_id))
    }

    /// Pins `id` at the end of the top-level pinned list. Returns `true` if the store changed.
    pub fn pin(&mut self, id: &str) -> bool {
        let trimmed = id.trim();
        if !valid_item_id(trimmed) || self.is_pinned(trimmed) {
            return false;
        }
        self.entries.push(PinEntry::Item {
            id: trimmed.to_owned(),
            label: None,
        });
        true
    }

    /// Unpins `id` from top-level or any folder. Returns `true` if it was present.
    pub fn unpin(&mut self, id: &str) -> bool {
        self.take_item(id).is_some()
    }

    pub fn take_item(&mut self, id: &str) -> Option<RemovedPin> {
        let target = self.find_item(id)?;
        match target {
            PinTarget::TopLevel(idx) => {
                let PinEntry::Item { id, label } = self.entries.remove(idx) else {
                    return None;
                };
                Some(RemovedPin {
                    id,
                    label,
                    folder_id: None,
                    index: idx,
                })
            }
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { id: fid, items, .. }) =
                    self.entries.get_mut(folder_idx)
                else {
                    return None;
                };
                let child = items.remove(child_idx);
                Some(RemovedPin {
                    id: child.id,
                    label: child.label,
                    folder_id: Some(fid.clone()),
                    index: child_idx,
                })
            }
        }
    }

    pub fn restore_item(&mut self, removed: &RemovedPin) -> bool {
        let trimmed = removed.id.trim();
        if !valid_item_id(trimmed) || self.is_pinned(trimmed) {
            return false;
        }
        let label = normalize_optional_label(removed.label.clone());
        if self.restore_into_folder(removed, trimmed, label.clone()) {
            return true;
        }
        let pos = removed.index.min(self.entries.len());
        self.entries.insert(
            pos,
            PinEntry::Item {
                id: trimmed.to_owned(),
                label,
            },
        );
        true
    }

    fn restore_into_folder(
        &mut self,
        removed: &RemovedPin,
        id: &str,
        label: Option<String>,
    ) -> bool {
        let Some(folder_id) = removed.folder_id.as_deref() else {
            return false;
        };
        let Some(folder_idx) = self.find_folder(folder_id) else {
            return false;
        };
        let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
            return false;
        };
        let pos = removed.index.min(items.len());
        items.insert(
            pos,
            PinnedChild {
                id: id.to_owned(),
                label,
            },
        );
        true
    }

    /// Toggles pin state for `id`. Returns `true` when `id` is now pinned, `false` when unpinned.
    pub fn toggle(&mut self, id: &str) -> bool {
        if self.is_pinned(id) {
            self.unpin(id);
            false
        } else {
            self.pin(id)
        }
    }

    /// Toggles the expanded/collapsed state of a folder by `folder_id`.
    pub fn toggle_folder(&mut self, folder_id: &str) -> bool {
        let Some(idx) = self.find_folder(folder_id) else {
            return false;
        };
        if let PinEntry::Folder { expanded, .. } = &mut self.entries[idx] {
            *expanded = !*expanded;
            return true;
        }
        false
    }

    /// Creates a new expanded folder and returns its stable `folder_id`.
    pub fn create_folder(&mut self, name: &str) -> String {
        let trimmed = name.trim();
        let display_name = if trimmed.is_empty() {
            "New folder".to_owned()
        } else {
            trimmed.to_owned()
        };
        let base_id = format!("folder.{}", slugify(&display_name));
        let mut id = base_id.clone();
        let mut suffix = 2usize;
        while self.find_folder(&id).is_some() {
            id = format!("{base_id}-{suffix}");
            suffix += 1;
        }
        self.entries.push(PinEntry::Folder {
            id: id.clone(),
            name: display_name,
            expanded: true,
            items: Vec::new(),
        });
        id
    }

    /// Renames a folder or assigns a custom display alias to a pinned item.
    pub fn rename_target(&mut self, target: PinTarget, new_name: &str) -> bool {
        let trimmed = new_name.trim();
        match target {
            PinTarget::TopLevel(idx) => match self.entries.get_mut(idx) {
                Some(PinEntry::Folder { name, .. }) => {
                    if trimmed.is_empty() || name == trimmed {
                        return false;
                    }
                    *name = trimmed.to_owned();
                    true
                }
                Some(PinEntry::Item { label, .. }) => rename_item(label, trimmed),
                None => false,
            },
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return false;
                };
                let Some(child) = items.get_mut(child_idx) else {
                    return false;
                };
                rename_item(&mut child.label, trimmed)
            }
        }
    }

    /// Removes the item at `target` (or unwraps a folder's children back to top-level when
    /// deleting a folder).
    pub fn remove_target(&mut self, target: PinTarget) -> bool {
        match target {
            PinTarget::TopLevel(idx) => {
                if idx >= self.entries.len() {
                    return false;
                }
                match self.entries.remove(idx) {
                    PinEntry::Item { .. } => true,
                    PinEntry::Folder { items, .. } => {
                        for (offset, child) in items.into_iter().enumerate() {
                            self.entries.insert(
                                idx + offset,
                                PinEntry::Item {
                                    id: child.id,
                                    label: child.label,
                                },
                            );
                        }
                        true
                    }
                }
            }
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return false;
                };
                if child_idx >= items.len() {
                    return false;
                }
                items.remove(child_idx);
                true
            }
        }
    }

    /// Moves a pinned item by ID one slot earlier.
    pub fn move_up(&mut self, id: &str) -> bool {
        let Some(target) = self.find_item(id) else {
            return false;
        };
        self.move_target_up(target).is_some()
    }

    /// Moves a pinned item by ID one slot later.
    pub fn move_down(&mut self, id: &str) -> bool {
        let Some(target) = self.find_item(id) else {
            return false;
        };
        self.move_target_down(target).is_some()
    }

    /// Moves `id` by `delta` slots within its own container (top-level or enclosing folder),
    /// preserving custom display names and folder membership.
    pub fn move_within_container(&mut self, id: &str, delta: isize) -> bool {
        let Some(target) = self.find_item(id) else {
            return false;
        };
        if delta == 0 {
            return false;
        }
        match target {
            PinTarget::TopLevel(idx) => move_slice_item(&mut self.entries, idx, delta),
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return false;
                };
                move_slice_item(items, child_idx, delta)
            }
        }
    }

    /// Reorders `id` before or after `target_id` while preserving custom names and folder
    /// membership. Top-level items dropped onto a folder child snap outside that folder;
    /// folder children reorder strictly within their enclosing folder.
    pub fn place_relative_to_item(&mut self, id: &str, target_id: &str, after: bool) -> bool {
        if id == target_id {
            return false;
        }
        let (Some(src), Some(dst)) = (self.find_item(id), self.find_item(target_id)) else {
            return false;
        };
        match (src, dst) {
            (PinTarget::TopLevel(src_idx), PinTarget::TopLevel(dst_idx))
            | (
                PinTarget::TopLevel(src_idx),
                PinTarget::FolderChild {
                    folder_idx: dst_idx,
                    ..
                },
            ) => relocate_slice_item(&mut self.entries, src_idx, dst_idx, after),
            (
                PinTarget::FolderChild {
                    folder_idx: src_folder,
                    child_idx: src_idx,
                },
                PinTarget::FolderChild {
                    folder_idx: dst_folder,
                    child_idx: dst_idx,
                },
            ) if src_folder == dst_folder => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(src_folder) else {
                    return false;
                };
                relocate_slice_item(items, src_idx, dst_idx, after)
            }
            _ => false,
        }
    }

    /// Moves `target` one slot earlier. Returns its new [`PinTarget`] if moved.
    pub fn move_target_up(&mut self, target: PinTarget) -> Option<PinTarget> {
        match target {
            PinTarget::TopLevel(idx) => {
                if idx == 0 || idx >= self.entries.len() {
                    return None;
                }
                self.entries.swap(idx - 1, idx);
                Some(PinTarget::TopLevel(idx - 1))
            }
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return None;
                };
                if child_idx >= items.len() {
                    return None;
                }
                if child_idx > 0 {
                    items.swap(child_idx - 1, child_idx);
                    Some(PinTarget::FolderChild {
                        folder_idx,
                        child_idx: child_idx - 1,
                    })
                } else {
                    let child = items.remove(0);
                    self.entries.insert(
                        folder_idx,
                        PinEntry::Item {
                            id: child.id,
                            label: child.label,
                        },
                    );
                    Some(PinTarget::TopLevel(folder_idx))
                }
            }
        }
    }

    /// Moves `target` one slot later. Returns its new [`PinTarget`] if moved.
    pub fn move_target_down(&mut self, target: PinTarget) -> Option<PinTarget> {
        match target {
            PinTarget::TopLevel(idx) => {
                if idx + 1 >= self.entries.len() {
                    return None;
                }
                self.entries.swap(idx, idx + 1);
                Some(PinTarget::TopLevel(idx + 1))
            }
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return None;
                };
                if child_idx >= items.len() {
                    return None;
                }
                if child_idx + 1 < items.len() {
                    items.swap(child_idx, child_idx + 1);
                    Some(PinTarget::FolderChild {
                        folder_idx,
                        child_idx: child_idx + 1,
                    })
                } else {
                    let child = items.remove(child_idx);
                    let insert_idx = folder_idx + 1;
                    self.entries.insert(
                        insert_idx,
                        PinEntry::Item {
                            id: child.id,
                            label: child.label,
                        },
                    );
                    Some(PinTarget::TopLevel(insert_idx))
                }
            }
        }
    }

    /// Files an item (`source`) into the folder `folder_id` (opening the folder).
    /// Folders cannot be nested inside folders.
    pub fn file_into_folder(&mut self, source: PinTarget, folder_id: &str) -> bool {
        let Some(dest_folder_idx) = self.find_folder(folder_id) else {
            return false;
        };
        let Some((dest_folder_idx, child)) = self.take_for_folder(source, dest_folder_idx) else {
            return false;
        };
        let Some(PinEntry::Folder {
            expanded, items, ..
        }) = self.entries.get_mut(dest_folder_idx)
        else {
            return false;
        };
        items.push(child);
        *expanded = true;
        true
    }

    fn take_for_folder(
        &mut self,
        source: PinTarget,
        mut dest_folder_idx: usize,
    ) -> Option<(usize, PinnedChild)> {
        let child = match source {
            PinTarget::TopLevel(idx) => {
                if !matches!(self.entries.get(idx), Some(PinEntry::Item { .. })) {
                    return None;
                }
                let PinEntry::Item { id, label } = self.entries.remove(idx) else {
                    return None;
                };
                if idx < dest_folder_idx {
                    dest_folder_idx -= 1;
                }
                PinnedChild { id, label }
            }
            PinTarget::FolderChild {
                folder_idx,
                child_idx,
            } => {
                if folder_idx == dest_folder_idx {
                    return None;
                }
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return None;
                };
                if child_idx >= items.len() {
                    return None;
                }
                items.remove(child_idx)
            }
        };

        Some((dest_folder_idx, child))
    }

    fn needs_defaults(&self) -> bool {
        !self.loaded_from_disk && self.entries.is_empty()
    }

    /// Seeds sensible starter pins from installed [`DesktopApp`] entries when no `pins.toml`
    /// exists yet on disk so the pinned section is immediately populated.
    pub fn seed_defaults_from_apps(&mut self, apps: &[DesktopApp]) -> bool {
        if !self.needs_defaults() || apps.is_empty() {
            return false;
        }
        let candidates: Vec<(&str, String)> = apps
            .iter()
            .map(|app| {
                (
                    app.id.as_str(),
                    format!("{} {} {}", app.id, app.desktop_id, app.name).to_ascii_lowercase(),
                )
            })
            .collect();
        self.seed_from_candidates(&candidates)
    }

    /// Seeds sensible starter pins from app entries inside `tree` when no `pins.toml` exists yet.
    pub fn seed_defaults_from_tree(&mut self, tree: &MenuTree) -> bool {
        if !self.needs_defaults() {
            return false;
        }
        let candidates: Vec<(&str, String)> = tree
            .order
            .iter()
            .filter_map(|id| tree.get(id))
            .filter(|item| item.kind == MenuKind::App)
            .map(|item| {
                (
                    item.id.as_str(),
                    format!("{} {} {}", item.id, item.app_id, item.label).to_ascii_lowercase(),
                )
            })
            .collect();
        if candidates.is_empty() {
            return false;
        }
        self.seed_from_candidates(&candidates)
    }

    fn seed_from_candidates(&mut self, candidates: &[(&str, String)]) -> bool {
        let mut used = HashSet::new();

        let starter_groups: &[&[&str]] = &[
            &["foot", "ghostty", "alacritty", "kitty", "terminal"],
            &["firefox", "chromium", "brave", "zen", "browser"],
            &["neovim", "nvim", "zed", "code", "helix", "emacs"],
            &["nautilus", "dolphin", "thunar", "files", "yazi"],
            &["btop", "htop", "monitor"],
        ];

        for group in starter_groups {
            if let Some(id) = pick_first(candidates, group, &mut used) {
                self.entries.push(PinEntry::Item { id, label: None });
            }
        }

        // If none of the well-known starter patterns matched, pin up to the first 4 apps.
        if self.entries.is_empty() {
            self.entries
                .extend(candidates.iter().take(4).map(|(id, _)| PinEntry::Item {
                    id: (*id).to_owned(),
                    label: None,
                }));
        }

        !self.entries.is_empty()
    }
}

fn pick_first(
    candidates: &[(&str, String)],
    patterns: &[&str],
    used: &mut HashSet<String>,
) -> Option<String> {
    let (id, _) = patterns.iter().find_map(|pat| {
        candidates
            .iter()
            .find(|(id, hay)| !used.contains(*id) && hay.contains(pat))
    })?;
    used.insert((*id).to_owned());
    Some((*id).to_owned())
}

fn rename_item(label: &mut Option<String>, trimmed: &str) -> bool {
    let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    if *label == next {
        return false;
    }
    *label = next;
    true
}

fn move_slice_item<T>(items: &mut [T], idx: usize, delta: isize) -> bool {
    let Some(max_idx) = items.len().checked_sub(1) else {
        return false;
    };
    let dest = (idx as isize)
        .saturating_add(delta)
        .clamp(0, max_idx as isize) as usize;
    if dest == idx {
        return false;
    }
    if dest < idx {
        items[dest..=idx].rotate_right(1);
    } else {
        items[idx..=dest].rotate_left(1);
    }
    true
}

fn relocate_slice_item<T>(items: &mut [T], src: usize, dst: usize, after: bool) -> bool {
    if src >= items.len() || dst >= items.len() {
        return false;
    }
    let raw_insert = dst + usize::from(after);
    let insert = if src < raw_insert {
        raw_insert - 1
    } else {
        raw_insert
    };
    if insert == src || insert >= items.len() {
        return false;
    }
    if insert < src {
        items[insert..=src].rotate_right(1);
    } else {
        items[src..=insert].rotate_left(1);
    }
    true
}

fn normalize_optional_label(label: Option<String>) -> Option<String> {
    label.and_then(|raw| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

struct PinRef<'a> {
    id: &'a str,
    custom_label: Option<&'a str>,
    folder: Option<(&'a str, &'a str)>,
}

fn resolve_pin_item(
    tree: &MenuTree,
    overrides: &AppOverrideStore,
    pin: PinRef<'_>,
    next_slot: &mut usize,
) -> ResolvedPin {
    let menu_entry = tree.get(pin.id);
    let available = menu_entry.is_some();
    let app_override = menu_entry
        .filter(|entry| entry.kind == MenuKind::App)
        .and_then(|entry| overrides.get(&entry.app_id));
    let app_display_name =
        app_override.and_then(|ov| normalize_display_name(ov.display_name.as_deref()));
    let pin_label = normalize_display_name(pin.custom_label);
    let label = app_display_name
        .or(pin_label)
        .or_else(|| menu_entry.map(|entry| entry.label.clone()))
        .unwrap_or_else(|| format_unresolved_pin_label(pin.id));
    let original_label = menu_entry
        .filter(|entry| entry.kind == MenuKind::App)
        .map(|entry| {
            if entry.original_label.is_empty() {
                entry.label.clone()
            } else {
                entry.original_label.clone()
            }
        });
    let icon_override = app_override
        .and_then(|ov| ov.icon.clone())
        .or_else(|| menu_entry.and_then(|entry| entry.icon_override.clone()));
    let color_override = app_override
        .and_then(|ov| ov.color.clone())
        .or_else(|| menu_entry.and_then(|entry| entry.color_override.clone()));
    let shortcut_slot = if available {
        let slot = (*next_slot <= MAX_PIN_SHORTCUT_SLOTS).then_some(*next_slot as u8);
        *next_slot += 1;
        slot
    } else {
        None
    };
    ResolvedPin {
        id: pin.id.to_owned(),
        label,
        original_label,
        icon_override,
        color_override,
        folder_id: pin.folder.map(|(fid, _)| fid.to_owned()),
        folder_name: pin.folder.map(|(_, fname)| fname.to_owned()),
        available,
        shortcut_slot,
    }
}

fn format_unresolved_pin_label(id: &str) -> String {
    let tail = id.rsplit('.').next().unwrap_or(id);
    let formatted = tail
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(chars.as_str());
                    out
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    if formatted.is_empty() {
        id.to_owned()
    } else {
        formatted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_unpin_reorder_folders_and_round_trip_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("kylver/pins.toml");

        let mut store = PinStore::load(&path).expect("load missing");
        assert!(!store.was_loaded_from_disk());
        assert!(store.entries().is_empty());

        assert!(store.pin("apps.foot"));
        assert!(!store.pin("apps.foot"));
        assert!(store.pin("apps.firefox"));
        assert!(store.pin("apps.btop"));
        assert_eq!(store.ids(), vec!["apps.foot", "apps.firefox", "apps.btop"]);

        assert!(store.move_up("apps.firefox"));
        assert_eq!(store.ids(), vec!["apps.firefox", "apps.foot", "apps.btop"]);

        let folder_id = store.create_folder("Dev");
        assert!(store.file_into_folder(PinTarget::TopLevel(1), &folder_id));
        assert!(store.is_pinned("apps.foot"));

        store.save(&path).expect("save pins.toml");

        let reloaded = PinStore::load(&path).expect("reload pins.toml");
        assert!(reloaded.was_loaded_from_disk());
        assert_eq!(reloaded.entries(), store.entries());

        let mut mutable = reloaded;
        assert!(mutable.unpin("apps.foot"));
        assert!(!mutable.is_pinned("apps.foot"));
    }

    #[test]
    fn migrates_v1_flat_pins_format() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pins.toml");
        fs::write(
            &path,
            "version = 1\npinned = [\"apps.foot\", \"apps.firefox\", \"apps.foot\"]\n",
        )
        .expect("write v1");

        let store = PinStore::load(&path).expect("load v1");
        assert!(store.was_loaded_from_disk());
        assert_eq!(store.ids(), vec!["apps.foot", "apps.firefox"]);
    }

    #[test]
    fn move_and_place_preserve_custom_names_and_folder_membership_across_slot_9_and_10() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pins.toml");

        let mut entries: Vec<PinEntry> = (1..=8)
            .map(|n| PinEntry::Item {
                id: format!("apps.item-{n}"),
                label: Some(format!("Custom {n}")),
            })
            .collect();
        entries.push(PinEntry::Folder {
            id: "folder.work".to_owned(),
            name: "Work".to_owned(),
            expanded: true,
            items: vec![
                PinnedChild {
                    id: "apps.item-9".to_owned(),
                    label: Some("Ninth".to_owned()),
                },
                PinnedChild {
                    id: "apps.item-10".to_owned(),
                    label: Some("Tenth".to_owned()),
                },
            ],
        });
        entries.push(PinEntry::Item {
            id: "apps.item-11".to_owned(),
            label: Some("Eleventh".to_owned()),
        });

        let mut store = PinStore::from_entries(entries);
        // Folder child swaps strictly inside folder (slot 9 <-> slot 10).
        assert!(store.move_within_container("apps.item-9", 1));
        assert!(!store.move_within_container("apps.item-9", 1));
        assert!(store.place_relative_to_item("apps.item-9", "apps.item-10", false));
        // Top-level item cannot break folder membership when moved past the folder.
        assert!(store.move_within_container("apps.item-11", -1));
        assert!(store.place_relative_to_item("apps.item-11", "apps.item-1", false));
        assert_eq!(
            store.ids().first().map(String::as_str),
            Some("apps.item-11")
        );

        // Folder child cannot move outside its folder.
        assert!(!store.place_relative_to_item("apps.item-9", "apps.item-1", false));

        store.save(&path).expect("save");
        let reloaded = PinStore::load(&path).expect("reload");
        assert_eq!(reloaded.entries(), store.entries());
        match &reloaded.entries()[9] {
            PinEntry::Folder { name, items, .. } => {
                assert_eq!(name, "Work");
                assert_eq!(items[0].id, "apps.item-9");
                assert_eq!(items[0].label.as_deref(), Some("Ninth"));
                assert_eq!(items[1].id, "apps.item-10");
                assert_eq!(items[1].label.as_deref(), Some("Tenth"));
            }
            other => panic!("expected folder preserved, got {other:?}"),
        }
    }

    fn make_app(id: &str, name: &str) -> DesktopApp {
        DesktopApp {
            id: format!("apps.{id}"),
            desktop_id: id.to_owned(),
            name: name.to_owned(),
            generic_name: String::new(),
            comment: String::new(),
            exec: id.to_owned(),
            raw_exec: id.to_owned(),
            icon_name: String::new(),
            icon_path: None,
            keywords: Vec::new(),
            categories: Vec::new(),
            terminal: false,
            startup_wm_class: None,
            badge: crate::launcher::AppBadge::None,
            desktop_file: PathBuf::new(),
        }
    }

    fn sample_pin_store_with_unavailable_and_folder() -> PinStore {
        let mut entries = vec![
            PinEntry::Item {
                id: "apps.missing-app".to_owned(),
                label: None,
            },
            PinEntry::Item {
                id: "apps.app-1".to_owned(),
                label: Some("Custom One".to_owned()),
            },
            PinEntry::Folder {
                id: "folder.work".to_owned(),
                name: "Work".to_owned(),
                expanded: true,
                items: vec![
                    PinnedChild {
                        id: "apps.gone-in-folder".to_owned(),
                        label: Some("Old Tool".to_owned()),
                    },
                    PinnedChild {
                        id: "apps.app-2".to_owned(),
                        label: None,
                    },
                ],
            },
        ];
        entries.extend((3..=10).map(|n| PinEntry::Item {
            id: format!("apps.app-{n}"),
            label: None,
        }));
        entries.push(PinEntry::Item {
            id: crate::launcher::RELOAD_THEME_ITEM_ID.to_owned(),
            label: None,
        });
        PinStore::from_entries(entries)
    }

    #[test]
    fn resolve_entries_and_slots_handle_unavailable_folders_custom_labels_and_cap_at_nine() {
        let apps: Vec<DesktopApp> = (1..=10)
            .map(|n| make_app(&format!("app-{n}"), &format!("App {n}")))
            .collect();
        let mut tree = crate::launcher::build_kylver_menu_tree(&apps, &[] as &[&str]);
        crate::launcher::ensure_reload_theme_item(&mut tree);

        let resolved = sample_pin_store_with_unavailable_and_folder().resolve_entries(&tree);
        let expected_head = vec![
            ResolvedPin {
                id: "apps.missing-app".to_owned(),
                label: "Missing App".to_owned(),
                original_label: None,
                icon_override: None,
                color_override: None,
                folder_id: None,
                folder_name: None,
                available: false,
                shortcut_slot: None,
            },
            ResolvedPin {
                id: "apps.app-1".to_owned(),
                label: "Custom One".to_owned(),
                original_label: Some("App 1".to_owned()),
                icon_override: None,
                color_override: None,
                folder_id: None,
                folder_name: None,
                available: true,
                shortcut_slot: Some(1),
            },
            ResolvedPin {
                id: "apps.gone-in-folder".to_owned(),
                label: "Old Tool".to_owned(),
                original_label: None,
                icon_override: None,
                color_override: None,
                folder_id: Some("folder.work".to_owned()),
                folder_name: Some("Work".to_owned()),
                available: false,
                shortcut_slot: None,
            },
            ResolvedPin {
                id: "apps.app-2".to_owned(),
                label: "App 2".to_owned(),
                original_label: Some("App 2".to_owned()),
                icon_override: None,
                color_override: None,
                folder_id: Some("folder.work".to_owned()),
                folder_name: Some("Work".to_owned()),
                available: true,
                shortcut_slot: Some(2),
            },
        ];
        assert_eq!(&resolved[..4], expected_head.as_slice());
        assert_eq!(
            (
                resolved[10].shortcut_slot,
                resolved[11].shortcut_slot,
                resolved[12].available,
                resolved[12].shortcut_slot,
            ),
            (Some(9), Some(10), true, None)
        );
        assert_eq!(
            assign_pin_shortcut_slots(resolved.iter().map(|r| r.available)),
            resolved.iter().map(|r| r.shortcut_slot).collect::<Vec<_>>()
        );
    }

    #[test]
    fn load_effective_distinguishes_missing_empty_and_unavailable_pins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_path = dir.path().join("missing.toml");
        let empty_path = dir.path().join("empty.toml");
        let empty_v2_path = dir.path().join("empty_v2.toml");
        let unavailable_path = dir.path().join("unavailable.toml");

        let apps = vec![
            make_app("foot", "Foot Terminal"),
            make_app("firefox", "Firefox"),
            make_app("neovim", "Neovim"),
        ];

        let missing = PinStore::load_effective(Some(&missing_path), &apps);
        assert!(!missing.was_loaded_from_disk());
        assert_eq!(
            missing.ids(),
            vec!["apps.foot", "apps.firefox", "apps.neovim"]
        );

        fs::write(&empty_path, "").expect("write empty");
        let empty = PinStore::load_effective(Some(&empty_path), &apps);
        assert!(empty.was_loaded_from_disk());
        assert!(empty.entries().is_empty());

        fs::write(&empty_v2_path, "version = 2\nentries = []\n").expect("write empty v2");
        let empty_v2 = PinStore::load_effective(Some(&empty_v2_path), &apps);
        assert!(empty_v2.was_loaded_from_disk());
        assert!(empty_v2.entries().is_empty());

        PinStore::from_ids(["apps.removed".to_owned()])
            .save(&unavailable_path)
            .expect("save unavailable");
        let unavailable = PinStore::load_effective(Some(&unavailable_path), &apps);
        assert!(unavailable.was_loaded_from_disk());
        assert_eq!(unavailable.ids(), vec!["apps.removed"]);
    }

    fn sample_undo_store() -> PinStore {
        PinStore::from_entries(vec![
            PinEntry::Item {
                id: "apps.foot".to_owned(),
                label: None,
            },
            PinEntry::Item {
                id: "apps.firefox".to_owned(),
                label: Some("Browser".to_owned()),
            },
            PinEntry::Folder {
                id: "folder.work".to_owned(),
                name: "Work".to_owned(),
                expanded: true,
                items: vec![
                    PinnedChild {
                        id: "apps.neovim".to_owned(),
                        label: Some("Editor".to_owned()),
                    },
                    PinnedChild {
                        id: "apps.btop".to_owned(),
                        label: None,
                    },
                ],
            },
        ])
    }

    #[test]
    fn take_and_restore_top_level_preserves_label_and_order() {
        let mut store = sample_undo_store();
        let removed_top = store.take_item("apps.firefox").expect("take firefox");
        assert_eq!(
            (
                removed_top.index,
                removed_top.label.as_deref(),
                removed_top.folder_id.as_deref(),
            ),
            (1, Some("Browser"), None)
        );
        assert_eq!(
            (
                store.restore_item(&removed_top),
                store.restore_item(&removed_top),
            ),
            (true, false)
        );
        assert_eq!(store.entries()[1], sample_undo_store().entries()[1]);
    }

    #[test]
    fn restore_item_with_missing_folder_falls_back_to_top_level_with_label() {
        let mut store = sample_undo_store();
        let orphan = RemovedPin {
            id: "apps.lazygit".to_owned(),
            label: Some("Git".to_owned()),
            folder_id: Some("folder.gone".to_owned()),
            index: 99,
        };
        assert!(store.restore_item(&orphan));
        assert_eq!(
            store.entries().last(),
            Some(&PinEntry::Item {
                id: "apps.lazygit".to_owned(),
                label: Some("Git".to_owned()),
            })
        );
    }

    #[test]
    fn take_and_restore_folder_child_preserves_folder_and_label() {
        let mut store = sample_undo_store();
        let removed_child = store.take_item("apps.neovim").expect("take neovim");
        assert_eq!(
            (
                removed_child.folder_id.as_deref(),
                removed_child.index,
                removed_child.label.as_deref()
            ),
            (Some("folder.work"), 0, Some("Editor"))
        );
        assert!(store.restore_item(&removed_child));
        assert_eq!(store.entries()[2], sample_undo_store().entries()[2]);
    }
}
