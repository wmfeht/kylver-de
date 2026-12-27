# Architecture: Multi-GPU Support & Hybrid Graphics (Optimus)

- **Status:** Proposed (Design Finalized)
- **Scope:** `kylver-tokens`, `kylver-core`, `kylver-protocol`, `kylver-gpu`, `kylver-compositor`, `kylver`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-settings`, `kylverctl`
- **Related:** [Workspace Architecture](../architecture/workspace.md), [Compositor & Rendering](../architecture/compositor-and-rendering.md), [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md), [Service Restart & Session Recovery](./service-restart-and-session-recovery.md)

---

## 1. Summary & Motivation

`kylver-de` currently assumes a single bare-metal DRM/KMS device across the entire DRM backend. That assumption breaks down on hybrid laptops (especially Intel/AMD iGPU + NVIDIA dGPU **Optimus** systems), desktops with an active iGPU + dGPU, Thunderbolt eGPUs, and USB DisplayLink docks:

1. **Single-DRM-device startup & ignored secondary cards:** `open_drm_device_and_nodes` (`crates/kylver-compositor/src/backend/drm/startup.rs`) calls `discover_primary_gpu` (`udev::primary_gpu` + alphabetical `/dev/dri/card*` fallback) and opens only one `DrmDevice` / `GbmDevice`. In `crates/kylver-compositor/src/backend/drm/session_events.rs`, `UdevEvent::Added`, `Changed`, and `Removed` explicitly ignore every non-primary DRM device. On Optimus laptops where external HDMI or USB-C DisplayPort connectors are wired directly to the NVIDIA dGPU, those monitors are completely invisible.
2. **Fragile primary GPU selection:** `udev::primary_gpu` selects the `boot_vga == 1` PCI device without inspecting connected outputs, driver type, or Vulkan support. On desktops where the CPU iGPU is `boot_vga` but all monitors are plugged into the dGPU, `discover_connected_outputs` sees zero displays and fails startup. In `crates/kylver-gpu/src/device/adapter.rs`, `adapter_device_type_priority` ranks `DiscreteGpu` ahead of `IntegratedGpu`, which wakes the dGPU on fallback or nested startup.
3. **Unscoped DRM handles & colliding connector names:** `DrmRuntime` (`crates/kylver-compositor/src/backend/drm/runtime.rs`) keys `crtc_to_output` by raw `crtc::Handle`, shares one `GbmFramebufferExporter` and `ClientFramebufferCache`, and assumes connector names (`HDMI-A-1`, `DP-1`) are globally unique. DRM handles and connector names are only unique per DRM device.
4. **No cross-GPU presentation path:** `kylver-gpu` compositing renders directly into a `GbmBuffer` swapchain imported into `VulkanHostContext`. Secondary GPUs—especially `nvidia-drm`—often cannot directly scan out tiled or foreign-device buffers from an Intel/AMD render GPU, and require explicit cross-GPU staging, synchronization, and fallback handling.
5. **Default-only `zwp_linux_dmabuf_feedback_v1`:** `crates/kylver-compositor/src/syncobj/dmabuf.rs` advertises a single default feedback table targeting the primary GPU. Fullscreen offloaded dGPU applications (`prime-run` / `__NV_PRIME_RENDER_OFFLOAD=1` / `DRI_PRIME=1`) running on a dGPU-attached monitor cannot negotiate native VRAM buffers for zero-copy Direct Scanout, and `DmabufHandler::dmabuf_imported` (`crates/kylver-compositor/src/state/wayland_compositor.rs`) accepts buffers without checking cross-GPU compatibility.
6. **Optimus power hygiene (RTD3 `D3cold`):** Keeping a `VkDevice`, `GbmDevice`, or active DRM master open on an idle NVIDIA dGPU—or blindly probing `/dev/nvidia0` or hardcoded `/dev/dri/renderD128` (e.g., `crates/kylver-compositor/src/capture/recording/ffmpeg.rs`)—prevents PCIe runtime power management from entering `D3cold` (or picks the wrong VAAPI device) and drains laptop batteries.

This document specifies a clean, Vulkan-native multi-GPU architecture tailored to `kylver-de`'s single-pass `VulkanHostContext` and pure-core layering.

### Design Goals

1. **Single Render GPU, Multi-Display KMS:** Keep all desktop compositing (`SceneCompositor`, `MemfdPanelHost`, `DecorationHost`, `BackdropBlurPipeline`, HDR tone-mapping, and `AsyncCaptureReadback`) on **one** primary render `VulkanHostContext` while driving CRTCs across any number of DRM devices.
2. **Optimus Battery Hygiene (`D3cold` by Default):** Default the primary render GPU to the iGPU on hybrid laptops, and keep secondary GPUs **dormant** (zero open `VkDevice`, `GbmDevice`, or `DrmDevice` handles) whenever they have zero connected outputs.
3. **Three-Tier Cross-GPU Presentation Ladder:** Automatically probe and select the fastest working presentation path per `(RenderGpu, DisplayGpu)` pair: `ZeroCopy` (direct cross-GPU DMA-BUF), `GpuBlit` (lightweight secondary `ash` transfer context copying linear staging into native tiled VRAM scanout slots with explicit `sync_file` chaining), and `CpuFallback` (reusing `render_cpu.rs` for DisplayLink / `evdi` / `udl` / `simpledrm` / `vkms`).
4. **Per-Surface `zwp_linux_dmabuf_feedback_v1` & Direct Scanout on Secondary GPUs:** Allow `prime-run` / `DRI_PRIME` fullscreen apps on a dGPU-wired external monitor to negotiate native dGPU scanout tranches and hit zero-copy Direct Scanout (with VRR, HDR10, and async flip), while falling back cleanly to iGPU-sampleable linear buffers when windowed, overlaid, or captured.
5. **Deterministic Selection, Hotplug & eGPU Safety:** Support stable PCI bus IDs (`/dev/dri/by-path/...`) for configuration, handle runtime secondary-GPU attach/detach without crashing, and integrate cleanly with [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md).
6. **Quarantined `unsafe` & Zero GLES/EGL:** Preserve `unsafe_code = "deny"` everywhere outside `kylver-gpu`, serialize all Vulkan device creation/destruction behind `VULKAN_INIT_LOCK`, and introduce zero EGL/GLES dependencies.

### Non-Goals

- **Multi-`wgpu` / multi-Rune compositor instances:** Duplicating Rune atlases, wallpaper textures, blur pipelines, and `DmabufImportCache` across multiple `wgpu::Device` instances multiplies VRAM usage, complicates single-submit frame pacing, and breaks `kylver-gpu`'s single-context invariant.
- **Live hot-swapping of the primary render GPU during normal operation:** Changing the configured primary render GPU takes effect on compositor restart (seamless once [Service Restart & Session Recovery](./service-restart-and-session-recovery.md) lands); runtime fallback is reserved strictly for fatal primary-GPU removal or unrecoverable `GPU_LOST`.
- **Kernel/driver workarounds for legacy pre-555 NVIDIA drivers without KMS or explicit sync:** Require `nvidia-drm.modeset=1` and surface clear remediation via `kylverctl doctor` when misconfigured.

---

## 2. Multi-GPU Architecture & Data Model

```mermaid
flowchart LR
    subgraph Clients["Wayland & XWayland Clients"]
        AppI["Normal Desktop App\n(iGPU via default main_device)"]
        AppD["Offloaded App (prime-run)\n(dGPU via PRIME / per-surface feedback)"]
    end

    subgraph Primary["Primary Render GPU (e.g., Intel iGPU card0 / renderD128)"]
        VkHost["VulkanHostContext + wgpu + Rune\n(SceneCompositor, MemfdPanelHost,\nDecorationHost, ExplicitSyncPool)"]
        LocalKms["Local KMS Swapchain\n(eDP-1: Tiled GBM + Direct Scanout)"]
    end

    subgraph Secondary["Secondary Display GPU (e.g., NVIDIA dGPU card1 / renderD129)"]
        Bridge["Cross-GPU Presentation Bridge\nTier 1: ZeroCopy Linear DMA-BUF\nTier 2: Ash VulkanTransferContext -> VRAM GBM\nTier 3: CpuDumbRing Fallback"]
        SecKms["Secondary KMS CRTC\n(HDMI-A-1: Composited or\nDirect Scanout Bypass)"]
    end

    AppI -->|"DMA-BUF + syncobj"| VkHost
    AppD -->|"Windowed: PRIME linear DMA-BUF"| VkHost
    AppD -.->|"Fullscreen on HDMI-A-1:\nNative VRAM Direct Scanout"| SecKms
    VkHost -->|"Same-GPU zero-copy"| LocalKms
    VkHost -->|"Cross-GPU staging + sync_file"| Bridge
    Bridge -->|"IN_FENCE_FD + native FB"| SecKms
```

### 2.1 Refactoring `DrmRuntime` Around `DrmGpuState`

Replace the single-GPU fields on `DrmRuntime` (`crates/kylver-compositor/src/backend/drm/runtime.rs`) with a map keyed by primary `DrmNode`:

```rust
pub(super) struct DrmRuntime {
    // Primary compositing GPU (owns VulkanHostContext, SceneCompositor, MemfdPanelHost, ExplicitSyncPool).
    pub(super) primary_node: DrmNode,
    pub(super) render_node: DrmNode,

    // `outputs`, `explicit_sync`, `scene`, and `panel_host` MUST all be declared before `gpus`
    // so Rust top-to-bottom drop destroys every per-output DrmSurface, Swapchain, PresentedBuffer,
    // hw_cursor, and CrossGpuStagingRing before its owning ActiveDrmGpu (transfer_ctx, gbm, drm, drm_fd).
    pub(super) outputs: BTreeMap<OutputId, DrmOutputSlot>,
    pub(super) crtc_to_output: HashMap<(DrmNode, crtc::Handle), OutputId>,
    pub(super) overflow_connectors: BTreeMap<OutputId, (DrmNode, DiscoveredConnector)>,
    // explicit_sync, scene, panel_host live here (before `gpus`).

    // All discovered DRM cards on the seat (active or dormant).
    // Always call `loop_handle.remove(notifier_token)` before dropping an ActiveDrmGpu
    // (dropping a calloop RegistrationToken does NOT unregister the DrmDeviceNotifier).
    pub(super) gpus: BTreeMap<DrmNode, DrmGpuSlot>,
    // ...
}
```

Each entry in `gpus` separates **static seat metadata** from **live hardware handles** so an idle secondary GPU can remain dormant without holding kernel handles:

```rust
pub(super) struct DrmGpuSlot {
    pub(super) meta: DrmGpuMetadata, // primary_node, render_node, dev_path, pci_bus_id, driver, boot_vga
    pub(super) state: DrmGpuLifecycle,
}

pub(super) enum DrmGpuLifecycle {
    /// Zero connected desktop connectors on a non-primary GPU; no open DRM/GBM/Vulkan handles
    /// so PCIe runtime PM (e.g., NVIDIA RTD3 D3cold) can suspend the device.
    Dormant {
        last_disconnected_at: Option<Instant>,
    },
    /// Open DRM/KMS device registered with calloop.
    Active(Box<ActiveDrmGpu>),
}

pub(super) struct ActiveDrmGpu {
    // Drop order is load-bearing: transfer context & caches drop before GBM/DRM/drm_fd.
    pub(super) transfer_ctx: Option<kylver_gpu::VulkanTransferContext>,
    pub(super) presentation_tier: CrossGpuPresentationTier,
    pub(super) client_fb_cache: ClientFramebufferCache<Arc<GbmFramebuffer>>,
    pub(super) overlay_fb_cache: HashMap<PanelId, CachedOverlayFb>,
    pub(super) exporter: Option<GbmFramebufferExporter<DrmDeviceFd>>, // Some iff gbm.is_some()
    pub(super) gbm: Option<GbmDevice<DrmDeviceFd>>, // None for dumb-only devices (e.g., DisplayLink)
    pub(super) drm: DrmDevice,
    pub(super) drm_fd: DrmDeviceFd,
    pub(super) notifier_token: Option<RegistrationToken>,
    pub(super) async_flip_caps: DrmAsyncFlipCaps,
    pub(super) presentation_clk_id: u32, // net-new per-GPU clock ID (currently only stored via state.set_presentation_clock_id)
    pub(super) empty_since: Option<Instant>,
}
```

Every `DrmOutputSlot` adds `pub(super) gpu_node: DrmNode` and its per-output cross-GPU presentation backing (when `slot.gpu_node != rt.primary_node`), and changes `gbm_swapchain` to `Option<Swapchain<GbmAllocator<DrmDeviceFd>>>` (matching `OutputSlotDevices.gbm: Option<&GbmDevice<DrmDeviceFd>>` in `outputs_reconcile.rs` so dumb-only devices skip `GbmAllocator::new`). Existing per-output controllers (`hw_cursor`, `ctm`, `gamma`, `content_type`, `dpms_prop`, `vrr`, `hdr`, `gbm_swapchain`, `cpu_dumb_ring`) already live on `DrmOutputSlot` and simply resolve their owning `ActiveDrmGpu` via `rt.gpu_active(slot.gpu_node)`.

### 2.2 Per-GPU Scoping Invariants

- **CRTC, connector, plane, and framebuffer handles** are strictly scoped to their owning `DrmNode`:
  - `crtc_to_output` is keyed by `(DrmNode, crtc::Handle)`.
  - `handle_drm_vblank(rt, gpu_node, crtc, meta)` binds the `DrmNode` into each `DrmDeviceNotifier`'s calloop closure so VBlank events from `card0` and `card1` never collide.
  - `client_fb_cache` and `overlay_fb_cache` live per `ActiveDrmGpu` because KMS framebuffer handles belong to a single DRM FD. `drain_drm_evictions` (`backend/drm/render.rs`) iterates over every `Active` GPU so dead `wl_buffer` / panel `GbmFramebuffer` handles never leak on secondary GPUs.
  - Keep calling `GbmFramebufferExporter::add_framebuffer` directly (not `can_add_framebuffer`) during Direct Scanout because Smithay `0.7.1` leaves `Dmabuf::node()` as `None` for client-created buffers.
- **Atomic `TEST_ONLY` validation (`backend/drm/hdr/validator.rs`, `startup.rs`):** Key `DrmValidatorSnapshot` per `DrmNode` (holding per-GPU `is_atomic`, `DrmDeviceFd`, and `Option<GbmDevice<DrmDeviceFd>>` rather than capturing a single `rt.drm_fd`/`rt.gbm` by value in `build_drm_output_validator` and `set_hdr_capability_resolver`). Group pending output changes by `gpu_node` and validate each GPU's atomic commit independently against that GPU's `DrmDeviceFd` and `Option<GbmDevice<DrmDeviceFd>>` (Linux KMS atomic commits cannot span multiple DRM devices). **RTD3 FD-leak invariant:** On `Dormant` teardown and `UdevEvent::Removed`, remove `gpu_node`'s entry (including its cloned `DrmDeviceFd` and `Option<GbmDevice<DrmDeviceFd>>`) from `DrmValidatorSnapshot` so zero handles to `D` remain alive anywhere in `rt.state`.
- **Presentation clock ID:** `wp_presentation` exposes one `clk_id` per display. Use the primary GPU's clock (almost universally `CLOCK_MONOTONIC` on Linux DRM); if a secondary GPU reports a different clock, convert or fall back to monotonic `Instant` timestamps for that output's `DrmVBlankSample`.

### 2.3 Connector Name Collisions & `MonitorIdentity`

Two GPUs frequently expose identical DRM connector names (e.g., `HDMI-A-1` on both `card0` and `card1`).

- **Layer-0 `MonitorIdentity` (`crates/kylver-tokens/src/monitor.rs`):** Add optional `gpu_pci_slot: Option<String>` (e.g., `"0000:01:00.0"`) alongside `connector_name`, updating existing `MonitorIdentity` struct literals that omit `..Default::default()` (e.g., `connectors.rs`). Update `kylver-core::monitor_identity::{select_unique_key, guard_empty_edid}` so Tier 4 differentiates connectors across GPUs using `gpu_pci_slot` (encoding the qualified connector name in `MonitorKey::ConnectorName` when two GPUs share a connector name).
- **Canonical output name rule:**
  - When a connector name is unique across all connected outputs on all GPUs, keep the familiar short name (`HDMI-A-1`, `eDP-1`) for zero churn on single-GPU and non-colliding Optimus setups.
  - When two GPUs expose the same connector name simultaneously, qualify the secondary GPU's output name deterministically using its card/PCI suffix (e.g., `HDMI-A-1@card1` or `HDMI-A-1 (pci-0000:01:00.0)` in `OutputSummary.description`, with a unique `OutputSummary.name` key) and feed `gpu_pci_slot` into Tier 4 of the [Multi-Monitor Identity Cascade](./multi-monitor-identity-and-topology.md#21-four-tier-uniqueness-gated-cascade) so identical serial-less displays on different GPUs never alias.

---

## 3. GPU Discovery, Primary Selection & Configuration

### 3.1 Seat-Wide GPU Enumeration (Zero-Vulkan Sysfs Discovery)

Replace `discover_primary_gpu` (`crates/kylver-compositor/src/backend/drm/connectors.rs`) with a seat-wide, **sysfs-only** enumerator (`discover_seat_gpus(seat)`) that collects a pure `Vec<GpuCandidate>` from `udev` + sysfs (`/sys/class/drm/card*`) **without loading or initializing Vulkan**.

> [!IMPORTANT]
> Never enumerate Vulkan adapters during seat discovery: NVIDIA's Vulkan ICD sends waking ioctls as early as `vk_icdNegotiateLoaderICDInterfaceVersion`, `vkEnumerateInstanceExtensionProperties`, and `vkCreateInstance`, pulling a `D3cold` dGPU into `D0` for ~2–2.5 seconds on startup and again on exit. Sysfs metadata plus render-node presence gives `select_primary_render_gpu` everything it needs without touching Vulkan.

| Field | Source | Purpose |
| --- | --- | --- |
| `primary_node` / `render_node` | `DrmNode::from_path` + `node_with_type(NodeType::Render)` | Stable `dev_t` identity; `render_node.is_none()` immediately identifies dumb-only cards (`evdi`, `udl`, `simpledrm`, `vkms`) |
| `pci_bus_id` | `/sys/class/drm/cardX/device` symlink basename (`0000:00:02.0`) | Boot-order-independent user config & diagnostics (`card0`/`card1` swap across boots) |
| `by_path` | `/dev/dri/by-path/pci-<bus>-card` | Compatibility with `WLR_DRM_DEVICES`-style paths |
| `vendor_id` / `pci_class` | `/sys/class/drm/cardX/device/{vendor,class}` | Distinguishes integrated vs. discrete/3D controllers (`0x030000` VGA vs. `0x030200` 3D controller) and vendors (`0x8086` Intel, `0x1002` AMD, `0x10de` NVIDIA) without touching Vulkan |
| `driver` | `/sys/class/drm/cardX/device/driver` basename (`i915`, `xe`, `amdgpu`, `nvidia-drm`, `nouveau`, `virtio-pci`, `simpledrm`, `evdi`, `udl`, `vkms`) | Filtering stubs (`simpledrm`), classifying virtual vs. physical GPUs, and driver-specific guardrails |
| `boot_vga` | `/sys/class/drm/cardX/device/boot_vga == "1"` | Firmware primary display hint |
| `sysfs_connected_connectors` | `/sys/class/drm/cardX-*/status == "connected"` | Cached `READ_ONCE(connector->status)` check (`drm_sysfs.c`—safe for `D3cold`, zero hardware reprobe) detecting connected displays and internal panels (`eDP-*`, `LVDS-*`, `DSI-*`). Note: `drm_sysfs.c` does **not** expose `non-desktop`; VR HMD filtering happens after opening `D` via KMS properties (Section 6.1) |

### 3.2 Pure Primary Render GPU Selection Cascade

Classify each `GpuCandidate` from sysfs alone into `GpuClass` (`Integrated`, `Discrete`, `Virtual`, `DumbOnly`, `Stub`) using `(driver, vendor_id, pci_class, boot_vga, render_node.is_some())`, then run `select_primary_render_gpu(candidates: &[GpuCandidate], policy: &GpuSelectionPolicy) -> Option<usize>` as a pure function in Layer 0 (`kylver-core`, zero Smithay dependencies per `deny.toml` and `docs/architecture/workspace.md`). It returns the chosen index into `candidates`, and `kylver-compositor` resolves that candidate to its `DrmNode`:

1. **Filter stub devices:** Exclude `simpledrm` (and `vesafb`/`efifb`) whenever at least one real hardware KMS card exists.
2. **Explicit user override:** Match `primary` from CLI `--primary-gpu` > env `KYLVER_PRIMARY_GPU` / first entry of `KYLVER_DRM_DEVICES` > `[gpu]` in `~/.config/kylver/monitors.toml` (accepting PCI bus ID `0000:00:02.0`, `/dev/dri/by-path/...`, `/dev/dri/cardX`, or role aliases `igpu` / `dgpu`). Log a warning and fall through only if the requested GPU is absent or cannot initialize.
3. **Internal panel + render-capable GPU:** Prefer a render-node-backed card that has a connected internal panel (`eDP-*`, `LVDS-*`, `DSI-*`). This guarantees Optimus laptops pick the iGPU in standard hybrid mode and pick the dGPU in MUX dGPU-only mode—regardless of PCI enumeration order or external monitors.
4. **`boot_vga` + render-capable GPU + active display rule:** Pick the `boot_vga == 1` render-capable GPU **if** it has at least one connected output OR no other render-capable GPU has connected outputs. (This prevents the classic desktop failure where BIOS sets an unconnected CPU iGPU as `boot_vga` while all monitors are plugged into the dGPU.)
5. **Connected render-capable GPU tie-break:** Among render-capable GPUs with connected outputs, prefer the GPU with the **most connected outputs**, breaking ties by preferring `Integrated` over `Discrete` (power efficiency) over `Virtual`.
6. **Headless / zero-output fallback:** Any remaining render-capable GPU (`Integrated` > `Discrete` > `Virtual`), then any KMS card (falling back to software Vulkan / CPU dumb scanout).

### 3.3 Fixing Vulkan Adapter Selection (`kylver-gpu`)

Update `crates/kylver-gpu/src/device/adapter.rs`:

- Add `VulkanAdapterPolicy`:
  - `ExactDrmNode(DrmNodeId)` — required when opening a secondary `VulkanTransferContext` (never silently fall back to a different GPU!).
  - `PreferDrmNode { target: DrmNodeId, prefer_integrated_fallback: bool }` — used by primary `VulkanHostContext::new_for_drm_node`, logging a warning if `VK_EXT_physical_device_drm` fails to match.
- Change default tie-breaking priority in `adapter_device_type_priority` when unpinned (e.g., nested mode or unmatched fallback): prefer `IntegratedGpu` before `DiscreteGpu` so unpinned compositor runs do not needlessly wake a sleeping NVIDIA dGPU. Update the existing `adapter.rs` unit tests that currently assert `DiscreteGpu` wins unpinned/fallback selection.
- Keep Vulkan initialization strictly scoped to the selected primary GPU at startup (never enumerating or opening secondary GPUs during `discover_seat_gpus`).

### 3.4 User Configuration Schema (`[gpu]` in `~/.config/kylver/monitors.toml`)

Embed a Layer-0 `GpuConfig` struct (`crates/kylver-tokens/src/gpu.rs`) as an optional `[gpu]` section inside `~/.config/kylver/monitors.toml` via `MonitorsFile` (`crates/kylver-compositor/src/monitors.rs`, adding `#[serde(default, skip_serializing_if = "GpuConfig::is_default")] pub gpu: GpuConfig` so saving display layouts preserves `[gpu]` and omits it when default), optionally overridden by CLI flags (`--primary-gpu`, `--drm-devices`) and environment variables (`KYLVER_PRIMARY_GPU`, `KYLVER_DRM_DEVICES`):

```toml
[gpu]
# Optional explicit primary compositing GPU.
# Accepts "auto" (default), "igpu", "dgpu", a PCI bus ID ("0000:00:02.0"),
# or a stable device path ("/dev/dri/by-path/pci-0000:00:02.0-card").
primary = "auto"

# Optional allowlist / priority order of DRM devices (empty = all seat GPUs).
# Useful for isolating a VFIO passthrough GPU or ignoring a virtual card.
devices = []

# Cross-GPU presentation strategy for secondary display GPUs:
# "auto" (default: ZeroCopy -> GpuBlit -> CpuFallback), "zero-copy", "gpu-blit", or "cpu".
secondary_copy_mode = "auto"

# Keep secondary GPUs with zero connected displays closed so PCIe RTD3 (D3cold) stays active.
# Delay teardown briefly after disconnect to avoid churn during DP link retraining.
allow_dormant_secondary = true
dormant_teardown_delay_ms = 5000
```

**Single-GPU UI invisibility & Settings contract (`kylver-settings`):** Extend `DisplaysSnapshot` (`crates/kylver-settings/src/host/snapshots.rs`) with `gpus: Vec<GpuSummary>` and `gpu_config: GpuConfig`. Add `ControlRequest::SetGpuConfig` (returning the saved `GpuConfig`) to `kylver-protocol` and the compositor IPC handler, and expose `gpu_config: GpuConfig` on `CompositorSnapshot` so `kylver-settings` never races compositor writes to `monitors.toml`. Update `load_displays` (`host/live/displays.rs`) to **always** call `query_compositor_status()` (not only as a fallback when `MonitorCommand::List` fails), and add `SetGpuConfig` to `KylverSettingsHost` (`host/trait_def.rs`) and `InMemorySettingsHost` (`host/in_memory.rs`). In `kylver-settings/src/pages/displays/gpu.rs` (wired through `displays.rs`'s `append_core_sections` and `search_hits`, matching sibling `arrangement.rs`, `lighting.rs`, `hdr.rs`, `selected.rs`):
- Render the **Graphics / Multi-GPU** section (primary GPU selector, secondary presentation mode, dormant secondary toggle, and per-GPU status) **only when `DisplaysSnapshot.gpus.len() > 1`** (matching `is_hdr_controls_visible` in `hdr.rs`). On single-GPU systems the section stays completely hidden.
- **Immediate save (no display-mode revert modal):** Persist `[gpu]` edits immediately via `ControlRequest::SetGpuConfig` (like Night Light, rather than `displays-draft-actions` / the 15 s revert confirmation modal).
- **Restart-required notice & recovery:** Show an inline non-modal notice when saved `primary` differs from the active `PrimaryRender` GPU (e.g., `"Takes effect on next compositor restart"`), label the current live primary clearly, and keep `"auto"` selectable for recovery.
- **Disambiguation:** Label primary-GPU picker options and per-GPU rows with `pci_bus_id` / card suffixes (e.g., `Intel Iris Xe (0000:00:02.0)`) so duplicate-vendor GPUs remain distinguishable.
- **Search gating (per `docs/ui-style-guide/README.md`):** Do **not** append multi-GPU keywords to the unconditional static `SEARCH_KEYWORDS` in `displays.rs`; gate multi-GPU entries in both `pages/displays/search.rs` (`matches_any_meta`) and `displays.rs` (`search_hits`) on `state.displays.gpus.len() > 1` so Enter never jumps to an invisible match.

---

## 4. Cross-GPU Presentation Pipeline (Optimus & Secondary GPUs)

When `slot.gpu_node == rt.primary_node`, rendering uses the existing zero-copy local path (`gbm_swapchain` -> `ScanoutSwapchain` -> `SceneCompositor` -> KMS flip) with zero overhead.

When `slot.gpu_node != rt.primary_node` (e.g., Intel iGPU `R` compositing for a monitor attached to NVIDIA dGPU `D`), `ActiveDrmGpu` selects one of three presentation tiers via a one-time probe per `(R, D)` pair (cached on `ActiveDrmGpu` and re-probed only on `GPU_LOST` or format-polarity change):

```mermaid
flowchart TD
    Start["Secondary Output Needs Composited Frame\n(Render GPU R -> Display GPU D)"] --> T1
    T1{"Tier 1: ZeroCopy\nDirect Cross-GPU DMA-BUF\n(Shared / Linear Modifier)"}
    T1 -->|"R renders directly into\nD-scannable DMA-BUF"| KMS["D KMS Atomic Commit\n(IN_FENCE_FD = R sync_file)"]
    T1 -->|"Import or AddFB2 rejected\n(e.g., NVIDIA VRAM / pitch constraint)"| T2
    T2{"Tier 2: GpuBlit\nLightweight Ash Transfer on D\n(R Linear Staging -> D Tiled VRAM)"}
    T2 -->|"R exports linear staging + sync_file;\nD vkCmdCopyImage -> D GBM slot"| KMS2["D KMS Atomic Commit\n(IN_FENCE_FD = D sync_file)"]
    T2 -->|"D has no Vulkan / render node\n(e.g., DisplayLink / vkms / simpledrm)"| T3
    T3["Tier 3: CpuFallback\nR Readback -> D CpuDumbRing"] --> KMS3["D KMS Commit\n(Dumb Framebuffer)"]
```

### 4.1 Tier 1: `ZeroCopy` (Direct Cross-GPU Linear/Shared DMA-BUF)

Best for Mesa-to-Mesa multi-GPU (Intel + AMD, AMD + AMD) and modern kernels/drivers that support scanning out foreign sysmem linear buffers:

1. **Negotiate shared scanout format:** Intersect `D`'s primary plane `(fourcc, modifier)` set with `R`'s `renderable` `DrmFormatModifier`s, restricting to cross-GPU-safe modifiers (`DRM_FORMAT_MOD_LINEAR` first; vendor-tiled modifiers only if both GPUs share the same vendor and explicitly report compatibility).
2. **Probe both allocation sides once (64×64 test buffer):**
   - **Variant 1A (Display-side allocation):** Allocate a `GBM_BO_USE_SCANOUT | GBM_BO_USE_LINEAR` buffer on `D`'s `GbmDevice`, export its DMA-BUF, and test `ScanoutSwapchain::import_slot` on `R`. If `R` can bind it as `COLOR_ATTACHMENT`, `D` owns the swapchain and `R` renders straight into it.
   - **Variant 1B (Render-side allocation):** Allocate a `DRM_FORMAT_MOD_LINEAR` exportable Vulkan image on `R` (matching `D`'s row-pitch alignment requirements, e.g., 256-byte stride alignment for NVIDIA), export its DMA-BUF, and test `drmPrimeFDToHandle` + `drmModeAddFB2WithModifiers` on `D`.
3. **Frame execution:** Identical single-`vkQueueSubmit` pass on `R`; `R`'s `ExplicitSyncPool` exports a `sync_file` FD passed directly to `D`'s atomic `IN_FENCE_FD` (or awaited before commit if `D` lacks `IN_FENCE_FD`).

### 4.2 Tier 2: `GpuBlit` (Lightweight `VulkanTransferContext` on `D`)

This is the workhorse path for **Intel/AMD iGPU + NVIDIA dGPU Optimus** setups whenever `nvidia-drm` rejects direct scanout of foreign sysmem DMA-BUFs—and it also unlocks **native NVIDIA tiled VRAM scanout, HDR10 (`XR30`/`AB30`), and VRR** on NVIDIA-attached displays.

#### New Quarantined Module in `kylver-gpu`: `crates/kylver-gpu/src/transfer/`

Instead of opening a second `wgpu::Device` or Rune instance—or sharing Rune's `VkInstance`—`kylver-gpu` exposes a tiny, `ash`-only **`VulkanTransferContext`** bound strictly to `D`'s `DrmNodeId`:

- **Dedicated lazy `VkInstance` (eGPU hotplug & RTD3 isolation):** `VulkanTransferContext` creates its **own** `ash::Entry` + `ash::Instance` lazily when a secondary GPU wakes into `Active` (and selects `Tier 2: GpuBlit`), and destroys both `ash::Device` and `ash::Instance` when `D` returns to `Dormant` or is removed. Because Vulkan caches physical devices at `VkInstance` creation time, a dedicated instance guarantees hotplugged Thunderbolt eGPUs appear immediately in `vkEnumeratePhysicalDevices` and unplug/replug cycles never leave stale PCI state inside Rune's shared `VkInstance`. Promote `VULKAN_INIT_LOCK` in `crates/kylver-gpu/src/device.rs` to a `pub(crate) fn with_vulkan_init_lock` helper (guarding against the NVIDIA `vkDestroyDevice` / pipeline creation race; keeping test `GPU_TEST_GUARD` strictly ordered *before* `VULKAN_INIT_LOCK` and never re-entering the non-reentrant `std::sync::Mutex` from `Drop` while already held). Add an explicit `Drop` / guarded old-context destruction path for `VulkanHostContext::recreate` so teardown is serialized consistently. On `VK_ERROR_DEVICE_LOST` or hot-unplug, skip `vkQueueWaitIdle` (matching `ExplicitSyncPool::reset_for_gpu_lost`) before destroying handles to avoid stalling on a dead PCIe link.
- **Zero `wgpu` / zero Rune overhead:** Opens a minimal `ash::Device` matched via `VK_EXT_physical_device_drm` (`VulkanAdapterPolicy::ExactDrmNode`) with a single queue supporting `TRANSFER` (preferring `GRAPHICS | TRANSFER` so `vkCmdBlitImage` is available as a format-conversion fallback) and the Linux interop extensions (reusing `collect_supported_interop_extensions` logic in `crates/kylver-gpu/src/device/extensions.rs`): `VK_EXT_physical_device_drm`, `VK_KHR_external_memory_fd`, `VK_EXT_external_memory_dma_buf`, `VK_EXT_image_drm_format_modifier`, `VK_KHR_image_format_list` (required alongside `VK_EXT_image_drm_format_modifier` on VK 1.1), `VK_EXT_queue_family_foreign`, `VK_KHR_external_semaphore_fd`, `VK_KHR_external_fence_fd` (plus `VK_KHR_external_{memory,semaphore,fence}` on pre-1.1).
- **Format & usage probing before tier selection:** Extend `crates/kylver-gpu/src/device/modifiers.rs` (or a dedicated probe in `transfer/`) to query `TRANSFER_SRC`, `TRANSFER_DST`, `BLIT_SRC`, and `BLIT_DST` via `vkGetPhysicalDeviceFormatProperties2` for the chosen `(fourcc, modifier)` rather than assuming `COLOR_ATTACHMENT` / `SAMPLED_IMAGE` implies transfer/blit support.
- **Two cached buffer sets per secondary output slot:**
  1. **Render-side staging ring (`CrossGpuStagingRing`, 2–3 slots on `R`):** Dedicated `CrossGpuStagingSlot` allocator in `crates/kylver-gpu/src/transfer/` (leaving `DmabufPanelTarget` focused on `MemfdPanelHost`'s `DEVICE_LOCAL` `Rgba8Unorm` path). Reuses `format_table.rs` while respecting `SWAP_RB_ONLY_COLOR_CAPS` (`VUID-VkImageViewCreateInfo-usage-02274`): prefer non-swapped `AB30`/`XB30` when both `R` and `D` accept them (avoiding `MUTABLE_FORMAT` completely), and whenever `VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT` is required for `XR30`/`AR30`, verify `TRANSFER_SRC` on **both** `A2R10G10B10` and `A2B10G10R10` before wrapping as `wgpu::Texture` (`COLOR_ATTACHMENT | TRANSFER_SRC`). Allocated as `R`-owned `DRM_FORMAT_MOD_LINEAR` exportable DMA-BUF images in host/GTT-accessible memory with **256-byte-aligned explicit row pitch** via `VkImageDrmFormatModifierExplicitCreateInfoEXT` (`pPlaneLayouts[i].size = 0`, matching Vulkan spec rules; falling back to `D`-side host-visible allocation if `R`'s driver rejects explicit `row_pitch` in `vkCreateImage`).
  2. **Display-side scanout swapchain (`D`'s `gbm_swapchain`):** Allocated on `D`'s `GbmDevice` with `GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT` using `D`'s **native tiled modifiers** (e.g., `Modifier::Nvidia_16bx2_block_four_gob`) for optimal scanout bandwidth, VRR, and HDR10 support. Each GBM slot's exported DMA-BUF is imported once and cached by `slot_key` (`fb_handle`) inside `VulkanTransferContext` as a `VkImage` (`TRANSFER_DST`), tracking an explicit `initialized: bool` flag and **per-slot damage age** across the swapchain ring.
- **Per-frame pipelined execution (zero CPU stalls & strict Vulkan safety invariants):**
  1. **Staging reuse guard & `R` foreign-queue acquire (preventing PCIe read/write races):** Before `R` renders frame `N+1` into staging slot `S_i`, `R` MUST confirm `S_i`'s previous `d_done_sync_fd` has already signaled (`poll(0)` ready — requires adding `rustix = { workspace = true, features = ["event"] }` to `crates/kylver-gpu/Cargo.toml`) **or** import `d_done_sync_fd` into `R`'s `ExplicitSyncPool` as a Vulkan wait semaphore for that frame's `vkQueueSubmit`. If `poll(0)` returns `POLLERR` / `POLLHUP` or `D` hit `DEVICE_LOST` / unplug, invalidate and drop `S_i` instead of importing a dead FD into `R`'s `ExplicitSyncPool`. On `R`, issue a foreign-queue acquire barrier on `S_i` (`UNDEFINED -> COLOR_ATTACHMENT_OPTIMAL`, `VK_QUEUE_FAMILY_FOREIGN_EXT -> local_qf`) before rendering.
  2. `R` runs `SceneCompositor` into `S_i` (with damage tracking preserved on `R`), issues a foreign-queue **release** barrier on `S_i` (`COLOR_ATTACHMENT_OPTIMAL -> GENERAL`, `local_qf -> VK_QUEUE_FAMILY_FOREIGN_EXT`) so L2/LLC/compression caches flush cleanly before PCIe reads, and exports `r_done_sync_fd` from `R`'s `ExplicitSyncPool`. Client release points (`wp_linux_drm_syncobj_v1`) attach to `r_done_sync_fd` immediately—clients on `R` never wait for `D`'s copy or VBlank.
  3. `D`'s `VulkanTransferContext` submits one pooled command buffer:
     - Wait semaphore: import `r_done_sync_fd` (`VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT`, temporary import). **Failure cleanup:** if `vkQueueSubmit` fails *after* `TEMPORARY` import succeeded, destroy that semaphore immediately rather than returning it to the idle pool with a dangling payload. Handle `raw_fd == -1` as already signaled.
     - Foreign-queue acquire barriers on `S_i` (`GENERAL -> TRANSFER_SRC_OPTIMAL`) and destination `G_j`:
       - **Layout & per-slot buffer age rule:** Use `VK_IMAGE_LAYOUT_UNDEFINED -> TRANSFER_DST_OPTIMAL` **only** when `G_j` is newly allocated, resized, or invalidated (which forces a full-frame copy). On every subsequent incremental update, **always** transition from `VK_IMAGE_LAYOUT_GENERAL -> TRANSFER_DST_OPTIMAL` (transitioning from `UNDEFINED` legally discards tiled/compressed contents on NVIDIA and AMD!) and copy the **union of damage rectangles since `G_j` itself was last written** across the 2–3 swapchain slots—not merely the previous frame's damage.
     - Copy command (`vkCmdCopyImage` vs. `vkCmdBlitImage`):
       - **Exact 10-bit channel layout rule for HDR10:** Because `vkCmdCopyImage` is a raw bit copy with no channel swizzle, require `S_i` and `G_j` to share the exact same fourcc (`XR30` → `XR30`, `XB30` → `XB30`, or `AB30` → `AB30`) so red and blue never swap. Only fall back to `vkCmdBlitImage` (on a `GRAPHICS`-capable queue) if `R` and `D` share no identical 10-bit channel ordering; when blitting from opaque `XR30` (undefined 2-bit `X` channel), target opaque `XB30` or explicitly force alpha to `1.0` so garbage `X` bits never corrupt alpha.
     - Foreign-queue release barriers (`TRANSFER_SRC_OPTIMAL -> GENERAL`, `TRANSFER_DST_OPTIMAL -> GENERAL`).
     - Export `d_done_sync_fd` via exportable fence / `VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT` and store a dup on `S_i` for the Step 1 reuse guard.
  4. `D` submits atomic KMS page-flip with `primary_fb = G_j` and `IN_FENCE_FD = d_done_sync_fd` (retaining `G_j` in `PresentedFrame` until `D`'s VBlank completes, while `S_i` becomes eligible for Step 1 pipelined reuse as soon as `d_done_sync_fd` is attached). Whenever `IN_FENCE_FD` cannot be attached—including `!slot.supports_in_fence`, `submit_unified_modeset_commit` (`hdr/commit.rs`, which always passes `None` on `ALLOW_MODESET`), legacy async flips (`crates/kylver-compositor/src/presentation.rs`), or `poll_fd_ready` timeout—wait on **`D`'s `d_done_sync_fd` / completion fence**, **never** `wait_wgpu_idle(rt)` (which only drains `R`).

### 4.3 Tier 3: `CpuFallback` (Universal Compatibility)

If `D` has no Vulkan render node (`evdi` / `udl` DisplayLink USB adapters, `simpledrm`, `vkms`) or both `ZeroCopy` and `GpuBlit` fail at runtime:

- Fall back cleanly to the existing `render_composited_cpu_fallback_frame_for_slot` path (`crates/kylver-compositor/src/backend/drm/render_cpu.rs`), allocating `CpuDumbRing` on `D`'s `drm_fd` and reading back pixels from `R`'s `ScanoutCpuFallback`.
- Automatically disable HDR on `CpuFallback` outputs (matching existing single-GPU fail-closed SDR behavior).

### 4.4 Explicit Sync & Per-Output KMS Features Across GPUs

- **Global `wp_linux_drm_syncobj_manager_v1`:** Always initialize `DrmSyncobjState` with `R`'s `drm_fd` (or `R`'s render node FD), verifying `supports_syncobj_eventfd`. Keep `handle_session_activate`'s `rt.state.update_drm_syncobj_device(rt.primary_gpu().drm_fd.clone())` (`session_events.rs`; previously `rt.drm_fd.clone()` before handles move into `ActiveDrmGpu`) strictly pointing at `R`'s `drm_fd` (invariant across secondary GPU hotplug). Because kernel `drm_syncobj` FDs wrap device-independent `dma_fence` objects, timelines created by NVIDIA/AMD/Intel clients import and transfer seamlessly regardless of which GPU rendered the client.
- **Direct Scanout release-point lifetime & teardown safety:** Currently `finalize_direct_scanout_slot` (`crates/kylver-compositor/src/backend/drm/direct_scanout.rs`) drops the surface's `SurfaceSyncPoints` immediately upon submit. Move `release_point` out of `take_surface_sync_points` (so `StoredSurfaceSyncPoints` sets `owns_release = false` and never prematurely releases on the next client commit) into a small RAII guard struct `DirectScanoutRelease(Option<DrmSyncPoint>)` stored inside `PresentedBuffer::DirectScanout` (matching `StoredSurfaceSyncPoints` in `syncobj/surface.rs`, because Rust cannot implement `Drop` on a single enum variant and Smithay `0.7.1`'s `DrmSyncPoint::signal(&self)` borrows `&self`). Calling `self.0.take()` before `.signal()` guarantees exactly-once signaling when the *next* VBlank retires `current_frame`, on `Drop`, and during explicit drain in `handle_session_pause`, output unplug/teardown, secondary GPU removal, and `GPU_LOST` / `DEVICE_LOST`—so a client waiting on its release timeline never wedges or double-signals.
- **Hardware cursors, CTM/gamma, VRR, and HDR on secondary GPUs:**
  - `DrmHardwareCursor` allocates dumb/cursor BOs on `D`'s `drm_fd`, so hardware cursors run natively on secondary GPUs with zero cross-GPU copies.
  - `DrmCtmController`, `DrmGammaController`, `DrmVrrController`, `DrmHdrController`, and `DrmContentTypeController` issue DRM ioctls directly on `D`'s `DrmDevice` and work identically on secondary GPUs.
  - Overlay panel promotion (`ensure_panel_overlay_framebuffer`) runs on `D` only when `D`'s `framebuffer_from_dmabuf` accepts `MemfdPanelHost`'s linear DMA-BUF (cached per `(DrmNode, PanelId)`); otherwise it gracefully declines overlay promotion and falls back to composited rendering on `R`.

---

## 5. Client Offload, Per-Surface `DmabufFeedback` & Capture

### 5.1 Default Feedback & Cross-GPU PRIME Compatibility

In `crates/kylver-compositor/src/syncobj/dmabuf.rs`:

- Keep `main_device = R.render_node.dev_id()` so standard Wayland and XWayland apps render on `R` (keeping the dGPU asleep on Optimus laptops).
- Ensure `vulkan_dmabuf_formats()` always includes `DRM_FORMAT_MOD_LINEAR` for standard 8-bit and 10-bit formats when supported by `R`'s Vulkan driver. When a user launches an app on the dGPU (`__NV_PRIME_RENDER_OFFLOAD=1` / `prime-run` / `DRI_PRIME=1`), Mesa/NVIDIA WSI observes `main_device != client_gpu` and selects `DRM_FORMAT_MOD_LINEAR` from the default feedback table so `R` can import and sample the client's frames directly via `DmabufImportCache`.

### 5.2 Per-Surface `zwp_linux_dmabuf_feedback_v1`

Add a pure feedback planner (`plan_surface_dmabuf_feedback`) and per-surface feedback updates in `kylver-compositor` (using Smithay 0.7's `SurfaceDmabufFeedbackState::from_states` and `SurfaceDmabufFeedbackState::set_feedback`, which cleanly no-op when a client has not bound `get_surface_feedback`):

| Surface Situation | `main_device` | Preferred Tranches | Effect |
| --- | --- | --- | --- |
| Windowed / normal surface on any output | `R.render_node` | Tranche 0: `R.render_node` (`R` sampleable formats incl. `LINEAR`) | Desktop apps stay on iGPU; `prime-run` apps export `R`-sampleable linear DMA-BUFs. |
| Fullscreen scanout-eligible surface on **primary** GPU `R` output (no active capture, no compositor shader override) | `R.render_node` | Tranche 0 (`Scanout`): `R.render_node` (`R` primary plane ∩ `R` sampleable)<br>Tranche 1 (fallback): `R.render_node` (`R` sampleable) | Existing single-GPU Direct Scanout behavior, now per-output accurate when monitors have different plane capabilities. |
| Fullscreen scanout-eligible surface on **secondary** GPU `D` output (no active capture, no compositor shader override) | `R.render_node` | Tranche 0 (`Scanout`): `D.render_node` (`D` primary plane formats **restricted to `Fourcc`s present in `R`'s `default_feedback`**, keeping `D`'s native NVIDIA tiled modifiers!)<br>Tranche 1 (fallback): `R.render_node` (`R` sampleable formats incl. `LINEAR`) | A `prime-run` game on an NVIDIA-wired monitor allocates native NVIDIA VRAM tiled buffers and hits **zero-copy Direct Scanout on `D`** (full VRR, async flip, HDR10). Restricting Tranche 0 `Fourcc`s to `R`'s `default_feedback` map avoids Smithay `0.7.1`'s `DmabufParamsData::create_dmabuf` `InvalidFormat` protocol error (which validates `Fourcc` against `default_feedback`, not `Modifier`). A non-offloaded iGPU app ignores Tranche 0 (cannot allocate on `D`) and cleanly uses Tranche 1. |
| Active capture / overlay / un-fullscreen / moved off `D` | `R.render_node` | Remove `D` scanout tranche (revert to default / `R` feedback) | Client renegotiates `R`-sampleable buffers on the next frame so `SceneCompositor` and `kylver-portal` can sample it cleanly. |

**Avoiding Swapchain Thrashing on Transient Shell Overlays (Volume OSD / Notifications):**

A naive 100 ms hysteresis still causes a 2-second volume OSD or toast over a fullscreen game on `D` to drop Tranche 0, force the game to recreate its entire Vulkan swapchain into linear memory, and recreate it again 2 seconds later. Prevent this with a two-step strategy:

1. **Hardware overlay plane first:** Attempt to promote transient OSD/notification panels onto `D`'s hardware overlay plane (`ensure_panel_overlay_framebuffer` on `D`), keeping zero-copy Direct Scanout and Tranche 0 completely intact.
2. **Keep Tranche 0 alive during short overlays:** When hardware overlay promotion is unavailable (e.g., blurred backdrop or no free overlay plane on `D`), **retain Tranche 0** while the surface remains fullscreen on `D` and route composited frames through `D`'s synced reverse linear copy helper (`copy_foreign_client_to_linear`, Section 5.3). Only revoke Tranche 0 on structural transitions: leaving fullscreen, activating capture/recording on `D`'s output, entering Overview / workspace switch, moving off `D`, or sustained opaque modal occlusion.

### 5.3 Non-Compliant Foreign Client Buffers & Synced Reverse Copy

Some clients either ignore `linux-dmabuf-feedback`, submit legacy implicit-modifier buffers, or are still draining 1–2 in-flight tiled frames right after `surface_feedback` changes (or during transient OSD compositing above):

1. **Permissive `dmabuf_imported` validation (`DRM_FORMAT_MOD_INVALID` preserved):** Because `DmabufHandler::dmabuf_imported` runs at `wl_buffer` creation (before `wl_surface.attach`), validate explicit modifiers against the union of `R`'s sampleable formats and any active `D`'s scanout formats, while **continuing to permit `DRM_FORMAT_MOD_INVALID`** for legacy and XWayland clients that rely on implicit modifiers.
2. **Explicitly synchronized reverse `D -> R` copy (`VulkanTransferContext::copy_foreign_client_to_linear`):** Whenever a surface attaches a `D`-tiled DMA-BUF that `R`'s `DmabufImportCache` cannot sample directly while `D` has an active `VulkanTransferContext` (and `R` supports DMA-BUF import/export rather than software `llvmpipe`):
   - Maintain a small per-surface / per-output linear staging pool (resized on resolution/format change, evicted on surface destroy or `Dormant` teardown, guarded by `r_done_sync_fd` so `D` never overwrites staging while `R` is still sampling it).
   - Export `client_acquire_sync_fd` once per commit (never double-waited by both `D` and `R`).
   - `D` waits on the client's `acquire_sync_fd` (if explicit sync is present), copies the tiled client buffer into a 256-byte-aligned `DRM_FORMAT_MOD_LINEAR` staging buffer (matching fourcc), and exports `d_copy_done_sync_fd`.
   - `R` imports `d_copy_done_sync_fd` into `R`'s `ExplicitSyncPool` as a wait semaphore before `SceneCompositor` samples the linear copy (preventing half-copied transition frames).
   - The client's `release_point` attaches to `d_copy_done_sync_fd` so the client can reuse its VRAM buffer as soon as `D`'s copy completes.
3. **Late foreign buffer attached after `D` disappears or enters `Dormant` (or when `R` is software / `D` lost device):** Log once, revoke Tranche 0 / re-send default feedback, skip updating the surface texture (retaining the last good buffer or drawing a placeholder), and immediately signal the client's `release_point` (so `PendingReleaseSyncQueue` never wedges waiting on a dropped GPU).

### 5.4 Capture, ScreenCast & Recording Interplay

- **Zero cross-GPU capture penalty on composited frames:** Because `SceneCompositor` always renders every output's scene on `R`, `kylver-portal` continues allocating capture DMA-BUFs on `R`'s `capture_dmabuf_dev_t` (advertised from `crates/kylver-compositor/src/state/gpu_resources.rs` and `image_capture/buffer.rs`; `crates/kylver-portal/src/dmabuf_pool/descriptor.rs` resolves the advertised `dev_t` via `resolve_render_node_for_dev_t`). Capturing a monitor wired to the NVIDIA dGPU works identically to capturing an iGPU monitor.
- **Direct Scanout + Capture:** When `ext-image-copy-capture-v1`, `zwlr_screencopy_v1`, or recording is active on an output owned by `D`, suppress `D`'s per-surface `Scanout` feedback tranche so fullscreen dGPU clients immediately deliver `R`-sampleable buffers to the capture pipeline.
- **Recording encoder selection (`crates/kylver-compositor/src/capture/recording/ffmpeg.rs`, `recording.rs`, `worker.rs`):** Stop probing `/dev/nvidia0` unconditionally and replace all five hardcoded `"/dev/dri/renderD128"` references (VAAPI probing and `-vaapi_device`) with `R`'s actual render node path. Skip VAAPI probing when `R` is software/headless or lacks a render node; prefer VAAPI on `R`'s render node (when `R` is Intel/AMD) and fall back to `libx264`/`libx265` (never `/dev/nvidia0`, and without permanently caching a failed VAAPI encoder) if VAAPI fails at runtime. Only select `*_nvenc` when `R` is NVIDIA or the user explicitly configures hardware encoder preference—preventing screen recording on battery from waking a sleeping NVIDIA dGPU.

---

## 6. Power Management (RTD3 `D3cold`), Hotplug & eGPU Lifecycle

### 6.1 Dormant Secondary GPU Policy (Optimus `D3cold`)

On an Optimus laptop with nothing plugged into the NVIDIA HDMI/USB-C ports:

1. **Startup:** `discover_seat_gpus` reads `/sys/class/drm/cardX-*/status` (cached `READ_ONCE(connector->status)` in `drm_sysfs.c`—safe for `D3cold`, zero hardware reprobe). If secondary GPU `D` has zero connected connectors and `allow_dormant_secondary = true`, register `D` in `rt.gpus` as `DrmGpuLifecycle::Dormant` **without** opening `/dev/dri/cardX`, `GbmDevice`, or `VulkanTransferContext`.
2. **Hotplug wake (`UdevEvent::Changed` / `Added`) & `non-desktop` HMD guard:** On `UdevEvent::Changed` for a `Dormant` GPU, re-check cached sysfs `/sys/class/drm/cardX-*/status` first and **do nothing** if zero connectors read `"connected"` (closing `/dev/dri/cardX` on `nvidia-drm` teardown can emit a trailing `change` uevent; without this guard it creates an open→close→uevent→open wake loop). When any connector reads `"connected"`, open `D` via `rt.session.open(...)` and query KMS connector properties (including the immutable `"non-desktop"` DRM property, which is not exposed in sysfs):
   - If **every** connected connector on `D` has `non-desktop == 1` (e.g., a VR headset waiting for DRM lease), do not initialize `GbmDevice` or `VulkanTransferContext`—close `D` immediately and drop back to `Dormant` (or leave unconfigured) so the dGPU can return to `D3cold`.
   - Otherwise, create `DrmDevice` + `GbmDevice` (if supported), register its `DrmDeviceNotifier` into `calloop`, probe its `CrossGpuPresentationTier` (lazily creating `VulkanTransferContext` with its own dedicated `ash::Instance` only if `Tier 2: GpuBlit` is selected), and run `reconcile_drm_outputs_for_gpu(rt, gpu_node, true)`.
3. **Return to `Dormant` on unplug:** When the last connected desktop output on secondary GPU `D` disconnects:
   - Immediately tear down its `DrmOutputSlot` (migrating windows via Model A bookmarks per [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md#51-workspaces-on-unplug--reconnect-model-a), firing `DirectScanoutRelease`) and clear its CRTCs atomically.
   - Start `empty_since = Some(Instant::now())` and arm an explicit `calloop::timer::Timer` for `dormant_teardown_delay_ms` (default 5000 ms; `event_loop.rs` has no periodic teardown timer when idle). Cancel the timer immediately if any connector reconnects during the delay window. When the timer fires with zero connected desktop connectors on `D`, remove `D`'s entry (including cloned `DrmDeviceFd` and `Option<GbmDevice<DrmDeviceFd>>`) from `DrmValidatorSnapshot`, remove `D`'s `DrmDeviceNotifier` token via `loop_handle.remove(notifier_token)`, drop `VulkanTransferContext` (destroying its dedicated `ash::Device` and `ash::Instance`), `client_fb_cache`, `overlay_fb_cache`, `exporter`, `gbm`, `drm`, and `drm_fd`, and transition `D` back to `DrmGpuLifecycle::Dormant`.
   - The kernel's PCIe runtime PM now sees zero open handles on `D` and transitions the NVIDIA dGPU cleanly back into `D3cold` (~0 W).

### 6.2 VT Switching (`PauseSession` / `ActivateSession`) & S3 Resume

- **`handle_session_pause`:** Iterate over every `Active` GPU in `rt.gpus`—pause all output slots, explicitly signal/drain any parked `DirectScanoutRelease` handles, clear `client_fb_cache` and `overlay_fb_cache`, and call `gpu.drm.pause()`. Keep `Dormant` GPUs dormant.
- **`handle_session_activate`:**
  - Keep `rt.state.update_drm_syncobj_device(rt.primary_gpu().drm_fd.clone())` targeting `R`'s `drm_fd` (updating the current `rt.drm_fd.clone()` calls in `session_events.rs` and `render.rs`).
  - Activate every `Active` GPU (`gpu.drm.activate(true)`) and **force a KMS connector reprobe (`get_connector(handle, true)`) on every already-`Active` secondary GPU**—if an external monitor was unplugged during S3 suspend, `nvidia-drm` frequently skips the hotplug uevent on wake, so a forced reprobe is required to start `empty_since` and allow the dGPU to return to `D3cold` instead of staying pinned in `D0`.
  - Re-scan sysfs `status` across `Dormant` GPUs (in case a display was plugged into the dGPU while on another VT or during S3 sleep) to wake any newly connected secondary GPUs, and reconcile + restore outputs across all active GPUs.
  - Because `nvidia-drm` may invalidate Vulkan device contexts across S3 suspend, `VulkanTransferContext` must catch `VK_ERROR_DEVICE_LOST` on the first post-S3 submit and execute isolated secondary recovery without disturbing `R`.

### 6.3 eGPU Removal & Isolated `GPU_LOST` Recovery

- **Secondary GPU removal (`UdevEvent::Removed { device_id }`):**
  - If `device_id` belongs to a secondary GPU: tear down all `DrmOutputSlot`s and `overflow_connectors` belonging to that `DrmNode` (clearing `slot.pending_frame` and `slot.current_frame`, firing `DirectScanoutRelease`, discarding `PendingPresentationFeedbacks` when removal arrives before `VBlank`, and preserving windows via Model A return-home bookmarks or zero-output limbo), remove `D`'s entry (including cloned `DrmDeviceFd` and `Option<GbmDevice<DrmDeviceFd>>`) from `DrmValidatorSnapshot`, call `loop_handle.remove(notifier_token)` for its `DrmDeviceNotifier`, drop its `ActiveDrmGpu`, and remove the entry from `rt.gpus`. Update `teardown_drm_session` (`startup.rs`) so shutdown resets each output slot against its *own* `ActiveDrmGpu.drm`. Primary GPU outputs continue rendering uninterrupted.
- **Secondary `VulkanTransferContext` `DEVICE_LOST`:**
  - Isolate recovery to that secondary GPU: skip `vkQueueWaitIdle` when `device_lost` is already observed, clear its imported staging/scanout image caches, recreate its `VulkanTransferContext` (via `with_vulkan_init_lock`), and fall back to `CpuFallback` if recreation fails—without resetting the primary `VulkanHostContext` or flickering primary-GPU monitors.
- **Primary GPU `GPU_LOST`:**
  - In `recover_drm_gpu_lost` (`backend/drm/render.rs`), drain/wait any in-flight `D` transfers referencing `R`'s old `CrossGpuStagingRing` and evict `D`'s imported staging `VkImage` cache entries **before** `rt.scene.reset_for_gpu_lost` destroys `R`'s old `VkDevice`. Then recreate primary `VulkanHostContext`, re-export fresh `CrossGpuStagingRing` slots, re-advertise `zwp_linux_dmabuf_v1` + per-surface feedback, and notify shell/rune clients.
- **Primary GPU hot-removal (e.g., user forced an eGPU as primary and unplugged it):**
  - Log a high-severity error and either trigger fail-safe recovery onto a surviving hardware/software Vulkan GPU (rebuilding `VulkanHostContext`, `StageBSceneHost`, `MemfdPanelHost`, `ExplicitSyncPool`, and re-advertising `dmabuf`/`syncobj`) or exit cleanly so systemd restarts `kylver.service` onto the remaining built-in GPU.

### 6.4 Discrete-GPU App Offload Launching

Outside the compositor GPU core (in `kylver-shell-core` / `kylver-shell-ui` / `kylver-services` / `kylverctl`), expose discrete-GPU offload launching when multiple render-capable GPUs are present (`gpus.len() > 1`, read from `CompositorSnapshot.gpus` in the shell snapshot along with the secondary GPU's vendor/PCI bus ID):

- Parse the Freedesktop Desktop Entry key `PrefersNonDefaultGPU=true` (net-new `prefers_non_default_gpu` field on `DesktopEntry<'a>` in `crates/kylver-services/src/launcher/apps.rs` and `DesktopApp` in `crates/kylver-services/src/launcher/model.rs`).
- Show a `"Launch on Discrete GPU"` action in the launcher context menu (`crates/kylver-shell-ui/src/start_menu/view/context.rs` `populate_context_menu` and `start_menu/state/context_menu.rs`; hidden on single-GPU systems), passing offload env overrides through `WaylandEvent::LaunchDesktopApp` (`crates/kylver-shell-core/src/wayland/events.rs`, `manager.rs`) into `spawn_desktop_app` (`crates/kylver-services/src/launcher/mod.rs`), alongside a net-new `kylverctl launch --gpu dgpu` subcommand (`Command::Launch` in `crates/kylverctl/src/cli.rs`).
- Inject vendor-appropriate offload environment variables for the detected non-primary GPU:
  - NVIDIA dGPU: `__NV_PRIME_RENDER_OFFLOAD=1`, `__GLX_VENDOR_LIBRARY_NAME=nvidia`, `__VK_LAYER_NV_optimus=NVIDIA_only`, `__NV_PRIME_RENDER_OFFLOAD_PROVIDER=NVIDIA-G0`.
  - Mesa dGPU (AMD/Intel): `DRI_PRIME=pci-0000_01_00_0` (using the exact PCI bus ID of the secondary GPU rather than ambiguous `DRI_PRIME=1`).

---

## 7. Diagnostics, IPC & NVIDIA Guardrails

### 7.1 `kylver-protocol` & `kylverctl status`

Extend `CompositorSnapshot` (`crates/kylver-protocol/src/ipc/gpu.rs` re-exported from `ipc.rs` so the 2,026-line `ipc.rs` stays focused) with `gpus: Vec<GpuSummary>` and `gpu_config: GpuConfig`, add `ControlRequest::SetGpuConfig(GpuConfig)` returning the persisted `GpuConfig`, and add `gpu_pci_slot: Option<String>` and `direct_scanout_hits: u64` (cumulative count for telemetry and Direct Scanout verification) to `OutputSummary`:

```rust
pub struct GpuSummary {
    pub card_path: String,               // e.g., "/dev/dri/card0"
    pub render_path: Option<String>,     // e.g., "/dev/dri/renderD128"
    pub pci_bus_id: Option<String>,      // e.g., "0000:00:02.0"
    pub driver: String,                  // e.g., "i915", "xe", "amdgpu", "nvidia-drm"
    pub adapter_name: Option<String>,    // e.g., "Intel(R) Iris(R) Xe Graphics"
    pub role: GpuRole,                   // PrimaryRender | SecondaryDisplay | Dormant
    pub presentation_tier: Option<String>, // "local" | "zero-copy" | "gpu-blit" | "cpu-fallback"
    pub explicit_sync: bool,
    pub connected_outputs: Vec<String>,
}
```

### 7.2 `kylverctl doctor` Multi-GPU & NVIDIA Checks

Extend `crates/kylverctl/src/doctor/hardware_seat.rs` with actionable, hermetic (sysfs-injectable) checks by adding `pub sys_dir: PathBuf` (defaulting to `/sys`) to `DoctorContext` in `crates/kylverctl/src/doctor.rs` (updating test fixtures in `doctor/tests.rs` and `tests/mod.rs`):

1. **`hardware_seat.nvidia_modeset`:** When `nvidia-drm` is loaded (`/sys/module/nvidia_drm` exists), verify `/sys/module/nvidia_drm/parameters/modeset` reads `Y` (or `1`). On `N`/`0`, emit `CheckStatus::Fail` with remediation (`nvidia-drm.modeset=1` kernel parameter / modprobe config).
2. **`hardware_seat.multi_gpu_topology`:** Report every detected DRM card (`cardX` -> `renderDY`, PCI bus ID, driver, `boot_vga`, PCIe `power/runtime_status` such as `suspended` vs `active`, and `/sys/class/drm/cardX/device/power_state` showing `D0` vs `D3cold` directly), and flag missing Vulkan ICDs for any present hardware vendor (e.g., Intel card present without `vulkan-intel`, or NVIDIA card present without `nvidia-utils`).
3. **`hardware_seat.nvidia_explicit_sync`:** When `nvidia-drm` is detected, warn if the driver version (from `/sys/module/nvidia/version`) is below `555` (pre-explicit-sync), explaining expected flickering risks and upgrade guidance.
4. **`hardware_seat.secondary_fbdev`:** Check `/sys/module/nvidia_drm/parameters/fbdev` and whether a `/dev/fb*` framebuffer console (`fbcon`) is bound to any secondary card (`/sys/class/graphics/fb*/device`). When `fbcon` attaches to a secondary GPU, warn with remediation—an active framebuffer console binding on a secondary card can block `D3cold` even after `kylver` closes every handle cleanly.

---

## 8. Implementation Order & Crate Boundaries

Each deliverable below can land, compile, and pass `mise run check` independently without regressing single-GPU setups:

| Order | Deliverable | Primary Crates / Files |
| --- | --- | --- |
| 1 | **Layer-0 GPU Policy, Identity & Adapter Selection** — `GpuConfig` (`[gpu]` section in `monitors.toml` via `MonitorsFile`, omitted when default), CLI/env overrides (`--primary-gpu`, `--drm-devices`, `KYLVER_PRIMARY_GPU`, `KYLVER_DRM_DEVICES`), `MonitorIdentity.gpu_pci_slot` (plus `select_unique_key` / `guard_empty_edid` and `connectors.rs` struct literals), zero-Vulkan sysfs `discover_seat_gpus` + pure `select_primary_render_gpu -> Option<usize>` cascade in `kylver-core/src/gpu_policy.rs`, `VulkanAdapterPolicy` (plus `adapter.rs` test updates), and `kylverctl doctor` multi-GPU / `nvidia-drm.modeset=1` / `power_state` / `fbdev` checks (with injectable `DoctorContext.sys_dir` and test fixtures). | `crates/kylver-tokens/`, `crates/kylver-core/src/gpu_policy.rs`, `crates/kylver-gpu/src/device/`, `crates/kylver-compositor/src/{monitors.rs,backend/drm/connectors.rs}`, `crates/kylver/`, `crates/kylverctl/src/{doctor.rs,doctor/,tests/mod.rs}` |
| 2 | **Multi-DRM-Device `DrmRuntime` & Hotplug Lifecycle** — Extract `gpu_state.rs` (`DrmGpuMetadata`, `DrmGpuSlot`, `DrmGpuLifecycle`, `ActiveDrmGpu` with optional `gbm`/`exporter`, `drain_gpu_evictions`) and pure Elm-style `gpu_lifecycle.rs` reducer (`(GpuLifecycleState, GpuEvent) -> (GpuLifecycleState, Vec<GpuEffect>)`); refactor `DrmRuntime` to keep `outputs`/`explicit_sync`/`scene`/`panel_host` before `gpus`, make `DrmOutputSlot.gbm_swapchain` and `OutputSlotDevices.gbm` optional, scope `crtc_to_output` by `(DrmNode, crtc::Handle)`, per-GPU `client_fb_cache` / `overlay_fb_cache` / `exporter`, per-`DrmNode` `DrmValidatorSnapshot` (evicting `D` on `Dormant`/removal) and `set_hdr_capability_resolver`, full `UdevEvent::{Added,Changed,Removed}` support with wake-loop guard, `calloop::timer::Timer` debounce teardown in `event_loop.rs`, `non-desktop` HMD guard, VT pause/activate with forced KMS reprobe on active secondary GPUs, `rt.primary_gpu().drm_fd` updates, per-GPU `teardown_drm_session`, and `CpuFallback` presentation on secondary GPUs (immediately making secondary-GPU monitors & DisplayLink work end-to-end). | `crates/kylver-compositor/src/backend/drm/{gpu_state,gpu_lifecycle,runtime,startup,event_loop,connectors,session_events,outputs_reconcile,output_changes,render,render_cpu,direct_scanout,dpms_lid,gamma,cursor_sync,input,hdr/validator,hdr/commit}.rs`, `crates/kylver-compositor/src/presentation.rs` |
| 3 | **Cross-GPU Zero-Copy & `VulkanTransferContext` (`GpuBlit`)** — Add `crates/kylver-compositor/src/backend/drm/cross_gpu.rs` and modular `crates/kylver-gpu/src/transfer/{mod,context,staging,blit,probe}.rs` (`CrossGpuStagingRing` with 256-byte linear pitch alignment, `TRANSFER_SRC`/`TRANSFER_DST`/`BLIT_SRC`/`BLIT_DST` probing, `pPlaneLayouts[i].size = 0`, `SWAP_RB_ONLY_COLOR_CAPS` compliance, and `D`-heap fallback; quarantined `ash`-only `VulkanTransferContext` with its own lazy dedicated `VkInstance` under `with_vulkan_init_lock`, `rustix` `"event"` feature in `kylver-gpu/Cargo.toml`, `VK_EXT_physical_device_drm` + conditional `VK_KHR_image_format_list` + `VK_EXT_queue_family_foreign`), per-`(R, D)` tier probing (`ZeroCopy` -> `GpuBlit` -> `CpuFallback`), `R` and `D` foreign-queue acquire/release barriers, `GENERAL` layout + per-slot buffer age damage tracking, exact 10-bit fourcc matching (`XR30`/`XB30`/`AB30`) with opaque-safe `vkCmdBlitImage` fallback, `d_done_sync_fd` wait guard + `POLLERR`/`POLLHUP` handling before `S_i` reuse, `D`-side wait on non-`IN_FENCE_FD`/`ALLOW_MODESET`/timeout paths, explicit `sync_file` chaining into `D`'s `IN_FENCE_FD`, and isolated secondary-GPU `DEVICE_LOST` recovery. | `crates/kylver-gpu/{Cargo.toml,src/transfer/,src/dmabuf_bridge/,src/format_table.rs,src/device.rs,src/device/{modifiers,extensions}.rs}`, `crates/kylver-compositor/src/backend/drm/{cross_gpu,render_composited,buffers,formats,render}.rs`, `docs/architecture/workspace.md` |
| 4 | **Per-Surface `zwp_linux_dmabuf_feedback_v1` & Direct Scanout on Secondary GPUs** — Extract `syncobj/dmabuf_feedback.rs` for dynamic per-surface scanout tranches targeting `D.render_node` (restricted to `R`'s `default_feedback` `Fourcc`s) via `SurfaceDmabufFeedbackState::from_states` / `set_feedback` for fullscreen surfaces on secondary GPUs (with overlay promotion + Tranche-0 preservation during transient OSDs and capture suppression), `DirectScanoutRelease(Option<DrmSyncPoint>)` RAII guard + `owns_release = false` + explicit drain in `session_events.rs`, `DRM_FORMAT_MOD_INVALID`-preserving validation + synced `copy_foreign_client_to_linear` fallback + post-`Dormant` immediate release in `DmabufHandler`, and power-aware FFmpeg encoder selection (replacing `/dev/nvidia0` probing and hardcoded `/dev/dri/renderD128`, skipping VAAPI on software/headless `R`, and removing permanent caching of failed VAAPI encoders). | `crates/kylver-compositor/src/{syncobj/dmabuf.rs,syncobj/dmabuf_feedback.rs,syncobj/surface.rs,state/gpu_resources.rs,state/wayland_compositor.rs,backend/drm/runtime.rs,backend/drm/direct_scanout.rs,backend/drm/session_events.rs,capture/recording.rs,capture/recording/ffmpeg.rs,capture/recording/worker.rs}` |
| 5 | **Telemetry, Settings Section & Discrete-GPU App Offload UX** — Add `crates/kylver-protocol/src/ipc/gpu.rs` (`GpuSummary`, `GpuRole`, `SetGpuConfig`), expose `gpus` + `gpu_config` on `CompositorSnapshot` / `DisplaysSnapshot` and `gpu_pci_slot` + `direct_scanout_hits` on `OutputSummary`, handle `SetGpuConfig` in compositor IPC, update `kylverctl status`, add `kylver-settings/src/pages/displays/gpu.rs` (immediate save, restart-required notice, PCI disambiguation, gated search hits in `displays/search.rs`, hidden unless `DisplaysSnapshot.gpus.len() > 1`), and support `PrefersNonDefaultGPU=true` / launcher context menu / `kylverctl launch --gpu dgpu` offload env injection (also gated on multi-GPU detection). | `crates/kylver-protocol/src/ipc/gpu.rs`, `crates/kylver-compositor/src/ipc/`, `crates/kylverctl/`, `crates/kylver-services/src/launcher/{apps,model,mod}.rs`, `crates/kylver-shell-core/src/wayland/{events,manager}.rs`, `crates/kylver-shell-ui/src/start_menu/{view/context,state/context_menu}.rs`, `crates/kylver-settings/src/{host/snapshots.rs,host/trait_def.rs,host/in_memory.rs,host/live/displays.rs,pages/displays.rs,pages/displays/gpu.rs,pages/displays/search.rs}` |

### Layering, Code Health & `unsafe` Invariants

- **Layer 0 stays pure (`unsafe_code = "deny"`):** `GpuConfig`, `GpuCandidate`, `select_primary_render_gpu`, `MonitorIdentity.gpu_pci_slot`, `CrossGpuPresentationTier` policy selection, and `plan_surface_dmabuf_feedback` live in pure Rust (`kylver-tokens` / `kylver-core/src/gpu_policy.rs`) with zero Smithay, DRM, or Vulkan dependencies.
- **Elm-style reducers & Code Health 10.0:** New stateful coordination (e.g., `gpu_lifecycle.rs` for `Dormant`/`Active`/debounce/`non-desktop`/`Removed`) uses pure `(State, Action) -> (State, Vec<Effect>)` reducers, and new logic is extracted into cohesive submodules rather than growing already-large files (`outputs_reconcile.rs`, `ipc.rs`, `startup.rs`, `event_loop.rs`, `runtime.rs`, `pages/displays.rs`). Every new source file carries `SPDX-License-Identifier: MIT` and minimal comments per `AGENTS.md`.
- **Quarantined `unsafe` stays inside `kylver-gpu`:** All new Vulkan `unsafe` calls (dedicated `VulkanTransferContext` `VkInstance`/`VkDevice` init, DMA-BUF image import, `vkCmdCopyImage` / `vkCmdBlitImage`, and `sync_file` semaphore/fence export) live exclusively in `crates/kylver-gpu/src/{device,transfer,dmabuf_bridge}/` with `#[expect(unsafe_code, reason = "...")]` and `// SAFETY:` proofs. Update the quarantined-`unsafe` list in `docs/architecture/workspace.md` to include `transfer`. `kylver-compositor`'s DRM backend remains 100% safe Rust with zero GLES/EGL.
- **NVIDIA init serialization:** `VulkanTransferContext::new` and `Drop` (and `VulkanHostContext` creation/`recreate`/`Drop`) acquire the centralized `with_vulkan_init_lock` helper in `crates/kylver-gpu/src/device.rs` without re-entering the mutex, keeping test `GPU_TEST_GUARD` ordered strictly *before* `VULKAN_INIT_LOCK`.
- **Process isolation preserved:** `kylver-shell`, `kylver-settings`, `kylver-portal`, and `kylverctl` gain zero GPU/DRM/Vulkan dependencies.

---

## 9. Verification Strategy

### Automated Headless Verification (`mise run check` & `mise run test`)

1. **Primary GPU selection & config unit tests (`kylver-tokens`, `kylver-core`, `kylver-compositor`):**
   - Pure sysfs-only discovery (`discover_seat_gpus` performs zero Vulkan calls): standard Optimus laptop (`i915` `boot_vga=1` + `eDP-1`, `nvidia-drm` + `HDMI-A-1`) selects Intel iGPU; dumb-only cards (`evdi`/`udl`/`vkms` lacking `renderD*`) classify as `DumbOnly`.
   - MUXed dGPU-only laptop (`nvidia-drm` + `eDP-1`, no iGPU or disconnected iGPU) selects NVIDIA dGPU.
   - Desktop BIOS mismatch (`amdgpu` iGPU `boot_vga=1` with 0 outputs, `nvidia-drm` dGPU with 2 outputs) selects NVIDIA dGPU instead of failing startup.
   - `simpledrm` alongside real KMS card is filtered out; `simpledrm` alone still boots on `CpuFallback`.
   - Explicit overrides via PCI bus ID, `/dev/dri/by-path/...`, `igpu`/`dgpu` alias, and `KYLVER_DRM_DEVICES` take precedence and fall back cleanly when absent.
   - Connector name collision (`HDMI-A-1` on `card0` and `card1`) yields distinct logical output names and non-aliasing `MonitorIdentity` keys.
2. **`kylver-gpu` transfer & staging tests:**
   - `VulkanAdapterPolicy::ExactDrmNode` never silently falls back to a mismatched adapter.
   - Dedicated `VulkanTransferContext` `VkInstance` creation and teardown across simulated eGPU attach/detach cycles without disturbing Rune's shared `VkInstance`.
   - `CrossGpuStagingRing` 256-byte linear pitch alignment (`pPlaneLayouts[i].size = 0`) + fallback to `D`'s host-visible/sysmem heap on import rejection; `R`-side foreign-queue acquire/release barriers on `S_i` (`UNDEFINED -> COLOR_ATTACHMENT_OPTIMAL` and `COLOR_ATTACHMENT_OPTIMAL -> GENERAL` to `VK_QUEUE_FAMILY_FOREIGN_EXT`); `GENERAL` layout + per-slot buffer age damage union (full copy only on uninitialized/resized slots, never `UNDEFINED` on incremental updates); exact 10-bit `XR30`/`XB30`/`AB30` channel matching vs. opaque-safe `vkCmdBlitImage` fallback; `d_done_sync_fd` wait guard before `S_i` reuse (plus `POLLERR`/`POLLHUP` slot invalidation); and destroying (never pooling) a `TEMPORARY` `SYNC_FD`-imported semaphore if `vkQueueSubmit` fails (tested loopback on a single hardware Vulkan device in CI).
   - `VulkanHostContext` and `VulkanTransferContext` concurrent init/drop stress test under `with_vulkan_init_lock` (with `GPU_TEST_GUARD` ordered before `VULKAN_INIT_LOCK`).
3. **Multi-GPU DRM runtime, feedback & capture state-machine tests (`kylver-compositor`):**
   - Mocked dual-GPU `DrmRuntime` tests verifying `(DrmNode, crtc::Handle)` isolation when both GPUs assign identical raw `crtc::Handle(42)`, `outputs`/`explicit_sync`/`scene`/`panel_host`-before-`gpus` drop ordering with `loop_handle.remove(notifier_token)` called prior to dropping `ActiveDrmGpu`, `drain_drm_evictions` clearing `client_fb_cache` and `overlay_fb_cache` across all `Active` GPUs, and `DrmValidatorSnapshot` removing `D`'s cloned `DrmDeviceFd`/`GbmDevice` on `Dormant` teardown and `UdevEvent::Removed`.
   - `Dormant -> Active -> empty_since debounce -> Dormant` lifecycle reducer tests, including: transient DP HPD dips shorter than `dormant_teardown_delay_ms`, `UdevEvent::Changed` wake-loop guard (trailing `change` uevent with zero connected sysfs connectors does **not** reopen `D`), `non-desktop == 1` HMD-only connectors dropping back to `Dormant`, and forced KMS connector reprobe on already-`Active` secondary GPUs during `handle_session_activate`.
   - Secondary GPU `UdevEvent::Removed` tears down only that GPU's outputs, preserves windows via Model A bookmarks / zero-output limbo, leaves primary GPU outputs intact, clears `pending_frame`/`current_frame` when removal arrives before `VBlank`, and fires `DirectScanoutRelease` exactly once (never double-signaling across VBlank/`Drop`/drain; `StoredSurfaceSyncPoints.owns_release = false` prevents early release on the next client commit; also verified on `handle_session_pause` and `DEVICE_LOST`).
   - Non-`IN_FENCE_FD` wait-target test verifying `hdr_needs_modeset_commit`, `!slot.supports_in_fence`, legacy async flips, and `poll_fd_ready` timeout wait on `D`'s `d_done_sync_fd` / fence rather than `wait_wgpu_idle(rt)`.
   - Per-surface `DmabufFeedback` planner & import tests: fullscreen on `D` emits `D.render_node` `Scanout` tranche restricted to `R`'s `default_feedback` `Fourcc`s (keeping `D`'s native tiled modifiers) + `R.render_node` linear fallback; transient OSD tries hardware overlay promotion first or keeps Tranche 0 alive via synced `copy_foreign_client_to_linear`; activating capture or leaving fullscreen revokes `D`'s tranche; `DmabufHandler::dmabuf_imported` continues accepting `DRM_FORMAT_MOD_INVALID`; and attaching a late foreign `D`-tiled buffer after `D` disappears or enters `Dormant` revokes Tranche 0, retains the last good buffer, and signals the client's `release_point` immediately.
   - `ffmpeg.rs` encoder-selection tests verifying replacement of all five hardcoded `"/dev/dri/renderD128"` paths with `R`'s render node path, skipping `/dev/nvidia0` when `R` is non-NVIDIA, skipping VAAPI when `R` is software/headless or lacks a render node, and falling back to `libx264`/`libx265` without permanently caching a failed VAAPI encoder in `recording.rs`.
4. **`kylverctl doctor`, IPC & `kylver-settings` UI visibility tests (`crates/kylverctl/src/doctor/`, `crates/kylver-settings/tests/`):**
   - Mocked sysfs trees covering `nvidia-drm.modeset=N` (Fail + remediation), `nvidia-drm.modeset=Y` (Pass), NVIDIA driver `< 555` (Warn), Optimus `i915` + `nvidia-drm` topology reporting (`power/runtime_status` + `power_state` `D0`/`D3cold`), secondary card `fbdev`/`fbcon` (`hardware_seat.secondary_fbdev`) warnings, and missing vendor Vulkan ICD detection.
   - Headless settings UI & IPC tests verifying `LiveSettingsHost::load_displays` populates `gpus` + `gpu_config` from `query_compositor_status()` on the happy path, the Graphics / Multi-GPU section and its search hits are completely hidden when `DisplaysSnapshot.gpus.len() <= 1` and rendered with PCI disambiguation + restart-required notice when `DisplaysSnapshot.gpus.len() > 1`, `ControlRequest::SetGpuConfig` persists immediately and atomically, saving display layout preserves a non-default `[gpu]` section, and `monitors.toml` omits `[gpu]` when all fields are default.

### Bare-Metal Optimus Hardware Validation Checklist

Verify manually on a physical Intel/AMD + NVIDIA Optimus laptop (and dual-GPU desktop):

- **Idle battery / RTD3 check:** Boot with no external monitor connected; confirm `kylverctl status` reports `nvidia-drm` as `Dormant` and `/sys/bus/pci/devices/<nvidia-pci>/power/runtime_status` settles to `suspended`.
- **External monitor hotplug on NVIDIA port:** Plug in an HDMI/USB-C display wired to NVIDIA; verify `kylver` wakes `card1`, negotiates `GpuBlit` (or `ZeroCopy`), presents smooth 60–144 Hz compositing + hardware cursor + Night Light, and returns `card1` to `Dormant` / `suspended` 5 seconds after unplug.
- **Offload & Direct Scanout:** Run a Vulkan app via `__NV_PRIME_RENDER_OFFLOAD=1` windowed on `eDP-1` (clean PRIME linear import on Intel, zero flicker) and fullscreen on the NVIDIA-wired monitor (verifying `DirectScanout` hit counter increments in `kylverctl status`, with VRR/HDR10 active).
- **Capture & VT switch:** Take a screenshot / PipeWire ScreenCast of the NVIDIA-wired monitor (including while a fullscreen dGPU app is running), switch VT (`Ctrl+Alt+F3` and back), and suspend/resume (S3) with external displays attached and detached.
