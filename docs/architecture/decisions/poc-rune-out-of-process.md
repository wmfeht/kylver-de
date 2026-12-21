# Embedding Rune Out-of-Process in a Smithay Compositor: Findings & Optimization Roadmap

- **Status:** Historical (PoC findings; production optimizations from §5 have shipped in `kylver-gpu`, `kylver-compositor`, and `kylver-shell`)
- **Related:** [ADR-001: Shell Boundary & Protocol](./adr-001-shell-boundary-and-protocol.md), [Workspace Architecture](../workspace.md)

This document summarizes the architectural findings, benchmark measurements, Vulkan/DRM interop lessons, and initial production optimization priorities from the `rune-smithay-poc` proof of concept.

> **Naming note:** References to `rune-shell` and `crates/gpu-host/...` below reflect the original PoC naming. In `kylver-de`, these map to the Kylver shell process and the compositor GPU host respectively.

## 1. Executive Summary

**Verdict:** Production-viable for 120–240 Hz Smithay desktops. Running Rune's UI/layout/text/spring engine (`rune::Runtime` + `rune-kit`) in a GPU-free client process while hosting a single Vulkan + `wgpu` + `rune::render::Renderer` inside the compositor eliminates per-client GPU memory bloat (~9× RSS reduction) while keeping non-rasterization frame overhead under `0.6 ms` (steady animation) and `1.4 ms` (interactive click + Taffy relayout).

### Key Validated Findings

- **Zero-GPU Shell Client Works Cleanly with Upstream Rune:**
  - Setting `Runtime::set_font_smoothing(FontSmoothing::Off)` keeps glyph rasterization 100% CPU-side (`rt.text.atlas.data`), so Process 2 (`rune-shell`) runs Taffy layout, Parley text shaping, `rune-kit` components, and `rune-motion` springs without initializing Vulkan or `wgpu`.
  - Process 2 writes raw 128-byte `rune::render::Instance` slices and incremental dirty `R8` glyph atlas rows into per-panel Linux `memfd` shared memory passed via `SCM_RIGHTS`.
- **Dramatic Memory Savings (9× Lower Client RSS):**
  - **Process 1 (`gpu-host`, Vulkan + `wgpu` + 3 Rune Renderers + Compositor):** `154.4 MiB` RSS
  - **Process 2 (`rune-shell`, 3 live panels: `TopBar`, `QuickSettings`, `Dock`):** `17.0 MiB` RSS, `0 MiB` GPU memory
- **Single-Device Vulkan + `wgpu-hal` Interop for Smithay & RTX 5090:**
  - Opening the Vulkan device via `wgpu::hal::vulkan::Adapter::open_with_callback` + `Adapter::create_device_from_hal::<Vulkan>` enables all Linux Wayland interop extensions (`VK_EXT_external_memory_dma_buf`, `VK_EXT_image_drm_format_modifier`, `VK_EXT_queue_family_foreign`, `VK_KHR_external_semaphore_fd`, `VK_KHR_external_fence_fd`) on the exact same `VkDevice` adopted by `rune::render::Gpu::try_from_wgpu`.
  - Imported live client surfaces (`texture_from_raw` + `Device::create_texture_from_hal`) are sampled directly behind translucent Rune panels for multi-pass separable Gaussian frosted-glass backdrop blur and drop shadows.
- **Zero-Copy Direct Scanout Bypass Preserved:**
  - `evaluate_direct_scanout` (`crates/gpu-host/src/direct_scanout.rs`) skips all GPU compositing and backdrop-blur passes (0 passes executed) whenever a fullscreen opaque client is unobstructed by visible Rune panels and matches KMS primary plane `(fourcc, modifier)` + explicit sync capabilities, while falling back immediately on the next frame when a Rune HUD overlay appears.

## 2. Visual Verification Outputs

In the `rune-smithay-poc` repository, `./scripts/run-poc.sh` regenerates all 6 verified composited frames in `out/`:

1. `out/01_desktop_initial.png` — Initial desktop with Rune `TopBar` & floating `Dock` over Workspace 1.
2. `out/02_quick_settings_open.png` — Control Center opened via IPC click on `TopBar`.
3. `out/03_interactive_updated.png` — Workspace 3, `rune-kit` Switches toggled, Audio 88%, Monitor launched.
4. `out/04_live_dmabuf_backdrop_blur.png` — Live imported Vulkan external-memory client texture sampled behind frosted-glass Rune panels with 2-pass separable Gaussian backdrop blur.
5. `out/05_direct_scanout_fullscreen.png` — Unobstructed fullscreen client with Direct Scanout engaged (0 GPU composite passes, 0 blur passes).
6. `out/06_fullscreen_game_with_rune_overlay.png` — Floating Rune Control Center HUD interrupts fullscreen game with instant fallback to compositing + frosted-glass backdrop blur.

## 3. Latency & Memory Benchmark Findings (`--release`)

Measured via `./scripts/run-bench.sh 200` (200 measured frames + 15 warmup per workload, 500 IPC pings) across two separate OS processes on Mesa 25.2.8 `llvmpipe` software Vulkan (`Vk 1.4.318`).

### Non-Rasterization Pipeline Breakdown (Hardware-GPU-Relevant Budget)

| Pipeline Stage | Workload / Payload | Min | p50 | p95 | p99 |
|---|---|---:|---:|---:|---:|
| Pure Unix socket RTT (`Ping` → `Pong`, 500×) | JSON framed control | 34 µs | 85 µs | 128 µs | 173 µs |
| Client `memfd` copy — `Dock` | 61 instances (7.8 KiB) | 1 µs | 1 µs | 2 µs | 2 µs |
| Client `memfd` copy — `TopBar` | 93 instances (11.9 KiB) | 1 µs | 2 µs | 2 µs | 3 µs |
| Client `memfd` copy — `QuickSettings` | 349 instances (44.7 KiB) | 4 µs | 7 µs | 9 µs | 36 µs |
| Client Rune `rt.frame()` — `Dock` (steady) | 61 inst, 0 B atlas | 73 µs | 88 µs | 127 µs | 142 µs |
| Client Rune `rt.frame()` — `TopBar` (steady) | 93 inst, 0 B atlas | 82 µs | 99 µs | 147 µs | 180 µs |
| Client Rune `rt.frame()` — `QuickSettings` (steady) | 342 inst, 0 B atlas | 101 µs | 108 µs | 158 µs | 178 µs |
| Client Rune click + rebuild + Taffy layout | Switch toggle, 349 inst | 911 µs | 1,011 µs | 1,312 µs | 1,932 µs |
| Uncontended IPC socket + wakeup (drained) | `Tick` ↔ `SubmitFrame` | 124 µs | 165 µs | 225 µs | 271 µs |
| Uncontended Host Rune GPU prepare + draw + submit | 349 inst, 360×456 | 137 µs | 190 µs | 240 µs | 284 µs |

- **Steady spring/animation frame (to GPU submit):** `~0.47–0.59 ms`
- **Interactive click + full Taffy relayout (to GPU submit):** `~1.37 ms`
- **Projected RTX 5090 raster + blur + composite:** `< 0.25 ms`, keeping total click-to-scanout well under `2 ms` (comfortable for 120–240 Hz).

## 4. Critical Technical Gotchas Discovered

1. **Glyph Atlas Texture Growth (`ATLAS_START_ROWS = 256`):** When Rune's GPU page-0 atlas grows in powers of two (`256 → 512 → 1024 → 2048`), `Renderer` recreates an empty texture and calls `atlas.resend_page(0)`. Because Process 1's mirror `Atlas` has no internal shelf entries, `PanelSurface::sync_atlas_from_shm` tracks `gpu_atlas_height` and `max_seen_row` and marks `0..max_seen_row` dirty on texture growth.
2. **CPU Glyph Rasterization (`FontSmoothing::Off`):** Required in Process 2 because Rune defaults to GPU-filled `FontSmoothing::WindfoilChromium` on Linux.
3. **Explicit Sync Extension Injection:** `wgpu-hal` does not enable `VK_KHR_external_semaphore_fd` or `VK_KHR_external_fence_fd` by default; `hal_adapter.open_with_callback(...)` enables them cleanly on the same `VkDevice` without forking `wgpu`.
4. **Workspace `[patch.crates-io]` Mirroring:** Downstream workspaces depending on `anomalyco/rune` must mirror Rune's `wgpu`, `wgpu-hal`, and `naga` patches in their root `Cargo.toml`.

## 5. Proposed Production Optimizations (Prioritized)

### P0 — Critical for Smooth 120–240 Hz Hardware Compositing (RTX 5090)

1. **Non-blocking Explicit Sync Semaphore Pool (`dmabuf_import.rs`):** Replace `vkQueueWaitIdle` after `vkImportSemaphoreFdKHR(SYNC_FD)` with a ring of `VkSemaphore`s retired asynchronously once their `wgpu::SubmissionIndex` completes. Eliminates GPU pipeline bubbles.
2. **Pre-allocate Per-Panel Uniform Buffers & Bind Groups (`compositor.rs`):** Cache one `wgpu::Buffer` + `BindGroup` per `PanelSurface` (rebuilt only on resize) and cache `ImportedClientSurface`'s bind group by `buffer_id`. Cuts host composite CPU overhead from `~1.4–6 ms` to `< 80 µs`.
3. **DMA-BUF Import Cache Keyed by Wayland Buffer ID:** Cache imported `VkImage` + `wgpu::Texture` per `wl_buffer` across frames (evict on buffer destroy) and only run explicit sync acquire/release per commit. Saves `~0.5–1.5 ms/frame` on NVIDIA drivers.
4. **Single `vkQueueSubmit` per Output VSync:** Batch dirty Rune panel passes, client acquire barrier, backdrop blur, composite pass, and release barrier into a single `CommandEncoder` / `vkQueueSubmit` with wait/signal `SYNC_FD`s. Reduces kernel submission ioctls from `4–6×/frame` to `1×/frame`.

### P1 — IPC & Frame-Pacing Optimizations

1. **Binary Control Framing + Double-Buffered `memfd` Ring:** Replace hot-path JSON control frames with compact `#[repr(C)]` structs + double-buffered `memfd` slots + `eventfd` / `SOCK_SEQPACKET` wakeups. Shaves IPC RTT from `85 µs` → `~15–25 µs` and pipelines Process 2 frame `N+1` with Process 1 GPU work for frame `N`.
2. **Damage-Aware & Scissor-Clipped Backdrop Blur:** Skip `SubmitFrame` when `!wants_next_frame`; reuse cached panel textures when `frame_seq` is unchanged; scissor-clip the Gaussian blur pyramid to the bounding box of visible `PanelGlassSpec` regions (+ halo). At 4K 240 Hz, blurring only a `360×456` Control Center card touches `~2%` of screen pixels instead of `100%`.
3. **Shared Single Renderer / Atlas for Multi-Popup Shells:** When scaling to 10+ panels/popups/toasts, share a single `Atlas` + `Renderer::prepare_lists` / `draw_range` across panels in `gpu-host` to bound VRAM.

### P2 — Smithay & Visual Polish Enhancements

1. **Hardware CRTC CTM Offload for Night Light:** Offload Night Light color temperature to the DRM CRTC CTM property so fullscreen games stay in zero-copy Direct Scanout even when Night Light is enabled.
2. **Multi-Plane KMS Hardware Overlay Promotion:** Promote non-blurred Rune HUD overlays (e.g. FPS counters, toasts) onto a hardware KMS overlay plane over the fullscreen game's primary plane so GPU compositing remains at `0` passes.
3. **GPU Reset (`GPU_LOST`) Recovery:** Recreate `VulkanHostContext` on device loss, re-send `HelloAck`, and trigger `atlas.invalidate()` in the shell process so the shell survives GPU resets without losing state.
4. **Optional Windfoil GPU Text Delta Stream:** Stream `atlas.outlines` deltas if fractional HiDPI / animated scaling text is desired on hardware GPUs while keeping Process 2 GPU-free.
