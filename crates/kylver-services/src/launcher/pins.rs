//! Persistent launcher pins (`~/.config/kylver/pins.toml`) supporting flat items, collapsible
//! folders, atomic saves, and fallback default seeding.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::{kylver_config_dir, write_file_atomic};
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
        let mut seen_items = HashSet::new();
        let mut seen_folders = HashSet::new();
        let mut cleaned = Vec::with_capacity(entries.len());

        for entry in entries {
            match entry {
                PinEntry::Item { id, label } => {
                    let trimmed = id.trim();
                    if trimmed.is_empty() || trimmed == "root" {
                        continue;
                    }
                    if seen_items.insert(trimmed.to_owned()) {
                        cleaned.push(PinEntry::Item {
                            id: trimmed.to_owned(),
                            label: normalize_optional_label(label),
                        });
                    }
                }
                PinEntry::Folder {
                    id,
                    name,
                    expanded,
                    items,
                } => {
                    let name = name.trim().to_owned();
                    let name = if name.is_empty() {
                        "Folder".to_owned()
                    } else {
                        name
                    };
                    let mut folder_id = if id.trim().is_empty() {
                        format!("folder.{}", slugify(&name))
                    } else {
                        id.trim().to_owned()
                    };
                    while !seen_folders.insert(folder_id.clone()) {
                        folder_id.push('-');
                    }
                    let mut deduped_children = Vec::with_capacity(items.len());
                    for child in items {
                        let trimmed = child.id.trim();
                        if trimmed.is_empty() || trimmed == "root" {
                            continue;
                        }
                        if seen_items.insert(trimmed.to_owned()) {
                            deduped_children.push(PinnedChild {
                                id: trimmed.to_owned(),
                                label: normalize_optional_label(child.label),
                            });
                        }
                    }
                    cleaned.push(PinEntry::Folder {
                        id: folder_id,
                        name,
                        expanded,
                        items: deduped_children,
                    });
                }
            }
        }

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
        if trimmed.is_empty() || trimmed == "root" || self.is_pinned(trimmed) {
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
        let Some(target) = self.find_item(id) else {
            return false;
        };
        self.remove_target(target)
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
                Some(PinEntry::Item { label, .. }) => {
                    let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                    if *label == next {
                        return false;
                    }
                    *label = next;
                    true
                }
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
                let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                if child.label == next {
                    return false;
                }
                child.label = next;
                true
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
        let Some(mut dest_folder_idx) = self.find_folder(folder_id) else {
            return false;
        };
        let child = match source {
            PinTarget::TopLevel(idx) => {
                if idx >= self.entries.len() || idx == dest_folder_idx {
                    return false;
                }
                if matches!(self.entries[idx], PinEntry::Folder { .. }) {
                    return false;
                }
                let PinEntry::Item { id, label } = self.entries.remove(idx) else {
                    return false;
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
                    return false;
                }
                let Some(PinEntry::Folder { items, .. }) = self.entries.get_mut(folder_idx) else {
                    return false;
                };
                if child_idx >= items.len() {
                    return false;
                }
                items.remove(child_idx)
            }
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

    /// Seeds sensible starter pins from installed [`DesktopApp`] entries when no `pins.toml`
    /// exists yet on disk so the pinned section is immediately populated.
    pub fn seed_defaults_from_apps(&mut self, apps: &[DesktopApp]) -> bool {
        if self.loaded_from_disk || !self.entries.is_empty() || apps.is_empty() {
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
        if self.loaded_from_disk || !self.entries.is_empty() {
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
        let mut pick_first = |patterns: &[&str]| -> Option<String> {
            for pat in patterns {
                if let Some((id, _)) = candidates
                    .iter()
                    .find(|(id, hay)| !used.contains(*id) && hay.contains(pat))
                {
                    used.insert((*id).to_owned());
                    return Some((*id).to_owned());
                }
            }
            None
        };

        let starter_groups: &[&[&str]] = &[
            &["foot", "ghostty", "alacritty", "kitty", "terminal"],
            &["firefox", "chromium", "brave", "zen", "browser"],
            &["neovim", "nvim", "zed", "code", "helix", "emacs"],
            &["nautilus", "dolphin", "thunar", "files", "yazi"],
            &["btop", "htop", "monitor"],
        ];

        for group in starter_groups {
            if let Some(id) = pick_first(group) {
                self.entries.push(PinEntry::Item { id, label: None });
            }
        }

        // If none of the well-known starter patterns matched, pin up to the first 4 apps.
        if self.entries.is_empty() {
            for (id, _) in candidates.iter().take(4) {
                self.entries.push(PinEntry::Item {
                    id: (*id).to_owned(),
                    label: None,
                });
            }
        }

        !self.entries.is_empty()
    }
}

fn normalize_optional_label(label: Option<String>) -> Option<String> {
    label.and_then(|raw| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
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
}
