# Workspace Architecture & Crate Layering

`kylver-de` is a single virtual Cargo workspace producing five desktop binaries plus a pure-Rust `xtask` installer/packager:

- **`kylver`** — Smithay Wayland compositor, single-pass Vulkan/`wgpu` GPU host, Rune SSD, Luau layouts, Elm reducer/spring engine, `ShellSupervisor`, and `--session` login entrypoint.
- **`kylver-shell`** — Out-of-process, GPU-free desktop shell daemon (bar, centered launcher, quick settings, dock, notifications/OSD, Polkit authentication & ScreenCast source-picker modals, Luau extensions) streaming Rune instances and incremental `R8` glyph atlas rows over `kylver_shell_v1` + `memfd`.
- **`kylver-portal`** — Standalone out-of-process XDG Desktop Portal backend (`org.freedesktop.impl.portal.desktop.kylver`) serving `Settings`, PipeWire `ScreenCast`, `Screenshot`, and `GlobalShortcuts` while quarantining `pipewire`/`libspa` outside the compositor and shell.
- **`kylver-settings`** — Standalone GPU-free Desktop Settings application rendered over `kylver_rune_surface_v1`.
- **`kylverctl`** — Lightweight native Rust control CLI for IPC control (`shell restart`, `status`, `theme`, `layout`, `capture`, etc.) and local/live environment diagnostics (`kylverctl doctor`).
- **`xtask`** — Pure-Rust installer, uninstaller, and FHS staging packager backing `mise run install-local`, `mise run uninstall-local`, and `mise run install-destdir`.

## Crate Layering

### Layer 0 — Pure Foundations (`unsafe_code = "deny"`, zero Smithay / Vulkan / Rune)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-tokens` | Dark-first semantic token schema (`surface.*`, `border.*`, `text.*`, `type.*`, `space.*`, `motion.*`), `0–200%` parametric roundness + concentric inner-radius math, immutable `/usr/share/kylver/` defaults + sparse `~/.config/kylver/` TOML merge & atomic reload snapshot, and (planned) shared `MonitorIdentity` / `MonitorSelector` / `monitors.toml` / `wallpapers.toml` and layered `rules/*.toml` schemas. | none |
| `kylver-protocol` | `kylver_shell_v1` (v2 with `quit_session`) & `kylver_rune_surface_v1` Wayland protocol bindings (`server`/`client` features), double-buffered `#[repr(C)]` `memfd` ring layout (`PanelGlassSpec`, dirty atlas rows, instance headers), `kylverctl` IPC/D-Bus message schemas (`ShellRestart`, supervisor telemetry), and zero-dep `sd_notify`. | `kylver-tokens` |
| `kylver-core` | Pure Elm reducer `(State, Action) -> (DesiredState, Effects[])`, three-geometry window model (configured / committed / visual `WindowPose`), inverse hit-testing, critically damped spring reconciler with idle settling, workspaces/outputs/grabs, built-in Rust fallback layouts, and (planned) 4-tier monitor identity cascade, contiguous topology compactor, Model A hotplug bookmarks, and generalized 6-tier `rules/*.toml` domain matcher. | `kylver-tokens` |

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
| `kylver-compositor` | Stage B Smithay Wayland/DRM/KMS/GBM/libinput + nested `winit`/`wgpu::Surface` + headless backends (zero `GlesRenderer`/EGL in `drm.rs` and `nested.rs`; `renderer_gl` retired), `StageBSceneHost`, `zwp_linux_dmabuf_v1` + `wp_linux_drm_syncobj_manager_v1`, pruned Wayland protocol suite + `kylver_shell_v1` server (`SO_PEERCRED` external-shell authentication), `ShellSupervisor` crash-loop supervision, `--session` bootstrap (`systemd --user` / standalone fallback, XDG autostart, keyring), async-signal-safe `SIGTERM`/`SIGINT`/`SIGHUP` teardown, native `wgpu` capture + `ext-image-copy-capture-v1` / `zwlr_screencopy_v1`, `zbus` control (`org.kylver.Compositor` with `GetAppearanceSettings` & `AppearanceChanged` for `kylver-portal`), wiring `core` + `luau` + `ssd` + `gpu`. | `kylver-core`, `kylver-gpu`, `kylver-luau`, `kylver-protocol` (`server`), `kylver-ssd`, `kylver-tokens` |

### Layer 3 — Out-of-Process GPU-Free Shell Stack (`kylver-shell` only)

| Crate | Holds | Workspace Deps |
| --- | --- | --- |
| `kylver-services` | Background `tokio` + `zbus` + `inotify` service bus: SNI/DBusMenu tray, MPRIS2, NetworkManager, UPower/PowerProfiles, audio volume, Fcitx5, notifications/DND, native PolicyKit1 agent (`org.freedesktop.PolicyKit1.AuthenticationAgent`) + LUKS `udisksctl` unlock, ScreenCast picker service (`org.kylver.Shell.PortalPicker`), IANA timezone/astronomy, async HTTP/process I/O, and live compositor/token watchers. | `kylver-core`, `kylver-protocol` (`client`), `kylver-tokens` |
| `kylver-shell-core` | GPU-free Rune client host (`FontSmoothing::Off`), double-buffered `memfd` `Instance` + dirty `R8` atlas writer, `kylver_shell_v1` Wayland client + `calloop`, POSIX `ShutdownSignalWatcher` + `sd_notify`, `ShellComponent`, multi-monitor panel coordinator, `TooltipManager`, `PopupCoordinator`. | `kylver-luau`, `kylver-protocol` (`client`), `kylver-services`, `kylver-tokens` |
| `kylver-shell-ui` | Consolidated Rune shell chrome (`bar`, `launcher`, `quick_settings`, `dock`, `notifications`, `settings`, `ViewNode` → Rune renderer). | `kylver-kit`, `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-tokens` |

### Layer 4 — Thin Binaries & Workspace Tooling

| Crate | Binary | Workspace Deps |
| --- | --- | --- |
| `crates/kylver` | `kylver` | `kylver-compositor`, `kylver-core` |
| `crates/kylver-shell` | `kylver-shell` | `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui` |
| `crates/kylver-portal` | `kylver-portal` | `kylver-protocol` (`client`), `kylver-tokens` (standalone XDG Desktop Portal backend owning `pipewire`/`libspa`, `ext-image-copy-capture-v1`, restore tokens, and `org.freedesktop.impl.portal.*` interfaces) |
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
- **Deterministic Teardown:** Both `kylver` and `kylver-shell` install async-signal-safe `SIGTERM`/`SIGINT`/`SIGHUP` watchers (`calloop` self-pipe) and emit `sd_notify` `READY=1` / `STOPPING=1` over `NOTIFY_SOCKET`. Session logout (`kylver_shell_manager_v1` v2 `quit_session`) and POSIX signals cleanly reap child daemons, remove control IPC and Wayland sockets, unset published session variables, and exit with status `0`.
- **`kylverctl doctor`:** Validates installed binaries, `XDG_RUNTIME_DIR` permissions (`0700`) and session env, live compositor IPC & `ShellSupervisor` health, DRI/Vulkan/seat readiness, bundled assets & TOML syntax, and `systemd --user` / D-Bus unit consistency (`--json` and `--strict` supported).
- **Native Rust Packaging (`crates/xtask`):** Replaces shell install scripts with atomic binary installation, atomic asset directory swaps with rollback, and `# managed-by: kylver` unit protection via `mise run install-local`, `mise run uninstall-local`, and `mise run install-destdir -- --destdir <DIR> --prefix <PATH>`.

## Layering Invariants

1. **Pure core stays pure:** `kylver-tokens`, `kylver-protocol`, `kylver-core`, and `kylver-luau` never depend on Smithay, Vulkan/`wgpu`, or Rune.
2. **Process isolation in Cargo too:** `kylver-shell`, `kylver-settings`, `kylver-portal`, and `kylverctl` never depend on `kylver-gpu`, `kylver-ssd`, or `kylver-compositor`. `kylver-shell` and `kylver-settings` stay GPU-free at runtime (`FontSmoothing::Off`, zero Vulkan/`wgpu` initialization).
3. **Strict PipeWire quarantine (`deny.toml`):** `pipewire` (`wrappers = ["kylver-portal"]`) and `libspa` (`wrappers = ["kylver-portal", "pipewire"]`) are strictly quarantined to `crates/kylver-portal` in `deny.toml` alongside hard bans on `gtk4` and `gdk4`. Neither `kylver`, `kylver-shell`, `kylver-settings`, nor `kylverctl` links PipeWire, preventing ScreenCast consumers from ever stalling the compositor's DRM render loop or inflating shell memory.
4. **`kylverctl` stays tiny:** `kylverctl` depends only on `kylver-protocol`, `kylver-tokens`, and lightweight CLI/serialization crates—never `tokio`, `zbus`, Rune, Smithay, `mlua`, PipeWire, or GPU crates (even with `doctor`).
5. **Quarantined `unsafe` & zero GLES/EGL:** Workspace lints set `unsafe_code = "deny"` and `multiple_unsafe_ops_per_block = "deny"`. All `unsafe` blocks are strictly quarantined to targeted FFI/buffer boundaries via `#[expect(unsafe_code, reason = "...")]` with mandatory `// SAFETY:` comments: GPU/Vulkan/DMA-BUF/explicit-sync/`wgpu-hal` inside `kylver-gpu`, two minimal `wl_shm` raw-pointer helpers (`with_wl_shm_buffer_bytes` in `backend/scene.rs` and `write_rgba_to_shm_argb8888` in `capture.rs` required by Smithay 0.7's raw-pointer `with_buffer_contents` / `with_buffer_contents_mut` API) plus the async-signal-safe `CommandExt::pre_exec` `RLIMIT_NOFILE` restoration helper (`restore_nofile_rlimit_on_command` in `rlimit.rs`) in `kylver-compositor` (both `backend/drm.rs` and `backend/nested.rs` remain 100% safe Rust with zero `GlesRenderer`/EGL), PipeWire/`libspa` C-FFI buffer/metadata pointers inside `crates/kylver-portal/src/pw_stream.rs`, and PAM C-FFI bindings inside `crates/kylver-services/src/pam.rs`.
6. **Self-contained Rune pin:** `anomalyco/rune` and `rune-kit` are pinned to a single git rev in the root `Cargo.toml` alongside their required `[patch.crates-io]` entries (`wgpu`, `wgpu-hal`, `naga`). `kylver-kit` is self-contained (no sibling repo path dependencies).

## Non-Crate Directories

- `protocols/` — `kylver-shell-v1.xml` and `kylver-rune-surface-v1.xml` Wayland extension specifications
- `extensions/` — Bundled `--!strict` `.luau` shell extensions (including `kylver.polkit` and `kylver.portal-picker`)
- `layouts/` — Bundled `--!strict` `.luau` compositor layouts
- `decorations/` — Bundled `--!strict` `.luau` window decoration packs
- `workflows/` — Bundled `--!strict` `.luau` keybind & workflow scripts
- `rules/` — Bundled `/usr/share/kylver/rules/*.toml` default window rules (floating portal dialogs, screenshot annotators)
- `types/` — `kylver-shell.d.luau`, `kylver-layout.d.luau`, `kylver-decoration.d.luau`, and `kylver-workflow.d.luau` type definitions
- `data/` — Immutable `/usr/share/kylver/` defaults (TOML themes/tokens, `kylver.portal`, `kylver-portals.conf`, D-Bus activation templates including `org.freedesktop.impl.portal.desktop.kylver.service`, desktop entries)
- `systemd/` — `kylver.service`, `kylver-shell.service`, `xdg-desktop-portal-kylver.service`, `kylver-session.target`
- `packaging/` — Distro packaging recipes (e.g. `packaging/arch/PKGBUILD`)
