// SPDX-License-Identifier: MIT

//! Vulkan protocol advertisement and Stage B GPU lifetime and reset.

use super::{NestedInputAdapter, SurfaceRecoveryState, surface::NestedSurfaceHost};
use crate::{
    backend::scene::{PooledRenderTarget, StageBSceneHost},
    state::KylverState,
};
use anyhow::Context;
use kylver_core::Size;
use kylver_gpu::{MemfdPanelHost, VulkanHostContext};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tracing::{info, warn};
use winit::window::Window;

/// Probes a Linux DRM render node (`/dev/dri/renderD*`) matching `ctx` when running on hardware
/// Vulkan, returning `(path, st_rdev)` or `None` on software Vulkan / containers without DRM.
fn probe_nested_drm_render_node(ctx: &VulkanHostContext) -> Option<(PathBuf, u64)> {
    if ctx.capabilities().is_software_rasterizer {
        return None;
    }

    // 1. Prefer an explicit `DrmNodeId` match if `VulkanHostContext` was opened for a specific node.
    if let Some(preferred) = ctx.preferred_drm_node()
        && let Some(matched) = find_render_node_in_dir(Path::new("/dev/dri"), |rdev| {
            i64::from(rustix::fs::major(rdev)) == preferred.major
                && i64::from(rustix::fs::minor(rdev)) == preferred.minor
        })
    {
        return Some(matched);
    }

    // 2. Fast path: standard primary render node `/dev/dri/renderD128`.
    let default_node = PathBuf::from("/dev/dri/renderD128");
    if let Ok(meta) = std::fs::metadata(&default_node) {
        return Some((default_node, meta.rdev()));
    }

    // 3. Fallback: lowest-sorted `/dev/dri/renderD*` node present on the system.
    find_render_node_in_dir(Path::new("/dev/dri"), |_| true)
}

fn find_render_node_in_dir(dir: &Path, predicate: impl Fn(u64) -> bool) -> Option<(PathBuf, u64)> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("renderD"))
        })
        .collect();
    candidates.sort();

    for path in candidates {
        if let Ok(meta) = std::fs::metadata(&path) {
            let rdev = meta.rdev();
            if predicate(rdev) {
                return Some((path, rdev));
            }
        }
    }
    None
}

/// Synchronizes Vulkan-driven `zwp_linux_dmabuf_v1` against the active [`VulkanHostContext`]
/// (used on startup and after `GPU_LOST` recovery).
///
/// `wp_linux_drm_syncobj_manager_v1` is intentionally left unadvertised in the nested `winit`
/// backend because nested dev mode runs a `winit` event loop without DRM `calloop` acquire-point
/// blocker sources or `ExplicitSyncPool`.
pub(super) fn sync_vulkan_protocols(state: &mut KylverState, ctx: &VulkanHostContext) -> bool {
    let render_node = probe_nested_drm_render_node(ctx);
    let render_node_rdev = render_node.as_ref().map(|(_, rdev)| *rdev);
    state.init_dmabuf_from_vulkan(ctx.drm_format_modifiers(), None, render_node_rdev)
}

/// Synchronizes [`KylverState`] output geometry and [`NestedInputAdapter`] physical window
/// dimensions against `window.inner_size()`, returning clamped `(width, height)` suitable for
/// `wgpu::Surface` configuration or recreation.
pub(super) fn sync_nested_window_dimensions(
    window: &Window,
    state: &mut KylverState,
    input_adapter: &mut NestedInputAdapter,
) -> (u32, u32) {
    let phys = window.inner_size();
    let width = phys.width.max(1);
    let height = phys.height.max(1);
    input_adapter.set_window_size(width, height);
    let current_phys = state
        .primary_output()
        .map(|out| (out.info.width, out.info.height));
    if current_phys != Some((width, height)) {
        let phys_size = Size::new(
            i32::try_from(width).unwrap_or(i32::MAX),
            i32::try_from(height).unwrap_or(i32::MAX),
        );
        state.resize_output(phys_size);
    }
    (width, height)
}

// Drop the surface before the scene and Vulkan device, on every exit path.
pub(super) struct Graphics {
    pub(super) surface_host: NestedSurfaceHost,
    pub(super) scene: StageBSceneHost,
    pub(super) hdr_scene_target: Option<PooledRenderTarget>,
    pub(super) panel_host: MemfdPanelHost,
    pub(super) recovery: SurfaceRecoveryState,
}

impl Graphics {
    pub(super) fn new(
        window: &Arc<Window>,
        initial_w: u32,
        initial_h: u32,
    ) -> anyhow::Result<Self> {
        let vulkan_ctx = VulkanHostContext::new()
            .context("failed to initialize Stage B VulkanHostContext for nested backend")?;
        let panel_host = MemfdPanelHost::new_internal_texture(vulkan_ctx);
        let scene = StageBSceneHost::new(panel_host.context())
            .context("failed to initialize StageBSceneHost for nested backend")?;
        let surface_host =
            NestedSurfaceHost::new(panel_host.context(), window, initial_w, initial_h)
                .context("failed to create and configure nested wgpu::Surface")?;
        Ok(Self {
            surface_host,
            scene,
            hdr_scene_target: None,
            panel_host,
            recovery: SurfaceRecoveryState::new(),
        })
    }

    /// Recovers the nested Stage B GPU stack after `GPU_LOST`: drops the old `wgpu::Surface`, resets
    /// `StageBSceneHost` + `MemfdPanelHost`, recreates and reconfigures `wgpu::Surface`, re-syncs
    /// Vulkan `zwp_linux_dmabuf_v1` / `linux-drm-syncobj-v1`, flushes deferred shell `frame_done`s,
    /// and broadcasts `gpu_reset` to `kylver-shell`.
    pub(super) fn recover(
        &mut self,
        state: &mut KylverState,
        input_adapter: &mut NestedInputAdapter,
        window: &Arc<Window>,
    ) -> anyhow::Result<()> {
        let Self {
            surface_host,
            scene,
            panel_host,
            hdr_scene_target,
            recovery,
        } = self;
        warn!(target: super::LOG_TARGET, "initiating Stage B nested GPU_LOST recovery");
        // Drop the old surface and HDR scene target first so resources release cleanly before
        // `VkDevice` teardown.
        *hdr_scene_target = None;
        surface_host.drop_surface();

        scene
            .reset_for_gpu_lost(panel_host)
            .context("failed to reset StageBSceneHost and VulkanHostContext after GPU_LOST")?;

        let (width, height) = sync_nested_window_dimensions(window, state, input_adapter);
        surface_host
            .recreate(panel_host.context(), window, (width, height))
            .context("failed to recreate nested wgpu::Surface after GPU_LOST")?;

        let dmabuf_advertised = sync_vulkan_protocols(state, panel_host.context());
        state.shell.flush_frame_dones();
        state.shell.send_gpu_reset();
        state.rune_surfaces.flush_frame_dones();
        state.rune_surfaces.send_gpu_reset();
        recovery.record_gpu_reset();

        info!(target: super::LOG_TARGET,
            adapter = %panel_host.context().capabilities().adapter_name,
            surface_format = ?surface_host.format(),
            dmabuf_advertised,
            resets = recovery.gpu_reset_count(),
            "completed Stage B nested GPU_LOST recovery"
        );
        Ok(())
    }
}
