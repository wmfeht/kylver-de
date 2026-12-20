// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::path::PathBuf;

use kylver_services::launcher::{PinEntry, PinStore, PinTarget};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PinAction {
    Pin(String),
    Unpin(String),
    Toggle(String),
    CreateFolder(String),
    ToggleFolder(String),
    RenameTopLevel {
        idx: usize,
        name: String,
    },
    RenameChild {
        folder_idx: usize,
        child_idx: usize,
        name: String,
    },
    RemoveTopLevel(usize),
    RemoveChild {
        folder_idx: usize,
        child_idx: usize,
    },
    MoveUp(String),
    MoveDown(String),
    MoveTopUp(usize),
    MoveTopDown(usize),
    MoveChildUp {
        folder_idx: usize,
        child_idx: usize,
    },
    MoveChildDown {
        folder_idx: usize,
        child_idx: usize,
    },
    FileTopIntoFolder {
        idx: usize,
        folder_id: String,
    },
    FileChildIntoFolder {
        folder_idx: usize,
        child_idx: usize,
        folder_id: String,
    },
    SaveAndReloadCheck,
}

pub struct PinApp {
    pub _tmp: TempDir,
    pub path: PathBuf,
    pub store: PinStore,
    pub invariant_err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PinSnap {
    pub entry_count: usize,
    pub ids: Vec<String>,
}

pub struct PinHost;

fn child(folder_idx: usize, child_idx: usize) -> PinTarget {
    PinTarget::FolderChild {
        folder_idx,
        child_idx,
    }
}

impl PinApp {
    fn move_child_up(&mut self, target: PinTarget) {
        self.preserving_items("move-preserves-items", "move_target_up", |store| {
            let _ = store.move_target_up(target);
        });
    }

    fn move_child_down(&mut self, target: PinTarget) {
        self.preserving_items("move-preserves-items", "move_target_down", |store| {
            let _ = store.move_target_down(target);
        });
    }

    fn file(&mut self, target: PinTarget, folder_id: &str) {
        let operation = match target {
            PinTarget::TopLevel(_) => "file_into_folder",
            PinTarget::FolderChild { .. } => "file_into_folder(child)",
        };
        self.preserving_items("file-preserves-items", operation, |store| {
            let _ = store.file_into_folder(target, folder_id);
        });
    }

    fn remove_top(&mut self, idx: usize) {
        // If removing a folder, all its children must remain pinned!
        let folder_children: Option<Vec<String>> = match self.store.entries().get(idx) {
            Some(PinEntry::Folder { items, .. }) => {
                Some(items.iter().map(|c| c.id.clone()).collect())
            }
            _ => None,
        };
        let _ = self.store.remove_target(PinTarget::TopLevel(idx));
        let Some(children) = folder_children else {
            return;
        };
        for cid in children {
            if !self.store.is_pinned(&cid) {
                self.invariant_err = Some((
                    "folder-delete-preserves-children".to_owned(),
                    format!("deleting folder dropped child {cid}"),
                ));
            }
        }
    }

    fn preserving_items(
        &mut self,
        invariant: &str,
        operation: &str,
        apply: impl FnOnce(&mut PinStore),
    ) {
        let before: BTreeSet<_> = self.store.ids().into_iter().collect();
        apply(&mut self.store);
        let after: BTreeSet<_> = self.store.ids().into_iter().collect();
        if before != after {
            self.invariant_err = Some((
                invariant.to_owned(),
                format!("{operation} changed items: {before:?} -> {after:?}"),
            ));
        }
    }

    fn save_and_reload(&mut self) -> Result<(), Failure> {
        if let Err(e) = self.store.save(&self.path) {
            return Err(Failure::assert("save-pins", format!("save failed: {e}")));
        }
        match PinStore::load(&self.path) {
            Ok(reloaded) => {
                if reloaded.entries() != self.store.entries() {
                    self.invariant_err = Some((
                        "save-load-roundtrip".to_owned(),
                        format!(
                            "entries mismatch after save/load:\n before={:?}\n after={:?}",
                            self.store.entries(),
                            reloaded.entries()
                        ),
                    ));
                }
            }
            Err(e) => {
                self.invariant_err = Some((
                    "save-load-parse".to_owned(),
                    format!("load failed after save: {e}"),
                ));
            }
        }
        Ok(())
    }
}

impl Host for PinHost {
    type App = PinApp;
    type Action = PinAction;
    type Reply = ();
    type Snap = PinSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<PinApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let path = tmp.path().join("pins.toml");
        Ok(PinApp {
            _tmp: tmp,
            path,
            store: PinStore::default(),
            invariant_err: None,
        })
    }

    fn act(&self, app: &mut PinApp, action: PinAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.invariant_err = None;
        match action {
            PinAction::Pin(id) => {
                app.store.pin(&id);
            }
            PinAction::Unpin(id) => {
                app.store.unpin(&id);
            }
            PinAction::Toggle(id) => {
                app.store.toggle(&id);
            }
            PinAction::CreateFolder(name) => {
                app.store.create_folder(&name);
            }
            PinAction::ToggleFolder(fid) => {
                app.store.toggle_folder(&fid);
            }
            PinAction::RenameTopLevel { idx, name } => {
                let _ = app.store.rename_target(PinTarget::TopLevel(idx), &name);
            }
            PinAction::RenameChild {
                folder_idx,
                child_idx,
                name,
            } => {
                let _ = app.store.rename_target(child(folder_idx, child_idx), &name);
            }
            PinAction::RemoveTopLevel(idx) => app.remove_top(idx),
            PinAction::RemoveChild {
                folder_idx,
                child_idx,
            } => {
                let _ = app.store.remove_target(child(folder_idx, child_idx));
            }
            PinAction::MoveUp(id) => {
                app.store.move_up(&id);
            }
            PinAction::MoveDown(id) => {
                app.store.move_down(&id);
            }
            PinAction::MoveTopUp(idx) => {
                app.store.move_target_up(PinTarget::TopLevel(idx));
            }
            PinAction::MoveTopDown(idx) => {
                app.store.move_target_down(PinTarget::TopLevel(idx));
            }
            PinAction::MoveChildUp {
                folder_idx,
                child_idx,
            } => app.move_child_up(child(folder_idx, child_idx)),
            PinAction::MoveChildDown {
                folder_idx,
                child_idx,
            } => app.move_child_down(child(folder_idx, child_idx)),
            PinAction::FileTopIntoFolder { idx, folder_id } => {
                app.file(PinTarget::TopLevel(idx), &folder_id)
            }
            PinAction::FileChildIntoFolder {
                folder_idx,
                child_idx,
                folder_id,
            } => app.file(child(folder_idx, child_idx), &folder_id),
            PinAction::SaveAndReloadCheck => app.save_and_reload()?,
        }
        Ok(())
    }

    fn observe(&self, app: &PinApp, _ctx: &HostCtx) -> Option<PinSnap> {
        Some(PinSnap {
            entry_count: app.store.entries().len(),
            ids: app.store.ids(),
        })
    }
}

pub struct LauncherPinsTest;

fn child_choices(
    out: &mut Vec<Choice<PinAction>>,
    idx: usize,
    child_idx: usize,
    folder_ids: &[String],
) {
    out.push(Choice::exact(PinAction::RemoveChild {
        folder_idx: idx,
        child_idx,
    }));
    out.push(Choice::exact(PinAction::MoveChildUp {
        folder_idx: idx,
        child_idx,
    }));
    out.push(Choice::exact(PinAction::MoveChildDown {
        folder_idx: idx,
        child_idx,
    }));
    out.push(Choice::exact(PinAction::RenameChild {
        folder_idx: idx,
        child_idx,
        name: "ChildAlias".to_owned(),
    }));
    for fid in folder_ids {
        out.push(Choice::exact(PinAction::FileChildIntoFolder {
            folder_idx: idx,
            child_idx,
            folder_id: fid.clone(),
        }));
    }
}

fn check_item(
    id: &str,
    folder: Option<&str>,
    seen_items: &mut BTreeSet<String>,
) -> Result<(), Failure> {
    if id.trim().is_empty() || id == "root" {
        return Err(match folder {
            Some(_) => Failure::assert("valid-child-id", format!("invalid child id {id:?}")),
            None => Failure::assert("valid-item-id", format!("invalid top-level item id {id:?}")),
        });
    }
    if seen_items.insert(id.to_owned()) {
        return Ok(());
    }
    let message = match folder {
        Some(folder) => format!("duplicate item id {id:?} in folder {folder}"),
        None => format!("duplicate item id {id:?}"),
    };
    Err(Failure::assert("unique-item-ids", message))
}

fn check_folder(id: &str, name: &str, seen_folders: &mut BTreeSet<String>) -> Result<(), Failure> {
    if id.trim().is_empty() || name.trim().is_empty() {
        return Err(Failure::assert(
            "valid-folder",
            format!("invalid folder id={id:?} name={name:?}"),
        ));
    }
    if !seen_folders.insert(id.to_owned()) {
        return Err(Failure::assert(
            "unique-folder-ids",
            format!("duplicate folder id {id:?}"),
        ));
    }
    Ok(())
}

fn check_lookup(s: &PinStore, seen_items: &BTreeSet<String>) -> Result<(), Failure> {
    for id in seen_items {
        if !s.is_pinned(id) || s.find_item(id).is_none() {
            return Err(Failure::assert(
                "find-item-agrees",
                format!("item {id:?} in entries but find_item/is_pinned disagrees"),
            ));
        }
    }
    if s.ids().len() != seen_items.len() {
        return Err(Failure::assert(
            "ids-len-matches",
            format!("ids() len {} != unique {}", s.ids().len(), seen_items.len()),
        ));
    }

    Ok(())
}

impl Test for LauncherPinsTest {
    type State = ();
    type Action = PinAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "launcher-pins".to_owned(),
            description: Some(
                "PinStore folders, reordering, filing, and TOML persistence".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["pins".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("pins", PinHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<PinAction>> {
        let store = &w.app::<PinApp>("pins").store;
        let entries = store.entries();

        let mut out = vec![
            Choice::exact(PinAction::Pin("apps.foot".to_owned())).weight(2),
            Choice::exact(PinAction::Pin("apps.firefox".to_owned())).weight(2),
            Choice::exact(PinAction::Pin("apps.code".to_owned())).weight(2),
            Choice::exact(PinAction::Pin("root".to_owned())),
            Choice::exact(PinAction::Pin("  ".to_owned())),
            Choice::exact(PinAction::Unpin("apps.foot".to_owned())),
            Choice::exact(PinAction::Toggle("apps.firefox".to_owned())),
            Choice::exact(PinAction::CreateFolder("Dev".to_owned())).weight(2),
            Choice::exact(PinAction::CreateFolder("".to_owned())),
            Choice::exact(PinAction::CreateFolder("!!!".to_owned())),
            Choice::exact(PinAction::MoveUp("apps.foot".to_owned())),
            Choice::exact(PinAction::MoveDown("apps.foot".to_owned())),
            Choice::exact(PinAction::SaveAndReloadCheck).weight(2),
        ];

        let folder_ids: Vec<String> = entries
            .iter()
            .filter_map(|e| match e {
                PinEntry::Folder { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();

        for fid in &folder_ids {
            out.push(Choice::exact(PinAction::ToggleFolder(fid.clone())));
        }

        for (idx, entry) in entries.iter().enumerate() {
            out.push(Choice::exact(PinAction::RemoveTopLevel(idx)));
            out.push(Choice::exact(PinAction::MoveTopUp(idx)));
            out.push(Choice::exact(PinAction::MoveTopDown(idx)));
            out.push(Choice::exact(PinAction::RenameTopLevel {
                idx,
                name: "Alias".to_owned(),
            }));
            out.push(Choice::exact(PinAction::RenameTopLevel {
                idx,
                name: "".to_owned(),
            }));
            for fid in &folder_ids {
                out.push(Choice::exact(PinAction::FileTopIntoFolder {
                    idx,
                    folder_id: fid.clone(),
                }));
            }
            if let PinEntry::Folder { items, .. } = entry {
                for child_idx in 0..items.len() {
                    child_choices(&mut out, idx, child_idx, &folder_ids);
                }
            }
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: PinAction) -> Result<(), Failure> {
        w.send("pins", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<PinApp>("pins");
        if let Some((ref name, ref msg)) = app.invariant_err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }

        let s = &app.store;
        let mut seen_items = BTreeSet::new();
        let mut seen_folders = BTreeSet::new();
        for entry in s.entries() {
            match entry {
                PinEntry::Item { id, .. } => check_item(id, None, &mut seen_items)?,
                PinEntry::Folder {
                    id, name, items, ..
                } => {
                    check_folder(id, name, &mut seen_folders)?;
                    for child in items {
                        check_item(&child.id, Some(id), &mut seen_items)?;
                    }
                }
            }
        }

        check_lookup(s, &seen_items)
    }
}
