# Work Packages & Parallel Workstreams: RuneShell Port, `wgpu` Bridge, `kylverctl`, and Out-of-Process Bar & Start Menu

This plan breaks down populating `kylver-de`'s shell, protocol, GPU-bridge, UI-kit, and CLI crates with the real Rune machinery from `../runeshell` (and design-kit primitives from `../strata/crates/strata-kit`) into **disjoint work packages arranged into parallelizable waves**.

## Locked Architectural Decisions

1. **Two-stage `wgpu` bridge (Stage A now, Stage B deferred):**
   - Build the real single-device Vulkan (`ash`) + `wgpu-hal` (`open_with_callback`) + `rune::render::Gpu::try_from_wgpu` host and `memfd` mirror-`Atlas` / `MemfdPanelHost` in `kylver-gpu`.
   - Present rendered Rune panels into the existing Smithay `GlesRenderer` backends (`drm.rs`, `nested.rs`) via zero-copy Vulkan external-memory DMA-BUF export (`VK_KHR_external_memory_fd` → `GlesRenderer::import_dmabuf`), with automatic `Offscreen::read` → `MemoryRenderBuffer` fallback on software Vulkan (`llvmpipe`) or unsupported drivers.
   - Defer Stage B (replacing `GlesRenderer` with a full single-pass Vulkan client compositor, live frosted-glass backdrop blur, and Direct Scanout) until the out-of-process shell vertical slice is solid.
2. **Unified, tiny `kylverctl` control plane:**
   - JSON-line Unix domain socket protocol in `kylver-protocol` (`KYLVER_SOCKET` → `$XDG_RUNTIME_DIR/kylver-<WAYLAND_DISPLAY>.sock`).
   - `kylver` owns the primary socket and relays shell-targeted commands (`launcher`, `bar`, `shell`) to `kylver-shell` over `kylver_shell_v1`.
   - `kylverctl` stays tiny: depends only on `kylver-protocol`, `kylver-tokens`, `clap`, `serde_json`, and `anyhow` (zero Rune, Smithay, GPU, `mlua`, or `zbus`).
3. **Self-contained copy/paste port (zero sibling cross-dependencies):**
   - Port needed code directly from `../runeshell` and `../strata/crates/strata-kit` into `kylver-de` crates with zero `path = "../..."` dependencies.
   - Drop Hyprland IPC and Omarchy bash-script glue; use native `kylver` compositor state pushed over `kylver_shell_v1` and native TOML config/themes under `/usr/share/kylver/` + `~/.config/kylver/`.
4. **Two-slice delivery:**
   - **Slice 1 (Waves 0–5):** Full vertical slice — `kylver_shell_v1` + `memfd` ring, `kylver-gpu` Stage A bridge, `kylverctl`, `kylver-tokens` + `kylver-kit`, GPU-free `kylver-shell-core`, core `kylver-services`, and real out-of-process Rust 5-zone `StatusBar` + full `StartMenu`.
   - **Slice 2 (Waves 6–7):** Port `runeshell-luau` (`ViewNode` IR, `HostBridge`, `ExtensionManager`) into `kylver-luau`, `LuauStatusBar` + `luau_renderer` into `kylver-shell-ui`, remaining D-Bus system services into `kylver-services`, bundled `.luau` extensions, and `zbus` / `systemd` units.
5. **Strict `unsafe` quarantine:**
   - Keep `unsafe_code = "deny"` across the workspace. Only targeted Vulkan / `wgpu-hal` / DMA-BUF submodules inside `kylver-gpu` opt in via `#[expect(unsafe_code, reason = "...")]` with `// SAFETY:` comments.
   - `kylver-protocol` and `kylver-shell-core` perform `memfd` ring I/O with 100% safe Rust (`rustix::fs::memfd_create` + `std::os::unix::fs::FileExt::{read_at, write_at}`).

---

## Parallel Execution Schedule & Dependency DAG

Every work package within the same **Wave** owns a **strictly disjoint set of crates/directories**, allowing parallel execution across git worktrees or coding agents with zero merge conflicts on crate files.

```mermaid
flowchart TD
    WP00["Wave 0: WP-00 Workspace Pin & Deps"]

    subgraph Wave1["Wave 1 — Layer 0 Contracts (2 Parallel)"]
        WP01["WP-01: kylver-protocol + kylver-shell-v1.xml"]
        WP02["WP-02: kylver-tokens + TOML Themes"]
    end

    subgraph Wave2["Wave 2 — Core Building Blocks (4 Parallel)"]
        WP03["WP-03: kylver-gpu Stage A Bridge"]
        WP04["WP-04: kylver-kit Design Kit"]
        WP05["WP-05: kylver-services Slice 1 + Launcher"]
        WP06["WP-06: kylverctl CLI"]
    end

    subgraph Wave3["Wave 3 — Protocol Endpoints (2 Parallel)"]
        WP07["WP-07: kylver-compositor Server + IPC + Bridge"]
        WP08["WP-08: kylver-shell-core GPU-Free Host"]
    end

    subgraph Wave4["Wave 4 — Real Shell Chrome (2 Parallel)"]
        WP09["WP-09: kylver-shell-ui 5-Zone Bar"]
        WP10["WP-10: kylver-shell-ui Full Start Menu"]
    end

    WP11["Wave 5: WP-11 kylver-shell Assembly, Cutover & E2E"]

    subgraph Wave6["Wave 6 — Slice 2 Foundations (3 Parallel)"]
        WP12["WP-12: kylver-luau ViewNode + Extensions"]
        WP13["WP-13: kylver-services D-Bus Services"]
        WP14["WP-14: D-Bus Portal + systemd Units"]
    end

    subgraph Wave7["Wave 7 — Slice 2 Shell Extensions (2 Parallel)"]
        WP15["WP-15: Luau Renderer + LuauStatusBar + Panels"]
        WP16["WP-16: Bundled .luau Extensions + Types"]
    end

    WP00 --> WP01
    WP00 --> WP02

    WP01 --> WP03
    WP02 --> WP03
    WP02 --> WP04
    WP01 --> WP05
    WP02 --> WP05
    WP01 --> WP06
    WP02 --> WP06

    WP01 --> WP07
    WP03 --> WP07
    WP01 --> WP08
    WP04 --> WP08
    WP05 --> WP08

    WP04 --> WP09
    WP05 --> WP09
    WP08 --> WP09
    WP04 --> WP10
    WP05 --> WP10
    WP08 --> WP10

    WP06 --> WP11
    WP07 --> WP11
    WP09 --> WP11
    WP10 --> WP11

    WP11 --> WP12
    WP11 --> WP13
    WP11 --> WP14
    WP12 --> WP15
    WP13 --> WP15
    WP12 --> WP16
    WP15 --> WP16
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Foundation** | Workspace pin, Layer 0 protocol, cutover integration | `WP-00` → `WP-01` → `WP-11` |
| **WS-GPU & Compositor** | `ash`/`wgpu-hal` bridge, `kylver_shell_v1` server, IPC server, DMA-BUF→GLES presentation | `WP-03` → `WP-07` → `WP-14` |
| **WS-Design & UI** | Tokens, self-contained `kylver-kit`, 5-zone Bar, full Start Menu | `WP-02` → `WP-04` → (`WP-09` ∥ `WP-10`) → `WP-15` |
| **WS-Shell Runtime & Services** | Service bus, launcher providers, GPU-free `kylver-shell-core`, Luau extensions | `WP-05` → `WP-08` → (`WP-12` ∥ `WP-13`) → `WP-16` |
| **WS-CLI** | Tiny native `kylverctl` binary | `WP-06` |

---

## Slice 1 Work Packages (Waves 0–5)

### Wave 0 — Workspace Foundation (Sequential Gate)

#### `WP-00`: Workspace Dependency Alignment & Crate Wiring
- **Owns:** `Cargo.toml`, `Cargo.lock`
- **Depends on:** None
- **Tasks:**
  - Pin `rune-kit` to `anomalyco/rune` rev `8e6cdc0de7ca666721a72689acdd41b33cf7a297` alongside `rune` (enable `rune` features `["embedded-fonts", "svg"]`; add `accesskit_*` patches only if `"accessibility"` is enabled).
  - Register internal workspace entries in `[workspace.dependencies]`: `kylver-protocol`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui`.
  - Add Slice 1 shared external dependencies (`ash`, `wgpu`, `wgpu-hal`, `wayland-server`, `wayland-scanner`, `wayland-backend`, `calloop`, `calloop-wayland-source`, `xkbcommon`, `serde_json`, `tokio`, `chrono`, `image`) as needed (avoiding unused-dep warnings or landing alongside WP-01/WP-02).
- **Done criteria:** `cargo check --workspace` passes with zero warnings; `Cargo.lock` updated once so Wave 1–2 branches don't churn lockfiles.

---

### Wave 1 — Layer 0 Contracts (2 Parallel Workstreams)

#### `WP-01`: `kylver_shell_v1` Wayland Protocol, `memfd` Ring & Control IPC
- **Owns:** `protocols/kylver-shell-v1.xml`, `crates/kylver-protocol/**`
- **Depends on:** `WP-00`
- **Reference sources:** `../runeshell/crates/runeshell-ipc/src/lib.rs`, [ADR-001](../architecture/adr-001-shell-boundary-and-protocol.md), [PoC Findings](../architecture/poc-rune-out-of-process.md)
- **Tasks:**
  1. Author `protocols/kylver-shell-v1.xml` (v1):
     - `kylver_shell_manager_v1`:
       - Requests: `create_panel(id, surface: wl_surface, output: wl_output?, role, anchor, layer)`, `switch_workspace(workspace_id)`, `cycle_layout()`, `set_layout(layout_id)`, `focus_window(window_id)`, `close_window(window_id)`, `toggle_float(window_id)`, `reload_theme()`, `shell_reply(seq, ok, json_payload)`.
       - Events: `state_snapshot(json_payload)`, `theme_changed(toml_payload)`, `launcher_command(action, route)`, `bar_command(action)`, `shell_command(seq, target, action, args_json)`, `gpu_reset()`.
     - `kylver_shell_panel_v1`:
       - Requests: `attach_ring(memfd: fd, byte_size: uint)`, `set_geometry(x, y, width, height)`, `set_exclusive_zone(edge, size)`, `set_keyboard_interactivity(mode)` (`none` | `on_demand` | `exclusive`), `set_visible(visible)`, `commit_frame(slot_idx, frame_seq, instance_count, atlas_dirty_y_start, atlas_dirty_y_end, atlas_width, atlas_height, glass_blur_px, glass_opacity_u8, wants_next_frame)`, `destroy()`.
       - Events: `configure(width, height, scale_120, output_name)`, `frame_done(slot_idx, frame_seq)`, `closed()`.
  2. Wire `wayland-scanner` code generation in `crates/kylver-protocol` behind `server` and `client` Cargo features.
  3. Implement `shm_ring.rs`: Double-buffered `memfd` binary layout (`RingHeader`, `SlotMeta`, `PanelGlassSpec`, instance bytes + `R8` glyph atlas strip) using safe `rustix::fs::memfd_create` + `FileExt::{read_at, write_at}` with strict bounds checks.
  4. Implement `ipc.rs`: `ControlRequest`, `ControlResponse`, `CompositorSnapshot`, `WorkspaceSnapshot`, `WindowSummary`, `OutputSummary`, `PanelSummary`, `default_socket_path`, stale-socket-safe `bind_listener`, `send_request`, `read_request`, `write_response`, and `sd_notify_{ready,stopping}`.
- **Done criteria:** Pure Layer 0 crate (`unsafe_code = "deny"`, zero Rune/Smithay deps); unit tests pass for `memfd` round-trip (instances + partial dirty atlas rows + resize), IPC serialization, and socket bind/connect.

#### `WP-02`: Expanded Semantic Tokens & Atomic TOML Theme Engine
- **Owns:** `crates/kylver-tokens/**`, `data/themes/**`
- **Depends on:** `WP-00`
- **Reference sources:** `../runeshell/crates/startmenu-style/src/{color,presets,settings}.rs`, `../strata/crates/strata-kit/src/{theme,tokens,transparency}.rs`
- **Tasks:**
  1. Expand `SemanticTokens` with `serde::{Serialize, Deserialize}`: full surface hierarchy (`base`, `raised`, `bar`, `elevated`, `overlay`, `accent`, `scrim`), borders (`subtle`, `base`, `accent`, `danger`), text (`strong`, `base`, `muted`, `accent`, `danger`, `warning`, `success`), typography (`sans`, `mono`, `base_size`), spacing, motion (`spring` stiffness/damping), parametric roundness (`0–200%`), `TransparencyTokens` (`surface_opacity`, `frosted_glass`, `backdrop_blur`), and `SurfaceEffects` (shadow/glow specs).
  2. Implement layered TOML loading & sparse overrides: built-in dark default + bundled presets → immutable `/usr/share/kylver/theme.toml` → sparse `~/.config/kylver/theme.toml` merge → atomic `ThemeSnapshot`.
  3. Add hex color parsing (`#RRGGBB` / `#RRGGBBAA`) and WCAG/contrast helpers.
- **Done criteria:** Pure Layer 0 crate (`unsafe_code = "deny"`, zero Rune/Smithay deps); unit tests cover sparse TOML merges, invalid-file fallback, parametric roundness clamping, and bundled presets.

---

### Wave 2 — Core Building Blocks (4 Parallel Workstreams)

#### `WP-03`: `kylver-gpu` Stage A `wgpu` Bridge & `memfd` Panel Host
- **Owns:** `crates/kylver-gpu/**`
- **Depends on:** `WP-01`, `WP-02`
- **Reference sources:** [PoC Findings](../architecture/poc-rune-out-of-process.md), `rune::render::{Gpu, Renderer, Instance}`
- **Tasks:**
  1. `device.rs` (`#[expect(unsafe_code, reason = "...")]`): `VulkanHostContext::new()` opening a Vulkan device via `ash` + `wgpu::hal::vulkan::Adapter::open_with_callback` enabling Linux interop extensions (`VK_EXT_external_memory_dma_buf`, `VK_EXT_image_drm_format_modifier`, `VK_EXT_queue_family_foreign`, `VK_KHR_external_semaphore_fd`, `VK_KHR_external_fence_fd`) when present, wrapping with `Adapter::create_device_from_hal::<Vulkan>`, and adopting via `rune::render::Gpu::try_from_wgpu`. Automatic fallback to headless/standard `wgpu` on software Vulkan (`llvmpipe`).
  2. `atlas_mirror.rs` & `panel_host.rs`: `MemfdPanelSurface` + `MemfdPanelHost` owning one shared `VulkanHostContext` and `rune::render::Renderer` (`prepare_lists` / `draw_range`). Implement `sync_atlas_from_shm` with `gpu_atlas_height` + `max_seen_row` tracking to handle Rune's `ATLAS_START_ROWS = 256` power-of-two texture growth cleanly.
  3. `dmabuf_bridge.rs` (`#[expect(unsafe_code, reason = "...")]`): Zero-copy Vulkan external-memory DMA-BUF export (`wgpu::Texture` → exported FD + DRM format/modifier/stride) for `GlesRenderer::import_dmabuf`, with transparent `Offscreen::read` RGBA8 pixel fallback when DMA-BUF export is unavailable.
  4. Keep existing `rune_panel.rs` compiling untouched until `WP-11` cutover.
- **Done criteria:** Headless test in `kylver-gpu` proves a CPU-only `rune::Runtime` (`FontSmoothing::Off`) writing 128B `Instance` slices + dirty `R8` atlas rows to a `memfd` renders non-empty pixels via `MemfdPanelHost`, survives atlas growth past 256 rows without glyph corruption, and performs zero GPU work when `frame_seq` is unchanged.

#### `WP-04`: Self-Contained Kylver UI Kit (`kylver-kit`)
- **Owns:** `crates/kylver-kit/**`
- **Depends on:** `WP-02`
- **Reference sources:** `../strata/crates/strata-kit/src/*`, `../runeshell/crates/startmenu-style/src/{look,icons,scrollbar,border_el}.rs`, `../runeshell/crates/runeshell-components/src/panel_ui.rs`, `../runeshell/crates/runeshell-core/src/fonts.rs`
- **Tasks:**
  1. `look.rs`: `KylverLook` mapping `kylver_tokens::SemanticTokens` into `rune_kit::Kit` + `rune::Color` (linear sRGB), `Families`, `Transparency`, `SurfaceEffects`.
  2. `icons.rs`: Lucide vector SVG catalog, `IconName`, `AppIconSpec`, optical icon sizing helpers.
  3. `scrollbar.rs`: `ScrollBar`, `ScrollBarLook`, `ScrollBarMode`, `bounded_scroll_with_bar`.
  4. `panel_ui.rs`: Reusable Rune primitives (`panel_card_frame`, `panel_hero`, `panel_section_header`, `menu_row`, `toggle_switch`, `panel_slider`, `segmented_control`, `panel_action_button`, `panel_separator`).
  5. `fonts.rs`: Bundled font assets + dynamic system Nerd Font discovery/registration into Rune.
  6. Keep temporary prototype `top_bar.rs` and `start_menu.rs` compiling until `WP-11` cutover.
- **Done criteria:** Zero sibling path dependencies; `unsafe_code = "deny"`; unit + offscreen render smoke tests pass for `KylverLook`, `ScrollBar`, `icons`, and `panel_ui`.

#### `WP-05`: `kylver-services` (Slice 1 Service Bus & Launcher Providers)
- **Owns:** `crates/kylver-services/**`
- **Depends on:** `WP-01`, `WP-02`
- **Reference sources:** `../runeshell/crates/runeshell-services/src/{lib,clock,config,fs_watch,icon_lookup,theme}.rs`, `../runeshell/crates/startmenu-omarchy/src/{model,providers,pins,recent,search,routes,actions}.rs`
- **Tasks:**
  1. Port `ServiceHub`, `ServiceSlice`, `SliceRevisions`, and `ShellSnapshot` on a compact background `tokio` runtime (2 worker threads, clean non-blocking shutdown).
  2. `compositor.rs`: `KylverCompositorSnapshot` (workspaces, active layout + icon, open windows, focused ID, outputs) updated directly by pushing `kylver_protocol::ipc::CompositorSnapshot` events (zero Hyprland dependency).
  3. `clock.rs`, `theme.rs`, `config.rs`, `fs_watch.rs`, `icon_lookup.rs` (XDG icon theme resolution + bounded cache).
  4. `launcher/`: Port XDG `.desktop` app scanner, multi-tier ranked search, `pins.toml` persistence (`~/.config/kylver/pins.toml`), `recently-used.xbel` recent files, open-window search items, and built-in Kylver menu tree (Apps, Open Windows, Recent, Appearance/Theme, Session/Power) with zero Omarchy bash-script dependencies.
- **Done criteria:** `unsafe_code = "deny"`, zero Rune/Smithay/GPU deps; unit tests pass for `SliceRevisions` selective wakeups, XDG `.desktop` parsing & icon lookup, search ranking, pin persistence, and theme/config hot-reload.

#### `WP-06`: `kylverctl` Native Control CLI
- **Owns:** `crates/kylverctl/**`
- **Depends on:** `WP-01`, `WP-02`
- **Reference sources:** `../runeshell/src/cli.rs`
- **Tasks:**
  1. Implement `clap` CLI covering:
     - `kylverctl ping` / `kylverctl status [--json]`
     - `kylverctl workspace <id>`
     - `kylverctl layout [get | set <id> | cycle | list]`
     - `kylverctl window [list | focus <id> | close [id] | float [id]]`
     - `kylverctl launcher [toggle | show [route] | close | refresh | pin <id> | unpin <id>]`
     - `kylverctl bar [show | hide | toggle]`
     - `kylverctl theme [get | reload | set <name> | roundness <0-200>]`
     - `kylverctl shell [list | show <id> | hide <id> | toggle <id> | dispatch <target> <action> [args...] | reload]`
     - `kylverctl quit`
     - Global `--socket <path>` and `--json` flags.
  2. Keep Cargo dependency tree strictly minimal (`kylver-protocol` (`client`), `kylver-tokens`, `clap`, `serde_json`, `anyhow`).
- **Done criteria:** Unit tests for CLI parsing + mock Unix socket round-trips; `cargo tree -p kylverctl` confirms zero Rune, Smithay, GPU, `mlua`, or `tokio` crates.

---

### Wave 3 — Protocol Endpoints (2 Parallel Workstreams)

#### `WP-07`: `kylver-compositor` Server-Side `kylver_shell_v1`, Control IPC & `MemfdPanelHost`
- **Owns:** `crates/kylver-compositor/**`, `crates/kylver/**`
- **Depends on:** `WP-01`, `WP-03`
- **Tasks:**
  1. `ipc.rs`: Bind compositor Unix control socket (`kylver-protocol::ipc`) on `calloop` across `drm.rs`, `nested.rs`, and `headless.rs`. Handle compositor-native requests directly (`Ping`, `Status`, `Workspace`, `Layout`, `Window`, `Theme`, `Quit`) and forward shell-targeted requests (`Launcher`, `Bar`, `ShellDispatch`) over `kylver_shell_v1` with seq-matched replies.
  2. `shell_protocol.rs`: Implement Smithay `GlobalDispatch` / `Dispatch` for `kylver_shell_manager_v1` and `kylver_shell_panel_v1`.
     - Restrict global visibility to trusted shell clients (`ClientState::is_trusted_shell = true`, created via `UnixStream::pair()` + `WAYLAND_SOCKET` when `kylver` spawns `kylver-shell`).
     - Push `state_snapshot` whenever workspaces, active layout, or windows change; apply panel `exclusive_zone` to `kylver_core::Action::SetTopInset`.
  3. **Native seat input:** Add `FocusTarget::ShellPanel(WlSurface)` so pointer enter/motion/button/axis and keyboard focus/grabs (when a panel sets `keyboard_interactivity = exclusive`) flow natively through Smithay's `wl_seat`.
  4. **Stage A rendering bridge:** Wire `MemfdPanelHost` into `render.rs`, `drm.rs`, and `nested.rs` — importing panel DMA-BUF textures into `GlesRenderer` (with automatic `MemoryRenderBuffer` fallback), rendering shell panels in layer order (`Bar`, `Overlay`/`Modal` + backdrop scrim). Keep `--no-shell` CLI flag on `kylver` for headless/unit runs.
- **Done criteria:** Headless integration tests verify: (a) untrusted Wayland client cannot bind `kylver_shell_manager_v1`, (b) trusted client creates a panel, attaches `memfd`, receives `configure`, commits a frame, and receives `frame_done`, (c) `kylverctl` drives workspace/layout/status/window queries against `spawn_headless`.

#### `WP-08`: `kylver-shell-core` GPU-Free Rune Client Host
- **Owns:** `crates/kylver-shell-core/**`
- **Depends on:** `WP-01`, `WP-04`, `WP-05`
- **Reference sources:** `../runeshell/crates/runeshell-core/src/{surface,cutout,overlay_host,host}.rs`
- **Tasks:**
  1. `wayland.rs`: `calloop` + `wayland-client` connection (`WAYLAND_SOCKET` or `WAYLAND_DISPLAY`), binding `wl_compositor`, `wl_seat` (`wl_pointer` + `wl_keyboard` via `xkbcommon` with key repeat), `wl_output`, `wl_data_device`, and `kylver_shell_manager_v1`.
  2. `panel_runtime.rs`: Per-panel CPU-only `rune::Runtime<S>` initialized with `runtime.set_font_smoothing(FontSmoothing::Off)`. Translates Wayland pointer/scroll/keyboard/resize events into `Runtime`, computes dirty `R8` atlas row range, writes `runtime.instances()` + dirty rows to the alternating `memfd` ring slot, sends `commit_frame`, paces animations on `frame_done`, sleeps when `!wants_next_frame`, and resends full atlas rows on `gpu_reset`.
  3. `surface.rs`, `cutout.rs`, `overlay_host.rs`, `host.rs`: Port `ShellComponent`, `SurfaceContext`, `SurfaceSpec`, `BarEdge`, `OutputInfo`, `ShellAction`, `ShellDispatcher`, `BarAnchorRegistry`, `PopupCoordinator`, `TooltipManager`, and multi-monitor `ShellHost` decoupled from `zwlr_layer_shell_v1` / `rune::App`.
- **Done criteria:** `unsafe_code = "deny"`, zero `wgpu`/`ash`/Vulkan initialization (`kylver-shell-core` links no GPU host crates); unit tests verify CPU glyph rasterization, dirty atlas range tracking, `gpu_reset` resync, and idle frame suppression.

---

### Wave 4 — Real Out-of-Process Shell Chrome (2 Parallel Workstreams)

Both work packages live in disjoint submodules of `crates/kylver-shell-ui` (`src/bar/` vs `src/start_menu/`); `WP-11` wires `src/lib.rs` exports (or each defines its own `mod.rs` and `WP-11` does final binary wiring).

#### `WP-09`: Real 5-Zone Rune Status Bar
- **Owns:** `crates/kylver-shell-ui/src/bar/**`
- **Depends on:** `WP-04`, `WP-05`, `WP-08`
- **Reference sources:** `../runeshell/crates/runeshell-components/src/{bar_chrome,status_bar}.rs`
- **Tasks:**
  1. Port `bar_chrome.rs`: 5-zone bar composer (`left`, `center_begin`, `center`, `center_end`, `right` + `tray` slot), `BarMetrics` scaled from token `base_size`, `BarBackgroundMode` (`Opaque` / `Glassy` / `Transparent`), optical icon button layout, and display cutout/notch avoidance.
  2. Implement Kylver-native `StatusBar` (`ShellComponent`, top exclusive zone, `keyboard_interactivity = None`):
     - Left: Kylver brand/launcher button + interactive workspace strip (minimum 5 slots + occupied higher workspaces) displaying the active workspace's layout vector icon (`master`/`dwindle`/`scroll`/`floating`), click-to-switch, click-active-to-cycle-layout.
     - Center: live clock (and focused window indicator).
     - Right: active layout + floating status + window count pill (and extensible slot for Slice 2 system indicators).
- **Done criteria:** Headless Rune layout & click tests pass for 5-zone geometry, workspace clicks, active-workspace layout cycling, launcher button click, and cutout avoidance.

#### `WP-10`: Real Rune Start Menu
- **Owns:** `crates/kylver-shell-ui/src/start_menu/**`
- **Depends on:** `WP-04`, `WP-05`, `WP-08`
- **Reference sources:** `../runeshell/crates/startmenu-app/src/{state,view}.rs`
- **Tasks:**
  1. Port `MenuState` and `view` from `startmenu-app` onto `kylver-kit` (`KylverLook`, `ScrollBar`, `IconName`) and `kylver-services::launcher`.
  2. Replace `HostKind::Embedded(OverlayHandle)` with a `ShellComponent` host adapter (`keyboard_interactivity = Exclusive`, `layer = Overlay`, full-screen scrim + centered Start Menu / wider Omacast layout).
  3. Preserve full interactive capabilities:
     - Live Rune `text_input` search bar
     - Two-column Home view (Menu/Apps tree + 3×3 / 4×4 Pinned grid with `Alt+1..9` shortcuts)
     - Full-width ranked search across Apps, Open Windows, Recent Files, and System Actions
     - `rune-kit::context_menu` for pin/unpin
     - Smooth `ScrollBar` & keyboard navigation (`Up`/`Down`/`Tab`/`PgUp`/`PgDn`/`Enter`/`Esc`)
     - `PanelGlassSpec` metadata emitted on `commit_frame`
  4. Wire actions: detached app launch inheriting `WAYLAND_DISPLAY`/`DISPLAY`, open-window focus via `kylver_shell_manager_v1.focus_window`, session/power actions, and clean hide + keyboard release.
- **Done criteria:** Headless Rune tests pass for Home/Search mode transitions, typing + ranked filtering, `Alt+1..9` pinned launches, open-window focus dispatch, pin/unpin context menu, and `Esc` / scrim dismissal.

---

### Wave 5 — Assembly, Cutover & End-to-End Verification (Sequential Integration)

#### `WP-11`: `kylver-shell` Binary, Legacy Prototype Removal & Two-Process E2E
- **Owns:** `crates/kylver-shell/**`, `crates/kylver-shell-ui/src/lib.rs`, `scripts/kylver-dev.sh`, plus cleanup in `crates/kylver-compositor`, `crates/kylver-kit`, `crates/kylver-gpu`
- **Depends on:** `WP-06`, `WP-07`, `WP-09`, `WP-10`
- **Tasks:**
  1. Implement `crates/kylver-shell/src/main.rs`: parse minimal daemon flags, initialize tracing + `ServiceHub` + `ShellHost`, mount per-monitor `StatusBar` and `StartMenu`, wire `kylver_shell_v1` `launcher_command`/`bar_command`/`theme_changed` events, emit `sd_notify_ready`.
  2. Remove temporary in-compositor prototypes:
     - Delete `crates/kylver-compositor/src/backend/launcher.rs` and in-process `bar_renderer`/`bar_buffer` wiring in `drm.rs` and `nested.rs`.
     - Delete prototype `crates/kylver-kit/src/{top_bar,start_menu}.rs` and legacy `crates/kylver-gpu/src/rune_panel.rs`.
  3. Update `scripts/kylver-dev.sh` to build `kylver`, `kylver-shell`, and `kylverctl` together.
  4. Write automated two-process integration test (`kylver --backend headless` + `kylver-shell` + `kylverctl`):
     - Verify `kylverctl status --json`, `kylverctl workspace 3`, `kylverctl layout cycle`, `kylverctl launcher toggle`, `kylverctl bar toggle`, `kylverctl theme reload`.
     - Verify crash isolation: kill `kylver-shell` while a Wayland client is connected → client survives and compositor remains responsive; restart `kylver-shell` → bar & start menu recover cleanly.
  5. Interactive verification in nested dev (`./scripts/kylver-dev.sh`) and bare-metal DRM TTY: verify `kylver-shell` uses 0 MiB GPU memory, smooth pointer/keyboard input on Bar & Start Menu, and zero-copy DMA-BUF presentation.
- **Done criteria:** `cargo test --workspace` and `cargo clippy --workspace --all-targets` pass cleanly with zero warnings; Slice 1 is complete and daily-drivable.

---

## Slice 2 Work Packages (Waves 6–7 — Follow-Up)

Once Slice 1 (`WP-11`) is merged, Slice 2 fans out cleanly across 3 + 2 parallel workstreams:

### Wave 6 — Extension Runtime, D-Bus Services & System Integration (3 Parallel Workstreams)

#### `WP-12`: `kylver-luau` Shell Extension Runtime (`ViewNode` IR & `HostBridge`)
- **Owns:** `crates/kylver-luau/**`
- **Reference sources:** `../runeshell/crates/runeshell-luau/src/{view_node,host_bridge,runtime,api,manifest}.rs`
- **Tasks:** Port declarative `ViewNode` IR (`NodeProps`, `NodeStyle`, `CanvasOp`, `SpringSpec`, `register_ui_module`), `HostBridge` trait, `ExtensionManager` (`MonitorCtx`, `PanelCtx`, `ModalCtx`), and unify `manifest.rs` + `watcher.rs` alongside existing `layout` and `workflow` plugins.

#### `WP-13`: `kylver-services` Desktop & D-Bus Services
- **Owns:** `crates/kylver-services/**`
- **Reference sources:** `../runeshell/crates/runeshell-services/src/{tray,pipewire,network,power,bluetooth,media,notifications,fcitx5,clipboard_history,idle,tz,io_host,thumbnails}.rs`
- **Tasks:** Port SNI/DBusMenu tray, PipeWire audio, NetworkManager, UPower/PowerProfiles, BlueZ Bluetooth, MPRIS2 media, freedesktop notifications/DND, Fcitx5, clipboard history, idle monitor, timezone/astronomy, async HTTP/process I/O, and thumbnail cache into `ServiceHub`.

#### `WP-14`: D-Bus Control, Portals & `systemd` User Units
- **Owns:** `crates/kylver-compositor/src/dbus.rs`, `systemd/**`, `data/kylver.desktop`
- **Tasks:** Expose `org.kylver.Compositor` and `org.freedesktop.portal.Settings` (`color-scheme`, `accent-color`) via `zbus`, plus `systemd/kylver.service`, `systemd/kylver-shell.service`, and `systemd/kylver-session.target` with `sd_notify` supervision.

### Wave 7 — Luau Shell Chrome & Bundled Extensions (2 Parallel Workstreams)

#### `WP-15`: Luau `ViewNode` Renderer & Extension Surfaces
- **Owns:** `crates/kylver-shell-core/src/luau_host.rs`, `crates/kylver-shell-ui/src/{luau_renderer,luau_bar,luau_panel,luau_modal,notifications}.rs`
- **Depends on:** `WP-12`, `WP-13`
- **Reference sources:** `../runeshell/crates/runeshell-core/src/luau_host.rs`, `../runeshell/crates/runeshell-components/src/{luau_renderer,luau_bar,luau_panel,luau_modal,notifications_overlay}.rs`
- **Tasks:** Wire `RealHostBridge` + `ExtensionHotReloadGuard`, port `render_view_node` (`ScaledImagePool`, canvas layers, springs), `LuauStatusBar` (replacing or composing with the static Rust bar), `LuauPanelSurface`, `LuauModalSurface`, `LuauHudSurface`, and `NotificationToastSurface`.

#### `WP-16`: Bundled `--!strict` `.luau` Extensions & Type Definitions
- **Owns:** `extensions/**`, `types/kylver-shell.d.luau`
- **Depends on:** `WP-12`, `WP-15`
- **Reference sources:** `../runeshell/extensions/*`, `../runeshell/types/runeshell.d.luau`
- **Tasks:** Adapt starter extensions (`kylver.workspaces`, `kylver.clock`, `kylver.tray`, `kylver.audio`, `kylver.network`, `kylver.power`, `kylver.notifications`, `kylver.osd`) to Kylver's native `HostBridge` and author `types/kylver-shell.d.luau`.

---

## Global Definition of Done (Every Work Package)

- `cargo fmt --check` passes.
- `cargo clippy --workspace --all-targets -- -D warnings` passes.
- `cargo test --workspace` passes with unit/integration coverage for the work package's new contracts.
- Layering invariants in [workspace.md](../architecture/workspace.md) hold (`kylverctl` stays tiny; `kylver-shell*` never links GPU/Smithay crates; `unsafe` stays quarantined to `kylver-gpu`).
