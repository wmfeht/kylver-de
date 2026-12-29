// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::{Arc, Weak, mpsc};

use super::{ServiceHub, ServiceHubInner, ServiceSlice};
use crate::launcher::file_index::{IndexOptions, SearchCommand};
use crate::launcher::{FileIndex, Frecency, SearchExclusions, SearchLimits, SharedIndex};

struct FileIndexListener {
    hub_weak: Weak<ServiceHubInner>,
    shared: Arc<SharedIndex>,
    sub_id: usize,
    rx: mpsc::Receiver<SearchCommand>,
    home: PathBuf,
    frecency: Frecency,
}

impl FileIndexListener {
    fn spawn(self) {
        let _listener = std::thread::Builder::new()
            .name("kylver-search-publish".into())
            .spawn(move || {
                while self.rx.recv().is_ok() {
                    while self.rx.try_recv().is_ok() {}
                    let Some(inner) = self.hub_weak.upgrade() else {
                        break;
                    };
                    let next = FileIndex::from_shared(
                        self.shared.clone(),
                        Some(self.home.clone()),
                        self.frecency.clone(),
                    );
                    let done = !next.is_indexing();
                    inner.mutate_slice(ServiceSlice::Launcher, |snap| {
                        if snap.launcher.file_index == next {
                            return false;
                        }
                        Arc::make_mut(&mut snap.launcher).file_index = next;
                        true
                    });
                    if done {
                        break;
                    }
                }
                self.shared.unsubscribe(self.sub_id);
            });
    }
}

impl ServiceHub {
    pub fn spawn_file_index_scan(&self) {
        let Some(home) = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        else {
            return;
        };
        let snap = self.snapshot();
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let frecency = Frecency::from_launcher(
            &home,
            &self.inner.launcher_history.snapshot(),
            &snap.launcher.recent_files,
            now_unix,
        );
        let shared = crate::launcher::file_index::open_shared_index(IndexOptions {
            roots: vec![home.clone()],
            show_hidden: false,
            exclusions: SearchExclusions::default(),
            limits: SearchLimits::default(),
        });
        let (tx, rx) = mpsc::channel();
        let sub_id = shared.subscribe(tx);
        let initial = FileIndex::from_shared(shared.clone(), Some(home.clone()), frecency.clone());
        let already_done = !initial.is_indexing();
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            if snap.launcher.file_index == initial {
                return false;
            }
            Arc::make_mut(&mut snap.launcher).file_index = initial;
            true
        });
        if already_done {
            shared.unsubscribe(sub_id);
            return;
        }
        FileIndexListener {
            hub_weak: Arc::downgrade(&self.inner),
            shared,
            sub_id,
            rx,
            home,
            frecency,
        }
        .spawn();
    }
}
