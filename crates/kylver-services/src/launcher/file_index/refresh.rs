// SPDX-License-Identifier: MIT

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use super::{
    MAX_INDEX_DEPTH, MIN_REFRESH_INTERVAL, SearchCoverage, SearchExclusions, SharedIndex,
    TraversalBudget,
    shared::{REFRESH_TRAVERSAL, SHARED_INDEXES, lock_registry, unique_roots},
    walk::{WalkSpec, append_index_items, build_index},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RefreshTarget {
    pub(super) roots: Vec<PathBuf>,
    pub(super) hidden: bool,
    pub(super) exclusions: SearchExclusions,
}

impl RefreshTarget {
    pub(super) fn new(roots: Vec<PathBuf>, hidden: bool, exclusions: &SearchExclusions) -> Self {
        Self {
            roots: unique_roots(roots),
            hidden,
            exclusions: exclusions.clone(),
        }
    }

    fn component_listed(
        &self,
        overrides: &ignore::overrides::Override,
        path: &Path,
        name: &OsStr,
    ) -> bool {
        let shown = self.hidden || !is_hidden_name(name);
        shown && !overrides.matched(path, true).is_ignore()
    }

    fn walk_lists_directory(&self, index: &SharedIndex, root: &Path, directory: &Path) -> bool {
        let Ok(relative) = directory.strip_prefix(root) else {
            return false;
        };
        if relative.components().count() >= MAX_INDEX_DEPTH {
            return false;
        }
        let name = directory.file_name().unwrap_or_default();
        if self.exclusions.is_excluded(directory, name, true) {
            return false;
        }
        let overrides = index.walk_overrides(root);
        let mut path = root.to_path_buf();
        relative.components().all(|component| {
            path.push(component);
            self.component_listed(&overrides, &path, component.as_os_str())
        })
    }
}

fn is_hidden_name(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

pub fn refresh_search_indexes_for_directory(directory: &Path) {
    let Some(registry) = SHARED_INDEXES.get() else {
        return;
    };
    let registry = lock_registry(registry);
    for (key, index) in registry.iter() {
        let Some(index) = index.upgrade() else {
            continue;
        };
        let target = &key.target;
        if target
            .roots
            .iter()
            .any(|root| target.walk_lists_directory(&index, root, directory))
        {
            request_refresh(index, target.clone());
        }
    }
}

fn spawn_refresh_worker(index: &Arc<SharedIndex>) -> bool {
    for attempt in 0..2 {
        let worker_index = index.clone();
        match std::thread::Builder::new()
            .name("kylver-search-refresh".into())
            .spawn(move || refresh_index(&worker_index))
        {
            Ok(_) => return true,
            Err(error) => tracing::error!(%error, attempt, "search refresh worker failed to start"),
        }
    }
    false
}

fn abandon_refresh(index: &SharedIndex) {
    let mut refresh = index
        .refresh
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    refresh.running = false;
    let mut state = index
        .state
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.coverage.unreadable = true;
    drop(state);
    index.broadcast_change();
}

pub(super) fn request_refresh(index: Arc<SharedIndex>, target: RefreshTarget) {
    let mut refresh = index
        .refresh
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if refresh.running {
        refresh.rerun = true;
        return;
    }
    index.refresh_requested.fetch_add(1, Ordering::AcqRel);
    refresh.target = target;
    refresh.throttled = true;
    refresh.running = true;
    refresh.rerun = false;
    drop(refresh);
    if !spawn_refresh_worker(&index) {
        abandon_refresh(&index);
    }
}

fn begin_refresh_walk(index: &SharedIndex) -> Option<(usize, RefreshTarget, TraversalBudget)> {
    let mut refresh = index
        .refresh
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if index.is_retired() {
        refresh.running = false;
        return None;
    }
    refresh.last_walk = Some(Instant::now());
    refresh.rerun = false;
    Some((
        index.refresh_requested.load(Ordering::Acquire),
        refresh.target.clone(),
        refresh.budget,
    ))
}

fn adopt_replacement(index: &SharedIndex, replacement: SharedIndex) {
    let fresh = replacement
        .state
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut state = index
        .state
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let revision = state.revision.wrapping_add(1);
    *state = fresh;
    state.revision = revision;
    drop(state);
    index.broadcast_change();
}

fn refresh_index(index: &Arc<SharedIndex>) {
    loop {
        if !wait_out_refresh_interval(index) {
            return;
        }
        // Bound replacement memory/traversal across overlapping scopes, not just per index.
        let traversal = REFRESH_TRAVERSAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some((generation, target, budget)) = begin_refresh_walk(index) else {
            return;
        };
        index.cancel_initial_indexer.store(true, Ordering::Release);
        let replacement = SharedIndex::with_refresh_owner(Arc::downgrade(index), generation);
        build_index(
            &replacement,
            WalkSpec {
                roots: target.roots,
                show_hidden: target.hidden,
                budget,
                exclusions: target.exclusions,
            },
        );
        let rerun = finalize_refresh_walk(index, generation, replacement);
        drop(traversal);
        if !rerun {
            return;
        }
    }
}

fn finalize_refresh_walk(index: &SharedIndex, generation: usize, replacement: SharedIndex) -> bool {
    let mut refresh = index
        .refresh
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if index.is_retired() {
        refresh.running = false;
        return false;
    }
    if index.refresh_requested.load(Ordering::Acquire) != generation {
        return true;
    }
    adopt_replacement(index, replacement);
    if refresh.rerun {
        refresh.throttled = true;
        return true;
    }
    refresh.running = false;
    false
}

fn wait_out_refresh_interval(index: &SharedIndex) -> bool {
    const SLICE: Duration = Duration::from_millis(20);
    loop {
        let wait = {
            let mut refresh = index
                .refresh
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if index.is_retired() {
                refresh.running = false;
                return false;
            }
            refresh
                .last_walk
                .filter(|_| refresh.throttled)
                .map_or(Duration::ZERO, |started| {
                    MIN_REFRESH_INTERVAL.saturating_sub(started.elapsed())
                })
        };
        if wait.is_zero() {
            return true;
        }
        std::thread::sleep(wait.min(SLICE));
    }
}

pub(super) fn start_indexer(
    index: Arc<SharedIndex>,
    target: RefreshTarget,
    budget: TraversalBudget,
) {
    index
        .refresh
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .budget = budget;
    let worker_index = index.clone();
    let worker = std::thread::Builder::new()
        .name("kylver-search-index".into())
        .spawn(move || {
            build_index(
                &worker_index,
                WalkSpec {
                    roots: target.roots,
                    show_hidden: target.hidden,
                    budget,
                    exclusions: target.exclusions,
                },
            );
        });
    if let Err(error) = worker {
        tracing::error!(%error, "search index worker failed to start");
        append_index_items(
            &index,
            &mut Vec::new(),
            false,
            SearchCoverage {
                unreadable: true,
                ..Default::default()
            },
        );
        index.broadcast_change();
    }
}
