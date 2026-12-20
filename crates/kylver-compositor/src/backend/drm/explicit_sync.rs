// SPDX-License-Identifier: MIT

//! Explicit sync (`wp_linux_drm_syncobj_v1`) timeline point collection, acquire waits, release
//! fence attachment, and calloop blocker/security-context source registration.

use std::{collections::HashSet, os::fd::OwnedFd};

use kylver_core::OutputId;
use kylver_gpu::{AcquireSyncHandle, ExplicitSyncPool, GpuError, VulkanHostContext};
use smithay::{
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    reexports::{
        rustix::io::fcntl_dupfd_cloexec,
        wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    },
    utils::IsAlive,
    wayland::compositor::{TraversalAction, with_surface_tree_downward},
    xwayland::XWaylandClientData,
};
use tracing::{debug, warn};

use super::{frame_callbacks::override_redirect_belongs_to_output, runtime::DrmRuntime};
use crate::{
    security_context::accept_sandboxed_client,
    state::{ClientState, KylverState},
    syncobj::{
        PendingReleaseSyncQueue, SurfaceSyncPoints,
        take_release_point_preserving_acquire_from_states, take_surface_sync_points_from_states,
    },
    xwayland::ManagedWindow,
};

pub(super) fn register_pending_syncobj_sources(rt: &mut DrmRuntime) {
    let sources = rt.state.take_pending_syncobj_sources();
    for (client, source) in sources {
        let handle = rt.loop_handle.clone();
        if let Err(err) = handle.insert_source(source, move |(), &mut (), rt| {
            let dh = rt.display_handle.clone();
            if let Some(client_state) = client.get_data::<ClientState>() {
                client_state
                    .compositor_state
                    .blocker_cleared(&mut rt.state, &dh);
            } else if let Some(xw_state) = client.get_data::<XWaylandClientData>() {
                xw_state
                    .compositor_state
                    .blocker_cleared(&mut rt.state, &dh);
            }
            register_pending_syncobj_sources(rt);
            Ok(())
        }) {
            warn!(error = %err, "failed to insert DRM syncobj blocker source into calloop");
        }
    }
}

pub(super) fn register_pending_security_contexts(rt: &mut DrmRuntime) {
    let pending = rt.state.take_pending_security_contexts();
    for source in pending {
        let handle = rt.loop_handle.clone();
        let context = source.context().clone();
        let cb_context = context.clone();
        if let Err(err) = handle.insert_source(source, move |stream, &mut (), rt| {
            if accept_sandboxed_client(&rt.display_handle, stream, &cb_context).is_some() {
                rt.loop_readiness.mark_wayland_ready();
            }
        }) {
            warn!(
                sandbox_engine = ?context.sandbox_engine,
                app_id = ?context.app_id,
                instance_id = ?context.instance_id,
                error = %err,
                "failed to insert wp_security_context_v1 listener source into DRM calloop"
            );
        }
    }
}

fn push_managed_window_roots(managed: &ManagedWindow, roots: &mut Vec<WlSurface>) {
    if let Some(surface) = managed.wl_surface() {
        roots.push(surface);
    }
    if let ManagedWindow::Wayland(toplevel) = managed {
        for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
            roots.push(popup.wl_surface().clone());
        }
    }
}

fn push_pointer_surface_roots(state: &KylverState, roots: &mut Vec<WlSurface>) {
    if let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
    {
        roots.push(dnd_icon.surface.clone());
    }
    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
    {
        roots.push(cursor_surface.clone());
    }
}

fn push_ime_popup_roots(state: &KylverState, output_id: OutputId, roots: &mut Vec<WlSurface>) {
    if state.core.is_locked() {
        return;
    }
    let ime_popups = if state.core.outputs().len() > 1 {
        state.ime.visible_popups_for_output(output_id)
    } else {
        state.ime.visible_popups()
    };
    for popup in ime_popups {
        if popup.surface.wl_surface().alive() {
            roots.push(popup.surface.wl_surface().clone());
        }
    }
}

fn push_override_redirect_roots(
    state: &KylverState,
    output_id: Option<OutputId>,
    roots: &mut Vec<WlSurface>,
) {
    let surfaces = state
        .override_redirect_windows
        .iter()
        .filter(|or_win| or_win.alive())
        .filter(|or_win| {
            output_id.is_none_or(|oid| override_redirect_belongs_to_output(state, or_win, oid))
        })
        .filter_map(|or_win| or_win.wl_surface());
    roots.extend(surfaces);
}

fn push_windows_for_output_roots(
    state: &KylverState,
    output_id: OutputId,
    roots: &mut Vec<WlSurface>,
) {
    for win in state.core.windows_back_to_front_on_output(output_id) {
        if let Some(managed) = state.windows.get(&win.id) {
            push_managed_window_roots(managed, roots);
        }
    }
}

/// Collects and consumes committed [`SurfaceSyncPoints`] across live client surfaces sampled
/// during a composited DRM frame for `output_id` (windows on that output, subsurfaces,
/// `xdg_popup`s, override-redirect windows, and cursor/DnD icon when the pointer is on it).
pub(super) fn collect_composited_explicit_sync_points_for_output(
    state: &KylverState,
    output_id: OutputId,
    include_pointer_surfaces: bool,
) -> Vec<SurfaceSyncPoints> {
    let mut visited = HashSet::new();
    let mut root_surfaces = Vec::new();

    push_windows_for_output_roots(state, output_id, &mut root_surfaces);
    push_override_redirect_roots(state, Some(output_id), &mut root_surfaces);
    if include_pointer_surfaces {
        push_pointer_surface_roots(state, &mut root_surfaces);
    }
    push_ime_popup_roots(state, output_id, &mut root_surfaces);

    collect_sync_points_from_roots(&root_surfaces, &mut visited)
}

/// Collects and consumes committed [`SurfaceSyncPoints`] across all live client surfaces sampled
/// during a composited DRM frame (retained for unit tests).
#[cfg(test)]
pub(super) fn collect_composited_explicit_sync_points(
    state: &KylverState,
) -> Vec<SurfaceSyncPoints> {
    let mut visited = HashSet::new();
    let mut root_surfaces = Vec::new();

    for win in state.core.windows_back_to_front() {
        if let Some(managed) = state.windows.get(&win.id) {
            push_managed_window_roots(managed, &mut root_surfaces);
        }
    }
    push_override_redirect_roots(state, None, &mut root_surfaces);
    push_pointer_surface_roots(state, &mut root_surfaces);

    collect_sync_points_from_roots(&root_surfaces, &mut visited)
}

fn collect_sync_points_from_roots(
    root_surfaces: &[WlSurface],
    visited: &mut HashSet<ObjectId>,
) -> Vec<SurfaceSyncPoints> {
    let mut sync_points = Vec::new();
    for root in root_surfaces {
        with_surface_tree_downward(
            root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |surf, states, ()| {
                if visited.insert(surf.id()) {
                    let points = take_surface_sync_points_from_states(states);
                    if !points.is_empty() {
                        sync_points.push(points);
                    }
                }
            },
            |_, _, ()| true,
        );
    }
    sync_points
}

/// Collects root surfaces (and popups) for inactive-workspace windows partitioned into
/// `(regular_inactive_roots, stashed_roots)`.
///
/// When `include_actively_captured` is `false`, actively captured off-workspace windows are
/// skipped so their release timeline points remain unsignaled until offscreen capture has sampled
/// their committed buffers.
pub(super) fn collect_inactive_workspace_explicit_sync_roots_partitioned(
    state: &KylverState,
    include_actively_captured: bool,
) -> (Vec<WlSurface>, Vec<WlSurface>) {
    let mut regular_roots = Vec::new();
    let mut stashed_roots = Vec::new();
    for (&win_id, managed) in &state.windows {
        let should_skip = if include_actively_captured {
            state.is_window_visible(win_id)
        } else {
            state.should_pace_window_actively(win_id)
        };
        if should_skip {
            continue;
        }
        let target = if state.core.is_window_stashed(win_id) {
            &mut stashed_roots
        } else {
            &mut regular_roots
        };
        push_managed_window_roots(managed, target);
    }
    (regular_roots, stashed_roots)
}

/// Collects root surfaces (and popups) for inactive-workspace windows whose explicit-sync
/// release points should be signaled.
#[cfg(test)]
pub(super) fn collect_inactive_workspace_explicit_sync_roots(
    state: &KylverState,
    include_actively_captured: bool,
) -> Vec<WlSurface> {
    let (mut regular_roots, stashed_roots) =
        collect_inactive_workspace_explicit_sync_roots_partitioned(
            state,
            include_actively_captured,
        );
    regular_roots.extend(stashed_roots);
    regular_roots
}

/// Immediately drains and signals explicit-sync release points committed by windows on inactive
/// workspaces across all outputs (which are not composited this frame but still receive
/// `wl_surface.frame` callbacks and present Vulkan swapchain images), preventing off-screen
/// Vulkan/GPUI clients from stalling or timing out on `vkAcquireNextImageKHR`.
pub(super) fn signal_inactive_workspace_explicit_sync_points(
    state: &KylverState,
    include_actively_captured: bool,
) {
    let (regular_roots, stashed_roots) = collect_inactive_workspace_explicit_sync_roots_partitioned(
        state,
        include_actively_captured,
    );
    signal_surface_tree_explicit_sync_points(&regular_roots);
    signal_surface_tree_release_points_preserving_acquire(&stashed_roots);
}

fn signal_surface_tree_release_points_preserving_acquire(roots: &[WlSurface]) {
    if roots.is_empty() {
        return;
    }
    let release_points = collect_release_points_preserving_acquire(roots);
    for release_point in release_points {
        if let Err(err) = release_point.signal() {
            warn!(
                error = %err,
                "failed to signal stashed-window explicit-sync release timeline point"
            );
        }
    }
}

fn collect_release_points_preserving_acquire(
    roots: &[WlSurface],
) -> Vec<smithay::wayland::drm_syncobj::DrmSyncPoint> {
    let mut visited = HashSet::new();
    let mut release_points = Vec::new();
    for root in roots {
        with_surface_tree_downward(
            root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |surf, states, ()| {
                if visited.insert(surf.id())
                    && let Some(release_point) =
                        take_release_point_preserving_acquire_from_states(states)
                {
                    release_points.push(release_point);
                }
            },
            |_, _, ()| true,
        );
    }
    release_points
}

/// Immediately drains and signals all committed explicit-sync release points across all windows
/// while the DRM session is paused on another VT so background Vulkan clients never stall.
pub(super) fn signal_all_surface_explicit_sync_points(state: &KylverState) {
    let mut roots = Vec::new();
    for managed in state.windows.values() {
        push_managed_window_roots(managed, &mut roots);
    }
    signal_surface_tree_explicit_sync_points(&roots);
}

fn signal_surface_tree_explicit_sync_points(roots: &[WlSurface]) {
    if roots.is_empty() {
        return;
    }
    let mut visited = HashSet::new();
    let mut pending = Vec::new();
    for root in roots {
        with_surface_tree_downward(
            root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |surf, states, ()| {
                if visited.insert(surf.id()) {
                    let pts = take_surface_sync_points_from_states(states);
                    if pts.release_point.is_some() {
                        pending.push(pts);
                    }
                }
            },
            |_, _, ()| true,
        );
    }
    signal_all_client_releases(&pending);
}

/// Imports every client acquire timeline point's `SYNC_FD` into pooled `explicit_sync` semaphores
/// ready to be staged directly onto the frame's `wgpu::Queue::submit` call.
pub(super) fn prepare_composited_acquire_waits(
    explicit_sync: &mut ExplicitSyncPool,
    client_syncs: &[SurfaceSyncPoints],
) -> Result<Vec<AcquireSyncHandle>, GpuError> {
    if client_syncs.is_empty() || !explicit_sync.is_explicit() {
        return Ok(Vec::new());
    }

    let mut waits = Vec::new();
    for points in client_syncs {
        match import_single_acquire_wait(explicit_sync, points) {
            Ok(Some(handle)) => waits.push(handle),
            Ok(None) => {}
            Err(err) => {
                for handle in waits {
                    explicit_sync.cancel_acquire(handle);
                }
                return Err(err);
            }
        }
    }
    Ok(waits)
}

fn import_single_acquire_wait(
    explicit_sync: &mut ExplicitSyncPool,
    points: &SurfaceSyncPoints,
) -> Result<Option<AcquireSyncHandle>, GpuError> {
    if points.acquire_point.is_none() {
        return Ok(None);
    }
    let acquire_fd = match points.export_acquire_sync_file() {
        Ok(Some(fd)) => fd,
        Ok(None) => return Ok(None),
        Err(err) => {
            debug!(
                error = %err,
                "failed to export client acquire sync_file for composited DRM frame"
            );
            return Ok(None);
        }
    };
    let handle = explicit_sync.import_acquire_sync_fd(acquire_fd)?;
    Ok((!handle.is_noop()).then_some(handle))
}

/// Duplicates `master_fd` and attaches it to every client surface's explicit-sync release timeline
/// point via `PendingReleaseSyncQueue` (non-blocking), falling back to immediate signaling per
/// surface if `dup` or syncobj import fails.
pub(super) fn attach_release_sync_fd_to_clients(
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    client_syncs: Vec<SurfaceSyncPoints>,
    master_fd: &OwnedFd,
) {
    for points in client_syncs {
        let Some(release_point) = points.release_point.as_ref() else {
            continue;
        };
        let dup_fd = match fcntl_dupfd_cloexec(master_fd, 0) {
            Ok(fd) => fd,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to dup release SYNC_FD; signaling client release point directly"
                );
                let _ = release_point.signal();
                continue;
            }
        };
        if let Err(err) =
            pending_release_syncs.enqueue_release_sync_file(release_point.clone(), dup_fd)
        {
            warn!(
                error = %err,
                "failed to attach release SYNC_FD to client timeline point; signaling directly"
            );
            let _ = release_point.signal();
        }
    }
}

/// Signals a compositor release semaphore after compositing and attaches the resulting `SYNC_FD` to
/// every client surface's release timeline point via `PendingReleaseSyncQueue` (never blocking).
pub(super) fn attach_composited_release_syncs(
    ctx: &VulkanHostContext,
    explicit_sync: &mut ExplicitSyncPool,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    client_syncs: Vec<SurfaceSyncPoints>,
) -> Result<(), GpuError> {
    let release_targets: Vec<SurfaceSyncPoints> = client_syncs
        .into_iter()
        .filter(|pts| pts.release_point.is_some())
        .collect();
    if release_targets.is_empty() {
        return Ok(());
    }

    if !explicit_sync.is_explicit() {
        wait_device_and_signal_releases(ctx, &release_targets);
        return Ok(());
    }

    let Some(exported_fd) =
        export_composited_release_sync_fd(ctx, explicit_sync, &release_targets)?
    else {
        return Ok(());
    };

    match exported_fd {
        Some(master_fd) => {
            attach_release_sync_fd_to_clients(pending_release_syncs, release_targets, &master_fd);
        }
        None => {
            // Already signaled (`fd == -1`); signal all client release points immediately.
            signal_all_client_releases(&release_targets);
        }
    }
    Ok(())
}

fn export_composited_release_sync_fd(
    ctx: &VulkanHostContext,
    explicit_sync: &mut ExplicitSyncPool,
    release_targets: &[SurfaceSyncPoints],
) -> Result<Option<Option<OwnedFd>>, GpuError> {
    let release_handle = match explicit_sync.prepare_release_sync() {
        Ok(handle) => handle,
        Err(err) => {
            handle_release_sync_error(
                ctx,
                release_targets,
                err,
                "prepare_release_sync failed; falling back to device poll before signaling client releases",
            )?;
            return Ok(None);
        }
    };

    match explicit_sync.submit_wait_and_signal_batch(ctx, &[], Some(&release_handle)) {
        Ok(fd) => Ok(Some(fd)),
        Err(err) => {
            explicit_sync.cancel_release(release_handle);
            handle_release_sync_error(
                ctx,
                release_targets,
                err,
                "submit_wait_and_signal_batch (release) failed; falling back to device poll before signaling client releases",
            )?;
            Ok(None)
        }
    }
}

fn handle_release_sync_error(
    ctx: &VulkanHostContext,
    release_targets: &[SurfaceSyncPoints],
    err: GpuError,
    warn_msg: &str,
) -> Result<(), GpuError> {
    if matches!(err, GpuError::DeviceLost) {
        signal_all_client_releases(release_targets);
        return Err(GpuError::DeviceLost);
    }
    warn!(error = %err, "{warn_msg}");
    wait_device_and_signal_releases(ctx, release_targets);
    Ok(())
}

fn wait_device_and_signal_releases(ctx: &VulkanHostContext, release_targets: &[SurfaceSyncPoints]) {
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    signal_all_client_releases(release_targets);
}

pub(super) fn signal_all_client_releases(client_syncs: &[SurfaceSyncPoints]) {
    for points in client_syncs {
        if let Err(err) = points.signal_release() {
            warn!(
                error = %err,
                "failed to signal client explicit-sync release point"
            );
        }
    }
}
