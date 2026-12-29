// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use kylver_shell_core::{ShellAction, ShellDispatcher};

use crate::luau_renderer::{CachedPixels, decode_image_file};
use crate::picker_common::sanitize_local_image_path;

const MAX_CACHE_ENTRIES: usize = 96;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PreviewKey {
    path: String,
    max_px: u32,
}

#[derive(Clone)]
pub(super) enum PreviewStatus {
    Ready(CachedPixels),
    Pending,
    Failed,
}

#[derive(Default)]
struct CacheInner {
    entries: HashMap<PreviewKey, Option<CachedPixels>>,
    order: VecDeque<PreviewKey>,
    pending: HashSet<PreviewKey>,
    queue: VecDeque<(u64, PreviewKey)>,
    worker_running: bool,
    generation: u64,
}

impl CacheInner {
    fn touch(&mut self, key: &PreviewKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            let _ = self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn insert(&mut self, key: PreviewKey, value: Option<CachedPixels>) {
        if self.entries.contains_key(&key) {
            self.touch(&key);
            self.entries.insert(key, value);
            return;
        }
        self.entries.insert(key.clone(), value);
        self.order.push_back(key);
        while self.entries.len() > MAX_CACHE_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct PreviewCache {
    inner: Arc<Mutex<CacheInner>>,
}

impl PreviewCache {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn clear(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.generation = inner.generation.wrapping_add(1);
        inner.entries.clear();
        inner.order.clear();
        inner.pending.clear();
        inner.queue.clear();
    }

    #[cfg(test)]
    pub(crate) fn entry_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    #[cfg(test)]
    pub(crate) fn seed_failed_for_test(&self, path: &str, max_px: u32) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.insert(
            PreviewKey {
                path: path.to_owned(),
                max_px,
            },
            None,
        );
    }

    pub(super) fn get_or_request(
        &self,
        raw_path: &str,
        max_px: u32,
        dispatcher: &ShellDispatcher,
    ) -> PreviewStatus {
        let Some(safe_path) = sanitize_local_image_path(Some(raw_path)) else {
            return PreviewStatus::Failed;
        };
        let key = PreviewKey {
            path: safe_path.to_owned(),
            max_px: max_px.clamp(16, 1024),
        };
        let should_spawn = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = inner.entries.get(&key).cloned() {
                inner.touch(&key);
                return cached.map_or(PreviewStatus::Failed, PreviewStatus::Ready);
            }
            if !inner.pending.contains(&key) {
                let generation = inner.generation;
                inner.pending.insert(key.clone());
                inner.queue.push_back((generation, key));
            }
            if inner.worker_running {
                false
            } else {
                inner.worker_running = true;
                true
            }
        };
        if should_spawn {
            spawn_worker(Arc::clone(&self.inner), dispatcher.clone());
        }
        PreviewStatus::Pending
    }

    #[cfg(test)]
    pub(super) fn wait_for_idle(&self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let busy = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .worker_running;
            if !busy {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

fn spawn_worker(inner: Arc<Mutex<CacheInner>>, dispatcher: ShellDispatcher) {
    let inner_for_err = Arc::clone(&inner);
    let spawned = std::thread::Builder::new()
        .name("kylver-clip-thumb".to_owned())
        .spawn(move || run_worker(inner, dispatcher));
    if let Err(err) = spawned {
        tracing::warn!(error = %err, "failed to spawn clipboard preview decoder thread");
        let mut guard = inner_for_err
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.worker_running = false;
        guard.pending.clear();
        guard.queue.clear();
    }
}

fn run_worker(inner: Arc<Mutex<CacheInner>>, dispatcher: ShellDispatcher) {
    loop {
        let next = {
            let mut guard = inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.queue.pop_front() {
                Some(job) => job,
                None => {
                    guard.worker_running = false;
                    return;
                }
            }
        };
        let (job_gen, key) = next;
        let decoded = decode_image_file(Path::new(&key.path), (key.max_px, key.max_px));
        let mut notify = false;
        {
            let mut guard = inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.generation == job_gen {
                guard.pending.remove(&key);
                guard.insert(key, decoded);
                notify = true;
            }
        }
        if notify {
            dispatcher.dispatch(ShellAction::RequestRedraw);
        }
    }
}
