# Workspace Architecture & Crate Layering

`kylver-de` is a single virtual Cargo workspace producing four desktop binaries plus a pure-Rust `xtask` installer/packager:

- **`kylver`** — Smithay Wayland compositor, single-pass Vulkan/`wgpu` GPU host, Rune SSD, Luau layouts, Elm reducer/spring engine, `ShellSupervisor`, and `--session` login entrypoint.
- **`kylver-shell`** — Out-of-process, GPU-free desktop shell daemon (bar, centered launcher, quick settings, dock, notifications/OSD, Luau extensions) streaming Rune instances and incremental `R8` glyph atlas rows over `kylver_shell_v1` + `memfd`.
- **`kylver-settings`** — Standalone GPU-free Desktop Settings application rendered over `kylver_rune_surface_v1`.
- **`kylverctl`** — Lightweight native Rust control CLI for IPC control (`shell restart`, `status`, `theme`, `layout`, `capture`, etc.) and local/live environment diagnostics (`kylverctl doctor`).
- **`xtask`** — Pure-Rust installer, uninstaller, and FHS staging packager backing `mise run install-local`, `mise run uninstall-local`, and `mise run install-destdir`.

## Crate Layering

### Layer 0 — Pure Foundations (`unsafe_code = "deny"`, zero Smithay / Vulkan / Rune)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-tokens` | Dark-first semantic token schema (`surface.*`, `border.*`, `text.*`, `type.*`, `space.*`, `motion.*`), `0–200%` parametric roundness + concentric inner-radius math, immutable `/usr/share/kylver/` defaults + sparse `~/.config/kylver/` TOML merge & atomic reload snapshot. | none |
| `kylver-protocol` | `kylver_shell_v1` (v2 with `quit_session`) & `kylver_rune_surface_v1` Wayland protocol bindings (`server`/`client` features), double-buffered `#[repr(C)]` `memfd` ring layout (`PanelGlassSpec`, dirty atlas rows, instance headers), `kylverctl` IPC/D-Bus message schemas (`ShellRestart`, supervisor telemetry), and zero-dep `sd_notify`. | `kylver-tokens` |
| `kylver-core` | Pure Elm reducer `(State, Action) -> (DesiredState, Effects[])`, three-geometry window model (configured / committed / visual `WindowPose`), inverse hit-testing, critically damped spring reconciler with idle settling, workspaces/outputs/grabs, and built-in Rust fallback layouts. | `kylver-tokens` |

### Layer 1 — Shared Scripting & Self-Contained UI Kit (`unsafe_code = "deny"`)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-luau` | Sandboxed `mlua` Luau VM, instruction/time budgets, capability gating, `manifest.toml` + `settings_schema`, `inotify` live hot-reload (`ExtensionWatcher`), compositor `WindowPose` layout plugin runtime, declarative `ViewNode` shell extension runtime, and user workflow hooks. | `kylver-core`, `kylver-tokens` |
| `kylver-kit` | Self-contained Kylver look on `rune-kit` + `kylver-tokens`: theme mapping, icon catalogs, density/typography scale, and bundled fonts shared by compositor SSD, `kylver-shell-ui`, and `kylver-settings`. | `kylver-tokens` |

### Layer 2 — GPU Host & Compositor Stack (`kylver` only)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-gpu` | **Only crate owning GPU `unsafe`** (guarded per-module via `#[expect(unsafe_code, reason = "...")]` with mandatory `// SAFETY:` comments). `ash` + `wgpu-hal` `open_with_callback` `VulkanHostContext`, `rune::render::Gpu::try_from_wgpu`, `DmabufImportCache` / `ShmTextureCache` / `SinglePixelTextureCache`, `ExplicitSyncPool`, `ScanoutSwapchain` + `ScanoutCpuFallback`, `SceneCompositor` single-`vkQueueSubmit` pass (`WindowPose` transforms, concentric SDF corner clipping, in-compositor SSD), `BackdropBlurPipeline` (scissor-clipped frosted-glass blur & drop shadows), `AsyncCaptureReadback`, `MemfdPanelHost` (`InternalTexture` mode), `evaluate_direct_scanout`, and `GPU_LOST` recovery. | `kylver-core`, `kylver-protocol`, `kylver-tokens` |
| `kylver-ssd` | Pure CPU-side, 100% safe Rust (`unsafe_code = "deny"`, zero Smithay / Vulkan / `wgpu`) layout-aware in-compositor Server-Side Decorations in Rune (floating titlebars, stacked/tabbed strips, 1px tiling borders, button hit-zones, CSD vs SSD negotiation policy). | `kylver-core`, `kylver-kit`, `kylver-tokens` |
| `kylver-compositor` | Stage B Smithay Wayland/DRM/KMS/GBM/libinput + nested `winit`/`wgpu::Surface` + headless backends (zero `GlesRenderer`/EGL in `drm.rs` and `nested.rs`; `renderer_gl` retired), `StageBSceneHost`, `zwp_linux_dmabuf_v1` + `wp_linux_drm_syncobj_manager_v1`, pruned Wayland protocol suite + `kylver_shell_v1` server (`SO_PEERCRED` external-shell authentication), `ShellSupervisor` crash-loop supervision, `--session` bootstrap (`systemd --user` / standalone fallback, XDG autostart, keyring), async-signal-safe `SIGTERM`/`SIGINT`/`SIGHUP` teardown, native `wgpu` capture + `zwlr_screencopy_v1`, `zbus` control & `org.freedesktop.portal.Settings`, wiring `core` + `luau` + `ssd` + `gpu`. | `kylver-core`, `kylver-gpu`, `kylver-luau`, `kylver-protocol` (`server`), `kylver-ssd`, `kylver-tokens` |

### Layer 3 — Out-of-Process GPU-Free Shell Stack (`kylver-shell` only)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-services` | Background `tokio` + `zbus` + `inotify` service bus: SNI/DBusMenu tray, MPRIS2, NetworkManager, UPower/PowerProfiles, PipeWire, Fcitx5, notifications/DND, IANA timezone/astronomy, async HTTP/process I/O, and live compositor/token watchers. | `kylver-protocol` (`client`), `kylver-tokens` |
| `kylver-shell-core` | GPU-free Rune client host (`FontSmoothing::Off`), double-buffered `memfd` `Instance` + dirty `R8` atlas writer, `kylver_shell_v1` Wayland client + `calloop`, POSIX `ShutdownSignalWatcher` + `sd_notify`, `ShellComponent`, multi-monitor panel coordinator, `TooltipManager`, `PopupCoordinator`. | `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-tokens` |
| `kylver-shell-ui` | Consolidated Rune shell chrome (`bar`, `launcher`, `quick_settings`, `dock`, `notifications`, `settings`, `ViewNode` → Rune renderer). | `kylver-kit`, `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-tokens` |

### Layer 4 — Thin Binaries & Workspace Tooling

| Crate | Binary | Workspace Deps |
| --- | --- | --- |
| `crates/kylver` | `kylver` | `kylver-compositor`, `kylver-core` |
| `crates/kylver-shell` | `kylver-shell` | `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui` |
| `crates/kylver-settings` | `kylver-settings` | `kylver-kit`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-shell-core`, `kylver-tokens` |
| `crates/kylver-shell-harness` | `kylver-shell-harness` | `kylver-kit`, `kylver-luau`, `kylver-protocol`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-tokens` (dev-only headless Rune bar/widget test harness) |
| `crates/kylverctl` | `kylverctl` | `kylver-protocol` (`default-features = false`), `kylver-tokens` (includes `doctor` diagnostics and `shell restart`) |
| `crates/xtask` | `xtask` | none (standalone pure-Rust installer, uninstaller, and FHS staging packager for `mise run install-local` / `install-destdir`) |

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
    b_settings(["kylver-settings"])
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
    core --> b_kylver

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

    kit --> b_settings
    luau --> b_settings
    proto --> b_settings
    svc --> b_settings
    score --> b_settings
    tokens --> b_settings

    proto --> b_ctl
    tokens --> b_ctl
```

## Session Lifecycle, Shell Ownership & Packaging

### Shell Ownership Modes

`kylver` enforces explicit single-owner supervision for `kylver-shell` via `ShellOwnershipMode`:

1. **`CompositorOwned` (default, dev/nested/standalone):** `kylver` spawns `kylver-shell` over a private pre-authenticated `UnixStream::pair()` (`WAYLAND_SOCKET`) with `ClientState::is_trusted_shell = true`. `ShellSupervisor` restarts unexpected crashes with bounded exponential backoff (`250ms` → `500ms` → `1s` → `2s` → `4s`, resetting after `30s` healthy uptime) and opens a circuit breaker after `5` crashes within `60s`. Users recover manually via `kylverctl shell restart` (`ControlRequest::ShellRestart`).
2. **`ExternalSystemd` (`kylver --external-shell`, production `systemd --user`):** `systemd --user` manages `kylver.service` and `kylver-shell.service` as siblings under `kylver-session.target`. The compositor never spawns a shell child; instead it authenticates incoming `WAYLAND_DISPLAY` connections via safe `rustix::net::sockopt::socket_peercred` (`SO_PEERCRED` UID match + canonical `/proc/<pid>/exe` equality against `--shell-bin`, with advisory `/proc/<pid>/cgroup` checking). Untrusted Wayland clients never see `kylver_shell_manager_v1`. Calling `kylverctl shell restart` in this mode instructs the user to run `systemctl --user restart kylver-shell.service`.
3. **`Disabled` (`kylver --no-shell`):** Disables out-of-process shell spawning and external shell trust (used for headless CI and minimal compositor debugging).

### Login Session Bootstrap & Diagnostics

- **`kylver --session`:** Display-manager (`wayland-sessions/kylver.desktop`) and bare-TTY session entrypoint. Imports login environment variables, starts `kylver-session.target` when `systemd --user` and `kylver.service` are available, or falls back to standalone in-process `CompositorOwned` execution (`--no-systemd`, `--no-autostart`, `--no-keyring`).
- **Deterministic Teardown:** Both `kylver` and `kylver-shell` install async-signal-safe `SIGTERM`/`SIGINT`/`SIGHUP` watchers (`calloop` self-pipe) and emit `sd_notify` `READY=1` / `STOPPING=1` over `NOTIFY_SOCKET`. Session logout (`kylver_shell_manager_v1` v2 `quit_session`) and POSIX signals cleanly reap child daemons, remove control IPC and Wayland sockets, unset published session variables, and exit with status `0`.
- **`kylverctl doctor`:** Validates installed binaries, `XDG_RUNTIME_DIR` permissions (`0700`) and session env, live compositor IPC & `ShellSupervisor` health, DRI/Vulkan/seat readiness, bundled assets & TOML syntax, and `systemd --user` / D-Bus unit consistency (`--json` and `--strict` supported).
- **Native Rust Packaging (`crates/xtask`):** Replaces shell install scripts with atomic binary installation, atomic asset directory swaps with rollback, and `# managed-by: kylver` unit protection via `mise run install-local`, `mise run uninstall-local`, and `mise run install-destdir -- --destdir <DIR> --prefix <PATH>`.

## Layering Invariants

1. **Pure core stays pure:** `kylver-tokens`, `kylver-protocol`, `kylver-core`, and `kylver-luau` never depend on Smithay, Vulkan/`wgpu`, or Rune.
2. **Process isolation in Cargo too:** `kylver-shell`, `kylver-settings`, and `kylverctl` never depend on `kylver-gpu`, `kylver-ssd`, or `kylver-compositor`. `kylver-shell` and `kylver-settings` stay GPU-free at runtime (`FontSmoothing::Off`, zero Vulkan/`wgpu` initialization).
3. **`kylverctl` stays tiny:** `kylverctl` depends only on `kylver-protocol`, `kylver-tokens`, and lightweight CLI/serialization crates—never `tokio`, `zbus`, Rune, Smithay, `mlua`, or GPU crates (even with `doctor`).
4. **Quarantined `unsafe` & zero GLES/EGL:** Workspace lints set `unsafe_code = "deny"` and `multiple_unsafe_ops_per_block = "deny"`. All GPU/Vulkan/DMA-BUF/explicit-sync/`wgpu-hal` `unsafe` is strictly quarantined to targeted submodules inside `kylver-gpu` via `#[expect(unsafe_code, reason = "...")]` with mandatory `// SAFETY:` comments. Both `backend/drm.rs` and `backend/nested.rs` are 100% safe Rust with zero `GlesRenderer`/EGL usage; the only non-GPU `unsafe` in `kylver-compositor` consists of two minimal `wl_shm` byte-copy helpers (`copy_wl_shm_buffer_bytes` in `backend/scene.rs` and `write_rgba_to_shm_argb8888` in `capture.rs`) required by Smithay 0.7's raw-pointer `with_buffer_contents` / `with_buffer_contents_mut` API.
5. **Self-contained Rune pin:** `anomalyco/rune` and `rune-kit` are pinned to a single git rev in the root `Cargo.toml` alongside their required `[patch.crates-io]` entries (`wgpu-hal`, `naga`, `winit`, `parley_engine`). `kylver-kit` is self-contained (no sibling repo path dependencies).

## Non-Crate Directories

- `protocols/` — `kylver-shell-v1.xml` and `kylver-rune-surface-v1.xml` Wayland extension specifications
- `extensions/` — Bundled `--!strict` `.luau` shell extensions
- `layouts/` — Bundled `--!strict` `.luau` compositor layouts
- `decorations/` — Bundled `--!strict` `.luau` window decoration packs
- `workflows/` — Bundled `--!strict` `.luau` keybind & workflow scripts
- `types/` — `kylver-shell.d.luau`, `kylver-layout.d.luau`, `kylver-decoration.d.luau`, and `kylver-workflow.d.luau` type definitions
- `data/` — Immutable `/usr/share/kylver/` defaults (TOML themes/tokens, D-Bus activation templates, desktop entries)
- `systemd/` — `kylver.service`, `kylver-shell.service`, `kylver-session.target`
- `packaging/` — Distro packaging recipes (e.g. `packaging/arch/PKGBUILD`)
