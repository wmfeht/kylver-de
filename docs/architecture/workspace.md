# Workspace Architecture & Crate Layering

`kylver-de` is an 18-crate virtual Cargo workspace producing five desktop binaries (`kylver`, `kylver-shell`, `kylver-portal`, `kylver-settings`, `kylverctl`), one dev harness (`kylver-shell-harness`), and a pure-Rust `xtask` installer/packager:

- **`kylver`** — Smithay Wayland compositor, single-pass Vulkan/`wgpu` GPU host (including HDR linear scene pipeline and color management), Rune SSD, Luau layouts, Elm reducer/spring engine, `ShellSupervisor`, and `--session` login entrypoint.
- **`kylver-shell`** — Out-of-process, GPU-free desktop shell daemon (bar, centered launcher, quick settings, dock, notifications/OSD, Polkit authentication & ScreenCast source-picker modals, Luau extensions) streaming Rune instances and incremental `R8` glyph atlas rows over `kylver_shell_v1` + `memfd`.
- **`kylver-portal`** — Standalone out-of-process XDG Desktop Portal backend (`org.freedesktop.impl.portal.desktop.kylver`) serving `Settings`, PipeWire `ScreenCast`, `Screenshot`, and `GlobalShortcuts` while quarantining `pipewire`/`libspa` outside the compositor and shell.
- **`kylver-settings`** — Standalone GPU-free 15-page Desktop Settings application rendered over `kylver_rune_surface_v1`.
- **`kylverctl`** — Lightweight native Rust control CLI for IPC control (`shell restart`, `status`, `theme`, `layout`, `capture`, `sync`, etc.) and local/live environment diagnostics (`kylverctl doctor`).
- **`xtask`** — Pure-Rust installer, uninstaller, FHS staging packager, and Arch Linux package builder backing `mise run install-local`, `mise run uninstall-local`, `mise run install-destdir`, and `mise run pkg:arch*`.

## Crate Layering

### Layer 0 — Pure Foundations (`unsafe_code = "deny"`, zero Smithay / Vulkan / Rune)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-tokens` | Dark-first semantic token schema (`surface.*`, `border.*`, `text.*`, `type.*`, `space.*`, `motion.*`), ANSI 16 palette derivation, `0–200%` parametric roundness + concentric inner-radius math, immutable `/usr/share/kylver/` defaults + sparse `~/.config/kylver/` TOML merge & atomic reload snapshot. | none |
| `kylver-protocol` | `kylver_shell_v1` (v7: `quit_session`, night light, DPMS/lock, keyboard layout, app catalog/activity sync, HDR controls, panel blur rect), `kylver_rune_surface_v1` (v2 with `set_render_scale`), and server-only `frog_color_management_v1` bindings; double-buffered `#[repr(C)]` `memfd` ring layout (`PanelGlassSpec`, dirty atlas rows, instance headers); `kylverctl` IPC/D-Bus message schemas; zero-dep `sd_notify`. | `kylver-tokens` |
| `kylver-core` | Pure Elm reducer `(State, Action) -> (DesiredState, Effects[])`, three-geometry window model (configured / committed / visual `WindowPose`), inverse hit-testing, critically damped spring reconciler with idle settling, Global Overview v2 & Window Stash state, HDR color/window-rule matcher & resolver, workspaces/outputs/grabs, and built-in Rust fallback layouts. | `kylver-tokens` |

### Layer 1 — Shared Scripting & Self-Contained UI Kit (`unsafe_code = "deny"`)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-luau` | Sandboxed `mlua` Luau VM, instruction/time budgets, capability gating, `manifest.toml` + `settings_schema`, `inotify` live hot-reload (`ExtensionWatcher`), compositor `WindowPose` layout plugin runtime, declarative `ViewNode` shell extension runtime, external theme sync reducer runtime (`SyncPlan`), and user workflow/keybind hooks. | `kylver-core`, `kylver-tokens` |
| `kylver-kit` | Self-contained Kylver look on `rune-kit` + `kylver-tokens`: theme mapping, Lucide icon catalogs, density/typography scale, and bundled fonts shared by compositor SSD, `kylver-shell-ui`, and `kylver-settings`. | `kylver-tokens` |

### Layer 2 — GPU Host & Compositor Stack (`kylver` only)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-gpu` | **Only crate owning GPU `unsafe`** (guarded via `#[expect(unsafe_code, reason = "...")]` with mandatory `// SAFETY:` comments). `ash` + `wgpu-hal` `open_with_callback` `VulkanHostContext`, `rune::render::Gpu::try_from_wgpu`, `DmabufImportCache` / `ShmTextureCache` / `SinglePixelTextureCache`, `ExplicitSyncPool`, `ScanoutSwapchain` + `ScanoutCpuFallback`, `SceneCompositor` single-`vkQueueSubmit` pass (`WindowPose` transforms, linear HDR scene pipeline, concentric SDF corner clipping, in-compositor SSD), `BackdropBlurPipeline` (scissor-clipped frosted-glass blur & drop shadows), `AsyncCaptureReadback`, `MemfdPanelHost` (`InternalTexture` mode), `evaluate_direct_scanout`, and `GPU_LOST` recovery. | `kylver-core`, `kylver-protocol`, `kylver-tokens` |
| `kylver-ssd` | Pure CPU-side, 100% safe Rust (`unsafe_code = "deny"`, zero Smithay / Vulkan / `wgpu`) layout-aware in-compositor Server-Side Decorations in Rune (floating titlebars, stacked/tabbed strips, 1px tiling borders, overview cards/labels, button hit-zones, CSD vs SSD negotiation policy). | `kylver-core`, `kylver-kit`, `kylver-tokens` |
| `kylver-compositor` | Stage B Smithay Wayland/DRM/KMS/GBM/libinput + nested `winit`/`wgpu::Surface` + headless backends (zero `GlesRenderer`/EGL), `StageBSceneHost`, `zwp_linux_dmabuf_v1` + `wp_linux_drm_syncobj_manager_v1`, color management (`wp_color_management_v1` + `frog_color_management_v1`), DRM HDR lifecycle & steady-state VRR, pruned Wayland protocol suite + `kylver_shell_v1` v7 server (`SO_PEERCRED` external-shell authentication), `ShellSupervisor` crash-loop supervision, `--session` bootstrap (`systemd --user` / standalone fallback, XDG autostart, keyring), async-signal-safe `SIGTERM`/`SIGINT`/`SIGHUP` teardown, native `wgpu` capture (dual SDR/HDR PNG, `x2bgr10le` HDR10 recording, `ext-image-copy-capture-v1`, `zwlr_screencopy_v1`), `zbus` control (`org.kylver.Compositor`), wiring `core` + `luau` + `ssd` + `gpu`. | `kylver-core`, `kylver-gpu`, `kylver-luau`, `kylver-protocol` (`server`), `kylver-ssd`, `kylver-tokens` |

### Layer 3 — Out-of-Process GPU-Free Shell Stack (`kylver-shell` & `kylver-settings`)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-services` | Background `tokio` + `zbus` + `inotify` service bus: SNI/DBusMenu tray, MPRIS2, NetworkManager, BlueZ, UPower/PowerProfiles, audio volume, Fcitx5, notifications/DND, native PAM lock auth, native PolicyKit1 agent (`org.freedesktop.PolicyKit1.AuthenticationAgent`) + LUKS `udisksctl` unlock, ScreenCast picker service (`org.kylver.Shell.PortalPicker`), launcher search providers, external theme sync executor & ledger (`kylver-sync`), IANA timezone/astronomy, async HTTP/process I/O, and live compositor/token watchers. | `kylver-core`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-tokens` |
| `kylver-shell-core` | GPU-free Rune client host (`FontSmoothing::Off`), double-buffered `memfd` `Instance` + dirty `R8` atlas writer, `kylver_shell_v1` Wayland client + `calloop`, POSIX `ShutdownSignalWatcher` + `sd_notify`, `ShellComponent`, multi-monitor panel coordinator, `TooltipManager`, `PopupCoordinator`. | `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-tokens` |
| `kylver-shell-ui` | Consolidated Rune shell chrome (`bar`, `start_menu`, `quick_settings`, `dock`, `notifications`, `capture_overlay`, `ViewNode` → Rune renderer). | `kylver-core`, `kylver-kit`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-shell-core`, `kylver-tokens` |

### Layer 4 — Thin Binaries & Workspace Tooling

| Crate | Binary | Workspace Deps |
| --- | --- | --- |
| `crates/kylver` | `kylver` | `kylver-compositor`, `kylver-core` |
| `crates/kylver-shell` | `kylver-shell` | `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui` |
| `crates/kylver-portal` | `kylver-portal` | `kylver-protocol` (`client`), `kylver-tokens` (standalone XDG Desktop Portal backend owning `pipewire`/`libspa`, `ext-image-copy-capture-v1`, restore tokens, and `org.freedesktop.impl.portal.*` interfaces) |
| `crates/kylver-settings` | `kylver-settings` | `kylver-kit`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-shell-core`, `kylver-tokens` |
| `crates/kylver-shell-harness` | `kylver-shell-harness` | `kylver-kit`, `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-tokens` (dev-only headless Rune bar/widget test harness) |
| `crates/kylverctl` | `kylverctl` | `kylver-protocol` (`default-features = false`), `kylver-tokens` (includes `doctor` diagnostics and `shell restart`) |
| `crates/xtask` | `xtask` | none (standalone pure-Rust installer, uninstaller, FHS staging packager, and Arch Linux package builder) |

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

    kit --> b_settings
    luau --> b_settings
    proto --> b_settings
    svc --> b_settings
    score --> b_settings
    tokens --> b_settings

    proto --> b_ctl
    tokens --> b_ctl
```

## Portal, ScreenCast & PolicyKit1 Service Contracts

### XDG Desktop Portal Backend (`org.freedesktop.impl.portal.desktop.kylver`)

`kylver-portal` (`systemd/xdg-desktop-portal-kylver.service`, D-Bus activation template `data/org.freedesktop.impl.portal.desktop.kylver.service`) owns the single well-known session bus name `org.freedesktop.impl.portal.desktop.kylver` and exports all four Kylver backend interfaces at `/org/freedesktop/portal/desktop` (declared in `data/kylver.portal` with `UseIn=kylver;`). Portal routing in `data/kylver-portals.conf` maps these four interfaces to `kylver` while delegating `FileChooser`, `OpenURI`, `Access`, `Background`, and `Notification` to `gtk` (`default=gtk`):

- **`org.freedesktop.impl.portal.Settings` (v1):** Serves `org.freedesktop.appearance` (`color-scheme`, `accent-color`, `contrast`), seeded from `kylver-tokens` and kept live via `org.kylver.Compositor.GetAppearanceSettings` and `AppearanceChanged`, emitting `SettingChanged` strictly for changed keys.
- **`org.freedesktop.impl.portal.ScreenCast` (v5):** Drives `ext-image-copy-capture-v1` + `ext-foreign-toplevel-list-v1` capture into dedicated PipeWire (`pw-screencast`) video streams (DMA-BUF modifier negotiation with `memfd` SHM fallback, demand-driven pause/resume pacing, and single-use rotating restore tokens persisted atomically with mode `0o600` under `$XDG_STATE_HOME/kylver/portal-restore-tokens.json` keyed by `(app_id, token)`).
- **`org.freedesktop.impl.portal.Screenshot` (v2):** Implements non-interactive Wayland output capture, interactive compositor overlay capture, and 1×1 sRGB `PickColor` with atomic `0o600` PNG output under `$XDG_CACHE_HOME/kylver/portal-screenshots` and cooperative `org.freedesktop.impl.portal.Request.Close()` cancellation.
- **`org.freedesktop.impl.portal.GlobalShortcuts` (v1):** Manages per-session validated shortcut bindings (`CreateSession`, `BindShortcuts`, `ListShortcuts`, `Activated`, `Deactivated`, `ShortcutsChanged`) bridged over `kylver-protocol` IPC with deterministic cleanup on `Session.Close()` or caller bus disconnect.

### Shell Source Picker (`org.kylver.Shell.PortalPicker`)

`kylver-services::portal_picker::PortalPickerService` exports `org.kylver.Shell.PortalPicker` at `/org/kylver/Shell/PortalPicker` on session D-Bus inside `kylver-shell`:

- **Methods:** `PickSources(request_id, app_id, options_json, candidates_json) -> (accepted, selected_ids_json, persist)` and `CancelPick(request_id) -> ()`.
- **Authorization & UI:** Every incoming call verifies same-UID ownership via `org.freedesktop.DBus.GetConnectionUnixUser` (`rustix::process::getuid`). Requests are queued and presented by the GPU-free Luau `kylver.portal-picker` modal extension, reading ephemeral `320×180` thumbnails from `$XDG_RUNTIME_DIR/kylver-portal-thumbs/` that `kylver-portal` removes immediately when the dialog settles or cancels.

### Native PolicyKit1 Authentication Agent (`org.freedesktop.PolicyKit1.AuthenticationAgent`)

`kylver-services::polkit` registers Kylver's native system-bus authentication agent at `/org/freedesktop/PolicyKit1/AuthenticationAgent` with `org.freedesktop.PolicyKit1.Authority` (`RegisterAuthenticationAgent`) inside `kylver-shell`:

- **Methods & Security:** Implements `BeginAuthentication` and `CancelAuthentication`, strictly authenticating `uid == 0` callers via `org.freedesktop.DBus.GetConnectionUnixUser`. Credentials entered in the GPU-free Luau `kylver.polkit` modal are passed solely over stdin to `polkit-agent-helper-1` (or `udisksctl unlock` for LUKS drive unlocks) and overwritten immediately via `zeroize::Zeroize` (with Luau `state.password = ""` cleared on every exit path).

## Session Lifecycle, Shell Ownership & Packaging

### Shell Ownership Modes

`kylver` enforces explicit single-owner supervision for `kylver-shell` via `ShellOwnershipMode`:

1. **`CompositorOwned` (default, dev/nested/standalone):** `kylver` spawns `kylver-shell` over a private pre-authenticated `UnixStream::pair()` (`WAYLAND_SOCKET`) with `ClientState::is_trusted_shell = true`. `ShellSupervisor` restarts unexpected crashes with bounded exponential backoff (`250ms` → `500ms` → `1s` → `2s` → `4s`, resetting after `30s` healthy uptime) and opens a circuit breaker after `5` crashes within `60s`. Users recover manually via `kylverctl shell restart` (`ControlRequest::ShellRestart`).
2. **`ExternalSystemd` (`kylver --external-shell`, production `systemd --user`):** `systemd --user` manages `kylver.service`, `kylver-shell.service`, and `xdg-desktop-portal-kylver.service` under `kylver-session.target`. The compositor never spawns a shell child; instead it authenticates incoming `WAYLAND_DISPLAY` connections via safe `rustix::net::sockopt::socket_peercred` (`SO_PEERCRED` UID match + canonical `/proc/<pid>/exe` equality against `--shell-bin`, with advisory `/proc/<pid>/cgroup` checking). Untrusted Wayland clients never see `kylver_shell_manager_v1`. Calling `kylverctl shell restart` in this mode instructs the user to run `systemctl --user restart kylver-shell.service`.
3. **`Disabled` (`kylver --no-shell`):** Disables out-of-process shell spawning and external shell trust (used for headless CI and minimal compositor debugging).

### Login Session Bootstrap & Diagnostics

- **`kylver --session`:** Display-manager (`wayland-sessions/kylver.desktop`) and bare-TTY session entrypoint. Imports login environment variables, starts `kylver-session.target` when `systemd --user` and `kylver.service` are available, or falls back to standalone in-process `CompositorOwned` execution (`--no-systemd`, `--no-autostart`, `--no-keyring`).
- **Deterministic Teardown:** Both `kylver` and `kylver-shell` install async-signal-safe `SIGTERM`/`SIGINT`/`SIGHUP` watchers (`calloop` self-pipe) and emit `sd_notify` `READY=1` / `STOPPING=1` over `NOTIFY_SOCKET`. Session logout (`kylver_shell_manager_v1` `quit_session`) and POSIX signals cleanly reap child daemons, remove control IPC and Wayland sockets, unset published session variables, and exit with status `0`.
- **`kylverctl doctor`:** Validates installed binaries, `XDG_RUNTIME_DIR` permissions (`0700`) and session env, live compositor IPC & `ShellSupervisor` health, DRI/Vulkan/seat readiness, bundled assets & TOML syntax, and `systemd --user` / D-Bus unit consistency (`--json` and `--strict` supported).
- **Native Rust Packaging (`crates/xtask`):** Replaces shell install scripts with atomic binary installation, atomic asset directory swaps with rollback, and `# managed-by: kylver` unit protection via `mise run install-local`, `mise run uninstall-local`, `mise run install-destdir -- --destdir <DIR> --prefix <PATH>`, and `mise run pkg:arch*`.

## Layering Invariants

1. **Pure core stays pure:** `kylver-tokens`, `kylver-protocol`, `kylver-core`, and `kylver-luau` never depend on Smithay, Vulkan/`wgpu`, or Rune.
2. **Process isolation in Cargo too:** `kylver-shell`, `kylver-settings`, `kylver-portal`, and `kylverctl` never depend on `kylver-gpu`, `kylver-ssd`, or `kylver-compositor`. `kylver-shell` and `kylver-settings` stay GPU-free at runtime (`FontSmoothing::Off`, zero Vulkan/`wgpu` initialization).
3. **Strict PipeWire quarantine (`deny.toml`):** `pipewire` (`wrappers = ["kylver-portal"]`) and `libspa` (`wrappers = ["kylver-portal", "pipewire"]`) are strictly quarantined to `crates/kylver-portal` in `deny.toml` alongside hard bans on `gtk4` and `gdk4`. Neither `kylver`, `kylver-shell`, `kylver-settings`, nor `kylverctl` links PipeWire, preventing ScreenCast consumers from ever stalling the compositor's DRM render loop or inflating shell memory.
4. **`kylverctl` stays tiny:** `kylverctl` depends only on `kylver-protocol`, `kylver-tokens`, and lightweight CLI/serialization crates—never `tokio`, `zbus`, Rune, Smithay, `mlua`, PipeWire, or GPU crates (even with `doctor`).
5. **Quarantined `unsafe` & zero GLES/EGL:** Workspace lints set `unsafe_code = "deny"` and `multiple_unsafe_ops_per_block = "deny"`. All `unsafe` blocks are strictly quarantined to targeted FFI/buffer boundaries via `#[expect(unsafe_code, reason = "...")]` with mandatory `// SAFETY:` comments:
   - GPU/Vulkan/DMA-BUF/explicit-sync/`wgpu-hal` inside `crates/kylver-gpu/src/{device,client_import,dmabuf_bridge,explicit_sync,scanout_target}/`
   - Two minimal `wl_shm` raw-pointer helpers (`crates/kylver-compositor/src/backend/scene/surface_extract.rs` and `crates/kylver-compositor/src/capture/shm.rs` required by Smithay 0.7's raw-pointer buffer callbacks) plus the async-signal-safe `CommandExt::pre_exec` `RLIMIT_NOFILE` restoration helper (`crates/kylver-compositor/src/rlimit.rs`) — DRM and nested backends remain 100% safe Rust with zero `GlesRenderer`/EGL
   - PipeWire/`libspa` C-FFI buffer/metadata pointers inside `crates/kylver-portal/src/pw_stream/ffi.rs`
   - PAM C-FFI bindings inside `crates/kylver-services/src/pam/{linux_pam.rs,identity.rs}`
6. **Self-contained Rune pin:** `anomalyco/rune` and `rune-kit` are pinned to a single git rev in the root `Cargo.toml` alongside their required `[patch.crates-io]` entries (`wgpu`, `wgpu-hal`, `naga`). `kylver-kit` is self-contained (no sibling repo path dependencies).

## Non-Crate Directories

- `protocols/` — `kylver-shell-v1.xml`, `kylver-rune-surface-v1.xml`, and `frog-color-management-v1.xml` Wayland protocol specifications
- `extensions/` — Bundled `--!strict` `.luau` shell extensions (including `kylver.polkit` and `kylver.portal-picker`)
- `layouts/` — Bundled `--!strict` `.luau` compositor layouts (`dwindle`, `floating`, `master`, `scroll`)
- `decorations/` — Bundled `--!strict` `.luau` window decoration packs (`default`, `minimal`, `neon`)
- `workflows/` — Bundled `--!strict` `.luau` keybind & workflow scripts
- `sync/` — Bundled `--!strict` `.luau` external theme & settings sync targets (16 first-party targets)
- `types/` — `kylver-shell.d.luau`, `kylver-layout.d.luau`, `kylver-decoration.d.luau`, `kylver-workflow.d.luau`, and `kylver-sync.d.luau` type definitions checked by `mise run luau-check`
- `data/` — Immutable `/usr/share/kylver/` defaults (TOML themes/tokens, emojis, `kylver.portal`, `kylver-portals.conf`, D-Bus activation templates, PAM policy, license texts, desktop entries)
- `systemd/` — `kylver.service`, `kylver-shell.service`, `xdg-desktop-portal-kylver.service`, `kylver-session.target`
- `packaging/` — Distro packaging recipes (`packaging/arch/PKGBUILD`, container builder, QEMU Arch VM verification harness)
- `scripts/` — Developer utilities (`kylver-dev.sh`, `bench-compositors.py`)
- `tests/` — Tear model-based test hosts (`tear`, `tear-ui`, `tear-compositor`) run via `mise run test-tear-all`

## Nested Compositor Event Loop & Benchmarks

The nested backend wakes on host input, Wayland connections (including sandbox listeners) and requests, control connections, XWayland, and shutdown signals. It flushes protocol replies before acquiring a surface texture. The 16 ms frame clock paces drawing and frame callbacks; the 4 ms fallback for in-flight control requests only shortens the wait for services. Each turn accepts at most 32 connections per main listener. The Wayland library drains already-connected clients in a single dispatch call, so an unbounded request stream or blocking GPU work can still delay the next turn.

```bash
mise run bench-compositors -- --runs 4 --json target/compositor-samples.json
```

Requires Linux, Python 3, Sway, niri, Hyprland (Lua configuration), and a GPU render node (`--device /dev/dri/renderD128` by default). The runner creates private homes, Wayland sockets, and disconnected D-Bus addresses. Headless Sway hosts niri, which provides the `xdg_wm_base` version required by Hyprland. Each pair runs release Kylver and installed Hyprland sequentially, reversing order every pair. Both use Master, no desktop shell or X11 clients, and a verified 1280×720 60 Hz output.

The benchmark reports pooled medians and nearest-rank p95 for client timings:

- Startup through a client registry and output check, then compositor-only idle CPU (100% = one core, two seconds after one second settling) and proportional memory (PSS).
- 100 sequential Wayland sync round trips and 120 full-damage 640×360 shared-memory commits to frame callback, after 30 warmups.
- 30 cycles opening a second toplevel alongside the first, 225 ms apart. Initial configure and first callback are timed from creation. The client targets close at 125 ms and synchronizes before the next cycle.

Frame callbacks signal when the client may draw again—they do not measure presentation or input-to-photon latency. Use these results for nested comparisons, not bare-metal DRM performance.
