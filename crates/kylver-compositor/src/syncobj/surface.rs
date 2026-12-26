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

#[derive(Debug, Default)]
struct StoredSurfaceSyncPoints {
    points: SurfaceSyncPoints,
    owns_release: bool,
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
        self.points = points;
        self.owns_release = owns_release;
    }

    fn take(&mut self) -> (SurfaceSyncPoints, bool) {
        let was_owned = self.owns_release;
        self.owns_release = false;
        (std::mem::take(&mut self.points), was_owned)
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

fn signal_superseded(release: Option<DrmSyncPoint>, message: &'static str) {
    if let Some(point) = release
        && let Err(err) = point.signal()
    {
        warn!(error = %err, "{message}");
    }
}
