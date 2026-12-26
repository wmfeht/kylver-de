# Out-of-Process Shell, Settings App & Protocols

Kylver separates desktop UI from the compositor for crash isolation and minimal memory footprint while still rendering everything in the compositor's single Vulkan/`wgpu` pass. Both `kylver-shell` and `kylver-settings` stay **100% GPU-free** (`FontSmoothing::Off`, `0 MiB` client VRAM), communicating with `kylver` over custom Wayland protocols backed by double-buffered Linux `memfd` shared memory.

## 1. Process Boundary & `memfd` Streaming Bridge

```mermaid
flowchart LR
    subgraph Shell["kylver-shell (GPU-free)"]
        Svc["kylver-services\n(tokio + zbus + inotify)"] --> UI["kylver-shell-ui + Luau ViewNode\n(Rune Runtime, FontSmoothing::Off)"]
        UI --> Ring1["ShmRingWriter\n(memfd: Instance[] + dirty R8 atlas)"]
    end

    subgraph Settings["kylver-settings (GPU-free)"]
        SetUI["15-Page Control Center\n(CpuPanelRuntime)"] --> Ring2["ShmRingWriter\n(memfd: Instance[] + dirty R8 atlas)"]
    end

    SetUI <-->|"settings IPC bridge\n(zero duplicate daemons)"| Svc
    Ring1 -->|"kylver_shell_v1 (v7, privileged)"| Comp["kylver Compositor\n(MemfdPanelHost -> single-pass wgpu)"]
    Ring2 -->|"kylver_rune_surface_v1 (v2, unprivileged)"| Comp
```

- **Zero-GPU client runtime (`kylver-shell-core::panel_runtime`):** Runs Taffy layout, Parley text shaping, `rune-kit` components, and `rune-motion` springs entirely on the CPU (`FontSmoothing::Off`), keeping glyph rasterization in `rt.text.atlas.data`.
- **Double-buffered `memfd` ring (`kylver-protocol::shm_ring`):** Each surface writes raw 128-byte `rune::render::Instance` slices, incremental dirty `R8` glyph atlas rows, and optional `PanelGlassSpec` frosted-glass blur descriptors into a double-buffered `#[repr(C)]` `memfd` shared with `kylver-gpu::panel_host::MemfdPanelHost`.
- **Atlas growth resync:** When Rune's GPU atlas grows in powers of two (`256 → 512 → 1024 → 2048`), the host tracks `gpu_atlas_height` and `max_seen_row` to re-upload `0..max_seen_row` cleanly without desyncing client shelves.

## 2. Custom Wayland Protocols & Trust Model (`protocols/`, `kylver-protocol`)

### Privileged Shell Protocol: `kylver_shell_v1` (v7)
Replaces `wlr-layer-shell` for Kylver's own desktop shell (`kylver_shell_manager_v1` + `kylver_shell_panel_v1`):
- **Authentication:** Untrusted Wayland clients never see this global. In `CompositorOwned` mode, `kylver` spawns `kylver-shell` over a pre-authenticated `UnixStream::pair()` (`WAYLAND_SOCKET`). In `ExternalSystemd` mode, `kylver` verifies incoming connections via `SO_PEERCRED` (same UID + canonical `/proc/<pid>/exe` match against `--shell-bin`).
- **Capabilities (v1–v7):**
  - Panel registration, output/edge anchoring, layer ordering, blur regions (`set_blur_rect`), `memfd` frame submission, pointer/keyboard/scroll focus, and compositor state snapshots.
  - Session & hardware actions: `quit_session` (v2), `set_night_light` (v3), `set_dpms` / `request_lock` + `dpms_changed` / `lock_state_changed` (v4), keyboard layout switching (v5).
  - Overview & stash integration (v6): `sync_app_catalog_fd`, `sync_activity_snapshot` (PipeWire `pipewire.sec.pid`, MPRIS/SNI tray PIDs), and `launch_desktop_app`.
  - Live HDR control (v7): per-window and per-output HDR requests, `hdr_popover_command`, `hdr_state_snapshot(_fd)`, `hdr_revert_pending`, and A/B compare toggles.

### Unprivileged App Protocol: `kylver_rune_surface_v1` (v2)
Allows unprivileged `xdg_toplevel` applications (such as `kylver-settings`) to stream GPU-free Rune `memfd` frames onto their own window surface (`set_render_scale` added in v2) without exposing `kylver_shell_manager_v1`. The compositor renders these surfaces alongside regular client windows with full `WindowPose` transforms, SDF corner clipping, and in-compositor SSD.

## 3. Background Service Bus (`kylver-services`)

`kylver-services` runs a reactive `tokio` + `zbus` + `inotify` hub (`ServiceHub`) inside `kylver-shell` (never linked into `kylver` or `kylverctl`) and projects immutable `ShellSnapshot` state to UI chrome and Luau extensions:

| Domain | Modules & Backing Mechanism |
| --- | --- |
| **Desktop & Tray** | `tray` (StatusNotifierItem + DBusMenu), `notifications` (`org.freedesktop.Notifications` daemon + DND + muted apps), `clipboard_history`, `fcitx5` |
| **Hardware & Media** | `pipewire` (WirePlumber sinks/sources, 150% over-boost, per-app streams, live mic peak, `pipewire.sec.pid`), `media` (MPRIS2 + seek/art), `network` (NetworkManager Wi-Fi/Ethernet/VPN), `bluetooth` (BlueZ), `power` (UPower + power-profiles-daemon + charge limit), `monitor` (sysfs backlight + DDC/CI) |
| **Security & Portals** | `pam` (native `libpam` lock authentication), `polkit` (`org.freedesktop.PolicyKit1.AuthenticationAgent` + `zeroize`), `portal_picker` (`org.kylver.Shell.PortalPicker` modal bridge) |
| **Launcher & Search** | `launcher` pluggable `SearchProvider` registry: `.desktop` apps, open windows, `recently-used.xbel`, `pins.toml`, built-in menu tree, pure-Rust expression calculator, and `>` `$PATH` command runner with MRU history |
| **Config, Sync & Utilities** | `compositor` (snapshot/IPC client), `theme` & `config` (`shell.toml` hot-reload), `autostart` (XDG `.desktop` + shadow overrides), `editor` (copy-on-edit launcher), `sync` (`kylver-sync` executor & SHA-256 ledger), `clock`/`tz`, `icon_lookup`, `thumbnails`, bounded `io_host` |

## 4. Shared UI Kit & Shell Chrome (`kylver-kit`, `kylver-shell-core`, `kylver-shell-ui`)

- **`kylver-kit`:** Maps `kylver-tokens::SemanticTokens` into `KylverLook` (linear-light `rune::Color`, concentric roundness, transparency/blur/dimming, typography) plus a self-contained Lucide SVG icon catalog (`icons.rs`), WCAG-contrast-checked `panel_ui` controls, hover-expanding thin scrollbars, and dynamic system Nerd Font discovery (`fonts.rs`).
- **`kylver-shell-core`:** Owns the `calloop` Wayland client loop, multi-monitor panel coordination, display notch/cutout handling (`cutout.rs`), hardware key dispatch (`hardware_dispatch.rs`), idle daemon integration, `session_lock` client, `TooltipManager`, `PopupCoordinator`, and Luau extension host (`luau_host/`).
- **`kylver-shell-ui`:** Consolidates built-in Rune surfaces—5-zone status bar (`bar/`), Start Menu launcher (`start_menu/`), quick settings, dock, notifications/OSD (`notifications_overlay/`), capture overlay & HUD, HDR quick popover (`hdr_popover/`), lock screen (`lock_screen.rs`), and the declarative Luau `ViewNode` renderer (`luau_renderer/`, `luau_bar/`, `luau_panel/`, `luau_modal/`).
- **Headless UI harness (`kylver-shell-harness`):** Drives `kylver-shell-ui` offline with deterministic fixtures (`mise run harness`, `mise run test-harness`), isolated from the live desktop session unless `--live` is passed.

### Kylver icon: Panes

<img src="../branding/kylver-panes.svg" alt="Panes: a tall left pane and three triangular panes form a K" width="96" height="96">

[Panes](../branding/kylver-panes.svg) is the selected design for `IconName::KylverLogo`. The gaps between four tiled panes trace a K. Preserve the 24 × 24 view box, the rounded left corners and the transparent gaps. Render the panes as a single `currentColor` fill without a stroke so the shell can tint the icon at any size, including 15 px in the launcher footer.

## 5. Standalone Settings App (`kylver-settings`)

`kylver-settings` is a standalone, GPU-free 15-page Control Center running over `kylver_rune_surface_v1`:

- **Single-instance activation (`instance.rs`):** A local Unix socket lets repeated launches (`kylver-settings --page <id>`, `Mod+,`, or Start Menu shortcuts) focus and deep-link the running window instead of spawning duplicates.
- **Zero-duplicate-daemon IPC (`host/`):** Live hardware and daemon controls (PipeWire, NetworkManager, BlueZ, UPower, power-profiles-daemon, external DDC/CI brightness, notifications, idle monitor) route through `kylver-shell`'s `"settings"` `ServiceHub` IPC bridge and `kylver`'s compositor control socket. Local TOML stores, internal sysfs backlight, and `$XDG_CONFIG_HOME/autostart/*.desktop` are read/written directly by `LiveSettingsHost`. All UI tests run offline against `InMemorySettingsHost`.
- **Reactive updates & adaptive polling (`watcher.rs`, `wayland_app.rs`):** A 120 ms debounced `notify` `ConfigWatcher` reloads external file changes into `calloop`. Adaptive polling stops completely on static or unfocused pages, waking only when needed (100 ms on focused Audio for live mic metering; 1 s during active Bluetooth scan or a 15-second `DisplayRevertPending` safety countdown even if unfocused; 1.5 s on focused Network, Power & Lock, or Displays).
- **Information architecture (4 groups, 15 pages):**
  - *Personalization:* Appearance (themes, wallpapers, decorations, fonts, roundness, glass, effects), Bar (edge, floating margins, 5-zone layout), Launcher, Notifications.
  - *Workspace:* Keybinds (declarative `keybinds.toml` chord capture, conflict checks, lockscreen policy), Extensions & Scripts (extension scalar `settings_schema` forms + external theme sync management).
  - *Devices & Connectivity:* Displays & Color (arrangement canvas, HDR/color settings, Night Light, backlight/DDC, mandatory 15-second revert safety banner), Input, Audio (sinks/sources, 150% over-boost, per-app mixer, mic meter), Network (Wi-Fi/VPN), Bluetooth, Power & Lock (profiles, charge limit, 4-stage idle pipeline, lock appearance).
  - *System:* Startup Apps (XDG autostart + non-destructive system overrides), System & Integrations (preferred editor, IPC/portal/session diagnostics), About & Diagnostics.
- **Programmatic `.luau` boundary:** GUI forms handle declarative TOML and scalar `settings_schema` values; programmatic `.luau` scripts (layouts, decorations, custom `keybinds.luau`, extension/sync source) open in the user's preferred editor with safe copy-on-edit from `/usr/share/kylver/` into `~/.config/kylver/`.
