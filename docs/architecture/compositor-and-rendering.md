# Compositor, Elm Core & GPU Pipeline

`kylver` owns window management, input, Wayland/DRM plumbing, color management, Server-Side Decorations (SSD), and single-pass Vulkan/`wgpu` compositing across four crates: `kylver-core` (Layer 0), `kylver-ssd` (Layer 2, pure CPU), `kylver-gpu` (Layer 2, GPU host), and `kylver-compositor` (Layer 2, Smithay runtime).

## 1. Pure Elm Core & Three-Geometry Window Model (`kylver-core`)

All compositor state transitions flow through a pure, deterministic, time-independent reducer (`crates/kylver-core/src/reducer/`):

```text
(State, Action) -> (DesiredState, Vec<Effect>)
```

- **Pure core, imperative host:** `kylver-core` has zero Smithay, Vulkan, `wgpu`, Rune, or I/O dependencies. `kylver-compositor` translates Wayland/input/IPC/timer events into `Action` values and executes the emitted `Effect`s asynchronously (configuring toplevels, sending close/suspend hints, spawning processes, updating outputs, triggering shell sync).
- **Three-geometry window model (`geometry.rs`):**
  1. **Configured:** Last target size/state sent via `xdg_toplevel.configure`.
  2. **Committed:** Last buffer geometry committed by the Wayland client.
  3. **Visual (`WindowPose`):** Compositor transform (`rect`, `scale`, `anchor`, `rotation`, `z_index`, `opacity`, `decorations`) animated purely on the GPU without forcing client reflows.
- **Inverse hit-testing & grabs:** Pointer hit-testing inverts `WindowPose` transforms so scaled, anchored, or overview cards hit-test accurately. Interactive move/resize grabs live as explicit state machines in `kylver-core`.
- **Pluggable layouts:** `LayoutEngine` accepts sandboxed Luau layout plugins (`kylver-luau`) and falls back seamlessly to built-in Rust layouts if a plugin errors or exceeds its execution budget.
- **Multi-monitor identity, contiguous topology & per-monitor workspaces (`monitor_identity.rs`, `output.rs`):** A Layer-0 4-tier uniqueness-gated identity cascade (`edid_identifier` → `edid_hash` → `mst_path` → `connector_name`, with `gpu_pci_slot` disambiguation and empty-EDID DPMS/HPD glitch guard) drives `MonitorKey` and `MonitorSelector` across `monitors.toml` (`[[monitors]]` + `[[setups]]`), `hdr.toml`, `wallpapers.toml` (`same` / `per-monitor` / `span`), `layouts.toml`, and `rules/*.toml`. A shared Layer-0 compactor guarantees zero overlaps, a single edge-connected component, and `(0, 0)` origin normalization without overwriting saved `[[setups]]`. Workspaces are keyed per `(OutputId, index)` with `independent` / `linked` switching, Model A unplug merge with `ReturnHomeBookmark` restoration on reconnect, clamshell logical disable/restore, KVM in-place EDID swaps, and zero-output limbo.
- **Transactional display configuration (`display_transaction/`):** Display edits flow through a pure reducer holding a `committed` topology and an optional `staged` candidate with one 15-second confirmation deadline. Backend diffs, persistence, and HDR popover prompts derive from that pair. Only persistent topology lives there; `user_enabled` feeds the `DesiredOutputPower` reconciler (`power.rs`), whose `ClamshellDisabled` overlay never mutates it. Timeout, partial KMS failure, or a hotplug mid-confirmation rolls the whole candidate back, and a VT switch pauses the countdown until the session returns. Unconfirmed HDR opens a transaction; turning HDR off on, disabling, or pre-confirming its last awaiting output commits every other staged edit. A rollback notice moves to a surviving output when the prompted one is gone.
- **Unified window rules, dialog floating & opt-in transparency (`rules/`):** Composable one-file-per-rule TOML definitions layered from `/usr/share/kylver/rules/*.toml` and `~/.config/kylver/rules/*.toml` resolve `[placement]`, `[transparency]`, and `[hdr]` independently. The winning rule in each domain is chosen by `UnifiedRuleRank`, compared in order: `source_layer > priority > tag_tier > tier > output_scoped > filename`. `source_layer` is assigned when rules are loaded, and user rules (`RuleSourceLayer::User`) always outrank bundled system defaults (`RuleSourceLayer::System`). Within a layer, a higher `[rule] priority` (default `0`) wins before matcher specificity is consulted. Ties fall through to tag specificity (exact > glob > none), the 6-tier `app_id`/`title` specificity matcher, output-scoped over unscoped rules, and finally the lexically greatest filename. Protocol-first dialog auto-floating evaluates `xdg-foreign` v2 (`zxdg_exporter_v2` / `zxdg_importer_v2`), cross-client parents, `xdg_dialog_v1`, and fixed-size hints ahead of rule fallbacks. Compositor opacity and blur are strictly opt-in with 3-layer native-transparency detection (Rune surfaces, active `kylver-sync` opacity plugins, or `mode = "native"`), `fullscreen_exempt = true` by default, Tier-1 shared cached blurred-wallpaper sampling for tiled windows, and Tier-2 interleaved `BackdropBlurPipeline` for floating windows.

## 2. Spring Reconciler & Workspace Slide (`kylver-core::spring`)

`SpringReconciler` continuously drives `current_visual_state` toward `DesiredState` using critically damped springs (`geometry_omega`, `visual_omega`, `overview_omega`) with automatic idle settling so static frames stop ticking:

- **Zero-lag grabs:** Active pointer drags and resizes bypass spring smoothing and snap 1:1.
- **Virtual vertical workspace slide strip:** Normal workspace switches place outgoing and incoming workspaces into virtual vertical slots spaced by `stride = output_size.height + workspace_slide_gap` (`motion.workspace_slide_gap`, default `24.0` px, clamped `0.0..=256.0`). A single critically damped `camera_y` spring (`workspace_slide_omega`, default `26.0` rad/s) tracks `active_slot_index * stride`, preserving velocity smoothly across rapid switches and mid-flight reversals without disturbing per-window springs.
- **Stationary chrome & reduced motion:** Wallpaper, status bar, scrims, and HUDs stay fixed while sliding windows clip below the bar inset. Hit-testing ignores outgoing slots, and reduced-motion snaps immediately.

## 3. Single-Pass Vulkan / `wgpu` / Rune GPU Pipeline (`kylver-gpu`)

`kylver-gpu` is the **only crate owning GPU `unsafe`** (zero GLES/EGL anywhere in the workspace).

```mermaid
flowchart LR
    Client["Client Buffers\n(DMA-BUF / wl_shm / single-pixel)"] --> Import["Import Caches +\nExplicitSyncPool"]
    Shell["Shell & Settings memfd\n(Instance + R8 Atlas)"] --> PanelHost["MemfdPanelHost\n(InternalTexture)"]
    SSD["In-Compositor Rune SSD\n(kylver-ssd)"] --> DecoHost["DecorationHost"]
    Import --> Scene["SceneCompositor\n(Single vkQueueSubmit:\nLinear HDR -> SDF Clip -> Blur -> Composite)"]
    PanelHost --> Scene
    DecoHost --> Scene
    Scene --> Scanout["ScanoutSwapchain / wgpu::Surface\n(or Direct Scanout Bypass)"]
```

- **Shared `VkDevice`:** `VulkanHostContext` enumerates adapters via `Gpu::instance()`, matches the DRM primary/render node via `Adapter::drm_node_ids()`, opens one logical Vulkan device via `Adapter::request_device` (enabling `VK_EXT_external_memory_dma_buf`, `VK_EXT_image_drm_format_modifier`, `VK_EXT_queue_family_foreign`, `VK_KHR_external_semaphore_fd`, and `VK_KHR_external_fence_fd` where supported), adopts it via `rune::render::Gpu::try_from_wgpu`, and binds non-owning `ash` handles directly to Rune's loader via `Device::raw_vk_get_instance_proc_addr()`.
- **Buffer import & explicit sync:** `DmabufImportCache` (keyed by Wayland buffer ID), `ShmTextureCache`, and `SinglePixelTextureCache` avoid per-frame re-imports. `ExplicitSyncPool` manages `wp_linux_drm_syncobj_manager_v1` acquire/release semaphores without blocking `vkQueueWaitIdle` bubbles.
- **Single-submit scene composition:** `SceneCompositor` batches dirty Rune panels, client acquire barriers, `WindowPose` transforms, concentric SDF corner clipping, in-compositor SSD, scissor-clipped multi-pass frosted-glass `BackdropBlurPipeline` (bounded to visible `PanelGlassSpec` regions), and release barriers into one `vkQueueSubmit` per output VSync.
- **Direct Scanout bypass:** `evaluate_direct_scanout` skips GPU compositing and blur (0 passes) whenever an unobstructed fullscreen opaque client matches KMS primary plane `(fourcc, modifier)` and explicit-sync capabilities, falling back cleanly on the next frame if any shell overlay appears.
- **Recovery & capture:** `AsyncCaptureReadback` feeds native screenshots, recordings, and Wayland capture protocols. On device loss (`GPU_LOST`), `VulkanHostContext` rebuilds cleanly and notifies shell clients to invalidate atlases without losing session state.

## 4. In-Compositor Server-Side Decorations (`kylver-ssd`)

`kylver-ssd` renders window chrome inside the compositor in 100% safe CPU-side Rust (`FontSmoothing::Off`, sharing `kylver-kit`'s `KylverLook` and Lucide icons) so decorations inherit `WindowPose` transforms in the exact same frame with zero protocol lag:

- **Layout-aware styles:** Full titlebars for floating windows, Niri-style tab strips for stacked/tabbed containers, 1px borders (solid, gradient, dashed, glow) for tiled windows, analytic Gaussian drop shadows, and overview cards/dividers/filter HUDs.
- **Policy & caching:** Negotiates CSD vs. SSD (`SsdNegotiationPolicy`), computes inverse-transformed button/resize hit-zones (`hit_test.rs`), and caches compiled Rune instances by dirty signature so idle windows incur zero Rune relayout.

## 5. Color Management, HDR Calibration & Capture (`kylver-core::hdr`, `kylver-compositor`)

- **Wayland color protocols:** `kylver-compositor::color_management` serves `wp_color_manager_v1` (v1–v3, including `Feature::IccV2V4` via `wp_image_description_creator_icc_v1`), RGB-only `wp_color_representation_manager_v1`, and a server-only `frog_color_management_factory_v1` compatibility shim. `output_color_description` advertises measured calibration primaries, then valid EDID chromaticity, before container fallbacks.
- **Pure colorimetry, input ICC & `.cube` 3D LUTs (`kylver-core::hdr`):** Implements CIE xy → BT.2020 matrices, explicit IEC sRGB vs. untagged SDR EOTF separation, ITU-R BT.1886 black lift, ST 2084 PQ EOTF/OETF, BT.2390-10 `minLum`/`E3` black-floor mapping, HLG pre-$\text{OETF}^{-1}$ black lift, Oklab hue-preserving gamut compression with `render_intent` semantics, white-normalized Bradford Night Light adaptation, pure `.cube` 1D+3D LUT parsing + CIEDE2000/$\Delta E_{ITP}$ math (`hdr/lut.rs`), and opt-in `moxcms` ICC v2/v4 RGB profile compilation (`hdr/icc.rs`, feature `icc`) with a bounded GPU LUT cache.
- **Output 3D LUT pass & raw calibration patch mode (`hdr_output.wgsl`, `kylver-services::calibration`, `kylverctl hdr`):** Applies per-output `.cube` 3D LUT + PQ/SDR shaper passes (hardware trilinear or optional tetrahedral) strictly on live scanout while keeping offscreen captures clean, blocking Direct Scanout on both HDR and SDR calibrated outputs and switching to software cursor compositing. Compositor-native raw patch leases (`CalibrationPatchSet`/`Clear`) bypass dimmer, Night Light, and LUTs with TTL expiry and unconditional teardown on lock, VT switch, or output transitions, backing `kylverctl hdr calibrate`/`verify` (ArgyllCMS `spotread`/`colprof`/`collink`) and the `kylver-settings` Displays → HDR calibration wizard.
- **DRM/KMS HDR & VRR (`backend/drm/hdr/`):** Drives atomic KMS HDR metadata, per-GPU validator checks, steady-state VRR, PQ hardware cursor encoding, and hardware CRTC CTM offload for Night Light so uncalibrated fullscreen content preserves Direct Scanout.
- **Capture & recording (`capture/`, `image_capture/`):** Supports `ext-image-copy-capture-v1`, `zwlr_screencopy_v1`, interactive region capture, dual SDR/HDR PNG output (with matching SDR color metadata), out-of-process `kylver-recorder` video encoding over an inherited `UnixStream` (`--ipc-fd`) with background `--probe` capability detection and deferred `Auto` -> `AttachSlots` negotiation, a 3-mode persistent frame ring (`PlanarDmabuf` `NV12`/`P010` via `VulkanCaptureContext`, `PackedDmabuf` `XRGB8888`/`XBGR8888`/`XBGR2101010` via `VulkanHostContext`, and zero-allocation `MemFd` direct copy from `AsyncCaptureReadback`), per-slot damage tracking that suppresses idle recording wakeups, `DirectScanoutTapMeta` recording without forcing composited fallback, `DeferredGpuPinReleaser` handoff for in-flight GPU pins on stop/lock/HDR-toggle/error, and an `"Annotate"` toast action delegating to Satty (or a configurable command template).

## 6. Global Overview (`Mod+O`) & Window Stash (`Mod+S`)

### Global Overview & Fuzzy Ghost Launch
- **Unfiltered grid (`Mod+O`):** Displays all open workspaces (`1..N`) plus `STASH` as labeled sections of uniform-square aspect-fit cards (vertically centered on the active workspace/row via `overview_scroll_y`, always openable even with 0 windows). Opening, scrolling, or filtering emits **zero `ConfigureWindow` size changes**; off-workspace and stashed windows retain their last-committed GPU textures for instant previews.
- **Filtered row & ghost app launch:** Typing switches to a single vertically centered horizontal row ranked by multi-tier fuzzy score (hiding dividers, auto-selecting index `0`). When no strong window match exists (`< 300`), up to 4 **ghost app launcher cards** (from `kylver-shell`'s `sync_app_catalog_fd` desktop catalog) prepend to the left so `Enter` launches the app onto `origin_workspace` via `kylver_shell_v1.launch_desktop_app`. When a strong window match exists, exact catalog matches from other applications remain appended after the matched windows as secondary launch cards (unless `max_ghost_cards` is `0`).
- **Selection & promotion:**
  - `Up`/`Down`/`Left`/`Right` perform 2D spatial grid navigation preserving `preferred_col`; `Mod+PageUp`/`Mod+PageDown` jump sections.
  - `Enter` switches to and focuses a normal window **without** reordering `dwindle`/`master` slots; `Shift+Enter` (pull) and unstashing promote the window to slot `0` in `dwindle`/`master` (keeping floating windows floating and raised; inserting adjacent + scrolling in `scroll`).
  - `Mod+O` re-press cancels back to `origin_workspace`; `Esc` clears filter first, then cancels; `Mod+W` thaws (if frozen) and closes the selected window while keeping overview open.
  - Resolved non-printable / modifier workflow shortcuts for session lock (`Mod+Escape`, `XF86ScreenSaver`, or rebound lock chords), capture/recording, audio (volume, mute, mic mute), MPRIS media transport, display/keyboard brightness, and keyboard layout switching route before Overview's local keys.

### Minimized windows

A minimized window retains its output, workspace and floating geometry. The reducer removes its modal group from normal layout and focus order, keeps the group in the workspace’s Overview section and tracks minimization order for restoration. Activating a minimized window restores the group. The window stays searchable and the stash suspension policy does not run. SSD, XDG and foreign-toplevel minimize requests all use this state. The global stash has a separate restore policy and does not set the foreign-toplevel minimized flag.

### Window Stash (`Mod+S`) & Hybrid Suspend Safety (`stash/`)
Stashed windows leave `workspace_window_order` (unreachable via normal workspace switching) and appear in the overview `STASH` section. `StashSuspendManager` applies a two-stage suspend lifecycle designed to never freeze active media, shared processes, or IPC owners:

1. **Wayland suspend:** Immediately configures `xdg_toplevel::State::Suspended` unless exempt.
2. **Optional isolated cgroup freeze:** After a 250 ms grace period (when enabled), resolves the native Wayland client via race-free `pidfd` (`SO_PEERPIDFD` / `pidfd_open`) → `systemd --user` `GetUnitByPIDFD` and calls `FreezeUnit` **only** on isolated `app-*.scope` units (zero raw `SIGSTOP`, never XWayland `_NET_WM_PID`).
3. **Mandatory safety guards & exemptions:**
   - Never freezes multi-window scopes, `never_freeze` terminals/apps, active clipboard/primary-selection owners (or thaws immediately on paste/socket backpressure), D-Bus MPRIS/SNI tray/portal service owners, or before explicit-sync readiness / fresh shell `sync_activity_snapshot` after shell restart.
   - Keep-active exemptions (`StashedExempt` — neither suspended nor frozen): active PipeWire audio streams matched by kernel-verified `pipewire.sec.pid`, MPRIS `Playing` PIDs, active `zwp_idle_inhibitor_v1`, active `ext-image-copy-capture-v1` toplevel captures, and user `stash.never_suspend` patterns.
   - `Drop` on `StashSuspendManager` unconditionally calls `ThawUnit` on every frozen scope on compositor exit.

## 7. Backends, Multi-GPU (Optimus) & Event Loop

`kylver-compositor` runs on three backends sharing `StageBSceneHost`:
- **DRM/KMS (`backend/drm/`):** Bare-metal VT compositor with multi-DRM-device `DrmRuntime` (`gpu_state.rs`, `gpu_lifecycle.rs`, `cross_gpu.rs`), GBM, libinput, `libseat`, hardware cursor plane, Direct Scanout, VRR, and HDR.
  - **Single render GPU, multi-display KMS:** Zero-Vulkan sysfs seat discovery feeds Layer-0 `select_primary_render_gpu` (`kylver-core::gpu_policy`), defaulting hybrid laptops to the iGPU while keeping idle secondary GPUs `Dormant` (zero open DRM/GBM/Vulkan handles, with debounced teardown and `non-desktop` HMD guards) so PCIe RTD3 (`D3cold`) stays active.
  - **Three-tier cross-GPU presentation (`kylver-gpu::transfer`):** Automatically probes `(RenderGpu, DisplayGpu)` pairs for `ZeroCopy` (direct cross-GPU DMA-BUF), `GpuBlit` (quarantined `ash`-only `VulkanTransferContext` with its own lazy `VkInstance` copying `CrossGpuStagingRing` into native tiled VRAM scanout slots with explicit `sync_file` chaining), or `CpuFallback` (`CpuDumbRing` for DisplayLink/`evdi`/`udl`/`simpledrm`/`vkms`).
  - **Per-surface `zwp_linux_dmabuf_feedback_v1` & dGPU offload:** Fullscreen surfaces on secondary GPUs receive native scanout tranches for zero-copy Direct Scanout (with RAII `DirectScanoutRelease` signaling and synced reverse `D -> R` copy for transient overlays), while `kylver-shell` (`PrefersNonDefaultGPU=true` / launcher context menu), `kylverctl launch --gpu dgpu`, and `kylver-settings` (Displays → Graphics, hidden on single-GPU systems) expose multi-GPU telemetry and offload controls.
- **Nested (`backend/nested/`):** `winit` + `wgpu::Surface` development window (`mise run dev`). Wakes on host input, Wayland connections/requests (accepting up to 32 connections per main listener per turn), control IPC, XWayland, and signals; flushes protocol replies before acquiring a surface texture; uses a 16 ms frame clock (4 ms fallback for in-flight service requests).
- **Headless (`backend/headless.rs`):** Isolated CI and Wayland integration test backend (`mise run test-compositor`).
