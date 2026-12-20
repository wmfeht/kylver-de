# Design Doc: Kylver Desktop Settings App (`kylver-settings`)

- **Status:** Implemented (15-Page Grouped Control Center)
- **Reference Implementation:** `../runeshell` (`crates/startmenu-app/src/settings/`, `crates/runeshell-core/src/settings_host.rs`)
- **Target Scope:** `protocols/kylver-rune-surface-v1.xml`, `kylver-tokens`, `kylver-protocol`, `kylver-kit`, `kylver-luau`, `kylver-services`, `kylver-compositor`, `kylver-shell-core`, `kylver-shell-ui`, `kylverctl`, `crates/kylver-settings`, `data/kylver-settings.desktop`
- **Related:** [Workspace Architecture](./workspace.md), [ADR-001: Shell Boundary & In-Compositor SSD](./adr-001-shell-boundary-and-protocol.md), [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md), [Window Rules & Transparency](./window-rules-and-transparency.md)

---

## 1. Summary, Goals & Non-Goals

This document specifies **Kylver Settings** (`kylver-settings`), a standalone, **GPU-free** (`0 MiB` client GPU VRAM) native Rune UI Wayland Control Center for `kylver-de` modeled visually and functionally on `../runeshell`'s Strata-inspired left-rail Unified Shell Settings window.

### Goals

1. **Standalone GPU-Free App via the `memfd` Bridge:** Run `kylver-settings` as a normal compositor-managed `xdg_toplevel` window (`app_id = "org.kylver.Settings"`, `960 × 720` default, `760 × 520` minimum, movable, resizable, tileable, native Kylver Rune SSD, visible in `Mod+O` overview) while rendering 100% GPU-free (`0 MiB` GPU VRAM, `< 20 ms` cold start) through the unprivileged `memfd` Rune surface protocol (**`kylver_rune_surface_v1`**) backed by the compositor's `MemfdPanelHost`.
2. **Grouped Scrollable Left-Rail Control Center:** Organize all **15 settings pages** into **4 uppercase left-rail sections** (**Personalization**, **Workspace**, **Devices & Connectivity**, **System**) inside a dedicated `bounded_scroll_with_bar` rail viewport (`rail_bar`) with compact `40px` nav rows, global cross-page search with `"Match"` pills, grouped cards with `1px` row dividers, indented sub-rows, override indicators, and Strata-style native Rune controls.
3. **Exact Live Theme Fidelity:** Derive 100% of colors, surfaces, borders, typography, font scale, parametric corner roundness (`0–200%`), transparency, frosted-glass blur, unfocused window dimming, and motion directly from `kylver-de`'s active `SemanticTokens` (`crates/kylver-tokens/src/tokens.rs`) via `KylverLook` (`crates/kylver-kit/src/look.rs`), updating live without restart whenever the theme changes externally or from within Settings.
4. **Complete 15-Page Desktop & Hardware Control via Zero-Duplicate-Daemon IPC:** Configure **Appearance**, **Bar**, **Launcher**, **Notifications**, **Keybinds**, **Extensions & Scripts**, **Displays & Color**, **Input**, **Audio**, **Network**, **Bluetooth**, **Power & Lock**, **Startup Apps**, **System & Integrations**, and **About & Diagnostics**. Route live daemon telemetry and mutations (PipeWire, NetworkManager, BlueZ, UPower, power-profiles-daemon, external DDC/CI brightness, notifications, idle monitor) through the **`"settings"` IPC bridge** on `kylver-shell`'s `ServiceHub` and `kylver`'s compositor control socket — while reading/writing local TOML stores, internal sysfs backlight (`kylver_services::monitor`), and `$XDG_CONFIG_HOME/autostart/*.desktop` (`kylver_services::autostart`) directly in `LiveSettingsHost` — spawning **zero duplicate D-Bus, PipeWire, or `tokio` daemons** inside `kylver-settings`.
5. **Safe Display Configuration & Clean Programmatic `.luau` Editor Handoff:** Protect multi-monitor resolution, refresh rate, scale, rotation, and arrangement edits behind a mandatory **15-second display revert safety banner** (`DisplayRevertPending`). Keep programmatic `.luau` scripting (fancy keybind/workflow logic, tiling layout algorithms, custom decoration code, and extension source) out of scope for GUI forms, offering 1-click **"Open in Editor"** actions with safe copy-on-edit from `/usr/share/kylver/` into `~/.config/kylver/`.

### Non-Goals

- Programmatic redefinition of what keybinds do (conditional Lua handlers, layout-specific macros, chained multi-action scripts) — handled by opening `keybinds.luau` in a text editor.
- Embedded `.luau` code editing, syntax highlighting, or complex nested `ObjectList` schema builders.
- Spawning duplicate `tokio`, D-Bus, NetworkManager, BlueZ, or PipeWire daemon connections inside `kylver-settings` (`kylver-shell`'s `ServiceHub` remains the single async owner of system services).
- Shell-script (`bash`) wrappers for launching editors or reloading configuration.
- Breaking `unsafe_code = "deny"` or weakening `kylver_shell_v1`'s trusted-shell security boundary.

---

## 2. Hosting Model: Standalone App on the `memfd` Bridge

### 2.1 Why `kylver_shell_v1` Cannot Be Used Directly — And How `kylver_rune_surface_v1` Solves It

Inspecting `kylver-compositor`'s `crates/kylver-compositor/src/shell_protocol.rs` and `crates/kylver-compositor/src/backend/render.rs` shows that a standalone app **can** draw via the `memfd` Rune bridge with **zero Smithay blockers**, provided we introduce a clean separation from `kylver_shell_v1`:

1. **Security boundary (`can_view`):** `kylver_shell_manager_v1` is strictly gated to `ClientState::is_trusted_shell == true` (pre-authenticated via `UnixStream::pair()` + `WAYLAND_SOCKET`) because it exposes privileged compositor control verbs (`switch_workspace`, `close_window`, `capture_request`, `shell_reply`). General Wayland clients connecting over `WAYLAND_DISPLAY` cannot bind it and should never gain those privileges.
2. **Surface role mismatch:** `kylver_shell_panel_v1` creates fixed-layer desktop chrome (`PanelLayer::{Background..Overlay}`), never a managed `xdg_toplevel` window tracked by `kylver-core` (`WindowPose`, layouts, Rune SSD, `Mod+O` overview, Alt+Tab, workspace slide).

**Solution — Unprivileged `kylver_rune_surface_v1` Protocol (`protocols/kylver-rune-surface-v1.xml`):**
A minimal, unprivileged Wayland extension that attaches a double-buffered `memfd` Rune ring directly to **any regular `xdg_toplevel`'s `wl_surface`**, reusing 100% of `kylver-protocol::shm_ring` (`ShmRingWriter` / `ShmRingReader`) and `kylver-gpu::MemfdPanelHost`:

```xml
<protocol name="kylver_rune_surface_v1">
  <interface name="kylver_rune_surface_manager_v1" version="1">
    <request name="attach_surface">
      <arg name="id" type="new_id" interface="kylver_rune_surface_v1"/>
      <arg name="surface" type="object" interface="wl_surface"/>
    </request>
    <request name="destroy" type="destructor"/>
    <event name="gpu_reset"/>
  </interface>

  <interface name="kylver_rune_surface_v1" version="1">
    <request name="attach_ring">
      <arg name="memfd" type="fd"/>
      <arg name="byte_size" type="uint"/>
    </request>
    <request name="commit_frame">
      <arg name="slot_idx" type="uint"/>
      <arg name="frame_seq" type="uint"/>
      <arg name="instance_count" type="uint"/>
      <arg name="atlas_dirty_y_start" type="uint"/>
      <arg name="atlas_dirty_y_end" type="uint"/>
      <arg name="atlas_width" type="uint"/>
      <arg name="atlas_height" type="uint"/>
      <arg name="logical_width" type="uint"/>
      <arg name="logical_height" type="uint"/>
      <arg name="glass_blur_px" type="uint"/>
      <arg name="glass_opacity_u8" type="uint"/>
      <arg name="wants_next_frame" type="uint"/>
    </request>
    <request name="destroy" type="destructor"/>
    <event name="frame_done">
      <arg name="slot_idx" type="uint"/>
      <arg name="frame_seq" type="uint"/>
    </event>
  </interface>
</protocol>
```

### 2.2 How Compositor & Client Integration Works End-to-End

1. **Client (`kylver-settings`):**
   - Connects over standard `WAYLAND_DISPLAY` — **zero Vulkan, zero `wgpu`, zero EGL, zero `winit`** (`0 MiB` client GPU VRAM, `< 20 ms` launch, zero duplicate `tokio` / D-Bus / PipeWire daemons).
   - Creates a standard `wl_surface` + `xdg_surface` + `xdg_toplevel` (`app_id = "org.kylver.Settings"`, title `"Kylver Settings"`, requests SSD via `zxdg_decoration_manager_v1`).
   - Binds `kylver_rune_surface_manager_v1` and calls `attach_surface(wl_surface)` → receives `kylver_rune_surface_v1`.
   - Runs a `calloop` + `wayland-client` event loop using `CpuPanelRuntime<SettingsState>` (`crates/kylver-shell-core/src/panel_runtime.rs`: `FontSmoothing::Off`, `ShmRingWriter`, incremental `R8` glyph atlas), handling standard `wl_seat` pointer/keyboard/scroll, `wl_data_device` clipboard, `zwp_text_input_v3` IME, `wp_fractional_scale_v1`, and `xdg_toplevel::configure(w, h, states)` (tracking `Activated` state for live unfocused transparency).
   - **Adaptive dynamic `calloop` polling (`adaptive_poll_interval`):** Suspends all hardware polling (`None`, `0%` idle CPU) on static pages or unfocused windows, while automatically adapting cadence on live telemetry pages: `100 ms` (`10 Hz`) on focused `Audio` for the live microphone peak meter; `1 s` on active `Bluetooth` discovery or whenever the **15-second display revert safety countdown** (`DisplayRevertPending`) is active (even while unfocused so auto-revert always fires cleanly at `0 s`); and `1500 ms` on focused `Network`, `Power & Lock`, and `Displays & Color`.
   - On each frame, writes 128-byte `rune::render::Instance` records + dirty `R8` glyph atlas rows into the `memfd` ring, calls `kylver_rune_surface_v1.commit_frame(...)`, updates `xdg_surface::set_window_geometry(0, 0, w, h)`, and calls `wl_surface::commit()`.
2. **Compositor (`kylver-compositor`):**
   - `new_toplevel` tracks the window identically to any Wayland app (`WindowId`, `WindowPose`, tiling/floating, Rune SSD, `Mod+O` overview, Alt+Tab, workspace slide).
   - On `wl_surface::commit`, `resolve_committed_surface_size` in `crates/kylver-compositor/src/state.rs` honors `xdg_surface::set_window_geometry` without requiring a `wl_buffer` (and falls back cleanly to `(logical_width, logical_height)` from `commit_frame`).
   - During GPU sync, `MemfdPanelHost` renders the attached `kylver_rune_surface_v1` ring (keyed by an internal `PanelId`) into a zero-copy `DmaBuf` or `Offscreen` `GlesTexture` — reusing 100% of the existing `kylver-gpu` pipeline.
   - In `crates/kylver-compositor/src/backend/render.rs` step `5b`, if `win_id`'s `wl_surface` has a `kylver_rune_surface_v1` backing, the compositor submits that `GlesTexture` through the **exact same** `WindowPose` transform, `client_radii` SDF rounded-corner shader, `pose.opacity`, `clip_rect`, and Rune SSD overlay pass as regular client buffers (and honors `PanelGlassSpec` when translucent).
   - Pointer hit-testing uses `WindowPose.rect` (`kylver-core` inverse hit-test), so hover, drag, wheel, resize, and keyboard focus work identically to any normal Wayland window.
3. **Important Scope Caveat:**
   - Because `kylver_rune_surface_v1` is a Kylver compositor extension, `kylver-settings` requires running under `kylver` (including nested `mise run dev` and headless integration tests). Launching it on a non-Kylver compositor exits cleanly with an actionable error message (`"kylver-settings requires the kylver compositor (kylver_rune_surface_v1)"`).
   - **Bonus:** Any future first-party Kylver desktop app gets this exact same GPU-free `memfd` `xdg_toplevel` runtime for free.

### 2.3 System Architecture & Live Sync Flow

```mermaid
flowchart LR
    subgraph App["kylver-settings (Standalone GPU-Free Wayland xdg_toplevel App · 0 MiB VRAM)"]
        UI["SettingsState + 15 Pages\n(4 Nav Groups · KylverLook + Controls)"]
        RT["CpuPanelRuntime\n(FontSmoothing::Off + ShmRingWriter)"]
        Host["LiveSettingsHost\n(impl KylverSettingsHost)"]
        Watch["ConfigWatcher (notify)\n(theme, shell, keybinds, pins, input,\nmonitors, night_light, autostart/*.desktop)"]
        Poll["Adaptive calloop Poller\n(100ms Audio / 1s BT+Revert / 1.5s Net+Power+Disp / 0% Idle)"]
        Single["Single-Instance Socket\n($XDG_RUNTIME_DIR/kylver-settings.sock)"]
        UI <--> Host
        UI --> RT
        Watch --> UI
        Poll --> UI
        Single --> UI
    end

    subgraph Disk["User Config (~/.config/kylver/, ~/.local/state/kylver/ & ~/.config/autostart/)"]
        ThemeToml["theme.toml + themes/*.toml\n+ ~/.local/state/kylver/wallpapers.toml"]
        ShellToml["shell.toml"]
        KeysToml["keybinds.toml · layouts.toml"]
        PinsToml["pins.toml"]
        RulesDir["rules/*.toml"]
        HardwareToml["input.toml · monitors.toml · night_light.toml"]
        AutostartDir["$XDG_CONFIG_HOME/autostart/*.desktop"]
        LuauFiles["workflows/ · layouts/\ndecorations/ · extensions/"]
    end

    subgraph Comp["kylver Compositor"]
        RuneProto["kylver_rune_surface_v1\n(MemfdPanelHost -> WindowPose + SSD)"]
        CompIPC["Unix Control Socket\n(kylver.sock)"]
        CompTheme["ThemeWatcher + SSD + Portal"]
        CompHW["OutputManager · NightLight · InputConfig"]
        CompWF["WorkflowEngine\n(keybinds.luau + keybinds.toml)"]
    end

    subgraph Shell["kylver-shell (GPU-Free Daemon · Single Service Owner)"]
        SvcHub["ServiceHub ('settings' IPC Bridge)\n(PipeWire, NetworkManager, BlueZ, UPower,\nPowerProfiles, DDC Brightness, Notif, Idle)"]
        ExtMgr["ExtensionManager\n(Luau Extensions)"]
    end

    Editor["User Text Editor\n($VISUAL / $EDITOR / xdg-open)"]

    RT -- "memfd ring + commit_frame\n(over WAYLAND_DISPLAY)" --> RuneProto
    Host -- "Atomic TOML writes" --> ThemeToml
    Host -- "Atomic TOML writes" --> ShellToml
    Host -- "Atomic TOML writes" --> KeysToml
    Host -- "Atomic TOML writes" --> PinsToml
    Host -- "Atomic TOML writes" --> HardwareToml
    Host -- "Atomic .desktop writes\n(kylver_services::autostart)" --> AutostartDir
    Host -- "ControlRequest JSON-line" --> CompIPC
    Host -- "Copy-on-edit + detached spawn" --> Editor
    Editor -- "Save triggers inotify" --> LuauFiles

    ThemeToml -- "inotify" --> CompTheme
    ThemeToml -- "inotify" --> Watch
    ShellToml -- "inotify" --> SvcHub
    ShellToml -- "inotify" --> Watch
    KeysToml -- "inotify" --> CompWF
    KeysToml -- "inotify" --> Watch
    HardwareToml -- "inotify" --> CompHW
    HardwareToml -- "inotify" --> Watch
    AutostartDir -- "inotify" --> Watch
    CompIPC -- "kylver_shell_v1\n(shell_command target='settings')" --> Shell
    LuauFiles -- "inotify" --> ExtMgr
    LuauFiles -- "inotify" --> CompWF
```

### 2.4 Single-Instance & Entry Points

All launch vectors converge on a single `org.kylver.Settings` window:

- **Single-instance coordination:** On startup, `kylver-settings [page]` checks `$XDG_RUNTIME_DIR/kylver-settings.sock`. If active, it sends `{"op": "focus", "page": "<slug>"}` and exits `0`; the running instance refreshes snapshots, switches pages, and requests compositor focus via `ControlRequest::WindowFocus` (or `kylver` focuses the `org.kylver.Settings` window directly).
- **Entry points:**
  - CLI: `kylver-settings [appearance|bar|launcher|notifications|keybinds|extensions|displays|input|audio|network|bluetooth|power-lock|startup|system|about]` (plus friendly aliases like `monitors`, `wifi`, `bt`, `sound`, `power`, `autostart`, `keyboard`)
  - Control CLI: `kylverctl settings [page]` (`ControlRequest::Settings { page }`)
  - Start Menu: `Ctrl+,`, `"Settings"` root entry, and `data/kylver-settings.desktop` (expanded `Keywords=` covers every desktop & hardware domain)
  - Shell extensions: `shell.ui.open_settings(page?)` (invoked by bar widgets such as `kylver.notifications`, `kylver.audio`, `kylver.network`, `kylver.bluetooth`, `kylver.power`, `kylver.monitor`)
  - Keybind: default `Mod+Comma` bound to `kylver.action.open_settings()` in `workflows/keybinds/keybinds.luau` (rebindable via `keybinds.toml`)

---

## 3. Visual Design & Exact Theme Parity Specification

### 3.1 Window Shell & Structural Layout

Matches RuneShell's `crates/startmenu-app/src/settings/mod.rs` spacing, radii, and card hierarchy, upgraded with a **scrollable grouped left rail** (`rail_bar` via `bounded_scroll_with_bar`) so all 15 pages stay reachable down to compact `760 × 520` windows:

```text
┌─────────────────────────┬──────────────────────────────────────────────────────┐
│  250px Scrollable Rail  │  Top Header Bar (pl:24 pr:12 py:12, 1px bottom)      │
│  fill: surface.raised   │  [Active Page Title (700)]               [× 28×28]   │
│  right: 1px border      ├──────────────────────────────────────────────────────┤
│                         │  Scrollable Page Body (px:32 pt:24 pb:40)            │
│  KYLVER SETTINGS        │  [Optional Status / Error / 15s Display Revert Bar]  │
│  ┌───────────────────┐  │                                                      │
│  │ 🔍 Search all...  │  │  SECTION HEADING (11pt, 700, tracking 1.5, muted)    │
│  └───────────────────┘  │  ┌────────────────────────────────────────────────┐  │
│  PERSONALIZATION     ┃  │  │ Row Title (600) [•]           [Control Widget] │  │
│  [🎨 Appearance     ]┃  │  │ Secondary muted description wrapping cleanly   │  │
│  [🖥  Bar            ]┃  │  ├────────────────────────────────────────────────┤  │
│  [⊞  Launcher       ]┃  │  │   ↳ Indented Sub-Row          [Slider + 72px]  │  │
│  [🔔 Notifications  ]┃  │  │     Dependent sub-setting description          │  │
│  WORKSPACE           ┃  │  └────────────────────────────────────────────────┘  │
│  [⌨  Keybinds       ]┃  │                                                   ┃  │
│  [🧩 Extensions     ]┃  │                                    4→8px ScrollBar ┃  │
│  DEVICES & CONNECT…  ┃  │                                                      │
│  [🖥  Displays …     ]┃  │                                                      │
│  [⌨  Input · 🔊 Audio]┃  │                                                      │
│  [📶 Net · ᛒ BT     ]┃  │                                                      │
│  SYSTEM (Power/Start)┃  │                                                      │
└─────────────────────────┴──────────────────────────────────────────────────────┘
```

| Layout Element | Exact Dimension / Metric | Notes |
| :--- | :--- | :--- |
| Default Window Size | `960 × 720` logical px | Resizable; minimum `760 × 520` (verified in headless layout tests) |
| Left Rail Width | `250px` fixed | `pt(space.xl)`, `gap(space.lg)`, right `1px panel_border`; houses dedicated `bounded_scroll_with_bar` (`rail_bar`) |
| Rail Header | `"KYLVER SETTINGS"` | `section_heading_font`, `px(space.lg + 10.0)` |
| Rail Search Input | Full rail width (`px(space.lg)`) | Placeholder `"Search all settings"`; live cross-page filter across all 15 pages |
| Rail Group Heading | `10pt`, `weight: 700`, `tracking: 1.4`, `pt: 12`, `pb: 4`, `px: 11` | Four uppercase sections: `PERSONALIZATION`, `WORKSPACE`, `DEVICES & CONNECTIVITY`, `SYSTEM`; dims to `0.45` opacity when no child page matches search |
| Nav Button | `min_h: 40px`, `px: 11`, `py: 5`, `gap: 10`, `radius: round(8.0)` | `17px` Lucide icon + title (`600`) + subtitle (`small`); active fill `alpha(accent, 0.14)`, hover `alpha(accent, 0.18)`; during search: `"Match"` accent badge pill on matching pages, `0.45` opacity on non-matching pages |
| Main Topbar | `pl: 24`, `pr: 12`, `py: 12`, bottom `1px panel_border` | `page_title_font` (`weight: 700`) + `28×28` close button (`IconName::Close`, `18px`) |
| Page Body | `px: 32`, `pt: 24`, `pb: 40` | Keyed per-page container (`settings-page-body-<slug>`) inside bounded vertical scroll + `kylver-kit::ScrollBar` (`edge: 2.0`, `ends: 4.0`, `4px` rest → `scrollbar_hover_width` hover) |
| Section Heading | `px: 4`, `pt: 0` (first) / `24` (subsequent), `pb: 10` | Uppercase, `weight: 700`, `tracking: 1.5`, `text_muted` |
| Group Card | `radius: round(10.0)`, `1px panel_border` | Rows separated by `1px` top border dividers |
| Option Row | `pl: 18` (`28` indented), `pr: 18`, `py: 15`, `gap: space.xl` | Indented rows prefix title with `12px` `CornerDownRight` icon (`alpha(icon_accent, 0.65)`); overridden rows display a `6×6` accent dot (`radius: 3.0`); disabled rows render at `0.45` opacity |

### 3.2 Exact `SemanticTokens` → `KylverLook` Theme Mapping

`kylver-settings` uses `KylverLook::from_tokens_with_focus(&tokens, state.window_active)` (`crates/kylver-kit/src/look.rs`) as its sole styling source — zero hardcoded colors, zero separate palette files:

| UI Surface / Role | `KylverLook` / `SemanticTokens` Source | Transparency & Focus Behavior |
| :--- | :--- | :--- |
| Root / Main Column Canvas | `look.kit.c.bg_base` (`surface.base`) | Applies `transparency.surface_opacity` & `unfocused_multiplier`; emits `PanelGlassSpec` (`blur_px`, `opacity_u8`) on `commit_frame` so compositor blurs behind the window when `frosted_glass` is true |
| Left Navigation Rail | `look.kit.c.layer_01` (`surface.raised`) | Follows `raised_opacity` automatically |
| Group Card Fill | `card_surface(look)`: translucent blend of `surface.base` & `surface.raised` when transparent (`raised_opacity * 0.65` clamped `[0.35, 0.88]`); crisp `surface.raised` when opaque | Matches bar/launcher/notification elevation ladder without washing out dark themes |
| Control Fill (Unselected / Inputs / Chips) | `look.fill.muted` (`surface.elevated`) | Crisp contrast over `surface.raised` cards |
| Popovers & Dropdown Menus | `surface.overlay` (`look.transparency.overlay_color`) + `frosted_border` + `backdrop_blur` | Identical to `kylver-shell` popovers |
| Structural Borders & Row Dividers | `panel_border(look)`: `alpha(border.subtle, 0.55)` / `control_border(look)`: `alpha(border.base, 0.90)` | Exact hairline match with Start Menu & notifications |
| Focus Rings & Active Accent | `look.border_accent`, `look.accent`, `look.text_accent`, `look.kit.c.icon_accent` | Matches compositor SSD active border & bar active workspace indicator |
| Typography & Scaling | `look.families` (`typography.sans`, `typography.mono` + Nerd Font fallback via `ShellFonts::families_for_look`), scaled by `look.font_scale()` (`base_size / 12.0`) | Live-applied via `Tx::set_font_families` whenever `theme.toml` changes |
| Corner Roundness | `look.round(base)` and `look.concentric_round(outer, pad)` using `SemanticTokens.roundness` (`0.0..=2.0`) | `0%` produces crisp square switches, cards, pills, and buttons matching compositor SDF clipping |
| Motion & Reduced Motion | `look.animations` (`motion.animations_enabled`) & `look.kit.motion` | Disabling animations immediately disables spring transitions |

### 3.3 Native Control Catalog

Ported from RuneShell's `controls.rs` and `font_picker.rs` onto `KylverLook` and extended with native hardware-domain widgets (all maintaining WCAG `>= 3.0:1` contrast via `readable_accent_ink`):

- **Switch (`switch_control`):** `46 × 24` track, `20 × 20` thumb (`2px` inset), spring motion, `radius = look.round(24.0).min(12.0)`.
- **Segmented Toggles (`segmented_toggles`):** Rounded rail (`fill.muted`, `1px control_border`) with active segment tinted `alpha(accent, 0.18)` and `border_accent` outline.
- **Slider + Numeric Field (`slider_field_el`):** `176px` slider with snap points (`0.0`, `1.0×`) paired with a `72px` direct-edit `NumberFieldState` box with unit suffix (`%`, `px`, `×`, `K`) and blur-commit.
- **Numeric Stepper (`number_field_el` / `keyed_number_stepper`):** Numeric box with `-` / `+` buttons, wheel stepping, min/max clamping, and unit suffix.
- **Choice Menu (`choice_menu`):** Anchored `rune_kit::popover` dropdown rendered into `menu_layer`, outside-click & `Esc` dismiss.
- **Searchable Font Picker (`FontPickerState`):** `260px` popover, `320px` max height, `32px` virtualized rows, async background font discovery, keyboard navigation, `"Default"` option first.
- **Theme Library List (`ThemeLibrary`):** `"THEME LIBRARY"` toolbar + `190px` search + `All / Light / Dark` filter over a `max_h(296.0)` rounded bordered scroll viewport; each row renders an `82 × 30` 4-pill palette swatch (`accent`, `danger`, `warning`, `muted` on `surface.base`), name, optional `"Custom"` pill, `LIGHT`/`DARK` tag, and check icon.
- **Keybind Capture Pill (`keybind_capture_button`):** Styled keycap button displaying the current chord (e.g. `Mod + Space`). Clicking enters recording mode (`"Press keys…"` with accent focus ring); pressing a valid modifier+key chord commits it (with inline conflict warning if already bound to another action), `Esc` cancels recording, and an adjacent reset icon restores the default chord when overridden.
- **Monitor Arrangement Canvas (`monitor_arrangement_canvas` + `snap_monitor_position`):** Interactive scaled 2D layout surface showing each connected output's logical footprint (`LogicalMonitorRect`, accounting for fractional `scale_120` and quarter-turn rotation), click selection, drag repositioning with `24px` magnetic edge snapping (`MONITOR_SNAP_THRESHOLD_PX`), and quick-align buttons.
- **15-Second Display Revert Safety Banner (`DisplayRevertPending`):** Prominent top-of-page confirmation bar mounted automatically whenever `apply_display_draft` succeeds, displaying live countdown (`"Keep these display settings? Reverting in Ns…"`) with `"Keep Changes"` and `"Revert Now"` actions; auto-reverts to `previous_outputs` when remaining seconds reach `0`.
- **Live Audio Peak Level Meter (`level_meter_bar`):** Smooth segmented/continuous normalized dBFS meter driven at `10 Hz` by `PipeWireSnapshot.mic_peak` (`MicPeakSnapshot`), shifting to danger tone above `90%` clipping threshold.
- **Battery Pill (`battery_pill`) & Signal Strength Badge (`signal_badge`):** Theme-aware status pills for Bluetooth peripheral batteries, laptop battery telemetry, and Wi-Fi/RSSI signal quality.
- **Action / Danger / Icon Buttons, Badge Pills (`Accent` / `Muted` / `Danger`), Removable Chips, and Status/Error Banners.**

---

## 4. Information Architecture & Page-by-Page Specification

Fifteen left-rail navigation pages organized into **4 logical sections** (`NAV_GROUPS` in `crates/kylver-settings/src/state.rs`):

| # | Group | Page Slug | Rail Title | Rail Subtitle | Icon | Primary Backing Store / IPC |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| 1 | **Personalization** | `appearance` | **Appearance** | Theme, font, roundness, glow | `Palette` | `~/.config/kylver/theme.toml`, `shell.toml` |
| 2 | **Personalization** | `bar` | **Bar** | Edge, background, 5-zone layout | `Monitor` | `~/.config/kylver/shell.toml`, `kylver` IPC |
| 3 | **Personalization** | `launcher` | **Launcher** | StartMenu, Omacast, pins | `Launcher` | `~/.config/kylver/shell.toml`, `pins.toml`, `kylver-shell` IPC |
| 4 | **Personalization** | `notifications` | **Notifications** | Anchor, decks, timeouts, rules | `Bell` | `~/.config/kylver/shell.toml`, `kylver-shell` IPC |
| 5 | **Workspace** | `keybinds` | **Keybinds** | Shortcut chords & `keybinds.luau` | `Keyboard` | `~/.config/kylver/keybinds.toml`, `kylver` IPC |
| 6 | **Workspace** | `extensions` | **Extensions** | Luau plugins, layouts, chrome | `Code` | `shell.toml`, `kylver-shell` IPC, Text Editor |
| 7 | **Devices & Connectivity** | `displays` | **Displays & Color** | Arrangement, scale, Night Light | `Monitor` | `monitors.toml`, `night_light.toml`, `kylver` & `kylver-shell` IPC |
| 8 | **Devices & Connectivity** | `input` | **Input** | Keyboard, mouse, touchpad, cursor | `Keyboard` | `~/.config/kylver/input.toml`, `kylver` IPC |
| 9 | **Devices & Connectivity** | `audio` | **Audio** | Output, mic meter, app mixer | `Volume` | `kylver-shell` `"settings"` IPC (PipeWire / WirePlumber), `shell.toml` |
| 10 | **Devices & Connectivity** | `network` | **Network** | Ethernet, Wi-Fi, saved, VPN | `Wifi` | `kylver-shell` `"settings"` IPC (NetworkManager) |
| 11 | **Devices & Connectivity** | `bluetooth` | **Bluetooth** | Adapter, paired & nearby devices | `Bluetooth` | `kylver-shell` `"settings"` IPC (BlueZ) |
| 12 | **System** | `power-lock` | **Power & Lock** | Profiles, battery, idle, locker | `Lock` | `kylver-shell` `"settings"` IPC (UPower / PPD / Idle), `shell.toml` |
| 13 | **System** | `startup` | **Startup Apps** | XDG autostart applications | `Rocket` | `$XDG_CONFIG_HOME/autostart/*.desktop`, `/etc/xdg/autostart/` |
| 14 | **System** | `system` | **System** | Editor, IPC socket, portal | `Sliders` | `shell.toml`, `kylver` IPC, XDG Portal & session env |
| 15 | **System** | `about` | **About** | Versions, paths, diagnostics | `Info` | Live snapshots, Text Editor, Reload/Reset |

### Page 1: Appearance (`appearance`)

| Section | Setting Row | Control | Range / Options | Persistence Target |
| :--- | :--- | :--- | :--- | :--- |
| **THEME** | Current theme | `82×30` 4-pill swatch + name + `"Edit theme.toml"` icon button | Live active theme | Read-only + Editor launch |
| | Shell theme variant | Segmented buttons | Default / Darker / Lighter / Contrast, remembered per theme for shell surfaces, lock screen and Settings. App Sync uses the base palette and its own tone. | `shell.toml` `[theme_variants]`, e.g. `nord = "darker"` |
| | Theme Library | Search (`190px`) + `All / Light / Dark` + scrollable swatch cards (`max_h: 296px`) | 6 built-in presets + `~/.config/kylver/themes/*.toml` + `/usr/share/kylver/themes/*.toml` | `theme.toml` `preset = "<slug>"` |
| | Desktop wallpaper | Filename readout + fit mode (`Cover / Contain / Stretch / Center`) + *(planned `#294`)* mode toggle (`Same / Per-monitor / Span`) & target monitor selector + `"Open Picker"` + `"Clear"` | `WallpaperFit` | `~/.local/state/kylver/wallpapers.toml` (per-theme) via `WallpaperCommand` |
| | Window decoration pack | `choice_menu` + `"Edit"` icon button | Discovered packs (`kylver.default`, `kylver.neon`, `kylver.minimal`, user packs) | `theme.toml` `decoration` / `DecorationCommand::Set` |
| **TEXT** | Interface font | Searchable `FontPicker` | `Default` + installed system families | `theme.toml` `[typography] sans` |
| | Monospace font | Searchable `FontPicker` | `Default` + installed system families | `theme.toml` `[typography] mono` |
| | Base text size | Segmented toggles | `9`, `10`, `11`, `12`, `14`, `16`, `20` px | `theme.toml` `[typography] base_size` |
| **LAYOUT** | Omacast dialog | Switch | `StartMenu` ↔ `Omacast` | `shell.toml` `[launcher] layout` |
| | Pinned items | Segmented toggles | `Tiles` / `List` | `shell.toml` `[launcher] pinned_layout` |
| **SHAPE** | Corner roundness | `NumberField` stepper | `0–200%`, step `10%` | `theme.toml` `roundness` |
| | Base corner radius | `NumberField` stepper | `0–16 px`, step `1px` | `theme.toml` `base_radius` |
| | Panel & menu border | Switch | `bool` | `theme.toml` `[effects] panel_border` |
| **SCROLLBARS** | Expand scrollbars on hover | Switch | `bool` | `shell.toml` `[scrollbars] expand_on_hover` |
| | Expanded scrollbar width *(indented)* | Slider + Field | `6–24 px`, step `1px` | `shell.toml` `[scrollbars] hover_width` |
| **TRANSPARENCY** | Transparency effects | Switch | Master enable | `theme.toml` `[transparency]` |
| | Background transparency *(indented)* | Slider + Field | `0–100%` (`1.0 - surface_opacity`) | `theme.toml` `[transparency] surface_opacity` |
| | Raised surface transparency *(indented)* | Slider + Field | `0–100%` (`1.0 - raised_opacity`) | `theme.toml` `[transparency] raised_opacity` |
| | Frosted glass *(indented)* | Switch | `bool` | `theme.toml` `[transparency] frosted_glass` |
| | Backdrop blur *(indented)* | Slider + Field | `0–64 px`, step `1px` | `theme.toml` `[transparency] backdrop_blur` |
| | Unfocused window multiplier *(indented)* | Slider + Field (snap `1.0×`) | `0.00–2.00×`, step `0.05` | `theme.toml` `[transparency] unfocused_multiplier` |
| | Per-application transparency rules *(planned `#301`)* | Rule list & editor (opt-in only; unruled windows remain opaque) | `mode = "compositor" \| "native"`, active opacity, `unfocused_multiplier`, blur, `fullscreen_exempt` | `~/.config/kylver/rules/<id>.toml` (`[transparency]` section only; removes file when no sections remain) |
| **EFFECTS & MOTION** | Element glow | Switch | `bool` | `theme.toml` `[effects] glow_enabled` |
| | Apply to bar *(indented)* | Switch | `bool` | `theme.toml` `[effects] bar_glow` |
| | Glow blur / spread *(indented)* | Sliders + Fields | Blur `0–48 px`, Spread `-12..24 px` | `theme.toml` `[effects] glow_*` |
| | Drop shadow | Switch | `bool` | `theme.toml` `[effects] shadow_enabled` |
| | Apply to bar *(indented)* | Switch | `bool` | `theme.toml` `[effects] bar_shadow` |
| | Shadow blur / spread / offset Y *(indented)* | Sliders + Fields | Blur `0–48`, Spread `-12..24`, Y `-24..24 px` | `theme.toml` `[effects] shadow_*` |
| | Menu backdrop dimming | Slider + Field | `0–100%` | `shell.toml` `[launcher] backdrop_dim` |
| | Animations | Switch | `bool` | `theme.toml` `[motion] animations_enabled` |
| | Workspace slide gap *(indented)* | Slider + Field | `0–128 px`, step `4px` | `theme.toml` `[motion] workspace_slide_gap` |
| *(Footer)* | Reset theme overrides | Action button | Clears sparse overrides in `theme.toml`, keeping active preset | `ThemeStore::reset_user_overrides` |

### Page 2: Bar (`bar`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **PLACEMENT & CHROME** | Edge position | Segmented toggles | `Top / Bottom / Left / Right` | `shell.toml` `[bar] position` |
| | Background style | Segmented toggles | `Opaque / Glassy / Transparent` | `shell.toml` `[bar] background` |
| | Bar height scale | Slider + Field | `0.50–2.00×`, step `0.05` (snap `1.0×`) | `shell.toml` `[bar] bar_height_scale` |
| | Floating bar | Switch | `bool` | `shell.toml` `[bar] floating` |
| | Floating horizontal margin *(indented)* | Stepper | `0–48 px`, step `2px` | `shell.toml` `[bar] floating_margin_x` |
| | Floating vertical margin *(indented)* | Stepper | `0–32 px`, step `2px` | `shell.toml` `[bar] floating_margin_y` |
| | Bar border | Switch | `bool` | `theme.toml` `[effects] bar_border` |
| **BEHAVIOR & DISPLAYS** | Show status bar | Switch | `bool` | `ControlRequest::Bar { Show / Hide }` |
| | Show center clock | Switch | `bool` | `shell.toml` `[bar] show_clock` |
| | Show focused window title | Switch | `bool` | `shell.toml` `[bar] show_window_title` |
| | Fullscreen click passthrough | Switch | `bool` | `shell.toml` `[bar] fullscreen_passthrough` |
| | Adapt for display cutouts | Switch | `bool` | `shell.toml` `[bar] display_cutouts_enabled` |
| **BAR LAYOUT (5 ZONES)** | 5 zone cards: `Left`, `Center Begin`, `Center`, `Center End`, `Right` | Per-zone count pill + `"+ Add widget"` dropdown; per-widget `"Move…"` zone picker, `↑`/`↓` reorder, `⚙` jump to Extensions page, `🗑` remove | Installed `ExtensionKind::Bar` extensions | `shell.toml` `[bar.layout]` |
| *(Footer)* | Reset bar layout to defaults | Action button | Restores `[bar]` defaults | `shell.toml` |

Tiled and maximized windows stop at the inner edge of a visible bar. A floating bar
reserves its thickness plus `floating_margin_y` on the top or bottom edge, or
`floating_margin_x` on the left or right. A matching display cutout can increase
the thickness before the margin is added. The shell rounds the sum up to whole
logical pixels and excludes shadow and glow. Hiding the bar releases this space.

#### Stay Awake

Choose **Bar → Add widget → Stay Awake**, or add `"kylver.stay-awake"` to a
zone in `shell.toml` under `[bar.layout]` (for example,
`center_end = ["kylver.indicators", "kylver.stay-awake"]`). The widget is
opt-in. It replaces the old `stay_awake` item in `kylver.indicators`; old item
lists can drop that entry. Removing the widget from a zone leaves the `idle`
IPC target available while the extension is enabled.

The cup stays visible. It is muted when idle is allowed, accent-colored for a
manual override, and amber when an app is keeping the session awake. The accent
line marks a manual override even when the cup is amber. Hover for app names
and available reasons. Clicking toggles only the manual override, as does
`kylverctl shell dispatch idle toggle`.

### Page 3: Launcher (`launcher`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **LAUNCHER LAYOUT & POSITIONING** | Launcher style | Segmented toggles | `StartMenu / Omacast` | `shell.toml` `[launcher] layout` |
| | Pinned items display | Segmented toggles | `Tiles / List` | `shell.toml` `[launcher] pinned_layout` |
| | Show open windows | Switch | `bool` | `shell.toml` `[launcher] show_open_windows` |
| | Max recent files | Stepper | `0–50`, step `1` | `shell.toml` `[launcher] max_recent` |
| | Automatic top inset from bar | Switch | `bool` | `shell.toml` `[launcher] top_inset_auto` |
| | Custom top inset *(indented)* | Stepper | `0–120 px`, step `1px` | `shell.toml` `[launcher] top_inset_px` |
| **ENHANCED PROVIDERS & SAFETY** | Inline Calculator | Switch | `bool` | `shell.toml` `[launcher] enable_calculator` |
| | Command Runner (`>` prefix) | Switch | `bool` | `shell.toml` `[launcher] enable_command_runner` |
| | Confirm destructive power actions | Switch | `bool` | `shell.toml` `[launcher] confirm_power_actions` |
| | Clear command history | Action button (`"Clear Command History"`) | Empties `>` runner MRU history | `kylver-shell` `"settings"` IPC (`clear-command-history`) |
| **PINNED ITEMS (`pins.toml`)** | Pinned item rows | Pin icon + label + ID + `Alt+1`..`Alt+0` badge pill + Unpin (`×`) button | Live entries from `~/.config/kylver/pins.toml` | `PinStore` atomic save + `LauncherAction::Refresh` |
| **MENU SOURCES** | Reload launcher providers | Action button (`"Reload providers"`) | Re-scans `.desktop` apps, `pins.toml`, `recently-used.xbel` | `ControlRequest::Launcher { action: Refresh }` |

### Page 4: Notifications (`notifications`)

1:1 parity with RuneShell's Notifications page, wired directly to `kylver-services::notifications::NotificationsConfig`:

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **NOTIFICATION SERVICE** | Desktop notification daemon | Live status badge pill (`Active`, `Active (DND)`, `Standby (held by …)`) + DND switch | Live `org.freedesktop.Notifications` state | `kylver-shell` IPC (`notifications-status`, `set-dnd`) |
| | Test notification toast | Action button (`"Send Test Notification"`, `Play` icon) | Emits sample toast | `kylver-shell` IPC (`send-test-notification`) |
| **POSITION & LAYOUT** | Anchor corner | `choice_menu` | `Top Right`, `Top Center`, `Top Left`, `Bottom Right`, `Bottom Center`, `Bottom Left` | `shell.toml` `[notifications] anchor` |
| | Stack layout | Segmented toggles | `Per-app decks` / `Flat stack` | `shell.toml` `[notifications] group_by_app` |
| | Max visible toasts | Stepper | `1–8`, step `1` | `shell.toml` `[notifications] max_visible` |
| | Card width | Stepper | `300–440 px`, step `8px` | `shell.toml` `[notifications] width` |
| **AUTO-EXPIRY TIMEOUTS** | Normal urgency timeout | Stepper | `1–30 s`, step `1s` | `shell.toml` `[notifications] default_timeout_ms` |
| | Low urgency timeout | Stepper | `1–30 s`, step `1s` | `shell.toml` `[notifications] low_timeout_ms` |
| **BEHAVIOR & PERSISTENCE** | Pause timers on hover | Switch | `bool` | `shell.toml` `[notifications] pause_on_hover` |
| | Silence during fullscreen | Switch | `bool` | `shell.toml` `[notifications] quiet_on_fullscreen` |
| | Critical alerts bypass DND | Switch | `bool` | `shell.toml` `[notifications] critical_bypasses_dnd` |
| | Notification chime sound | Switch | `bool` | `shell.toml` `[notifications] sound_enabled` |
| | Persist notification history | Switch | `bool` | `shell.toml` `[notifications] persist_history` |
| | History limit *(indented)* | Stepper | `20–500`, step `20` | `shell.toml` `[notifications] history_limit` |
| **MUTED APPS** | Muted application pills | Wrapping removable chip pills (click to unmute) | Live + persisted `muted_apps` | `shell.toml` `[notifications] muted_apps` |
| *(Footer)* | Reset Notifications defaults | Action button | Restores `[notifications]` defaults | `shell.toml` |

### Page 5: Keybinds (`keybinds`)

Focused exclusively on **declarative key-chord rebinding** for built-in actions and lock-screen hardware key policy; programmatic handler redefinition stays in `keybinds.luau` via the text editor.

| Section | Rows | Control | Notes |
| :--- | :--- | :--- | :--- |
| **SHELL & APPS** | Toggle Launcher (`Mod+Space`), Open Terminal (`Mod+Return`), Open Settings (`Mod+Comma`), Wallpaper Picker (`Mod+Shift+W`), Next Wallpaper (`Mod+Ctrl+Space`), Screenshot Overlay (`Print` / `Mod+Shift+S`), Toggle Recording (`Mod+Shift+R`) | `keybind_capture_button` + accent override dot + per-row Reset icon | Clicking captures a new chord; inline warning badge if chord collides with another binding |
| **WINDOWS & LAYOUT** | Close Focused Window (`Mod+W`), Toggle Overview (`Mod+O`), Toggle Floating (`Mod+F`), Toggle Fullscreen (`Mod+Shift+F`), Focus Next (`Mod+Tab`), Focus Previous (`Mod+Shift+Tab`), Swap Master (`Mod+Shift+Return`), Focus Floating/Tiling (`Mod+Shift+Space`), Resize Step (`resize_step_px` stepper, `16–160 px`) | `keybind_capture_button` + Reset icon; stepper for `resize_step_px` | Rebinds chord only — underlying Luau handler behavior is untouched |
| **WORKSPACES & SESSION** | Previous Workspace (`Mod+Minus`), Workspace Up/Down (`Mod+PageUp` / `Mod+PageDown`), Quit Session (`Mod+Shift+E`) | `keybind_capture_button` + Reset icon | Numbered workspace `Mod+1..9` / `Mod+Shift+1..9` shown as compact summary |
| **LOCK SCREEN HARDWARE KEYS** | Allow audio / media / brightness keys while locked | Switches (`LockscreenKeybindPolicy`) | Persisted in `keybinds.toml` `[lockscreen]` |
| **ADVANCED LUAU WORKFLOWS** | Custom keybind behavior (`keybinds.luau`) | Status badge (`User override` / `Bundled default`) + `"Open keybinds.luau in Editor"` button + `"Reload"` icon button | For conditional logic, custom macros, or redefining what a keybind does |
| *(Footer)* | Reset all keybinds to defaults | Action button | Clears `~/.config/kylver/keybinds.toml` |

**How `keybinds.toml` integrates cleanly with `workflows/keybinds/keybinds.luau`:**
- `~/.config/kylver/keybinds.toml` stores a flat sparse table of overrides:
  ```toml
  # ~/.config/kylver/keybinds.toml
  resize_step_px = 64

  [bindings]
  launcher_toggle = "Mod+D"
  window_close = "Mod+Q"
  ```
- In `kylver-luau::workflow`, `KylverApi` exposes `kylver.chord(action_id: string, default_chord: string): string` (reading from `keybinds.toml` if present, otherwise returning `default_chord`).
- `workflows/keybinds/keybinds.luau` calls `kylver.bind(kylver.chord("launcher_toggle", "Mod+Space"), function(_ctx) ... end)`.
- **Result:** Rebinding chords from Settings atomically updates `keybinds.toml` and reloads workflows with **zero `.luau` code generation**, zero AST rewriting, and zero risk of clobbering a user's custom `keybinds.luau`.

### Page 6: Extensions & Scripts (`extensions`)

| Section | Row / Content | Controls | Notes |
| :--- | :--- | :--- | :--- |
| **PROGRAMMATIC LUAU SCRIPTS** | **Window Layouts** (`layouts/*/layout.luau`) | Active workspace layout picker (`choice_menu`: `master`, `dwindle`, `scroll`, `floating`, + custom) + `"Edit Active Layout"` button + `"Open Layouts Folder"` icon button | Selecting a layout is declarative; editing layout algorithms opens in text editor |
| | **Window Decorations** (`decorations/*/decoration.luau`) | Active decoration pack picker (`choice_menu`: `kylver.default`, `kylver.neon`, `kylver.minimal`, + custom) + `"Edit Active Pack"` button + `"Reload"` icon button | Selecting a pack is declarative; editing drawing logic opens in text editor |
| **INSTALLED SHELL EXTENSIONS** | List of discovered `.luau` shell extensions (`kylver.audio`, `kylver.bluetooth`, `kylver.clock`, `kylver.capture`, `kylver.monitor`, `kylver.network`, `kylver.notifications`, `kylver.osd`, `kylver.perf`, `kylver.power`, `kylver.tray`, `kylver.wallpaper-picker`, `kylver.workspaces`, + user extensions) | Per-row: expandable name + version + health badge (`Active` / `Disabled` / `Error`), collapsible Luau traceback box on error, `"Edit .luau"` icon button, `"Reload"` icon button, Enable/Disable switch | Select the name or press **Enter** or **Space** to toggle its drawer. Opening another extension closes the previous drawer. Clicking `"Edit .luau"` safely copies bundled extension to `~/.config/kylver/extensions/<id>/` if needed and opens `init.luau` |
| **Extension drawer** | Manifest `settings_schema` fields directly below the extension row. Search opens the first visible match when the selected extension is filtered out. | Native controls for `Bool`, `Int`, `Float`, `Enum`, `String`, `StringList`. Complex/programmatic behavior is directed to `"Open extension in Editor"` | Persisted in `shell.toml` `[extensions.settings.<id>]` and pushed live via `ExtensionManager::on_config_changed` |

### Page 7: Displays & Color (`displays`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **15s REVERT SAFETY BANNER** *(conditional)* | Unconfirmed display change guard | Live countdown banner (`"Keep these display settings? Reverting in Ns…"`) + `"Keep Changes"` + `"Revert Now"` buttons | `15 s` automatic revert (`DisplayRevertPending`), ticks at `1 s` even while unfocused | `MonitorCommand::Set` / `monitors.toml` |
| **ARRANGEMENT** | Monitor layout canvas | Interactive `monitor_arrangement_canvas` with click selection, `24px` magnetic edge snap (`snap_monitor_position`), quick-align buttons, *(planned)* shared Layer-0 contiguous compaction (zero overlap, edge-connected, `(0, 0)` origin), and staged `"Apply"` / `"Reset"` bar | All connected `OutputSummary` displays matched via KWin-style identity cascade | `ControlRequest::Monitor` (`MonitorCommand::Set`) & `monitors.toml` (`[[monitors]]` + `[[setups]]`) |
| **SELECTED DISPLAY** | Resolution & refresh rate, scale, rotation, mirror, enabled | Mode `choice_menu`, scale segmented/stepper (`scale_120`), rotation (`0° / 90° / 180° / 270°`), mirror selector, output toggle (guards last active output) | Staged in `display_draft_outputs`; applied atomically with 15s revert guard | `kylver` compositor IPC & `monitors.toml` |
| **BRIGHTNESS** | Internal panel backlight & external monitor DDC/CI | Slider + numeric field (`1–100%` sysfs backlight; `0–100%` per-connector DDC/CI) | Auto-hides unavailable controls gracefully | Internal sysfs backlight via `kylver_services::monitor` in `LiveSettingsHost`; external DDC/CI via `kylver-shell` `"settings"` IPC (`monitors-brightness`, `monitor-set-brightness`) |
| **NIGHT LIGHT & COLOR** | Night Light enable, mode, Kelvin temperature, schedule & transition | Switch, mode (`off / manual / schedule / solar`), Kelvin slider (`1700–6500 K`) with live swatch, schedule start/end & transition minutes | Live hardware CTM status badge | `kylver` compositor IPC & `night_light.toml` |
| | Per-window HDR rules *(planned)* | Rule list & editor | Sparse SDR-to-HDR / native HDR patches | `~/.config/kylver/rules/<id>.toml` (`[hdr]` section only; migrates `hdr.toml` `[[window_rules]]`) |

### Page 8: Input (`input`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **KEYBOARD LAYOUTS & REPEAT** | XKB Layouts (`layout` / `variant`) | Ordered layout slots with `"+ Add Keyboard Layout"` 24-layout catalog picker, per-slot variant dropdown, `↑`/`↓` reorder, and remove (guards last layout) | 24 common XKB layouts (`COMMON_XKB_LAYOUTS`) + variants | `~/.config/kylver/input.toml` + compositor live reload |
| | Caps Lock behavior, Layout Switch shortcut, Compose key, Repeat delay & repeat rate | `choice_menu` options + steppers (`repeat_delay` `150–1000 ms`, `repeat_rate` `5–80 Hz`) | Normalized safe compositor ranges | `input.toml` `[keyboard]` |
| **MOUSE** | Pointer acceleration speed, acceleration profile, natural scrolling, left-handed mode, middle-click emulation | Slider (`-1.00..=+1.00`, snap `0.00`), segmented toggles (`Adaptive / Flat`), switches | `input.toml` `[pointer]` | `input.toml` `[pointer]` |
| **TOUCHPAD** | Tap-to-click, tap-and-drag, natural scrolling, click method, scroll method, Disable While Typing (`dwt`), touchpad speed | Switches, segmented toggles (`Clickfinger / Button Areas`, `Two-Finger / Edge`), speed slider (`-1.00..=+1.00`) | Connected touchpad device badges | `input.toml` `[touchpad]` |
| **CURSOR** | Cursor theme, cursor size, connected input devices | Discovered XCursor theme `choice_menu`, segmented cursor size stops (`16, 20, 24, 32, 48 px`), read-only connected device inventory, `"Open input.toml"` & `"Reset Defaults"` | `discover_cursor_themes()` | `input.toml` `[cursor]` |

### Page 9: Audio (`audio`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **OUTPUT** | Default output sink, volume & mute, test sound | Radio/selectable sink list, slider + field (`0–150%` over-boost), mute toggle, `"Test Sound"` button | Live PipeWire sinks (`PipeWireSnapshot`) | `kylver-shell` `"settings"` IPC (`audio-status`, `audio-set-default-sink`, `audio-set-volume`, `audio-set-muted`, `audio-test-sound`) |
| **INPUT & LIVE MIC METER** | Default input source, gain & mute, live level meter | Selectable source list, gain slider (`0–150%`), mute toggle, `10 Hz` live `level_meter_bar` with dBFS & active recorder badge | Driven by `MicPeakSnapshot` (`100 ms` poll while focused) | `kylver-shell` `"settings"` IPC (`audio-status`, `audio-set-default-source`, `audio-set-volume`, `audio-set-muted`) |
| **APPLICATION MIXER** | Per-app playback & recording streams | Per-stream volume slider (`0–150%`) + mute toggle + direction pill | Live `AudioStream` list | `kylver-shell` `"settings"` IPC (`audio-set-stream-volume`, `audio-set-stream-muted`) |
| **SYSTEM SOUNDS** | System bell mode & notification chime | Segmented toggles (`Sound / Visual / Both / Off`) + chime switch | Persisted shell audio preferences | `shell.toml` `[audio]` / `[notifications]` |

### Page 10: Network (`network`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **ACTIVE CONNECTIONS** | Ethernet & Wi-Fi telemetry | Connected interface cards with IPv4, gateway, link speed, DNS servers, MAC address, and Disconnect action | Live `NetworkSettingsSnapshot` (`1500 ms` poll while focused) | `kylver-shell` `"settings"` IPC (`network-status`, `network-disconnect`) |
| **WI-FI & AVAILABLE NETWORKS** | Wi-Fi radio, scan, access points | Master Wi-Fi switch, `"Scan"` button, signal-strength `signal_badge`, lock icon, inline WPA/WPA2/WPA3 passphrase prompt (cleared immediately on connect/cancel) | Secured & open APs | `kylver-shell` `"settings"` IPC (`network-set-wifi`, `network-scan`, `network-connect`) |
| **SAVED PROFILES** | Persisted NetworkManager connections | Per-profile `Auto-connect` switch & `"Forget"` button | Wi-Fi & wired profiles | `kylver-shell` `"settings"` IPC (`network-set-autoconnect`, `network-forget`) |
| **VPN** | WireGuard / OpenVPN profiles | Per-VPN active status badge & connect/disconnect switch | Discovered NetworkManager VPN profiles | `kylver-shell` `"settings"` IPC (`network-vpn-toggle`) |

### Page 11: Bluetooth (`bluetooth`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **ADAPTER** | Power, discoverable, device scan | Master Bluetooth switch, discoverable switch, `"Scan for Devices"` toggle (`1 s` poll while `discovering == true`) | Default BlueZ adapter (`BluetoothSnapshot`) | `kylver-shell` `"settings"` IPC (`bluetooth-status`, `bluetooth-set-powered`, `bluetooth-set-discoverable`, `bluetooth-set-discovery`) |
| **PAIRED DEVICES** | Known peripherals | Device icon (`Headphones`, `Keyboard`, `Mouse`, `Bluetooth`), live `battery_pill`, Connect/Disconnect button, Trusted switch, and two-step `"Remove"` / `"Confirm"` confirmation | Connected devices sorted first | `kylver-shell` `"settings"` IPC (`bluetooth-connect`, `bluetooth-disconnect`, `bluetooth-trust`, `bluetooth-remove`) |
| **NEARBY DEVICES** | Unpaired discoverable peers | Signal RSSI badge (`signal_badge`) + `"Pair"` button | Sorted by strongest RSSI first | `kylver-shell` `"settings"` IPC (`bluetooth-pair`) |

### Page 12: Power & Lock (`power-lock`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **POWER PROFILE & BATTERY** | Active profile, battery health & charge limit | Segmented profile picker (`Power Saver / Balanced / Performance`), battery telemetry (`battery_pill`, charge %, rate, health, time remaining), charge-limit switch + percentage stepper (`50–95%`) | Gracefully hides battery/charge-limit cards on desktop hardware | `kylver-shell` `"settings"` IPC (`power-status`, `power-set-profile`, `power-set-charge-limit`) |
| **HARDWARE ACTIONS** | Lid close on battery, lid close on AC, & power button behavior | `choice_menu` pickers (`PowerTriggerAction`: `Nothing`, `Lock`, `Suspend`, `Hibernate`, `Shutdown`, `Ask`) | Updates `[power]` (`lid_close_battery`, `lid_close_ac`, `power_button`) and syncs `[lock]` (`lid_close_action`, `power_button_action`) | `shell.toml` `[power]` & `[lock]` |
| **4-STAGE IDLE PIPELINE** | Dim (`screensaver_secs`), Display Off (`dpms_secs`), Lock (`lock_secs`), Suspend (`suspend_secs`), Dim % & Battery-Only Suspend | Steppers + ordering validation warnings + Stay Awake inhibitor switch + active `org.freedesktop.ScreenSaver` app inhibitor list | `0` disables any stage; warns on inverted stage ordering | `shell.toml` `[idle]` & `kylver-shell` `"settings"` IPC (`idle-status`, `power-set-stay-awake`) |
| **LOCK SCREEN** | Appearance & sleep security | Switches for `show_clock`, `show_media_widget`, `blur_wallpaper`, and `lock_on_sleep` (`"Lock before suspend"`) | Live-reloaded by `kylver-shell` locker | `shell.toml` `[lock]` |

### Page 13: Startup Apps (`startup`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **TOOLBAR & ADD FORM** | `"+ Add Startup App"` collapsible card | Installed app picker dropdown + Name, Exec, Comment text fields + Terminal switch + `"Add"` / `"Cancel"` | Writes atomic `.desktop` file into `$XDG_CONFIG_HOME/autostart/` | Direct `kylver_services::autostart` atomic helpers in `LiveSettingsHost` |
| **AUTOSTART APPLICATIONS** | Discovered XDG autostart entries | App icon, name, command, source badge (`System`, `Overridden`, `User`), enable/disable switch, and delete button (user entries only) | Never mutates `/etc/xdg/autostart/`; system disables write sparse user shadows with `Hidden=true` | Direct `kylver_services::autostart` atomic helpers in `LiveSettingsHost` + `ConfigWatcher` live reload |

### Page 14: System & Integrations (`system`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **QUICK JUMP** | Power & Lock, Startup Apps | Action buttons (`"Open Power & Lock"`, `"Manage Startup Apps"`) | Direct navigation to dedicated System-group pages | In-app navigation (`SettingsPage::PowerLock`, `SettingsPage::Startup`) |
| **EDITOR & INTEGRATIONS** | Preferred text editor | Text field (`placeholder: "Auto ($VISUAL / $EDITOR / xdg-open)"`) + clear icon + detected-editor hint badge | Blank = auto-detect | `shell.toml` `[general] editor` |
| | Active compositor IPC socket | Middle-truncated path + `Connected` / `Offline` badge | Read-only | `default_socket_path()` |
| | XDG Desktop Portal sync | Read-only status badge (`Dark` / `Light` + accent swatch & hex) | Mirrors `org.freedesktop.portal.Settings` | `CompositorSnapshot` / `SemanticTokens` |
| | Session environment | Read-only `XDG_CURRENT_DESKTOP` and `WAYLAND_DISPLAY` diagnostic badges | Falls back safely to `"Not set"` | Process environment |

### Page 15: About & Diagnostics (`about`)

| Section | Row / Content | Controls |
| :--- | :--- | :--- |
| **IDENTITY CARD** | `54×54` rounded logo box (`IconName::KylverLogo`, `30px`) + `"Kylver · Desktop Settings"` + version accent pill + stack summary (`kylver-de <ver> · Smithay · Vulkan/wgpu · Rune memfd Bridge · Luau VM`) | Read-only |
| **EXTENSION DIAGNOSTICS** | Installed `.luau` extensions summary & desktop service status | `N active` (Accent), `N disabled` (Muted), `N errors` (Danger/Muted), plus Compositor & Notification daemon badges |
| **CONFIGURATION PATHS** | Live paths for `theme.toml`, `themes/`, `shell.toml`, `keybinds.toml`, `pins.toml`, `workflows/`, `layouts/`, `decorations/`, `extensions/` | Middle-truncated path + per-row **"Open in Editor"** (`ExternalLink` / `Code`) icon button |
| | Open shortcut hint | `Ctrl ,` / `Mod ,` keycap pill + description mentioning `kylverctl settings [page]` |
| **MAINTENANCE** | Reload all extensions & config | Primary `"Reload All"` button (reloads theme, `shell.toml`, `keybinds.toml`, compositor layouts/decorations/workflows, and all Luau extensions) |
| | Reset defaults | Secondary `"Reset Defaults"` button with two-step inline confirmation (`"Confirm Reset"` / `"Cancel"`) |

---

## 5. Programmatic `.luau` Scope Boundary & Text Editor Handoff

### Scope Matrix

| Configuration Artifact | Format | Handled in Settings GUI? | Editor Handoff |
| :--- | :--- | :--- | :--- |
| Theme preset, colors, fonts, roundness, transparency, effects, motion | `theme.toml` | **Yes** (Appearance) | `"Edit theme.toml"` & custom `themes/*.toml` |
| Bar, launcher, notifications, audio bell, 4-stage idle, lock appearance, editor | `shell.toml` | **Yes** (Bar / Launcher / Notifications / Audio / Power & Lock / System) | `"Edit shell.toml"` on About |
| Standard keybind chords, resize step & lock-screen key allowlist | `keybinds.toml` | **Yes** (Keybinds page chord capture) | `"Edit keybinds.toml"` on About |
| XKB keyboard layouts, pointer profile, touchpad DWT, cursor theme/size | `input.toml` | **Yes** (Input page) | `"Open input.toml"` on Input |
| Multi-monitor layout, scale, rotation & Night Light Kelvin/schedule | `monitors.toml`, `night_light.toml` | **Yes** (Displays & Color page w/ 15s revert guard) | Atomic persistence via compositor IPC |
| Per-window rules (placement, opt-in transparency, HDR) *(planned)* | `rules/*.toml` | **Yes** (distributed across Appearance, Displays & Color, Workspace pages; single file per rule) | Atomic section-only patch; removes file only when no sections remain |
| XDG login autostart apps & system overrides | `$XDG_CONFIG_HOME/autostart/*.desktop` | **Yes** (Startup Apps page) | Sparse atomic `.desktop` files |
| Extension enable/disable + simple scalar/list `settings_schema` | `shell.toml` + `manifest.toml` | **Yes** (Extensions page) | `"Edit .luau"` on every extension |
| **Fancy keybind behavior / custom handlers / conditional logic** | `workflows/keybinds/keybinds.luau` | **No (Out of Scope)** | **1-click `"Open keybinds.luau in Editor"`** |
| **Window tiling / scrolling layout algorithms** | `layouts/*/layout.luau` | **Selector only** | **1-click `"Edit Active Layout"`** |
| **Custom window decoration drawing logic** | `decorations/*/decoration.luau` | **Pack selector only** | **1-click `"Edit Active Pack"`** |
| **Extension rendering / event / IPC scripting** | `extensions/*/init.luau` | **No (Out of Scope)** | **1-click `"Edit .luau"`** |

### Safe Copy-on-Edit Flow & Native Zero-Bash Editor Resolution (`kylver-services::editor`)

1. **Copy-on-edit (immutable `/usr/share/kylver/` invariant):**
   - When opening a bundled `.luau` plugin (workflow, layout, decoration, or extension), resolve `~/.config/kylver/<kind>/<name>/<entry>`.
   - If the user override already exists, open it directly.
   - Otherwise, atomically copy the bundled directory (`manifest.toml` + `*.luau`) into `~/.config/kylver/<kind>/<name>/` (never overwriting existing user files), display a brief status banner (`"Created user override at ~/.config/kylver/..."`), and open the user copy. Saving in the editor triggers instant `inotify` hot-reload in `kylver` or `kylver-shell`.
2. **Editor resolution cascade (100% safe Rust, zero `bash`):**
   - `shell.toml` `[general] editor` (tokenized via `parse_exec_argv`) → `$VISUAL` → `$EDITOR`.
   - If the resolved binary is a TUI editor (`nvim`, `vim`, `vi`, `nano`, `hx`, `helix`, `micro`, `kak`, `joe`, `jed`, or `emacs -nw`), wrap it automatically using `kylver_services::launcher::actions::detect_terminal_command()`.
   - Fallback when unset: probe common GUI editors on `$PATH` (`zed`, `code`, `codium`, `kate`, `gnome-text-editor`, `subl`, `mousepad`), then `xdg-open <path>`.
   - Spawn detached inheriting `WAYLAND_DISPLAY` / `DISPLAY` and track in `SPAWNED_CHILDREN` for non-blocking zombie reaping.

---

## 6. Configuration Schemas, Persistence & IPC Contracts

### 6.1 Additive `kylver-tokens` (`theme.toml` & `input.toml`) Extensions

All fields carry `#[serde(default)]` for backwards compatibility:

- `[effects]` additions: `glow_enabled: Option<bool>`, `bar_glow: bool`, `shadow_enabled: Option<bool>`, `bar_shadow: bool`, `panel_border: bool`, `bar_border: bool` (decoupling toggling glow/shadow off from erasing the user's preferred blur/spread values).
- `ThemeStore` methods:
  - `persist_user_override(&self, patch: &ThemeOverride) -> Result<(), TokenError>` (merges non-`None` sparse fields atomically without clobbering unrelated user keys).
  - `reset_user_overrides(&self) -> Result<(), TokenError>` (keeps active `preset`, clears sparse overrides).
- `InputConfig` & `InputConfigStore` (`input.toml`): XKB keyboard layouts/variants/options/repeat, mouse pointer profile & speed, touchpad tap/click/scroll/DWT, cursor theme/size/auto-hide, and per-device overrides.

### 6.2 Additive `kylver-services` (`shell.toml`) Extensions

Extending `ShellConfig` (`crates/kylver-services/src/config.rs`) with `#[serde(default)]` sections:

- `[general]`: `editor: Option<String>`
- `[bar]`: `floating_margin_x: f32`, `floating_margin_y: f32`, `fullscreen_passthrough: bool`, `display_cutouts_enabled: bool`, `layout: Option<BarLayoutConfig>` (`left`, `center_begin`, `center`, `center_end`, `right`)
- `[launcher]`: `pinned_layout: PinnedLayout` (`tiles` | `list`), `top_inset_auto: bool`, `top_inset_px: f32`, `backdrop_dim: u8`, `enable_calculator: bool`, `enable_command_runner: bool`, `confirm_power_actions: bool`
- `[scrollbars]`: `expand_on_hover: bool`, `hover_width: u32` (`6..=24`, default `8`)
- `[notifications]`: `NotificationsConfig` (reuses `kylver_services::notifications::NotificationsConfig`)
- `[audio]` (`AudioPreferencesConfig`): `system_bell_mode: SystemBellMode` (`sound` | `visual` | `both` | `off`)
- `[idle]` (`IdleConfig`): `screensaver_secs: u64`, `dim_percent: u32`, `dpms_secs: u64`, `lock_secs: u64`, `suspend_secs: u64`, `suspend_on_battery_only: bool`
- `[power]` (`PowerPolicyConfig`): `lid_close_battery: PowerTriggerAction`, `lid_close_ac: PowerTriggerAction`, `power_button: PowerTriggerAction`, `charge_limit_enabled: bool`, `charge_limit_pct: u8`
- `[lock]` (`LockConfig`): `pam_service: Option<String>`, `lock_on_sleep: bool`, `lock_on_vt_return: bool`, `allow_media_keys: bool`, `allow_vt_switch_while_locked: bool`, `show_clock: bool`, `show_media_widget: bool`, `blur_wallpaper: bool`, `show_power_pills: bool`, `lid_close_action: LidCloseAction`, `power_button_action: PowerButtonAction`
- `[extensions]`: `disabled: Vec<String>`, `settings: BTreeMap<String, toml::Table>`

### 6.3 Keybind Override Store (`~/.config/kylver/keybinds.toml`)

Pure data module in `kylver-luau`:

- `KeybindOverrides { resize_step_px: Option<i32>, lockscreen: LockscreenKeybindPolicy, bindings: BTreeMap<String, String> }`
- Atomic load/save + `KeyChord::parse` validation + conflict detection across active bindings.
- Watched by `kylver-compositor` alongside `workflows/` so saves immediately reload `WorkflowEngine`.

### 6.4 Decoupled Host Trait (`KylverSettingsHost`) & Live `"settings"` IPC Bridge

All 15 UI pages interact exclusively through `Arc<dyn KylverSettingsHost>` (`LiveSettingsHost` in production, `InMemorySettingsHost` in offline headless tests). Rather than initializing duplicate `tokio`, D-Bus, NetworkManager, BlueZ, or PipeWire daemons in `kylver-settings`, `LiveSettingsHost` talks over `kylver.sock` to the compositor and `kylver-shell`'s `ServiceHub`, while performing local file/sysfs operations directly:

- **Local Config, Autostart & Sysfs Backlight:**
  - Atomic local TOML stores (`ThemeStore`, `ShellConfig`, `PinStore`, `KeybindOverrides`, `InputConfigStore`) paired with `ConfigWatcher` live reloads (`theme.toml`, `themes/*.toml`, `~/.local/state/kylver/wallpapers.toml`, `shell.toml`, `keybinds.toml`, `layouts.toml`, `pins.toml`, `rules/*.toml`, `input.toml`, `monitors.toml`, `night_light.toml`, and `$XDG_CONFIG_HOME/autostart/*.desktop`).
  - **XDG Autostart (`kylver_services::autostart`):** `LiveSettingsHost` reads `/etc/xdg/autostart/` + `$XDG_CONFIG_HOME/autostart/` and writes atomic user `.desktop` files / sparse system overrides directly (no `autostart-*` IPC verbs on `ServiceHub`).
  - **Internal Panel Backlight (`kylver_services::monitor`):** `LiveSettingsHost` reads and writes sysfs laptop panel backlight directly via `read_backlight_status` / `set_backlight_percent`.
- **Compositor IPC (`kylver.sock`):** Status, bar visibility, workspace layout, decoration packs, wallpaper fit/clear/picker, workflow/decoration reload, `MonitorCommand` multi-monitor apply/query, Night Light CTM & schedule apply, and input reload.
- **Shell `"settings"` IPC Bridge (`ControlRequest::ShellDispatch` → `target = "settings"` on `kylver-shell` `ServiceHub`):**
  - Extensions & Notifications: `list-extensions`, `set-extension-enabled`, `reload-extension`, `update-extension-setting`, `notifications-status`, `set-dnd`, `send-test-notification`, `set-stay-awake`, `bar-state`
  - External Monitor Brightness (DDC/CI): `monitors-brightness`, `monitor-set-brightness`
  - Audio (PipeWire / WirePlumber): `audio-status`, `audio-set-default-sink`, `audio-set-default-source`, `audio-set-volume`, `audio-set-muted`, `audio-set-stream-volume`, `audio-set-stream-muted`, `audio-test-sound`
  - Network (NetworkManager): `network-status`, `network-set-wifi`, `network-scan`, `network-connect`, `network-disconnect`, `network-forget`, `network-set-autoconnect`, `network-vpn-toggle`
  - Bluetooth (BlueZ): `bluetooth-status`, `bluetooth-set-powered`, `bluetooth-set-discoverable`, `bluetooth-set-discovery`, `bluetooth-connect`, `bluetooth-disconnect`, `bluetooth-pair`, `bluetooth-trust`, `bluetooth-remove`
  - Power & Idle (UPower / PPD / Idle): `power-status`, `idle-status`, `power-set-profile`, `power-set-charge-limit`, `power-set-stay-awake`
  - Launcher History: `clear-command-history`
- **Editor Handoff & Maintenance:** Luau config discovery, `open_in_editor(&EditorTarget)`, `open_theme_in_editor`, diagnostics, `reload_all`, `reset_defaults(scope)`, `resolve_font_families`.

### 6.5 Protocol, Watcher & Polling Architecture

- **`protocols/kylver-rune-surface-v1.xml`** + `kylver-protocol` client/server bindings (`kylver_rune_surface_v1`).
- **`ControlRequest::Settings { page: Option<String> }`** + **`kylverctl settings [page]`** supporting all 15 canonical slugs and aliases.
- **`ConfigWatcher` (`crates/kylver-settings/src/watcher.rs`):** Debounced (`120 ms`) `notify` watcher forwarding `ConfigChange::{Theme, ShellConfig, Keybinds, Pins, Input, Monitors, Autostart}` directly into the `calloop` event loop, ignoring atomic temp files.
- **Adaptive Dynamic `calloop` Polling (`wayland_app.rs::adaptive_poll_interval`):** Zero polling (`None`) on static pages or unfocused windows; `100 ms` on focused `Audio`; `1 s` on active `Bluetooth` scan or active 15-second `DisplayRevertPending` countdown (even when unfocused); `1500 ms` on focused `Network`, `PowerLock`, and `Displays`.

---

## 7. Crate & Module Structure

Preserves all 5 workspace layering invariants (`unsafe_code = "deny"`, `kylver-shell` and `kylver-settings` both 100% GPU-free at `0 MiB` VRAM, `kylverctl` tiny):

```text
protocols/
└── kylver-rune-surface-v1.xml        # Unprivileged memfd Rune surface protocol for xdg_toplevel apps

crates/kylver-settings/               # Layer 4 — Standalone GPU-Free Settings App & UI Library
├── Cargo.toml                        # Deps: kylver-tokens, kylver-protocol (client), kylver-kit,
│                                     #       kylver-services, kylver-shell-core (CpuPanelRuntime),
│                                     #       rune, rune-kit, wayland-client, wayland-protocols,
│                                     #       calloop, calloop-wayland-source, notify, clap, serde_json
├── tests/
│   └── headless_settings_ui.rs       # 100% offline 15-page CpuPanelRuntime & mutation test suite
└── src/
    ├── main.rs                       # Thin CLI + single-instance socket + Wayland calloop runner
    ├── lib.rs                        # Public exports & run_settings()
    ├── wayland_app.rs                # GPU-free xdg_toplevel + kylver_rune_surface_v1 + adaptive calloop polling
    ├── host.rs                       # KylverSettingsHost trait, LiveSettingsHost, InMemorySettingsHost
    ├── instance.rs                   # Single-instance Unix socket + live focus/navigate messaging
    ├── watcher.rs                    # ConfigWatcher (theme, shell, keybinds, pins, input, monitors, night_light, autostart)
    ├── state.rs                      # SettingsState, SettingsPage (15), NAV_GROUPS (4), DisplayRevertPending, mutations
    ├── view.rs                       # Root window, grouped scrollable left rail, topbar, banners, keyed page body
    ├── controls.rs                   # Native controls, monitor_arrangement_canvas, level_meter_bar, battery_pill, signal_badge
    ├── font_picker.rs                # Searchable virtualized Rune font family popover
    └── pages/
        ├── mod.rs
        ├── appearance.rs             # Theme library, swatches, wallpaper, decoration, fonts, shape, glass, effects
        ├── bar.rs                    # Edge, background, floating margins, toggles, 5-zone builder
        ├── launcher.rs               # StartMenu/Omacast, enhanced providers & safety, pins.toml, reload
        ├── notifications.rs          # D-Bus badge, test toast, anchor, decks, timeouts, behavior, muted pills
        ├── keybinds.rs               # Declarative chord capture, conflict checks, lockscreen policy, keybinds.luau
        ├── extensions.rs             # Layouts/decorations editor handoff + shell extension list & scalar schema UI
        ├── displays.rs               # Arrangement canvas, 15s revert banner, mode/scale/rotation, backlight/DDC, Night Light
        ├── input.rs                  # XKB layouts, repeat, mouse profile, touchpad gestures/DWT, cursor theme/size
        ├── audio.rs                  # PipeWire sinks/sources, 150% over-boost, 10 Hz live mic meter, per-app mixer, bell
        ├── network.rs                # Ethernet/Wi-Fi telemetry, scan, WPA passphrase prompt, saved profiles, VPN toggles
        ├── bluetooth.rs              # BlueZ adapter, discovery scan, paired devices w/ battery & 2-step remove, nearby pair
        ├── power_lock.rs             # Power profiles, battery/charge limit, lid/button actions, 4-stage idle, lock appearance
        ├── startup.rs                # XDG autostart apps, non-destructive system overrides, add/delete user apps
        ├── system.rs                 # Quick jumps, preferred editor, IPC socket, XDG portal & session env diagnostics
        └── about.rs                  # Identity card, extension & service health pills, config paths, reload & reset
```

Supporting file:

- `data/kylver-settings.desktop` (`StartupWMClass=org.kylver.Settings`, `Exec=kylver-settings`, `Categories=Settings;DesktopSettings;`, expanded `Keywords=` covering appearance, bar, launcher, notifications, keybinds, extensions, display, monitor, night light, input, keyboard, mouse, touchpad, network, wifi, vpn, bluetooth, audio, sound, volume, power, battery, lock, startup, autostart).

---

## 8. Verification & Completed Implementation Roadmap

### Testing Strategy (100% Headless & Isolated)

1. **`kylver_rune_surface_v1` Compositor & `memfd` Integration Tests (`kylver-compositor`, `kylver-protocol`):**
   - Headless Wayland client binds `kylver_rune_surface_manager_v1`, creates an `xdg_toplevel`, attaches a `ShmRingWriter` `memfd`, commits a `CpuPanelRuntime` frame, and verifies compositor `WindowId` mapping, `frame_done` delivery, `WindowPose` sizing, and clean cleanup on disconnect.
   - Verify unprivileged client still cannot view `kylver_shell_manager_v1`.
2. **Pure Token, Config, Keybind, Autostart & Editor Unit Tests (`kylver-tokens`, `kylver-luau`, `kylver-services`):**
   - `ThemeStore::persist_user_override` & `reset_user_overrides`, `InputConfigStore`, and `ShellConfig` backwards-compatible atomic round-trips.
   - `keybinds.toml` override resolution in `WorkflowEngine` (`kylver.chord`), `[lockscreen]` policy, conflict detection, and non-interference with custom `keybinds.luau`.
   - `editor::resolve_editor_command`, copy-on-edit, and XDG `autostart` shadow override tests in isolated `TempDir`.
3. **Offline Headless Settings UI Tests (`crates/kylver-settings/tests/headless_settings_ui.rs`):**
   - Driven by `InMemorySettingsHost` + `CpuPanelRuntime<SettingsState>` (zero D-Bus, zero Wayland display, zero GPU, zero Rune `unkeyed sibling shift` warnings):
     - All **15 pages** rendered across dark (`kylver-dark`) and light (`kylver-light`) presets, `roundness = 0.0` vs `1.0`, and both `960 × 720` and compact `760 × 520` viewports with `FontSmoothing::Off`, `commit.instance_count > 10`, and `max_seen_atlas_row() > 0`.
     - Cross-page search filtering across all 15 pages (`"touchpad"`, `"night light"`, `"wireguard"`, `"headset"`, `"microphone"`, `"charge limit"`, `"dpms"`, `"autostart"`, etc.), `"Match"` pills, and empty-state navigation hints.
     - Interactive mutation + Rune re-render suites for every domain: Appearance, Bar, Launcher, Notifications, Keybinds, Extensions, Input, Displays & Color (including edge snap, 15s revert safety banner, `"Revert Now"`, `"Keep Changes"`, Night Light Kelvin, and backlight), Network (Wi-Fi radio, secured AP connect, forget, WireGuard VPN), Bluetooth (adapter, discoverable, scan, connect/trust, two-step remove, pair), Audio (sinks/sources, `125%` over-boost, mute, per-app stream mixer, live `MicPeakSnapshot` meter), Power & Lock (profiles, `80%` charge limit, 4-stage idle pipeline, lock appearance), Startup Apps (system override, re-enable, custom add, delete user app), System, and About.
4. **Full Workspace Gate:** `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`).

### Completed Rollout

1. **Phase 1 — `kylver_rune_surface_v1` `memfd` Window Bridge (`kylver-protocol`, `kylver-compositor`):** Added `protocols/kylver-rune-surface-v1.xml`, server-side attachment onto `xdg_toplevel` `wl_surface` backed by `MemfdPanelHost`, step `5b` rendering with `WindowPose` + SDF corners + SSD, and headless compositor tests.
2. **Phase 2 — Config, Theme, Keybinds & Editor Foundations (`kylver-tokens`, `kylver-luau`, `kylver-services`, `kylver-kit`):** Sparse `ThemeStore` patch/reset, additive `ShellConfig` sections, `keybinds.toml` + `kylver.chord()`, native `editor` copy-on-edit helper, and Lucide icon catalog.
3. **Phase 3 — IPC & Shell Wiring (`kylver-protocol`, `kylver-compositor`, `kylver-shell`, `kylverctl`):** `ControlRequest::Settings`, `kylver-shell` `"settings"` `ServiceHub` IPC bridge, `shell.ui.open_settings` & Start Menu `Ctrl+,` wiring, and `[bar.layout]` zone ordering.
4. **Phase 4 — Initial 8-Page Settings App (`crates/kylver-settings`):** GPU-free `wayland_app.rs` (`xdg_toplevel` + `kylver_rune_surface_v1` + `CpuPanelRuntime`), `KylverLook` live theme sync, `ConfigWatcher`, single-instance socket, `controls.rs`, `font_picker.rs`, and core 8 pages.
5. **Phase 5 — Full 15-Page Control Center Expansion (`WP-09-6` through `WP-09-13`):** Grouped scrollable left rail (`4` sections, `15` pages), extended `KylverSettingsHost` & `"settings"` IPC bridge with zero duplicate daemons, adaptive dynamic `calloop` polling, `ConfigWatcher` coverage for `input.toml`/`monitors.toml`/`night_light.toml`/`autostart/*.desktop`, Displays & Color (with 15-second revert safety banner), Input, Audio (with `10 Hz` live mic peak meter), Network, Bluetooth, Power & Lock (with 4-stage idle pipeline), Startup Apps, refreshed Launcher/System pages, expanded `data/kylver-settings.desktop` keywords, and complete offline headless test suite.
