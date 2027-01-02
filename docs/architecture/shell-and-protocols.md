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
Serves Kylver's own out-of-process desktop shell (`kylver_shell_manager_v1` + `kylver_shell_panel_v1`) and coexists with third-party `zwlr_layer_shell_v1` clients:
- **Authentication:** Untrusted Wayland clients never see this global (`can_view_trusted_shell`). In `CompositorOwned` mode, `kylver` spawns `kylver-shell` over a pre-authenticated `UnixStream::pair()` (`WAYLAND_SOCKET`, `is_trusted_shell = true`). In `ExternalSystemd` mode, `kylver` verifies incoming connections via `SO_PEERCRED` (same UID + canonical `/proc/<pid>/exe` match against `--shell-bin`). When `ShellOwnershipMode::Disabled`, no client receives `is_trusted_shell = true`.
- **Capabilities (v1–v7):**
  - Panel registration, output/edge anchoring, layer ordering, blur regions (`set_blur_rect`), `memfd` frame submission, pointer/keyboard/scroll focus, and compositor state snapshots.
  - Session & hardware actions: `quit_session` (v2), `set_night_light` (v3), `set_dpms` / `request_lock` + `dpms_changed` / `lock_state_changed` (v4), keyboard layout switching (v5).
  - Overview & stash integration (v6): `sync_app_catalog_fd`, `sync_activity_snapshot` (PipeWire `pipewire.sec.pid`, MPRIS/SNI tray PIDs), and `launch_desktop_app`.
  - Live HDR control (v7): per-window and per-output HDR requests, `hdr_popover_command`, `hdr_state_snapshot(_fd)`, `hdr_revert_pending`, and A/B compare toggles.

### Layout runtimes

The optional top-level `runtime = "dock"` in a layout manifest requests the bundled `kylver-dock` service. Omit the key for a layout with no runtime. Only layouts can request a runtime, and the manifest parser rejects executable paths and unknown service names. A missing dock executable leaves the layout usable.

When the shell is connected, the compositor starts one dock process for all independent outputs whose active layout requests it. It stops the process when the last dependency goes away or the shell disconnects. The dock connects over a compositor-created Wayland socket. Its manager receives snapshots, theme changes and GPU reset events separately from the main shell manager. It never participates in shell command or session lock arbitration.

Each requesting output gets a top-layer `dock:<connector>` panel. The dock uses `CpuPanelRuntime` and the shell memfd ring, including atlas resynchronization, frame acknowledgements and output scaling. Running applications and minimized windows are scoped by output and workspace. The dock seeds its pins from launcher apps, then saves edits to `dock-pins.toml` beside `pins.toml`. Launcher folders and pins stay intact.

In **Settings → Appearance**, enable **Apply decorations to shell surfaces** to choose the **Dock window style**. The shelf and its menu default to **At rest**, using the resting border, shadow, glow and unfocused transparency multiplier. Select **Focused** (`effects.dock_use_at_rest = false`) for the active window style. Theme transparency applies in either style and with decorations disabled. Hover labels use the theme’s tooltip typography and colors without window decorations.

### Third-Party Shell Protocol: `zwlr_layer_shell_v1` (v1–v5)
Advertised to unsandboxed clients alongside `kylver_shell_v1` regardless of `ShellOwnershipMode`, enabling bars (`waybar`, `quickshell`, `eww`), launchers (`fuzzel`, `rofi-wayland`, `walker`), notification daemons (`mako`, `dunst`, `swaync`), wallpaper daemons (`swaybg`, `swww`/`awww`, `mpvpaper`), region selectors (`slurp`), and logout menus (`wlogout`):
- **Direct v5 dispatch (`kylver-compositor::layer_shell`):** Implements `GlobalDispatch<ZwlrLayerShellV1>`, `Dispatch<ZwlrLayerShellV1>`, and `Dispatch<ZwlrLayerSurfaceV1>` directly on `KylverState` via `smithay::reexports::wayland_protocols_wlr::layer_shell::v1::server` (rather than Smithay's v4-only `WlrLayerShellState`, which drops `set_exclusive_edge`). Supports `get_layer_surface`, `destroy`, `set_layer` (posting `InvalidLayer` on the retained `Weak<ZwlrLayerShellV1>` manager), `keyboard_interactivity::on_demand` (v4+, rejecting `< v4`), and v5 `set_exclusive_edge` (validated on `wl_surface.commit` with `InvalidExclusiveEdge` so `set_exclusive_edge` may precede `set_anchor`). Missing, disabled, or mirrored outputs initialize an `Inert` resource and send `closed()` immediately; teardown runs identically from both `zwlr_layer_surface_v1.destroy` and `CompositorHandler::destroyed`.
- **Security gating:** Filtered with `can_view_privileged_desktop` (`!client_is_sandboxed(client)` in `security_context.rs`), hiding `zwlr_layer_shell_v1` from `wp_security_context_v1` sandboxed clients.
- **Pure arrangement & exclusive zones (`kylver-core::layer_shell`):** `arrange_output_layers` solves output-local geometry in pure Layer-0 Rust with `i64` intermediate arithmetic clamped back to `i32` (preventing overflow on extreme margins). Pass 1 places mapped `exclusive_zone > 0` surfaces in `Overlay → Top → Bottom → Background` creation order, shrinking `usable` along the resolved exclusive edge (v5 `exclusive_edge`, single anchored edge, or the unique edge whose opposite is unset on 3-edge anchors; ignored for 0/2/4-edge anchors without v5 `exclusive_edge`). Following wlroots/sway convention, negative margins fold via `(exclusive_zone + edge_margin).max(0)`, and `usable` is clamped to at least `min_usable_w × min_usable_h` (capped at `MIN_USABLE_CAP = 64`). Pass 2 lays out `exclusive_zone < 0` surfaces against `full_zone` and `exclusive_zone == 0` / unmapped surfaces against the final `usable` rect without reserving space before a buffer attaches. `sync_output_exclusive_insets` combines `kylver_shell_v1` base insets with arranged layer-surface insets (defaulting to zero insets when `ShellOwnershipMode::Disabled` and no panels or layers are mapped, or `default_top_inset` when enabled and unmounted).
- **Back-to-front stacking & Overview top chrome (`backend/scene/render_frame.rs`, `layer_surfaces.rs`):** Every `wlr-layer-shell` emission is suppressed when `isolating_window` (window-only capture) or `core.is_locked()`. `[overview] show_top_chrome` (default `true`, hot-reloadable) applies uniformly to `kylver_shell_v1` `Bar`/`Top` and `wlr-layer-shell` `Top` via `top_chrome_placement` (single emission either behind the Overview backdrop or above the stage). `CompositorState::effective_overview_insets` supplies all 4 output insets when `show_top_chrome = true` and zero insets when `false`, and `overview_chrome_under_point` unifies hit-testing across Overview input handlers:

  | Order (back → front) | Surface / Layer | Visible Under Fullscreen? | Visible in Overview? |
  | --- | --- | --- | --- |
  | 1 | Clear color & Kylver wallpaper | No | Yes |
  | 2 | `wlr-layer-shell` `Background` | No | Yes |
  | 3 | `kylver_shell_v1` `Background` | No | Yes |
  | 4 | `wlr-layer-shell` `Bottom` | No | Yes |
  | 5 | `kylver_shell_v1` `Bottom` | No | Yes |
  | 6 | Managed windows (or Overview backdrop + stage) | Yes | Overview stage |
  | 7 | `kylver_shell_v1` `Bar` | No | Above stage if `show_top_chrome = true`, behind backdrop if `false` |
  | 8 | Managed-window `xdg_popup`s & XWayland override-redirect | Fullscreen window's own | No |
  | 9 | `wlr-layer-shell` `Top` + `Background`/`Bottom`/`Top` `xdg_popup`s | No | Follows `show_top_chrome` |
  | 10 | `kylver_shell_v1` `Top` | No | Follows `show_top_chrome` |
  | 11 | `wlr-layer-shell` `Overlay` + `Overlay` `xdg_popup`s | Yes | Yes |
  | 12 | `kylver_shell_v1` `Overlay` | Yes | Yes |
  | 13 | IME popups, DnD icon & software cursor | Yes | Yes |

- **Popups & nested submenus (`state/wayland_xdg.rs`, `layer_shell/handlers.rs`, `state/input_hit_test.rs`):** `XdgShellHandler::new_popup` defers parentless popups (`get_parent_surface().is_none()`) until `zwlr_layer_surface_v1.get_popup` attaches `XdgPopupSurfaceData.parent`, preventing premature configure errors on non-reactive GTK/Qt menus and duplicate `PopupManager` entries. Unconstraining uses the full output rect and adds `get_popup_toplevel_coords` so bar dropdowns and nested submenus stay aligned in their immediate parent's coordinate space; `collect_layer_popups_back_to_front` reverses `PopupManager::popups_for_surface` during rendering so parents draw behind submenus while hit-testing stays child-before-parent. `XdgShellHandler::grab` rejects grabs when `core.is_locked()`, `shell.protected_visible()`, or another exclusive root owns focus (`exclusive_blocks_root`). Per protocol rules, `keyboard_interactivity` is inherited: `None` installs only a pointer grab so outside clicks dismiss menus without stealing keyboard focus from the active window.
- **Unified focus arbitration (`FocusTarget::LayerSurface`, `state/shell_panels.rs`):** `exclusive_keyboard_target()` and `sync_overlay_keyboard_focus()` arbitrate unlocked focus in order `Lock > kylver_shell_v1 Exclusive > wlr-layer-shell Overlay Exclusive > wlr-layer-shell Top Exclusive` (fullscreen-occluded `Top` excluded; `Background`/`Bottom` never eligible; ties break by `mapped_order` descending). Grabbed popups owned by the winning root are preserved (`target_owns_grabbed_popup`). Acquiring exclusive layer focus cancels Overview, runs `prepare_seat_for_exclusive_overlay` (canceling grabs/DnD/constraints and restoring a visible cursor from `CursorImageStatus::Hidden`), and reports `SceneTarget::LayerSurface { namespace }` via `blocking_modal()`. `OnDemand` surfaces acquire focus on direct pointer/touch/tablet contact and release on clicks to windows, `Background`/`Bottom` wallpapers, or empty desktop; `has_obstructing_panel_at` blocks SSD hover/clicks and `Mod+Click` window grabs underneath non-click-through layers and popups (honoring `wl_surface.input_region`). `ime/popup.rs` anchors candidate windows to layer output-local geometry, `focused_target_app_id` returns `""` for layer surfaces and layer-rooted popups, and global compositor safety keybinds always preempt layer clients.
- **Rendering, blur, damage, HDR & DRM:** Layer surfaces and their popups query `viewport.scene_output_id` (supporting mirrored outputs), snap coordinates/sizes to the physical pixel grid, and subtract `popup.geometry().loc` for CSD shadow alignment. When `has_mapped_underlay_on_output` is true (`Background` or `Bottom` mapped), tiled blurred windows switch from Tier-1 `push_tiled_wallpaper_blur_quad` to Tier-2 `push_floating_window_backdrop` so `swaybg`/`swww` are not occluded. Partial damage records `DamageElementKey::LayerSurface { layer_id, surface_hash }` and `DamageElementKey::LayerPopupSurface` at exact z-order so `expand_blur` invalidates cached panel blur over animated underlays. `compute_scene_hdr_peak_nits(_for_output)` and `collect_auxiliary_icc_digests` include visible mapped layers and popups. Shared `push_layer_surface_blockers` (called by both `backend/drm/scanout_eval.rs` and `backend/scene/scanout.rs`) never blocks Direct Scanout for `Background`/`Bottom`, always blocks for `Overlay`, and blocks for `Top`/non-overlay popups only when `!has_fullscreen`. `output_obscured_by_modal` disengages VRR for exclusive `Overlay` surfaces, `classify_output_overlay_state` classifies mapped overlays as `TransientUnpromoted`, DRM frame callbacks iterate `visit_layer_surfaces`, `wp_presentation` uses `take_layer_surfaces`, `zwp_idle_inhibitor_v1` checks `is_unlocked_surface_visible_for_idle`, and `collect_composited_sync_batch_for_output` plus `collect_inactive_workspace_explicit_sync_roots_partitioned` / `inactive_sync_commit` keep explicit- and implicit-sync layer clients deadlock-free even while occluded or locked.
- **Inspection (`kylverctl layers`):** `CompositorSnapshot.layer_surfaces` (`Vec<LayerSurfaceSummary>`) feeds `kylverctl layers` (`--json`) as well as active surface counts in `kylverctl status` and `kylverctl doctor`.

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
- **`kylver-shell-ui`:** Consolidates built-in Rune surfaces—5-zone status bar (`bar/`), Start Menu launcher (`start_menu/`), quick settings, notifications/OSD (`notifications_overlay/`), capture overlay & HUD, HDR quick popover (`hdr_popover/`), lock screen (`lock_screen.rs`), and the declarative Luau `ViewNode` renderer (`luau_renderer/`, `luau_bar/`, `luau_panel/`, `luau_modal/`).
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
- **Disabled-shell degradation:** When the compositor reports `shell_ownership_mode == "disabled"`, local-file and compositor-IPC controls keep working while `shell_disabled_banner` explains the disabled state on `AppSync`, `Bar`, `Launcher`, and `Notifications` (`Page::shows_shell_disabled_banner`) as well as shell-dependent sections of `Extensions`, `Audio`, `Network`, `Bluetooth`, `Power & Lock`, and `System`. See [Session Lifecycle, Security, Portals & Packaging](./session-and-portals.md#4-graceful-degradation-when-kylver-shell-is-disabled).
