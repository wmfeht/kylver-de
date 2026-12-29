// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, RwLock, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::Sender,
    },
    time::Instant,
};

use super::{
    SearchCoverage, SearchItem, SearchLimits, TraversalBudget, refresh::RefreshTarget,
    walk::build_root_overrides,
};

pub(crate) enum SearchCommand {
    Query(String, usize),
    IndexChanged,
}

struct IndexLifecycle {
    active_sessions: usize,
    retired: bool,
}

pub(super) struct IndexState {
    pub(super) revision: usize,
    pub(super) items: Vec<SearchItem>,
    pub(super) indexing: bool,
    pub(super) coverage: SearchCoverage,
}

pub(super) struct RefreshState {
    pub(super) running: bool,
    pub(super) target: RefreshTarget,
    pub(super) budget: TraversalBudget,
    pub(super) rerun: bool,
    pub(super) throttled: bool,
    pub(super) last_walk: Option<Instant>,
}

pub struct SharedIndex {
    pub(super) state: RwLock<IndexState>,
    subscribers: Mutex<Vec<(usize, Sender<SearchCommand>)>>,
    next_subscriber: AtomicUsize,
    lifecycle: Mutex<IndexLifecycle>,
    pub(super) cancel_initial_indexer: AtomicBool,
    pub(super) refresh_requested: AtomicUsize,
    pub(super) refresh: Mutex<RefreshState>,
    pub(super) refresh_owner: Option<(Weak<SharedIndex>, usize)>,
    pub(super) walk_overrides: Mutex<HashMap<PathBuf, Arc<ignore::overrides::Override>>>,
}

impl std::fmt::Debug for SharedIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedIndex").finish_non_exhaustive()
    }
}

impl SharedIndex {
    pub(super) fn new() -> Self {
        Self {
            state: RwLock::new(IndexState {
                revision: 0,
                items: Vec::new(),
                indexing: true,
                coverage: SearchCoverage::default(),
            }),
            subscribers: Mutex::new(Vec::new()),
            next_subscriber: AtomicUsize::new(1),
            cancel_initial_indexer: AtomicBool::new(false),
            refresh_requested: AtomicUsize::new(0),
            refresh: Mutex::new(RefreshState {
                running: false,
                target: RefreshTarget::default(),
                budget: TraversalBudget::standard(),
                rerun: false,
                throttled: false,
                last_walk: None,
            }),
            refresh_owner: None,
            walk_overrides: Mutex::new(HashMap::new()),
            lifecycle: Mutex::new(IndexLifecycle {
                active_sessions: 1,
                retired: false,
            }),
        }
    }

    pub(super) fn with_refresh_owner(owner: Weak<Self>, generation: usize) -> Self {
        let mut index = Self::new();
        index.refresh_owner = Some((owner, generation));
        index
    }

    pub(crate) fn subscribe(&self, sender: Sender<SearchCommand>) -> usize {
        let id = self.next_subscriber.fetch_add(1, Ordering::Relaxed);
        self.subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((id, sender));
        id
    }

    pub(crate) fn unsubscribe(&self, id: usize) {
        self.subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(subscriber_id, _)| *subscriber_id != id);
    }

    pub(super) fn broadcast_change(&self) {
        self.subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(_, subscriber)| subscriber.send(SearchCommand::IndexChanged).is_ok());
    }

    pub(super) fn try_acquire(&self) -> bool {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if lifecycle.retired {
            return false;
        }
        lifecycle.active_sessions += 1;
        true
    }

    pub(crate) fn release(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lifecycle.active_sessions = lifecycle.active_sessions.saturating_sub(1);
        if lifecycle.active_sessions == 0 {
            lifecycle.retired = true;
        }
    }

    pub(super) fn indexing_cancelled(&self) -> bool {
        self.cancel_initial_indexer.load(Ordering::Acquire)
            || self.is_retired()
            || self
                .refresh_owner
                .as_ref()
                .is_some_and(|(owner, generation)| {
                    owner.upgrade().is_none_or(|owner| {
                        owner.is_retired()
                            || owner.refresh_requested.load(Ordering::Acquire) != *generation
                    })
                })
    }

    pub(super) fn walk_overrides(&self, root: &Path) -> Arc<ignore::overrides::Override> {
        self.walk_overrides
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(root.to_path_buf())
            .or_insert_with(|| Arc::new(build_root_overrides(root)))
            .clone()
    }

    pub(crate) fn is_retired(&self) -> bool {
        self.lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retired
    }
}

pub(crate) struct SharedIndexLease(Arc<SharedIndex>);

impl SharedIndexLease {
    pub(super) fn adopt(index: Arc<SharedIndex>) -> Self {
        Self(index)
    }

    pub(crate) fn shared(&self) -> &Arc<SharedIndex> {
        &self.0
    }
}

impl Drop for SharedIndexLease {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct IndexKey {
    pub(super) target: RefreshTarget,
    pub(super) limits: SearchLimits,
}

type IndexRegistry = Vec<(IndexKey, Weak<SharedIndex>)>;
pub(super) static SHARED_INDEXES: OnceLock<Mutex<IndexRegistry>> = OnceLock::new();
pub(super) static REFRESH_TRAVERSAL: Mutex<()> = Mutex::new(());

pub(super) fn lock_registry(registry: &Mutex<IndexRegistry>) -> MutexGuard<'_, IndexRegistry> {
    let mut registry = registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry.retain(|(_, index)| index.strong_count() > 0);
    registry
}

pub(super) fn unique_roots(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    roots
        .into_iter()
        .filter(|root| seen.insert(root.clone()))
        .collect()
}
