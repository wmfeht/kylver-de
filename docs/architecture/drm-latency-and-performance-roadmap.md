# DRM Latency & Performance Enhancements Roadmap

Future enhancements and user-configurable options for minimizing input-to-photon latency and compositor CPU/GPU overhead on Kylver's bare-metal Stage B Vulkan DRM backend (`crates/kylver-compositor/src/backend/drm.rs`).

## Current Baseline

The Stage B DRM backend already implements:

- **Zero-copy Direct Scanout & multi-plane KMS overlays**: Fullscreen unobstructed windows bypass `wgpu` compositing and scan out client DMA-BUFs directly on the KMS primary plane, with eligible HUD/notification shell panels promoted onto hardware overlay planes.
- **Non-blocking explicit synchronization**: `wp_linux_drm_syncobj_v1` client acquire/release timeline points bridged to Vulkan `SYNC_FD`s and atomic KMS `IN_FENCE_FD`, reusing the composited release completion `SYNC_FD` directly as the scanout `IN_FENCE_FD`.
- **Single-pass Vulkan compositing**: Dirty Rune shell panels, in-compositor SSD, client surfaces, and scissor-clipped frosted-glass backdrop blur are encoded into one `wgpu::Queue::submit` batch.
- **Idle/passive CPU hygiene**: Empty/frame-callback-only commits and inactive-workspace commits do not trigger active-output redraws; inactive-workspace `wl_surface.frame` callbacks are throttled to 1 Hz while still signaling explicit-sync release points; GBM scanout swapchain slots skip `slot.export()` on cache hits.

Remaining latency gaps relative to tuned gaming compositors (such as Hyprland) come primarily from VBlank locking, early-latching frame submission, and full-frame redraws on cursor-only motion.

---

## Planned Enhancements & Configurable Options

### 1. Async Page Flips / Tearing (`wp_tearing_control_v1`)

- **Goal**: Allow uncapped fullscreen games to present immediately without waiting for the next VBlank, cutting display latency by ~0.5–1.0 refresh interval (typically **~3–7 ms at 144 Hz** or **~2–4 ms at 240 Hz**).
- **Protocol & KMS path**:
  - Advertise `wp_tearing_control_manager_v1` in `crates/kylver-compositor/src/state.rs` and track per-surface `PresentationHint` (`Vsync` vs `Async`).
  - Probe `DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` / `DRM_CAP_ASYNC_PAGE_FLIP` on the DRM device during `drm.rs` startup.
  - When a Direct Scanout candidate requests `Async` presentation and tearing is enabled by user config, submit the primary-plane flip with the async page-flip flag (`DRM_MODE_PAGE_FLIP_ASYNC`) and skip VBlank pacing for that surface.
  - Fall back cleanly to synchronized VBlank flips if the kernel/driver rejects the async flip (e.g., modifier change, overlay plane active, or cursor plane mismatch).
- **Proposed option** (`monitors.toml` / Settings → Displays):
  - `tearing = "off" | "fullscreen" | "always"` (default: `"off"`).

### 2. Variable Refresh Rate / Adaptive Sync (`VRR_ENABLED`)

- **Goal**: Synchronize monitor refresh directly to client frame delivery when rendering below max refresh, eliminating judder and VBlank quantization latency without tearing.
- **KMS path**:
  - Query the connector `vrr_capable` property and CRTC `VRR_ENABLED` property in `crates/kylver-compositor/src/backend/drm.rs`.
  - Toggle `VRR_ENABLED` on atomic commits when entering/leaving eligible fullscreen surfaces (for `fullscreen_only` mode) or persistently (for `on` mode).
  - Adapt `drm_frame_interval` and `last_client_frame_cb` pacing when VRR is active so client frame callbacks fire immediately on VBlank/flip completion rather than assuming a fixed minimum interval.
- **Proposed option** (per-output in `monitors.toml` / Settings → Displays):
  - `vrr = "off" | "fullscreen_only" | "on"` (default: `"off"`).

### 3. Late-Latching / VBlank-Aligned Render Scheduling

- **Goal**: Reduce input-to-photon latency on V-Synced composited frames by **~1–6 ms** (depending on when input/commits arrive within the refresh window).
- **Problem today**: `drm.rs` currently renders immediately as soon as `has_render_work && !rt.vblank_pending` (`Duration::ZERO` wait). Once `render_drm_frame` queues a KMS pageflip, `vblank_pending` becomes `true` for the rest of the refresh period; any input event or newer client buffer arriving later in the same refresh interval must wait an extra full frame (+6.94 ms at 144 Hz).
- **Design**:
  - Track the timestamp of the last `DrmEvent::VBlank` (`last_vblank_at`) and predict `next_vblank = last_vblank_at + frame_interval`.
  - Maintain a rolling EMA (plus safety headroom) of CPU encode + GPU completion time (`render_margin_us`, e.g., clamped to `500..=3000 µs`).
  - When `needs_redraw` becomes `true` early in a refresh period, arm a `calloop` timer for `next_vblank - render_margin` instead of flipping immediately, allowing late mouse/keyboard events and freshly committed client frames to be folded into the upcoming VBlank.
  - Bypass the delay for Direct Scanout with tearing/VRR active (where immediate submission minimizes latency).
- **Proposed option**:
  - `frame_scheduling = "immediate" | "adaptive"` (default: `"adaptive"` once validated), with optional `render_margin_us` override for tuning.

### 4. Cursor-Plane-Only Atomic Commits

- **Goal**: Eliminate full-scene Vulkan compositing, GPU wakeups, and `vblank_pending` lockouts when only the hardware pointer moves.
- **Problem today**: `handle_drm_input` in `crates/kylver-compositor/src/backend/drm.rs` unconditionally sets `rt.needs_redraw = true` on every input event—including pure `PointerMotion` when `hw_cursor.is_active()` and no SSD hover zone, grab, or client surface changed. This triggers a full 4K Vulkan composite and arms `vblank_pending = true` on every mouse move.
- **Design**:
  - On `PointerMotion` / `PointerMotionAbsolute` when `rt.hw_cursor.is_active()` and `ssd_hover.update_from_pointer(...)` returned `false` (no hover-state visual change) and no grab/overview pan is active:
    - Update the hardware cursor plane directly (atomic cursor-plane-only commit without `PAGE_FLIP_EVENT`, or legacy `drmModeMoveCursor`) instead of setting `rt.needs_redraw = true`.
    - Fall back to `rt.needs_redraw = true` only when the cursor sprite changed and requires an atomic `FB_ID` swap that cannot run independently, or when software cursor rendering is active.
- **Expected impact**: Near-zero compositor GPU/CPU usage during pointer movement on an otherwise static desktop, and no spurious `vblank_pending` delay if a client commits right after the mouse moves.

### 5. Secondary Composited-Path Micro-Optimizations

- **Single-encoder barrier batching**: Record scanout acquire/release barriers and client DMA-BUF foreign-queue acquire/release barriers directly around the main scene `CommandEncoder` (reducing 5 `CommandEncoder` allocations per composited frame down to 1–3) if `wgpu-hal` barrier ordering permits clean interleaving.
- **Atomic `FB_DAMAGE_CLIPS` & partial compositing**: Forward accumulated surface damage rectangles into KMS `FB_DAMAGE_CLIPS` (helping PSR / self-refresh laptop panels save power) and optionally scissor-clip composited updates when no full-screen animations or crossfades are active.
- **Default high-refresh mode preference**: Ensure `pick_primary_connector` and Settings → Displays clearly surface native high-refresh modes (e.g., `240 Hz` alongside `144 Hz`) since higher scanout rate reduces average VBlank latency across both games and desktop apps.

---

## Summary Matrix

| Enhancement | Primary Target | Expected Impact | Config Option |
| --- | --- | --- | --- |
| `wp_tearing_control_v1` + async page flips | Uncapped fullscreen games | **-3 to -7 ms** latency @ 144 Hz | `tearing = "off" \| "fullscreen" \| "always"` |
| VRR (`VRR_ENABLED`) | Variable-FPS games & smooth desktop | Eliminates VBlank judder & quantization delay | `vrr = "off" \| "fullscreen_only" \| "on"` |
| Late-latching VBlank render scheduling | Composited apps & V-Synced games | **-1 to -6 ms** worst-case input/commit latency | `frame_scheduling = "immediate" \| "adaptive"` |
| Cursor-plane-only DRM updates | Static desktop & active pointer motion | Cuts mouse-move GPU/CPU load & prevents extra-frame stalls | Automatic (with software-cursor fallback) |
| `FB_DAMAGE_CLIPS` + barrier batching | Laptop power & 144–240 Hz composited CPU | Lower per-frame CPU overhead & PSR power savings | Automatic |
