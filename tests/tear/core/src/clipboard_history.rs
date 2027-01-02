// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs;

use kylver_services::clipboard_history::{
    ClipboardEntry, ClipboardEntryType, ClipboardHistoryPaths, ClipboardHistoryService,
    PASSWORD_MANAGER_HINT_MIME,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World, parallel_round};
use tempfile::TempDir;

const MAX_ENTRIES: usize = 4;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ClipAction {
    RecordText {
        text: String,
        sensitive: bool,
    },
    RecordImage {
        tag: u8,
        mime: String,
        sensitive: bool,
    },
    Delete(String),
    Clear,
}

pub struct ClipApp {
    pub _tmp: TempDir,
    pub paths: ClipboardHistoryPaths,
    pub svc: ClipboardHistoryService,
}

#[derive(Clone, Debug, Serialize)]
pub struct ClipSnap {
    pub ids: Vec<String>,
    pub disk_image_count: usize,
}

pub struct ClipHost;

impl Host for ClipHost {
    type App = ClipApp;
    type Action = ClipAction;
    type Reply = ();
    type Snap = ClipSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<ClipApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let paths = ClipboardHistoryPaths::from_root(tmp.path().to_path_buf());
        let svc = ClipboardHistoryService::offline(paths.clone(), MAX_ENTRIES);
        Ok(ClipApp {
            _tmp: tmp,
            paths,
            svc,
        })
    }

    fn act(&self, app: &mut ClipApp, action: ClipAction, _ctx: &HostCtx) -> Result<(), Failure> {
        apply_clip_action(app, action)
    }

    fn round(
        &self,
        app: &mut ClipApp,
        actions: Vec<ClipAction>,
        _ctx: &HostCtx,
    ) -> Result<Vec<()>, Failure> {
        parallel_round(app, actions, apply_clip_action)
    }

    fn observe(&self, app: &ClipApp, _ctx: &HostCtx) -> Option<ClipSnap> {
        let ids: Vec<String> = app.svc.list().into_iter().map(|e| e.id).collect();
        let disk_image_count = fs::read_dir(&app.paths.image_dir)
            .map(|rd| rd.flatten().count())
            .unwrap_or(0);
        Some(ClipSnap {
            ids,
            disk_image_count,
        })
    }
}

fn apply_clip_action(app: &ClipApp, action: ClipAction) -> Result<(), Failure> {
    match action {
        ClipAction::RecordText { text, sensitive } => {
            let mimes: Vec<&str> = if sensitive {
                vec!["text/plain", PASSWORD_MANAGER_HINT_MIME]
            } else {
                vec!["text/plain"]
            };
            let res = app.svc.record_text(&text, &mimes).map_err(|e| {
                Failure::assert("record-text-err", format!("record_text failed: {e}"))
            })?;
            if sensitive && res.is_some() {
                return Err(Failure::assert(
                    "sensitive-text-redacted",
                    "sensitive text was recorded despite x-kde-passwordManagerHint",
                ));
            }
        }
        ClipAction::RecordImage {
            tag,
            mime,
            sensitive,
        } => {
            let mimes: Vec<&str> = if sensitive {
                vec![&mime, PASSWORD_MANAGER_HINT_MIME]
            } else {
                vec![&mime]
            };
            let bytes = vec![tag; 16];
            let res = app.svc.record_image(&mime, &bytes, &mimes).map_err(|e| {
                Failure::assert("record-image-err", format!("record_image failed: {e}"))
            })?;
            if sensitive && res.is_some() {
                return Err(Failure::assert(
                    "sensitive-image-redacted",
                    "sensitive image was recorded despite x-kde-passwordManagerHint",
                ));
            }
        }
        ClipAction::Delete(id) => {
            let _ = app
                .svc
                .delete_entry(&id)
                .map_err(|e| Failure::assert("delete-err", format!("delete_entry failed: {e}")))?;
        }
        ClipAction::Clear => {
            app.svc
                .clear()
                .map_err(|e| Failure::assert("clear-err", format!("clear failed: {e}")))?;
        }
    }
    Ok(())
}

pub struct ClipboardHistoryTest;

impl Test for ClipboardHistoryTest {
    type State = ();
    type Action = ClipAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "clipboard-history".to_owned(),
            description: Some(
                "ClipboardHistoryService concurrency, dedup, cap, redaction, and image cleanup"
                    .to_owned(),
            ),
            max_steps: Some(20),
            bug: None,
            services: None,
            hosts: vec!["clip".to_owned()],
            concurrency: Some(2),
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("clip", ClipHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<ClipAction>> {
        let app = w.app::<ClipApp>("clip");
        let list = app.svc.list();

        let mut out = vec![
            Choice::exact(ClipAction::RecordText {
                text: "alpha".to_owned(),
                sensitive: false,
            })
            .weight(2),
            Choice::exact(ClipAction::RecordText {
                text: "beta".to_owned(),
                sensitive: false,
            })
            .weight(2),
            Choice::exact(ClipAction::RecordText {
                text: "gamma".to_owned(),
                sensitive: false,
            }),
            Choice::exact(ClipAction::RecordText {
                text: "secret-pw".to_owned(),
                sensitive: true,
            }),
            Choice::exact(ClipAction::RecordImage {
                tag: 1,
                mime: "image/png".to_owned(),
                sensitive: false,
            })
            .weight(2),
            Choice::exact(ClipAction::RecordImage {
                tag: 2,
                mime: "image/png".to_owned(),
                sensitive: false,
            })
            .weight(2),
            Choice::exact(ClipAction::RecordImage {
                tag: 3,
                mime: "image/jpeg".to_owned(),
                sensitive: false,
            }),
            Choice::exact(ClipAction::RecordImage {
                tag: 4,
                mime: "image/png".to_owned(),
                sensitive: true,
            }),
            Choice::exact(ClipAction::Clear),
        ];

        for entry in list.iter().take(3) {
            out.push(Choice::exact(ClipAction::Delete(entry.id.clone())));
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: ClipAction) -> Result<(), Failure> {
        w.send("clip", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<ClipApp>("clip");
        let list = app.svc.list();

        app.check_reload(&list)?;
        let referenced_images = check_entries(&list)?;
        app.check_orphans(&referenced_images)
    }
}

impl ClipApp {
    fn check_reload(&self, list: &[ClipboardEntry]) -> Result<(), Failure> {
        let reloaded = ClipboardHistoryService::offline(self.paths.clone(), MAX_ENTRIES);
        let after = reloaded.list();
        let before_keys: Vec<_> = list
            .iter()
            .map(|e| (&e.id, e.entry_type, &e.text, &e.path))
            .collect();
        let after_keys: Vec<_> = after
            .iter()
            .map(|e| (&e.id, e.entry_type, &e.text, &e.path))
            .collect();
        if before_keys != after_keys {
            return Err(Failure::assert(
                "disk-reload-matches",
                format!(
                    "disk reload diverged at quiet:\n mem={before_keys:?}\n disk={after_keys:?}"
                ),
            ));
        }

        Ok(())
    }

    fn check_orphans(&self, referenced_images: &BTreeSet<String>) -> Result<(), Failure> {
        let Ok(rd) = fs::read_dir(&self.paths.image_dir) else {
            return Ok(());
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if let Some(name) = p.file_name().and_then(|n| n.to_str())
                && name.starts_with('.')
            {
                continue;
            }
            let p_str = p.to_string_lossy().into_owned();
            if !referenced_images.contains(&p_str) {
                return Err(Failure::assert(
                    "no-orphaned-image-blobs",
                    format!("orphaned image file on disk: {p_str}"),
                ));
            }
        }
        Ok(())
    }
}

fn check_entries(list: &[ClipboardEntry]) -> Result<BTreeSet<String>, Failure> {
    if list.len() > MAX_ENTRIES {
        return Err(Failure::assert(
            "cap-bound",
            format!("entries len {} > max {}", list.len(), MAX_ENTRIES),
        ));
    }

    let mut seen = BTreeSet::new();
    let mut referenced_images = BTreeSet::new();
    for entry in list {
        if !seen.insert(entry.dedup_key()) {
            return Err(Failure::assert(
                "unique-dedup-keys",
                format!("duplicate entry key {:?}", entry.dedup_key()),
            ));
        }
        if entry.text.as_deref() == Some("secret-pw") {
            return Err(Failure::assert(
                "no-sensitive-leak",
                "sensitive password found in clipboard history",
            ));
        }
        check_image(entry, &mut referenced_images)?;
    }
    Ok(referenced_images)
}

fn check_image(
    entry: &ClipboardEntry,
    referenced_images: &mut BTreeSet<String>,
) -> Result<(), Failure> {
    if entry.entry_type == ClipboardEntryType::Image
        && let Some(p) = &entry.path
    {
        referenced_images.insert(p.clone());
        if !std::path::Path::new(p).is_file() {
            return Err(Failure::assert(
                "image-blob-exists",
                format!("history references missing image file {p}"),
            ));
        }
    }
    Ok(())
}
