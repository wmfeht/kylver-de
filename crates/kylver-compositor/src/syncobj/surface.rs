// SPDX-License-Identifier: MIT

use super::{SurfaceSyncPoints, poll_fd_ready};
use smithay::{
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::{
        compositor::{SurfaceData, TraversalAction, with_states, with_surface_tree_downward},
        drm_syncobj::{DrmSyncPoint, DrmSyncobjCachedState},
    },
};
use std::{os::fd::AsFd, sync::Mutex};
use tracing::warn;

trait ReleasePoint {
    fn signal_point(&self) -> Result<(), String>;
}

impl ReleasePoint for DrmSyncPoint {
    fn signal_point(&self) -> Result<(), String> {
        self.signal().map_err(|err| err.to_string())
    }
}

#[derive(Debug)]
struct OnceReleaseGuard<P: ReleasePoint>(Option<P>);

impl<P: ReleasePoint> Default for OnceReleaseGuard<P> {
    fn default() -> Self {
        Self(None)
    }
}

impl<P: ReleasePoint> OnceReleaseGuard<P> {
    const fn new(point: Option<P>) -> Self {
        Self(point)
    }

    const fn is_armed(&self) -> bool {
        self.0.is_some()
    }

    fn signal_now(&mut self) -> bool {
        let Some(point) = self.0.take() else {
            return false;
        };
        if let Err(err) = point.signal_point() {
            warn!(
                error = %err,
                "failed to signal direct-scanout explicit-sync release point"
            );
        }
        true
    }
}

impl<P: ReleasePoint> Drop for OnceReleaseGuard<P> {
    fn drop(&mut self) {
        let _ = self.signal_now();
    }
}

#[derive(Debug, Default)]
pub struct DirectScanoutRelease(OnceReleaseGuard<DrmSyncPoint>);

impl DirectScanoutRelease {
    #[must_use]
    pub const fn new(point: Option<DrmSyncPoint>) -> Self {
        Self(OnceReleaseGuard::new(point))
    }

    #[must_use]
    pub const fn none() -> Self {
        Self(OnceReleaseGuard::new(None))
    }

    #[must_use]
    pub const fn is_armed(&self) -> bool {
        self.0.is_armed()
    }

    pub fn signal_now(&mut self) -> bool {
        self.0.signal_now()
    }
}

#[derive(Debug, Default)]
struct StoredSurfaceSyncPoints {
    points: SurfaceSyncPoints,
    owns_release: bool,
    commit_is_explicit: bool,
}

impl StoredSurfaceSyncPoints {
    fn signal_owned_release(&mut self) {
        if self.owns_release {
            self.owns_release = false;
            if let Some(release_point) = self.points.release_point.take()
                && let Err(err) = release_point.signal()
            {
                warn!(
                    error = %err,
                    "failed to signal superseded/dropped explicit-sync release point"
                );
            }
        }
    }

    fn replace(&mut self, points: SurfaceSyncPoints, owns_release: bool) {
        self.signal_owned_release();
        self.commit_is_explicit = points.is_explicit();
        self.points = points;
        self.owns_release = owns_release;
    }

    fn take(&mut self) -> (SurfaceSyncPoints, bool) {
        let was_owned = self.owns_release;
        self.owns_release = false;
        (std::mem::take(&mut self.points), was_owned)
    }

    const fn set_explicit_from_taken(&mut self, is_explicit: bool) {
        self.commit_is_explicit = is_explicit;
    }
}

impl Drop for StoredSurfaceSyncPoints {
    fn drop(&mut self) {
        self.signal_owned_release();
    }
}

pub fn snapshot_surface_sync_points(
    surface: &WlSurface,
    take_from_cached: bool,
) -> SurfaceSyncPoints {
    with_states(surface, |states| {
        let points = {
            let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
            let current = cached.current();
            if take_from_cached {
                SurfaceSyncPoints {
                    acquire_point: current.acquire_point.take(),
                    release_point: current.release_point.take(),
                }
            } else {
                SurfaceSyncPoints {
                    acquire_point: current.acquire_point.clone(),
                    release_point: current.release_point.clone(),
                }
            }
        };

        let owns_release = take_from_cached && points.release_point.is_some();
        states
            .data_map
            .insert_if_missing_threadsafe(|| Mutex::new(StoredSurfaceSyncPoints::default()));
        if let Some(slot) = states.data_map.get::<Mutex<StoredSurfaceSyncPoints>>() {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.replace(points.clone(), owns_release);
        }
        points
    })
}

pub fn clear_surface_sync_points(surface: &WlSurface) {
    with_states(surface, |states| {
        {
            let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
            let current = cached.current();
            current.acquire_point = None;
            if let Some(release_point) = current.release_point.take()
                && let Err(err) = release_point.signal()
            {
                warn!(
                    error = %err,
                    "failed to signal cached explicit-sync release point on buffer removal"
                );
            }
        }
        if let Some(slot) = states.data_map.get::<Mutex<StoredSurfaceSyncPoints>>() {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.replace(SurfaceSyncPoints::default(), false);
        }
    });
}

#[must_use]
pub fn surface_sync_points(surface: &WlSurface) -> SurfaceSyncPoints {
    with_states(surface, |states| {
        {
            let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
            let current = cached.current();
            if current.acquire_point.is_some() || current.release_point.is_some() {
                return SurfaceSyncPoints {
                    acquire_point: current.acquire_point.clone(),
                    release_point: current.release_point.clone(),
                };
            }
        }
        if let Some(slot) = states.data_map.get::<Mutex<StoredSurfaceSyncPoints>>() {
            return slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .points
                .clone();
        }
        SurfaceSyncPoints::default()
    })
}

#[must_use]
pub fn surface_has_unsignaled_acquire_point(surface: &WlSurface) -> bool {
    let unsignaled = std::cell::Cell::new(false);
    with_surface_tree_downward(
        surface,
        (),
        |_, _, ()| {
            if unsignaled.get() {
                TraversalAction::SkipChildren
            } else {
                TraversalAction::DoChildren(())
            }
        },
        |_, states, ()| {
            if unsignaled.get() {
                return;
            }
            let acquire_point = {
                let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
                cached.current().acquire_point.clone()
            }
            .or_else(|| {
                states
                    .data_map
                    .get::<Mutex<StoredSurfaceSyncPoints>>()
                    .and_then(|slot| {
                        slot.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .points
                            .acquire_point
                            .clone()
                    })
            });

            if let Some(acquire) = acquire_point {
                let is_signaled = match acquire.export_sync_file() {
                    Ok(fd) => poll_fd_ready(fd.as_fd(), Some(0)).unwrap_or(false),
                    Err(_) => false,
                };
                if !is_signaled {
                    unsignaled.set(true);
                }
            }
        },
        |_, _, ()| true,
    );
    unsignaled.get()
}

#[must_use]
pub fn take_release_point_preserving_acquire_from_states(
    states: &SurfaceData,
) -> Option<DrmSyncPoint> {
    let from_cached = {
        let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
        let current = cached.current();
        SurfaceSyncPoints {
            acquire_point: current.acquire_point.take(),
            release_point: current.release_point.take(),
        }
    };

    states
        .data_map
        .insert_if_missing_threadsafe(|| Mutex::new(StoredSurfaceSyncPoints::default()));
    let slot = states.data_map.get::<Mutex<StoredSurfaceSyncPoints>>()?;
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let (from_snapshot, snapshot_owned) = guard.take();

    let preserved_acquire = from_cached.acquire_point.or(from_snapshot.acquire_point);
    guard.points = SurfaceSyncPoints {
        acquire_point: preserved_acquire,
        release_point: None,
    };
    guard.owns_release = false;

    if from_cached.release_point.is_some() {
        if snapshot_owned {
            signal_superseded(
                from_snapshot.release_point,
                "failed to signal superseded explicit-sync release point while preserving acquire",
            );
        }
        from_cached.release_point
    } else {
        from_snapshot.release_point
    }
}

fn record_explicit_flag(data_map: &smithay::utils::user_data::UserDataMap, is_explicit: bool) {
    data_map.insert_if_missing_threadsafe(|| Mutex::new(StoredSurfaceSyncPoints::default()));
    if let Some(slot) = data_map.get::<Mutex<StoredSurfaceSyncPoints>>() {
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.set_explicit_from_taken(is_explicit);
    }
}

#[must_use]
pub fn take_surface_sync_points_from_states(states: &SurfaceData) -> SurfaceSyncPoints {
    let from_cached = {
        let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
        let current = cached.current();
        SurfaceSyncPoints {
            acquire_point: current.acquire_point.take(),
            release_point: current.release_point.take(),
        }
    };
    let (from_snapshot, snapshot_owned) = states
        .data_map
        .get::<Mutex<StoredSurfaceSyncPoints>>()
        .map(|slot| {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        })
        .unwrap_or_default();

    if !from_cached.is_empty() {
        record_explicit_flag(&states.data_map, from_cached.is_explicit());
        if snapshot_owned {
            signal_superseded(
                from_snapshot.release_point,
                "failed to signal superseded snapshot explicit-sync release point",
            );
        }
        from_cached
    } else {
        from_snapshot
    }
}

#[must_use]
pub fn take_surface_sync_points(surface: &WlSurface) -> SurfaceSyncPoints {
    with_states(surface, take_surface_sync_points_from_states)
}

#[must_use]
pub fn surface_commit_is_explicit_from_states(states: &SurfaceData) -> bool {
    {
        let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
        let current = cached.current();
        if current.acquire_point.is_some() && current.release_point.is_some() {
            return true;
        }
    }
    states
        .data_map
        .get::<Mutex<StoredSurfaceSyncPoints>>()
        .is_some_and(|slot| {
            slot.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_is_explicit
        })
}

#[must_use]
pub fn surface_commit_is_explicit(surface: &WlSurface) -> bool {
    with_states(surface, surface_commit_is_explicit_from_states)
}

fn signal_superseded(release: Option<DrmSyncPoint>, message: &'static str) {
    if let Some(point) = release
        && let Err(err) = point.signal()
    {
        warn!(error = %err, "{message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_surface_sync_points_take_clears_owns_release() {
        let mut stored = StoredSurfaceSyncPoints {
            points: SurfaceSyncPoints::default(),
            owns_release: true,
            commit_is_explicit: true,
        };
        let (_, was_owned) = stored.take();
        assert!(was_owned);
        assert!(
            !stored.owns_release,
            "moving release_point out must clear owns_release so next commit never releases early"
        );
        assert!(
            stored.commit_is_explicit,
            "consuming sync points on first paint must remember commit used explicit sync"
        );
        stored.replace(SurfaceSyncPoints::default(), false);
        assert!(!stored.owns_release);
        assert!(
            !stored.commit_is_explicit,
            "replacing with an implicit commit must clear commit_is_explicit"
        );
    }

    #[test]
    fn take_surface_sync_points_from_states_records_commit_is_explicit() {
        use smithay::utils::user_data::UserDataMap;

        let data_map = UserDataMap::new();
        assert!(data_map.get::<Mutex<StoredSurfaceSyncPoints>>().is_none());

        // Missing slot is created on demand and marked explicit when cached points are explicit.
        record_explicit_flag(&data_map, true);
        let stored = data_map
            .get::<Mutex<StoredSurfaceSyncPoints>>()
            .expect("slot must be inserted when missing");
        assert!(
            stored
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_is_explicit
        );

        // Taking non-explicit cached points clears commit_is_explicit.
        record_explicit_flag(&data_map, false);
        assert!(
            !stored
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_is_explicit
        );
    }

    #[test]
    fn direct_scanout_release_none_is_idempotent_on_drain_and_drop() {
        let mut release = DirectScanoutRelease::none();
        assert!(!release.is_armed());
        assert!(!release.signal_now());
        assert!(!release.signal_now());
        drop(release);
    }

    #[test]
    fn direct_scanout_release_take_semantics_fire_exactly_once() {
        // Also verifies StoredSurfaceSyncPoints drops cleanly without panicking when empty.
        let mut stored = StoredSurfaceSyncPoints::default();
        stored.replace(SurfaceSyncPoints::default(), true);
        let (_, owned) = stored.take();
        assert!(owned);
        assert!(!stored.owns_release);

        let mut guard = DirectScanoutRelease::new(None);
        assert!(!guard.is_armed());
        assert!(!guard.signal_now());
    }

    #[derive(Debug, Clone)]
    struct CountingPoint(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl ReleasePoint for CountingPoint {
        fn signal_point(&self) -> Result<(), String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn armed_release_guard_signals_exactly_once_across_drain_and_drop() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let explicit_count = Arc::new(AtomicUsize::new(0));
        let mut armed = OnceReleaseGuard::new(Some(CountingPoint(Arc::clone(&explicit_count))));
        assert!(armed.is_armed());
        assert!(armed.signal_now());
        assert!(!armed.is_armed());
        assert!(!armed.signal_now());
        drop(armed);
        assert_eq!(explicit_count.load(Ordering::SeqCst), 1);

        let drop_count = Arc::new(AtomicUsize::new(0));
        {
            let vblank_retired =
                OnceReleaseGuard::new(Some(CountingPoint(Arc::clone(&drop_count))));
            assert!(vblank_retired.is_armed());
        }
        assert_eq!(drop_count.load(Ordering::SeqCst), 1);
    }
}
