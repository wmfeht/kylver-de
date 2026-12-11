# Engineering Proposal: Live Primary-GPU Hot-Swap, eGPU Failover & Dynamic VFIO Unbind/Rebind (Stage E)

> [!NOTE]
> **Target baseline:** Stage B single-pass Vulkan/`wgpu` compositor ([stage-b-vulkan-compositor.md](./stage-b-vulkan-compositor.md)) + Stage C multi-monitor / multi-GPU `GpuNodeRuntime` / `OutputRuntime` / `UdevBackend` architecture ([stage-c-multimonitor-scaling-vrr.md](./stage-c-multimonitor-scaling-vrr.md)).
> **Companion roadmap:** [Stage D: HDR, Wide Gamut & Color Management](./stage-d-hdr-color-management.md) — Stage E defines explicit handoff hooks for `DrmHdrController`, `OutputColorPass`, and `wp_color_management_output_v1` across primary-GPU switches and fallbacks.
> **Primary goal:** Enable zero-session-loss live switching of Kylver's primary compositing GPU (iGPU ↔ dGPU ↔ Thunderbolt/USB4 eGPU ↔ emergency `llvmpipe` software fallback) and deterministic, zero-FD-leak GPU detachment/reattachment for dynamic **VFIO PCI passthrough** — while strictly preserving every workspace invariant in [workspace.md](../architecture/workspace.md) and [deny.toml](../../deny.toml).

---

## 1. Executive Summary & Current Baseline (`Stage B` + `Stage C` Foundations)

Most Wayland compositors treat the primary render GPU as an immutable boot-time singleton: hot-unplugging a primary Thunderbolt eGPU crashes the entire desktop session, and attempting to unbind a discrete GPU for a VFIO VM hangs on `-EBUSY` because the compositor (and `systemd-logind`) still hold open `/dev/dri/cardN`, `/dev/dri/renderDN`, `VkDevice`/`VkInstance`, or imported DMA-BUF file descriptors.

Kylver is uniquely positioned to solve this cleanly because **Stage B already built ~85–90% of the compositor-side GPU teardown/rebuild pipeline for `GPU_LOST` recovery**, and **`kylver-shell` + `kylver-settings` run completely GPU-free (`0 MiB` VRAM, CPU-side `memfd` Rune rings)** — meaning the entire desktop chrome survives any GPU swap, surprise eGPU unplug, or `llvmpipe` failover with zero process restarts.

### 1.1 Audited Foundations Ready to Build On (`Stage B` + `Stage C`)

| Subsystem | Verified Existing Baseline | Reference |
| --- | --- | --- |
| **Vulkan DRM Node Matching & Fallback** | [`VulkanHostContext::new_for_drm_node(Option<DrmNodeId>)`](../../crates/kylver-gpu/src/device.rs#L326-L353) already queries `VK_EXT_physical_device_drm` (`AdapterDrmNodes`), probes `VK_EXT_image_drm_format_modifier` (`drm_format_modifiers`), tracks `preferred_drm_node`, and falls back cleanly to software `llvmpipe` or headless `wgpu`. | [device.rs](../../crates/kylver-gpu/src/device.rs) |
| **Full Scene & Cache Teardown (`GPU_LOST`)** | [`StageBSceneHost::reset_for_gpu_lost`](../../crates/kylver-compositor/src/backend/scene.rs#L2465-L2494) already clears `dmabuf_cache`, `shm_cache`, `single_pixel_cache`, `backdrop_blur`, `capture_readback`, `ssd_builder`, `retired_surface_buffers`, `fallback_surfaces`, `window_snapshots`, `crossfades`, `wallpaper_slots`, `intermediate_target`, and `capture_target`, and tracks `deco_ctx_generation`. | [scene.rs](../../crates/kylver-compositor/src/backend/scene.rs), [compositor.rs](../../crates/kylver-gpu/src/compositor.rs#L1345-L1355), [backdrop_blur.rs](../../crates/kylver-gpu/src/backdrop_blur.rs#L707-L710) |
| **Out-of-Process Shell & Settings Survival** | [`MemfdPanelHost::handle_gpu_reset`](../../crates/kylver-gpu/src/panel_host.rs#L1030-L1066) drains `idle_renderers`, detaches per-panel `Renderer`s, rebuilds targets, invalidates `MirrorAtlas`, and bumps `ctx_generation`. [`ShellProtocolState::send_gpu_reset`](../../crates/kylver-compositor/src/shell_protocol.rs#L404-L409) and [`RuneSurfaceState::send_gpu_reset`](../../crates/kylver-compositor/src/rune_surface.rs#L234-L239) prompt GPU-free `kylver-shell` and `kylver-settings` to re-upload full `R8` glyph atlases from CPU memory. | [panel_host.rs](../../crates/kylver-gpu/src/panel_host.rs), [shell_protocol.rs](../../crates/kylver-compositor/src/shell_protocol.rs), [rune_surface.rs](../../crates/kylver-compositor/src/rune_surface.rs) |
| **Dual-Mode Explicit Sync Teardown** | [`ExplicitSyncPool`](../../crates/kylver-gpu/src/explicit_sync.rs#L1584-L1611) already separates **`destroy()`** (`DrainAndDestroy`: graceful `vkDeviceWaitIdle` for planned teardown) from **`reset_for_gpu_lost()`** (`GpuLostNonBlocking`: non-blocking fence poll for hung/removed GPUs). [`PendingReleaseSyncQueue::signal_all_and_clear`](../../crates/kylver-compositor/src/syncobj.rs#L514-L520) guarantees waiting clients never deadlock. | [explicit_sync.rs](../../crates/kylver-gpu/src/explicit_sync.rs), [syncobj.rs](../../crates/kylver-compositor/src/syncobj.rs) |
| **DRM Recovery & Software Scanout Fallback** | [`recover_drm_gpu_lost`](../../crates/kylver-compositor/src/backend/drm.rs#L2363-L2392) orchestrates sync teardown, `scanout_swapchain.clear()`, `cpu_fallback.clear()`, `client_fb_cache.clear()`, `overlay_fb_cache.clear()`, `gbm_swapchain.reset_buffers()`, `init_dmabuf_from_vulkan`, and `update_drm_syncobj_device`. [`ScanoutCpuFallback`](../../crates/kylver-gpu/src/scanout_target.rs#L267) + `CpuDumbRing` already render `llvmpipe` frames onto bare-metal KMS dumb buffers. | [drm.rs](../../crates/kylver-compositor/src/backend/drm.rs), [scanout_target.rs](../../crates/kylver-gpu/src/scanout_target.rs) |
| **Stage C Multi-GPU & Hotplug Seam** | [Stage C](./stage-c-multimonitor-scaling-vrr.md) (`WP-C6`–`WP-C7`) decomposes `DrmRuntime` into `DrmBackendRuntime -> HashMap<DrmNode, GpuNodeRuntime> -> HashMap<crtc::Handle, OutputRuntime>`, wires `UdevBackend` into `calloop`, adds cross-GPU `DRM_FORMAT_MOD_LINEAR` PRIME blit & per-surface `DmabufFeedback` tranches, and introduces zero-output survival (`OutputId::FALLBACK`). | [stage-c-multimonitor-scaling-vrr.md](./stage-c-multimonitor-scaling-vrr.md) |

### 1.2 Concrete Inventory of Missing Pieces & Audited Blockers

A line-by-line audit of `crates/kylver-gpu` and `crates/kylver-compositor` reveals **eight concrete gaps** that prevent live primary-GPU hot-swap, eGPU failover, and leak-free VFIO unbind today:

| # | Gap / Code-Verified Blocker | Exact Location | Why It Breaks Hot-Swap or VFIO Unbind |
| --- | --- | --- | --- |
| **1** | **Process-wide `Gpu::instance()` singleton pins `VkInstance` & `/dev/dri/renderDN` forever** | [device.rs#L483](../../crates/kylver-gpu/src/device.rs#L483), [device.rs#L629](../../crates/kylver-gpu/src/device.rs#L629) | Calling `Gpu::instance()` caches a `wgpu::Instance` (`VkInstance`) inside Rune's process-wide `OnceLock` that is never destroyed. Mesa/NVIDIA Vulkan ICDs hold `/dev/dri/renderDN` / `/dev/nvidia*` FDs open on `VkInstance` physical devices (causing VFIO `unbind` to fail with `-EBUSY`) and fail to enumerate newly hot-plugged eGPUs or re-bound VFIO cards without a fresh `vkCreateInstance`. |
| **2** | **Overlapping old & new `VkDevice` lifetimes during reset** | [panel_host.rs#L1041-L1063](../../crates/kylver-gpu/src/panel_host.rs#L1041-L1063), [scene.rs#L2484-L2492](../../crates/kylver-compositor/src/backend/scene.rs#L2484-L2492) | `MemfdPanelHost::handle_gpu_reset` opens `next_ctx` *before* dropping `self.ctx` and old panel targets. Worse, `StageBSceneHost::reset_for_gpu_lost` leaves `SceneCompositor::gpu` (`GpuState` + `SsdRenderer`) and `DecorationRenderHost::{renderer, gradient_pipeline}` alive on the **old** `wgpu::Device` until *after* `panel_host.handle_gpu_reset()` returns — preventing the old `VkDevice` refcount from hitting `0` before the new device opens. |
| **3** | **Immutable `preferred_drm_node` & `PanelTargetMode`** | [device.rs#L470-L474](../../crates/kylver-gpu/src/device.rs#L470-L474), [panel_host.rs#L1041-L1045](../../crates/kylver-gpu/src/panel_host.rs#L1041-L1045) | Neither `VulkanHostContext::recreate()` nor `MemfdPanelHost::handle_gpu_reset()` accepts a new `Option<DrmNodeId>`, nor do they adapt `PanelTargetMode` when failing over from hardware Vulkan (`DmabufOrPixels`) to software `llvmpipe` (`InternalTexture`) and upgrading back when a hardware GPU returns. |
| **4** | **No `LibSeatSession::close(fd)` release for `systemd-logind` / `seatd`** | [drm.rs#L904-L912](../../crates/kylver-compositor/src/backend/drm.rs#L904-L912) | Under `systemd-logind`, `LibSeatSession::open` issues `TakeDevice`, meaning `logind` itself holds an open `/dev/dri/cardN` FD until `LibSeatSession::close(owned_fd)` (`ReleaseDevice`) is called. Merely dropping `DrmDeviceFd` leaves `logind` pinning the card and breaks VFIO unbind. |
| **5** | **No primary-GPU removal handling, failover election, or `DrmEvent::Error` fatal classification** | [drm.rs#L1220-L1222](../../crates/kylver-compositor/src/backend/drm.rs#L1220-L1222) | Stage C handles `UdevEvent::Removed` for *secondary* `GpuNodeRuntime`s only. Removing `primary_gpu_node` has no failover election (next hardware GPU → `llvmpipe`), and `DrmEvent::Error(err)` only logs a warning rather than triggering immediate failover on `ENODEV`/`EIO`. |
| **6** | **No pre-unbind VFIO IPC handshake or `DetachedForVfio` blocklist** | [ipc.rs](../../crates/kylver-protocol/src/ipc.rs) | VFIO scripts need a synchronous `kylverctl gpu prepare-detach <card\|pci>` barrier that migrates off the target GPU, verifies zero lingering FDs via `/proc/self/fd`, and blocklists the PCI/DRM device so `kylver` does not immediately re-open it on transient `udev` events while binding `vfio-pci`. |
| **7** | **Destructive `zwp_linux_dmabuf_v1` global replacement & zero stale-modifier grace window** | [state.rs#L862-L879](../../crates/kylver-compositor/src/state.rs#L862-L879), [state.rs#L4415-L4424](../../crates/kylver-compositor/src/state.rs#L4415-L4424), [scene.rs#L3142-L3149](../../crates/kylver-compositor/src/backend/scene.rs#L3142-L3149) | `init_dmabuf` immediately calls `destroy_global` + `create_global_with_default_feedback`, breaking already-connected clients that do not re-bind after `wl_registry::global_remove`. And during client swapchain reallocation, failed imports in `scene.rs:3142` return `None` (causing blank/flashing windows instead of holding a last-good snapshot during a bounded grace window). |
| **8** | **Stale `DrmDeviceFd` clones in `DrmSyncPoint` & no `wp_linux_drm_syncobj_manager_v1` teardown** | [state.rs#L926-L959](../../crates/kylver-compositor/src/state.rs#L926-L959), [syncobj.rs#L580-L691](../../crates/kylver-compositor/src/syncobj.rs#L580-L691) | Cached `DrmSyncobjCachedState` and `StoredSurfaceSyncPoints` retain `DrmSyncPoint`s holding cloned `DrmDeviceFd`s of the *old* GPU even after `update_drm_syncobj_device(new_fd)`. Also, `KylverState` lacks a teardown path (`DrmSyncobjState::into_global()` + `remove_global`) when failing over to zero-hardware-GPU `llvmpipe`. |

---

## 2. Target Architecture & Primary-GPU Swap State Machine

Every primary-GPU transition — whether planned (`kylverctl gpu switch-primary`, `kylverctl gpu prepare-detach`) or unplanned (`UdevEvent::Removed`, `DrmEvent::Error(ENODEV)`, `VK_ERROR_DEVICE_LOST`) — funnels through a **single, deterministic, non-reentrant `GpuSwapCoordinator`** inside `DrmBackendRuntime`.

The central invariant is **Strict Two-Phase Barrier Separation**:
1. **Phase 1 (Quiesce & Zero-Leak Teardown)** drops *every* Vulkan, `wgpu`, Rune, explicit-sync, DMA-BUF, GBM, DRM, and `libseat` handle referencing the outgoing GPU — **including the owned `wgpu::Instance`** — until strong reference counts hit `0`, before Phase 2 starts.
2. **Phase 2 (Elect & Rebuild)** constructs a fresh owned `wgpu::Instance` + `VulkanHostContext` on the elected target `Option<DrmNodeId>` (another hardware GPU or `llvmpipe`), rebuilds host pipelines/panels/outputs, and re-classifies every surviving `OutputRuntime` scanout tier.
3. **Phase 3 (Protocol Migration & Resume)** migrates `zwp_linux_dmabuf_v1` feedback (`main_device`), updates or retires `wp_linux_drm_syncobj_manager_v1`, notifies `kylver-shell` / `kylver-settings` (`gpu_reset`), opens a bounded stale-modifier grace window, and resumes per-output frame pacing.

```mermaid
flowchart TD
    subgraph Triggers["0. Swap / Failover Triggers"]
        T_IPC["IPC: kylverctl gpu switch-primary CARD\n(Planned Graceful Switch)"]
        T_VFIO["IPC: kylverctl gpu prepare-detach CARD_OR_PCI\n(Planned VFIO Quiesce + Blocklist)"]
        T_UDEV["UdevEvent::Removed(primary_node)\n(Surprise Thunderbolt eGPU Unplug)"]
        T_LOST["VK_ERROR_DEVICE_LOST / DrmEvent::Error(ENODEV)\n(Runtime Hang or Surprise Link Drop)"]
    end

    subgraph P1["1. Phase 1 — Quiesce & Zero-Leak Teardown (Strict Drop Order)"]
        Q_Gate["Enter GpuSwapPhase::Quiescing\nPause frame scheduling; select TeardownMode:\nGraceful (DrainAndDestroy) vs Surprise (NonBlocking)"]
        Q_Sync["1a. Drain & clear ALL explicit sync\n• PendingReleaseSyncQueue::signal_all_and_clear()\n• Clear DrmSyncobjCachedState + StoredSurfaceSyncPoints\n• ExplicitSyncPool::destroy() or reset_for_gpu_lost()"]
        Q_Out["1b. Quiesce affected & surviving OutputRuntimes\n• Reset DrmCtmController + Stage D DrmHdrController on detaching GPU\n• Drop current_frame/pending_frame, ScanoutSwapchain, GbmSwapchain\n• Clear client_fb_cache, overlay_fb_cache, CpuDumbRing"]
        Q_Scene["1c. Drop ALL old VkDevice / wgpu::Device holders\n• StageBSceneHost::release_gpu_resources() (SceneCompositor, DecoHost,\n  Blur, Capture, DmabufImportCache, ShmCache, intermediate targets)\n• MemfdPanelHost::release_gpu_resources() -> drop VulkanHostContext\n• Drop owned wgpu::Instance -> vkDestroyInstance()!"]
        Q_Det["1d. If detaching/removed GPU:\n• Unregister calloop drm_notifier token\n• Drop GpuNodeRuntime (DrmDevice, GbmDevice, Exporter, Outputs)\n• Assert WeakDrmDeviceFd::upgrade().is_none()\n• session.close(session_fd) -> logind ReleaseDevice\n• Run /proc/self/fd zero-leak audit"]
        Q_Gate --> Q_Sync --> Q_Out --> Q_Scene --> Q_Det
    end

    subgraph P2["2. Phase 2 — Primary Election & Host Rebuild"]
        E_Pick["Elect next primary target:\n1. Explicit requested DrmNodeId (if online & unblocked)\n2. Boot VGA / iGPU hardware node\n3. Any surviving hardware DRM node with Vulkan\n4. None -> Software llvmpipe emergency fallback"]
        R_Ctx["2a. Fresh wgpu::Instance + VulkanHostContext::open_for_drm_node(target)\n(Zero stale VkInstance physical-device cache)"]
        R_Host["2b. Rebuild MemfdPanelHost (adaptive PanelTargetMode)\n+ StageBSceneHost::rebuild_gpu_resources(ctx)\n+ ExplicitSyncPool::new(ctx)\n+ Bump ctx_generation"]
        R_Tier["2c. Re-classify every surviving OutputRuntime\n• output.gpu == new_primary -> Same-GPU Tiled ScanoutSwapchain\n• output.gpu != new_primary & HW -> Cross-GPU Linear PRIME Blit\n• new_primary == llvmpipe -> CpuDumbRing + ScanoutCpuFallback\n• Re-apply DrmCtmController & Stage D DrmHdrController"]
        E_Pick --> R_Ctx --> R_Host --> R_Tier
    end

    subgraph P3["3. Phase 3 — Wayland Protocol Migration & Resume"]
        W_Dma["3a. zwp_linux_dmabuf_v1 migration\n• HW -> HW: push new DmabufFeedback (new main_device) to all live\n  surfaces + two-phase default-global rollover\n• HW -> llvmpipe: disable/destroy dmabuf global\n• Start Stale-Modifier Grace Window (500 ms / 30 frames)"]
        W_Sync["3b. wp_linux_drm_syncobj_manager_v1 migration\n• HW -> HW: update_drm_syncobj_device(new_primary_drm_fd)\n• HW -> llvmpipe: into_global() + remove_global()\n• llvmpipe -> HW: re-advertise init_drm_syncobj()"]
        W_Shell["3c. Notify GPU-free Rune clients & resume\n• shell.send_gpu_reset() + rune_surfaces.send_gpu_reset()\n• Reply to pending IPC (prepare-detach / switch-primary)\n• Transition -> GpuSwapPhase::Active; mark all outputs needs_redraw"]
        W_Dma --> W_Sync --> W_Shell
    end

    T_IPC --> Q_Gate
    T_VFIO --> Q_Gate
    T_UDEV --> Q_Gate
    T_LOST --> Q_Gate
    Q_Det --> E_Pick
    R_Tier --> W_Dma
```

### Preserved Workspace Invariants

1. **`kylver-core` remains 100% pure** (`unsafe_code = "deny"`, zero Smithay / Vulkan / Rune): Primary-GPU election policy, PCI/DRM blocklist state, and swap state-machine transitions live as pure, deterministic state helpers (either in `kylver-core` or a pure policy module inside `kylver-compositor`, with zero GPU/Smithay coupling).
2. **`kylver-shell` and `kylver-settings` remain 0 MiB GPU memory:** Neither binary touches Vulkan, DRM, or EGL; both recover instantaneously from every GPU switch via the existing `gpu_reset` full-atlas re-upload event over `kylver_shell_v1` / `kylver_rune_surface_v1`.
3. **`kylver-ssd` remains Smithay/Vulkan-free:** Zero changes needed in `kylver-ssd`; `ssd_builder.invalidate_all()` already triggers clean CPU-to-GPU re-upload on the new `VulkanHostContext`.
4. **All GPU `unsafe` remains quarantined inside `kylver-gpu`:** Owned `wgpu::Instance` creation, `open_with_callback`, and Vulkan external-memory teardown stay strictly inside `crates/kylver-gpu/src/device.rs` (with `#[expect(unsafe_code, reason = "...")]` and `// SAFETY:` comments). `drm.rs`, `scene.rs`, `syncobj.rs`, and the `/proc/self/fd` auditor remain **100% safe Rust** (`unsafe_code = "deny"`).
5. **`deny.toml` stays clean:** Zero new external dependencies required (`rustix`, `smithay 0.7`, `ash`, `wgpu`, `serde` already cover every syscall and protocol).

---

## 3. Key Technical Design Decisions & Subsystems

### 3.1 Parameterized `VulkanHostContext::switch_drm_node` & Zero-Leak FD Teardown

Achieving true VFIO `unbind` without `-EBUSY` requires eliminating **every single hidden FD reference** across four independent layers: `VkInstance`/`VkDevice`, `wgpu` resource clones, Smithay `DrmDeviceFd` clones, and `systemd-logind`/`libseat`.

#### 1. Replace `Gpu::instance()` Singleton with an Owned, Droppable `wgpu::Instance`
In [device.rs#L483](../../crates/kylver-gpu/src/device.rs#L483) and [device.rs#L629](../../crates/kylver-gpu/src/device.rs#L629), `VulkanHostContext` currently calls `let instance = Gpu::instance();`. Because `Gpu::instance()` returns a clone from Rune's process-wide `OnceLock`, that `VkInstance` is **immortal for the lifetime of the `kylver` process**.

- **Why this is fatal for both VFIO and eGPU hotplug:**
  1. Mesa RADV/ANV and NVIDIA Vulkan ICDs open `/dev/dri/renderDN` (and `/dev/nvidia0` / `/dev/nvidiactl`) during `vkEnumeratePhysicalDevices` and can keep FDs attached to `VkPhysicalDevice` objects until `vkDestroyInstance`.
  2. Vulkan ICDs snapshot the physical device list at `vkCreateInstance` time; a newly hot-plugged Thunderbolt eGPU or newly re-bound VFIO GPU often will not appear in `instance.enumerate_adapters(...)` on an old `wgpu::Instance`.
- **The Fix (Zero Rune Changes Required):**
  - `rune::render::Gpu::try_from_wgpu(instance, adapter, device, queue)` and `Gpu::try_new(instance, None)` already accept an owned `wgpu::Instance` by value!
  - Inside `VulkanHostContext::try_init_vulkan_interop` (already serialized by `VULKAN_INIT_LOCK` at [device.rs#L29](../../crates/kylver-gpu/src/device.rs#L29)), construct a **fresh owned `wgpu::Instance`**:
    ```rust
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        flags: wgpu::InstanceFlags::empty(),
        backend_options: wgpu::BackendOptions::default(),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
    });
    ```
  - Pass that owned `instance` into `Gpu::try_from_wgpu` (and similarly in `try_init_headless_fallback_locked`).
  - When `VulkanHostContext` is dropped in Phase 1 (after all `wgpu::Device` / `Texture` / `Buffer` / `RenderPipeline` children are dropped), `Gpu` drops the sole `wgpu::Instance` → `wgpu_hal::vulkan::Instance::drop` calls **`vkDestroyInstance`**, closing every ICD-held `/dev/dri/renderDN` FD and clearing stale physical-device caches!

#### 2. Strict Two-Phase `VulkanHostContext` & `MemfdPanelHost` Lifecycle API
Replace single-step overlapping replacement with explicit **Phase 1 release** and **Phase 2 open** methods:

```rust
// crates/kylver-gpu/src/device.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VulkanNodePolicy {
    /// Prefer the specified DRM card/render node; fail if unavailable (no silent fallback to a
    /// detaching/wrong GPU during an explicit switch!).
    RequireDrmNode(DrmNodeId),
    /// Prefer the specified DRM node, falling back to any non-excluded hardware GPU, then llvmpipe.
    PreferDrmNode {
        target: DrmNodeId,
        /// DRM nodes explicitly excluded from fallback (e.g. a card being detached for VFIO).
        excluded: &'static [DrmNodeId], // dynamically passed as &[DrmNodeId] in method signature
    },
    /// Force CPU software Vulkan (`llvmpipe` / `DeviceType::Cpu`) when zero hardware GPUs remain.
    ForceSoftwareFallback,
}
```

And concrete two-phase methods across `kylver-gpu` and `StageBSceneHost`:
- **`StageBSceneHost::release_gpu_resources(&mut self)`** (in [scene.rs](../../crates/kylver-compositor/src/backend/scene.rs)):
  - Explicitly drops **every** `wgpu::Device`-owning member before `VulkanHostContext` drops:
    1. `dmabuf_cache.clear()`, `shm_cache.clear()`, `single_pixel_cache.clear()`, `backdrop_blur.invalidate()`, `capture_readback.reset_for_gpu_lost()`, `ssd_builder.invalidate_all()`, `retired_surface_buffers.clear()`, `fallback_surfaces.clear()`, `window_snapshots.clear()`, `crossfades.clear()`, `wallpaper_slots = [None, None]`, `intermediate_target = None`, `capture_target = None`, `output_color_pass = None` (Stage D hook).
    2. **`self.compositor.release_gpu_resources()`** — converts `SceneCompositor::gpu` from `GpuState` to `Option<GpuState>` and drops `self.gpu = None` + `self.ssd.reset()` *immediately* (fixing today's bug where `SceneCompositor::gpu` stayed alive until after `panel_host.handle_gpu_reset()`!).
    3. **`self.decoration_host.release_gpu_resources()`** — converts `DecorationRenderHost::{renderer, gradient_pipeline}` to `Option<...>` and drops them *immediately* alongside `self.clear()`.
- **`MemfdPanelHost::release_gpu_resources(&mut self)`** (in [panel_host.rs](../../crates/kylver-gpu/src/panel_host.rs)):
  - Converts `self.ctx: VulkanHostContext` into `self.ctx: Option<VulkanHostContext>` (with safe accessor returning `Result<&VulkanHostContext, GpuError::DeviceLost>` when parked in `None` between Phase 1 and Phase 2).
  - Clears `self.idle_renderers`, sets `panel.renderer = None`, `panel.target = None`, `panel.last_output = None` (dropping all exported DMA-BUF FDs!), `panel.pending_commit = None`, invalidates `panel.atlas`, and drops **`self.ctx = None`** — forcing immediate `vkDeviceWaitIdle` (on graceful path) + `vkDestroyDevice` + `vkDestroyInstance`!
- **`MemfdPanelHost::rebuild_for_drm_node(&mut self, target: VulkanNodeSelection, mode: PanelTargetMode) -> Result<(), GpuError>`**:
  - Opens the replacement `VulkanHostContext` on the newly elected target (passing `excluded_nodes: &[DrmNodeId]` so `select_vulkan_adapter_index` **never** accidentally falls back onto the GPU being detached for VFIO!).
  - Updates `self.target_mode = mode` (`DmabufOrPixels` on hardware Vulkan; `InternalTexture` on `llvmpipe` fallback), allocates fresh panel targets on the new device, increments `self.ctx_generation`, and marks all panels `needs_rerender = true`.
- **`StageBSceneHost::rebuild_gpu_resources(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError>`**:
  - Re-initializes `SceneCompositor`, `DecorationRenderHost`, and (when Stage D is present) `OutputColorPass` against the new `ctx`, updating `self.deco_ctx_generation`.

#### 3. Complete `DrmDeviceFd` + `LibSeatSession::close` Release Pattern (100% Safe Rust)
In Stage C's `GpuNodeRuntime` ([drm.rs](../../crates/kylver-compositor/src/backend/drm.rs)), opening `/dev/dri/cardN` MUST separate the **`libseat` ownership FD** from the cloned working `DrmDeviceFd`:

```rust
// On GpuNodeRuntime creation:
let session_fd: OwnedFd = session.open(&gpu_path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)?;
// Duplicate via F_DUPFD_CLOEXEC — shares the exact same open file description & DRM master!
let work_fd: OwnedFd = session_fd.as_fd().try_clone_to_owned()?;
let drm_fd = DrmDeviceFd::new(DeviceFd::from(work_fd));
let weak_drm_fd: WeakDrmDeviceFd = drm_fd.downgrade();
```

On `GpuNodeRuntime` teardown (`UdevEvent::Removed` or `prepare-detach`):
1. Unregister `drm_notifier` from `calloop` (`loop_handle.remove(gpu.drm_notifier_token)`), dropping `DrmDeviceNotifier`'s internal `DrmDeviceFd`.
2. Reset per-CRTC KMS blobs (`ctm.reset(&drm, crtc)` and Stage D `hdr.reset(&drm, crtc)`) and `hw_cursor.release()` while `drm` is still open (skipped silently on `ENODEV` during surprise unplug).
3. Drop all `OutputRuntime`s (dropping `drm_surface`, `gbm_swapchain`, `scanout_swapchain`, `cpu_dumb_ring`, `hw_cursor`, `current_frame`, `pending_frame`, `overlay_fb_cache`).
4. Drop `client_fb_cache`, `exporter`, `gbm`, `drm`, and `drm_fd`.
5. **Verify zero leaked Smithay FD clones:** assert/check `weak_drm_fd.upgrade().is_none()`! (If non-`None`, log an error naming the leak before proceeding.)
6. **Release `systemd-logind` / `seatd` device lock:** call `session.close(session_fd)` — which sends `ReleaseDevice` over D-Bus to `systemd-logind` (or `libseat_close_device` to `seatd`) and closes `session_fd`.

#### 4. `/proc/self/fd` Self-Audit Helper (100% Safe Rust)
Add a lightweight `audit_open_gpu_fds(target_card: DrmNodeId, target_render: Option<DrmNodeId>, pci_addr: Option<&str>) -> Vec<LeakedFdInfo>` helper in `crates/kylver-compositor/src/gpu_hotswap.rs`:
- Reads `/proc/self/fd` via `std::fs::read_dir` + `std::fs::read_link` + `std::fs::metadata` (`st_rdev` major/minor matching `target_card` or `target_render`, plus link targets matching `/dev/dri/*`, `/dev/nvidia*`, or `anon_inode:dmabuf`).
- Used both at runtime in `kylverctl gpu prepare-detach` (returning structured proof that `kylver` holds **0** FDs on the card before the caller runs `vfio-pci` unbind!) and in automated CI tests!

---

### 3.2 Planned VFIO Pre-Unbind Handshake vs. Surprise eGPU Removal

Real-world Linux VFIO setups fail on Wayland for two reasons: (1) compositors lack an explicit pre-unbind quiesce command, and (2) even if a card is released, the compositor's `udev` listener immediately re-opens it during driver transition.

#### 1. New `kylverctl gpu` IPC & CLI Surface (`kylver-protocol` + `kylverctl`)

Extend [`ControlRequest`](../../crates/kylver-protocol/src/ipc.rs#L514) with `ControlRequest::Gpu { command: GpuCommand }`:

| CLI Command | IPC Variant | Semantics |
| --- | --- | --- |
| `kylverctl gpu list [--json]` | `GpuCommand::List` | Lists all discovered DRM GPUs: `card_path` (`/dev/dri/card0`), `render_path`, `pci_address` (`0000:01:00.0`), `driver`, `adapter_name`, `role` (`Primary` / `Secondary` / `DetachedForVfio` / `SoftwareFallback`), attached outputs, and active scanout tier. |
| `kylverctl gpu switch-primary <card\|pci\|software>` | `GpuCommand::SwitchPrimary { target }` | Synchronously runs the full 3-phase hot-swap onto the requested GPU (or `software` for testing/forced `llvmpipe`), returning `{ previous_primary, new_primary, swap_duration_ms, migrated_outputs }`. Refuses to switch to a `DetachedForVfio` card. |
| `kylverctl gpu prepare-detach <card\|pci> [--force]` | `GpuCommand::PrepareDetach { target, force }` | **VFIO Pre-Unbind Barrier:** (1) Marks `target` as **`DetachedForVfio`** (added to `detached_pci_blocklist`); (2) if `target == primary_gpu_node`, elects and hot-swaps primary to the best remaining GPU (or `llvmpipe` if `--force` and zero other hardware GPUs exist); (3) migrates any workspaces off displays wired to `target` (falling back to `OutputId::FALLBACK` if last display); (4) tears down `GpuNodeRuntime`, drops `WeakDrmDeviceFd`, calls `session.close(session_fd)`, evicts compositor-held DMA-BUFs from `target`; (5) runs `/proc/self/fd` audit and returns `{ released: bool, kylver_remaining_fds: Vec<...>, external_client_pids_hint: Vec<u32> }`. |
| `kylverctl gpu attach <card\|pci> [--make-primary]` | `GpuCommand::Attach { target, make_primary }` | Removes `target` from `detached_pci_blocklist`, probes `/dev/dri/cardN` via `session.open`, rebuilds `GpuNodeRuntime` + connectors, and optionally promotes `target` back to primary render GPU (`--make-primary`). |

**Example `libvirt` QEMU hook (`/etc/libvirt/hooks/qemu`):**
```bash
# On VM prepare/begin (as user session or via KYLVER_SOCKET):
kylverctl gpu prepare-detach 0000:01:00.0 --json   # blocks until released == true (0 kylver FDs!)
virsh nodedev-detach pci_0000_01_00_0              # unbinds amdgpu/nvidia -> binds vfio-pci cleanly!

# On VM release/end:
virsh nodedev-reattach pci_0000_01_00_0            # rebinds host GPU driver
kylverctl gpu attach 0000:01:00.0 --make-primary   # restores displays & optional primary rendering
```

#### 2. Planned Detach vs. Surprise eGPU Removal (`UdevEvent::Removed` / `VK_ERROR_DEVICE_LOST`)

| Dimension | Planned Switch / `prepare-detach` | Surprise eGPU Unplug (`UdevEvent::Removed` / `ENODEV` / `DEVICE_LOST`) |
| --- | --- | --- |
| **Explicit Sync Teardown** | `ExplicitSyncPool::destroy()` (`DrainAndDestroy`: waits bounded timeout `<= 100 ms` on in-flight GPU fences so no rendering is mid-DMA during PCIe unbind). | `ExplicitSyncPool::reset_for_gpu_lost()` (`GpuLostNonBlocking`: **never** calls `vkDeviceWaitIdle` on a physically vanished PCIe device, preventing kernel `D`-state hang!). |
| **KMS Blob & Cursor Cleanup** | Explicitly runs `ctm.reset()`, Stage D `hdr.reset()`, `hw_cursor.release()`, and blanking atomic commit on detaching outputs. | Skips blocking KMS ioctls if `ENODEV`/`EIO` already observed; drops handles cleanly without hanging. |
| **Re-Attach Behavior** | Card stays in `detached_pci_blocklist` (`DetachedForVfio`) across `udev` add/change events until explicit `kylverctl gpu attach`. | Not blocklisted — re-plugging the Thunderbolt cable emits `UdevEvent::Added`, automatically restoring `GpuNodeRuntime`, monitors, and (if configured `auto_promote_egpu = true`) optionally promoting it back to primary after a **500 ms Thunderbolt settle debounce**. |
| **Trigger Deduplication** | Single synchronous IPC step; rejects concurrent swap requests with `GpuSwapInProgress`. | Surprise unplug often fires **three signals within 10 ms**: `VK_ERROR_DEVICE_LOST` on render, `DrmEvent::Error(ENODEV)` on page-flip, and `UdevEvent::Removed` on `udev`. `GpuSwapCoordinator` coalesces all three via `(gpu_node, swap_epoch)` so failover executes **exactly once**! |

#### 3. Deterministic Primary-GPU Election Policy
When `primary_gpu_node` is removed or detached without an explicit target, elect the replacement in strict priority order:
1. User-configured fallback priority list in `monitors.toml` (`[gpu] primary_order = ["0000:00:02.0", "0000:01:00.0"]`).
2. Surviving hardware DRM card with `boot_vga == 1` (typically the laptop iGPU — guarantees internal `eDP-1` gets same-GPU tiled scanout and low power).
3. Surviving hardware DRM card with the most active connected displays (minimizing cross-GPU PRIME blit bandwidth).
4. Any remaining surviving hardware Vulkan-capable DRM card.
5. **`None` → Emergency Software `llvmpipe` Fallback** (keeps the session, windows, `kylver-shell`, and TTY displays alive via `ScanoutCpuFallback` + `CpuDumbRing` even when **zero** hardware GPUs remain!).

---

### 3.3 `zwp_linux_dmabuf_v1` `main_device` Migration & Stale-Modifier Grace Window

When the primary Vulkan device changes (e.g., AMD dGPU `renderD129` → Intel iGPU `renderD128`), the set of sampleable `(fourcc, modifier)` pairs changes completely: AMD DCC tiled modifiers (`0x02...`) cannot be imported by Intel ANV, and NVIDIA block-linear modifiers (`0x03...`) cannot be imported by AMD RADV.

#### 1. Smithay 0.7 `zwp_linux_dmabuf_v1` Migration Strategy (Zero Fork)
Per [state.rs#L862-L879](../../crates/kylver-compositor/src/state.rs#L862-L879), Kylver currently calls `destroy_global` + `create_global_with_default_feedback` on every `GPU_LOST`. While tolerable when the same GPU comes back with identical modifiers, destroying the global immediately on a live GPU switch breaks already-connected Wayland clients that do not re-bind globals on `wl_registry::global_remove`.

In **Smithay 0.7**, `DmabufState` exposes:
- `SurfaceDmabufFeedbackState::from_states` + `SurfaceDmabufFeedbackState::set_feedback(&new_feedback)` (pushes atomic `format_table` + `main_device` + `tranche_*` + `done` to every live surface's `zwp_linux_dmabuf_feedback_v1` without removing the global!).
- `DmabufHandler::new_surface_feedback(&mut self, surface, global)` (overrides the initial feedback sent to any *new* surface created on an existing global!).
- `DmabufState::disable_global` + delayed `DmabufState::destroy_global` (safe two-phase rollover for newly connecting clients and v3 clients, since Smithay 0.7's `DmabufGlobal` caches its initial `default_feedback` at creation time).

**Stage E Protocol Rules:**
- **Hardware GPU A → Hardware GPU B:**
  1. Build `new_default_feedback` with `main_device = new_primary_render_node.dev_id()` and `formats = vulkan_dmabuf_formats(new_ctx.drm_format_modifiers())` (plus per-surface `SCANOUT` / cross-GPU `DRM_FORMAT_MOD_LINEAR` tranches per Stage C Section 3.2).
  2. Store `current_default_feedback` on `KylverState` so `DmabufHandler::new_surface_feedback` **always** returns the live GPU's feedback (even for clients still holding the previous `DmabufGlobal` proxy!).
  3. Iterate every live `wl_surface` (toplevels, popups, subsurfaces, XWayland surfaces) and call `SurfaceDmabufFeedbackState::set_feedback(&surface_feedback)` — Mesa EGL (`>= 22.0`), Mesa Vulkan WSI (`>= 22.3`), and `egl-wayland2` immediately receive `main_device` + `tranche_target_device` + `done` and reallocate their swapchains with linear or new-GPU-compatible modifiers!
  4. Perform a **graceful two-phase global rollover** for future newly connecting clients (who call `get_default_feedback` or bind v3): call `dmabuf_state.disable_global::<Self>(&dh, old_global)` (hiding it from new `wl_registry` binds while keeping existing client proxies 100% functional!), create the new `DmabufGlobal` with `new_default_feedback`, and defer `destroy_global` on retired globals for a generous grace interval (e.g., 5 seconds or once no client references remain).
- **Hardware GPU → Software `llvmpipe` Fallback (`formats.is_empty()`):**
  - Disable and retire `dmabuf_global` (just as [state.rs#L896-L903](../../crates/kylver-compositor/src/state.rs#L896-L903) already handles empty modifier lists, upgraded to `disable_global` first so in-flight `create_params` requests never trigger fatal `invalid_object` disconnects). Clients fall back to `wl_shm` where supported.
- **Software `llvmpipe` → Hardware GPU (e.g., VFIO Rebind / eGPU Replug):**
  - Advertise a fresh `DmabufGlobal` via `create_global_with_default_feedback`.

#### 2. In-Flight Stale-Modifier Grace Window (Zero Crashes, Zero Blank Flicker)
Between the microsecond the compositor switches to GPU B and the ~1–5 frames it takes Mesa EGL/Vulkan clients to process `zwp_linux_dmabuf_feedback_v1::done` and reallocate buffers, clients will submit in-flight `wl_buffer`s allocated with GPU A's incompatible tiled modifier!

Per the `zwp_linux_dmabuf_v1` specification: *"when the underlying graphics stack fails to deliver the promise, because of e.g. a device hot-unplug which raises internal errors, after the `wl_buffer` has been successfully created the compositor **must not** raise protocol errors to the client when dmabuf import later fails."*

**Concrete Handling in `KylverState` & `StageBSceneHost`:**
1. **`DmabufHandler::dmabuf_imported` ([state.rs#L4415](../../crates/kylver-compositor/src/state.rs#L4415)):**
   - Check `(dmabuf.format().code, dmabuf.format().modifier)` against the active `VulkanHostContext::drm_format_modifiers()` (sampleable set) AND reject buffers when in `llvmpipe` mode or when a modifier is known-unimportable on the new GPU.
   - For asynchronous `zwp_linux_buffer_params_v1::create`, call `notifier.failed()` cleanly (clients like Mesa/Vulkan handle `failed` by re-reading feedback and falling back to `DRM_FORMAT_MOD_LINEAR` or `wl_shm` without crashing!).
   - For `create_immed` (where protocol forbids failing asynchronously with `failed`), accept creation cleanly and handle import failure gracefully at render time without emitting a Wayland protocol error.
2. **Stale-Modifier Grace Window in `StageBSceneHost` (`500 ms` or `30 frames` post-swap):**
   - Before Phase 1 clears `dmabuf_cache`, capture a lightweight CPU/sRGB placeholder or retain the last-known solid fallback rect (and, for planned switches, optionally snapshot visible window thumbnails on the *outgoing* GPU into CPU RAM or `ShmTextureCache` if `< 40 ms` budget allows — configurable, off on surprise unplug!).
   - When `dmabuf_cache.get_or_import` fails on an in-flight stale-modifier buffer at [scene.rs#L3142](../../crates/kylver-compositor/src/backend/scene.rs#L3142):
     - **Do NOT kill the client** and **do NOT stall frame callbacks**.
     - Immediately release the incompatible `wl_buffer` (`wl_buffer::release` + signal its explicit-sync release point!) and send `wl_surface.frame` so the client's swapchain advances and allocates against the new `DmabufFeedback` on the very next frame!
     - Re-emit `SurfaceDmabufFeedbackState::set_feedback` once (rate-limited) if the client hasn't acknowledged the new generation yet.
     - During the grace window, render either the cached pre-swap CPU snapshot (on planned swap) or a themed surface placeholder with SSD chrome intact — eliminating harsh black flashes.

---

### 3.4 `wp_linux_drm_syncobj_manager_v1` Across GPU Changes

DRM syncobj timelines (`wp_linux_drm_syncobj_timeline_v1`) are **kernel objects bound to a DRM device FD** (`DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE` / `DRM_IOCTL_SYNCOBJ_EVENTFD`). Smithay 0.7's `DrmSyncobjState` keeps an `import_device: DrmDeviceFd` and exposes two crucial APIs:
- `DrmSyncobjState::update_device(&mut self, device: DrmDeviceFd)` (already wired at [state.rs#L952](../../crates/kylver-compositor/src/state.rs#L952))
- `DrmSyncobjState::into_global(self) -> GlobalId` (to cleanly tear down the global!)

#### Subtle FD-Leak & Cross-Device Semantics Solved in Stage E

1. **Why `drm_syncobj` FDs work across GPUs in Linux:**
   - A DRM syncobj FD passed by a Wayland client via `import_timeline(fd)` is a generic kernel `drm_syncobj` (`dma_fence_chain` container). The Linux kernel allows importing *any* `drm_syncobj` FD onto *any* DRM render/primary node FD via `DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE` — **as long as the compositor's `import_device` itself is a live DRM node supporting `DRM_CAP_SYNCOBJ_TIMELINE` + `DRM_IOCTL_SYNCOBJ_EVENTFD`!**
2. **The Hidden Leak We Must Close (Phase 1a):**
   - Even after `update_drm_syncobj_device(new_drm_fd)` replaces `DrmSyncobjState`'s internal `import_device`, every existing `DrmSyncPoint` inside:
     - `PendingReleaseSyncQueue` ([syncobj.rs#L469](../../crates/kylver-compositor/src/syncobj.rs#L469)),
     - per-surface `StoredSurfaceSyncPoints` ([syncobj.rs#L580](../../crates/kylver-compositor/src/syncobj.rs#L580)),
     - per-surface Smithay `DrmSyncobjCachedState`, and
     - `PresentedFrame` (direct-scanout buffers waiting on VBlank)
     **still owns a cloned `DrmDeviceFd` referencing the OLD GPU!**
   - **Mandatory Phase 1a Sweep:** Before dropping the old `GpuNodeRuntime`, `KylverState::drain_all_surface_sync_points()` walks every live `wl_surface` (windows, popups, subsurfaces, override-redirect, cursor, DnD icon), calls [`clear_surface_sync_points(surface)`](../../crates/kylver-compositor/src/syncobj.rs#L669) (which signals any un-taken owned release timeline point so clients never deadlock!), and calls `pending_release_syncs.signal_all_and_clear()`. Only then is the old `DrmDeviceFd`'s refcount guaranteed to hit `0`.
3. **Three-Way Transition Policy for `wp_linux_drm_syncobj_manager_v1`:**
   - **Hardware GPU A → Hardware GPU B (both support `supports_explicit_sync` + `supports_syncobj_eventfd`):**
     - Keep the `wp_linux_drm_syncobj_manager_v1` global **alive** (zero disruption to existing bound clients!) and call `state.update_drm_syncobj_device(new_primary_drm_fd.clone())` in Phase 3b (after swapping to a temporary/new `DrmDeviceFd` in Phase 1a so the old `drm_fd` inside `DrmSyncobjState` is dropped **before** `session.close(old_session_fd)`!).
     - *Critical ordering detail:* When detaching GPU A for VFIO while moving to GPU B, call `update_drm_syncobj_device(gpu_b_drm_fd.clone())` **during Phase 1a** (not Phase 3b!) so `DrmSyncobjState` releases GPU A's `DrmDeviceFd` *before* Phase 1d asserts `weak_drm_fd.upgrade().is_none()`!
   - **Hardware GPU → Software `llvmpipe` (or target lacks explicit sync / zero hardware DRM nodes left):**
     - Call new **`KylverState::teardown_drm_syncobj(&mut self)`**: takes `self.drm_syncobj_state.take()`, extracts `let global_id = syncobj_state.into_global();`, disables/removes it via `self.display_handle.remove_global::<Self>(global_id)`, and drops the old `DrmDeviceFd` in Phase 1a.
     - Note Smithay 0.7's documented contract: if an already-bound client races an `import_timeline` request after `drm_syncobj_state` becomes `None`, Smithay cleanly handles it (returning `None` from `DrmSyncobjHandler::drm_syncobj_state`).
   - **Software `llvmpipe` → Hardware GPU (rebind/replug):**
     - Re-advertise via `state.init_drm_syncobj(Some(new_primary_drm_fd.clone()), new_ctx.supports_explicit_sync())`.

---

### 3.5 Per-Output `OutputRuntime` Re-Classification & Stage D HDR/Color Interaction

When `primary_gpu_node` changes, **every surviving `OutputRuntime`** across all remaining `GpuNodeRuntime`s must re-evaluate its presentation tier in Phase 2c:

| Previous Tier | New Relationship to `primary_gpu_node` | Re-Classification Action in Phase 2c |
| --- | --- | --- |
| **Cross-GPU Linear PRIME** (Stage C Fast Path B) | `output.gpu_node == new_primary_gpu` (Promoted!) | Destroy linear `GbmSwapchain` + `ScanoutSwapchain`; re-negotiate optimal **tiled/compressed** `(fourcc, modifier)` pairs (`GbmBufferFlags::RENDERING \| GbmBufferFlags::SCANOUT`); re-enable same-GPU Direct Scanout and KMS overlay plane promotion (`MemfdPanelHost` `PanelTargetMode::DmabufOrPixels`). |
| **Same-GPU Tiled Scanout** | `output.gpu_node != new_primary_gpu` & hardware primary exists (Demoted to secondary!) | Destroy tiled `ScanoutSwapchain`; recreate `GbmSwapchain` with **`GbmBufferFlags::SCANOUT \| GbmBufferFlags::LINEAR`** (`DRM_FORMAT_MOD_LINEAR`) for Stage C Fast Path B zero-copy PCIe DMA blit; keep Fast Path A resident Direct Scanout available for clients rendering directly on `output.gpu_node`; disable primary-GPU KMS overlay promotion on secondary outputs (composite panels cleanly in Vulkan instead). |
| **Any Hardware Tier** | `new_primary_gpu == None` (`llvmpipe` emergency fallback) | Clear `ScanoutSwapchain` + `GbmSwapchain`; switch `MemfdPanelHost` to **`PanelTargetMode::InternalTexture`**; route every surviving `OutputRuntime` through **`ScanoutCpuFallback` + `CpuDumbRing`** (already proven in [drm.rs#L2250-L2358](../../crates/kylver-compositor/src/backend/drm.rs#L2250-L2358)); disable hardware overlay promotion & Direct Scanout. |
| **`CpuDumbRing` (`llvmpipe`)** | Hardware `new_primary_gpu` restored (VFIO rebind / eGPU replug) | Drop `CpuDumbRing` + `ScanoutCpuFallback`; upgrade `MemfdPanelHost` back to `PanelTargetMode::DmabufOrPixels`; re-negotiate Same-GPU Tiled or Cross-GPU Linear PRIME swapchains per output. |

#### Interaction with `DrmCtmController` (Night Light) & Stage D (`DrmHdrController` / `OutputColorPass`)

Stage E stays cleanly composable with [Stage D](./stage-d-hdr-color-management.md):
1. **Detaching GPU (`prepare-detach` / planned unplug):**
   - Explicitly invoke `output.ctm.reset(&gpu.drm, output.crtc)` and (when Stage D is active) `output.hdr.reset(&gpu.drm, output.crtc)` (clearing `"HDR_OUTPUT_METADATA" = 0` and `"Colorspace" = "Default"` and destroying owned KMS property blobs) before dropping `GpuNodeRuntime`, so the card enters `vfio-pci` or TTY console in clean SDR state with zero leaked KMS blobs.
2. **Surviving Outputs Across Primary-GPU Switch:**
   - **Night Light (`DrmCtmController`):** CRTC `"CTM"` blobs live on each surviving output's `GpuNodeRuntime` CRTC — they survive a primary-GPU switch untouched in SDR mode! If an output falls back from HDR → SDR during a swap, re-engage hardware `DrmCtmController` cleanly (`has_ctm_color_override = false`).
   - **Stage D HDR (`DrmHdrController` + `OutputColorPass`):**
     - `StageBSceneHost::release_gpu_resources()` drops `OutputColorPass` + `CaptureToneMapPass` pipelines and `Rgba16Float` working targets on the old `VkDevice`, and `rebuild_gpu_resources(new_ctx)` recreates them on the new `VkDevice`.
     - If a surviving HDR output transitions from Same-GPU Tiled → **Cross-GPU Linear PRIME** or **`llvmpipe` `CpuDumbRing`**, re-probe whether the new presentation path supports 10-bit (`XR30`/`XB30`) linear scanout. If unsupported (e.g., `llvmpipe` `CpuDumbRing` is 8-bit `XRGB8888`), automatically downgrade that output to **8-bit SDR** via `output.hdr.reset(&gpu.drm, output.crtc)` + `OutputColorConfig::SdrColorManaged`, record `hdr_rejection_reason = Some("Downgraded during GPU failover")` in `OutputSummary`, and broadcast `wp_color_management_output_v1::image_description_changed` + `preferred_changed` so HDR clients adapt cleanly without broken PQ colors!
     - When the user switches primary back to a 10-bit-capable GPU, automatically re-attempt the persisted `monitors.toml` HDR preference behind Stage D's atomic `TEST_ONLY | ALLOW_MODESET` guard.

---

### 3.6 Realistic Client Survival Matrix

Being honest about Linux graphics boundaries is essential — no Wayland compositor can magically migrate a client's private Vulkan/OpenGL VRAM allocations across PCIe devices without client cooperation. Here is the exact survival contract Stage E guarantees:

| Client Category | Planned Primary Switch (Both GPUs Remain Bound) | Planned VFIO `prepare-detach` of Target GPU | Surprise eGPU Unplug | Zero-Hardware-GPU `llvmpipe` Failover | Why |
| --- | --- | --- | --- | --- | --- |
| **`kylver-shell` (bar, launcher, dock, OSD, notifications)** | **100% Seamless** | **100% Seamless** | **100% Seamless** | **100% Seamless** | `0 MiB` GPU memory; CPU `memfd` Rune rings re-upload full `R8` atlas on `gpu_reset`. |
| **`kylver-settings` (`kylver_rune_surface_v1`)** | **100% Seamless** | **100% Seamless** | **100% Seamless** | **100% Seamless** | Same GPU-free CPU `memfd` Rune bridge; recovers in 1 frame on `gpu_reset`. |
| **In-compositor `kylver-ssd` & Luau Decorations** | **100% Seamless** | **100% Seamless** | **100% Seamless** | **100% Seamless** | Pure CPU Rune layout re-uploaded to new `VulkanHostContext`. |
| **Pure `wl_shm` Wayland Apps** (terminals, GTK3/Qt software, `foot`, etc.) | **100% Seamless** | **100% Seamless** | **100% Seamless** | **100% Seamless** | Zero GPU FDs; `ShmTextureCache` re-uploads CPU pixels on the new device automatically. |
| **Feedback-Aware Mesa EGL / GTK4 / Qt6 / Alacritty / Kitty** (running on a *surviving* GPU) | **100% Seamless** (1–3 frame swapchain realloc) | **100% Seamless** (if running on surviving GPU) | **100% Seamless** (if running on surviving GPU) | **Graceful** (Mesa falls back or `wl_shm` if toolkit supports; else GPU context reset) | Receives `zwp_linux_dmabuf_feedback_v1` (`main_device` + linear tranche) and reallocates swapchain transparently. |
| **Chromium / Electron / Firefox** (multi-process GPU architecture) | **100% Seamless** | **Seamless (1–2 s GPU-process auto-restart)** if previously on detaching GPU | **Seamless (GPU-process auto-restart)** | **Seamless (auto-restarts on SwiftShader/`llvmpipe`)** | Browser main process survives intact and respawns its sandboxed GPU helper process on the new `main_device`. |
| **Client Actively Rendering on the *Removed / VFIO-Detached* GPU** (e.g., Vulkan game, Blender CUDA, OpenGL app pinned to `card1`) | **100% Seamless** (GPU stays bound; cross-GPU linear PRIME sharing takes over) | **Must close or survive `VK_ERROR_DEVICE_LOST` / `GL_LOSE_CONTEXT_ON_RESET`** | **Client receives `VK_ERROR_DEVICE_LOST` / `ENODEV`** (apps without device-lost recovery exit; compositor + all other apps survive!) | **Same as detached GPU** | Kernel cannot unbind a PCIe driver while an external client PID holds `/dev/dri/renderD129` or `/dev/nvidia0` open; `prepare-detach` reports any external blocking PIDs so users/hooks know which pinned apps to close first. |
| **XWayland (`X11Wm`)** | **100% Seamless** (XWayland GLAMOR adapts via `dmabuf` feedback on modern XWayland `>= 23.2`) | **Seamless if XWayland ran on surviving GPU**; if XWayland GLAMOR pinned the detached GPU, `prepare-detach` flags XWayland PID (optional `kylverctl xwayland restart` recovery) | Same as VFIO detach | XWayland falls back to SHM or restarts cleanly | Modern XWayland uses `zwp_linux_dmabuf_v1` feedback, but GLAMOR binds one DRM render node at startup (`-drmfd` / initial `main_device`). |

---

## 4. Phased Work Packages & Dependency DAG

Stage E is structured into **3 Waves (`Wave E1`–`Wave E3`, 6 tightly scoped Work Packages: `WP-E1`–`WP-E6`)** mounted cleanly on top of Stage B and Stage C (`WP-C6` / `WP-C7`), with an optional Stage D integration hook in `WP-E5`.

```mermaid
flowchart LR
    subgraph Prereqs["Prerequisites"]
        SB["Stage B\nGPU_LOST Recovery\n(Merged)"]
        SC["Stage C: WP-C6 & WP-C7\nGpuNodeRuntime, OutputRuntime,\nUdevBackend & PRIME"]
        SD["Stage D: WP-D6 (Optional)\nDrmHdrController &\nOutputColorPass"]
    end

    subgraph WaveE1["Wave E1 — GPU Ownership & Protocol Primitives (2 Parallel)"]
        E1["WP-E1\nDroppable wgpu::Instance,\nTwo-Phase Teardown &\nswitch_drm_node (kylver-gpu)"]
        E2["WP-E2\nIPC GpuCommand Schemas,\nCLI kylverctl gpu & Pure\nElection Policy (protocol/ctl)"]
    end

    subgraph WaveE2["Wave E2 — Wayland Migration & DRM Swap Engine (2 Parallel)"]
        E3["WP-E3\nNon-Destructive dmabuf\nFeedback Migration, Grace\nWindow & syncobj Lifecycle"]
        E4["WP-E4\nGpuSwapCoordinator,\nLibSeatSession::close &\n/proc/self/fd Audit (drm.rs)"]
    end

    subgraph WaveE3["Wave E3 — Output Re-Classification & Verification (2 Sequential/Parallel)"]
        E5["WP-E5\nOutputRuntime Tier\nRe-Classification, eGPU\nDebounce & Stage D Hook"]
        E6["WP-E6\nllvmpipe Failover & FD-Leak\nCI Suite + Bare-Metal VFIO\nSign-Off"]
    end

    SB --> E1
    SB --> E2
    E1 --> E3
    SC --> E3
    E1 --> E4
    E2 --> E4
    SC --> E4
    E3 --> E5
    E4 --> E5
    SD -. "Optional HDR Hook" .-> E5
    E5 --> E6
```

### Detailed Work Packages

#### Wave E1 — GPU Ownership & Pure Control Primitives (Parallelizable)

- **`WP-E1`: Droppable `wgpu::Instance`, Strict Two-Phase GPU Teardown & `switch_drm_node`**
  - **Owns:** `crates/kylver-gpu/src/{device.rs,panel_host.rs,compositor.rs,decoration_host.rs}`
  - **Depends on:** Stage B (`origin/stage-b/integration`)
  - **Tasks:**
    1. Replace `Gpu::instance()` in [`device.rs`](../../crates/kylver-gpu/src/device.rs#L483) and [`device.rs#L629`](../../crates/kylver-gpu/src/device.rs#L629) with a per-`VulkanHostContext` owned `wgpu::Instance::new(...)` constructed under `VULKAN_INIT_LOCK` so dropping `VulkanHostContext` executes `vkDestroyInstance()`.
    2. Add `VulkanNodeSelection` (`RequireDrmNode`, `PreferDrmNode { target, excluded }`, `ForceSoftwareFallback`) and `VulkanHostContext::new_with_selection(...)` + `switch_drm_node(...)`, ensuring `select_vulkan_adapter_index` filters out `excluded` DRM nodes and exposes `active_drm_nodes() -> Option<(Option<DrmNodeId>, Option<DrmNodeId>)>` (actual matched primary & render nodes).
    3. Refactor `SceneCompositor` (`gpu: Option<GpuState>`) and `DecorationRenderHost` (`renderer: Option<Renderer>`, `gradient_pipeline: Option<GradientRingPipeline>`) with explicit `release_gpu_resources(&mut self)` and `rebuild_gpu_resources(&mut self, ctx: &VulkanHostContext)` so every old-device resource drops *strictly before* `VulkanHostContext` drops.
    4. Refactor `MemfdPanelHost` (`ctx: Option<VulkanHostContext>`) with `release_gpu_resources(&mut self)` and `rebuild_for_drm_node(&mut self, selection, target_mode)` supporting live `PanelTargetMode` adaptation (`DmabufOrPixels` ↔ `InternalTexture`). Preserve existing `handle_gpu_reset()` as a convenience wrapper calling Phase 1 → Phase 2.
  - **Done criteria:** Zero `unsafe` added outside existing `device.rs` interop blocks; `kylver-gpu` unit tests prove `release_gpu_resources` → `rebuild_for_drm_node(ForceSoftwareFallback, InternalTexture)` → `rebuild_for_drm_node(None, DmabufOrPixels)` succeeds repeatedly with incrementing `ctx_generation` and zero panics when methods are invoked while parked.

- **`WP-E2`: `kylver-protocol` GPU Control Schema, `kylverctl gpu` CLI & Pure Failover Policy**
  - **Owns:** `crates/kylver-protocol/src/ipc.rs`, `crates/kylverctl/src/main.rs`, `crates/kylver-compositor/src/gpu_hotswap.rs` (new, 100% safe)
  - **Depends on:** Stage B
  - **Tasks:**
    1. Add `GpuCommand::{List, SwitchPrimary, PrepareDetach, Attach}`, `GpuDeviceSummary`, `GpuRole`, `GpuSwapReport`, and `GpuDetachReport` (including `kylver_remaining_fds` and `external_client_pids_hint`) to [`kylver-protocol/src/ipc.rs`](../../crates/kylver-protocol/src/ipc.rs).
    2. Wire `kylverctl gpu {list, switch-primary, prepare-detach, attach}` subcommands in `crates/kylverctl` with `--json` output for scripting inside `libvirt` QEMU hooks.
    3. Implement pure, 100% safe failover election (`elect_primary_gpu`), `DetachedForVfio` PCI/DRM blocklist matching, trigger coalescing (`GpuSwapEpoch`), and the `/proc/self/fd` zero-leak auditor (`audit_open_gpu_fds`) in `crates/kylver-compositor/src/gpu_hotswap.rs`.
  - **Done criteria:** Pure unit tests cover election priority (config order → `boot_vga` → max outputs → any HW → `llvmpipe`), blocklist suppression, trigger coalescing, serde round-trip compatibility, and `/proc/self/fd` scanning against temporary memfd/device paths; `cargo deny check` passes.

#### Wave E2 — Wayland Protocol Migration & DRM Swap Engine (Parallelizable)

- **`WP-E3`: Non-Destructive `zwp_linux_dmabuf_v1` Migration, Grace Window & `drm_syncobj` Lifecycle**
  - **Owns:** `crates/kylver-compositor/src/{state.rs,syncobj.rs,backend/scene.rs}`
  - **Depends on:** `WP-E1`, Stage C (`WP-C7`)
  - **Tasks:**
    1. Upgrade [`KylverState::init_dmabuf_from_vulkan`](../../crates/kylver-compositor/src/state.rs#L888) to support **live migration**: store `current_default_feedback`, return it from `DmabufHandler::new_surface_feedback`, push updated `DmabufFeedback` to all live surfaces via `SurfaceDmabufFeedbackState::set_feedback`, and perform two-phase global rollover (`disable_global` → new global → delayed `destroy_global`) rather than immediate destructive removal.
    2. Validate `(fourcc, modifier)` in `DmabufHandler::dmabuf_imported` against active sampleable formats (failing `create` cleanly via `notifier.failed()` on incompatible/detached modifiers).
    3. Wire `StageBSceneHost::release_gpu_resources` / `rebuild_gpu_resources` and add the bounded **stale-modifier grace window** (`500 ms` / `30 frames`) in `scene.rs`: on failed DMA-BUF import during migration, release the stale `wl_buffer`, signal its release sync point, emit `wl_surface.frame`, and hold the pre-swap snapshot / themed placeholder instead of blanking or disconnecting the client.
    4. Add `KylverState::drain_all_surface_sync_points()` (calling `clear_surface_sync_points` on every live surface) and `KylverState::teardown_drm_syncobj()` (using Smithay 0.7's `DrmSyncobjState::into_global()` + `display_handle.remove_global()`), plus clean re-advertisement on hardware GPU return.
  - **Done criteria:** Headless Wayland client/server tests verify `main_device` re-emission on live surfaces without `global_remove` breakage, clean stale-modifier recovery without protocol errors, `syncobj` teardown (`into_global`) + re-advertisement, and zero remaining `DrmSyncPoint` references after `drain_all_surface_sync_points()`.

- **`WP-E4`: `GpuSwapCoordinator`, `LibSeatSession::close` Hygiene & VFIO IPC Wiring**
  - **Owns:** `crates/kylver-compositor/src/backend/drm.rs`, `crates/kylver-compositor/src/ipc.rs`
  - **Depends on:** `WP-E1`, `WP-E2`, Stage C (`WP-C6`)
  - **Tasks:**
    1. Upgrade Stage C's `GpuNodeRuntime` to store the original `session_fd: OwnedFd` alongside the `try_clone_to_owned()` working `DrmDeviceFd` + `WeakDrmDeviceFd`; on teardown, unregister `drm_notifier`, drop all children, assert `weak_drm_fd.upgrade().is_none()`, and invoke `session.close(session_fd)` (`logind` `ReleaseDevice`).
    2. Wire `GpuSwapCoordinator` into `DrmBackendRuntime` handling all 4 triggers (`ControlRequest::Gpu`, `UdevEvent::Removed(primary_node)`, fatal `DrmEvent::Error(ENODEV/EIO)`, and `GpuError::DeviceLost` when the primary card is gone or hung).
    3. Execute the exact Phase 1 → Phase 2 → Phase 3 barrier sequence (updating/tearing down `DrmSyncobjState` *during Phase 1a* so the outgoing card's `DrmDeviceFd` hits refcount `0` prior to `session.close`).
    4. Filter `UdevEvent::{Added, Changed}` against `detached_pci_blocklist` so VFIO-detached cards are ignored until `kylverctl gpu attach`.
  - **Done criteria:** `drm.rs` remains **100% safe Rust** (`unsafe_code = "deny"`); synthetic mock/unit tests verify strict drop order (`WeakDrmDeviceFd` == `None` before `session.close`), `DetachedForVfio` udev suppression, and trigger deduplication.

#### Wave E3 — Output Tier Re-Classification & Verification

- **`WP-E5`: Per-Output `OutputRuntime` Re-Classification, eGPU Replug Debounce & Stage D Hook**
  - **Owns:** `crates/kylver-compositor/src/backend/drm.rs`, `crates/kylver-compositor/src/monitors.rs`, `crates/kylver-compositor/src/ctm.rs`
  - **Depends on:** `WP-E3`, `WP-E4` (optional hook into Stage D `WP-D6`)
  - **Tasks:**
    1. Implement `reclassify_surviving_outputs` in Phase 2c: transition each surviving `OutputRuntime` seamlessly between **Same-GPU Tiled**, **Cross-GPU Linear PRIME** (`GbmBufferFlags::SCANOUT | GbmBufferFlags::LINEAR`), and **`CpuDumbRing` + `ScanoutCpuFallback` (`llvmpipe`)**, adapting `MemfdPanelHost` `PanelTargetMode` accordingly.
    2. Add `monitors.toml` `[gpu]` persistence (`primary_order`, `auto_promote_egpu` with 500 ms Thunderbolt settle timer).
    3. Wire `DrmCtmController::reset()` (and optional Stage D `DrmHdrController::reset()` + 10-bit capability re-probe / HDR→SDR graceful downgrade + `image_description_changed`) across detach and primary-GPU switches.
  - **Done criteria:** Unit tests verify all 4 output tier transitions (Tiled ↔ PRIME ↔ `CpuDumbRing`), CTM/HDR blob reset on detach, and HDR→SDR downgrade when switching to `llvmpipe`.

- **`WP-E6`: Automated `llvmpipe` Hot-Swap & FD-Leak CI Suite + Bare-Metal VFIO Sign-Off**
  - **Owns:** `crates/kylver-compositor/tests/gpu_hotswap_e2e.rs` (new), `docs/architecture/workspace.md`
  - **Depends on:** `WP-E5`
  - **Tasks:**
    1. Build the full headless CI suite in Section 5.1 (`gpu_hotswap_e2e.rs`), verifying repeated primary-node switches, `/proc/self/fd` zero-FD-leak invariants, `dmabuf` feedback `main_device` transitions, `gpu_reset` shell/settings recovery, and `llvmpipe` failover/upgrade cycles.
    2. Execute the bare-metal validation matrix (Section 5.2) across hybrid laptop, Thunderbolt eGPU, and VFIO passthrough rigs.
  - **Done criteria:** Full `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`) passes with zero warnings; `kylver-shell` remains `0 MiB` GPU memory across 10 consecutive hot-swaps; bare-metal checklist signed off.

---

## 5. Testing & Hardware Validation Matrix

### 5.1 Automated Headless CI & `llvmpipe` Matrix (`mise run test`)

Every invariant that does not require physical PCIe hot-unplug runs deterministically on `llvmpipe` in CI:

| Test Suite | Crate / File | Automated Assertions |
| --- | --- | --- |
| **Two-Phase Teardown & Owned `VkInstance` Drop** | `kylver-gpu` (`device.rs`, `panel_host.rs`) | Creates `MemfdPanelHost` + `SceneCompositor` + `DecorationRenderHost` → renders frame → invokes `release_gpu_resources()` → asserts `ctx.is_none()` and `Weak` probes drop → rebuilds on `ForceSoftwareFallback` (`InternalTexture`) → rebuilds back on default (`DmabufOrPixels`) → renders pixel-verified frame across **10 consecutive cycles** with incrementing `ctx_generation`. |
| **`/proc/self/fd` Zero-Leak & `WeakDrmDeviceFd` Audit** | `kylver-compositor` (`gpu_hotswap.rs`, `gpu_hotswap_e2e.rs`) | Snapshots `/proc/self/fd` count & targets before/after 10 full GPU swap cycles; asserts FD delta == `0`, zero leaked `dmabuf` / `sync_file` / target-node FDs, and `WeakDrmDeviceFd::upgrade().is_none()` before simulated `session.close`. |
| **`zwp_linux_dmabuf_v1` `main_device` Migration & Grace Window** | `kylver-compositor/tests/gpu_hotswap_e2e.rs` | Connects a real Wayland client with `get_surface_feedback` → triggers simulated primary-node switch (`rdev A` → `rdev B`) → asserts client receives new `main_device == rdev B` + `done` on its *existing* feedback object without disconnect → submits a deliberately invalid/stale modifier buffer during the grace window → asserts zero protocol error, `wl_buffer.release` fires, and subsequent valid buffer renders cleanly. |
| **`wp_linux_drm_syncobj_manager_v1` Drain, Teardown & Re-Advertise** | `kylver-compositor/tests/gpu_hotswap_e2e.rs` | Attaches explicit-sync timeline points to a surface → triggers failover to `llvmpipe` → asserts `drain_all_surface_sync_points()` signals pending release points (no deadlock), `has_drm_syncobj() == false` via `into_global()`, and re-enables cleanly on simulated hardware GPU return. |
| **Shell & Settings `gpu_reset` Continuity** | `kylver-compositor/tests/gpu_hotswap_e2e.rs` | Drives a `kylver-shell` panel + `kylver-settings` Rune surface over `memfd` rings → triggers live primary-GPU swap to `llvmpipe` and back → asserts `gpu_reset` emitted, full `R8` atlas re-uploaded, rendered golden pixels match pre-swap frame identically, and shell GPU memory remains `0 MiB`. |
| **VFIO `prepare-detach` & Election State Machine** | `kylver-compositor` (`gpu_hotswap.rs`) | Verifies `prepare-detach` transitions card to `DetachedForVfio`, suppresses subsequent synthetic `UdevEvent::{Added, Changed}`, migrates outputs to `OutputId::FALLBACK` when last display detaches, and re-enables on `kylverctl gpu attach`. |

### 5.2 Bare-Metal Hardware Validation Matrix (`mise run vt:release`)

| Hardware Scenario | Procedure | Quantitative Pass Criteria |
| --- | --- | --- |
| **1. Hybrid Laptop Live Primary Swap (Intel/AMD iGPU ↔ AMD/NVIDIA dGPU)** | Launch `kylver` with `kylver-shell`, `kylver-settings`, Firefox, Alacritty, and a `wl_shm` app across `eDP-1` (iGPU) + external `HDMI-A-1` (dGPU). Run `kylverctl gpu switch-primary /dev/dri/card1` and back to `/dev/dri/card0` 5×. | • Desktop + shell + Firefox + Alacritty survive 100% intact with `< 250 ms` transition pause.<br>• Outputs dynamically switch between Same-GPU Tiled and Cross-GPU Linear PRIME.<br>• After switching back to iGPU and unplugging `HDMI-A-1`, dGPU returns to `D3cold` (`runtime_status == suspended`). |
| **2. Thunderbolt / USB4 eGPU Surprise Unplug & Replug** | Boot or switch primary to an AMD/NVIDIA Thunderbolt eGPU driving an external 4K monitor + internal `eDP-1`. Physically yank the Thunderbolt cable mid-session while scrolling a browser and animating windows; wait 10 s; replug cable. | • Zero kernel `D`-state hang or compositor crash (`dmesg` clean of hung tasks).<br>• Primary fails over automatically to iGPU within `< 500 ms`; external workspaces migrate cleanly onto `eDP-1`.<br>• Replugging restores external monitor and re-enumerates the eGPU via fresh `VkInstance`. |
| **3. Dynamic VFIO dGPU Passthrough Cycle (Unbind → VM → Rebind)** | Run `kylverctl gpu prepare-detach <pci> --json` → verify `lsof /dev/dri/card1 /dev/dri/renderD129 /dev/nvidia*` shows **zero `kylver` FDs** → run `virsh nodedev-detach` + boot Windows/Linux KVM guest on the dGPU → shut down VM → `virsh nodedev-reattach` → `kylverctl gpu attach <pci> --make-primary`. | • `kylverctl gpu prepare-detach` reports `released: true, kylver_remaining_fds: []`.<br>• `virsh nodedev-detach` succeeds immediately with zero `-EBUSY` hang.<br>• Host desktop stays fully usable on iGPU while VM runs; re-attaching restores host dGPU outputs & Vulkan acceleration cleanly. |
| **4. Single-GPU Emergency `llvmpipe` Failover (Single-GPU VFIO)** | On a single-GPU desktop (or after detaching both iGPU/dGPU displays via SSH), run `kylverctl gpu prepare-detach /dev/dri/card0 --force` (or switch primary to `software`). | • Compositor stays alive on `OutputId::FALLBACK` + `llvmpipe` (`0` open FDs on `card0`), allowing single-GPU VFIO passthrough without killing the session or background Wayland/shell daemons; `kylverctl gpu attach /dev/dri/card0` restores bare-metal KMS when the VM exits. |

---

## 6. Risks & Open Questions

| Risk / Question | Severity | Mitigation / Proposed Resolution |
| --- | --- | --- |
| **NVIDIA Proprietary Driver `/dev/nvidia*` FD Retention Across `vkDestroyInstance`** | **High** | Real-world NVIDIA Linux driver stacks (`libGLX_nvidia.so` / `libnvidia-vulkan-producer` / `nvidia_uvm`) are notoriously prone to retaining internal `/dev/nvidiactl` or `/dev/nvidia0` FDs at the shared-library level even after `vkDestroyInstance` (a known upstream NVIDIA limitation tracked on NVIDIA developer forums for KWin/wlroots VFIO detach). **Mitigation:** (1) On AMD RADV and Intel ANV (Mesa), `vkDestroyInstance` cleanly closes all `/dev/dri/renderDN` FDs — target Mesa first as Tier-1 VFIO support. (2) For NVIDIA cards that are *never* intended to be primary on the host (pure VFIO offload), allow a `[gpu] ignored_pci = ["0000:01:00.0"]` config + `VK_LOADER_DRIVERS_SELECT` / `VK_ICD_FILENAMES` filtering so `libnvidia-vulkan` is never loaded into `kylver` at all. (3) Surface any driver-retained `/dev/nvidia*` FDs honestly in `kylverctl gpu prepare-detach`'s `kylver_remaining_fds` diagnostic rather than pretending the card is clear. |
| **Smithay 0.7 `DmabufGlobal` Default Feedback Immutability** | **Medium** | Smithay 0.7 updates per-surface feedback in place (`SurfaceDmabufFeedbackState::set_feedback`), while `DmabufGlobal`'s initial `default_feedback` is fixed at creation. Using `DmabufHandler::new_surface_feedback` + two-phase `disable_global` / delayed `destroy_global` rollover solves both existing and newly connecting clients with zero Smithay fork. If upstream Smithay adds `DmabufState::update_default_feedback`, swap in-place cleanly later. |
| **`wgpu::Instance::new()` Shader/Pipeline Recompile Latency on Switch** | **Medium** | Rebuilding `SceneCompositor`, `BackdropBlurPipeline`, `OutputColorPass`, and Rune's `Renderer` compiles ~6 small WGSL shaders on the new GPU. With Mesa's on-disk fossilize/shader cache warm, total rebuild takes `~40–120 ms` (one brief frame pause). Pre-warming `kylver-gpu`'s WGSL modules once and keeping pipeline count minimal ensures swaps stay sub-200 ms. |
| **XWayland GLAMOR Pinned Render Node** | **Medium** | XWayland initializes GLAMOR against the initial `zwp_linux_dmabuf_v1` `main_device`. If that exact GPU is later VFIO-detached, XWayland itself will still hold an open `/dev/dri/renderDN` FD. **Resolution:** `prepare-detach` detects XWayland in `external_client_pids_hint`, and a follow-up flag (`--restart-xwayland` or `kylverctl xwayland restart`) lets users opt into recycling XWayland onto the new primary GPU when no X11 apps need to stay alive. |
| **Open Question: Auto-Promote eGPU on Replug vs. Manual `switch-primary`** | **Low** | Automatically promoting a newly plugged Thunderbolt eGPU to primary triggers a ~150 ms visual hiccup and client buffer reallocation even if the user only plugged the dock for charging/USB. **Proposed Default:** `auto_promote_egpu = false` (automatically drive eGPU-attached monitors via Stage C Fast Path A/B immediately, and let the user promote via `kylverctl gpu switch-primary` or an opt-in `[gpu] auto_promote_egpu = true` toggle / `kylver-settings` switch). |
| **Open Question: Pre-Swap CPU Window Snapshots During Grace Window** | **Low** | Reading back visible window textures to CPU RAM before a planned switch eliminates even a 1–2 frame placeholder flash while Mesa clients reallocate, at the cost of ~15–30 ms extra detach latency. Gate behind a simple flag (enabled on planned `switch-primary`, disabled on `prepare-detach` and surprise unplug where speed and immediate FD release take top priority). |
