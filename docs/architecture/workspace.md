# Workspace Architecture & Crate Layering

`kylver-de` is a single virtual Cargo workspace producing three binaries:

- **`kylver`** — Smithay Wayland compositor, single-pass Vulkan/`wgpu` GPU host, Rune SSD, Luau layouts, and Elm reducer/spring engine.
- **`kylver-shell`** — Out-of-process, GPU-free desktop shell daemon (bar, centered launcher, quick settings, dock, notifications/OSD, unified settings, Luau extensions) streaming Rune instances and incremental `R8` glyph atlas rows over `kylver_shell_v1` + `memfd`.
- **`kylverctl`** — Lightweight native Rust control CLI for D-Bus/IPC control, diagnostics, and atomic TOML theme reloads.

## Crate Layering

### Layer 0 — Pure Foundations (`unsafe_code = "deny"`, zero Smithay / Vulkan / Rune)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-tokens` | Dark-first semantic token schema (`surface.*`, `border.*`, `text.*`, `type.*`, `space.*`, `motion.*`), `0–200%` parametric roundness + concentric inner-radius math, immutable `/usr/share/kylver/` defaults + sparse `~/.config/kylver/` TOML merge & atomic reload snapshot. | none |
| `kylver-protocol` | `kylver_shell_v1` Wayland protocol bindings (`server`/`client` features), double-buffered `#[repr(C)]` `memfd` ring layout (`PanelGlassSpec`, dirty atlas rows, instance headers), `kylverctl` IPC/D-Bus message schemas, and zero-dep `sd_notify`. | `kylver-tokens` |
| `kylver-core` | Pure Elm reducer `(State, Action) -> (DesiredState, Effects[])`, three-geometry window model (configured / committed / visual `WindowPose`), inverse hit-testing, critically damped spring reconciler with idle settling, workspaces/outputs/grabs, and built-in Rust fallback layouts. | `kylver-tokens` |

### Layer 1 — Shared Scripting & Self-Contained UI Kit (`unsafe_code = "deny"`)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-luau` | Sandboxed `mlua` Luau VM, instruction/time budgets, capability gating, `manifest.toml` + `settings_schema`, `inotify` live hot-reload (`ExtensionWatcher`), compositor `WindowPose` layout plugin runtime, declarative `ViewNode` shell extension runtime, and user workflow hooks. | `kylver-core`, `kylver-tokens` |
| `kylver-kit` | Self-contained Kylver look on `rune-kit` + `kylver-tokens`: theme mapping, icon catalogs, density/typography scale, and bundled fonts shared by compositor SSD and `kylver-shell-ui`. | `kylver-tokens` |

### Layer 2 — GPU Host & Compositor Stack (`kylver` only)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-gpu` | **Only crate owning GPU `unsafe`** (guarded per-module via `#[expect(unsafe_code, reason = "...")]` with mandatory `// SAFETY:` comments). `ash` + `wgpu-hal` `open_with_callback` `VulkanHostContext`, `rune::render::Gpu::try_from_wgpu`, `DmabufImportCache` / `ShmTextureCache` / `SinglePixelTextureCache`, `ExplicitSyncPool`, `ScanoutSwapchain` + `ScanoutCpuFallback`, `SceneCompositor` single-`vkQueueSubmit` pass (`WindowPose` transforms, concentric SDF corner clipping, in-compositor SSD), `BackdropBlurPipeline` (scissor-clipped frosted-glass blur & drop shadows), `AsyncCaptureReadback`, `MemfdPanelHost` (`InternalTexture` mode), `evaluate_direct_scanout`, and `GPU_LOST` recovery. | `kylver-core`, `kylver-protocol`, `kylver-tokens` |
| `kylver-ssd` | Pure CPU-side, 100% safe Rust (`unsafe_code = "deny"`, zero Smithay / Vulkan / `wgpu`) layout-aware in-compositor Server-Side Decorations in Rune (floating titlebars, stacked/tabbed strips, 1px tiling borders, button hit-zones, CSD vs SSD negotiation policy). | `kylver-core`, `kylver-kit`, `kylver-tokens` |
| `kylver-compositor` | Stage B Smithay Wayland/DRM/KMS/GBM/libinput + nested `winit`/`wgpu::Surface` + headless backends (zero `GlesRenderer`/EGL in `drm.rs` and `nested.rs`; `renderer_gl` retired), `StageBSceneHost`, `zwp_linux_dmabuf_v1` + `wp_linux_drm_syncobj_manager_v1`, pruned Wayland protocol suite + `kylver_shell_v1` server, native `wgpu` capture + `zwlr_screencopy_v1`, async effect host, `zbus` control & `org.freedesktop.portal.Settings`, wiring `core` + `luau` + `ssd` + `gpu`. | `kylver-core`, `kylver-gpu`, `kylver-luau`, `kylver-protocol` (`server`), `kylver-ssd`, `kylver-tokens` |

### Layer 3 — Out-of-Process GPU-Free Shell Stack (`kylver-shell` only)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-services` | Background `tokio` + `zbus` + `inotify` service bus: SNI/DBusMenu tray, MPRIS2, NetworkManager, UPower/PowerProfiles, PipeWire, Fcitx5, notifications/DND, IANA timezone/astronomy, async HTTP/process I/O, and live compositor/token watchers. | `kylver-protocol` (`client`), `kylver-tokens` |
| `kylver-shell-core` | GPU-free Rune client host (`FontSmoothing::Off`), double-buffered `memfd` `Instance` + dirty `R8` atlas writer, `kylver_shell_v1` Wayland client + `calloop`, `ShellComponent`, multi-monitor panel coordinator, `TooltipManager`, `PopupCoordinator`. | `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-tokens` |
| `kylver-shell-ui` | Consolidated Rune shell chrome (`bar`, `launcher`, `quick_settings`, `dock`, `notifications`, `settings`, `ViewNode` → Rune renderer). | `kylver-kit`, `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-tokens` |

### Layer 4 — Thin Binaries

| Crate | Binary | Workspace Deps |
| --- | --- | --- |
| `crates/kylver` | `kylver` | `kylver-compositor` |
| `crates/kylver-shell` | `kylver-shell` | `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui` |
| `crates/kylver-shell-harness` | `kylver-shell-harness` | `kylver-kit`, `kylver-luau`, `kylver-protocol`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-tokens` (dev-only headless Rune bar/widget test harness) |
| `crates/kylverctl` | `kylverctl` | `kylver-protocol` (`client`), `kylver-tokens` |

## Dependency Graph

```mermaid
flowchart BT
    tokens["kylver-tokens"]
    proto["kylver-protocol"]
    core["kylver-core"]
    luau["kylver-luau"]
    kit["kylver-kit"]
    gpu["kylver-gpu"]
    ssd["kylver-ssd"]
    comp["kylver-compositor"]
    svc["kylver-services"]
    score["kylver-shell-core"]
    sui["kylver-shell-ui"]
    b_kylver(["kylver"])
    b_shell(["kylver-shell"])
    b_ctl(["kylverctl"])

    tokens --> proto
    tokens --> core
    tokens --> kit
    core --> luau
    tokens --> luau

    core --> gpu
    proto --> gpu
    tokens --> gpu

    core --> ssd
    kit --> ssd
    tokens --> ssd

    core --> comp
    gpu --> comp
    luau --> comp
    proto --> comp
    ssd --> comp
    tokens --> comp
    comp --> b_kylver

    proto --> svc
    tokens --> svc
    luau --> score
    proto --> score
    svc --> score
    tokens --> score

    kit --> sui
    luau --> sui
    svc --> sui
    score --> sui
    tokens --> sui

    luau --> b_shell
    svc --> b_shell
    score --> b_shell
    sui --> b_shell

    proto --> b_ctl
    tokens --> b_ctl
```

## Layering Invariants

1. **Pure core stays pure:** `kylver-tokens`, `kylver-protocol`, `kylver-core`, and `kylver-luau` never depend on Smithay, Vulkan/`wgpu`, or Rune.
2. **Process isolation in Cargo too:** `kylver-shell` and `kylverctl` never depend on `kylver-gpu`, `kylver-ssd`, or `kylver-compositor`. `kylver-shell` stays GPU-free at runtime (`FontSmoothing::Off`, zero Vulkan/`wgpu` initialization).
3. **`kylverctl` stays tiny:** `kylverctl` depends only on `kylver-protocol`, `kylver-tokens`, and lightweight CLI/D-Bus crates—never Rune, Smithay, `mlua`, or GPU crates.
4. **Quarantined `unsafe` & zero GLES/EGL:** Workspace lints set `unsafe_code = "deny"` and `multiple_unsafe_ops_per_block = "deny"`. All GPU/Vulkan/DMA-BUF/explicit-sync/`wgpu-hal` `unsafe` is strictly quarantined to targeted submodules inside `kylver-gpu` via `#[expect(unsafe_code, reason = "...")]` with mandatory `// SAFETY:` comments. Both `backend/drm.rs` and `backend/nested.rs` are 100% safe Rust with zero `GlesRenderer`/EGL usage; the only non-GPU `unsafe` in `kylver-compositor` consists of two minimal `wl_shm` byte-copy helpers (`copy_wl_shm_buffer_bytes` in `backend/scene.rs` and `write_rgba_to_shm_argb8888` in `capture.rs`) required by Smithay 0.7's raw-pointer `with_buffer_contents` / `with_buffer_contents_mut` API.
5. **Self-contained Rune pin:** When `anomalyco/rune` and `rune-kit` are added, pin a single git rev in the root `Cargo.toml` alongside its required `[patch.crates-io]` entries (`wgpu-hal`, `naga`, `winit`, `parley_engine`, `accesskit_*`). `kylver-kit` is self-contained (no sibling repo path dependencies).

## Planned Non-Crate Directories

- `protocols/` — `kylver-shell-v1.xml` Wayland extension specification
- `extensions/` — Bundled `--!strict` `.luau` shell extensions
- `layouts/` — Bundled `--!strict` `.luau` compositor layouts
- `types/` — `kylver-shell.d.luau` and `kylver-layout.d.luau` type definitions
- `data/` — Immutable `/usr/share/kylver/` defaults (TOML themes/tokens, keybinds, session desktop entry)
- `systemd/` — `kylver.service`, `kylver-shell.service`, `kylver-session.target`
