# Workspace Architecture & Crate Layering

The 22-crate Cargo workspace builds the desktop, the development tools (`kylver-shell-harness`, `kylver-dev-driver` and `kylver-test-host`), and the `xtask` installer.

- **`kylver`** — Smithay Wayland compositor, single-pass Vulkan/`wgpu` GPU host, Rune SSD, Luau layouts, Elm reducer/spring engine, `ShellSupervisor`, and `--session` login entrypoint.
- **`kylver-shell`** — Out-of-process, GPU-free desktop shell daemon (bar, centered launcher, quick settings, notifications/OSD, lock screen, Polkit & ScreenCast modals, Luau extensions) streaming Rune instances and incremental `R8` glyph atlas rows over `kylver_shell_v1` + `memfd`.
- **`kylver-portal`** — Standalone out-of-process XDG Desktop Portal backend (`org.freedesktop.impl.portal.desktop.kylver`) quarantining `pipewire`/`libspa` outside the compositor and shell.
- **`kylver-recorder`** — Standalone out-of-process screen recorder binary linking system `libav*` via a C shim (`c/libav_shim.c`) and native `pipewire` audio capture.
- **`kylver-dock`** — Separate GPU-free process for layouts that request the dock. It renders one `kylver_shell_v1` panel per requesting output.
- **`kylver-settings`** — Standalone GPU-free 15-page Desktop Settings application rendered over `kylver_rune_surface_v1`.
- **`kylver-plugin-preview`** — Packaged GPU-free preview utility for shell extensions and chrome decoration packs with offline dummy data, deep-merged overlays, hot-reload, headless `--snap`/`--tree`/`--script` output, and an interactive `kylver_rune_surface_v1` window.
- **`kylverctl`** — Lightweight native Rust control CLI for IPC control and `kylverctl doctor` diagnostics.
- **`kylver-broker`** — Per-user [automation](./computer-use.md) service for broker sessions, readiness, and redacted journals.
- **`xtask`** — Pure-Rust installer, uninstaller, FHS staging packager, and Arch Linux package builder.

## Crate Layering

### Layer 0 — Pure Foundations (`unsafe_code = "deny"`, zero Smithay / Vulkan / Rune)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-tokens` | Semantic token schema (`surface.*`, `border.*`, `text.*`, `space.*`, `typography.*`, `motion.*`, `transparency.*`, `effects.*`), ANSI 16 derivation, `0–200%` parametric roundness + concentric inner-radius math, `MonitorIdentity`/`MonitorSelector`, `GpuConfig`, `rules/*.toml`, HDR & input config schemas, and atomic layered TOML reload. | none |
| `kylver-protocol` | `kylver_shell_v1`, `kylver_rune_surface_v1` (v2), and server-only `frog_color_management_v1` bindings; double-buffered `#[repr(C)]` `memfd` ring layout; `kylverctl` JSON-line IPC schemas and the automation protocol; zero-dep `sd_notify`. | `kylver-tokens` |
| `kylver-core` | Pure Elm reducer `(State, Action) -> (DesiredState, Vec<Effect>)`, three-geometry window model, inverse hit-testing, critically damped spring reconciler & workspace slide strip, Global Overview & Window Stash, monitor identity cascade & contiguous layout compactor, primary GPU selection policy (`gpu_policy`), window rule & transparency resolution, HDR colorimetry/`.cube` LUT/opt-in `moxcms` ICC (`icc` feature), session lock state, and Rust fallback layouts. | `kylver-tokens` |

### Layer 1 — Shared Scripting & Self-Contained UI Kit (`unsafe_code = "deny"`)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-luau` | Sandboxed `mlua` Luau VM, instruction/time budgets, capability gating, `manifest.toml` + `settings_schema`, `inotify` live hot-reload, and runtimes for layouts, decorations, shell extensions (`ViewNode`), workflows/keybinds, and external theme sync (`SyncPlan`). | `kylver-core`, `kylver-tokens` |
| `kylver-kit` | Self-contained Kylver look on `rune-kit` + `kylver-tokens`: theme mapping (`KylverLook`), Lucide icon catalog, WCAG-checked panel primitives, thin scrollbars, and Nerd Font discovery shared by compositor SSD, `kylver-shell-ui`, and `kylver-settings`. | `kylver-tokens` |

### Layer 2 — GPU Host & Compositor Stack (`kylver` only)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-gpu` | **Only crate owning GPU `unsafe`**. Rune direct Vulkan (`rune::wgpu`) + `ash` Linux interop `VulkanHostContext`, `rune::render::Gpu::try_from_wgpu`, DMA-BUF/SHM/single-pixel texture caches, `ExplicitSyncPool` (`Queue::submit_with_vk_sync`), `ScanoutSwapchain`, `SceneCompositor` (single-`vkQueueSubmit` pass, linear HDR pipeline, concentric SDF clipping), `BackdropBlurPipeline`, `AsyncCaptureReadback`, `MemfdPanelHost`, `evaluate_direct_scanout`, and `GPU_LOST` recovery. | `kylver-core`, `kylver-protocol`, `kylver-tokens` |
| `kylver-ssd` | 100% safe CPU-side Rune Server-Side Decorations (floating titlebars, tab strips, tiling borders, overview cards/labels/filter HUD, inverse hit-testing, CSD/SSD negotiation). | `kylver-core`, `kylver-kit`, `kylver-tokens` |
| `kylver-compositor` | Smithay Wayland/DRM/KMS/GBM/libinput + nested `winit`/`wgpu::Surface` + headless backends (zero GLES/EGL), color management (`wp_color_manager_v1` + `frog_color_management_v1`), DRM HDR/VRR, `ext-session-lock-v1` + `LockerSupervisor`, `StashSuspendManager`, `ShellSupervisor`, `--session` bootstrap, capture/recording, and `zbus` control. | `kylver-core`, `kylver-gpu`, `kylver-luau`, `kylver-protocol` (`server`), `kylver-ssd`, `kylver-tokens` |

### Layer 3 — Out-of-Process GPU-Free Shell Stack (`kylver-shell` & `kylver-settings`)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-services` | Background `tokio` + `zbus` + `inotify` service bus (SNI tray, MPRIS2, NetworkManager, BlueZ, UPower, PipeWire audio, Fcitx5, notifications/DND, PAM lock auth, PolicyKit1 agent, `PortalPicker`, launcher search providers, external theme sync executor & ledger). | `kylver-core`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-tokens` |
| `kylver-shell-core` | GPU-free Rune client host (`FontSmoothing::Off`), double-buffered `memfd` `Instance` + dirty `R8` atlas writer, `kylver_shell_v1` client + `calloop`, POSIX signals + `sd_notify`, multi-monitor panels, lock/idle coordination, tooltips & popups. | `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-tokens` |
| `kylver-shell-ui` | Consolidated Rune shell chrome (`bar`, `start_menu`, `quick_settings`, `dock`, `notifications_overlay`, `capture_overlay`, `hdr_popover`, `lock_screen`, Luau `ViewNode` renderer). | `kylver-core`, `kylver-kit`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-shell-core`, `kylver-tokens` |

### Layer 4 — Thin Binaries & Workspace Tooling

| Crate | Binary | Workspace Deps |
| --- | --- | --- |
| `crates/kylver` | `kylver` | `kylver-compositor`, `kylver-core` |
| `crates/kylver-shell` | `kylver-shell`, `kylver-dock` | `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui` |
| `crates/kylver-portal` | `kylver-portal` | `kylver-protocol` (`client`), `kylver-tokens` |
| `crates/kylver-recorder` | `kylver-recorder` | `kylver-protocol`, `kylver-tokens` |
| `crates/kylver-settings` | `kylver-settings` | `kylver-kit`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-shell-core`, `kylver-tokens` |
| `crates/kylver-plugin-preview` | `kylver-plugin-preview` | `kylver-core`, `kylver-kit`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-shell-core`, `kylver-shell-harness`, `kylver-shell-ui`, `kylver-ssd`, `kylver-tokens` |
| `crates/kylver-shell-harness` | `kylver-shell-harness` | `kylver-kit`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-tokens` (headless fixture harness shared by tests and `kylver-plugin-preview`) |
| `crates/kylver-broker` | `kylver-broker` | `kylver-protocol` (`default-features = false`) |
| `crates/kylver-dev-driver` | `kylver-dev-driver` | `kylver-core`, `kylver-luau`, `kylver-protocol`, `kylver-services`, `kylver-settings`, `kylver-shell-core`, `kylver-shell-harness`, `kylver-shell-ui` (dev only) |
| `crates/kylverctl` | `kylverctl` | `kylver-protocol` (`default-features = false`), `kylver-tokens` |
| `crates/xtask` | `xtask` | none |

The `kylver-compositor` crate also builds the development binary `kylver-test-host`. For [isolated application input](computer-use.md#type-into-an-isolated-zenity-dialog), `kylver-dev-driver` starts this sibling process and exchanges keyboard batches and replies over private stdin and stdout pipes. The desktop installation excludes both binaries.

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
    b_portal(["kylver-portal"])
    b_rec(["kylver-recorder"])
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

    core --> svc
    luau --> svc
    proto --> svc
    tokens --> svc
    luau --> score
    proto --> score
    svc --> score
    tokens --> score

    core --> sui
    kit --> sui
    luau --> sui
    proto --> sui
    svc --> sui
    score --> sui
    tokens --> sui

    luau --> b_shell
    svc --> b_shell
    score --> b_shell
    sui --> b_shell

    proto --> b_portal
    tokens --> b_portal

    proto --> b_rec
    tokens --> b_rec

    kit --> b_settings
    luau --> b_settings
    proto --> b_settings
    svc --> b_settings
    score --> b_settings
    tokens --> b_settings

    proto --> b_ctl
    tokens --> b_ctl
```

## Layering Invariants (`deny.toml` & Workspace Lints)

1. **Pure core stays pure:** `kylver-tokens`, `kylver-protocol`, `kylver-core`, and `kylver-luau` never depend on Smithay, Vulkan/`wgpu`, or Rune.
2. **Process isolation in Cargo too:** `kylver-shell`, `kylver-settings`, `kylver-portal`, `kylver-recorder`, and `kylverctl` never depend on `kylver-gpu`, `kylver-ssd`, or `kylver-compositor`. `kylver-shell` and `kylver-settings` remain GPU-free at runtime (`FontSmoothing::Off`, zero Vulkan/`wgpu` initialization).
3. **Strict PipeWire & GTK quarantine (`deny.toml`):** `gtk4` and `gdk4` are banned workspace-wide. `pipewire` (`wrappers = ["kylver-portal", "kylver-recorder"]`) and `libspa` (`wrappers = ["kylver-portal", "kylver-recorder", "pipewire"]`) are quarantined strictly to `kylver-portal` and `kylver-recorder`, so ScreenCast consumers and video recording can never stall DRM VSync or bloat the shell.
4. **`kylverctl` stays tiny:** Depends only on `kylver-protocol`, `kylver-tokens`, and lightweight CLI/serialization crates—never `tokio`, `zbus`, Rune, Smithay, `mlua`, PipeWire, or GPU crates.
5. **Quarantined `unsafe` & zero GLES/EGL:** Workspace lints set `unsafe_code = "deny"` and `multiple_unsafe_ops_per_block = "deny"`. All `unsafe` is confined to minimal FFI/buffer boundaries with `#[expect(unsafe_code, reason = "...")]` and `// SAFETY:` comments:
   - Vulkan/DMA-BUF/explicit-sync interop in `crates/kylver-gpu/src/{device,transfer,client_import,dmabuf_bridge,explicit_sync,scanout_target}/`
   - `wl_shm` raw-pointer buffer helpers (`crates/kylver-compositor/src/backend/scene/surface_extract.rs`, `crates/kylver-compositor/src/capture/shm.rs`) and async-signal-safe `pre_exec` `RLIMIT_NOFILE` restoration (`crates/kylver-compositor/src/rlimit.rs`); DRM and nested backends remain 100% safe Rust with zero `GlesRenderer`/EGL
   - PipeWire/`libspa` C-FFI in `crates/kylver-portal/src/pw_stream/ffi.rs`
   - `libav*` C-FFI shim (`crates/kylver-recorder/c/libav_shim.{h,c}`), `mmap`, `DMA_BUF_IOCTL_SYNC`, and fd/priority helpers in `crates/kylver-recorder/src/libav/mod.rs`
   - PAM C-FFI in `crates/kylver-services/src/pam/{linux_pam.rs,identity.rs}`
6. **Self-contained Rune pin:** `anomalyco/rune`, `rune-fx`, and `rune-kit` stay locked to one git revision in the root `Cargo.toml`; external `wgpu` and `wgpu-hal` crates are banned via `deny.toml`.

## Repository Layout (Non-Crate Directories)

- `protocols/` — `kylver-shell-v1.xml`, `kylver-rune-surface-v1.xml`, and `frog-color-management-v1.xml`
- `extensions/` — 20 bundled `--!strict` `.luau` shell extensions
- `layouts/` — Bundled `--!strict` `.luau` compositor layouts (`dwindle`, `floating`, `master`, `scroll`)
- `decorations/` — Bundled `--!strict` `.luau` window decoration packs (`default`, `minimal`, `neon`)
- `workflows/` — Bundled `--!strict` `.luau` keybind & workflow scripts
- `rules/` — Bundled composable window rules (`kylver-settings.toml`, `satty.toml`, GTK/portal dialog auto-float defaults) staged to `/usr/share/kylver/rules/`
- `search_providers/` — Bundled `--!strict` `.luau` launcher search providers (`apps`, `menu`, `windows`, `calculator`, `command-runner`); `kylver.files` is a native Rust provider in `kylver-services`
- `sync/` — 16 bundled `--!strict` `.luau` external theme & settings sync targets
- `types/` — `kylver-{shell,layout,decoration,workflow,sync,search}.d.luau` host API definitions checked by `mise run luau-check`
- `data/` — Immutable `/usr/share/kylver/` defaults (themes, emojis, `input.toml`, portal configs, D-Bus activation templates, PAM policy, desktop entries, license notices)
- `systemd/` — `kylver.service`, `kylver-shell.service`, `kylver-broker.service`, `xdg-desktop-portal-kylver.service`, `kylver-session.target`
- `packaging/` — Arch Linux `PKGBUILD`, container builder, and QEMU VM verification harness
- `scripts/` — Developer scripts (`kylver-dev.sh`)
- `tests/` — Tear model-based test workspace (`tests/tear/`, with host crates `core`, `ui`, `compositor`, `wayland-core`, `wayland-input`, `portal-capture` and shared harnesses in `support`; see `tests/tear/README.md`) run via `mise run test-tear-all`
