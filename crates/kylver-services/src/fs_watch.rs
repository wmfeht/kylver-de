// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::ServiceError;

pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchTarget {
    pub path: PathBuf,
    pub is_dir: bool,
    watch_children: bool,
}

impl WatchTarget {
    #[must_use]
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            is_dir: false,
            watch_children: false,
        }
    }

    #[must_use]
    pub fn dir(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            is_dir: true,
            watch_children: false,
        }
    }

    #[must_use]
    pub fn plugin_dir(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            is_dir: true,
            watch_children: true,
        }
    }

    #[must_use]
    pub fn watch_dir(&self) -> Option<PathBuf> {
        let preferred = if self.is_dir {
            self.path.as_path()
        } else {
            self.path.parent()?
        };
        nearest_existing_dir(preferred)
    }

    #[must_use]
    pub fn matches_path(&self, event_path: &Path) -> bool {
        if event_path == self.path {
            return true;
        }
        if self.is_dir {
            if event_path.starts_with(&self.path) {
                return true;
            }
            if self.path.starts_with(event_path) {
                return true;
            }
        } else if self.path.starts_with(event_path) {
            return true;
        }
        false
    }
}

struct DispatchEntry {
    targets: Vec<WatchTarget>,
    tx: mpsc::UnboundedSender<Vec<PathBuf>>,
}

struct DirWatchEntry {
    ref_count: usize,
    identity: (u64, u64),
}

struct WatchState {
    watcher: RecommendedWatcher,
    dir_watches: HashMap<PathBuf, DirWatchEntry>,
    sub_dirs: HashMap<u64, (Vec<WatchTarget>, HashSet<PathBuf>)>,
}

struct SharedNotifyMux {
    next_sub_id: AtomicU64,
    subscribers: Arc<Mutex<HashMap<u64, DispatchEntry>>>,
    watch_state: Mutex<WatchState>,
}

fn dispatch_event(subscribers: &Weak<Mutex<HashMap<u64, DispatchEntry>>>, event: Event) {
    if !is_actionable_event_kind(&event.kind) {
        return;
    }
    let Some(subs) = subscribers.upgrade() else {
        return;
    };
    let guard = subs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for sub in guard.values() {
        if event.paths.is_empty()
            || event
                .paths
                .iter()
                .any(|p| sub.targets.iter().any(|t| t.matches_path(p)))
        {
            let _ = sub.tx.send(event.paths.clone());
        }
    }
}

impl SharedNotifyMux {
    fn new() -> Result<Self, ServiceError> {
        let subscribers: Arc<Mutex<HashMap<u64, DispatchEntry>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let weak_subs = Arc::downgrade(&subscribers);
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
            Ok(event) => dispatch_event(&weak_subs, event),
            Err(err) => {
                tracing::debug!(error = %err, "filesystem watcher reported error");
            }
        })
        .map_err(|err| ServiceError::Watch(err.to_string()))?;

        Ok(Self {
            next_sub_id: AtomicU64::new(1),
            subscribers,
            watch_state: Mutex::new(WatchState {
                watcher,
                dir_watches: HashMap::new(),
                sub_dirs: HashMap::new(),
            }),
        })
    }

    fn subscribe(&self, targets: Vec<WatchTarget>, tx: mpsc::UnboundedSender<Vec<PathBuf>>) -> u64 {
        let sub_id = self.next_sub_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut subs = self
                .subscribers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            subs.insert(
                sub_id,
                DispatchEntry {
                    targets: targets.clone(),
                    tx,
                },
            );
        }
        {
            let mut state = self
                .watch_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let desired = desired_dirs(&targets);
            let mut watched = HashSet::with_capacity(desired.len());
            for (dir, identity) in desired {
                if acquire_dir_watch(&mut state, dir.clone(), identity) {
                    watched.insert(dir);
                }
            }
            state.sub_dirs.insert(sub_id, (targets, watched));
        }
        sub_id
    }

    fn unsubscribe(&self, sub_id: u64) {
        {
            let mut subs = self
                .subscribers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            subs.remove(&sub_id);
        }
        {
            let mut state = self
                .watch_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, watched)) = state.sub_dirs.remove(&sub_id) {
                for dir in watched {
                    release_dir_watch(&mut state, &dir);
                }
            }
        }
    }

    fn sync_subscriber(&self, sub_id: u64) {
        let mut state = self
            .watch_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((targets, prev_dirs)) = state.sub_dirs.remove(&sub_id) else {
            return;
        };
        let desired = desired_dirs(&targets);
        let mut next_dirs = HashSet::with_capacity(desired.len());

        for old_dir in prev_dirs.iter().filter(|dir| !desired.contains_key(*dir)) {
            release_dir_watch(&mut state, old_dir);
        }

        for (dir, current_id) in desired {
            let watched = if prev_dirs.contains(&dir) {
                refresh_dir_watch(&mut state, &dir, current_id)
            } else {
                acquire_dir_watch(&mut state, dir.clone(), current_id)
            };
            if watched {
                next_dirs.insert(dir);
            }
        }

        state.sub_dirs.insert(sub_id, (targets, next_dirs));
    }
}

// A retained subscription already owns a reference, even if the inode changed.
fn refresh_dir_watch(state: &mut WatchState, dir: &Path, identity: (u64, u64)) -> bool {
    if state
        .dir_watches
        .get(dir)
        .is_some_and(|entry| entry.identity == identity)
    {
        return true;
    }
    let _ = state.watcher.unwatch(dir);
    if let Err(err) = state.watcher.watch(dir, RecursiveMode::NonRecursive) {
        tracing::debug!(
            dir = %dir.display(),
            error = %err,
            "skipping unwatchable directory during resync"
        );
        release_dir_watch(state, dir);
        return false;
    }
    if let Some(entry) = state.dir_watches.get_mut(dir) {
        entry.identity = identity;
    } else {
        state.dir_watches.insert(
            dir.to_owned(),
            DirWatchEntry {
                ref_count: 1,
                identity,
            },
        );
    }
    true
}

fn shared_mux() -> Result<Arc<SharedNotifyMux>, ServiceError> {
    static GLOBAL_MUX: Mutex<Weak<SharedNotifyMux>> = Mutex::new(Weak::new());
    let mut slot = GLOBAL_MUX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = slot.upgrade() {
        return Ok(existing);
    }
    let mux = Arc::new(SharedNotifyMux::new()?);
    *slot = Arc::downgrade(&mux);
    Ok(mux)
}

struct SubscriptionRegistration {
    mux: Arc<SharedNotifyMux>,
    id: u64,
    cleaned: AtomicBool,
}

impl SubscriptionRegistration {
    fn unregister(&self) {
        if !self.cleaned.swap(true, Ordering::AcqRel) {
            self.mux.unsubscribe(self.id);
        }
    }
}

impl Drop for SubscriptionRegistration {
    fn drop(&mut self) {
        self.unregister();
    }
}

pub struct WatchGuard {
    registration: Arc<SubscriptionRegistration>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        self.registration.unregister();
        self.task.abort();
    }
}

pub fn spawn_debounced_watcher(
    runtime: &tokio::runtime::Handle,
    targets: Vec<WatchTarget>,
    debounce: Duration,
    running: Arc<AtomicBool>,
    on_change: impl Fn() + Send + Sync + 'static,
) -> Result<WatchGuard, ServiceError> {
    let mux = shared_mux()?;
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<PathBuf>>();
    let sub_id = mux.subscribe(targets, tx);
    let registration = Arc::new(SubscriptionRegistration {
        mux,
        id: sub_id,
        cleaned: AtomicBool::new(false),
    });

    let on_change = Arc::new(on_change);
    let rt_for_blocking = runtime.clone();
    let task_reg = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let mut pending = false;
        let sleep = tokio::time::sleep(Duration::from_secs(3600));
        tokio::pin!(sleep);

        while running.load(Ordering::Acquire) {
            tokio::select! {
                msg = rx.recv() => {
                    let Some(_paths) = msg else { break };
                    task_reg.mux.sync_subscriber(task_reg.id);
                    pending = true;
                    sleep.as_mut().reset(tokio::time::Instant::now() + debounce);
                }
                () = &mut sleep, if pending => {
                    pending = false;
                    if !running.load(Ordering::Acquire) {
                        break;
                    }
                    let cb = Arc::clone(&on_change);
                    let _ = rt_for_blocking.spawn_blocking(move || cb()).await;
                }
            }
        }
        task_reg.unregister();
    });

    Ok(WatchGuard { registration, task })
}

#[must_use]
pub fn file_watch_targets(paths: &[PathBuf]) -> Vec<WatchTarget> {
    paths.iter().cloned().map(WatchTarget::file).collect()
}

#[must_use]
pub fn dir_watch_targets(paths: &[PathBuf]) -> Vec<WatchTarget> {
    paths.iter().cloned().map(WatchTarget::dir).collect()
}

fn insert_desired_dir(desired: &mut HashMap<PathBuf, (u64, u64)>, dir: PathBuf) {
    if let Some(identity) = dir_identity(&dir) {
        desired.insert(dir, identity);
    }
}

fn desired_dirs(targets: &[WatchTarget]) -> HashMap<PathBuf, (u64, u64)> {
    let mut desired = HashMap::new();
    for target in targets {
        let Some(dir) = target.watch_dir() else {
            continue;
        };
        insert_desired_dir(&mut desired, dir.clone());
        if target.watch_children && dir == target.path {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let sub = entry.path();
                if sub.is_dir() {
                    insert_desired_dir(&mut desired, sub);
                }
            }
        }
    }
    desired
}

fn acquire_dir_watch(state: &mut WatchState, dir: PathBuf, current_id: (u64, u64)) -> bool {
    if let Some(entry) = state.dir_watches.get_mut(&dir) {
        if entry.identity == current_id {
            entry.ref_count += 1;
            return true;
        }
        let _ = state.watcher.unwatch(&dir);
        match state.watcher.watch(&dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                entry.identity = current_id;
                entry.ref_count += 1;
                return true;
            }
            Err(err) => {
                tracing::debug!(
                    dir = %dir.display(),
                    error = %err,
                    "skipping unwatchable directory after identity change"
                );
                return false;
            }
        }
    }

    match state.watcher.watch(&dir, RecursiveMode::NonRecursive) {
        Ok(()) => {
            state.dir_watches.insert(
                dir,
                DirWatchEntry {
                    ref_count: 1,
                    identity: current_id,
                },
            );
            true
        }
        Err(err) => {
            tracing::debug!(
                dir = %dir.display(),
                error = %err,
                "skipping unwatchable directory"
            );
            false
        }
    }
}

fn release_dir_watch(state: &mut WatchState, dir: &Path) {
    let remove = if let Some(entry) = state.dir_watches.get_mut(dir) {
        entry.ref_count = entry.ref_count.saturating_sub(1);
        entry.ref_count == 0
    } else {
        false
    };
    if remove {
        state.dir_watches.remove(dir);
        let _ = state.watcher.unwatch(dir);
    }
}

#[cfg(unix)]
fn dir_identity(dir: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(dir).ok()?;
    meta.is_dir().then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(dir: &Path) -> Option<(u64, u64)> {
    std::fs::metadata(dir)
        .ok()
        .filter(|meta| meta.is_dir())
        .map(|_| (0, 0))
}

fn nearest_existing_dir(start: &Path) -> Option<PathBuf> {
    let mut cursor = Some(start);
    while let Some(dir) = cursor {
        if dir.is_dir() {
            return Some(dir.to_path_buf());
        }
        cursor = dir.parent();
    }
    None
}

fn is_actionable_event_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_)
            | EventKind::Modify(
                ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any | ModifyKind::Other
            )
            | EventKind::Remove(_)
            | EventKind::Any
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn watch_target_resolves_ancestor_for_missing_file_and_matches_events() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nested/kylver/shell.toml");
        let target = WatchTarget::file(&missing);
        assert_eq!(target.watch_dir().as_deref(), Some(dir.path()));
        assert!(target.matches_path(&missing));
        assert!(target.matches_path(&dir.path().join("nested")));
        assert!(!target.matches_path(&dir.path().join("other.toml")));
    }

    #[test]
    fn debounced_watcher_fires_on_atomic_file_replace() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let dir = tempfile::tempdir().expect("tempdir");
        let file_path = dir.path().join("shell.toml");

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        let running = Arc::new(AtomicBool::new(true));
        let guard = spawn_debounced_watcher(
            rt.handle(),
            vec![WatchTarget::file(&file_path)],
            Duration::from_millis(20),
            Arc::clone(&running),
            move || {
                hits_cb.fetch_add(1, Ordering::AcqRel);
            },
        )
        .expect("spawn watcher");

        crate::config::write_file_atomic(&file_path, b"[bar]\nfloating = true\n")
            .expect("atomic write");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while hits.load(Ordering::Acquire) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }

        running.store(false, Ordering::Release);
        drop(guard);
        rt.shutdown_background();

        assert!(
            hits.load(Ordering::Acquire) >= 1,
            "watcher must detect atomic rename creation"
        );
    }

    #[test]
    fn metadata_only_events_are_not_actionable() {
        use notify::event::{DataChange, MetadataKind, RenameMode};

        assert!(!is_actionable_event_kind(&EventKind::Modify(
            ModifyKind::Metadata(MetadataKind::Any)
        )));
        assert!(!is_actionable_event_kind(&EventKind::Modify(
            ModifyKind::Metadata(MetadataKind::Permissions)
        )));
        assert!(is_actionable_event_kind(&EventKind::Modify(
            ModifyKind::Data(DataChange::Any)
        )));
        assert!(is_actionable_event_kind(&EventKind::Modify(
            ModifyKind::Name(RenameMode::To)
        )));
    }

    #[test]
    fn sibling_private_atomic_write_does_not_trigger_file_watcher() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let dir = tempfile::tempdir().expect("tempdir");
        let watched_file = dir.path().join("wallpapers.toml");
        let sibling_file = dir.path().join("sync-state.json");
        std::fs::write(&watched_file, "").expect("seed watched file");

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        let running = Arc::new(AtomicBool::new(true));
        let guard = spawn_debounced_watcher(
            rt.handle(),
            vec![WatchTarget::file(&watched_file)],
            Duration::from_millis(20),
            Arc::clone(&running),
            move || {
                hits_cb.fetch_add(1, Ordering::AcqRel);
            },
        )
        .expect("spawn watcher");

        // Writing a sibling file with `write_file_atomic_private` (including parent chmod) and
        // explicit metadata changes on the parent directory must never trigger the file watcher.
        for i in 0..3 {
            crate::config::write_file_atomic_private(
                &sibling_file,
                format!("{{\"iter\":{i}}}\n").as_bytes(),
            )
            .expect("private atomic write");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                .expect("chmod parent");
        }

        std::thread::sleep(Duration::from_millis(120));

        running.store(false, Ordering::Release);
        drop(guard);
        rt.shutdown_background();

        assert_eq!(
            hits.load(Ordering::Acquire),
            0,
            "sibling private atomic writes and parent chmod must not trigger wallpapers.toml watcher"
        );
    }

    #[test]
    fn plugin_dir_watches_missing_root_and_newly_created_child_directories() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let dir = tempfile::tempdir().expect("tempdir");
        let plugin_root = dir.path().join("sync");

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        let running = Arc::new(AtomicBool::new(true));
        let guard = spawn_debounced_watcher(
            rt.handle(),
            vec![WatchTarget::plugin_dir(&plugin_root)],
            Duration::from_millis(20),
            Arc::clone(&running),
            move || {
                hits_cb.fetch_add(1, Ordering::AcqRel);
            },
        )
        .expect("spawn plugin_dir watcher");

        let child = plugin_root.join("custom");
        std::fs::create_dir_all(&child).expect("create root and child dir");
        wait_for_hits(&hits, 1, Duration::from_secs(2));

        let before_file = hits.load(Ordering::Acquire);
        std::fs::write(child.join("sync.luau"), "return {}\n").expect("write child file");
        wait_for_hits(&hits, before_file + 1, Duration::from_secs(2));

        running.store(false, Ordering::Release);
        drop(guard);
        rt.shutdown_background();

        assert!(
            hits.load(Ordering::Acquire) > before_file,
            "expected file write inside newly created plugin child directory to trigger watcher"
        );
    }

    fn wait_for_hits(hits: &AtomicUsize, target: usize, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        while hits.load(Ordering::Acquire) < target && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}
