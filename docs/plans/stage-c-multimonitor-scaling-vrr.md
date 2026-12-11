# Engineering Proposal: Multi-Monitor, Fractional Scaling & VRR Battle-Testing (Stage C)

> **Target baseline:** Stage B Vulkan/`wgpu` compositor (`origin/stage-b/integration`, [stage-b-vulkan-compositor.md](./stage-b-vulkan-compositor.md))
> **Companion roadmap:** [Stage D: HDR, Wide Gamut & Color Management](./stage-d-hdr-color-management.md) — mounts onto Stage C's per-output `OutputId` / `OutputRuntime` seam for mixed SDR+HDR multi-monitor sessions.
> **Primary goal:** Evolve Kylver from a single-connector, 1.0×-rendered, fixed-refresh bare-metal prototype into a battle-tested multi-monitor, hybrid-GPU, mixed-DPI, VRR/tearing-capable daily-driver Wayland desktop — while strictly preserving all workspace invariants ([workspace.md](../architecture/workspace.md) and [deny.toml](../../deny.toml)).

---

## 1. Executive Summary & Current Stage B Baseline

Stage B successfully eliminated EGL/`GlesRenderer` (`renderer_gl`), unified all GPU composition under a single-`vkQueueSubmit` Vulkan/`wgpu` pipeline (`kylver-gpu`), added Direct Scanout + KMS hardware cursor & overlay plane promotion + CRTC CTM offload, and kept `kylver-shell` at **0 MiB GPU memory** via `memfd` Rune rings.

A line-by-line audit of `origin/stage-b/integration` reveals a strong protocol/GPU foundation paired with **six concrete single-output, 1.0×, and fixed-refresh assumptions** that must be systematically resolved.

### 1.1 What Stage B Already Has (Ready to Build On)

| Subsystem | Verified Baseline on `origin/stage-b/integration` | Reference |
| --- | --- | --- |
| **Vulkan DRM Node Matching** | [`VulkanHostContext::new_for_drm_node`](../../crates/kylver-gpu/src/device.rs) already queries `VK_EXT_physical_device_drm` (`AdapterDrmNodes`) and probes `VK_EXT_image_drm_format_modifier` + explicit sync. | [device.rs](../../crates/kylver-gpu/src/device.rs) |
| **Scanout & Direct Scanout Engine** | [`ScanoutSwapchain`](../../crates/kylver-gpu/src/scanout_target.rs), [`ScanoutCpuFallback`](../../crates/kylver-gpu/src/scanout_target.rs), and [`OutputScanoutCaps`](../../crates/kylver-gpu/src/direct_scanout.rs) are already clean, per-output data structures accepting `scale: f32` and `transform: OutputTransform`. | [scanout_target.rs](../../crates/kylver-gpu/src/scanout_target.rs), [direct_scanout.rs](../../crates/kylver-gpu/src/direct_scanout.rs) |
| **Per-CRTC Hardware Offloads** | [`DrmHardwareCursor`](../../crates/kylver-compositor/src/backend/drm.rs) (atomic + legacy), KMS overlay plane promotion, and [`DrmCtmController`](../../crates/kylver-compositor/src/ctm.rs) (Night Light CTM blobs) already operate on an explicit `crtc::Handle`. | [drm.rs](../../crates/kylver-compositor/src/backend/drm.rs), [ctm.rs](../../crates/kylver-compositor/src/ctm.rs) |
| **Monitor Persistence & Shell UI** | [`MonitorConfigStore`](../../crates/kylver-compositor/src/monitors.rs) persists per-connector `monitors.toml` (`width`, `height`, `refresh_mhz`, `scale_120`, `transform`, `x`, `y`, `mirror_of`). [`extensions/kylver.monitor`](../../extensions/kylver.monitor/init.luau) already renders a multi-monitor arrangement map and fractional scale pills. | [monitors.rs](../../crates/kylver-compositor/src/monitors.rs), [panel.luau](../../extensions/kylver.monitor/panel.luau) |
| **Out-of-Process Multi-Output Shell** | [`kylver_shell_panel_v1::configure`](../../protocols/kylver-shell-v1.xml) already carries `scale_120` & `output_name`. [`kylver-shell-core`](../../crates/kylver-shell-core/src/host.rs) already tracks `OutputChangeEvent::{Added, Updated, Removed}`, runs `mount_bar_for_output` per `wl_output`, and passes `scale` into [`CpuPanelRuntime`](../../crates/kylver-shell-core/src/panel_runtime.rs) (`Env::new(true, safe_scale)`, `FontSmoothing::Off`). | [kylver-shell-v1.xml](../../protocols/kylver-shell-v1.xml), [host.rs](../../crates/kylver-shell-core/src/host.rs), [panel_runtime.rs](../../crates/kylver-shell-core/src/panel_runtime.rs) |
| **Scale-Aware CPU SSD Builder** | [`SsdSceneBuilder`](../../crates/kylver-ssd/src/renderer.rs) already exposes `with_scale(f32)` / `set_scale(f32)` and includes `scale_bits` in its per-window cache key. | [renderer.rs](../../crates/kylver-ssd/src/renderer.rs) |
| **Wayland Globals Advertised** | `wp_viewporter`, `wp_fractional_scale_manager_v1`, `zwp_linux_dmabuf_v1`, `wp_linux_drm_syncobj_manager_v1`, `zwlr_screencopy_manager_v1`, and `org.freedesktop.portal.Settings` are already registered. | [state.rs](../../crates/kylver-compositor/src/state.rs), [syncobj.rs](../../crates/kylver-compositor/src/syncobj.rs), [capture.rs](../../crates/kylver-compositor/src/capture.rs), [dbus.rs](../../crates/kylver-compositor/src/dbus.rs) |

### 1.2 Verified Gaps & Single-Output / 1.0× / Fixed-Hz Assumptions

| Gap Area | Exact Code Finding on `origin/stage-b/integration` | User-Visible Failure Mode |
| --- | --- | --- |
| **1. No `OutputId` in `kylver-core`** | [`CompositorState`](../../crates/kylver-core/src/lib.rs) has a single `output_size: Size`, single `top_inset: i32`, single `active_workspace: u32`, and zero `OutputId` type anywhere in the workspace. [`SpringReconciler`](../../crates/kylver-core/src/spring.rs) manages one global `WorkspaceSlide`. | Impossible to host independent outputs, per-monitor workspaces, or L-shaped multi-monitor pointer traversal. |
| **2. Single-GPU, Single-Connector, Static Boot DRM** | [`drm.rs`](../../crates/kylver-compositor/src/backend/drm.rs) opens only `udev::primary_gpu(seat)` once, picks one connector (`pick_primary_connector`), and stores one `DrmSurface`, `crtc`, `Swapchain`, `ScanoutSwapchain`, `DrmHardwareCursor`, `DrmCtmController`, and `vblank_pending: bool` on `DrmRuntime`. No `UdevBackend` event source is registered in `calloop`. | Second monitors stay black; hotplugging USB-C/HDMI docks does nothing; dGPU-wired ports on hybrid laptops are invisible. |
| **3. Broken End-to-End Fractional Scaling** | (a) [`FractionalScaleHandler::new_fractional_scale`](../../crates/kylver-compositor/src/state.rs#L4673-L4681) **hardcodes `fs.set_preferred_scale(1.0)`** and never re-emits preferred scale on scale/output change.<br>(b) [`drm.rs`](../../crates/kylver-compositor/src/backend/drm.rs#L1679-L1680) hardcodes `OutputScanoutCaps { scale: 1.0, transform: OutputTransform::Normal }`.<br>(c) [`StageBSceneHost::render_frame_into_view`](../../crates/kylver-compositor/src/backend/scene.rs) and [`scene.wgsl`](../../crates/kylver-gpu/src/shaders/scene.wgsl) emit **logical** `pose.rect` coordinates directly into **physical** `output_size` without scaling, edge-snapping, or output rotation.<br>(d) [`sync_and_encode_shell_panels`](../../crates/kylver-compositor/src/backend/scene.rs#L2747) allocates [`MemfdPanelHost`](../../crates/kylver-gpu/src/panel_host.rs) targets at **logical** `panel.geometry` pixels even though `CpuPanelRuntime` builds Rune instances at `scale`. | Setting `scale_120 = 180` (1.5×) on a 4K display shrinks the entire desktop into the top-left `2560×1440` quadrant; clients stay at 1.0×; Rune panels clip or blur; Direct Scanout breaks on scaled/rotated displays. |
| **4. Single-Output Shell & State Tracking** | [`KylverState`](../../crates/kylver-compositor/src/state.rs) holds one `output: Output` and one `output_info: OutputSummary`; `apply_monitor_set` rejects any other connector name; [`ShellProtocolState::configure_all_panels`](../../crates/kylver-compositor/src/shell_protocol.rs#L434) sends the primary output's dimensions/scale to **every** panel. | Bars on secondary monitors receive wrong geometry/DPI and cannot maintain independent exclusive zones. |
| **5. Zero VRR, Mixed-Hz Pacing, or Tearing** | No `vrr_supported` / `use_vrr` calls; no `VrrMode` in config/IPC; no `wp_tearing_control_v1` or async page-flip; single `rt.vblank_pending` + `rt.last_client_frame_cb` paced to one `output_info.refresh_mhz`. | VRR monitors stay fixed-Hz; a 60 Hz secondary display throttles a 240 Hz primary display; competitive games cannot use async tearing under Direct Scanout. |
| **6. Single-Output Screencopy & No PipeWire Portal** | [`CaptureManager`](../../crates/kylver-compositor/src/capture.rs) assumes a single output for `zwlr_screencopy_manager_v1` and `CaptureTarget::FullScreen`. [`dbus.rs`](../../crates/kylver-compositor/src/dbus.rs) serves only `org.freedesktop.portal.Settings` — no `ext-image-copy-capture-v1` or PipeWire ScreenCast portal path. | Browser/OBS/Discord screen sharing and multi-monitor region/output screenshots do not work out of the box. |

---

## 2. Target Architecture

The target design preserves **one shared `VulkanHostContext` on the primary render GPU** while fanning out to **N independent `OutputRuntime` pipelines** across **M DRM devices** (`udev` hotplug), driven by a **pure multi-output `kylver-core` reducer** and a **physical-pixel-snapped fractional coordinate pipeline**.

```mermaid
flowchart TD
    subgraph Hotplug["1. Hardware Discovery & Session"]
        Udev["UdevBackend (calloop)\nAdded / Changed / Removed"]
        Seat["LibSeatSession\nVT Pause / Resume"]
    end

    subgraph GPU["2. Multi-GPU Registry (kylver-compositor + kylver-gpu)"]
        PrimaryGPU["Primary Render GPU\nSingle VulkanHostContext + MemfdPanelHost\nSceneCompositor + SsdEngine Pool"]
        SecGPU["Secondary Display GPUs\nDrmDevice + GbmDevice (dGPU / DisplayLink)"]
    end

    subgraph Outputs["3. Independent Per-Output Runtimes (OutputId)"]
        OutA["OutputRuntime A (e.g. DP-1 1440p@240Hz 1.0x VRR)\nDrmSurface + ScanoutSwapchain + BlurTargets\nDrmHardwareCursor + DrmCtmController + VrrController"]
        OutB["OutputRuntime B (e.g. eDP-1 4K@60Hz 1.5x)\nDrmSurface + ScanoutSwapchain + BlurTargets\nDrmHardwareCursor + DrmCtmController + VrrController"]
    end

    subgraph Scheduler["4. Independent Per-Output VBlank & VRR Scheduler"]
        PacerA["OutputPacer A (240 Hz / VRR Commit-Driven)\nPer-Output wl_surface.frame + Spring dt"]
        PacerB["OutputPacer B (60 Hz VBlank-Driven)\nPer-Output wl_surface.frame + Spring dt"]
    end

    subgraph Core["5. Pure Multi-Output Reducer (kylver-core, zero GPU/Smithay)"]
        CoreState["CompositorState\nBTreeMap OutputId -> OutputState\nPer-Monitor Workspaces + Edge-Clamped Pointer"]
        Snap["Fractional Coordinate Pipeline (kylver-core::scale)\nLogical Space -> Edge-Snapped Physical Pixels\nwp_fractional_scale_v1 + wp_viewporter"]
    end

    subgraph Shell["6. Out-of-Process Shell (0 MiB GPU Memory)"]
        KylverShell["kylver-shell (FontSmoothing::Off)\nPer-Output Bars + Physical-DPI R8 Atlas via memfd"]
    end

    subgraph Present["7. Per-Output Presentation Path"]
        Direct["Direct Scanout Fast Path (0 wgpu passes)\nPrimary Plane + HW Cursor + Non-Blur Overlay\nOptional VRR + Async Tearing Flip"]
        Composite["Single-vkQueueSubmit Composited Path\nDirty Rune Panels + Per-Scale SSD + Scissor Blur\nSame-GPU Scanout OR Cross-GPU PRIME Linear Blit"]
        Capture["Multi-Output / Per-Window Capture\next-image-copy-capture-v1 + zwlr_screencopy\n-> PipeWire / xdg-desktop-portal"]
    end

    Udev --> PrimaryGPU
    Udev --> SecGPU
    Seat --> PrimaryGPU
    PrimaryGPU --> OutA
    PrimaryGPU --> OutB
    SecGPU -. "PRIME Linear / Cross-GPU" .-> OutB

    OutA <--> PacerA
    OutB <--> PacerB
    PacerA --> CoreState
    PacerB --> CoreState

    CoreState --> Snap
    CoreState -- "configure(w, h, scale_120, output)" --> KylverShell
    KylverShell -- "memfd Instances + R8 Atlas" --> PrimaryGPU

    Snap --> Direct
    Snap --> Composite
    Composite --> Capture
```

### Preserved Invariants

1. **`kylver-core` stays pure:** `OutputId`, `OutputState`, per-monitor workspace migration, pointer edge clamping, `VrrMode` policy evaluation, and physical-pixel snapping math live in `kylver-core` with zero Smithay, Vulkan, or Rune dependencies.
2. **`kylver-shell` stays 0 MiB GPU memory:** Fractional HiDPI crispness is achieved by rendering CPU-rasterized `R8` glyphs at physical pixel sizes into the existing `memfd` ring (`FontSmoothing::Off`) and sizing `MemfdPanelHost` backing textures to physical pixels on the compositor side.
3. **`kylver-ssd` stays Smithay/Vulkan-free:** Multi-DPI SSD chrome uses per-scale `SsdSceneBuilder` instances (pure CPU Rune layout + `R8` atlas).
4. **GPU `unsafe` stays quarantined to `kylver-gpu`:** All new multi-GPU DMA-BUF linear import/blit or Vulkan external-memory interop remains strictly inside `kylver-gpu` with `#[expect(unsafe_code, reason = "...")]` and `// SAFETY:` comments. `drm.rs` and `nested.rs` remain 100% safe Rust (`unsafe_code = "deny"`).
5. **Headless `llvmpipe` CI stays fast and hermetic:** Every coordinate-snapping, hotplug-migration, VRR-eligibility, multi-output scene rendering, and capture test runs under `mise run test` without physical displays or hardware GPUs.

---

## 3. Key Technical Design Decisions & Tradeoffs

### 3.1 Multi-Monitor & Hotplug

#### Decoupling `GpuNodeRuntime` from `OutputRuntime`

Refactor `DrmRuntime` in [drm.rs](../../crates/kylver-compositor/src/backend/drm.rs) into a clean three-level hierarchy:

- **`DrmBackendRuntime` (root calloop state):** Owns `KylverState`, `LibSeatSession`, `Libinput`, `UdevBackend`, the single primary `MemfdPanelHost` (owning `VulkanHostContext`), shared `StageBSceneHost` (pipelines, client texture caches, per-scale SSD cache), `primary_gpu_node: DrmNode`, and `gpus: HashMap<DrmNode, GpuNodeRuntime>`.
- **`GpuNodeRuntime` (one per opened `/dev/dri/cardN`):** Owns `DrmDevice`, `DrmDeviceFd`, `GbmDevice<DrmDeviceFd>`, `GbmFramebufferExporter`, `ClientFramebufferCache`, `drm_notifier` calloop token, `supports_async_flip: bool`, `supports_atomic_async_flip: bool`, and `outputs: HashMap<crtc::Handle, OutputRuntime>`.
- **`OutputRuntime` (one per active connected display / `OutputId`):**
  - Identity & mode: `output_id: OutputId`, `connector: connector::Handle`, `crtc: crtc::Handle`, `connector_name: String`, `available_modes: Vec<Mode>`, `current_mode: Mode`, `physical_size: Size`, `scale_120: u32`, `transform: OutputTransform`.
  - KMS & buffers: `drm_surface: DrmSurface`, `primary_plane_formats`, `overlay_plane_handles`, `overlay_plane_caps`, `active_overlay_planes`, `gbm_swapchain: Swapchain<GbmAllocator<DrmDeviceFd>>`, `scanout_swapchain: ScanoutSwapchain`, `cpu_dumb_ring: CpuDumbRing`, `overlay_fb_cache: HashMap<PanelId, CachedOverlayFb>`, `current_frame: Option<PresentedFrame>`, `pending_frame: Option<PresentedFrame>`.
  - Per-CRTC hardware units: `hw_cursor: DrmHardwareCursor`, `ctm: DrmCtmController`, `vrr: OutputVrrState`.
  - Independent render pacing: `vblank_pending: bool`, `needs_redraw: bool`, `first_frame: bool`, `last_frame_direct_scanout: bool`, `last_vblank_at: Instant`, `last_client_frame_cb: Instant`, `mirror_source: Option<OutputId>`.

> [!IMPORTANT]
> **Per-Output `BackdropBlurPipeline` Scratch Targets:** In [backdrop_blur.rs](../../crates/kylver-gpu/src/backdrop_blur.rs), `BackdropBlurPipeline` currently keeps a single pair of ping-pong textures (`scratch_a`, `scratch_b`) resized to `output_size`. With two monitors of different physical resolutions (e.g., 4K + 1080p) rendering in the same event loop tick, sharing one ping-pong pair would reallocate textures every frame! Refactor `BackdropBlurPipeline` to key its `HashMap<OutputId, BlurScratchPair>` by `OutputId` while sharing all compiled WGSL `RenderPipeline`s and the uniform ring across outputs. Evict `OutputId` entries cleanly on output disconnect.

#### Udev Hotplug & Deterministic CRTC Allocation State Machine

1. **Event Registration:** Instantiate `UdevBackend::new(&seat_name)` and register it as a `calloop` source alongside `LibSeatSession`.
   - `UdevEvent::Added { device_id, path }`: Open via `session.open(&path, ...)` if it is a DRM card node with KMS resources (`modesetting` capable), create `GpuNodeRuntime`, register its `DrmNotifier`, and scan connectors.
   - `UdevEvent::Changed { device_id }`: Re-query `drm.resource_handles()` on that GPU node and run `reconcile_gpu_connectors()`.
   - `UdevEvent::Removed { device_id }`: Tear down all `OutputRuntime`s on that GPU, notify `KylverState::remove_output(output_id)`, unregister `drm_notifier`, and drop `GpuNodeRuntime` (safe hot-unplug of eGPUs and USB DisplayLink docks).
2. **Deterministic CRTC Reassignment (`reconcile_connectors` — pure testable algorithm in `kylver-compositor::monitors`):**
   - Step 1: Remove any `OutputRuntime` whose connector is now `Disconnected` or has empty modes (first draining its `DrmSurface`, clearing `hw_cursor` / `ctm`, and returning its CRTC to the free pool).
   - Step 2: For newly `Connected` connectors (or connectors whose EDID/mode list changed), try to assign an unused CRTC matching `encoder.possible_crtcs()`.
   - Step 3: If a newly connected monitor has no free compatible CRTC (common with DisplayPort MST hubs or 3-display Intel/AMD pipelines where CRTC masks overlap), run a maximum bipartite matching (augmenting-path search over `connectors × crtcs`, at most ~8×6 nodes) biased to **minimize reassignments of already-active outputs**. Only temporarily recreate `DrmSurface` on outputs whose CRTC actually changed.
   - Step 4: Restore saved `width`, `height`, `refresh_mhz`, `scale_120`, `transform`, `x`, `y`, `vrr_mode`, `mirror_of` from [`MonitorConfigStore`](../../crates/kylver-compositor/src/monitors.rs). If no saved position exists, auto-place immediately to the right of the rightmost existing output (`x = max(out.x + out.logical_w), y = 0`) so newly plugged monitors never overlap or spawn off-grid.
3. **Zero-Connected-Outputs Survival (Lid Close / Dock Swap):**
   - When the last physical monitor disconnects (e.g., laptop lid closed before external dock enumerates), **never** destroy open windows or exit the compositor.
   - `kylver-core` transitions to a **headless fallback virtual output** (`OutputId::FALLBACK`, `1920×1080`, `scale_120 = 120`) that holds migrated workspaces safely without emitting DRM flips. As soon as any real connector returns, workspaces migrate cleanly onto the physical output and the fallback disappears.
4. **Output Mirroring (`mirror_of`):**
   - Hardware cloned CRTCs require identical resolution/timing, which rarely holds between a 16:10 laptop panel and a 16:9 1080p projector.
   - Therefore implement mirroring in the **Vulkan compositor**: a mirrored `OutputRuntime` skips independent `kylver-core` layout and instead renders a single aspect-preserving letterboxed/pillarboxed blit of its `mirror_source`'s latest composited output texture (or renders `mirror_source`'s workspace at the target's physical resolution if `mirror_source` was in Direct Scanout). This works seamlessly across mismatched aspect ratios, scales, refresh rates, and even across two GPUs.

#### Monitor-Specific Workspaces + Optional Synced Switching in `kylver-core`

Under the hood, **every monitor owns its own independent workspace stack** (`OutputState.workspaces` + per-workspace layout ID). On top of that pure backing model, a lightweight reducer policy (`WorkspaceSyncPolicy`) lets users choose whether workspace and layout changes act **per-monitor** or **in sync across all monitors**:

| Mode | Behavior | Why This Layered Model Works |
| --- | --- | --- |
| **Backing Store (Always Per-Monitor)** | Each `OutputState` owns its own ordered workspace list, per-workspace layout ID, `active_workspace_idx`, and `SpringReconciler` slide state. | Zero cross-monitor geometry leaks across mixed orientations (portrait + landscape) or mixed DPIs; each monitor's tiled/scrollable layout (`kylver.scroll`, `kylver.master`, `kylver.dwindle`) always computes against its own exact logical rect. |
| **`WorkspaceSyncMode::PerMonitor`** (Default, Niri-style) | `SwitchWorkspace(idx)` switches only the focused monitor's local workspace; `SetLayout(id)` updates only the focused monitor's active workspace. | Switching workspaces on Monitor A never disrupts docs/video on Monitor B. |
| **`WorkspaceSyncMode::Synced`** (Opt-in) | `SwitchWorkspace(idx)` advances **every** connected monitor to its own local index `idx` simultaneously (materializing an empty workspace at `idx` if needed). With `layout_sync: true`, `SetLayout(id)` applies to the active workspace on every connected monitor together. | Gives users synchronized multi-monitor desktop/layout switching without abandoning per-monitor geometry, per-output overview, or independent 240 Hz / 60 Hz spring animation pacing. |

**Concrete `kylver-core` Data Model & Edge-Case Rules:**
- Add `pub struct OutputId(pub u64);`, `WorkspaceSyncPolicy`, and `OutputState`:
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
  pub enum WorkspaceSyncMode {
      /// Workspace switches affect only the focused output (Niri-style).
      #[default]
      PerMonitor,
      /// Workspace switches advance every connected output to the same local index in lockstep.
      Synced,
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
  pub struct WorkspaceSyncPolicy {
      pub workspace_sync: WorkspaceSyncMode,
      /// When true, layout switches (`SetLayout` / cycle layout) apply to the active workspace on
      /// every connected output rather than only the focused output.
      pub layout_sync: bool,
  }

  pub struct OutputState {
      pub id: OutputId,
      pub name: String,
      pub logical_origin: Point,       // Global desktop logical position (x, y)
      pub logical_size: Size,          // Derived via logical_output_size(phys, scale_120, transform)
      pub scale_120: u32,              // 60..=480 (120 = 1.0x)
      pub transform: u8,               // 0..=3 quarter turns
      pub top_inset: i32,              // Per-output exclusive bar zone
      pub active_workspace_idx: usize, // Local index into `workspaces`
      pub active_workspace: u32,       // WorkspaceId at `workspaces[active_workspace_idx]`
      pub prev_workspace: u32,
      pub workspaces: Vec<u32>,        // Ordered workspace IDs currently hosted on this output
      pub overview: OverviewState,
      pub vrr_mode: VrrMode,
  }
  ```
- Each workspace tracks `home_output: Option<String>` (connector name) and `home_local_idx: usize`:
  - **On output disconnect (`PerMonitor`):** Move all non-empty workspaces from the removed output to the primary remaining output, keeping `home_output` intact.
  - **On output disconnect (`Synced`):** Merge windows from removed workspace index `i` into the fallback output's matching index `i` (keeping per-window `(home_output, home_local_idx)` metadata) so synced indices stay aligned.
  - **Anti-surprise rule (adopted from Niri):** If the user opens a new window on a migrated workspace while it lives on another monitor, reset `home_output = current_output.name` so reconnecting a monitor hours later never yanks active work off-screen.
  - **On output reconnect:** Automatically migrate back any workspace whose `home_output == new_output.name`. If `WorkspaceSyncMode::Synced` is active, immediately align the newly connected output's `active_workspace_idx` to the focused output's current `active_workspace_idx` so monitors never start out of phase.
  - **Synced slide & mixed-Hz animations:** When `Synced` switches all monitors at once, every `OutputState` triggers its own `SpringReconciler` slide independently — so a 240 Hz primary monitor and a 60 Hz secondary monitor still animate smoothly at their native refresh rates without lockstepping VBlank.
- **Pointer Edge Clamping (Dead-Corner Prevention):** Replace `KylverState::clamp_pointer` (which clamps to `[0, out_size)`) with pure `kylver_core::clamp_pointer_across_outputs(prev, candidate, &outputs)`:
  - If `candidate` lies inside any output's logical rectangle, accept it and update `focused_output`.
  - Otherwise, project `candidate` onto the closest boundary point of the output containing `prev` (or the nearest touching edge of an adjacent output), guaranteeing smooth pointer traversal across L-shaped or vertical+horizontal monitor layouts without getting trapped in empty coordinate-space voids.
- **Multi-Output `kylver-shell` Binding:**
  - Store `output_id: Option<OutputId>` on [`ShellPanelRecord`](../../crates/kylver-compositor/src/shell_protocol.rs) resolved from `create_panel`'s `wl_output` argument (panels with `wl_output == null` — such as the Start Menu launcher, modals, and centered OSDs — dynamically attach to `state.core.focused_output()` on show).
  - Replace `configure_all_panels` with `configure_panels_for_output(output_id, logical_w, logical_h, scale_120, name)` and emit `kylver_shell_panel_v1::closed` for panels bound exclusively to a disconnected output.
  - Compute `top_exclusive_inset(output_id)` per output so a docked bar on `DP-1` never indents windows on `eDP-1` if `eDP-1` hides its bar.

---

### 3.2 Multi-GPU (Hybrid Laptops & USB Display Docks)

Hybrid laptops (Intel/AMD iGPU + NVIDIA/AMD dGPU) come in two common physical wirings:
1. **iGPU drives internal `eDP-1`, dGPU drives external HDMI/DP ports** (very common on gaming laptops without a hardware MUX).
2. **All displays wired to iGPU, dGPU used strictly for PRIME render offload** (`__NV_PRIME_RENDER_OFFLOAD=1` / `DRI_PRIME=1`).

#### Single Primary `VulkanHostContext` + Cross-GPU Transfer Tiers

Creating a separate full `VulkanHostContext` + `MemfdPanelHost` + `SceneCompositor` per GPU would duplicate every Rune panel texture, SSD glyph atlas, wallpaper, and shader pipeline across GPUs and keep a laptop's dGPU awake at 10–25 W even when idle. Instead:

1. **Primary Render GPU Selection:**
   - Default to `udev::primary_gpu(seat)` (typically the boot VGA iGPU on laptops, preserving `D3cold` runtime power management on the dGPU whenever no external dGPU connector is plugged in and no offloaded client is running).
   - Support explicit override via `KYLVER_PRIMARY_GPU=/dev/dri/card1` (or `monitors.toml` `[gpu]` section) for desktop workstations where users want compositing on the dGPU.
2. **Scanning Out on a Secondary GPU (`output.gpu_node != primary_gpu_node`):**
   - **Fast Path A — Direct Scanout of Resident Client Buffer (0 PCIe copies, 0 iGPU passes):** When a fullscreen game rendered on the dGPU is displayed on a dGPU-wired HDMI monitor, its client DMA-BUF already lives in dGPU VRAM. Register it directly on the secondary GPU's `GbmFramebufferExporter` and flip on the secondary CRTC — bypassing the iGPU entirely!
   - **Fast Path B — Zero-Copy Cross-GPU Linear Scanout Slot (PCIe DMA, 0 CPU copies):** Allocate the secondary `OutputRuntime`'s GBM swapchain with `GbmBufferFlags::SCANOUT | GbmBufferFlags::LINEAR` (negotiated against `DRM_FORMAT_MOD_LINEAR` on both devices). Export its DMA-BUF FD and import it into the primary `VulkanHostContext`'s `ScanoutSwapchain`:
     - If the primary GPU supports `VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT` on `DRM_FORMAT_MOD_LINEAR`, render directly into the slot.
     - Otherwise (common when tiled rendering is much faster or linear render-attachment is unsupported), render into a primary-GPU tiled `PooledRenderTarget` and issue a single `copy_texture_to_texture` blit into the imported linear `ScanoutSlot` inside the same `CommandEncoder`, followed by a foreign-queue release barrier and explicit `SYNC_FD` handoff (`IN_FENCE_FD`) to the secondary CRTC!
   - **Fallback Path C — Double-Buffered Staging Copy (`CpuDumbRing`):** For USB DisplayLink (`evdi`/`udl`) or drivers rejecting cross-device DMA-BUF import, reuse `ScanoutCpuFallback` + `CpuDumbRing` (already battle-tested in [drm.rs](../../crates/kylver-compositor/src/backend/drm.rs)) with asynchronous double-buffered readback so it never stalls the primary GPU's other outputs.
3. **Importing Client DMA-BUFs From a Non-Primary GPU (`DmabufImportCache`):**
   - When an offloaded dGPU client submits a DMA-BUF to the iGPU compositor, `DmabufImportCache::import_dmabuf` first attempts direct Vulkan import on the primary GPU.
   - Because vendor-private tiled modifiers (e.g., NVIDIA block-linear `0x0300000000000014`) cannot be sampled by Intel ANV / AMD RADV, the compositor **prevents tiled cross-GPU mismatches up front** via `zwp_linux_dmabuf_v1` feedback tranches (below) so Mesa/NVIDIA automatically allocate linear cross-GPU buffers when compositing across GPUs.
   - As a last-resort safety net, if a client ignores feedback and submits an un-importable modifier, log once per `(client, fourcc, modifier)` and return `ImportNotifier::failed()` cleanly instead of crashing or hanging.

#### Per-Surface `zwp_linux_dmabuf_v1` Feedback Tranches

Extend [syncobj.rs](../../crates/kylver-compositor/src/syncobj.rs) from a single global `DmabufFeedback` to **dynamic per-surface feedback**:

- **Default Feedback (`main_device = primary_render_node`):**
  - Tranche 0 (Compositing): `target_device = primary_render_node`, formats = Vulkan sampleable `(fourcc, modifier)` pairs (preferring tiled compressed modifiers like DCC/CCS, plus `DRM_FORMAT_MOD_LINEAR` last).
- **Per-Surface Feedback (updated when a surface enters an output or toggles fullscreen):**
  - **Case 1 — Fullscreen Direct Scanout Candidate on Same GPU:**
    - Tranche 0 (`TrancheFlags::SCANOUT`): `target_device = output.primary_node`, formats = intersection of output primary-plane formats and Vulkan sampleable formats.
    - Tranche 1 (Fallback): `target_device = primary_render_node`, all Vulkan sampleable formats.
  - **Case 2 — Fullscreen Candidate on Secondary Display GPU (e.g., dGPU HDMI):**
    - Tranche 0 (`TrancheFlags::SCANOUT`): `target_device = output.primary_node`, formats = secondary primary-plane formats (allows Vulkan WSI games on the dGPU to allocate optimal tiled VRAM buffers for Fast Path A Direct Scanout!).
    - Tranche 1 (Cross-GPU Compositing): `target_device = primary_render_node`, formats = `DRM_FORMAT_MOD_LINEAR` intersection (ensures Mesa EGL clients that stay pinned to `main_device` — per Smithay issue #1844 — fall back to linear sharing if needed).
  - **Case 3 — Windowed Surface:** Revert to default feedback so the client does not waste bandwidth on scanout-only modifiers while tiled/windowed.

---

### 3.3 Mixed-DPI Fractional Scaling

This is the highest-impact visual quality upgrade in the proposal. Every pixel across Wayland clients, `kylver-ssd`, `kylver-shell`, `kylver-settings`, and XWayland must align cleanly to the physical pixel grid of each output.

#### 1. Coordinate Spaces & Niri-Style Physical-Pixel Snapping (`kylver-core::scale`)

Keep all layout engines (`kylver-core`, `kylver-luau` layouts) operating in clean **output-local logical coordinates**, and introduce a deterministic, pure logical-to-physical projection layer shared by rendering, Direct Scanout, capture, and cursor placement:

```rust
/// Scale factor represented exactly as Wayland's `scale_120 / 120.0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FractionalScale(pub u32); // clamped to 60..=480

impl FractionalScale {
    pub fn as_f64(self) -> f64 { f64::from(self.0) / 120.0 }

    /// Snaps a single logical coordinate onto the nearest physical pixel center/edge.
    pub fn snap_coord_px(self, logical: f64) -> i32 {
        (logical * self.as_f64()).round() as i32
    }

    /// Snaps a logical rectangle by snapping its **edges** (`x0, y0, x1, y1`) rather than
    /// independently rounding `(x, y)` and `(w, h)`.
    ///
    /// Invariant: For any two abutting logical rects `A` (`x..x+w1`) and `B` (`x+w1..x+w1+w2`),
    /// `snap(A).right() == snap(B).left()` ALWAYS holds at every fractional scale (zero 1px seams,
    /// zero 1px overlaps).
    pub fn snap_rect_px(self, rect: Rect) -> PhysicalRect {
        let s = self.as_f64();
        let x0 = (f64::from(rect.x) * s).round() as i32;
        let y0 = (f64::from(rect.y) * s).round() as i32;
        let x1 = ((f64::from(rect.x) + f64::from(rect.width)) * s).round() as i32;
        let y1 = ((f64::from(rect.y) + f64::from(rect.height)) * s).round() as i32;
        PhysicalRect::new(x0, y0, (x1 - x0).max(1), (y1 - y0).max(1))
    }

    /// Rounds a logical thickness (e.g. 1px tiling border) to an exact integer physical pixel
    /// width (`>= 1` whenever `logical > 0.0`) so borders never shimmer between 1px and 2px.
    pub fn snap_thickness_px(self, logical: f32) -> i32 {
        if logical <= 0.0 { return 0; }
        (f64::from(logical) * self.as_f64()).round().max(1.0) as i32
    }
}
```

**Why Edge Snapping Matters:**
- Suppose two tiled windows sit side-by-side at `x = 0, w = 853` and `x = 853, w = 853` with a `10`-logical-px inner gap at `1.25×` (`scale_120 = 150`).
  - Independent `(round(x*s), round(w*s))` produces inconsistent gaps (`12px` vs `13px`) and 1px hairline bleed between an SSD frame and its inner client content (`insets.content_rect(pose.rect)`).
  - Edge snapping guarantees `outer_frame_inner_edge == client_content_edge` down to the exact physical pixel on every frame, including during spring settling (during fast mid-flight `WindowPose` animations with `rotation != 0` or `scale != 1.0`, subpixel transforms remain smooth and snap cleanly upon settling!).

#### 2. Wayland Client Fractional Scale & `wp_viewporter` Fidelity

1. **Fix `FractionalScaleHandler` ([state.rs](../../crates/kylver-compositor/src/state.rs#L4673-L4681)):**
   - Track the set of outputs overlapped by every managed `wl_surface` (including subsurfaces and `xdg_popup`s).
   - Emit `wl_surface::enter(wl_output)` / `wl_surface::leave(wl_output)` accurately when windows map, move across outputs, or when outputs are added/removed.
   - Compute `preferred_scale_120(surface) = max(output.scale_120 for output in overlapped_outputs)` (defaulting to the focused output's `scale_120`).
   - Push BOTH:
     - `wp_fractional_scale_v1::preferred_scale(preferred_scale_120)` (via `with_fractional_scale`), AND
     - `wl_surface::preferred_buffer_scale(ceil(scale_120 / 120.0))` (Wayland `wl_surface` v6, so integer-only toolkits render at `2×` and downscale cleanly instead of `1×` upscaling!).
   - Whenever `apply_monitor_set` changes an output's `scale_120`, iterate all live surfaces on that output and broadcast updated preferred scales immediately.
2. **Exact `wp_viewporter` + Physical Buffer Mapping in `scene.rs` & `scene.wgsl`:**
   - When a fractional-scale client commits a buffer of physical size `(buf_w, buf_h)` with `wp_viewport.set_destination(logical_w, logical_h)` (and optional `set_source(src_x, src_y, src_w, src_h)`):
     - On an output whose `scale` matches the client's `preferred_scale`, `snap_rect_px(content_rect, scale)` yields `(phys_w, phys_h)` matching `(buf_w, buf_h)` to within `±1 px` (the standard Wayland `wp_fractional_scale_v1` rounding contract: `ceil` vs `round`).
     - When `|buf_w - phys_w| <= 1` and `|buf_h - phys_h| <= 1` and `rotation == 0 && pose.scale == 1.0`, draw the client texture at **exact 1:1 physical texel alignment** (matching `buf_w × buf_h` anchored at `snap(content_rect.origin)`) using `Nearest` or pixel-aligned `Linear` sampling so text stays razor sharp with zero bilinear smear!
     - When a surface is temporarily dragged onto a different-DPI monitor (before the client re-renders at the new scale) or is scaled in Overview (`pose.scale < 1.0`), smoothly filter via `Linear` sampling in `scene.wgsl`.
3. **Output Transform (`0° / 90° / 180° / 270°`):**
   - Extend `QuadUniforms` in [scene.wgsl](../../crates/kylver-gpu/src/shaders/scene.wgsl) (or pass an output-level NDC rotation flag in `SceneFrame`) to apply `OutputTransform` cleanly in the vertex shader, and pass the real `output.scale_120 / 120.0` and `output.transform` into `OutputScanoutCaps` in [drm.rs](../../crates/kylver-compositor/src/backend/drm.rs#L1679) so Direct Scanout matches rotated monitors when the KMS primary plane supports `rotation` (or falls back cleanly to compositing when it doesn't).

#### 3. Crisp Fractional Rune Panels & SSD (Preserving 0 MiB Shell VRAM)

This is a critical architectural win unique to Kylver's `memfd` Rune bridge:

- **How `kylver-shell` already works:** [`CpuPanelRuntime`](../../crates/kylver-shell-core/src/panel_runtime.rs#L124) creates `rune::Runtime::new(state, view, (logical_w, logical_h), Env::new(true, scale))` with `FontSmoothing::Off`. Rune lays out UI in logical coordinates, rasterizes glyphs at `font_size * scale` physical pixels into the CPU `R8` atlas, and outputs `Instance` rectangles in **physical pixels** (`0..logical_w*scale`, `0..logical_h*scale`).
- **What is currently broken:** [`sync_and_encode_shell_panels`](../../crates/kylver-compositor/src/backend/scene.rs#L2747) passes **logical** `panel.geometry.{width, height}` to `MemfdPanelHost::register_panel` / `resize`, so `rune::render::Renderer::prepare_lists(..., viewport)` receives the logical size instead of the physical size!
- **The Fix (0 MiB GPU memory in `kylver-shell`, 100% crisp physical DPI):**
  1. Bump `kylver_shell_panel_v1` and `kylver_rune_surface_v1` to **version 2** (strictly backward-compatible with v1 clients): add optional `set_buffer_scale_120(scale_120: uint)` (or pass `physical_width`, `physical_height`, `scale_120` in `commit_frame_v2`) so the compositor knows the **exact** scale `kylver-shell` / `kylver-settings` used when building that frame's `Instance` list — eliminating any 1-frame race condition during live scale changes!
  2. In `sync_and_encode_shell_panels`, allocate/resize `MemfdPanelHost`'s backing texture to `(phys_w, phys_h) = ((logical_w as f64 * scale).round().max(1.0) as u32, (logical_h as f64 * scale).round().max(1.0) as u32)`.
  3. Composite the resulting physical-resolution `ShellPanel` texture onto the physical framebuffer at `snap_rect_px(panel.geometry, output_scale)` — an exact 1:1 physical texel copy with zero upscaling blur, zero extra VRAM in `kylver-shell`, and compatible with KMS hardware overlay plane promotion!
  4. Scale `BackdropBlurRegion` (`rect`, `corner_radius_px`, `blur_px`, `shadow_radius_px`, `shadow_offset`) into physical pixels so frosted glass looks identical on 1.0× and 2.0× outputs.
  5. **Per-Scale `SsdSceneBuilder` & `DecorationRenderHost`:** Maintain `ssd_builders: HashMap<u32, SsdSceneBuilder>` keyed by active `scale_120` (typically 1–2 entries, pruned when unused) and pass `scale_120` into `DecorationRenderHost` target allocation (`phys_w = round(logical_w * scale)`), so floating window titlebars and Luau decorations render at native physical sharpness on every monitor simultaneously.

#### 4. XWayland HiDPI Strategy (`X11Wm` Scaling vs `xwayland-satellite`)

| Approach | How It Works | Pros | Cons |
| --- | --- | --- | --- |
| **Option A: Built-in Smithay `X11Wm` + Configurable `XWaylandScaleMode` (Recommended Default)** | Keep Kylver's existing [`XWaylandHost`](../../crates/kylver-compositor/src/xwayland.rs). Add two modes in `monitors.toml`:<br>• **`unscaled` (default):** Expose physical pixels to X11 (`X11Wm` maps X11 coords 1:1 to physical pixels on the output, syncs `Xft.dpi = round(96 * max_scale)` to root `RESOURCE_MANAGER` + `GDK_SCALE`/`QT_SCALE_FACTOR` guidance). Games (Steam/Proton) see true 4K/1440p native resolution; HiDPI-aware X11 apps render crisp.<br>• **`scaled`:** Advertise logical X11 coords and upscale X11 buffers by `output_scale` (fixes tiny legacy apps like old Java/Tk tools at the cost of soft scaling). | Zero new external runtime dependencies; Steam/Proton games run at native physical resolution with Direct Scanout + VRR; preserves existing X11 keyboard grab & override-redirect menus. | X11's global root coordinate space cannot natively give two monitors different DPI simultaneously without per-monitor RandR scaling compromise. |
| **Option B: Optional `xwayland-satellite` Interop (`--no-xwayland`)** | User runs `kylver --no-xwayland` + external `xwayland-satellite`, which translates X11 windows into native `xdg_toplevel` + `wp_viewporter` + `wp_fractional_scale_v1` clients. | Isolates XWayland crashes out-of-process; works with zero custom X11 code. | Extra external daemon; upstream `xwayland-satellite` currently rounds fractional scales up or forces 1× globally (requiring per-app config); slightly higher latency for gaming vs native `X11Wm`. |

**Decision:** Ship **Option A** as the first-class built-in experience (`unscaled` default + `scaled` fallback + automatic `Xft.dpi` sync), and ensure `--no-xwayland` + standard `xdg_shell` / `wp_viewporter` / `wp_fractional_scale_v1` stays 100% compatible with `xwayland-satellite` for users who opt into it.

---

### 3.4 VRR, Frame Pacing & Tearing

#### 1. `vrr_capable` / `VRR_ENABLED` Lifecycle

Smithay 0.7's `DrmSurface` already exposes `vrr_supported(connector) -> Result<VrrSupport, Error>` (`NotSupported`, `RequiresModeset`, `Supported`) and `use_vrr(bool) -> Result<(), Error>`.

- **Config & Protocol Extensions:**
  - Add `VrrMode` (`Off`, `OnDemand`, `Always`) to `kylver_protocol::ipc::{OutputSummary, MonitorCommand}`, `SavedMonitorConfig` (`monitors.toml`), `kylver_core::OutputState`, and `extensions/kylver.monitor`.
  - Expose `vrr_capable: bool` and `vrr_enabled: bool` in `OutputSummary` so `kylverctl monitor list` and the Monitor panel display live VRR capability and active state.
- **Pure VRR Eligibility State Machine (`kylver_core::vrr`):**
  ```rust
  pub fn evaluate_vrr_target(input: &VrrEvalInput) -> bool
  ```
  - `VrrMode::Off` or `VrrSupport::NotSupported` → `false`.
  - `VrrMode::Always` → `true` (kept enabled permanently so `RequiresModeset` panels never blank/flicker).
  - `VrrMode::OnDemand` (recommended default on VRR-capable displays) → `true` when:
    - An active fullscreen window covers the output (even if a non-blurred HUD/toast or hardware cursor is present — matching Niri's `"fullscreen-only"` rule so a volume OSD does not trigger a 1-second monitor blanking modeset!), OR
    - A visible window on the output has a Luau/window rule `vrr = true`.
  - **Modeset Hysteresis Debounce:** When `vrr_support == VrrSupport::RequiresModeset`, require the target VRR state to remain stable for **500 ms** on exit (e.g., exiting fullscreen or Alt-Tabbing) before issuing a modesetting `use_vrr(false)` commit, avoiding black-screen flicker on brief transient focus changes.
  - **VT Pause/Resume & Mode Switch:** Re-probe `vrr_supported` after every mode switch (some monitors only support VRR at their native/high-Hz mode, not at 60 Hz fallback modes!) and re-apply `use_vrr` after VT resume.

#### 2. Mixed-Hz Frame Pacing, VRR LFC & Cursor Flicker Mitigation

- **Per-Output Independent Pacing (`OutputPacer`):**
  - Replace the single `rt.vblank_pending` and `rt.last_client_frame_cb` in [drm.rs](../../crates/kylver-compositor/src/backend/drm.rs) with strictly per-output scheduling:
    - Each `DrmEvent::VBlank(crtc)` resolves **only** `gpu.outputs.get_mut(&crtc)`: promotes `pending_frame -> current_frame`, clears `output.vblank_pending = false`, records per-output frame presentation stats, flushes `frame_done` for panels bound to `output.output_id`, and calls `state.send_frame_callbacks_for_output(output.output_id)`!
    - **Result:** A 240 Hz primary monitor receives VBlank callbacks and renders at 4.16 ms intervals completely unblocked by a 60 Hz secondary monitor (16.67 ms).
  - **Per-Output Spring Reconciliation:** Step `SpringReconciler` per `OutputId` right before rendering that output (using exact monotonic `dt = now - output.last_spring_tick`, clamped to `[0.001, 0.05]`), so window animations glide at 240 fps on Display A and 60 fps on Display B simultaneously.
- **VRR Commit-Driven Scheduling & LFC:**
  - When `output.vrr_enabled == true`:
    - Do **not** hold a client commit waiting for a fixed `1/refresh` timer; as soon as `!output.vblank_pending` and the client's acquire syncobj clears, queue the Direct Scanout or composited flip immediately so the display's VBlank synchronizes to the game's true frame completion time.
    - When no damage is pending, do **not** emit synthetic keep-alive flips — let the display hardware's Low Framerate Compensation (LFC) hold the panel smoothly at its minimum VRR frequency.
- **OLED VRR Cursor-Polling Flicker Mitigation:**
  - High-polling-rate mice (1000–8000 Hz) trigger cursor motion events every 0.125–1 ms. If each libinput motion event immediately commits a DRM cursor-plane update during VRR, AMD/NVIDIA display controllers prematurely finish the current VRR scanout cycle, causing abrupt refresh-rate swings (e.g., 55 Hz → 240 Hz → 55 Hz) that manifest as **visible luminance flicker on OLED VRR panels**.
  - **Mitigation:** Never call `legacy_move_cursor` or queue a cursor-only atomic commit directly inside `handle_drm_input` when `output.vrr_enabled` is active! Instead mark `output.cursor_dirty = true` and coalesce cursor updates:
    - If a fullscreen client is actively submitting frames (last client commit `< 50 ms` ago), attach the cursor plane update to the client's next atomic page-flip (zero extra VRR refresh triggers!).
    - If the client is idle/paused (`>= 50 ms` since last commit), flush cursor-only commits at a capped steady cadence (e.g., `min(refresh_hz, 120 Hz)` or output's max fixed interval) so the cursor remains snappy without erratic VRR timing jitter.

#### 3. Tearing (`wp_tearing_control_v1` + Async Page-Flips)

- **Wayland Protocol:** Advertise `wp_tearing_control_manager_v1` (`wayland_protocols::wp::tearing_control::v1`, already in workspace `Cargo.toml` under `staging`) in `KylverState`. Track double-buffered `TearingHint::{Vsync, Async}` in surface cached state (reverting to `Vsync` on object destroy per spec).
- **Kernel Capability Probing:** At `GpuNodeRuntime` init, query `DRM_CAP_ASYNC_PAGE_FLIP` and `DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` via `drm.get_driver_capability(...)`.
- **Strict Async Flip Gate (Pure Decision Function in `kylver-gpu::direct_scanout`):**
  Allow an async page-flip (`DRM_MODE_PAGE_FLIP_ASYNC`) **only** when ALL conditions hold:
  1. Output config enables tearing (`allow_tearing = true`, opt-in or per-output toggle; default `false` for desktop stability, `true` in gaming profile).
  2. Frame takes the **Direct Scanout fast path** with **0 active overlay planes** and **no cursor plane format/visibility change** on this commit (Linux KMS rejects atomic async flips that touch plane topology, modifiers, or CTM).
  3. Fullscreen window's `wl_surface` requested `PresentationHint::Async` (and is not currently being screen-recorded/captured).
  4. The buffer's explicit-sync acquire `SYNC_FD` (if any) is already signaled (`DrmSyncPointSource` blocker cleared) before submission.
  5. **Graceful Degradation:** If the kernel returns `EINVAL` or `EBUSY` on an async flip attempt, immediately retry synchronously (`VSync`) for that frame and log a rate-limited diagnostic (never drop the frame or black-screen).

---

### 3.5 Screencast & `xdg-desktop-portal` Readiness

Stage B already provides [`AsyncCaptureReadback`](../../crates/kylver-gpu/src/capture_readback.rs) (non-blocking double-buffered `wgpu` staging readback) and `StageBRenderOptions { exclude_capture_ui, only_window }` in [scene.rs](../../crates/kylver-compositor/src/backend/scene.rs).

#### Decided Portal Strategy: Generic `ext-image-copy-capture-v1` + `xdg-desktop-portal-generic`/`wlr`

| Layer | Component | Responsibility | Why This Architecture |
| --- | --- | --- | --- |
| **Shipped in Stage C (`WP-C10`)** | Multi-output `zwlr_screencopy_manager_v1` + **`ext-image-capture-source-v1`** (output + foreign-toplevel window sources) + **`ext-image-copy-capture-v1`** + **`ext-foreign-toplevel-list-v1`** | Expose zero-copy DMA-BUF (exported from `ScanoutSlot` or `PooledRenderTarget`) and `wl_shm` (via `AsyncCaptureReadback`) frame streams per `wl_output` and per `WindowId` — excluding `capture-overlay` / `capture-hud` and honoring per-output scale/transform. | **Zero `libpipewire`/`libspa` C-ABI dependency inside `kylver`!** Keeps `deny.toml` clean and `llvmpipe` CI fast, while immediately supporting Discord, Chromium/Electron, Firefox, and OBS screen sharing via **`xdg-desktop-portal-generic`** or **`xdg-desktop-portal-wlr`**. |
| **Deferred / Future (Out of Stage C Scope)** | Optional out-of-process `kylver-portal` (`xdg-desktop-portal-kylver`) | Native Rune picker modal over PipeWire, if ever desired later. | Not required to ship full Discord/browser/OBS screen sharing; if added later it stays out-of-process ([adr-001](../architecture/adr-001-shell-boundary-and-protocol.md)). |

**Immediate Multi-Monitor Capture Improvements in [capture.rs](../../crates/kylver-compositor/src/capture.rs):**
- Extend `CaptureTarget` in [ipc.rs](../../crates/kylver-protocol/src/ipc.rs) with `Output { name: String }` (while keeping `FullScreen` targeting `focused_output()`).
- Bind `zwlr_screencopy_frame_v1` to the requested `wl_output`'s `OutputId`, physical resolution, and scale (fixing the current primary-output-only assumption).
- When an active `ext-image-copy-capture-v1` or `zwlr_screencopy` session captures a fullscreen output, signal `OverlayBlockerKind::CaptureInProgress` for that output so Direct Scanout falls back cleanly to composited readback (or, for DMA-BUF capture sessions, zero-copy blits directly from the client's fullscreen DMA-BUF without triggering a full scene redraw!).

---

## 4. Phased Work Packages & Dependency DAG

Following Stage B's Wave B1–B6 model, this roadmap is structured into **5 Waves (11 Work Packages: `WP-C1` through `WP-C11`)** so pure logic and fractional scaling land and pass CI before touching bare-metal multi-GPU DRM hotplug.

```mermaid
flowchart LR
    subgraph W1["Wave C1: Pure Foundations"]
        C1["WP-C1\nkylver-core Multi-Output\n& Pixel Snapping"]
        C2["WP-C2\nProtocol v2, VRR Types\n& Per-Scale SSD"]
    end

    subgraph W2["Wave C2: Fractional Scaling"]
        C3["WP-C3\nWayland Fractional Scale\n& Surface Enter/Leave"]
        C4["WP-C4\nPhysical-DPI Scene,\nRune Panels & Blur"]
        C5["WP-C5\nXWayland HiDPI &\nXft.dpi Sync"]
    end

    subgraph W3["Wave C3: Multi-Monitor & Multi-GPU DRM"]
        C6["WP-C6\nOutputRuntime, Udev\nHotplug & CRTC Match"]
        C7["WP-C7\nMulti-GPU PRIME &\nSurface DMABUF Tranches"]
    end

    subgraph W4["Wave C4: VRR & Tearing"]
        C8["WP-C8\nVRR Lifecycle, Mixed-Hz\nPacer & Cursor Coalesce"]
        C9["WP-C9\nwp_tearing_control_v1\n& Async Page-Flips"]
    end

    subgraph W5["Wave C5: Screencast & Battle-Test"]
        C10["WP-C10\nMulti-Output Screencopy\n& ext-image-copy-capture"]
        C11["WP-C11\nllvmpipe Golden Suite &\nHardware Sign-Off"]
    end

    C1 --> C3
    C2 --> C3
    C1 --> C4
    C2 --> C4
    C3 --> C4
    C1 --> C5
    C3 --> C5

    C1 --> C6
    C4 --> C6
    C6 --> C7

    C6 --> C8
    C7 --> C8
    C8 --> C9

    C6 --> C10
    C4 --> C10

    C5 --> C11
    C9 --> C11
    C10 --> C11
```

### Detailed Work Packages

#### Wave C1 — Pure Multi-Output & Fractional Coordinate Foundations

- **`WP-C1`: Multi-Output `kylver-core` Reducer, Monitor-Specific Workspaces (with Sync Policy) & Pixel Snapping**
  - **Owns:** `crates/kylver-core/src/{lib.rs,output.rs,scale.rs,spring.rs}`
  - **Depends on:** Stage B (`origin/stage-b/integration`)
  - **Tasks:**
    1. Add `OutputId`, `OutputState`, `WorkspaceSyncMode` (`PerMonitor` / `Synced`), `WorkspaceSyncPolicy` (`workspace_sync` + `layout_sync`), `VrrMode`, and `OutputConfig` to `kylver-core`. Refactor `CompositorState` from single `output_size`/`active_workspace`/`top_inset` to `BTreeMap<OutputId, OutputState>` + `focused_output: OutputId`, retaining compatibility convenience getters for single-output callers during transition.
    2. Implement monitor-specific workspaces under the hood with `WorkspaceSyncPolicy` on top (per-monitor or synced workspace and layout switching), `home_output`/`home_local_idx` disconnect/reconnect migration (including index-aligned merge & reconnect alignment when `Synced`), Niri's anti-surprise reset rule, and zero-output virtual fallback (`OutputId::FALLBACK`).
    3. Add pure `clamp_pointer_across_outputs` edge-clamping and `kylver_core::scale` (`FractionalScale`, `PhysicalRect`, `snap_rect_px`, `snap_thickness_px`, `round_logical_in_physical`).
    4. Refactor `SpringReconciler` to support per-output workspace slides and independent per-output `tick_output(output_id, dt)` (including simultaneous independent slides when `Synced` switches all outputs together).
  - **Done criteria:** 100% pure unit/property test coverage (zero GPU/Smithay deps) covering both `PerMonitor` and `Synced` workspace/layout policies and hotplug alignment; edge-snapping zero-gap invariant proven across all `scale_120` in `60..=480`; all existing `kylver-core` & `kylver-luau` tests pass.

- **`WP-C2`: Protocol v2, VRR IPC Schemas & Multi-Scale `kylver-ssd`**
  - **Owns:** `protocols/kylver-shell-v1.xml`, `protocols/kylver-rune-surface-v1.xml`, `crates/kylver-protocol/src/{ipc.rs,wayland.rs}`, `crates/kylver-ssd/src/renderer.rs`
  - **Depends on:** Stage B
  - **Tasks:**
    1. Extend `OutputSummary` and `MonitorCommand::Set` in [ipc.rs](../../crates/kylver-protocol/src/ipc.rs) with `vrr_capable: bool`, `vrr_enabled: bool`, `vrr_mode: VrrMode`, `allow_tearing: bool`, and `CaptureTarget::Output { name }`.
    2. Bump `kylver_shell_panel_v1` and `kylver_rune_surface_v1` to v2 adding `set_buffer_scale_120(scale_120: uint)` (backward-compatible with v1 clients).
    3. Add a lightweight `SsdScalePool` helper (or multi-scale cache) in `kylver-ssd` so concurrent outputs at distinct `scale_120` values share one clean API without thrashing `SsdSceneBuilder`'s cache.
  - **Done criteria:** Protocol XML compiles cleanly via `wayland-scanner`; `kylver-ssd` stays Smithay/Vulkan-free (`unsafe_code = "deny"`); `deny.toml` passes.

#### Wave C2 — End-to-End Mixed-DPI Fractional Scaling

- **`WP-C3`: Wayland Fractional Scale, `wp_viewporter` & Per-Output Surface Enter/Leave**
  - **Owns:** `crates/kylver-compositor/src/{state.rs,shell_protocol.rs,rune_surface.rs,ssd_input.rs}`
  - **Depends on:** `WP-C1`, `WP-C2`
  - **Tasks:**
    1. Replace `KylverState`'s single `output: Output` / `output_info: OutputSummary` with `outputs: BTreeMap<OutputId, ManagedOutput>` (holding Smithay `Output`, `GlobalId`, and `OutputSummary`).
    2. Fix `FractionalScaleHandler::new_fractional_scale` (removing hardcoded `1.0`) and implement accurate `wl_surface::{enter, leave}`, `wl_surface::preferred_buffer_scale`, and `wp_fractional_scale_v1::preferred_scale` updates on map, move, focus, and live `MonitorCommand::Set`.
    3. Bind `ShellPanelRecord` to `Option<OutputId>`, replace `configure_all_panels` with per-output `configure_panels_for_output`, emit `closed` on output removal, and compute per-output `top_exclusive_inset(output_id)`.
    4. Make `ssd_input.rs` hit-testing output-aware in global logical coordinates.
  - **Done criteria:** Integration tests in `headless_wayland.rs` verify `preferred_scale` emits `150` / `180` / `240` dynamically as a surface moves between outputs and when `MonitorCommand::Set` changes scale live.

- **`WP-C4`: Physical-DPI Scene Rendering, Per-Scale SSD/Decorations & Crisp Rune Panels**
  - **Owns:** `crates/kylver-compositor/src/backend/scene.rs`, `crates/kylver-gpu/src/{compositor.rs,shaders/scene.wgsl,panel_host.rs,backdrop_blur.rs,decoration_host.rs}`, `crates/kylver-shell-core/src/{host.rs,panel_runtime.rs}`, `crates/kylver-settings/src/wayland_app.rs`
  - **Depends on:** `WP-C1`, `WP-C2`, `WP-C3`
  - **Tasks:**
    1. Add `OutputRenderContext { output_id, logical_origin, logical_size, physical_size, scale_120, transform }` to `StageBSceneHost::render_frame_into_view`. Project and edge-snap all windows, SSDs, popups, panels, wallpaper, and cursor into physical pixels; apply `OutputTransform` in `scene.wgsl`.
    2. Honor `wp_viewporter` `src`/`dst` crops with 1:1 physical texel alignment when buffer size matches snapped physical destination (`±1 px`).
    3. Allocate `MemfdPanelHost` targets at physical `(phys_w, phys_h)` using each panel's committed `scale_120`, and send `set_buffer_scale_120` from `kylver-shell-core` and `kylver-settings` (`FontSmoothing::Off` unchanged — **0 MiB GPU memory in shell**).
    4. Key `BackdropBlurPipeline` scratch targets by `OutputId` and scale `blur_px`, `corner_radius_px`, and `shadow_*` by `output_scale`.
    5. Key `SsdSceneBuilder` and `DecorationRenderHost` surfaces by `scale_120`.
  - **Done criteria:** `llvmpipe` golden pixel tests at `1.25×`, `1.5×`, and `2.0×` verify full-framebuffer coverage, zero 1px seams between abutting tiles, crisp physical-resolution Rune panel glyphs, and 90°/270° rotated rendering.

- **`WP-C5`: XWayland HiDPI Policy & `Xft.dpi` Sync**
  - **Owns:** `crates/kylver-compositor/src/{xwayland.rs,monitors.rs}`
  - **Depends on:** `WP-C1`, `WP-C3`
  - **Tasks:**
    1. Add `XWaylandScaleMode::{Unscaled, Scaled}` config to `monitors.toml` (default `Unscaled`).
    2. Synchronize `Xft.dpi` in X11 `RESOURCE_MANAGER` root property on startup and scale changes; adjust X11 window configure/geometry mapping between logical desktop space and X11 coordinate space per mode.
    3. Verify `--no-xwayland` compatibility path for `xwayland-satellite`.
  - **Done criteria:** Unit tests verify coordinate conversion in both `Unscaled` and `Scaled` modes and `Xft.dpi` formatting; manual Steam/X11 verification passes without tiny or blurry windows.

#### Wave C3 — Multi-Monitor DRM/KMS, Udev Hotplug & Multi-GPU PRIME

- **`WP-C6`: Per-Output `OutputRuntime`, `UdevBackend` Hotplug & CRTC Reassignment**
  - **Owns:** `crates/kylver-compositor/src/backend/{drm.rs,nested.rs}`, `crates/kylver-compositor/src/monitors.rs`
  - **Depends on:** `WP-C1`, `WP-C4`
  - **Tasks:**
    1. Refactor `DrmRuntime` into `DrmBackendRuntime -> GpuNodeRuntime -> OutputRuntime`, passing real `scale` and `transform` into `OutputScanoutCaps` (removing the hardcoded `1.0` / `Normal` in [drm.rs](../../crates/kylver-compositor/src/backend/drm.rs#L1679-L1680)).
    2. Register `UdevBackend` in `calloop`; implement hotplug add/change/remove reconciliation and the pure bipartite CRTC matcher (`monitors.rs`).
    3. Scope `DrmHardwareCursor` to the output currently containing `pointer_location` (explicitly hiding hardware cursors on all other outputs).
    4. Implement compositor-side output mirroring (`mirror_of`) and `apply_drm_output_change` per target output.
    5. Add optional `KYLVER_NESTED_OUTPUTS=N` multi-window support in `nested.rs` for dual-monitor dev testing inside a host desktop.
  - **Done criteria:** Pure unit tests cover bipartite CRTC reassignment, connector add/remove/DPMS, and cursor output handoff; dual-monitor `nested.rs` dev mode works with independent bars and mixed DPI; `drm.rs` stays 100% safe Rust.

- **`WP-C7`: Multi-GPU Hybrid Laptop Support & Per-Surface `zwp_linux_dmabuf_v1` Tranches**
  - **Owns:** `crates/kylver-gpu/src/{device.rs,scanout_target.rs,client_import.rs}`, `crates/kylver-compositor/src/{backend/drm.rs,syncobj.rs}`
  - **Depends on:** `WP-C6`
  - **Tasks:**
    1. Enumerate all KMS-capable DRM cards from `udev` while pinning the single `VulkanHostContext` to the primary render GPU (overridable via `KYLVER_PRIMARY_GPU`).
    2. Implement secondary-GPU scanout presentation: Direct Scanout for resident dGPU buffers, zero-copy linear DMA-BUF `ScanoutSlot` blit over PCIe, and async `CpuDumbRing` fallback for DisplayLink/non-importable nodes.
    3. Upgrade `syncobj.rs` to maintain per-surface `DmabufFeedback` with dynamic `SCANOUT` tranches targeting each surface's active output DRM node + cross-GPU linear fallback tranche.
  - **Done criteria:** `llvmpipe` / unit tests verify tranche construction for same-GPU, cross-GPU, and windowed states; all new Vulkan interop `unsafe` stays inside `kylver-gpu` with `// SAFETY:` comments.

#### Wave C4 — VRR, Mixed-Hz Frame Pacing & Tearing

- **`WP-C8`: VRR Lifecycle, Mixed-Hz Independent VBlank Pacer & Cursor Flicker Mitigation**
  - **Owns:** `crates/kylver-compositor/src/backend/drm.rs`, `crates/kylver-core/src/vrr.rs`, `extensions/kylver.monitor/{init.luau,panel.luau}`
  - **Depends on:** `WP-C6`, `WP-C7`
  - **Tasks:**
    1. Implement pure `evaluate_vrr_target` + 500 ms `RequiresModeset` debounce in `kylver-core::vrr`.
    2. Probe `DrmSurface::vrr_supported(connector)` on init and mode change; wire `DrmSurface::use_vrr` into atomic commits and VT resume; expose `VrrMode` toggles in `extensions/kylver.monitor` and `kylverctl monitor set`.
    3. Convert the DRM main loop to independent per-output VBlank & `wl_surface.frame` scheduling, commit-driven presentation when `vrr_enabled`, and cursor-update coalescing during active VRR fullscreen playback.
  - **Done criteria:** Pure tests validate all VRR state transitions, debounce timing, and mixed-Hz (60 Hz + 240 Hz) independent callback pacing; `luau-check` passes on updated monitor extension.

- **`WP-C9`: `wp_tearing_control_v1` & Async Page-Flips**
  - **Owns:** `crates/kylver-compositor/src/{state.rs,backend/drm.rs}`, `crates/kylver-gpu/src/direct_scanout.rs`
  - **Depends on:** `WP-C8`
  - **Tasks:**
    1. Register `wp_tearing_control_manager_v1` in `KylverState` with double-buffered per-surface `PresentationHint`.
    2. Probe `DRM_CAP_ASYNC_PAGE_FLIP` / `DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` per `GpuNodeRuntime`.
    3. Extend `evaluate_direct_scanout` / DRM Direct Scanout submission to request async flip only when all 4 safety gates hold, with transparent synchronous fallback on kernel `EINVAL`/`EBUSY`.
  - **Done criteria:** Unit tests verify `wp_tearing_control_v1` double-buffering, async flip gate rejection when overlays/cursor/unsignaled fences are present, and graceful `EINVAL` fallback.

#### Wave C5 — Multi-Monitor Screencast & Battle-Testing Hardening

- **`WP-C10`: Multi-Output `zwlr_screencopy`, `ext-image-copy-capture-v1` & PipeWire Portal Readiness**
  - **Owns:** `crates/kylver-compositor/src/{capture.rs,state.rs}`, `crates/kylver-gpu/src/capture_readback.rs`
  - **Depends on:** `WP-C4`, `WP-C6`
  - **Tasks:**
    1. Make `zwlr_screencopy_manager_v1` and `CaptureManager` output-aware (`CaptureTarget::Output { name }`, exact per-output physical dimensions and scale).
    2. Implement `ext-foreign-toplevel-list-v1`, `ext-image-capture-source-v1` (output + foreign-toplevel window sources), and `ext-image-copy-capture-v1` (supporting both DMA-BUF copy and `AsyncCaptureReadback` `wl_shm` delivery).
    3. Document and ship `/usr/share/xdg-desktop-portal/kylver-portals.conf` example wiring `ScreenCast` via `xdg-desktop-portal-generic` / `xdg-desktop-portal-wlr` + `kylver`'s built-in `org.freedesktop.portal.Settings`.
  - **Done criteria:** Integration tests verify per-output and per-window capture via both `zwlr_screencopy` and `ext-image-copy-capture-v1` on two virtual outputs of different resolutions/scales, excluding capture HUDs.

- **`WP-C11`: Automated `llvmpipe` Golden Pixel Suite, Stress Harnesses & Hardware Battle-Test Sign-Off**
  - **Owns:** `crates/kylver-compositor/tests/{multimonitor_e2e.rs,fractional_scaling_pixels.rs,vrr_and_tearing.rs}`, `docs/architecture/workspace.md`, `README.md`
  - **Depends on:** `WP-C5`, `WP-C9`, `WP-C10`
  - **Tasks:**
    1. Add automated `llvmpipe` golden pixel and protocol E2E tests covering every scenario in Section 5.1.
    2. Add a synthetic hotplug stress test (50 rapid connect/disconnect/reorder cycles with live windows + panels) verifying zero panics, zero leaked `PanelId`s/`OutputId`s, and stable workspace restoration.
    3. Execute the bare-metal hardware battle-testing matrix (Section 5.2) and record results.
  - **Done criteria:** Full `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`) passes with zero warnings; `kylver-shell` remains 0 MiB GPU memory; hardware sign-off checklist completed.

---

## 5. Testing & Battle-Testing Matrix

### 5.1 Automated Headless CI & `llvmpipe` Matrix (`mise run test`)

Every invariant that does not require a physical monitor is locked down in CI:

| Test Suite | Crate / File | What It Verifies |
| --- | --- | --- |
| **Pixel-Grid Snapping Property Tests** | `kylver-core` (`scale.rs`) | For all `scale_120` in `[60, 90, 120, 130, 150, 160, 180, 210, 240, 300, 360]`: abutting tiled windows and SSD content rects produce **zero 1px gaps and zero 1px overlaps**; 1px borders snap uniformly (`>= 1 px`). |
| **Multi-Output Hotplug & Workspace Migration** | `kylver-core` (`output.rs`) | Connect 3 monitors → populate workspaces → disconnect Monitor 2 → verify migration → interact with WS on Monitor 1 (anti-surprise rule) → reconnect Monitor 2 → verify untouched WSs return while active WS stays; disconnect all monitors → verify `OutputId::FALLBACK` preserves all windows. |
| **L-Shaped Pointer Edge Clamping** | `kylver-core` (`output.rs`) | 4K@1.5× (`2560×1440`) next to portrait 1080p (`1080×1920`): cursor traverses shared seam smoothly and clamps cleanly along non-overlapping edges with zero dead-corner traps. |
| **Bipartite CRTC Allocation** | `kylver-compositor` (`monitors.rs`) | Simulates overlapping `possible_crtcs` bitmasks (3-port Intel/AMD & DP MST); verifies minimal CRTC churn and deterministic conflict resolution. |
| **Fractional Scaling `llvmpipe` Golden Pixels** | `kylver-compositor/tests/fractional_scaling_pixels.rs` | Renders 2 tiled windows + floating SSD titlebar + frosted-glass Rune bar onto `3840×2160` at `1.5×` (`scale_120 = 180`) and `2560×1440` at `1.25×` (`150`): verifies full physical framebuffer fill (regression guard against top-left quadrant bug), crisp `wp_viewporter` 1:1 texel sampling, crisp physical-DPI Rune text with **0 MiB GPU in shell**, and 90°/270° rotated output correctness. |
| **Multi-Output Isolated Blur & Pacing** | `kylver-compositor/tests/multimonitor_e2e.rs` | Renders two simultaneous outputs (`1920×1080@1.0×` + `3840×2160@1.5×`) with blurred bars on both; asserts zero `BackdropBlurPipeline` scratch reallocation after frame 1 and independent per-output `wl_surface.frame` delivery. |
| **VRR & Async Tearing State Machine** | `kylver-compositor/tests/vrr_and_tearing.rs` | Tests `Off`/`OnDemand`/`Always`, 500 ms `RequiresModeset` debounce, VRR staying active under non-blurred HUD overlays, async flip gating (blocked by overlays/capture/unsignaled fence), and `EINVAL` synchronous retry. |
| **Multi-Output & Per-Window Capture** | `kylver-compositor/tests/capture_integration.rs` | Captures Output 2 independently via `zwlr_screencopy` and `ext-image-copy-capture-v1`, plus isolated window capture excluding `capture-overlay`/`capture-hud`. |

### 5.2 Bare-Metal Hardware Battle-Testing Matrix

Before declaring Multi-Monitor + Fractional Scaling + VRR production-ready, validate each hardware tier using `mise run vt:release` and `kylverctl perf`:

| Hardware Profile | Test Scenarios | Quantitative Pass Criteria |
| --- | --- | --- |
| **1. Dual Mixed-Hz & Mixed-DPI (Desktop AMD RADV / NVIDIA Proprietary)**<br>e.g. `DP-1` 2560×1440@240Hz 1.0× + `DP-2` 3840×2160@60Hz 1.5× (landscape & 90° portrait) | • Drag Wayland (Alacritty, Firefox, `kylver-settings`) & XWayland windows across monitors.<br>• Open blurred Start Menu + bars on both outputs.<br>• Run `vkcube` / game on 240 Hz while playing 60 fps video on 60 Hz. | • Primary stays locked at **240 fps** (`<= 4.16 ms` frame time, zero 60 Hz lockstep).<br>• Zero 1px seams or blurry text on 1.5× display.<br>• `1 vkQueueSubmit` per composited output; `0` on Direct Scanout output.<br>• `kylver-shell` RSS stable, **0 MiB VRAM**. |
| **2. Hybrid Laptop (Intel ANV + NVIDIA Optimus / AMD + NVIDIA MUX-less)**<br>Internal `eDP-1` (iGPU, 1.5×) + External HDMI/DP (dGPU, 1.0×/1.25×) | • Idle on battery with external monitor unplugged.<br>• Hotplug external dGPU monitor; run desktop + PRIME-offloaded game (`__NV_PRIME_RENDER_OFFLOAD=1`).<br>• Unplug external monitor mid-session. | • dGPU enters `D3cold` (`cat /sys/bus/pci/devices/.../power/runtime_status == suspended`) when unplugged & idle.<br>• External dGPU monitor drives smoothly via PRIME linear blit (`0` CPU readbacks) and hits **Direct Scanout** for fullscreen dGPU games.<br>• Unplugging migrates workspaces cleanly with zero hang or `GPU_LOST`. |
| **3. Hotplug & Dock Storm (USB-C / Thunderbolt / DP MST)** | • 20× plug/unplug cycles, laptop lid close/open (zero-output survival), `systemctl suspend` + resume, `Ctrl+Alt+F2` VT switch round-trip. | • Zero crashes, zero stuck `vblank_pending`, zero leaked DRM FBs/CTM blobs (`drm_info` / `/sys/kernel/debug/dri`), `monitors.toml` layout restores deterministically. |
| **4. VRR & Tearing Displays (FreeSync / G-Sync Compatible / OLED VRR)** | • Toggle `OnDemand` vs `Always` in `kylver.monitor`.<br>• Launch fullscreen Vulkan/Proton game swinging 45–160 fps + move 1000 Hz mouse + trigger volume OSD.<br>• Enable `allow_tearing` with tearing-enabled game. | • Monitor OSD confirms dynamic refresh tracking game FPS.<br>• Hardware cursor + non-blurred OSD preserve Direct Scanout + VRR with zero modeset blanking and no OLED cursor-polling flicker.<br>• Async flip engages cleanly (or falls back smoothly to VSync if driver rejects). |
| **5. Screen Sharing & Recording (PipeWire Portal)** | • Share Monitor 2 (1.5×) and a single window in Chromium WebRTC, Firefox, OBS Studio, and Discord.<br>• Record 60 fps H.264 MP4 via `kylverctl capture` while gaming on Monitor 1. | • Sharp uncropped stream at correct aspect/orientation; zero compositor frame-pacing stalls (`AsyncCaptureReadback` stays non-blocking). |

---

## 6. Risks & Open Questions

### Technical Risks & Mitigations

| Risk | Severity | Mitigation |
| --- | --- | --- |
| **NVIDIA Proprietary Atomic Async Page-Flip & Explicit Sync Quirks** | High | Older NVIDIA drivers reject atomic `DRM_MODE_PAGE_FLIP_ASYNC` or fail when `IN_FENCE_FD` is combined with async flips. Gate async flips behind `DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` + signaled acquire fence check, and implement immediate per-frame synchronous retry on `EINVAL`/`EBUSY`. |
| **Cross-GPU Linear Buffer Performance on 4K@120Hz+ Secondary dGPU Ports** | Medium | PCIe Gen3 x4 / Gen4 linear scanout bandwidth at 4K@120Hz (~4 GB/s) can saturate low-power link states. Mitigate by prioritizing **resident Direct Scanout** on the dGPU for fullscreen games (0 PCIe traffic), using `DRM_FORMAT_MOD_LINEAR` zero-copy blit for desktop compositing, and exposing `KYLVER_PRIMARY_GPU` for workstation users who want the dGPU as primary. |
| **1-Frame Scale Desync on Live DPI Change for Out-of-Process Rune Panels** | Medium | When `scale_120` changes live, `kylver-shell` may commit one frame rendered at the old scale before processing `configure`. Adding `set_buffer_scale_120` in `kylver_shell_panel_v1` v2 lets `MemfdPanelHost` allocate the exact matching physical dimensions for every committed frame. |
| **OLED VRR Brightness Flicker Under Mouse Movement or Background Animations** | Medium | Coalesce cursor-only plane commits during active VRR fullscreen playback (Section 3.4), and suppress non-overlay `kylver-shell` panel redraws on an output currently in Direct Scanout (already partially enforced via `last_frame_direct_scanout` in `drm.rs`, now scoped per `OutputId`). |
| **`zwp_linux_dmabuf_v1` Surface Feedback Churn Causing Client Swapchain Recreations** | Low–Medium | Hysteresis-gate per-surface feedback updates so feedback is only re-sent when a surface's target `OutputId` or fullscreen status actually changes — never on every frame during a drag. |

### Resolved Decisions

1. **Monitor-Specific Workspaces with Optional Synced Switching:** Every monitor owns its own workspace stack and per-workspace layout state under the hood (`OutputState`), with a configurable `WorkspaceSyncPolicy` (`WorkspaceSyncMode::{PerMonitor, Synced}` + `layout_sync: bool`) layered in `kylver-core` so users can switch workspaces and/or layouts either per-monitor or in lockstep across all monitors.
2. **Generic Portal Strategy (`ext-image-copy-capture-v1` + `xdg-desktop-portal-generic`/`wlr`):** Ship `ext-image-copy-capture-v1` + `ext-foreign-toplevel-image-capture-source-v1` in `WP-C10` with zero PipeWire code in `kylver` to support Discord, Chromium/Electron, Firefox, and OBS out of the box; defer any bespoke `kylver-portal` binary out of Stage C scope.

### Remaining Open Questions

1. **Protocol v2 vs Implicit Scale for `kylver_shell_v1`:** Is bumping `kylver_shell_panel_v1` and `kylver_rune_surface_v1` to v2 (`set_buffer_scale_120`) acceptable right away? Because Kylver owns both ends (`kylver` + `kylver-shell` + `kylver-settings`), a clean backward-compatible v2 bump is minimal and prevents all scale-change race artifacts.
2. **Emerging `xx-fractional-scale-v2` Protocol:** Wayland upstream recently merged experimental `xx-fractional-scale-v2` (letting clients operate directly in physical-pixel-aligned logical coordinates). Defer until `wayland-protocols` / toolkits stabilize, keeping `wp_fractional_scale_v1` + `wp_viewporter` + edge-snapping as our production baseline while designing `kylver_core::scale` so `xx-fractional-scale-v2` is a trivial future extension.
