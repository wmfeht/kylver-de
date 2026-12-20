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

- **Shared `VkDevice`:** `VulkanHostContext` opens Vulkan via `ash` + `wgpu-hal` `open_with_callback` enabling Linux Wayland interop extensions (`VK_EXT_external_memory_dma_buf`, `VK_EXT_image_drm_format_modifier`, `VK_EXT_queue_family_foreign`, `VK_KHR_external_semaphore_fd`, `VK_KHR_external_fence_fd`), then hands that exact device to `wgpu` and `rune::render::Gpu::try_from_wgpu`.
- **Buffer import & explicit sync:** `DmabufImportCache` (keyed by Wayland buffer ID), `ShmTextureCache`, and `SinglePixelTextureCache` avoid per-frame re-imports. `ExplicitSyncPool` manages `wp_linux_drm_syncobj_manager_v1` acquire/release semaphores without blocking `vkQueueWaitIdle` bubbles.
- **Single-submit scene composition:** `SceneCompositor` batches dirty Rune panels, client acquire barriers, `WindowPose` transforms, concentric SDF corner clipping, in-compositor SSD, scissor-clipped multi-pass frosted-glass `BackdropBlurPipeline` (bounded to visible `PanelGlassSpec` regions), and release barriers into one `vkQueueSubmit` per output VSync.
- **Direct Scanout bypass:** `evaluate_direct_scanout` skips GPU compositing and blur (0 passes) whenever an unobstructed fullscreen opaque client matches KMS primary plane `(fourcc, modifier)` and explicit-sync capabilities, falling back cleanly on the next frame if any shell overlay appears.
- **Recovery & capture:** `AsyncCaptureReadback` feeds native screenshots, recordings, and Wayland capture protocols. On device loss (`GPU_LOST`), `VulkanHostContext` rebuilds cleanly and notifies shell clients to invalidate atlases without losing session state.

## 4. In-Compositor Server-Side Decorations (`kylver-ssd`)

`kylver-ssd` renders window chrome inside the compositor in 100% safe CPU-side Rust (`FontSmoothing::Off`, sharing `kylver-kit`'s `KylverLook` and Lucide icons) so decorations inherit `WindowPose` transforms in the exact same frame with zero protocol lag:

- **Layout-aware styles:** Full titlebars for floating windows, Niri-style tab strips for stacked/tabbed containers, 1px borders (solid, gradient, dashed, glow) for tiled windows, analytic Gaussian drop shadows, and overview cards/dividers/filter HUDs.
- **Policy & caching:** Negotiates CSD vs. SSD (`SsdNegotiationPolicy`), computes inverse-transformed button/resize hit-zones (`hit_test.rs`), and caches compiled Rune instances by dirty signature so idle windows incur zero Rune relayout.

## 5. Color Management, HDR & Capture (`kylver-core::hdr`, `kylver-compositor`)

- **Wayland color protocols:** `kylver-compositor::color_management` serves `wp_color_manager_v1` (v1–v3), RGB-only `wp_color_representation_manager_v1`, and a server-only `frog_color_management_factory_v1` compatibility shim.
- **Pure colorimetry & rule resolution (`kylver-core::hdr`):** Implements CIE xy → BT.2020 matrices, ST 2084 PQ EOTF/OETF, BT.2390 tone mapping, white-normalized Bradford Night Light adaptation, and 3-tier per-`(window, output)` HDR profile resolution (`hdr_store/`).
- **DRM/KMS HDR & VRR (`backend/drm/hdr/`):** Drives atomic KMS HDR metadata, validator checks, steady-state VRR, PQ hardware cursor encoding, and hardware CRTC CTM offload for Night Light so fullscreen content preserves Direct Scanout.
- **Capture & recording (`capture/`, `image_capture/`):** Supports `ext-image-copy-capture-v1`, `zwlr_screencopy_v1`, interactive region capture, dual SDR/HDR PNG output, and `x2bgr10le` HDR10 video recording.

## 6. Global Overview (`Mod+O`) & Window Stash (`Mod+S`)

### Global Overview & Fuzzy Ghost Launch
- **Unfiltered grid (`Mod+O`):** Displays all open workspaces (`1..N`) plus `STASH` as labeled sections of uniform-square aspect-fit cards (vertically centered on the active workspace/row via `overview_scroll_y`, always openable even with 0 windows). Opening, scrolling, or filtering emits **zero `ConfigureWindow` size changes**; off-workspace and stashed windows retain their last-committed GPU textures for instant previews.
- **Filtered row & ghost app launch:** Typing switches to a single vertically centered horizontal row ranked by multi-tier fuzzy score (hiding dividers, auto-selecting index `0`). When no strong window match exists (`< 300`), up to 4 **ghost app launcher cards** (from `kylver-shell`'s `sync_app_catalog_fd` desktop catalog) prepend to the left so `Enter` launches the app onto `origin_workspace` via `kylver_shell_v1.launch_desktop_app`.
- **Selection & promotion:**
  - `Up`/`Down`/`Left`/`Right` perform 2D spatial grid navigation preserving `preferred_col`; `Mod+PageUp`/`Mod+PageDown` jump sections.
  - `Enter` switches to and focuses a normal window **without** reordering `dwindle`/`master` slots; `Shift+Enter` (pull) and unstashing promote the window to slot `0` in `dwindle`/`master` (keeping floating windows floating and raised; inserting adjacent + scrolling in `scroll`).
  - `Mod+O` re-press cancels back to `origin_workspace`; `Esc` clears filter first, then cancels; `Mod+W` thaws (if frozen) and closes the selected window while keeping overview open.

### Window Stash (`Mod+S`) & Hybrid Suspend Safety (`stash/`)
Stashed windows leave `workspace_window_order` (unreachable via normal workspace switching) and appear in the overview `STASH` section. `StashSuspendManager` applies a two-stage suspend lifecycle designed to never freeze active media, shared processes, or IPC owners:

1. **Wayland suspend:** Immediately configures `xdg_toplevel::State::Suspended` unless exempt.
2. **Optional isolated cgroup freeze:** After a 250 ms grace period (when enabled), resolves the native Wayland client via race-free `pidfd` (`SO_PEERPIDFD` / `pidfd_open`) → `systemd --user` `GetUnitByPIDFD` and calls `FreezeUnit` **only** on isolated `app-*.scope` units (zero raw `SIGSTOP`, never XWayland `_NET_WM_PID`).
3. **Mandatory safety guards & exemptions:**
   - Never freezes multi-window scopes, `never_freeze` terminals/apps, active clipboard/primary-selection owners (or thaws immediately on paste/socket backpressure), D-Bus MPRIS/SNI tray/portal service owners, or before explicit-sync readiness / fresh shell `sync_activity_snapshot` after shell restart.
   - Keep-active exemptions (`StashedExempt` — neither suspended nor frozen): active PipeWire audio streams matched by kernel-verified `pipewire.sec.pid`, MPRIS `Playing` PIDs, active `zwp_idle_inhibitor_v1`, active `ext-image-copy-capture-v1` toplevel captures, and user `stash.never_suspend` patterns.
   - `Drop` on `StashSuspendManager` unconditionally calls `ThawUnit` on every frozen scope on compositor exit.

## 7. Backends, Event Loop & Nested Benchmarks

`kylver-compositor` runs on three backends sharing `StageBSceneHost`:
- **DRM/KMS (`backend/drm/`):** Bare-metal VT compositor with GBM, libinput, `libseat`, hardware cursor plane, Direct Scanout, VRR, and HDR.
- **Nested (`backend/nested/`):** `winit` + `wgpu::Surface` development window (`mise run dev`). Wakes on host input, Wayland connections/requests (accepting up to 32 connections per main listener per turn), control IPC, XWayland, and signals; flushes protocol replies before acquiring a surface texture; uses a 16 ms frame clock (4 ms fallback for in-flight service requests).
- **Headless (`backend/headless.rs`):** Isolated CI and Wayland integration test backend (`mise run test-compositor`).

### Nested Compositor Benchmark
`mise run bench-compositors -- --runs 4 --json target/compositor-samples.json` compares release Kylver against installed Hyprland on a verified 1280×720 60 Hz nested output (isolated private homes, Wayland sockets, disconnected D-Bus, Master layout, no shell/XWayland; requires Linux, Python 3, Sway, niri, Hyprland, and a render node such as `/dev/dri/renderD128`). It reports pooled medians and nearest-rank p95 for startup/idle CPU/PSS, 100 Wayland sync round trips, 120 full-damage 640×360 SHM commits to frame callback, and 30 toplevel open/close cycles. Use these measurements for nested loop comparisons, not bare-metal DRM latency.
