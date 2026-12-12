# Work Packages & Parallel Workstreams: Stage B Single-Pass Vulkan/`wgpu` Compositor, Rune SSD, Backdrop Blur & Direct Scanout

This plan specifies **Stage B** of `kylver-de`'s GPU architecture: replacing the Stage A Smithay `GlesRenderer` presentation path (`drm.rs`, `nested.rs`, `render.rs`, `capture.rs`) with a unified, single-pass **Vulkan (`ash`) + `wgpu` + Rune** compositor pipeline inside `kylver-gpu` and `kylver-compositor`, populating in-compositor **Rune SSD** (`kylver-ssd`), wiring **explicit sync** (`linux-drm-syncobj-v1`), enabling **live frosted-glass backdrop blur & SDF corner clipping**, and activating **zero-copy Direct Scanout**.

Stage B is strictly scoped to the compositor/GPU layer (**Layer 2** + `kylver-ssd`). The out-of-process GPU-free shell (`kylver-shell`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-services`), `kylverctl`, and all bundled `.luau` extensions/layouts remain protocol-compatible over `kylver_shell_v1` with **zero breaking changes**.

---

## Current State (End of Stage A) vs. Target State (End of Stage B)

| Capability | Stage A (Current) | Stage B (Target) |
| --- | --- | --- |
| **Scene Compositor** | Smithay `GlesRenderer` (`render.rs`, `drm.rs`, `nested.rs`) | Single-pass `wgpu` + `ash` compositor in `kylver-gpu` (1 `vkQueueSubmit` / output VSync) |
| **Shell Panel Delivery** | `MemfdPanelHost` renders Rune on Vulkan → exports DMA-BUF (or CPU pixels) → `GlesRenderer::import_dmabuf` | `MemfdPanelHost` renders dirty panels directly to `wgpu::Texture` on the **same** `VkDevice` (zero cross-API EGL/GLES hop) |
| **Client Buffer Ingestion** | Smithay GLES `ImportDma` / `wl_shm` | `DmabufImportCache` keyed by `wl_buffer` (`VK_EXT_external_memory_dma_buf` + `VK_EXT_image_drm_format_modifier`) + `ShmTextureCache` + single-pixel textures |
| **Synchronization** | Implicit sync + blocking `elem.sync.wait()` on DRM swapchain | `wp_linux_drm_syncobj_manager_v1` + non-blocking `VkSemaphore` pool retired via `wgpu::SubmissionIndex` |
| **`WindowPose` Transforms** | `rect`, `scale`, `anchor`, `opacity` via `CropRenderElement` / `RescaleRenderElement` (`rotation` unused; square corners) | Full 2D affine GPU transform (`rect`, `scale`, `anchor`, `rotation`, `z_index`, `opacity`) + concentric `0–200%` SDF corner clipping |
| **Frosted-Glass Backdrop Blur** | `PanelGlassSpec { blur_px, opacity_u8 }` only modulates panel alpha (`opacity_u8 / 255`) | Damage-aware, scissor-clipped separable Gaussian / Dual-Kawase blur pyramid sampling the live scene behind translucent panels + soft drop shadows |
| **Window Decorations (SSD)** | Hardcoded `SolidColorRenderElement` border strips in `render.rs`; `crates/kylver-ssd` is an empty 2-line stub | Full layout-aware Rune SSD in `kylver-ssd` (floating titlebars, tab strips, 1px/active tiling borders, button hit-zones) rendered in the same `wgpu` + Rune pass |
| **Direct Scanout** | Relies on Smithay `DrmCompositor` GLES scanout heuristics | Deterministic `evaluate_direct_scanout` bypassing 100% of GPU composite & blur passes (0 passes) for unobstructed fullscreen clients, with 1-frame overlay fallback |
| **Screen & Video Capture** | Offscreen `GlesRenderer` draw + synchronous `copy_framebuffer` readback in `capture.rs` | Pooled async `wgpu::Buffer` (`MAP_READ`) staging ring over the Stage B composited target (excluding `capture-overlay` and `capture-hud`) |
| **`unsafe` Boundary** | `kylver-gpu` + 2 sites in `kylver-compositor` (`drm.rs` EGL/GLES init, `capture.rs` `wl_shm` mmap) | `drm.rs` EGL/GLES `unsafe` removed; all GPU `unsafe` quarantined strictly to `kylver-gpu` |

---

## Locked Architectural Decisions

1. **Single-Device Vulkan + `wgpu` Ownership (`kylver-gpu`):**
   - `VulkanHostContext` (`crates/kylver-gpu/src/device.rs`) remains the single owner of the Vulkan `VkDevice` opened via `wgpu_hal::vulkan::Adapter::open_with_callback` and adopted by `rune::render::Gpu::try_from_wgpu`.
   - All client DMA-BUF imports, `wl_shm` uploads, offscreen Rune panel textures, in-compositor Rune SSD, backdrop blur intermediate pyramids, and DRM/GBM scanout targets share this exact `VkDevice` and `wgpu::Queue`.
2. **One `CommandEncoder` / `vkQueueSubmit` per Output VSync (PoC P0 #4):**
   - Each rendered output frame batches: (a) dirty out-of-process Rune panel updates, (b) in-compositor Rune SSD draw commands, (c) client DMA-BUF acquire barriers, (d) base scene composite (`WindowPose` + SDF clipping + resize crossfade/pad), (e) scissor-clipped backdrop blur for visible `PanelGlassSpec` regions, (f) translucent shell panel & overlay composite, and (g) software cursor + explicit sync release barriers into a single GPU submission.
   - Pre-allocate per-panel and per-window uniform buffers + bind groups (rebuilt only on resize or texture generation change) to keep compositor CPU prepare overhead under `80 µs` (PoC P0 #2).
3. **Zero-Stall Explicit Sync & Cached DMA-BUF Imports (PoC P0 #1 & #3):**
   - Cache imported `VkImage` + `wgpu::Texture` + `wgpu::BindGroup` per `wl_buffer` ID in `DmabufImportCache` and evict deterministically on `wl_buffer` destruction or `GPU_LOST`.
   - Never call `vkQueueWaitIdle` in the frame path. Import client `SYNC_FD`s into a pooled `VkSemaphore` ring, pass wait/signal semaphores around queue submission, and retire semaphores asynchronously once `wgpu::Device::poll(PollType::Poll)` reports their `wgpu::SubmissionIndex` complete.
   - Advertise `wp_linux_drm_syncobj_manager_v1` whenever `VulkanHostContext::supports_explicit_sync()` is true; gracefully fall back to implicit DMA-BUF `DMA_BUF_IOCTL_EXPORT_SYNC_FILE` / implicit sync when clients or drivers omit explicit sync.
4. **In-Compositor Layout-Aware Rune SSD (`kylver-ssd`, per ADR-001):**
   - `kylver-ssd` produces Rune `El` / `Instance` streams and pure hit-test geometry from `(WindowState, WindowPose, SemanticTokens)` with zero Smithay or Vulkan dependencies (`unsafe_code = "deny"`).
   - `kylver-compositor` routes pointer hover/press/drag on SSD zones (titlebar drag, close/float/maximize buttons, tab strip switches) directly into `kylver_core::Action`, while `kylver-gpu` draws SSD instances inside the single-pass output encoder so decorations inherit live `WindowPose` springs and 1:1 drags with zero IPC latency.
5. **Deterministic Direct Scanout Gate (`evaluate_direct_scanout`):**
   - Keep scanout eligibility pure and unit-testable in `kylver-gpu::direct_scanout`: verify single fullscreen opaque client surface, matching output transform/geometry, zero intersecting visible shell panels/HUDs/toasts/popups/SSD, KMS primary plane `(fourcc, modifier)` compatibility, and explicit sync availability.
   - When engaged, skip `wgpu` compositing and backdrop blur entirely (0 GPU passes) and commit the client's DMA-BUF framebuffer directly to the DRM CRTC primary plane. Any newly visible shell overlay (e.g., `kylver.osd`, `StartMenu`, `NotificationToastSurface`) disengages scanout on the very next frame with zero flicker.
6. **Identical Pipeline in Nested Dev (`winit` + `wgpu::Surface`) and Bare-Metal TTY (DRM/GBM):**
   - Replace `smithay::backend::winit::init_from_attributes::<GlesRenderer>` with a `winit` window presenting directly to a `wgpu::Surface` created on `VulkanHostContext`'s shared `wgpu::Instance`/`Device`. Nested dev then exercises the exact same WGSL shaders, SDF clipping, frosted-glass blur, and Rune SSD as bare-metal DRM.
   - Bare-metal `drm.rs` allocates scanout-capable GBM buffers (`GbmAllocator` + `GbmFramebufferExporter`), imports each swapchain slot's DMA-BUF once into `VulkanHostContext` as a renderable `wgpu::Texture` (`ScanoutSwapchain`), renders directly into it, exports a release sync fence when supported, and flips via DRM/KMS — completely eliminating `EGLDisplay`, `EGLContext`, and `GlesRenderer`.
7. **Zero-Regression Software Vulkan (`llvmpipe`) & Headless Testing:**
   - Every Stage B GPU pass (`compositor`, `backdrop_blur`, `kylver-ssd`, `capture_readback`) must execute deterministically on software Vulkan (`llvmpipe` / `lavapipe`) in headless offscreen mode so `mise run check` verifies real rendered pixels in CI without physical monitors or hardware GPUs.
8. **Strict `unsafe` Quarantine & Clean Cutover:**
   - Workspace `unsafe_code = "deny"` stays intact. Every new `unsafe` block is isolated to targeted Vulkan/DRM-import/syncobj submodules inside `kylver-gpu` with `#[expect(unsafe_code, reason = "...")]` and per-block `// SAFETY:` comments.
   - `smithay`'s `renderer_gl` feature and legacy `GlesRenderer` code paths are removed in the final cutover wave (`WP-B11`), keeping a clean single rendering stack.

---

## Parallel Execution Schedule & Dependency DAG

Work packages within the same **Wave** own strictly disjoint modules/crates so they can execute concurrently across git worktrees or agents without merge conflicts.

```mermaid
flowchart TD
    WPB0["Wave B0: WP-B0 Workspace Wiring, wgpu Features & Device Capabilities"]

    subgraph WaveB1["Wave B1 — Pure Primitives & GPU Subsystems (4 Parallel)"]
        WPB1["WP-B1: Client DMA-BUF & wl_shm Import Cache"]
        WPB2["WP-B2: Non-Blocking Explicit Sync Semaphore Pool"]
        WPB3["WP-B3: Pure Direct Scanout & Plane Evaluator"]
        WPB4["WP-B4: kylver-ssd Layout-Aware Rune SSD"]
    end

    subgraph WaveB2["Wave B2 — Single-Pass wgpu Pipeline (2 Parallel)"]
        WPB5["WP-B5: Single-Pass Scene Compositor, WindowPose, SDF & Direct Panels"]
        WPB6["WP-B6: Scissor-Clipped Backdrop Blur, Shadows & Async Capture"]
    end

    subgraph WaveB3["Wave B3 — Compositor Protocol & Scene Wiring (2 Parallel)"]
        WPB7["WP-B7: linux-drm-syncobj-v1 & Vulkan DMA-BUF Feedback"]
        WPB8["WP-B8: Unified Stage B Scene Builder, SSD Input & Capture Cutover"]
    end

    subgraph WaveB4["Wave B4 — Presentation Backends (2 Parallel)"]
        WPB9["WP-B9: Nested winit + wgpu::Surface Backend"]
        WPB10["WP-B10: Bare-Metal DRM/GBM Vulkan Swapchain & Direct Scanout"]
    end

    WPB11["Wave B5: WP-B11 GLES Retirement, GPU_LOST Recovery, Benchmarks & Docs"]

    subgraph WaveB6["Wave B6 — P2 Hardware Polish (Follow-Up, 2 Parallel)"]
        WPB12["WP-B12: Hardware Cursor & Multi-Plane KMS Overlay Promotion"]
        WPB13["WP-B13: CRTC CTM Night Light & Shared Panel Atlas Optimization"]
    end

    WPB0 --> WPB1
    WPB0 --> WPB2
    WPB0 --> WPB3
    WPB0 --> WPB4

    WPB1 --> WPB5
    WPB2 --> WPB5
    WPB4 --> WPB5
    WPB1 --> WPB6

    WPB1 --> WPB7
    WPB2 --> WPB7
    WPB4 --> WPB8
    WPB5 --> WPB8
    WPB6 --> WPB8

    WPB5 --> WPB9
    WPB6 --> WPB9
    WPB7 --> WPB9
    WPB8 --> WPB9

    WPB3 --> WPB10
    WPB5 --> WPB10
    WPB6 --> WPB10
    WPB7 --> WPB10
    WPB8 --> WPB10

    WPB9 --> WPB11
    WPB10 --> WPB11

    WPB11 --> WPB12
    WPB11 --> WPB13
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Vulkan Core** | Device capabilities, DMA-BUF/SHM import cache, explicit sync pool, DRM scanout targets | `WP-B0` → (`WP-B1` ∥ `WP-B2`) → `WP-B10` |
| **WS-Shaders & Visuals** | Single-pass scene compositor, `WindowPose` affine + SDF rounding, backdrop blur, shadows, capture readback | `WP-B5` ∥ `WP-B6` |
| **WS-SSD** | In-compositor Rune Server-Side Decorations + hit-test routing | `WP-B4` → `WP-B8` |
| **WS-Scanout & DRM** | Pure Direct Scanout planner, atomic KMS swapchain, HW cursor/overlays, CRTC CTM | `WP-B3` → `WP-B10` → (`WP-B12` ∥ `WP-B13`) |
| **WS-Compositor & Cutover** | `linux-drm-syncobj-v1`, scene builder, nested `wgpu` surface, GLES removal & verification | (`WP-B7` ∥ `WP-B8`) → `WP-B9` → `WP-B11` |

---

## Core Stage B Work Packages (Waves B0–B5)

### Wave B0 — Workspace Foundation & Device Readiness (Sequential Gate)

#### `WP-B0`: Workspace Wiring, `wgpu` Features & `VulkanHostContext` Readiness
- **Owns:** `Cargo.toml`, `Cargo.lock`, `crates/kylver-gpu/Cargo.toml`, `crates/kylver-ssd/Cargo.toml`, `crates/kylver-gpu/src/{device.rs,error.rs}`
- **Depends on:** None
- **Tasks:**
  1. Register `kylver-ssd` in `[workspace.dependencies]` and wire `kylver-core`, `kylver-kit`, `kylver-tokens`, and `rune` into `crates/kylver-ssd/Cargo.toml` (honoring `deny.toml` layering: `kylver-ssd` never depends on `smithay`, `ash`, or `kylver-gpu`).
  2. Enable `"wgsl"` (and surface presentation features if gated) on `wgpu` in `crates/kylver-gpu/Cargo.toml` so custom WGSL compositing, SDF clipping, and backdrop-blur shaders compile cleanly.
  3. Extend `VulkanHostContext` (`crates/kylver-gpu/src/device.rs`):
     - Expose `VulkanHostContext::new_for_drm_node(Option<DrmNodeId>)` (matching `VK_EXT_physical_device_drm` primary/render major/minor numbers when present) so bare-metal multi-GPU systems always open the exact Vulkan physical device backing the active DRM KMS card.
     - Query and expose supported DRM `(fourcc, modifier)` pairs via `vkGetPhysicalDeviceFormatProperties2` + `VkDrmFormatModifierPropertiesListEXT` (both sampleable formats for client `zwp_linux_dmabuf_v1` advertisement and renderable formats for DRM scanout swapchains).
     - Expose `VulkanHostContext::wgpu_instance()` / `adapter()` / `device()` / `queue()` / `raw_queue()` accessors required by `wgpu::Surface` (`nested.rs`) and Vulkan semaphore submission (`explicit_sync.rs`).
  4. Extend `GpuError` (`crates/kylver-gpu/src/error.rs`) with structured variants for `DmabufImport`, `SyncObj`, `ShaderCompile`, `SurfacePresent`, and `ScanoutTarget`.
- **Done criteria:** `cargo check --workspace --all-targets --all-features` and `cargo deny check` pass; unit tests verify DRM format/modifier probing (including graceful fallback on `llvmpipe`) and `VK_EXT_physical_device_drm` adapter matching.

---

### Wave B1 — Pure Primitives & GPU Subsystems (4 Parallel Workstreams)

#### `WP-B1`: Client DMA-BUF & `wl_shm` Texture Import Cache
- **Owns:** `crates/kylver-gpu/src/format_table.rs`, `crates/kylver-gpu/src/client_import.rs`
- **Depends on:** `WP-B0`
- **Reference sources:** `crates/kylver-gpu/src/dmabuf_bridge.rs`, [PoC Findings](../architecture/poc-rune-out-of-process.md) (P0 #3)
- **Tasks:**
  1. Implement `format_table.rs`: Bidirectional mapping between Linux DRM FourCCs (`ARGB8888`, `XRGB8888`, `ABGR8888`, `XBGR8888`, `ARGB2101010`, `XRGB2101010`, `ABGR2101010`, `XBGR2101010`, `NV12` planned/flagged) ↔ `vk::Format` ↔ `wgpu::TextureFormat` + `is_opaque` channel mask (so `XRGB*`/`XBGR*` formats force `alpha = 1.0` in the compositor shader).
  2. Implement `client_import.rs` (`#[expect(unsafe_code, reason = "...")]` tightly scoped to Vulkan import):
     - Define backend-agnostic `ClientDmabufDesc` (dimensions, fourcc, modifier, up to 4 planes with `BorrowedFd`/offset/stride) and `ClientBufferId(u64)` so `kylver-gpu` stays 100% free of `smithay` types.
     - Import multi-plane / modifier-tagged DMA-BUFs into `VkImage` (`VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT` when modifier != `INVALID`, falling back to `LINEAR` / `OPTIMAL` when appropriate) with `VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT`, bind imported `VkDeviceMemory` (handling both single-FD multi-plane and per-plane disjoint memory), and wrap into `wgpu::Texture` via `wgpu_hal::vulkan::Device::texture_from_raw` + `wgpu::Device::create_texture_from_hal`.
     - Implement `DmabufImportCache`: cache `(wgpu::Texture, wgpu::TextureView, wgpu::BindGroup, ClientFormatInfo)` keyed by `ClientBufferId`; support explicit `evict(ClientBufferId)` (on `wl_buffer` destroy), `retain(...)` pruning, and `clear()` (on `GPU_LOST`).
     - Implement `ShmTextureCache`: safe `wgpu::Queue::write_texture` upload path for `wl_shm` buffers with damage-rect partial uploads (`x, y, w, h`) and pooled reusable textures keyed by surface/buffer ID, plus 1×1 cached textures for `wp_single_pixel_buffer_v1`.
     - Implement foreign-queue ownership transfer helpers (`VK_QUEUE_FAMILY_FOREIGN_EXT` acquire/release image memory barriers when `supports_queue_family_foreign` is enabled).
- **Done criteria:** Unit tests verify FourCC↔Vulkan↔`wgpu` format mapping (including opaque `XRGB` handling), `ShmTextureCache` full + partial damage uploads on `llvmpipe`, cache eviction, and (when `supports_dmabuf_export` is true) a loopback test exporting a `DmabufPanelTarget` and re-importing it through `DmabufImportCache` with pixel-exact verification.

#### `WP-B2`: Non-Blocking Explicit Sync Semaphore & Syncobj Pool
- **Owns:** `crates/kylver-gpu/src/explicit_sync.rs`
- **Depends on:** `WP-B0`
- **Reference sources:** [PoC Findings](../architecture/poc-rune-out-of-process.md) (P0 #1)
- **Tasks:**
  1. Implement `ExplicitSyncPool` (`#[expect(unsafe_code, reason = "...")]`):
     - Manage a bounded pool of reusable binary `VkSemaphore`s (and optional `VkFence`s for DRM scanout release export) with `VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT` support.
     - `import_acquire_sync_fd(&mut self, fd: OwnedFd) -> Result<SyncWaitHandle, GpuError>`: imports a client `SYNC_FD` (obtained either from a `linux-drm-syncobj-v1` timeline point via `DRM_IOCTL_SYNCOBJ_TIMELINE_TO_SYNC_FILE` or from `DMA_BUF_IOCTL_EXPORT_SYNC_FILE`) using `vkImportSemaphoreFdKHR` with `VK_SEMAPHORE_IMPORT_TEMPORARY_BIT`.
     - `export_release_sync_fd(&mut self) -> Result<(SyncSignalHandle, OwnedFd), GpuError>`: prepares a signal semaphore / fence whose `SYNC_FD` can be transferred back into a client's release `drm_syncobj` timeline point or attached to a DRM/KMS atomic commit (`IN_FENCE_FD`).
     - **Zero-stall retirement:** Tag in-flight semaphores with the `wgpu::SubmissionIndex` returned by `queue.submit(...)` (or Vulkan fence state) and recycle completed semaphores on `reclaim_completed()` at the start of each frame — zero `vkQueueWaitIdle` calls.
  2. Provide a clean no-op / implicit-sync fallback mode when `VulkanHostContext::supports_explicit_sync()` is `false` (such as `llvmpipe` or older drivers), reporting sync mode via diagnostics.
- **Done criteria:** Unit tests cover pool allocation, bounded growth cap, retirement lifecycle, graceful fallback when `supports_explicit_sync() == false`, and real `vkImportSemaphoreFdKHR` / `vkGetSemaphoreFdKHR` round-trip when hardware Vulkan explicit sync is available.

#### `WP-B3`: Pure Direct Scanout & KMS Plane Evaluator
- **Owns:** `crates/kylver-gpu/src/direct_scanout.rs`
- **Depends on:** `WP-B0`
- **Reference sources:** [PoC Findings](../architecture/poc-rune-out-of-process.md) (§1 & §2), `docs/architecture/workspace.md`
- **Tasks:**
  1. Define pure, Smithay-free input descriptors:
     - `OutputScanoutCaps`: output logical/physical size, scale, transform, supported KMS primary plane `(fourcc, modifier)` pairs, explicit sync support, and active color/CTM overrides.
     - `ScanoutCandidateSurface`: `ClientBufferId`, `WindowId`, logical/physical rect, opacity, opaque region coverage, `fourcc`, `modifier`, `buffer_transform`, `has_acquire_sync`, `has_ssd`, `has_subsurfaces_or_popups`, `rotation`.
     - `OverlayBlocker`: visible shell panel rects (excluding hidden/empty panels), notification toasts, HUDs, capture overlays, scrims, active drag/resize crossfades, and software cursor state.
  2. Implement `evaluate_direct_scanout(&OutputScanoutCaps, &[ScanoutCandidateSurface], &[OverlayBlocker]) -> DirectScanoutDecision`:
     - Returns `DirectScanoutDecision::DirectScanout { candidate_window, buffer_id, primary_plane_format }` when an unobstructed opaque fullscreen surface matches output geometry, has identity transform/scale/rotation, zero visible overlays/SSD/popups/crossfades, and matches a supported KMS primary plane `(fourcc, modifier)`.
     - Returns `DirectScanoutDecision::Composite { reason: DirectScanoutFallbackReason }` with an explicit structured reason enum (`NotFullscreen`, `NotOpaque`, `ObstructedByPanel`, `HasPopupOrSubsurface`, `ActiveAnimationOrCrossfade`, `UnsupportedFormatOrModifier`, `SoftwareCursorActive`, `CaptureInProgress`, `TransformMismatch`) for telemetry and `kylverctl status` diagnostics.
  3. Ensure `CaptureInProgress` (active screenshot, recording, or `zwlr_screencopy` frame) or `SoftwareCursorActive` cleanly falls back to compositing (unless hardware cursor plane is active, prepared for `WP-B12`).
- **Done criteria:** 100% pure, zero-`unsafe` module with thorough unit tests covering every `DirectScanoutFallbackReason`, fullscreen game → OSD overlay appears (instant fallback) → OSD hides (instant re-engage), and format/modifier filtering.

#### `WP-B4`: Layout-Aware In-Compositor Rune SSD (`kylver-ssd`)
- **Owns:** `crates/kylver-ssd/**`
- **Depends on:** `WP-B0`
- **Reference sources:** [ADR-001](../architecture/adr-001-shell-boundary-and-protocol.md), `crates/kylver-core/src/lib.rs` (`DecorationStyle`, `WindowPose`, `WindowState`), `crates/kylver-kit/src/{look.rs,icons.rs}`
- **Tasks:**
  1. Define `SsdNegotiationPolicy` and `SsdWindowSpec`:
     - Inputs: `WindowId`, title, app_id, `DecorationStyle` (`None` | `TilingBorder` | `TabStrip` | `FloatingTitlebar`), focused/grabbed/drop-target flags, floating state, tab group metadata (when `TabStrip`), `WindowPose`, and `SemanticTokens`.
     - Compute outer frame insets (`SsdInsets { top, bottom, left, right }`) and concentric inner/outer corner radii using `SemanticTokens::scaled_radius` and `concentric_inner_radius`.
  2. Implement pure hit-testing (`SsdHitZone`):
     - `BorderResize(ResizeEdge)`, `TitlebarDrag`, `ButtonClose`, `ButtonFloat`, `ButtonMaximize`, `TabSelect(usize)`, `TabClose(usize)`, `ClientArea`.
     - Map logical pointer coordinates through the window's inverse `WindowPose` transform before checking SSD zones so hit-testing remains accurate under scaling and rotation.
  3. Implement CPU-only Rune SSD layout & instance generation (`SsdRenderer` / `SsdSceneBuilder` using `rune::Runtime` with `FontSmoothing::Off` + `kylver_kit::KylverLook` + `IconName`):
     - `DecorationStyle::TilingBorder`: crisp 1px unfocused / 2px focused / grabbed / drop-target semantic-token rounded border frame (no titlebar overhead).
     - `DecorationStyle::FloatingTitlebar`: themed dark-first titlebar with centered/left title, app icon/accent dot, and float/maximize/close icon buttons matching `kylver-kit` density and parametric roundness.
     - `DecorationStyle::TabStrip`: compact tab header strip for stacked/tabbed containers showing active + inactive window tabs and close affordances.
     - Cache per-window `Vec<rune::render::Instance>` + shared SSD `rune::text::Atlas` and dirty-track by `(title, size, style, focus_state, theme_revision)` so idle windows emit zero Rune relayout work.
- **Done criteria:** `unsafe_code = "deny"`, zero Smithay/Vulkan deps; unit tests verify inset math, concentric roundness, inverse-transformed hit-zone checks for all 4 `DecorationStyle` variants, and offscreen Rune instance generation + dirty-cache hit behavior.

---

### Wave B2 — Single-Pass `wgpu` Pipeline & Backdrop Blur (2 Parallel Workstreams)

#### `WP-B5`: Single-Pass `wgpu` Scene Compositor, `WindowPose` WGSL Shaders, SDF Clipping & Direct-Texture Panel Host
- **Owns:** `crates/kylver-gpu/src/compositor.rs`, `crates/kylver-gpu/src/shaders/scene.wgsl`, `crates/kylver-gpu/src/panel_host.rs`
- **Depends on:** `WP-B1`, `WP-B2`, `WP-B4`
- **Reference sources:** `crates/kylver-compositor/src/backend/render.rs`, [PoC Findings](../architecture/poc-rune-out-of-process.md) (P0 #2 & #4)
- **Tasks:**
  1. Author `shaders/scene.wgsl`:
     - Unified textured quad + solid fill pipeline supporting:
       - Full 2D `WindowPose` affine matrix (`rect`, `scale`, normalized `anchor`, clockwise `rotation`, output projection).
       - Concentric rounded-rectangle SDF clipping (`corner_radius_px`, anti-aliased 1px analytical AA edge) applied uniformly to client surfaces, resize crossfades, and grow-pad fills.
       - UV source sub-rect cropping (for Wayland `wp_viewport`, CSD window geometry offset, and 1:1 native resize cropping without stretching).
       - Opacity modulation (`pose.opacity * crossfade_alpha`) and `force_opaque_alpha` flag for `XRGB*`/`XBGR*` DMA-BUFs.
       - Clean premultiplied-alpha blending (`BlendState::PREMULTIPLIED_ALPHA_BLENDING`) matching Rune and Wayland surface conventions.
  2. Implement `SceneCompositor` (`crates/kylver-gpu/src/compositor.rs`):
     - Define Smithay-free `SceneFrame` IR: output size/scale, clear color (`kylver-tokens` `surface.base`), back-to-front ordered `SceneLayer` items (`ClientWindow` with optional `ResizeCrossfade` + `GrowPad`, `SsdOverlay`, `PopupSurface`, `ShellPanel` with `PanelGlassSpec`, `BackdropScrim`, `SoftwareCursor`).
     - Pre-allocate uniform ring/slab buffer and cached per-surface/per-panel bind groups (zero per-frame `create_buffer`/`create_bind_group` churn in steady state).
     - Record all passes into **one** `wgpu::CommandEncoder` and submit once per frame (`render_frame_into_view(&mut self, encoder, target_view, &SceneFrame, &mut MemfdPanelHost, ...)`).
     - Integrate `kylver-ssd` instance draws directly into the compositor's shared `rune::render::Renderer` pass so SSD renders in-pass at native output resolution with `WindowPose` transform inheritance.
  3. Upgrade `MemfdPanelHost` (`crates/kylver-gpu/src/panel_host.rs`):
     - Add `PanelTargetMode::InternalTexture` (Stage B default) alongside Stage A's `Dmabuf` / `OffscreenPixels` modes: panels render via `rune::render::Renderer` directly into a `wgpu::Texture` (`RENDER_ATTACHMENT | TEXTURE_BINDING`) on the shared `VulkanHostContext` device with cached `wgpu::TextureView` + `wgpu::BindGroup` — eliminating DMA-BUF export/re-import and CPU readback completely in Stage B.
     - Allow `MemfdPanelHost::encode_dirty_panels(&mut self, encoder: &mut wgpu::CommandEncoder)` so dirty Rune panel rasterization happens inside the exact same `CommandEncoder` / `vkQueueSubmit` as the scene composite!
- **Done criteria:** Headless `llvmpipe` pixel tests in `kylver-gpu` verify: (a) rotated + anchored + scaled client surface renders accurately, (b) SDF corner clipping rounds corners cleanly with smooth AA and respects `0%` (square) vs `100%` vs `200%` roundness, (c) `XRGB` buffers composite opaque regardless of garbage alpha bytes, (d) resize crossfade blends old + new textures cleanly, (e) `MemfdPanelHost` in `InternalTexture` mode composites text-bearing panels in a single `CommandEncoder` with zero GPU work when `frame_seq` is unchanged.

#### `WP-B6`: Scissor-Clipped Frosted-Glass Backdrop Blur, Drop Shadows & Async Offscreen Capture Readback
- **Owns:** `crates/kylver-gpu/src/backdrop_blur.rs`, `crates/kylver-gpu/src/shaders/blur.wgsl`, `crates/kylver-gpu/src/capture_readback.rs`
- **Depends on:** `WP-B1`
- **Reference sources:** [PoC Findings](../architecture/poc-rune-out-of-process.md) (§2 & P1 #2), `crates/kylver-tokens/src/tokens.rs` (`TransparencyTokens`, `SurfaceEffectsTokens`), `crates/kylver-compositor/src/capture.rs`
- **Tasks:**
  1. Author `shaders/blur.wgsl` and `BackdropBlurPipeline` (`crates/kylver-gpu/src/backdrop_blur.rs`):
     - Implement a 2-pass separable Gaussian (or half-resolution Dual-Kawase downsample/upsample) blur pyramid backed by lazily allocated output-sized ping-pong `wgpu::Texture`s (zero allocation when no panel requests `blur_px > 0`).
     - **Scissor-clipped region optimization (PoC P1 #2):** Compute the padded bounding box (`blur_rect + halo`) of each visible panel with `PanelGlassSpec.blur_px > 0` (and optional frosted floating windows); restrict blur passes via `set_scissor_rect` so blurring a `360×456` panel at 4K touches only ~2% of pixels.
     - Composite the blurred backdrop behind the panel with SDF rounded-rect clipping, subtle tint/saturation from `TransparencyTokens`, and optional soft outer drop shadow from `SurfaceEffectsTokens`.
     - Skip all blur passes (`0` passes, `0` texture copies) whenever no visible surface has `blur_px > 0` or `frosted_glass` is disabled in tokens.
  2. Implement `AsyncCaptureReadback` (`crates/kylver-gpu/src/capture_readback.rs`):
     - Provide a pooled 2-slot `wgpu::Buffer` (`COPY_DST | MAP_READ`) staging ring for copying a cropped region `[x, y, w, h]` of a composited `wgpu::Texture` into tightly packed opaque RGBA8 bytes (handling `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT` = 256-byte row pitch stripping).
     - Support both synchronous one-shot readback (for instant screenshots and `zwlr_screencopy_v1`) and non-blocking double-buffered async readback (for 30/60 fps video recording without stalling DRM VSync).
     - Support rendering a capture-filtered scene (`exclude_capture_ui = true`) into an internal capture texture when `capture-overlay` or `capture-hud` is visible on screen, or copying directly from the main composited output texture when neither capture UI panel is visible (avoiding a redundant full-scene re-render!).
- **Done criteria:** Headless `llvmpipe` pixel tests verify: (a) checkerboard/text client surface behind a `PanelGlassSpec { blur_px: 16, opacity_u8: 210 }` panel produces measurably blurred pixels strictly inside the panel's rounded rect and untouched sharp pixels outside it, (b) `blur_px == 0` executes zero blur passes, and (c) `AsyncCaptureReadback` accurately reads back arbitrary unaligned crop regions (e.g. `333×211`) with opaque alpha normalization.

---

### Wave B3 — Compositor Protocol & Scene Integration (2 Parallel Workstreams)

#### `WP-B7`: `linux-drm-syncobj-v1`, Vulkan-Driven `zwp_linux_dmabuf_v1` Feedback & Buffer Lifecycle Hooks
- **Owns:** `crates/kylver-compositor/src/syncobj.rs`, `crates/kylver-compositor/src/state.rs` (buffer/dmabuf/syncobj sections)
- **Depends on:** `WP-B1`, `WP-B2`
- **Tasks:**
  1. Implement `syncobj.rs`:
     - Wire `wp_linux_drm_syncobj_manager_v1` (via Smithay's `drm_syncobj` module if available in `0.7`, or direct `wayland-protocols` `linux_drm_syncobj_v1` dispatch) gated on `VulkanHostContext::supports_explicit_sync()` and DRM render-node FD availability.
     - Track per-surface pending acquire `(drm_syncobj_fd, point: u64)` and release `(drm_syncobj_fd, point: u64)` timeline sync points on `wl_surface::commit`.
     - Enforce protocol validation errors (e.g. `no_buffer`, `no_acquire_point`, `no_release_point`, `conflicting_points`) per the `linux-drm-syncobj-v1` specification.
     - Provide helpers to export an acquire `SYNC_FD` (via `DRM_IOCTL_SYNCOBJ_TIMELINE_TO_SYNC_FILE`) before GPU sampling and import the compositor's release `SYNC_FD` back into the client's release timeline point once submitted.
  2. Wire Vulkan-driven `zwp_linux_dmabuf_v1` advertisement in `state.rs`:
     - Replace `GlesRenderer::dmabuf_formats()` queries with the `(fourcc, modifier)` table reported by `VulkanHostContext` (`WP-B0`), plus scanout tranche hints from KMS primary-plane formats so Wayland clients (games, browsers, terminals) allocate scanout-compatible DMA-BUFs directly.
     - Hook `wl_buffer` destruction listeners to enqueue `ClientBufferId` evictions for `DmabufImportCache` / `ShmTextureCache` so GPU memory is reclaimed immediately when clients drop buffers.
- **Done criteria:** Headless Wayland integration tests in `crates/kylver-compositor/tests/` verify: (a) `zwp_linux_dmabuf_v1` advertises Vulkan formats, (b) `wp_linux_drm_syncobj_manager_v1` protocol validation and surface commit tracking work cleanly, and (c) destroying a `wl_buffer` enqueues its `ClientBufferId` for GPU cache eviction.

#### `WP-B8`: Unified Stage B Scene Builder, SSD Pointer Routing & `wgpu` Capture Integration
- **Owns:** `crates/kylver-compositor/src/backend/scene.rs`, `crates/kylver-compositor/src/capture.rs`, `crates/kylver-compositor/src/focus.rs`
- **Depends on:** `WP-B4`, `WP-B5`, `WP-B6`
- **Tasks:**
  1. Implement `backend/scene.rs` (Stage B replacement for `GlesRenderer`-coupled `render.rs`):
     - Translate live `KylverState` (workspaces, `WindowPose`s, `ManagedWindow` Wayland/X11 surfaces, `PopupManager` popups, X11 override-redirect windows, `kylver_shell_v1` panels with `PanelGlassSpec`, backdrop scrims, resize crossfade snapshots, and software/client cursor) into `kylver_gpu::compositor::SceneFrame` + `ScanoutCandidateSurface`/`OverlayBlocker` descriptors.
     - Synchronize dirty client buffers (`Dmabuf` → `DmabufImportCache`, `wl_shm` → `ShmTextureCache`, single-pixel → solid/1×1 texture) and release `wl_buffer::release` callbacks after GPU submission completes (or immediately for copied `wl_shm` buffers).
     - Preserve the Niri-style 1:1 native resize crossfade (capturing the outgoing committed `wgpu::Texture` reference — zero extra GPU copy — and blending over `RESIZE_CROSSFADE_DURATION`) and grow-pad strips.
     - Integrate `kylver-ssd::SsdSceneBuilder` for every managed window based on `WindowPose.decorations` and CSD/SSD negotiation; sync `SsdInsets` into `kylver_core` content geometry so tiled/floating clients receive accurate configure sizes.
  2. Wire SSD pointer hit-testing in `focus.rs` / `state.rs`:
     - Route clicks and drags on `SsdHitZone::{TitlebarDrag, BorderResize, ButtonClose, ButtonFloat, ButtonMaximize, TabSelect}` into `kylver_core::Action` and update hover cursor shape (`wp_cursor_shape_v1` resize arrows / pointer).
  3. Migrate `capture.rs` off `GlesRenderer`:
     - Replace `capture_region_gles` with `capture_region_wgpu` powered by `kylver_gpu::capture_readback::AsyncCaptureReadback`.
     - Reuse the already-composited output texture whenever `capture-overlay` and `capture-hud` are not visible; fall back to a filtered offscreen `SceneCompositor` pass only when capture chrome is on screen.
     - Preserve all existing screenshot, video recording (`ffmpeg`), clipboard copy, and `zwlr_screencopy_v1` behaviors and integration tests.
- **Done criteria:** Existing `capture_integration.rs`, `headless_wayland.rs`, and `two_process_e2e.rs` tests pass; new tests verify SSD hit-zone interactions (titlebar drag starts move grab, close button closes window, tab click switches active tab) and `SceneFrame` construction for tiled, floating, rotated, and fullscreen windows.

---

### Wave B4 — Presentation Backends (2 Parallel Workstreams)

#### `WP-B9`: Nested `winit` + `wgpu::Surface` Backend
- **Owns:** `crates/kylver-compositor/src/backend/nested.rs`
- **Depends on:** `WP-B5`, `WP-B6`, `WP-B7`, `WP-B8`
- **Tasks:**
  1. Replace `smithay::backend::winit::init_from_attributes::<GlesRenderer>` with a direct `winit` window + `wgpu::Surface` created on `VulkanHostContext`'s shared `wgpu::Instance` and configured on its `wgpu::Device` (`PresentMode::Fifo` / `Mailbox` fallback, `TextureFormat` matched to surface capabilities).
  2. Preserve full nested input handling (`winit` keyboard/pointer/scroll/resize/focus events mapped into `KylverState`), Wayland client dispatch, `XWaylandHost`, `IpcServer`, `DbusBridge`, and trusted `kylver-shell` spawning.
  3. Render every nested frame through `SceneCompositor` + `BackdropBlurPipeline` + `MemfdPanelHost` (`InternalTexture` mode) + `kylver-ssd` into the `wgpu::SurfaceTexture` in a single `CommandEncoder` submit, then run due `capture_region_wgpu` work.
  4. Handle `wgpu::SurfaceError::{Lost, Outdated}` via surface reconfigure and trigger `GPU_LOST` recovery cleanly if the device is lost.
  5. Advertise Vulkan `zwp_linux_dmabuf_v1` formats + `linux-drm-syncobj-v1` (when supported) so hardware-accelerated nested clients (Ghostty, Kitty, Chromium, Firefox, Vulkan demos) render zero-copy inside the nested window.
- **Done criteria:** `mise run dev` launches cleanly on hardware Vulkan and software `llvmpipe`, displays frosted-glass blurred `kylver-shell` panels, rounded SDF client windows, Rune SSD floating titlebars, and passes `kylverctl` + screenshot/recording smoke checks.

#### `WP-B10`: Bare-Metal DRM/KMS Vulkan Swapchain & Direct Scanout Backend
- **Owns:** `crates/kylver-gpu/src/scanout_target.rs`, `crates/kylver-compositor/src/backend/drm.rs`
- **Depends on:** `WP-B3`, `WP-B5`, `WP-B6`, `WP-B7`, `WP-B8`
- **Tasks:**
  1. Implement `ScanoutSwapchain` (`crates/kylver-gpu/src/scanout_target.rs`, `#[expect(unsafe_code, reason = "...")]`):
     - Import pre-allocated GBM scanout DMA-BUF slots (triple-buffered) as renderable `wgpu::Texture`s (`RENDER_ATTACHMENT | COPY_SRC`, `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT`) on `VulkanHostContext`, keyed by slot handle so there is zero per-frame allocation or import.
     - Export an explicit release `SYNC_FD` (or synchronize via `wgpu::Device::poll` fallback when explicit sync is unavailable) for atomic KMS `IN_FENCE_FD` handoff.
  2. Refactor `crates/kylver-compositor/src/backend/drm.rs`:
     - Remove `EGLDisplay`, `EGLContext`, `GlesRenderer`, `init_gles_renderer`, and `#[expect(unsafe_code)]` from `drm.rs`.
     - Initialize `VulkanHostContext::new_for_drm_node(Some(primary_node))` matched to the `libseat`-opened primary DRM GPU.
     - On each VBlank-ready frame:
       1. Run `evaluate_direct_scanout(...)` (`WP-B3`).
       2. **Fast path (Direct Scanout):** Export the fullscreen client's DMA-BUF to a DRM framebuffer (cached per `ClientBufferId`), attach acquire `IN_FENCE_FD` if explicit sync is active, and commit directly to the DRM CRTC primary plane — **0 `wgpu` passes, 0 blur passes, 0 panel passes**.
       3. **Composited path:** Acquire next free `ScanoutSwapchain` slot, encode dirty Rune panels + Rune SSD + client scene + scissor-clipped backdrop blur + cursor in **one** `CommandEncoder` / `vkQueueSubmit`, and queue the GBM framebuffer on the DRM surface.
     - Preserve VBlank-paced `kylver-shell` `frame_done` delivery, `Ctrl+Alt+F1..F12` VT switching, `libseat` pause/resume (re-importing/resetting scanout buffers cleanly on resume), and `capture_region_wgpu`.
- **Done criteria:** Bare-metal TTY launch (`mise run vt:release`) boots with zero EGL/GLES initialization; `drm.rs` compiles with zero `unsafe` blocks; Direct Scanout engages for fullscreen clients and drops back cleanly in 1 frame when `StartMenu`, `kylver.osd`, or `NotificationToastSurface` opens.

---

### Wave B5 — GLES Retirement, `GPU_LOST` Recovery & Final Verification (Sequential Gate)

#### `WP-B11`: Legacy GLES Removal, End-to-End `GPU_LOST` Recovery, Benchmarks & Documentation Refresh
- **Owns:** `crates/kylver-compositor/src/backend/render.rs` (delete), `Cargo.toml`, `deny.toml`, `README.md`, `docs/architecture/workspace.md`, `crates/kylver-compositor/tests/**`
- **Depends on:** `WP-B9`, `WP-B10`
- **Tasks:**
  1. Remove legacy Stage A GLES rendering code (`crates/kylver-compositor/src/backend/render.rs`, `GlesRenderer` imports) and drop `"renderer_gl"` from `smithay` features in root `Cargo.toml` (verifying `cargo tree` no longer pulls EGL/GLES into `kylver`).
  2. Wire end-to-end `GPU_LOST` recovery across both `drm.rs` and `nested.rs`:
     - On `GpuError::DeviceLost` or `VulkanHostContext::gpu_lost()`, recreate `VulkanHostContext`, flush `DmabufImportCache` / `ShmTextureCache` / `ScanoutSwapchain` / `BackdropBlurPipeline` / `SsdRenderer`, call `MemfdPanelHost::handle_gpu_reset()`, and broadcast `kylver_shell_manager_v1::gpu_reset` so `kylver-shell` re-uploads full `R8` glyph atlases without restarting or dropping user windows.
  3. Add automated headless/offscreen verification suite:
     - Golden pixel tests on `llvmpipe` covering: (a) tiled + floating windows with `kylver-ssd` chrome and parametric roundness, (b) rotated/scaled `WindowPose`, (c) live frosted-glass backdrop blur over client content, (d) Direct Scanout transition sequence (fullscreen → overlay → fullscreen), (e) `GPU_LOST` mid-session recovery, and (f) `zwlr_screencopy` + screenshot capture excluding `capture-overlay`/`capture-hud`.
     - Add a lightweight benchmark harness (`cargo test --release --ignored` or dedicated bench binary) verifying steady-state CPU prepare time (`< 80 µs`), `vkQueueSubmit` count (`== 1` per composited frame, `== 0` in Direct Scanout), and zero per-frame allocations in the hot loop.
  4. Update [README.md](../../README.md) (remove stale "Early repository initialization" banner, document Stage B architecture) and [docs/architecture/workspace.md](../architecture/workspace.md) (confirm `unsafe` quarantine invariant holds strictly for GPU code in `kylver-gpu`).
- **Done criteria:** Full `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`) passes with zero warnings; `renderer_gl` is gone; `kylver-shell` remains 0 MiB GPU memory; all integration and pixel tests pass cleanly.

---

## Follow-Up Hardware Polish (Wave B6 — PoC P2)

Once Wave B5 (`WP-B11`) is merged and daily-driven, two independent P2 hardware optimizations can land in parallel without blocking Stage B completion:

#### `WP-B12`: Hardware Cursor Plane & Multi-Plane KMS Overlay Promotion
- **Owns:** `crates/kylver-gpu/src/direct_scanout.rs`, `crates/kylver-compositor/src/backend/drm.rs`
- **Depends on:** `WP-B11`
- **Tasks:**
  1. Promote pointer cursors onto the DRM `DRM_PLANE_TYPE_CURSOR` plane so pointer movement never triggers GPU compositing or breaks Direct Scanout (keeping software cursor fallback when cursor size/format exceeds hardware plane caps).
  2. Extend `evaluate_direct_scanout` to promote non-blurred Rune HUDs/toasts (`PanelGlassSpec.blur_px == 0`, e.g., FPS counters, compact OSD pills) onto a KMS hardware overlay plane above the fullscreen client's primary plane — preserving `0` GPU composite passes even while a HUD is visible (PoC P2 #2).

#### `WP-B13`: Hardware CRTC CTM Offload (Night Light) & Shared Multi-Panel Atlas Optimization
- **Owns:** `crates/kylver-compositor/src/backend/drm.rs`, `crates/kylver-gpu/src/panel_host.rs`
- **Depends on:** `WP-B11`
- **Tasks:**
  1. Offload color-temperature / Night Light 3×3 matrix transforms to the DRM CRTC `CTM` property so Direct Scanout stays active when Night Light is enabled (PoC P2 #1).
  2. Share a single `rune::render::Renderer` (and optional bounded atlas pool) across `MemfdPanelHost` panels and `kylver-ssd` when scaling past 10+ simultaneous panels/popups/toasts to bound host VRAM (PoC P1 #3).

---

## Performance Targets & Verification Matrix

### Target Frame Budgets (Release Build, Hardware GPU — e.g., RTX / RADV)

| Metric | Stage B Target | Notes |
| --- | --- | --- |
| GPU submissions per composited output VSync | **`1` `vkQueueSubmit`** | Dirty panels + SSD + blur + composite batched in one `CommandEncoder` |
| GPU submissions during Direct Scanout | **`0`** | Unobstructed fullscreen opaque client bypasses `wgpu` entirely |
| Host compositor CPU prepare time (steady state) | **`< 80 µs`** | Pre-allocated uniforms & cached bind groups; zero per-frame allocations |
| Blur pixel touch at 4K (360×456 panel) | **`~2%` of output** | Scissor-clipped to `PanelGlassSpec` bounds + blur halo |
| Total click-to-scanout latency (shell + compositor) | **`< 2.0 ms`** | Comfortable headroom for 120–240 Hz displays (`8.33 ms` / `4.16 ms` budgets) |
| `kylver-shell` GPU memory | **`0 MiB`** | Unchanged; remains 100% CPU-side `FontSmoothing::Off` |

### Hardware & Environment Validation Matrix

- **Headless CI / `llvmpipe` (Automated in `mise run test`):** All unit tests, `SceneCompositor` / `BackdropBlurPipeline` / `kylver-ssd` / `AsyncCaptureReadback` pixel assertions, `two_process_e2e.rs`, `headless_wayland.rs`, and `capture_integration.rs`.
- **Nested Dev (`mise run dev` on Wayland/X11 host):** Hardware Vulkan + software fallback, frosted-glass blur over live Wayland apps, rotated/rounded `WindowPose`, Rune SSD titlebar drag/close/tabs, screenshots/recording.
- **Bare-Metal TTY (`mise run vt:release`):**
  - **AMD RADV / Intel ANV:** Modifiers, `linux-drm-syncobj-v1`, Direct Scanout engage/disengage on fullscreen game + `kylver.osd`, `Ctrl+Alt+F1..F12` VT switch pause/resume.
  - **NVIDIA Proprietary:** Explicit sync (`VK_KHR_external_semaphore_fd` + `drm_syncobj`), DRM format modifier negotiation (including linear fallback when required), no frame pacing stalls or visual tearing.

---

## Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **`wgpu-hal` image layout tracking vs. external DMA-BUF / `VK_QUEUE_FAMILY_FOREIGN_EXT` barriers** | Validation errors or stale/corrupted client frames on AMD/NVIDIA | Use `wgpu::CommandEncoder::as_hal_mut` (or dedicated pre/post submit barrier command buffers on the same `VkQueue`) to transition imported images strictly between `GENERAL`/`SHADER_READ_ONLY_OPTIMAL` and foreign queue ownership; test under `VK_LAYER_KHRONOS_validation` in debug runs. |
| **Driver quirks with `VK_EXT_image_drm_format_modifier` (especially NVIDIA & `llvmpipe`)** | Failure to import client DMA-BUFs or allocate scanout targets | Probe exact modifier support via `vkGetPhysicalDeviceFormatProperties2`, advertise only driver-verified `(fourcc, modifier)` pairs in `zwp_linux_dmabuf_v1`, and keep explicit linear + `wl_shm` fallbacks tested on every run. |
| **Removing `smithay::backend::winit` breaks nested input plumbing** | Regression in nested dev keyboard/pointer/resize handling | Keep `winit` event translation cleanly isolated in `nested.rs` with unit tests for key/pointer/axis/resize mapping; ensure `winit` version stays lockstepped with Rune's `[patch.crates-io]` pin in root `Cargo.toml`. |
| **Video recording readback stalling VSync** | Frame drops during 60 fps screen recording | Use double-buffered non-blocking `AsyncCaptureReadback` staging buffers in `WP-B6` so frame `N` maps while frame `N+1` copies, avoiding synchronous `device.poll(Wait)` in the recording hot path. |
| **Multi-monitor support in bare-metal DRM** | Single-output assumptions blocking future multi-display setups | Keep `ScanoutSwapchain`, `BackdropBlurPipeline` ping-pong targets, and `evaluate_direct_scanout` strictly per-output (`OutputId`) from day one, even while `drm.rs` initially drives the primary connector. |

---

## Global Definition of Done (Every Work Package)

- `cargo fmt --all --check` passes.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` passes.
- `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features` passes.
- `cargo test --workspace --all-targets --all-features` passes in headless isolated mode (`mise run test`).
- `cargo deny --all-features --workspace check` passes, preserving all layering invariants in [workspace.md](../architecture/workspace.md) (`kylverctl` stays tiny, `kylver-shell*` never links GPU/Smithay crates, `kylver-ssd` stays Smithay/Vulkan-free, and GPU `unsafe` remains quarantined to `kylver-gpu`).
- `typos` and `luau-check` pass with zero regressions.
