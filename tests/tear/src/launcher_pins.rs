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
                let _ = app.store.pin(&id);
            }
            PinAction::Unpin(id) => {
                let _ = app.store.unpin(&id);
            }
            PinAction::Toggle(id) => {
                let _ = app.store.toggle(&id);
            }
            PinAction::CreateFolder(name) => {
                let _ = app.store.create_folder(&name);
            }
            PinAction::ToggleFolder(fid) => {
                let _ = app.store.toggle_folder(&fid);
            }
            PinAction::RenameTopLevel { idx, name } => {
                let _ = app.store.rename_target(PinTarget::TopLevel(idx), &name);
            }
            PinAction::RenameChild {
                folder_idx,
                child_idx,
                name,
            } => {
                let _ = app.store.rename_target(
                    PinTarget::FolderChild {
                        folder_idx,
                        child_idx,
                    },
                    &name,
                );
            }
            PinAction::RemoveTopLevel(idx) => {
                // If removing a folder, all its children must remain pinned!
                let folder_children: Option<Vec<String>> = match app.store.entries().get(idx) {
                    Some(PinEntry::Folder { items, .. }) => {
                        Some(items.iter().map(|c| c.id.clone()).collect())
                    }
                    _ => None,
                };
                let _ = app.store.remove_target(PinTarget::TopLevel(idx));
                if let Some(children) = folder_children {
                    for cid in children {
                        if !app.store.is_pinned(&cid) {
                            app.invariant_err = Some((
                                "folder-delete-preserves-children".to_owned(),
                                format!("deleting folder dropped child {cid}"),
                            ));
                        }
                    }
                }
            }
            PinAction::RemoveChild {
                folder_idx,
                child_idx,
            } => {
                let _ = app.store.remove_target(PinTarget::FolderChild {
                    folder_idx,
                    child_idx,
                });
            }
            PinAction::MoveUp(id) => {
                let _ = app.store.move_up(&id);
            }
            PinAction::MoveDown(id) => {
                let _ = app.store.move_down(&id);
            }
            PinAction::MoveTopUp(idx) => {
                let _ = app.store.move_target_up(PinTarget::TopLevel(idx));
            }
            PinAction::MoveTopDown(idx) => {
                let _ = app.store.move_target_down(PinTarget::TopLevel(idx));
            }
            PinAction::MoveChildUp {
                folder_idx,
                child_idx,
            } => {
                let before: BTreeSet<String> = app.store.ids().into_iter().collect();
                let _ = app.store.move_target_up(PinTarget::FolderChild {
                    folder_idx,
                    child_idx,
                });
                let after: BTreeSet<String> = app.store.ids().into_iter().collect();
                if before != after {
                    app.invariant_err = Some((
                        "move-preserves-items".to_owned(),
                        format!("move_target_up changed items: {before:?} -> {after:?}"),
                    ));
                }
            }
            PinAction::MoveChildDown {
                folder_idx,
                child_idx,
            } => {
                let before: BTreeSet<String> = app.store.ids().into_iter().collect();
                let _ = app.store.move_target_down(PinTarget::FolderChild {
                    folder_idx,
                    child_idx,
                });
                let after: BTreeSet<String> = app.store.ids().into_iter().collect();
                if before != after {
                    app.invariant_err = Some((
                        "move-preserves-items".to_owned(),
                        format!("move_target_down changed items: {before:?} -> {after:?}"),
                    ));
                }
            }
            PinAction::FileTopIntoFolder { idx, folder_id } => {
                let before: BTreeSet<String> = app.store.ids().into_iter().collect();
                let _ = app
                    .store
                    .file_into_folder(PinTarget::TopLevel(idx), &folder_id);
                let after: BTreeSet<String> = app.store.ids().into_iter().collect();
                if before != after {
                    app.invariant_err = Some((
                        "file-preserves-items".to_owned(),
                        format!("file_into_folder changed items: {before:?} -> {after:?}"),
                    ));
                }
            }
            PinAction::FileChildIntoFolder {
                folder_idx,
                child_idx,
                folder_id,
            } => {
                let before: BTreeSet<String> = app.store.ids().into_iter().collect();
                let _ = app.store.file_into_folder(
                    PinTarget::FolderChild {
                        folder_idx,
                        child_idx,
                    },
                    &folder_id,
                );
                let after: BTreeSet<String> = app.store.ids().into_iter().collect();
                if before != after {
                    app.invariant_err = Some((
                        "file-preserves-items".to_owned(),
                        format!("file_into_folder(child) changed items: {before:?} -> {after:?}"),
                    ));
                }
            }
            PinAction::SaveAndReloadCheck => {
                if let Err(e) = app.store.save(&app.path) {
                    return Err(Failure::assert("save-pins", format!("save failed: {e}")));
                }
                match PinStore::load(&app.path) {
                    Ok(reloaded) => {
                        if reloaded.entries() != app.store.entries() {
                            app.invariant_err = Some((
                                "save-load-roundtrip".to_owned(),
                                format!(
                                    "entries mismatch after save/load:\n before={:?}\n after={:?}",
                                    app.store.entries(),
                                    reloaded.entries()
                                ),
                            ));
                        }
                    }
                    Err(e) => {
                        app.invariant_err = Some((
                            "save-load-parse".to_owned(),
                            format!("load failed after save: {e}"),
                        ));
                    }
                }
            }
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

    fn state(&self) -> () {}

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
                    for fid in &folder_ids {
                        out.push(Choice::exact(PinAction::FileChildIntoFolder {
                            folder_idx: idx,
                            child_idx,
                            folder_id: fid.clone(),
                        }));
                    }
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
                PinEntry::Item { id, .. } => {
                    if id.trim().is_empty() || id == "root" {
                        return Err(Failure::assert(
                            "valid-item-id",
                            format!("invalid top-level item id {id:?}"),
                        ));
                    }
                    if !seen_items.insert(id.clone()) {
                        return Err(Failure::assert(
                            "unique-item-ids",
                            format!("duplicate item id {id:?}"),
                        ));
                    }
                }
                PinEntry::Folder {
                    id, name, items, ..
                } => {
                    if id.trim().is_empty() || name.trim().is_empty() {
                        return Err(Failure::assert(
                            "valid-folder",
                            format!("invalid folder id={id:?} name={name:?}"),
                        ));
                    }
                    if !seen_folders.insert(id.clone()) {
                        return Err(Failure::assert(
                            "unique-folder-ids",
                            format!("duplicate folder id {id:?}"),
                        ));
                    }
                    for child in items {
                        if child.id.trim().is_empty() || child.id == "root" {
                            return Err(Failure::assert(
                                "valid-child-id",
                                format!("invalid child id {:?}", child.id),
                            ));
                        }
                        if !seen_items.insert(child.id.clone()) {
                            return Err(Failure::assert(
                                "unique-item-ids",
                                format!("duplicate item id {:?} in folder {id}", child.id),
                            ));
                        }
                    }
                }
            }
        }

        for id in &seen_items {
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
}
