# Work Packages & Parallel Workstreams: Component 03 — Multi-Monitor DRM/KMS, Hotplug, Fractional Scale & Display Color

This plan specifies **Component 03 (P0 — Login Blocker)** of the [Full Login Shell Roadmap](./README.md): upgrading `kylver-de` from a single-output prototype (`KylverState::output`, `pick_primary_connector`, hardcoded `1.0` fractional scale, unwired `DrmCtmController`, and sysfs-only brightness) to a daily-driver **multi-monitor Wayland/DRM compositor and display stack** with live `udev` hotplug, post-suspend/VT-resume re-enumeration, true per-output fractional scaling & rotation, crisp XWayland HiDPI, standard `zwlr_output_management_v1` / `zwlr_gamma_control_v1` interoperability, hardware-offloaded + shader-fallback Night Light, and asynchronous DDC/CI external monitor brightness.

Component 03 is an upstream foundation for **Component 02** (per-output `ext-session-lock-v1` surfaces and DPMS), **Component 06** (per-monitor PipeWire ScreenCast sources), **Component 08** (`kylver.monitor` Night Light + per-connector brightness and `kylver.indicators`), and **Component 09** (Settings Displays & Night Light pages). All changes uphold the strict 5-layer crate DAG in `deny.toml`, zero new `unsafe` in `kylver-compositor`, pure Elm state transitions in `kylver-core`, and Stage B single-pass Vulkan / Direct Scanout invariants.

---

## Current State vs. Target State

| Capability | Current State in `kylver-de` | Target State (End of Component 03) |
| --- | --- | --- |
| **Output State Model** | Single `KylverState::output: Output` + `KylverState::output_info: OutputSummary` (`state.rs:417,501`); single `CompositorState::output_size` (`kylver-core/src/lib.rs:638`); single `top_inset` | Pure `OutputId(u32)` & multi-output `CompositorState` in `kylver-core` + `OutputRegistry` (`HashMap<OutputId, ManagedOutput>`) in `kylver-compositor` with per-output `(x, y)`, mode, scale, transform, active workspace, exclusive zones, and real `mirror_of` cloning |
| **Multi-CRTC DRM/KMS** | `pick_primary_connector` (`drm.rs:4186`) returns only the first connected output; `DrmRuntime` owns one `drm_surface`, one `crtc`, one `gbm_swapchain`, one `scanout_swapchain`, and one `hw_cursor` (`drm.rs:934-962`) | Full bipartite connector↔encoder↔CRTC allocator across all connected displays; per-output `DrmOutputSlot` with independent `DrmSurface`, `Swapchain`, `ScanoutSwapchain`, `CpuDumbRing`, `DrmHardwareCursor`, `DrmCtmController`, VBlank pacing, and per-output Direct Scanout |
| **Hotplug & Post-Resume** | Zero `UdevBackend` registration (`drm.rs` only calls `udev::primary_gpu` at startup, line `4165`); `SessionEvent::ActivateSession` (`drm.rs:1269`) only resets the single existing `drm_surface` | Smithay `UdevBackend` attached to `calloop` handling live `UdevEvent::{Changed, Added, Removed}`; `SessionEvent::ActivateSession` triggers full connector/mode/EDID re-enumeration; disconnecting an output migrates its workspaces/windows and closes/re-anchors panels cleanly |
| **Fractional Scale (`wp_fractional_scale_v1`)** | `FractionalScaleHandler::new_fractional_scale` hardcodes `fs.set_preferred_scale(1.0)` (`state.rs:4969`); surfaces never update scale on output enter/leave or monitor reconfiguration | Dynamic scale tracking recomputing `preferred_scale` (`scale_120 / 120.0`, taking the max across overlapping outputs) on surface creation, `wl_output::enter`/`leave`, window move across outputs, and live `scale_120` updates |
| **GPU Scale, Rotation & Direct Scanout** | `drm.rs:1817-1825` hardcodes `scale: 1.0`, `transform: OutputTransform::Normal`, and `has_ctm_color_override: false`; `drm.rs:496,2128,3069` hardcode `Transform::Normal`; `SceneCompositor` assumes logical == physical coordinates and unrotated targets | True logical→physical projection (`scale_120 / 120.0`) and `OutputTransform` rotation/flip matrix in `SceneCompositor` (`scene.wgsl` + `backdrop_blur.rs` scissor mapping); scaled XCursor/client sprites; real `scale`/`transform` in `OutputScanoutCaps` and KMS plane configs (with safe fallback when plane lacks rotation) |
| **XWayland HiDPI** | `XWaylandHost` (`xwayland.rs`) never sets `client_scale`, XSETTINGS DPI, `Xft.dpi`, or RandR primary output; X11 apps render blurry on HiDPI displays | `XWaylandClientData.compositor_state.set_client_scale(scale)` synced to primary/max output scale, `X11Wm::set_xsettings` (`Xft/DPI`, `Gdk/WindowScalingFactor`, `Gdk/UnscaledDPI`), `Xft.dpi` Xresource update, and `X11Wm::set_randr_primary_output` |
| **Output & Gamma Protocols** | Only `wl_output` / `xdg_output` via `OutputManagerState`; no `zwlr_output_management_v1` or `zwlr_gamma_control_v1` | Spec-compliant `zwlr_output_management_v1` (atomic `test`/`apply` wrapping `OutputRegistry` + `MonitorConfigStore`) and `zwlr_gamma_control_v1` (per-CRTC gamma LUT + clean arbitration with built-in Night Light CTM) via Smithay's `wayland_protocols_wlr` re-export |
| **Night Light & Color Temp** | `DrmCtmController` (`ctm.rs`) is probed (`drm.rs:1403`) and reset on pause (`drm.rs:1255`) but never programmed; `has_ctm_color_override` hardcoded `false`; no Night Light state, schedule, IPC, or shader fallback | Pure-core `NightLightState` + solar schedule (sharing pure-Rust ephemeris extracted from `kylver-services::tz` into `kylver-core::astronomy`), smooth twilight transition, `kylverctl night-light` + `kylver_shell_v1` control, hardware CRTC `CTM` offload (keeping Direct Scanout active), and Vulkan post-composite 3×3 CTM shader fallback (`has_ctm_color_override = true`) when CRTC lacks `CTM` |
| **External Brightness (DDC/CI)** | `kylver-services/src/monitor.rs` reads/writes only `/sys/class/backlight/*` (single primary internal backlight) via synchronous `fs` / `brightnessctl` | Per-connector brightness map binding internal panels (`eDP-*`/`LVDS-*`/`DSI-*`) to sysfs/`brightnessctl` and external monitors to async non-blocking DDC/CI (`ddcutil` / `/dev/i2c-*` VCP `0x10`) with EDID/connector matching, TTL cache, and debounced per-display worker queue |

---

## Locked Architectural Decisions

1. **Unified Global Logical Coordinate Space & `OutputId` Registry (`kylver-core` + `kylver-compositor`):**
   - Introduce `OutputId(pub u32)` in `kylver-core` (`1..`, monotonic, never reused within a session) alongside `OutputSpec { id, name, logical_rect: Rect, scale_120: u32, transform: u8, top_inset: i32, bottom_inset: i32, left_inset: i32, right_inset: i32, active_workspace: u32, prev_workspace: u32, mirror_of: Option<OutputId>, enabled: bool }`.
   - Every output occupies a logical rectangle `[x, y, logical_w, logical_h]` in a single compositor-wide global logical coordinate space, where `logical_size = logical_output_size(phys_w, phys_h, scale_120, transform)` (`monitors.rs:189`).
   - Workspaces follow a **per-output active workspace** model (each non-mirrored enabled output displays a distinct active workspace; switching to a workspace already visible on another output focuses that output rather than duplicating the workspace; disconnecting an output migrates its workspaces and windows cleanly onto the fallback primary output).
   - `CompositorState::output_size()` and `active_workspace()` remain backwards-compatible accessors delegating to the focused/primary output so existing single-output unit tests and `LayoutEngine` plugins (`LayoutInput` remains output-local `(0, 0, logical_w, logical_h)`) continue working without breaking Luau layout scripts.
   - `KylverState` replaces `pub output: Output` and `pub output_info: OutputSummary` with `pub outputs: OutputRegistry` owning `BTreeMap<OutputId, ManagedOutput>` (each `ManagedOutput` owns its Smithay `Output`, `GlobalId`, `OutputSummary`, `PendingOutputChange` flag, and connector/EDID metadata). `KylverState::primary_output()` / `focused_output()` / `output_at(point)` provide ergonomic lookups.
   - **Real `mirror_of` Output Cloning:** When output `B` sets `mirror_of = Some("A")` (cycle-checked so `A -> A` and `A -> B -> A` are rejected), `B` is excluded from independent workspace assignment and pointer layout, and its DRM/compositor render pass either scans out a scaled/letterboxed view of `A`'s composited scene texture (`SceneTextureKey::ExternalView`) or renders `A`'s logical scene directly into `B`'s physical swapchain at `B`'s native mode/transform/scale — zero duplicate window ownership or input duplication.

2. **Multi-CRTC DRM/KMS Architecture, `udev` Hotplug & Post-Resume Re-Enumeration:**
   - Replace `pick_primary_connector` with a deterministic **bipartite connector↔CRTC allocator** (`allocate_connector_crtcs`) over all `connector::State::Connected` connectors that have at least one valid mode:
     1. First preserve any active `(connector, crtc)` pairs that are still connected (zero unnecessary flicker on hotplug of a second monitor).
     2. For newly connected connectors, prefer their kernel-assigned `current_encoder -> crtc` if unused, then run a deterministic augmenting-path (Kuhn) matching over each connector's `encoders -> possible_crtcs` bitmask so CRTC-constrained docks (e.g. DisplayPort MST hubs) find a valid assignment whenever one exists.
     3. Parse EDID (`"EDID"` connector blob property) in pure safe Rust (`edid.rs`) to populate `make` (3-letter PNP ID), `model` (descriptor `0xFC`), `serial` (descriptor `0xFF`), and `description` (`"<make> <model> (<connector>)"`) for `OutputSummary`, `zwlr_output_management_v1`, and DDC/CI connector matching.
   - Refactor `DrmRuntime` (`backend/drm.rs`) so all per-display hardware state lives in `DrmOutputSlot` keyed by `OutputId` (with reverse `HashMap<crtc::Handle, OutputId>` for O(1) `DrmEvent::VBlank(crtc)` routing):
     - Each `DrmOutputSlot` owns its own `connector::Handle`, `crtc::Handle`, `DrmSurface`, `Mode`, `available_modes`, `primary_plane_formats`, `overlay_plane_handles`, `overlay_plane_caps`, `active_overlay_planes`, `DrmHardwareCursor`, `DrmCtmController`, `DrmGammaController`, `ScanoutFormatSelection`, `Swapchain<GbmAllocator<DrmDeviceFd>>`, `ScanoutSwapchain`, `CpuDumbRing`, `ScanoutCpuFallback`, `current_frame`, `pending_frame`, `vblank_pending`, `needs_redraw`, `first_frame`, `DirectScanoutStats`, and per-output `BackdropBlurPipeline` (so concurrent multi-output frames never thrash ping-pong blur targets of different resolutions).
     - `StageBSceneHost` shares the single `VulkanHostContext`, `DmabufImportCache`, `ShmTextureCache`, `SinglePixelTextureCache`, `SceneCompositor`, `DecorationRenderHost`, `SsdSceneBuilder`, and `MemfdPanelHost` across all outputs — rendering each output independently on its own VBlank cadence (e.g., 144 Hz primary + 60 Hz secondary with zero cross-output VSync lockstep stalls).
   - Register Smithay's `UdevBackend::new(&seat_name)` on `calloop`:
     - On `UdevEvent::Changed { device_id }` matching the primary DRM card (or `Added`/`Removed` for secondary GPU logging), run `reconcile_drm_outputs(&mut rt)` which diffs kernel connectors against active `DrmOutputSlot`s: tears down disconnected slots, migrates workspaces/windows, sends `kylver_shell_panel_v1::closed` for panels pinned to removed outputs, removes stale `wl_output` globals, allocates CRTCs & surfaces for newly connected connectors, applies matching `MonitorConfigStore` entries (or auto-places right of the rightmost active output), updates `zwlr_output_management_v1` heads, and pushes an updated `CompositorSnapshot`.
     - On `SessionEvent::ActivateSession`, after `drm.activate(true)`, invoke the exact same `reconcile_drm_outputs(&mut rt)` pipeline (forcing `drm.get_connector(handle, true)` probe) so monitors plugged/unplugged while suspended or on another VT are immediately detected, and re-program every active CRTC's hardware CTM / gamma LUT before the first frame.

3. **True End-to-End Fractional Scaling, Rotation & XWayland HiDPI:**
   - **Wayland clients:** Remove the hardcoded `1.0` at `state.rs:4969`. Track each `wl_surface`'s entered `OutputId` set; whenever a surface enters/leaves an output or an output's `scale_120` changes, compute `preferred_scale_120 = max(entered_outputs.scale_120)` (falling back to the focused output's `scale_120`), call `with_fractional_scale(states, |fs| fs.set_preferred_scale(f64::from(preferred_scale_120) / 120.0))`, and emit `wl_surface::preferred_buffer_scale(ceil(scale))` + `preferred_buffer_transform(transform)` so both fractional-scale clients (`wp_fractional_scale_v1` + `wp_viewport`) and integer-scale clients (`wl_surface::set_buffer_scale`) render at full native sharpness.
   - **GPU rendering (`kylver-gpu`):** Extend `SceneFrame` (`compositor.rs:242`) with `logical_size: [f32; 2]`, `output_scale: f32`, `output_transform: OutputTransform`, and `color_matrix: Option<[f32; 9]>` (identity omitted for zero overhead):
     - Vertex shader `scene.wgsl` transforms logical coordinates `(rect_origin, rect_size, anchor_px)` directly into physical NDC via `output_scale` and the exact `OutputTransform` 2D orientation matrix (`Normal`, `Rotate90`, `Rotate180`, `Rotate270`, and `Flipped*`), scaling `corner_radius_px` and SDF AA width into physical pixels so rounded corners stay crisp at `1.25x`, `1.5x`, `1.6x`, `2.0x`, and rotated `90°`/`270°` outputs.
     - `BackdropBlurPipeline` transforms logical panel `BackdropBlurRegion` rects into physical rotated target coordinates before computing `set_scissor_rect` and blur sampling UVs.
     - `DrmHardwareCursor` and `StageBSceneHost` load XCursor sprites at `ceil(base_cursor_size * output_scale)` (`CursorThemeCache` keyed by `(CursorIcon, target_px)`), rotate/flip cursor pixel buffers when a DRM cursor plane lacks hardware rotation, and map logical pointer coordinates into physical rotated plane space.
     - `OutputScanoutCaps` receives the real `scale` and `transform` for every `DrmOutputSlot`; `queue_direct_scanout_planes` / `queue_composited_planes` pass the real KMS plane `Transform` only when the plane's `"rotation"` property advertises support, otherwise letting `SceneCompositor` pre-rotate into the physical scanout buffer with `Transform::Normal` on the KMS plane (preventing atomic commit rejections on drivers without primary-plane rotation).
   - **XWayland HiDPI (`xwayland.rs`):** Add `KylverState::sync_xwayland_scale()` invoked on XWayland ready and on any output scale/primary change:
     - Computes effective XWayland scale (integer `ceil(max_output_scale)` by default, or configurable fractional scale policy) and applies it via `xwayland_client.get_data::<XWaylandClientData>().compositor_state.set_client_scale(scale)` (which updates the shared `Arc<AtomicF64>` inside Smithay's `X11Wm` and every `X11Surface`).
     - Calls `xwm.set_randr_primary_output(Some(&primary.wl_output))` and `xwm.set_xsettings(...)` (`Xft/DPI = (96.0 * scale * 1024.0).round() as i32`, `Gdk/WindowScalingFactor = scale.round() as i32`, `Gdk/UnscaledDPI = 98_304`), and updates the root `RESOURCE_MANAGER` property with `Xft.dpi: <dpi>` so legacy X11/GTK2/Qt5/Wine/Steam apps scale crisply.

4. **Standard `zwlr_output_management_v1` & `zwlr_gamma_control_v1` Protocol Arbitration:**
   - Implement both protocols directly inside `kylver-compositor` using Smithay's already-allowed re-export `smithay::reexports::wayland_protocols_wlr::{output_management::v1::server::*, gamma_control::v1::server::*}` — **zero `Cargo.toml` or `deny.toml` changes required**.
   - **`zwlr_output_management_v1` (`output_management.rs`):** Exposes every `ManagedOutput` (including disabled connected outputs) as a `ZwlrOutputHeadV1` with physical size, make/model/serial, modes, enabled flag, position `(x, y)`, fractional scale (`f64`), transform, and adaptive sync placeholder. `ZwlrOutputConfigurationV1::{Test, Apply}` validates the full multi-head transaction (no duplicate heads, valid modes, non-zero scale, atomic CRTC feasibility) against `OutputRegistry` + DRM test commit (`commit_test` / mode validation), then applies atomically and persists via `MonitorConfigStore` — ensuring `wdisplays`, `kanshi`, `wlr-randr`, and portals stay 100% in sync with `kylverctl monitor` and `kylver.monitor`.
   - **`zwlr_gamma_control_v1` (`gamma_control.rs`):** Exposes per-output gamma table length (`crtc.gamma_length()` or `"GAMMA_LUT_SIZE"` property; `256` synthetic fallback on nested/headless for testability), reads the client's `memfd`/pipe `3 * size * sizeof(u16)` RGB ramp safely without blocking (`rustix` / `std::fs::File`), and programs KMS CRTC `"GAMMA_LUT"` blob (or legacy `drm.set_gamma`).
   - **Deterministic Color Priority / Arbitration:**
     - Linux KMS CRTC color pipeline applies `DEGAMMA_LUT -> CTM -> GAMMA_LUT` in hardware.
     - **Policy:** When an external `zwlr_gamma_control_v1` client (e.g. `gammastep`, `wlsunset`, `colord`, ICC calibrator) holds exclusive control of an output:
       - If the output supports independent hardware `GAMMA_LUT` **and** `CTM`, `zwlr_gamma_control_v1` owns `GAMMA_LUT` while built-in Night Light is **paused/suppressed on that output** (configurable: default `YieldToGammaClient` so users running `gammastep`/`wlsunset` never get double-warmed orange screens, reported clearly in `NightLightStatus::yielded_outputs`).
       - If an external gamma client disconnects or destroys its `zwlr_gamma_control_v1` handle, `GAMMA_LUT` immediately resets to linear identity and built-in Night Light smoothly resumes on the next tick.
       - A second client requesting `get_gamma_control` on an already-controlled output receives `zwlr_gamma_control_v1::failed` immediately per protocol spec.

5. **Night Light (`DrmCtmController`), Shared Pure-Rust Astronomy & Vulkan Shader Fallback:**
   - **Crate-layering-clean astronomy sharing (`deny.toml` compliant):** `kylver-compositor` (Layer 2) MUST NOT depend on `kylver-services` (Layer 3). Extract the pure `f64` solar ephemeris (`SolarPosition`, `DaylightKind`, `DaylightTimes`, `subsolar_point`, `solar_position`, `daylight_times`) from `crates/kylver-services/src/tz.rs` into `crates/kylver-core/src/astronomy.rs` (Layer 0, zero external deps beyond `std`), and re-export them verbatim from `kylver-services::tz` so all existing `kylver-services` callers and tests stay 100% unchanged while `kylver-compositor` can evaluate sunrise/sunset directly — even when `kylver-shell` is stopped or during screen lock.
   - **`NightLightConfig` & Smooth Transition (`kylver-core::night_light`):**
     - Supports modes: `Off`, `Manual { temperature_k: u32 }` (`1700..=6500`), `Schedule { day_temp_k, night_temp_k, start_minute, end_minute, transition_mins }`, and `AutoSolar { day_temp_k, night_temp_k, latitude_deg, longitude_deg, transition_mins }` (with smooth cosine interpolation over `transition_mins` around sunset/sunrise, handling `PolarDay`/`PolarNight` gracefully).
     - Persisted atomically to `~/.config/kylver/night_light.toml` (with `in_memory()` mode for tests).
     - Exposed via `ControlRequest::NightLight(NightLightCommand)` (`get`, `on`, `off`, `toggle`, `set-temp`, `set-schedule`, `set-solar`), `CompositorSnapshot::night_light: NightLightSnapshot`, `kylver_shell_v1` (`set_night_light` / `state_snapshot`), and `kylverctl night-light`.
   - **Hardware CTM vs. Shader Fallback:**
     - On each DRM output, if `slot.ctm.supported()` is `true` and the output is not yielded to `zwlr_gamma_control_v1`, program `slot.ctm.apply_kelvin(&drm, slot.crtc, effective_kelvin)` and set `OutputScanoutCaps::has_ctm_color_override = false` — **preserving 0-pass fullscreen Direct Scanout**.
     - If `!slot.ctm.supported()` (or in `nested.rs` where no CRTC exists) and `effective_kelvin != 6500`, set `OutputScanoutCaps::has_ctm_color_override = true` (forcing compositing cleanly) and pass the 3×3 matrix `ColorTransformMatrix::from_kelvin(effective_kelvin)` into `SceneCompositor`'s post-composite color pass (`scene.wgsl` final output pass / `ColorGradePass`), ensuring Night Light works identically on hardware without CRTC CTM, VMs, and nested dev sessions.

6. **Async Non-Blocking DDC/CI External Monitor Brightness (`kylver-services::monitor`):**
   - Extend `crates/kylver-services/src/monitor.rs` without blocking the shell `calloop` or UI render loop:
     - Model `DisplayBrightnessTarget { connector: String, backend: BrightnessBackend, available: bool, percent: u32, min_percent: u32, max_percent: u32, cached_at_ms: u64 }` where `BrightnessBackend` is `SysfsBacklight { device: String }` (internal panels `eDP-*`/`LVDS-*`/`DSI-*` via `/sys/class/backlight/*` + `brightnessctl` fallback) or `DdcCi { bus: u32, edid_model: Option<String>, edid_serial: Option<String> }` (external monitors).
     - **Discovery & Connector Binding:** Run asynchronous background discovery on `ServiceHub`'s `tokio` runtime: enumerate `/sys/class/drm/card*-<connector>/{status,edid,ddc/i2c-*}` to map each connected DRM connector directly to its kernel `i2c-<bus>` node (avoiding slow blind bus probing when kernel sysfs exposes the `ddc` symlink!), then query VCP `0x10` (Luminance) via native safe I2C/DDC or `ddcutil --bus <N> --terse getvcp 10` (with fallback to `ddcutil detect --terse` when sysfs `ddc` symlink is absent).
     - **Coalesced Write Queue & Caching:** DDC/CI I2C transactions take `40–120 ms` per command. Maintain a per-connector coalesced latest-value channel (`watch` / bounded mailbox) with `150 ms` slider debounce and `1.5 s` read-back holdoff (matching RuneShell's `omarchy.monitor` UX in `panel.luau:17`), caching the last confirmed value with a `30 s` refresh TTL so opening the monitor popup is instant (`0 ms` UI stall) and dragging the brightness slider never backs up `ddcutil` processes.
     - Keep `MonitorBrightnessService::offline()` / mock `DdcTransport` trait for deterministic unit tests without physical I2C hardware.

7. **Strict Layering, Zero-`unsafe` Expansion & Multi-Output CI Testability:**
   - Zero new `unsafe` blocks in `kylver-core`, `kylver-compositor`, `kylver-services`, or `kylver-shell-core`. Any Vulkan shader/uniform additions in `kylver-gpu` are 100% safe `wgpu` + `bytemuck::Pod` code.
   - Add virtual multi-output control commands to `HeadlessHandle` (`backend/headless.rs`) — `add_virtual_output`, `remove_virtual_output`, `reconfigure_output` — so headless integration tests in `mise run test` exercise multi-monitor hotplug, workspace migration, cross-output pointer crossing, fractional scale events, `zwlr_output_management_v1`, `zwlr_gamma_control_v1`, and Night Light without physical monitors.

---

## Parallel Execution Schedule & Dependency DAG

Work packages within the same **Wave** own strictly disjoint modules/crates so they can execute concurrently across git worktrees or agents without merge conflicts.

```mermaid
flowchart TD
    WP0["Wave 3.0: WP-03-0 Pure Multi-Output Model,\nAstronomy, Night Light Core & Protocol Types"]

    subgraph Wave31["Wave 3.1 — Registry, GPU Transforms & DDC/CI (3 Parallel)"]
        WP1["WP-03-1: Compositor OutputRegistry, Mirroring,\nCross-Output Pointer & Per-Output Shell Panels"]
        WP2["WP-03-2: GPU Fractional Scale, Output Rotation,\nScissor Math & Shader CTM Color Fallback"]
        WP3["WP-03-3: Async DDC/CI External Brightness &\nPer-Connector ServiceHub / Luau Bridge"]
    end

    subgraph Wave32["Wave 3.2 — Wayland Scaling, HiDPI & wlr Protocols (2 Parallel)"]
        WP4["WP-03-4: Live wp_fractional_scale_v1,\nScaled Cursors & XWayland HiDPI"]
        WP5["WP-03-5: zwlr_output_management_v1 &\nzwlr_gamma_control_v1 + CTM Arbitration"]
    end

    subgraph Wave33["Wave 3.3 — Bare-Metal Multi-CRTC DRM & Night Light (2 Parallel)"]
        WP6["WP-03-6: Multi-CRTC DRM/KMS Allocator,\nPer-Output Swapchains, udev Hotplug & Resume"]
        WP7["WP-03-7: Night Light Scheduler, DrmCtmController,\nShader Toggle & kylverctl night-light CLI"]
    end

    WP8["Wave 3.4: WP-03-8 Nested HiDPI/Color Parity,\nkylver.monitor UI Wiring & Multi-Monitor E2E Suite"]

    WP0 --> WP1
    WP0 --> WP2
    WP0 --> WP3

    WP1 --> WP4
    WP2 --> WP4
    WP1 --> WP5

    WP1 --> WP6
    WP2 --> WP6
    WP4 --> WP6
    WP5 --> WP6

    WP1 --> WP7
    WP2 --> WP7
    WP5 --> WP7

    WP3 --> WP8
    WP4 --> WP8
    WP6 --> WP8
    WP7 --> WP8
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Output Core & Registry** | Pure `OutputId` model, `OutputRegistry`, cross-output pointer/drag, mirroring, per-output `kylver_shell_v1` panels | `WP-03-0` → `WP-03-1` → `WP-03-8` |
| **WS-GPU Scale & Color** | Logical→physical scale, `OutputTransform` rotation/scissor, Vulkan shader CTM fallback, Direct Scanout caps | `WP-03-0` → `WP-03-2` → (`WP-03-6` ∥ `WP-03-7`) |
| **WS-HiDPI & Protocols** | Dynamic `wp_fractional_scale_v1`, scaled cursors, XWayland HiDPI, `zwlr_output_management_v1`, `zwlr_gamma_control_v1` | `WP-03-1` → (`WP-03-4` ∥ `WP-03-5`) → `WP-03-6` |
| **WS-Bare-Metal DRM & Hotplug** | Multi-CRTC matching, EDID parsing, per-output VBlank/swapchains, `UdevBackend` hotplug, post-resume re-enumeration | `WP-03-6` → `WP-03-8` |
| **WS-Night Light & Brightness** | Shared astronomy, `NightLightScheduler`, `DrmCtmController`, `kylverctl night-light`, async DDC/CI external brightness | `WP-03-0` → `WP-03-3` ∥ `WP-03-7` → `WP-03-8` |

---

## Detailed Work Packages (Waves 3.0–3.4)

### Wave 3.0 — Pure Core Model, Shared Astronomy & Protocol Contracts (Sequential Gate)

#### `WP-03-0`: Pure Multi-Output Model, `OutputId`, Astronomy & Night Light Core State
- **Owns:** `crates/kylver-core/src/{lib.rs,output.rs,astronomy.rs,night_light.rs}`, `crates/kylver-protocol/src/ipc.rs`, `protocols/kylver-shell-v1.xml`, `crates/kylver-services/src/tz.rs`
- **Depends on:** None
- **Reference sources:** `crates/kylver-core/src/lib.rs`, `crates/kylver-services/src/tz.rs`, `crates/kylver-protocol/src/ipc.rs`, `protocols/kylver-shell-v1.xml`
- **Tasks:**
  1. **Multi-output pure model (`crates/kylver-core/src/output.rs` + `lib.rs`):**
     - Define `OutputId(pub u32)` (`Copy, Clone, Eq, Ord, Hash`) and `OutputInsets { top: i32, bottom: i32, left: i32, right: i32 }`.
     - Define `OutputCoreState`:
       ```rust
       pub struct OutputCoreState {
           pub id: OutputId,
           pub name: String,
           pub logical_rect: Rect,        // global (x, y, logical_w, logical_h)
           pub scale_120: u32,
           pub transform: u8,
           pub insets: OutputInsets,
           pub active_workspace: u32,
           pub prev_workspace: u32,
           pub mirror_of: Option<OutputId>,
           pub enabled: bool,
       }
       ```
     - Extend `CompositorState` (`kylver-core/src/lib.rs:637`) to store `outputs: BTreeMap<OutputId, OutputCoreState>`, `focused_output: OutputId`, and `workspace_output: BTreeMap<u32, OutputId>` (assigning each workspace to an owning output while preserving single-output default `OutputId(1)` in `CompositorState::new(output_size)`).
     - Add pure `Action` variants:
       - `OutputAdded(OutputCoreState)`, `OutputUpdated(OutputCoreState)`, `OutputRemoved { id: OutputId }` (automatically migrates windows/workspaces to the remaining primary output and recomputes layout),
       - `FocusOutput { id: OutputId }`, `FocusOutputDirection(Direction)`, `MoveWindowToOutput { window: WindowId, output: OutputId }`,
       - `SetOutputInsets { output: OutputId, insets: OutputInsets }`,
       - `SwitchWorkspaceOnOutput { output: OutputId, workspace: u32 }`.
     - Add `Effect::OutputFocusChanged { output: OutputId }` and `Effect::WorkspacesMigrated { from: OutputId, to: OutputId, workspaces: Vec<u32> }`.
     - Keep `WindowPose` rects computed per-output in **output-local** logical coordinates during `LayoutEngine::compute(&LayoutInput)` (preserving 100% compatibility with all existing Luau layout plugins), then translate by `output.logical_rect.{x, y}` into global logical coordinates for cross-output hit-testing, grabs, and window summaries.
     - Update `ActiveGrab::Move` (`kylver-core/src/lib.rs:565`) so dragging a window across an output boundary detects `output_at(pointer)` and seamlessly transfers the window's workspace/output assignment on release (and live preview while crossing).
  2. **Extract pure solar ephemeris (`crates/kylver-core/src/astronomy.rs`):**
     - Move `SolarPosition`, `DaylightKind`, `DaylightTimes`, `subsolar_point`, `solar_position`, and `daylight_times` (pure `std` `f64` math, zero `chrono-tz` dependency) from `crates/kylver-services/src/tz.rs` into `kylver-core::astronomy`.
     - Re-export those exact types/functions in `crates/kylver-services/src/tz.rs` so existing `kylver-services` tests and callers compile unchanged while honoring `deny.toml`.
  3. **Pure Night Light state & schedule math (`crates/kylver-core/src/night_light.rs`):**
     - Define `NightLightMode`: `Off`, `Manual`, `Schedule { start_minute: u16, end_minute: u16 }`, `AutoSolar { latitude_deg: f64, longitude_deg: f64 }`.
     - Define `NightLightConfig { enabled: bool, mode: NightLightMode, day_temp_k: u32 /* default 6500 */, night_temp_k: u32 /* default 4000, clamped 1700..=6500 */, transition_mins: u16 /* default 30 */ }`.
     - Implement pure `evaluate_night_light_kelvin(cfg: &NightLightConfig, unix_secs: i64, local_utc_offset_secs: i32) -> NightLightEvaluation { active: bool, effective_kelvin: u32, progress: f32, next_transition_unix: Option<i64> }` using smooth half-cosine easing (`0.5 * (1.0 - cos(pi * t))`) over `transition_mins` around sunset/sunrise (or manual schedule boundaries), handling midnight wrap-around and `PolarDay`/`PolarNight` deterministically.
  4. **Protocol & IPC extensions (`crates/kylver-protocol/src/ipc.rs` + `protocols/kylver-shell-v1.xml`):**
     - Extend `OutputSummary` (`ipc.rs:766`) with `#[serde(default)] pub enabled: bool` (default `true`), `#[serde(default)] pub serial: String`, `#[serde(default)] pub active_workspace: u32`, and `#[serde(default)] pub gamma_controlled: bool` (all backwards-compatible via `#[serde(default)]`).
     - Extend `MonitorCommand::Set` (`ipc.rs:481`) with `#[serde(default, skip_serializing_if = "Option::is_none")] pub enabled: Option<bool>`.
     - Add `NightLightCommand` (`Get`, `On`, `Off`, `Toggle`, `Set { temperature_k, mode, start_minute, end_minute, latitude_deg, longitude_deg, transition_mins }`) and `ControlRequest::NightLight { command: NightLightCommand }`.
     - Add `NightLightSnapshot { enabled, active, mode, effective_kelvin, target_night_kelvin, hardware_ctm_active, yielded_outputs: Vec<String>, next_transition_unix: Option<i64> }` to `CompositorSnapshot`.
     - Add `set_night_light(enabled: uint, temperature_k: uint, mode: string)` request to `kylver_shell_manager_v1` in `protocols/kylver-shell-v1.xml` (bump interface version or document additive version 2 handling cleanly so existing `kylver-shell` bindings remain compatible).
- **Done criteria:** Pure unit tests in `kylver-core` verify multi-output workspace isolation, disconnect workspace/window migration, cross-output move grabs, solar ephemeris parity with `tz.rs` tests, Night Light manual/solar/midnight-wrap/polar-day transitions, and `kylver-protocol` JSON round-trips. `mise run deny` confirms zero layering violations.

---

### Wave 3.1 — Core Compositor Registry, GPU Scaling/Color & Async DDC/CI (3 Parallel Workstreams)

#### `WP-03-1`: Compositor `OutputRegistry`, Cross-Output Pointer/Drag, Mirroring & Per-Output `kylver_shell_v1` Panels
- **Owns:** `crates/kylver-compositor/src/{output_registry.rs (new),edid.rs (new),monitors.rs,state.rs (output/pointer/window sections),shell_protocol.rs,focus.rs,ipc.rs,backend/headless.rs}`
- **Depends on:** `WP-03-0`
- **Reference sources:** `crates/kylver-compositor/src/{state.rs,monitors.rs,shell_protocol.rs,ipc.rs,backend/headless.rs}`
- **Tasks:**
  1. **Safe EDID parser (`crates/kylver-compositor/src/edid.rs`, zero `unsafe`):**
     - Parse 128-byte EDID v1.3/v1.4 base blocks (header check, checksum validation, 3-char PNP manufacturer ID bytes `8..10`, physical cm→mm fallback, and 18-byte DTD/monitor descriptors `0xFC` product name, `0xFF` serial string, `0xFE` ASCII string) into `ParsedEdid { make, model, serial, description }`.
  2. **`OutputRegistry` (`crates/kylver-compositor/src/output_registry.rs`):**
     - Define `ManagedOutput`:
       ```rust
       pub struct ManagedOutput {
           pub id: OutputId,
           pub wl_output: Output,
           pub global: GlobalId,
           pub info: OutputSummary,
           pub logical_rect: Rect,
           pub mirror_of: Option<OutputId>,
           pub enabled: bool,
           pub pending_change: Option<PendingOutputChange>,
       }
       ```
     - Replace `KylverState::output` (`state.rs:501`) and `KylverState::output_info` (`state.rs:417`) with `pub outputs: OutputRegistry`.
     - Provide: `register_output(&mut self, dh, info) -> OutputId`, `remove_output(&mut self, dh, id)`, `update_output(&mut self, id, info)`, `output_by_name(&self, name)`, `output_at_point(&self, pt: Point<f64, Logical>) -> Option<&ManagedOutput>`, `clamp_pointer_to_outputs(&self, pos, prev_pos) -> Point<f64, Logical>` (clamps pointer onto the union of non-mirrored enabled output rects and smoothly slides along shared edges rather than teleporting across gaps!), and `primary_output(&self)`.
     - Validate `mirror_of` against cycles (`A -> A`, `A -> B -> A`) and missing targets; update `PendingOutputChange` in `monitors.rs` with `enabled: bool` and `mirror_of: Option<String>` and extend `SavedMonitorConfig` (`monitors.rs:18`) with `enabled: Option<bool>` and EDID fingerprint fallback (`serial: Option<String>`) so docked laptops re-match monitors even when DisplayPort MST connector numbering changes (`DP-3` vs `DP-5`).
  3. **Cross-output pointer, focus, windows & IPC (`state.rs`, `focus.rs`, `ipc.rs`):**
     - Update `KylverState::clamp_pointer` (`state.rs:2920`), `surface_under_pointer_with_window` (`state.rs:4078`), `popup_surface_under_pointer` (`state.rs:4212`), and pointer motion handling to operate in global logical coordinates, updating `focused_output` on pointer crossing or keyboard output focus (`FocusOutputDirection`) and keeping `wl_output::enter` / `wl_output::leave` accurate on every managed window, subsurface, popup, and DnD icon.
     - Update `apply_monitor_set` (`state.rs:2760`) and `handle_monitor_command` (`ipc.rs:1006`) so `MonitorCommand::{List, Get, Set}` address any connected monitor by connector name (including `enabled: Some(false)` to disable a head without physically unplugging it, refusing to disable the last active head).
     - Update `compositor_snapshot()` (`state.rs:1237`) to serialize all `OutputSummary` entries in deterministic layout order `(x, y, name)`.
  4. **Per-output `kylver_shell_v1` panels (`shell_protocol.rs`):**
     - In `CreatePanel` (`shell_protocol.rs:771`), bind the panel to the requested `wl_output` (`Output::from_resource`), store `output_id: Option<OutputId>` alongside `output_name`, send `wl_surface` enter strictly for that output, and send `panel_resource.configure(logical_w, logical_h, output.scale_120, output_name)` using that output's real `scale_120` (fixing the hardcoded `120` at `shell_protocol.rs:828`).
     - Compute per-output `OutputInsets` (`top`/`bottom`/`left`/`right` exclusive zones) in `ShellProtocolState::exclusive_insets_for_output(output_id)` and dispatch `Action::SetOutputInsets` whenever panel geometry/visibility/exclusive zone changes.
     - Replace `configure_all_panels` (`shell_protocol.rs:516`) with `configure_panels_for_output(output_id, logical_w, logical_h, scale_120, output_name)` and `close_panels_for_output(output_id)` (emitting `kylver_shell_panel_v1::closed` on monitor disconnect; panels with `output == None` such as launcher/modals re-anchor to the newly focused output).
     - Translate panel hit-testing in `surface_under_pointer` by `panel_output.logical_rect.{x, y}` so clicking the top bar or popups on a secondary monitor at `x = 2560` hits the exact right panel-local coordinates.
  5. **Headless multi-output test controls (`backend/headless.rs`):**
     - Add `HeadlessHandle::{add_virtual_output, remove_virtual_output, reconfigure_output}` driving `OutputRegistry` and `CompositorState` identically to DRM hotplug.
- **Done criteria:** Unit tests cover EDID parsing (valid, truncated, bad checksum, missing serial), cycle-free mirror validation, multi-rect pointer clamping & edge-sliding across offset monitors (e.g. 1440p left + 1080p right aligned at bottom), per-output exclusive zones, and headless tests verifying two virtual outputs receive distinct `wl_output` globals, independent workspaces, cross-output pointer clicks, and clean window/panel migration on output removal.

#### `WP-03-2`: GPU Fractional Scale Projection, Output Rotation/Scissor & Shader CTM Color Fallback
- **Owns:** `crates/kylver-gpu/src/{compositor.rs,shaders/scene.wgsl,backdrop_blur.rs,direct_scanout.rs}`, `crates/kylver-compositor/src/backend/scene.rs`
- **Depends on:** `WP-03-0`
- **Reference sources:** `crates/kylver-gpu/src/{compositor.rs,shaders/scene.wgsl,direct_scanout.rs}`, `crates/kylver-compositor/src/backend/scene.rs`
- **Tasks:**
  1. **Logical→physical projection & output rotation in `SceneCompositor` (`kylver-gpu/src/{compositor.rs,shaders/scene.wgsl}`):**
     - Extend `SceneFrame` (`compositor.rs:242`) with:
       ```rust
       pub logical_size: [f32; 2],         // output logical dimensions after transform
       pub output_scale: f32,              // scale_120 / 120.0 (e.g. 1.25, 1.5, 2.0)
       pub output_transform: OutputTransform,
       pub color_matrix: Option<[f32; 9]>, // None when HW CTM or identity 6500K
       ```
     - Update `QuadUniforms` (`compositor.rs:58` & `scene.wgsl:19`, preserving 16-byte WGSL alignment) to include output logical-to-physical NDC transform basis (`ndc_x_axis: vec2<f32>`, `ndc_y_axis: vec2<f32>`, `ndc_origin: vec2<f32>`) and `output_scale: f32`:
       - Vertex shader computes `logical_pos = u.rect_origin + u.anchor_px + rotated` (unchanged logical pose math), then maps `ndc = u.ndc_origin + logical_pos.x * u.ndc_x_axis + logical_pos.y * u.ndc_y_axis`.
       - This handles all 8 `OutputTransform` orientations (`Normal`, `Rotate90`, `Rotate180`, `Rotate270`, `Flipped*`) AND arbitrary fractional `output_scale` (`0.5x..=4.0x`) in 2 fused multiply-adds per vertex, with zero precision loss.
       - Fragment shader scales `d_screen = d_local * max(u.scale * u.output_scale, 0.0001)` so analytical SDF rounded-corner anti-aliasing stays exactly 1 physical pixel wide at any fractional scale.
     - Add an optional lightweight full-screen `ColorMatrixPass` (3×3 row-major RGB matrix applied in linear/display space when `frame.color_matrix.is_some()`) inside `SceneCompositor` (or directly in `fs_main` when no backdrop blur is active, and as a final post-blur pass when blur is active so blurred backdrops are also color-corrected identically to hardware CRTC CTM!). Ensure `color_matrix == None` executes **0 extra passes** and **0 extra shader work**.
  2. **Rotated & scaled scissor math in `BackdropBlurPipeline` (`crates/kylver-gpu/src/backdrop_blur.rs`):**
     - Add helper `logical_rect_to_physical_transformed(rect: Rect, logical_size: [f32; 2], phys_size: (u32, u32), output_scale: f32, transform: OutputTransform) -> Rect` and apply it to `BackdropBlurRegion` bounds, blur halo padding, shadow offset/spread, and `set_scissor_rect` clamping so frosted-glass panels on `1.25x` / `1.5x` / `90°`-rotated monitors sample the exact underlying physical pixels with zero misalignment.
  3. **Per-output & mirror rendering in `StageBSceneHost` (`crates/kylver-compositor/src/backend/scene.rs`):**
     - Add `OutputRenderTargetSpec { output_id: OutputId, logical_rect: Rect, physical_size: (u32, u32), scale: f32, transform: OutputTransform, mirror_source: Option<OutputId>, color_matrix: Option<[f32; 9]> }` passed into `render_output_frame_into_view(...)`.
     - Filter visible windows, popups, X11 override-redirect windows, overview items, and `kylver-shell` panels to the target output's active workspace (or `mirror_source`'s active workspace when mirroring!), subtracting `logical_rect.{x, y}` so all scene items enter `SceneCompositor` in output-local logical coordinates.
     - When mirroring a source output whose aspect ratio differs from the mirror target, compute aspect-preserving letterbox/pillarbox scale + centering rect in `StageBSceneHost`.
     - Render `kylver-ssd` and `DecorationRenderHost` surfaces at `ceil(logical_dim * output_scale)` physical resolution so floating titlebars, borders, and overview labels are razor-sharp on HiDPI displays.
     - Ensure `StageBSceneHost::evaluate_direct_scanout` (`scene.rs:1579`) maps candidate rects through `output_scale` and checks `caps.scale`, `caps.transform`, and `caps.has_ctm_color_override` accurately (updating `kylver-gpu/src/direct_scanout.rs` to verify fractional scale fullscreen tolerance cleanly when a client renders at native physical resolution via `wp_viewport`).
- **Done criteria:** Headless `llvmpipe` pixel tests in `kylver-gpu` verify: (a) a `1920×1080` physical target at `scale = 1.5` (`1280×720` logical) composites quads and rounded SDF corners at exact physical pixel coordinates, (b) `Rotate90`, `Rotate180`, and `Rotate270` orientations map top-left logical quadrants to the exact expected physical corners, (c) `BackdropBlurPipeline` blurs strictly inside the transformed physical panel region under `1.5x` + `Rotate90`, and (d) `color_matrix = Some(from_kelvin(3400))` attenuates blue/green channels identically to `ColorTransformMatrix::from_kelvin(3400)` while `color_matrix = None` leaves pixels bit-exact.

#### `WP-03-3`: Async DDC/CI External Monitor Brightness & Per-Connector Binding
- **Owns:** `crates/kylver-services/src/monitor.rs`, `crates/kylver-services/src/lib.rs` (snapshot/command wiring), `crates/kylver-shell-core/src/{host.rs,luau_host.rs}`
- **Depends on:** `WP-03-0`
- **Reference sources:** `crates/kylver-services/src/monitor.rs`, RuneShell `extensions/omarchy.monitor/{init.luau,panel.luau}`
- **Tasks:**
  1. **Per-connector brightness model (`crates/kylver-services/src/monitor.rs`):**
     - Preserve existing `BacklightStatus`, `read_backlight_status`, `set_backlight_percent`, and `adjust_backlight_percent` for backwards compatibility, and add:
       ```rust
       #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
       #[serde(tag = "kind", rename_all = "kebab-case")]
       pub enum BrightnessBackend {
           Sysfs { device: String },
           DdcCi { bus: u32 },
           Unavailable,
       }

       #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
       pub struct DisplayBrightnessInfo {
           pub connector: String,
           pub available: bool,
           pub percent: u32,
           pub backend: BrightnessBackend,
       }
       ```
     - Implement DRM sysfs connector-to-I2C discovery (`discover_connector_i2c_buses_in(drm_root: &Path)`): scan `/sys/class/drm/card*-<connector>/ddc/i2c-*` (and `/sys/class/drm/card*-<connector>/i2c-*`) to bind e.g. `DP-1 -> /dev/i2c-7` in `< 2 ms` without stalling on unrelated SMBus/GPU I2C adapters. Fall back to parsing `ddcutil detect --terse` (matching EDID model/serial or connector name) when sysfs lacks a `ddc` symlink (e.g. NVIDIA proprietary driver without `i2c-dev` DRM symlink).
     - Abstract DDC/CI I/O behind `trait DdcTransport: Send + Sync`:
       - Production `DdcutilTransport` invokes `tokio::process::Command::new("ddcutil")` with `--bus <N> --sleep-multiplier 0.4 --terse getvcp 10` / `setvcp 10 <pct>` (bounded `3s` timeout per invocation; graceful `Unavailable` if `ddcutil` is not installed or user lacks `i2c` group permissions, logging a single actionable hint).
       - Optional fast-path native `/dev/i2c-*` probe check (`i2c` permissions check for `kylverctl doctor` diagnostics).
       - Mock `InMemoryDdcTransport` for deterministic unit tests.
  2. **Async `MonitorBrightnessService` with coalesced writes & caching:**
     - Maintain per-connector `DisplayBrightnessInfo` cache with `30 s` refresh TTL and `1.5 s` post-write readback holdoff (so rapid slider drags show smooth optimistic UI without flickering back to stale DDC readback values — matching RuneShell `omarchy.monitor/panel.luau:17`).
     - Per-connector coalesced latest-value worker (`tokio::sync::watch` per bus) with `150 ms` debounce: if the user drags a slider from `80% -> 40%`, intermediate values are dropped and only the final value is written to I2C, guaranteeing at most 1 in-flight `ddcutil` command per physical I2C bus.
     - Re-trigger discovery automatically when `CompositorSnapshot.outputs` adds or removes a connector.
  3. **Wire per-connector brightness into `ServiceHub` & `kylver-shell-core` (`luau_host.rs`):**
     - Expose `ServiceSlice::Monitors` (or extend compositor/monitor slice in `ShellSnapshot`) with `brightness_by_connector: BTreeMap<String, DisplayBrightnessInfo>`.
     - Extend `shell.compositor.brightness_get(connector?: string)` and `shell.compositor.brightness_set(percent: number, connector?: string)` in `crates/kylver-shell-core/src/luau_host.rs:953` (keeping 0-arg / 1-arg forms backwards-compatible for internal/focused display while allowing per-monitor sliders for external DDC/CI displays).
- **Done criteria:** Unit tests in `kylver-services::monitor` verify mock sysfs `card0-DP-1/ddc/i2c-7` discovery, `ddcutil --terse getvcp 10` output parsing (`VCP 10 C 65 100`), coalescing 20 rapid writes into <= 2 transport calls, write holdoff suppression, graceful `Unavailable` when `ddcutil` is absent, and `luau_host` per-connector bridge tests.

---

### Wave 3.2 — Fractional Scaling, XWayland HiDPI & Standard Output/Gamma Protocols (2 Parallel Workstreams)

#### `WP-03-4`: Live `wp_fractional_scale_v1`, Scaled Cursors & XWayland HiDPI
- **Owns:** `crates/kylver-compositor/src/{state.rs (fractional scale & surface enter/leave sections),cursor_theme.rs,xwayland.rs}`
- **Depends on:** `WP-03-1`, `WP-03-2`
- **Reference sources:** `crates/kylver-compositor/src/state.rs:4965-4973`, `crates/kylver-compositor/src/cursor_theme.rs`, `crates/kylver-compositor/src/xwayland.rs`
- **Tasks:**
  1. **Dynamic `wp_fractional_scale_v1` & surface output tracking (`state.rs`):**
     - Store per-surface entered `OutputId` list in surface user data (`SurfaceOutputState { entered: SmallVec<[OutputId; 4]>, last_scale_120: u32, last_transform: u8 }`).
     - Replace the hardcoded `fs.set_preferred_scale(1.0)` in `FractionalScaleHandler::new_fractional_scale` (`state.rs:4969`) with `self.sync_surface_preferred_scale(&surface)`:
       - Computes `scale_120` = max `scale_120` across the surface's entered outputs (or focused output if not yet entered).
       - Calls `with_fractional_scale(states, |fs| fs.set_preferred_scale(f64::from(scale_120) / 120.0))`.
       - Emits `wl_surface::preferred_buffer_scale(ceil_scale_i32)` (v6+) and `wl_surface::preferred_buffer_transform(wl_transform)` (v6+) whenever changed.
     - Implement `KylverState::update_surface_outputs(&mut self, surface: &WlSurface, bounds: Rect)` invoked whenever:
       - a managed window / popup / subsurface / DnD icon / `kylver_shell_v1` panel is created or moves/resizes across outputs,
       - an output's `scale_120`, `transform`, `x`, `y`, or mode changes (`apply_output_info_to_wayland`),
       - an output is added or removed.
     - Diffs overlapping non-mirrored enabled outputs against `entered`, emitting `wl_output::enter` / `wl_output::leave` and invoking `sync_surface_preferred_scale` recursively down the subsurface tree (`with_surface_tree_downward`).
  2. **Scale-aware cursor sprite cache (`crates/kylver-compositor/src/cursor_theme.rs`):**
     - Extend `CursorThemeCache` (`cursor_theme.rs:157`) so `get_scaled(&mut self, icon: CursorIcon, scale_120: u32) -> &CursorSprite` caches sprites keyed by `(CursorIcon, target_px)` where `target_px = ((f64::from(self.base_size) * f64::from(scale_120)) / 120.0).round().clamp(16.0, 256.0) as u32`.
     - When a theme lacks an exact size frame in the XCursor binary, cleanly bilinear-scale the closest parsed frame (or upscale the built-in fallback arrow) and scale `(hotspot_x, hotspot_y)` proportionally so cursor size stays visually constant across a 1.0× 1080p monitor and a 2.0× 4K monitor.
     - Add `CursorSprite::transformed(self, transform: OutputTransform) -> CursorSprite` (pure safe pixel rotation/flip + hotspot coordinate remapping) for KMS hardware cursor planes on rotated displays when the kernel cursor plane lacks rotation support.
  3. **XWayland HiDPI scaling (`crates/kylver-compositor/src/xwayland.rs`):**
     - Add `KylverState::sync_xwayland_scale(&mut self)`:
       - Derives target XWayland scale from active outputs: integer `ceil(max_scale_120 / 120.0)` clamped to `1.0..=4.0` (so X11 apps render at crisp native resolution on 2× 4K monitors without blurry XWayland upscaling, with an optional `xwayland_scale_mode: Auto | Native | Unscaled` override in config).
       - Updates `xwayland_client.get_data::<XWaylandClientData>()` via `compositor_state.set_client_scale(scale)` (which live-updates the shared `Arc<AtomicF64>` inside Smithay `X11Wm` and all `X11Surface`s!).
       - Calls `xwm.set_randr_primary_output(Some(&primary.wl_output))` whenever the primary output changes.
       - Calls `xwm.set_xsettings(...)` with `Xft/DPI = (96.0 * scale * 1024.0).round() as i32`, `Gdk/WindowScalingFactor = scale.round() as i32`, and `Gdk/UnscaledDPI = 98_304`.
       - Updates X11 `RESOURCE_MANAGER` (`Xft.dpi: <round(96 * scale)>`) asynchronously (via `xrdb -merge` with `DISPLAY` set, non-blocking / best-effort if `xrdb` is installed, or direct X11 root property update) and updates `xwm.set_cursor(...)` using the scaled cursor sprite.
     - Replace all three `self.output.enter(...)` calls in `xwayland.rs:197,274,576` with `self.update_surface_outputs(...)`.
- **Done criteria:** Headless Wayland client tests verify: (a) a client binding `wp_fractional_scale_manager_v1` receives `preferred_scale(150)` on a `1.25x` output immediately upon surface enter, (b) changing output scale to `240` (`2.0x`) pushes `preferred_scale(240)` and `wl_surface::preferred_buffer_scale(2)` without recreating the surface, (c) moving a window from a `1.0x` output to a `1.5x` output sends `leave(out1)`, `enter(out2)`, and `preferred_scale(180)`. Unit tests in `cursor_theme.rs` verify scaled hotspot math and `90°`/`180°`/`270°` sprite transforms. Unit tests verify XWayland scale & `Xft/DPI` calculation.

#### `WP-03-5`: Standard `zwlr_output_management_v1` & `zwlr_gamma_control_v1` Protocols + Gamma/CTM Arbitration
- **Owns:** `crates/kylver-compositor/src/{output_management.rs (new),gamma_control.rs (new)}`, `crates/kylver-compositor/src/state.rs` (global registration & dispatch wiring)
- **Depends on:** `WP-03-1`
- **Reference sources:** `crates/kylver-compositor/src/capture.rs:1527-1650` (reference pattern for `smithay::reexports::wayland_protocols_wlr` global/dispatch), `crates/kylver-compositor/src/monitors.rs`, `crates/kylver-compositor/src/ctm.rs`
- **Tasks:**
  1. **`zwlr_output_management_v1` v4 (`crates/kylver-compositor/src/output_management.rs`):**
     - Use `smithay::reexports::wayland_protocols_wlr::output_management::v1::server::{zwlr_output_manager_v1, zwlr_output_head_v1, zwlr_output_mode_v1, zwlr_output_configuration_v1, zwlr_output_configuration_head_v1}` (zero new crate deps, `deny.toml` compliant).
     - Maintain a monotonic `serial: u32` bumped on every `OutputRegistry` topology/mode/scale/transform/enable change.
     - On client bind: emit `head` for every known connected output (`name`, `description`, `physical_size`, `mode` list with `size`/`refresh`/`preferred`, `enabled`, `current_mode`, `position`, `transform`, `scale`, `make`, `model`, `serial_number`), followed by `done(serial)`.
     - Handle `create_configuration(serial)`:
       - Reject stale `serial` immediately on `test`/`apply` with `cancelled`.
       - Validate head configuration requests (`enable_head`, `disable_head`, `set_mode`, `set_custom_mode`, `set_position`, `set_transform`, `set_scale` converted cleanly to `scale_120 = (scale * 120.0).round().clamp(60.0, 480.0) as u32`), rejecting duplicate heads or disabling all outputs with `failed` (or protocol error `already_configured_head` / `invalid_scale` / `invalid_transform` per spec).
       - On `Test`: validate against `OutputRegistry` available modes + backend dry-run validator callback (`Option<Box<dyn Fn(&[PendingOutputChange]) -> Result<(), String>>>` wired to DRM atomic `TEST_ONLY` check when on DRM) and emit `succeeded` or `failed`.
       - On `Apply`: validate, apply atomically to `OutputRegistry`, persist via `MonitorConfigStore`, queue `PendingOutputChange`s for DRM/nested, emit `succeeded`, and broadcast updated heads + new `done(serial)` to all bound managers.
  2. **`zwlr_gamma_control_v1` v1 (`crates/kylver-compositor/src/gamma_control.rs`):**
     - Use `smithay::reexports::wayland_protocols_wlr::gamma_control::v1::server::{zwlr_gamma_control_manager_v1, zwlr_gamma_control_v1}`.
     - Define `GammaLut { size: usize, red: Vec<u16>, green: Vec<u16>, blue: Vec<u16> }` (100% safe Rust) with `GammaLut::identity(size)` and `GammaLut::to_drm_lut_blob(&self) -> Vec<u8>` (`struct drm_color_lut { __u16 red, green, blue, reserved; }`, 8 bytes/entry).
     - Track per-`OutputId` active exclusive gamma control handle:
       - On `get_gamma_control(id, output)`: resolve `OutputId` via `Output::from_resource(&output)`. If output is disabled/removed, has `gamma_size == 0`, or is already controlled by another live `ZwlrGammaControlV1`, immediately send `failed` and mark inert. Otherwise bind exclusive ownership and send `gamma_size(size)`.
       - On `set_gamma(fd)`: verify exact readable byte length `3 * size * 2` (`MAX_GAMMA_LUT_SIZE = 4096` safety cap), read non-blocking / bounded into `GammaLut`, reject malformed/short/oversized payloads with protocol error `invalid_gamma`, and queue `PendingGammaUpdate::Set(GammaLut)` on that `OutputId`.
       - On `destroy` or client disconnect: release ownership, queue `PendingGammaUpdate::Reset`, and trigger Night Light resume evaluation.
  3. **Gamma ↔ Night Light arbitration contract (`ColorControlArbiter`):**
     - Pure function `resolve_output_color_policy(output_id, gamma_owner_active: bool, night_light_kelvin: u32, hw_ctm_supported: bool) -> OutputColorPlan`:
       - When `gamma_owner_active == true`: `gamma_lut = ClientLut`, `ctm_matrix = Identity` (Night Light yields so external tools like `wlsunset`/`gammastep`/`colord` have uncorrupted control), `shader_ctm = None`, `has_ctm_color_override = false`.
       - When `gamma_owner_active == false` and `night_light_kelvin != 6500`: `gamma_lut = Identity`, if `hw_ctm_supported` then `ctm_matrix = from_kelvin`, `shader_ctm = None`, `has_ctm_color_override = false`; else `ctm_matrix = Identity`, `shader_ctm = Some(from_kelvin)`, `has_ctm_color_override = true`.
       - When neutral (`6500K`) and no gamma client: both identity, `has_ctm_color_override = false`.
- **Done criteria:** Headless Wayland protocol integration tests verify: (a) a real Wayland client binding `zwlr_output_manager_v1` enumerates 2 virtual heads, runs `test` and `apply` to reposition & rescale `DP-2` to `1.5x` + `Rotate90`, receives `succeeded` + new `done(serial)`, and sees updated `CompositorSnapshot` & `monitors.toml`; (b) a stale serial configuration receives `cancelled`; (c) a `zwlr_gamma_control_v1` client receives `gamma_size`, uploads a valid RGB ramp via `memfd`, blocks a second competing client with `failed`, yields Night Light on that output, and restores Night Light immediately upon destroying its control handle.

---

### Wave 3.3 — Bare-Metal Multi-CRTC DRM/KMS, Hotplug & Night Light Wiring (2 Parallel Workstreams)

#### `WP-03-6`: Multi-CRTC DRM/KMS Allocation, Per-Output Swapchain/VBlank, Runtime `udev` Hotplug & Post-Resume Re-Enumeration
- **Owns:** `crates/kylver-compositor/src/backend/drm.rs` (multi-CRTC refactor, `DrmOutputSlot`, `UdevBackend`, `ActivateSession`, `DrmGammaController`)
- **Depends on:** `WP-03-1`, `WP-03-2`, `WP-03-4`, `WP-03-5`
- **Reference sources:** `crates/kylver-compositor/src/backend/drm.rs`, `crates/kylver-gpu/src/{scanout_target.rs,direct_scanout.rs}`
- **Tasks:**
  1. **Bipartite connector↔CRTC allocator (`allocate_connector_crtcs`, pure testable planner):**
     - Replace `pick_primary_connector` (`drm.rs:4186`) with `discover_connected_outputs(drm: &DrmDevice, probe: bool)` + pure `allocate_connector_crtcs(connectors: &[ConnectorCrtcCandidate], existing: &[(connector::Handle, crtc::Handle)]) -> Vec<(connector::Handle, crtc::Handle)>`:
       - Preserves active `(connector, crtc)` bindings first (zero flicker on secondary hotplug).
       - Uses deterministic augmenting-path bipartite matching over `possible_crtcs` so all connected outputs receive distinct CRTCs whenever hardware permits; logs structured warning if connected displays exceed physical CRTC count (marking overflow connectors as `enabled = false` in `OutputRegistry` so `zwlr_output_management_v1` / `kylver.monitor` can still see and toggle them).
     - Read `"EDID"` property blob per connector and decode via `crate::edid::parse_edid` to populate `make`, `model`, `serial`, and `description`.
  2. **Per-output `DrmOutputSlot` & independent VBlank/scanout loop:**
     - Extract per-output fields from `DrmRuntime` (`drm.rs:925-975`) into `struct DrmOutputSlot`:
       - Hardware handles: `output_id`, `connector`, `crtc`, `drm_surface`, `available_modes`, `current_mode`, `physical_size`, `scale_120`, `transform`, `mirror_of`, `enabled`.
       - Plane & color controllers: `primary_plane_formats`, `primary_plane_supported_transforms`, `overlay_plane_handles`, `overlay_plane_caps`, `active_overlay_planes`, `hw_cursor: DrmHardwareCursor`, `ctm: DrmCtmController`, `gamma: DrmGammaController`, `supports_in_fence`.
       - Presentation swapchain: `scanout_config`, `gbm_swapchain`, `scanout_swapchain`, `cpu_dumb_ring`, `cpu_fallback`, `backdrop_blur: BackdropBlurPipeline`, `current_frame`, `pending_frame`, `vblank_pending`, `needs_redraw`, `first_frame`, `last_frame_direct_scanout`, `scanout_stats`.
     - `DrmRuntime` owns `outputs: BTreeMap<OutputId, DrmOutputSlot>` and `crtc_to_output: HashMap<crtc::Handle, OutputId>`, while sharing `drm`, `drm_fd`, `gbm`, `exporter`, `client_fb_cache`, `overlay_fb_cache`, `explicit_sync`, `pending_release_syncs`, `scene`, and `panel_host`.
     - On `DrmEvent::VBlank(crtc)` (`drm.rs:1304`): look up `output_id = rt.crtc_to_output.get(&crtc)`, advance ONLY that slot's `current_frame = slot.pending_frame.take()`, clear `slot.vblank_pending = false`, send frame callbacks for surfaces visible on that output, and flush `frame_done` for panels pinned to that output — enabling mixed-refresh multi-monitor setups (e.g. `144 Hz` + `60 Hz`) without throttling the faster panel.
     - Render each ready slot (`!slot.vblank_pending && slot.needs_redraw && slot.enabled`) independently:
       - Populate `OutputScanoutCaps` with **real** `scale: f32::from(slot.scale_120) / 120.0`, **real** `transform` (mapped from `slot.transform`), and **real** `has_ctm_color_override` from `ColorControlArbiter` (eliminating `drm.rs:1819,1820,1824` hardcodes!).
       - Check primary/overlay/cursor plane `"rotation"` property support; pass real `Transform` on planes only when supported, otherwise pre-rotate in `SceneCompositor` / `CursorSprite::transformed` and pass `Transform::Normal` to KMS (eliminating `drm.rs:496,2128,3069` hardcodes).
       - Update `DrmHardwareCursor` to activate ONLY on the single `DrmOutputSlot` currently containing `state.pointer_location` (hiding the hardware cursor plane cleanly on all other outputs!).
       - Program `DrmGammaController` (`"GAMMA_LUT"` blob property with fallback to legacy `drm.set_gamma`) whenever `gamma_control` queues a `PendingGammaUpdate`.
  3. **Runtime `udev` hotplug & post-resume re-enumeration:**
     - Instantiate `UdevBackend::new(&seat_name)` and register it on `calloop` (`handle.insert_source(udev_backend, ...)`):
       - On `UdevEvent::Changed { device_id }` matching `primary_node.dev_id()`, invoke `reconcile_drm_outputs(rt, /*force_probe=*/ true)`.
       - On `UdevEvent::Added` / `UdevEvent::Removed` for secondary DRM nodes, log cleanly (and guard against removing the primary GPU without crashing).
     - `reconcile_drm_outputs(rt, force_probe)`:
       1. Probe all connectors via `drm.get_connector(h, force_probe)` and recompute `allocate_connector_crtcs`.
       2. Tear down disconnected `DrmOutputSlot`s: release `hw_cursor`, reset `ctm`/`gamma`, drop `drm_surface` & swapchains, call `rt.state.remove_output(output_id)` (migrating workspaces/windows to fallback output and closing orphaned panels), and clean `crtc_to_output`.
       3. For existing connected connectors whose mode list changed (e.g. HDMI receiver/KVM switch EDID change), refresh `available_modes` and re-validate current mode.
       4. For newly connected connectors: look up `MonitorConfigStore` by connector name (or EDID serial fallback), select best mode, compute auto-layout `(x, y)` (immediately to the right of the rightmost existing output if unsaved), create `DrmSurface` + swapchain + `DrmHardwareCursor` + `DrmCtmController::probe` + `DrmGammaController::probe`, register in `rt.state.outputs`, and mark `first_frame = true`.
       5. Sync `zwlr_output_management_v1` heads, `sync_xwayland_scale()`, `pointer_location` clamping, and `push_shell_state_snapshot()`.
     - In `SessionEvent::ActivateSession` (`drm.rs:1269`): after `rt.drm.activate(true)`, run `reconcile_drm_outputs(rt, true)`, reset remaining active `DrmSurface`s and swapchains, reinitialize each slot's `hw_cursor`, and invalidate/re-apply each slot's `ctm` and `gamma` controllers so hardware color state is restored immediately on resume from suspend or VT switch.
     - In `SessionEvent::PauseSession` (`drm.rs:1252`): release every slot's `hw_cursor`, reset every slot's `ctm` and `gamma` back to identity, clear in-flight frames/overlays across all slots, and pause `libinput` + `drm`.
- **Done criteria:** Pure unit tests in `drm.rs` verify: (a) bipartite connector↔CRTC allocation under overlapping `possible_crtcs` masks (including 3-monitor MST dock constraints and CRTC starvation overflow), (b) existing CRTC preservation during hotplug of a 2nd monitor, (c) multi-output hardware cursor activation strictly on the pointer-containing output, (d) `DrmGammaController` blob lifecycle & zero-leak error cleanup (mirroring `ctm.rs` tests), and (e) `apply_drm_output_change` dispatching to the exact target `OutputId` including enable/disable and mirror transitions.

#### `WP-03-7`: Night Light Scheduler, `DrmCtmController` Wiring, Shader Fallback Toggle & `kylverctl night-light` CLI
- **Owns:** `crates/kylver-compositor/src/{night_light.rs (new),ctm.rs,ipc.rs (night-light handler),shell_protocol.rs (set_night_light handler)}`, `crates/kylver-compositor/src/backend/{drm.rs (CTM apply hook),nested.rs (shader CTM hook)}`, `crates/kylverctl/src/{cli.rs,format.rs}`
- **Depends on:** `WP-03-1`, `WP-03-2`, `WP-03-5`
- **Reference sources:** `crates/kylver-compositor/src/ctm.rs`, `crates/kylver-core/src/night_light.rs`, RuneShell `extensions/omarchy.indicators/night_light.luau`, `crates/kylverctl/src/{cli.rs,format.rs}`
- **Tasks:**
  1. **Compositor Night Light manager (`crates/kylver-compositor/src/night_light.rs`):**
     - Manage `NightLightManager` owning persisted `~/.config/kylver/night_light.toml` (`NightLightConfig`), cached current `NightLightEvaluation`, smooth transition tick cadence (`1 s` during active sunrise/sunset ramp or manual toggle ease-in/out over `1.5 s`, `30 s` idle cadence outside transitions — zero busy polling), and per-output `ColorControlArbiter` outputs.
     - Auto-resolve local UTC offset via `chrono::Local::now().offset().local_minus_utc()` (already a dependency of `kylver-compositor` in `crates/kylver-compositor/Cargo.toml:15`!).
     - Support smooth toggle ramp (`6500K <-> night_temp_k` over `1200 ms`) when the user clicks the Night Light toggle or runs `kylverctl night-light toggle` so the screen warms smoothly without a jarring single-frame color snap.
  2. **Wire `DrmCtmController` & shader fallback into backends:**
     - In `drm.rs`: on every Night Light tick / config change / VT resume / hotplug, iterate `rt.outputs.values_mut()` and run `resolve_output_color_policy(...)`:
       - If hardware CTM selected: call `slot.ctm.apply_kelvin(&rt.drm, slot.crtc, kelvin)`. If `apply_kelvin` returns `Ok(true)`, set `slot.shader_ctm = None` (`has_ctm_color_override = false`, keeping fullscreen Direct Scanout engaged!). If `Ok(false)` or `Err(err)` (driver rejected CTM blob at runtime), log once and seamlessly fall back to `slot.shader_ctm = Some(ColorTransformMatrix::from_kelvin(kelvin))` (`has_ctm_color_override = true`).
       - If yielded to `zwlr_gamma_control_v1`: call `slot.ctm.apply_matrix(&rt.drm, slot.crtc, ColorTransformMatrix::IDENTITY)` and clear `slot.shader_ctm = None`.
     - In `nested.rs`: pass `shader_ctm` into `StageBSceneHost` whenever Night Light is active so developers can visually verify and test Night Light transitions directly inside `mise run dev`.
  3. **IPC, `kylver_shell_v1` & `kylverctl night-light` CLI (`ipc.rs`, `shell_protocol.rs`, `kylverctl/src/{cli.rs,format.rs}`):**
     - Handle `ControlRequest::NightLight { command }` in `crates/kylver-compositor/src/ipc.rs` and `kylver_shell_manager_v1::Request::SetNightLight` in `shell_protocol.rs`, pushing `CompositorSnapshot` updates to `kylver-shell`.
     - Add `kylverctl night-light` subcommand (`status`, `on`, `off`, `toggle`, `set --temp <1700..6500> [--mode manual|schedule|solar] [--start HH:MM] [--end HH:MM] [--lat <f64> --lon <f64>] [--transition <mins>]`) in `crates/kylverctl/src/{cli.rs,format.rs}` with both human-readable and `--json` output (zero new deps in `kylverctl`).
- **Done criteria:** Unit tests verify `night_light.toml` atomic round-trip persistence, smooth toggle interpolation, hardware CTM -> shader fallback failover on simulated `set_property` error, `ColorControlArbiter` yield/resume with `zwlr_gamma_control_v1`, and `kylverctl night-light` CLI parsing & mock-socket round-trips.

---

### Wave 3.4 — Nested Parity, `kylver.monitor` Wiring & End-to-End Verification (Sequential Gate)

#### `WP-03-8`: Nested HiDPI/Color Parity, `extensions/kylver.monitor/` Wiring & Multi-Monitor Integration Test Suite
- **Owns:** `crates/kylver-compositor/src/backend/nested.rs`, `extensions/kylver.monitor/{init.luau,panel.luau,layout_map.luau}`, `types/kylver-shell.d.luau`, `crates/kylver-compositor/tests/multi_monitor_and_color.rs (new)`
- **Depends on:** `WP-03-3`, `WP-03-4`, `WP-03-6`, `WP-03-7`
- **Reference sources:** `crates/kylver-compositor/src/backend/nested.rs`, `extensions/kylver.monitor/*`, RuneShell `extensions/omarchy.monitor/*` & `extensions/omarchy.indicators/night_light.luau`
- **Tasks:**
  1. **Nested HiDPI & live scale/transform/color parity (`backend/nested.rs`):**
     - Read `window.scale_factor()` from `winit` (and handle `WindowEvent::ScaleFactorChanged`) to populate the nested output's `scale_120` dynamically, plus honor `MonitorCommand::Set` `scale_120` / `transform` changes live in the nested `wgpu::Surface` pass via `StageBSceneHost::render_output_frame_into_view`.
     - Support an optional `--nested-outputs <N>` (default `1`, max `2` side-by-side virtual outputs in nested dev or second `winit` window) or virtual-output testing helper so developers can test multi-monitor bar mounting, drag-across-monitor, and fractional scaling without leaving their host desktop.
  2. **Wire `extensions/kylver.monitor/` & `types/kylver-shell.d.luau` (`--!strict`):**
     - Update `types/kylver-shell.d.luau` with `brightness_get(connector?: string)`, `brightness_set(percent: number, connector?: string)`, `night_light_get()`, `night_light_set(patch)`, and `OutputSummary` additive fields (`enabled`, `serial`, `active_workspace`, `gamma_controlled`).
     - Update `extensions/kylver.monitor/{init.luau,panel.luau}` to:
       - Bind each monitor card's brightness slider to its own connector (`brightness_get(mon.name)` / `brightness_set(pct, mon.name)`), showing internal sysfs brightness on laptops and external DDC/CI brightness on external monitors cleanly (hiding the slider only when `mon.brightness_available == false`).
       - Add a compact Night Light toggle + temperature pill/slider row (`4000K` default warm / `1700K–6500K` / Auto Solar indicator) backed natively by `CompositorSnapshot.night_light` and `shell.compositor.night_light_set(...)` (zero `hyprsunset` subprocess calls, matching RuneShell's visual density and WCAG contrast rules).
       - Surface real `mirror_of` toggle and `enabled` head toggle cleanly across 2+ connected outputs.
  3. **Automated multi-monitor, scaling & color integration test suite (`crates/kylver-compositor/tests/multi_monitor_and_color.rs`):**
     - **Test 1 — Multi-Output Lifecycle & Hotplug:** Start headless compositor with `DP-1` (`2560×1440 @ 1.25x`), hotplug `HDMI-A-1` (`1920×1080 @ 1.0x` at `x=2048`), open windows on both outputs, verify independent active workspaces and `CompositorSnapshot.outputs`, unplug `HDMI-A-1`, assert windows migrate to `DP-1`, `kylver_shell_panel_v1::closed` fires for `bar:HDMI-A-1`, and `wl_output` global is withdrawn cleanly.
     - **Test 2 — Cross-Output Pointer, Drag & Fractional Scale:** Move pointer from `DP-1` across shared boundary onto `HDMI-A-1`, drag a floating window across outputs, and assert Wayland client receives `wl_output::leave`, `wl_output::enter`, and updated `wp_fractional_scale_v1::preferred_scale` (`150 -> 120`).
     - **Test 3 — `zwlr_output_management_v1` Transaction & Persistence:** Drive `test` + `apply` from a Wayland client to rotate `HDMI-A-1` to `90°`, set scale `1.5x`, and mirror/unmirror; assert `monitors.toml` persists and `kylverctl monitor list` matches.
     - **Test 4 — `zwlr_gamma_control_v1` & Night Light Arbitration:** Enable Night Light (`3400K`), verify `CompositorSnapshot.night_light.active == true`; bind `zwlr_gamma_control_v1` on `DP-1` and upload a valid LUT; assert `DP-1` appears in `yielded_outputs` while `HDMI-A-1` remains warm; destroy gamma control and assert `DP-1` resumes Night Light automatically.
     - **Test 5 — Stage B `llvmpipe` Pixel Verification:** Render a rotated `90°` + `1.5x` scaled multi-window scene with frosted-glass blur and shader CTM fallback (`3400K`) offscreen on `llvmpipe` and verify pixel-exact coordinates, rounded SDF corners, blurred panel backdrop, and warm RGB channel attenuation.
- **Done criteria:** Full `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`) passes with zero warnings; all 5 new integration tests and all existing tests (`stage_b_e2e`, `two_process_e2e`, `headless_wayland`, `capture_integration`, `shell_and_ipc`, `syncobj_and_dmabuf`) pass cleanly.

---

## Performance Targets & Verification Matrix

### Target Budgets (Release Build, Hardware GPU — Dual-Output Mixed Refresh e.g. 4K@144Hz + 1440p@60Hz)

| Metric | Component 03 Target | Notes |
| --- | --- | --- |
| GPU submissions per composited output VBlank | **`1` `vkQueueSubmit` / output** | Independent per-CRTC VBlank pacing; 60 Hz secondary never stalls 144 Hz primary |
| Fullscreen Direct Scanout with Night Light (HW CTM) | **`0` GPU composite passes** | `DrmCtmController` keeps `has_ctm_color_override = false` |
| Direct Scanout on multi-monitor | **Per-output independent** | Fullscreen game on `DP-1` scans out directly even while `HDMI-A-1` composites desktop + bars |
| Hotplug reconcile latency (`UdevEvent::Changed` → first frame) | **`< 150 ms`** | Existing connected CRTCs preserved without re-modeset |
| Shell UI stall during DDC/CI brightness drag | **`0 ms`** | Async `tokio` per-bus coalesced queue with `150 ms` debounce + `1.5 s` holdoff |
| `kylver-shell` GPU memory (with 2–3 output bars) | **`0 MiB`** | Unchanged; per-output bars remain CPU-side `memfd` Rune rings |

### Hardware & Environment Validation Matrix

- **Headless CI / `llvmpipe` (Automated in `mise run test`):**
  - `kylver-core`: multi-output reducer, disconnect migration, astronomy ephemeris, Night Light schedule/ramp.
  - `kylver-gpu`: fractional scale (`1.25x`, `1.5x`, `2.0x`), `Rotate90`/`180`/`270` + `Flipped*` transforms, rotated scissor blur, shader CTM color matrix pixel verification.
  - `kylver-compositor`: `multi_monitor_and_color.rs` (virtual hotplug, cross-output pointer/drag, `wp_fractional_scale_v1`, `zwlr_output_management_v1`, `zwlr_gamma_control_v1` arbitration, EDID parser, bipartite CRTC allocator, `DrmGammaController` mock DRM tests).
  - `kylver-services`: sysfs backlight + mock `DdcTransport` discovery/coalescing/holdoff tests.
  - `kylverctl`: `night-light` & multi-monitor `monitor` CLI round-trip tests; `mise run luau-check` on updated `extensions/kylver.monitor/`.
- **Nested Dev (`mise run dev`):**
  - Host HiDPI scale detection (`WindowEvent::ScaleFactorChanged`), live `kylverctl monitor set` fractional scale & rotation, live `kylverctl night-light on --temp 3500` shader CTM verification, `wdisplays` / `wlr-randr` interoperability over `zwlr_output_management_v1`, crisp XWayland HiDPI (`xterm`/`steam`/`xeyes`).
- **Bare-Metal TTY (`mise run vt:release`):**
  - **Dual-Monitor Mixed Refresh & Scale (AMD RADV / Intel ANV / NVIDIA):** e.g. `eDP-1` (`2880×1800 @ 120Hz, 1.5x`) + external `DP-1` (`3840×2160 @ 144Hz, 1.25x` or rotated `90°`), verifying independent VBlank cadence, per-output Direct Scanout, hardware cursor jumping cleanly across outputs without double-cursor ghosting, and `DrmCtmController` Night Light preserving Direct Scanout.
  - **Hotplug & Suspend/Resume:** Physically unplug/replug HDMI/USB-C DisplayPort MST dock during live session and while suspended (`systemctl suspend`) or switched to `Ctrl+Alt+F3` and back; verify zero crashes, automatic `monitors.toml` layout restoration, workspace migration, and CTM/gamma restoration.
  - **External DDC/CI Monitor:** Verify `kylver.monitor` displays independent brightness sliders for laptop `eDP-1` (sysfs) and external `DP-1` (DDC/CI) with smooth, non-blocking adjustments.

---

## Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **CRTC starvation on DisplayPort MST / multi-connector GPUs** | Naively greedy CRTC selection fails to light up a 2nd or 3rd monitor even when a valid CRTC assignment exists | Implement deterministic augmenting-path bipartite matching over `possible_crtcs` (`allocate_connector_crtcs`) while preserving existing active `(connector, crtc)` pairs first; unit-test constrained 3-display MST topologies. |
| **KMS primary/cursor plane lacks hardware rotation support** | Atomic commit fails (`EINVAL`) when setting `Transform::_90`/`_270` on DRM planes on older Intel/NVIDIA/virtio-gpu drivers | Query each plane's `"rotation"` property bitmask during `DrmOutputSlot` init; only set non-`Normal` plane transform when explicitly advertised, otherwise pre-rotate in `SceneCompositor` (`scene.wgsl`) and `CursorSprite::transformed` while committing `Transform::Normal` to KMS. |
| **Cross-output VBlank coupling stalling high-refresh displays** | Waiting for a 60 Hz monitor's VBlank before rendering a 144 Hz monitor cuts primary frame rate in half | Give every `DrmOutputSlot` its own `vblank_pending`, `needs_redraw`, `Swapchain`, `ScanoutSwapchain`, `BackdropBlurPipeline`, and `DrmEvent::VBlank(crtc)` route; never gate one slot's render on another slot's VBlank. |
| **Double color-temperature shift between `zwlr_gamma_control_v1` and Night Light** | Users running `gammastep`/`wlsunset` alongside built-in Night Light get doubly tinted orange output or flicker on VT resume | Enforce single-source-of-truth `ColorControlArbiter`: built-in Night Light automatically yields per-output whenever a `zwlr_gamma_control_v1` client holds that output, exposes `yielded_outputs` in `NightLightSnapshot`, and resumes cleanly on client disconnect. |
| **Slow or hanging DDC/CI I2C transactions stalling the shell UI** | `ddcutil` can take `100–500 ms` or hang on flaky USB-C hubs/KVMs, freezing the bar if run synchronously | Keep all DDC/CI I/O strictly on `tokio` background tasks with `3 s` timeouts, direct sysfs `card*-<conn>/ddc/i2c-*` bus binding, per-bus coalesced latest-value queues (`150 ms` debounce + `1.5 s` holdoff), and `30 s` cache TTL. |
| **Fractional scale rounding seams (1px black gaps between tiled windows or panels)** | Non-integer logical-to-physical scaling (`1.25x`, `1.33x`) can cause subpixel cracks between adjacent surfaces or mis-clipped backdrop blur | Compute `logical_output_size` canonically via `monitors.rs:logical_output_size`, snap blur scissor rects outward (`floor(min)`, `ceil(max)`) clamped to physical target bounds, and verify exact edge coverage at `120`, `150`, `180`, `192`, and `240` scale numerators in `llvmpipe` pixel tests. |
| **Single-output regressions across existing tests & Luau layouts** | Multi-output refactor in `kylver-core` / `state.rs` could break existing layout plugins or 1-output tests | Preserve `CompositorState::new(size)` default single-output initialization, keep `LayoutInput` output-local so zero Luau layout scripts break, and run full `mise run test` at every wave gate. |

---

## Global Definition of Done (Every Work Package)

Every work package (`WP-03-0` through `WP-03-8`) MUST satisfy:
1. `mise run fmt` (`cargo fmt --all --check` passes with zero diffs)
2. `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`)
3. `mise run doc` (`RUSTDOCFLAGS='-D warnings'`)
4. `mise run test` (all existing workspace tests plus new unit, `llvmpipe` pixel, and headless Wayland integration tests pass cleanly)
5. `mise run deny` (strict 5-layer crate DAG, license, and advisory checks pass with zero new `wayland-protocols-wlr` direct deps or Layer 2 → Layer 3 edges)
6. `mise run typos` & `mise run luau-check` (all `.luau` files `--!strict` against `types/*.d.luau`)
7. Zero new `unsafe` blocks outside explicitly justified, documented boundaries, and zero regressions to Stage B single-pass Vulkan, Direct Scanout, or GPU-free `kylver-shell` (`0 MiB` GPU memory) invariants.
