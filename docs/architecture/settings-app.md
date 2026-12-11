# Design Doc: Kylver Desktop Settings App (`kylver-settings`)

- **Status:** Draft for Review
- **Reference Implementation:** `../runeshell` (`crates/startmenu-app/src/settings/`, `crates/runeshell-core/src/settings_host.rs`)
- **Target Scope:** `protocols/kylver-rune-surface-v1.xml`, `kylver-tokens`, `kylver-protocol`, `kylver-kit`, `kylver-luau`, `kylver-services`, `kylver-compositor`, `kylver-shell-core`, `kylver-shell-ui`, `kylverctl`, new `crates/kylver-settings`, `data/kylver-settings.desktop`
- **Related:** [Workspace Architecture](./workspace.md), [ADR-001: Shell Boundary & In-Compositor SSD](./adr-001-shell-boundary-and-protocol.md)

---

## 1. Summary, Goals & Non-Goals

This document specifies **Kylver Settings** (`kylver-settings`), a standalone, **GPU-free** native Rune UI Wayland application for `kylver-de` modeled visually and functionally on `../runeshell`'s Strata-inspired left-rail Unified Shell Settings window.

### Goals

1. **Standalone GPU-Free App via the `memfd` Bridge:** Run `kylver-settings` as a normal compositor-managed `xdg_toplevel` window (`app_id = "org.kylver.Settings"`, `960 × 720` default, movable, resizable, tileable, native Kylver Rune SSD, visible in `Mod+O` overview) while rendering 100% GPU-free through a lightweight unprivileged `memfd` Rune surface protocol (**`kylver_rune_surface_v1`**) backed by the compositor's existing `MemfdPanelHost`.
2. **Visual Parity with RuneShell:** Match RuneShell's exact two-pane left-rail layout (`250px` rail, global cross-page search with `"Match"` pills, uppercase section headings, grouped cards with `1px` row dividers, indented sub-rows, override indicators, and Strata-style native Rune controls).
3. **Exact Live Theme Fidelity:** Derive 100% of colors, surfaces, borders, typography, font scale, parametric corner roundness (`0–200%`), transparency, frosted-glass blur, unfocused window dimming, and motion directly from `kylver-de`'s active `SemanticTokens` (`crates/kylver-tokens/src/tokens.rs`) via `KylverLook` (`crates/kylver-kit/src/look.rs`), updating live without restart whenever the theme changes externally or from within Settings.
4. **Broad Functional Parity + Declarative Keybind Rebinding:** Configure **Appearance**, **Bar**, **Launcher**, **Notifications**, **Keybinds**, **Extensions & Scripts**, **System & Integrations**, and **About & Diagnostics**. Support interactive chord rebinding for standard desktop actions (`keybinds.toml`) without allowing programmatic handler redefinition in the GUI.
5. **Clean Programmatic `.luau` Editor Handoff:** Keep programmatic `.luau` scripting (fancy keybind/workflow logic, tiling layout algorithms, custom decoration code, and extension source) out of scope for GUI forms, offering 1-click **"Open in Editor"** actions with safe copy-on-edit from `/usr/share/kylver/` into `~/.config/kylver/`.

### Non-Goals

- Programmatic redefinition of what keybinds do (conditional Lua handlers, layout-specific macros, chained multi-action scripts) — handled by opening `keybinds.luau` in a text editor.
- Display/monitor resolution, scale, rotation, or arrangement configuration — left solely in the `kylver.monitor` bar popup for now.
- Embedded `.luau` code editing, syntax highlighting, or complex nested `ObjectList` schema builders.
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
   - Connects over standard `WAYLAND_DISPLAY` — **zero Vulkan, zero `wgpu`, zero EGL, zero `winit`** (instant `<15 ms` launch, minimal RAM/VRAM).
   - Creates a standard `wl_surface` + `xdg_surface` + `xdg_toplevel` (`app_id = "org.kylver.Settings"`, title `"Kylver Settings"`, requests SSD via `zxdg_decoration_manager_v1`).
   - Binds `kylver_rune_surface_manager_v1` and calls `attach_surface(wl_surface)` → receives `kylver_rune_surface_v1`.
   - Runs a `calloop` + `wayland-client` event loop using `CpuPanelRuntime<SettingsState>` (`crates/kylver-shell-core/src/panel_runtime.rs`: `FontSmoothing::Off`, `ShmRingWriter`, incremental `R8` glyph atlas), handling standard `wl_seat` pointer/keyboard/scroll, `wl_data_device` clipboard, `zwp_text_input_v3` IME, `wp_fractional_scale_v1`, and `xdg_toplevel::configure(w, h, states)` (tracking `Activated` state for live unfocused transparency).
   - On each frame, writes 128-byte `rune::render::Instance` records + dirty `R8` glyph atlas rows into the `memfd` ring, calls `kylver_rune_surface_v1.commit_frame(...)`, updates `xdg_surface::set_window_geometry(0, 0, w, h)`, and calls `wl_surface::commit()`.
2. **Compositor (`kylver-compositor`):**
   - `new_toplevel` tracks the window identically to any Wayland app (`WindowId`, `WindowPose`, tiling/floating, Rune SSD, `Mod+O` overview, Alt+Tab, workspace slide).
   - On `wl_surface::commit`, `resolve_committed_surface_size` in `crates/kylver-compositor/src/state.rs` already honors `xdg_surface::set_window_geometry` without requiring a `wl_buffer` (and falls back cleanly to `(logical_width, logical_height)` from `commit_frame`).
   - During GPU sync, `MemfdPanelHost` renders the attached `kylver_rune_surface_v1` ring (keyed by an internal `PanelId`) into a zero-copy `DmaBuf` or `Offscreen` `GlesTexture` — reusing 100% of the existing `kylver-gpu` pipeline.
   - In `crates/kylver-compositor/src/backend/render.rs` step `5b`, if `win_id`'s `wl_surface` has a `kylver_rune_surface_v1` backing, the compositor submits that `GlesTexture` through the **exact same** `WindowPose` transform, `client_radii` SDF rounded-corner shader, `pose.opacity`, `clip_rect`, and Rune SSD overlay pass as regular client buffers (and honors `PanelGlassSpec` when translucent).
   - Pointer hit-testing uses `WindowPose.rect` (`kylver-core` inverse hit-test), so hover, drag, wheel, resize, and keyboard focus work identically to any normal Wayland window.
3. **Important Scope Caveat:**
   - Because `kylver_rune_surface_v1` is a Kylver compositor extension, `kylver-settings` requires running under `kylver` (including nested `mise run dev` and headless integration tests). Launching it on a non-Kylver compositor exits cleanly with an actionable error message (`"kylver-settings requires the kylver compositor (kylver_rune_surface_v1)"`).
   - **Bonus:** Any future first-party Kylver desktop app gets this exact same GPU-free `memfd` `xdg_toplevel` runtime for free.

### 2.3 System Architecture & Live Sync Flow

```mermaid
flowchart LR
    subgraph App["kylver-settings (Standalone GPU-Free Wayland xdg_toplevel App)"]
        UI["SettingsState + 8 Pages\n(KylverLook + Controls)"]
        RT["CpuPanelRuntime\n(FontSmoothing::Off + ShmRingWriter)"]
        Host["LiveSettingsHost\n(impl KylverSettingsHost)"]
        Watch["notify Watcher\n(theme.toml, shell.toml, keybinds.toml, pins.toml)"]
        Single["Single-Instance Socket\n($XDG_RUNTIME_DIR/kylver-settings.sock)"]
        UI <--> Host
        UI --> RT
        Watch --> UI
        Single --> UI
    end

    subgraph Disk["User Config (~/.config/kylver/)"]
        ThemeToml["theme.toml + themes/*.toml"]
        ShellToml["shell.toml"]
        KeysToml["keybinds.toml"]
        PinsToml["pins.toml"]
        LuauFiles["workflows/ · layouts/\ndecorations/ · extensions/"]
    end

    subgraph Comp["kylver Compositor"]
        RuneProto["kylver_rune_surface_v1\n(MemfdPanelHost -> WindowPose + SSD)"]
        CompIPC["Unix Control Socket\n(kylver.sock)"]
        CompTheme["ThemeWatcher + SSD + Portal"]
        CompWF["WorkflowEngine\n(keybinds.luau + keybinds.toml)"]
    end

    subgraph Shell["kylver-shell (GPU-Free Daemon)"]
        SvcHub["ServiceHub\n(Config, Theme, Notif, Idle, Pins)"]
        ExtMgr["ExtensionManager\n(Luau Extensions)"]
    end

    Editor["User Text Editor\n($VISUAL / $EDITOR / xdg-open)"]

    RT -- "memfd ring + commit_frame\n(over WAYLAND_DISPLAY)" --> RuneProto
    Host -- "Atomic TOML writes" --> ThemeToml
    Host -- "Atomic TOML writes" --> ShellToml
    Host -- "Atomic TOML writes" --> KeysToml
    Host -- "Atomic TOML writes" --> PinsToml
    Host -- "ControlRequest JSON-line" --> CompIPC
    Host -- "Copy-on-edit + detached spawn" --> Editor
    Editor -- "Save triggers inotify" --> LuauFiles

    ThemeToml -- "inotify" --> CompTheme
    ThemeToml -- "inotify" --> Watch
    ShellToml -- "inotify" --> SvcHub
    ShellToml -- "inotify" --> Watch
    KeysToml -- "inotify" --> CompWF
    KeysToml -- "inotify" --> Watch
    CompIPC -- "kylver_shell_v1\n(shell_command / theme_changed)" --> Shell
    LuauFiles -- "inotify" --> ExtMgr
    LuauFiles -- "inotify" --> CompWF
```

### 2.4 Single-Instance & Entry Points

All launch vectors converge on a single `org.kylver.Settings` window:

- **Single-instance coordination:** On startup, `kylver-settings [page]` checks `$XDG_RUNTIME_DIR/kylver-settings.sock`. If active, it sends `{"op": "focus", "page": "<slug>"}` and exits `0`; the running instance refreshes snapshots, switches pages, and requests compositor focus via `ControlRequest::WindowFocus` (or `kylver` focuses the `org.kylver.Settings` window directly).
- **Entry points:**
  - CLI: `kylver-settings [appearance|bar|launcher|notifications|keybinds|extensions|system|about]`
  - Control CLI: `kylverctl settings [page]` (`ControlRequest::Settings { page }`)
  - Start Menu: `Ctrl+,`, `"Settings"` root entry, and `data/kylver-settings.desktop` (searchable & pinnable)
  - Shell extensions: `shell.ui.open_settings(page?)` (already invoked by `extensions/kylver.notifications/init.luau`)
  - Keybind: default `Mod+Comma` bound to `kylver.action.open_settings()` in `workflows/keybinds/keybinds.luau` (rebindable via `keybinds.toml`)

---

## 3. Visual Design & Exact Theme Parity Specification

### 3.1 Window Shell & Structural Layout

Matches RuneShell's `crates/startmenu-app/src/settings/mod.rs` down to exact spacing, radii, and hierarchy:

```text
┌─────────────────────────┬──────────────────────────────────────────────────────┐
│  250px Left Rail        │  Top Header Bar (pl:24 pr:12 py:12, 1px bottom)      │
│  fill: surface.raised   │  [Active Page Title (700)]               [× 28×28]   │
│  right: 1px border      ├──────────────────────────────────────────────────────┤
│                         │  Scrollable Page Body (px:32 pt:24 pb:40)            │
│  KYLVER SETTINGS        │  [Optional Status / Save Error Banner]               │
│  ┌───────────────────┐  │                                                      │
│  │ 🔍 Search all...  │  │  SECTION HEADING (11pt, 700, tracking 1.5, muted)    │
│  └───────────────────┘  │  ┌────────────────────────────────────────────────┐  │
│                         │  │ Row Title (600) [•]           [Control Widget] │  │
│  [🎨 Appearance     ]   │  │ Secondary muted description wrapping cleanly   │  │
│  [🖥  Bar            ]   │  ├────────────────────────────────────────────────┤  │
│  [⊞  Launcher       ]   │  │   ↳ Indented Sub-Row          [Slider + 72px]  │  │
│  [🔔 Notifications  ]   │  │     Dependent sub-setting description          │  │
│  [⌨  Keybinds       ]   │  └────────────────────────────────────────────────┘  │
│  [🧩 Extensions     ]   │                                                   ┃  │
│  [🎚  System         ]   │                                    4→8px ScrollBar ┃  │
│  [ⓘ  About          ]   │                                                      │
└─────────────────────────┴──────────────────────────────────────────────────────┘
```

| Layout Element | Exact Dimension / Metric | Notes |
| :--- | :--- | :--- |
| Default Window Size | `960 × 720` logical px | Resizable; min recommended `760 × 520` |
| Left Rail Width | `250px` fixed | `pt(space.xl)`, `gap(space.lg)`, right `1px panel_border` |
| Rail Header | `"KYLVER SETTINGS"` | `section_heading_font`, `px(space.lg + 10.0)` |
| Rail Search Input | Full rail width (`px(space.lg)`) | Placeholder `"Search all settings"`; live cross-page filter |
| Nav Button | `min_h: 46px`, `px: 11`, `py: 7`, `gap: 10`, `radius: round(8.0)` | `18px` Lucide icon + title (`600`) + subtitle (`small`); active fill `alpha(accent, 0.14)`, hover `alpha(accent, 0.18)`; during search: `"Match"` accent badge pill on matching pages, `0.45` opacity on non-matching pages |
| Main Topbar | `pl: 24`, `pr: 12`, `py: 12`, bottom `1px panel_border` | `page_title_font` (`weight: 700`) + `28×28` close button (`IconName::Close`, `18px`) |
| Page Body | `px: 32`, `pt: 24`, `pb: 40` | Bounded vertical scroll + `kylver-kit::ScrollBar` (`edge: 2.0`, `ends: 4.0`, `4px` rest → `scrollbar_hover_width` hover) |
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

Ported directly from RuneShell's `controls.rs` and `font_picker.rs` onto `KylverLook`, plus one new control for declarative keybind capture:

- **Switch (`switch_control`):** `46 × 24` track, `20 × 20` thumb (`2px` inset), spring motion, `radius = look.round(24.0).min(12.0)`.
- **Segmented Toggles (`segmented_toggles`):** Rounded rail (`fill.muted`, `1px control_border`) with active segment tinted `alpha(accent, 0.18)` and `border_accent` outline.
- **Slider + Numeric Field (`slider_field_el`):** `176px` slider with snap points (`0.0`, `1.0×`) paired with a `72px` direct-edit `NumberFieldState` box with unit suffix (`%`, `px`, `×`) and blur-commit.
- **Numeric Stepper (`number_field_el` / `keyed_number_stepper`):** Numeric box with `-` / `+` buttons, wheel stepping, min/max clamping, and unit suffix.
- **Choice Menu (`choice_menu`):** Anchored `rune_kit::popover` dropdown rendered into `menu_layer`, outside-click & `Esc` dismiss.
- **Searchable Font Picker (`FontPickerState`):** `260px` popover, `320px` max height, `32px` virtualized rows, async background font discovery, keyboard navigation, `"Default"` option first.
- **Theme Library List (`ThemeLibrary`):** `"THEME LIBRARY"` toolbar + `190px` search + `All / Light / Dark` filter over a `max_h(296.0)` rounded bordered scroll viewport; each row renders an `82 × 30` 4-pill palette swatch (`accent`, `danger`, `warning`, `muted` on `surface.base`), name, optional `"Custom"` pill, `LIGHT`/`DARK` tag, and check icon.
- **Keybind Capture Pill (`keybind_capture_button`):** Styled keycap button displaying the current chord (e.g. `Mod + Space`). Clicking enters recording mode (`"Press keys…"` with accent focus ring); pressing a valid modifier+key chord commits it (with inline conflict warning if already bound to another action), `Esc` cancels recording, `Backspace` unbinds (optional), and an adjacent reset icon restores the default chord when overridden.
- **Action / Icon Buttons, Badge Pills (`Accent` / `Muted` / `Danger`), Removable Chips, and Status/Error Banners.**

---

## 4. Information Architecture & Page-by-Page Specification

Eight left-rail navigation pages (RuneShell's 7 domains plus a clean, focused **Keybinds** page for declarative chord rebinding; display config intentionally kept in the `kylver.monitor` bar popup):

| # | Page Slug | Rail Title | Rail Subtitle | Icon | Primary Backing Store / IPC |
| :--- | :--- | :--- | :--- | :--- | :--- |
| 1 | `appearance` | **Appearance** | Theme, font, roundness, glow | `Palette` | `~/.config/kylver/theme.toml`, `shell.toml` |
| 2 | `bar` | **Bar** | Edge, background, 5-zone layout | `Monitor` | `~/.config/kylver/shell.toml`, `kylver` IPC |
| 3 | `launcher` | **Launcher** | StartMenu, Omacast, pins | `Launcher` | `~/.config/kylver/shell.toml`, `pins.toml` |
| 4 | `notifications` | **Notifications** | Anchor, decks, timeouts, rules | `Bell` | `~/.config/kylver/shell.toml`, `kylver-shell` IPC |
| 5 | `keybinds` | **Keybinds** | Shortcut chords & `keybinds.luau` | `Keyboard` | `~/.config/kylver/keybinds.toml`, `kylver` IPC |
| 6 | `extensions` | **Extensions & Scripts** | Luau plugins, layouts, decorations | `Code` | `shell.toml`, `kylver-shell` IPC, Text Editor |
| 7 | `system` | **System & Integrations** | Idle, power, editor, IPC | `Sliders` | `shell.toml`, `IdleService`, `kylver` IPC |
| 8 | `about` | **About** | Versions, paths, diagnostics | `Info` | Live snapshots, Text Editor, Reload/Reset |

### Page 1: Appearance (`appearance`)

| Section | Setting Row | Control | Range / Options | Persistence Target |
| :--- | :--- | :--- | :--- | :--- |
| **THEME** | Current theme | `82×30` 4-pill swatch + name + `"Edit theme.toml"` icon button | Live active theme | Read-only + Editor launch |
| | Theme Library | Search (`190px`) + `All / Light / Dark` + scrollable swatch cards (`max_h: 296px`) | 6 built-in presets + `~/.config/kylver/themes/*.toml` + `/usr/share/kylver/themes/*.toml` | `theme.toml` `preset = "<slug>"` |
| | Desktop wallpaper | Filename readout + fit mode (`Cover / Contain / Stretch / Center`) + `"Open Picker"` + `"Clear"` | `WallpaperFit` | `wallpapers.toml` via `WallpaperCommand` |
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

### Page 3: Launcher (`launcher`)

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **LAUNCHER LAYOUT & POSITIONING** | Launcher style | Segmented toggles | `StartMenu / Omacast` | `shell.toml` `[launcher] layout` |
| | Pinned items display | Segmented toggles | `Tiles / List` | `shell.toml` `[launcher] pinned_layout` |
| | Show open windows | Switch | `bool` | `shell.toml` `[launcher] show_open_windows` |
| | Max recent files | Stepper | `0–50`, step `1` | `shell.toml` `[launcher] max_recent` |
| | Automatic top inset from bar | Switch | `bool` | `shell.toml` `[launcher] top_inset_auto` |
| | Custom top inset *(indented)* | Stepper | `0–120 px`, step `1px` | `shell.toml` `[launcher] top_inset_px` |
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

Focused exclusively on **declarative key-chord rebinding** for built-in actions; programmatic handler redefinition stays in `keybinds.luau` via the text editor.

| Section | Rows | Control | Notes |
| :--- | :--- | :--- | :--- |
| **SHELL & APPS** | Toggle Launcher (`Mod+Space`), Open Terminal (`Mod+Return`), Open Settings (`Mod+Comma`), Wallpaper Picker (`Mod+Shift+W`), Next Wallpaper (`Mod+Ctrl+Space`), Screenshot Overlay (`Print` / `Mod+Shift+S`), Toggle Recording (`Mod+Shift+R`) | `keybind_capture_button` + accent override dot + per-row Reset icon | Clicking captures a new chord; inline warning badge if chord collides with another binding |
| **WINDOWS & LAYOUT** | Close Focused Window (`Mod+W`), Toggle Overview (`Mod+O`), Toggle Floating (`Mod+F`), Toggle Fullscreen (`Mod+Shift+F`), Focus Next (`Mod+Tab`), Focus Previous (`Mod+Shift+Tab`), Swap Master (`Mod+Shift+Return`), Focus Floating/Tiling (`Mod+Shift+Space`), Resize Step (`resize_step_px` stepper, `16–160 px`) | `keybind_capture_button` + Reset icon; stepper for `resize_step_px` | Rebinds chord only — underlying Luau handler behavior is untouched |
| **WORKSPACES & SESSION** | Previous Workspace (`Mod+Minus`), Workspace Up/Down (`Mod+PageUp` / `Mod+PageDown`), Quit Session (`Mod+Shift+E`) | `keybind_capture_button` + Reset icon | Numbered workspace `Mod+1..9` / `Mod+Shift+1..9` shown as compact modifier-prefix selector or read-only summary |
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
| **INSTALLED SHELL EXTENSIONS** | Master list of discovered `.luau` shell extensions (`kylver.audio`, `kylver.clock`, `kylver.capture`, `kylver.monitor`, `kylver.network`, `kylver.notifications`, `kylver.osd`, `kylver.perf`, `kylver.power`, `kylver.tray`, `kylver.wallpaper-picker`, `kylver.workspaces`, + user extensions) | Per-row: select highlight, name + version + health badge (`Active` / `Disabled` / `Error`), collapsible Luau traceback box on error, `"Edit .luau"` icon button, `"Reload"` icon button, Enable/Disable switch | Clicking `"Edit .luau"` safely copies bundled extension to `~/.config/kylver/extensions/<id>/` if needed and opens `init.luau` |
| **`<SELECTED EXTENSION>` SETTINGS** | Simple manifest `settings_schema` fields for the selected extension | Native controls for `Bool`, `Int`, `Float`, `Enum`, `String`, `StringList`. Complex/programmatic behavior is directed to `"Open extension in Editor"` | Persisted in `shell.toml` `[extensions.settings.<id>]` and pushed live via `ExtensionManager::on_config_changed` |

### Page 7: System & Integrations (`system`)

*(Display/monitor configuration is intentionally left in the `kylver.monitor` bar popup.)*

| Section | Setting Row | Control | Range / Options | Persistence / IPC |
| :--- | :--- | :--- | :--- | :--- |
| **IDLE & POWER** | Stay awake (inhibit idle) | Switch | Live `IdleService` toggle | `~/.local/state/kylver/indicators/stay-awake` + `org.freedesktop.ScreenSaver` |
| | Screensaver / dim timeout | Stepper | `0–3600 s`, step `15s` (`0` disables) | `shell.toml` `[idle] screensaver_secs` |
| | Screen lock timeout | Stepper | `0–7200 s`, step `30s` (`0` disables) | `shell.toml` `[idle] lock_secs` |
| **EDITOR & INTEGRATIONS** | Preferred text editor | Text field (`placeholder: "Auto ($VISUAL / $EDITOR / xdg-open)"`) + detected-editor hint badge | Blank = auto-detect | `shell.toml` `[general] editor` |
| | Active compositor IPC socket | Middle-truncated path + `Connected` / `Offline` badge | Read-only | `default_socket_path()` |
| | XDG Desktop Portal sync | Read-only status badge (`Dark` / `Light` + accent hex) | Mirrors `org.freedesktop.portal.Settings` | `CompositorSnapshot` / `SemanticTokens` |

### Page 8: About & Diagnostics (`about`)

| Section | Row / Content | Controls |
| :--- | :--- | :--- |
| **IDENTITY CARD** | `54×54` rounded logo box (`IconName::KylverLogo`, `30px`) + `"Kylver · Desktop Settings"` + version accent pill + stack summary (`kylver-de <ver> · Smithay · Vulkan/wgpu · Rune memfd Bridge · Luau VM`) | Read-only |
| **EXTENSION DIAGNOSTICS** | Installed `.luau` extensions summary | `N active` (Accent), `N disabled` (Muted), `N errors` (Danger/Muted) badge pills |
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
| Bar position, chrome, 5-zone widget order, launcher, notifications, idle | `shell.toml` | **Yes** (Bar / Launcher / Notifications / System) | `"Edit shell.toml"` on About |
| Standard keybind chords & resize step | `keybinds.toml` | **Yes** (Keybinds page chord capture) | `"Edit keybinds.toml"` on About |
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

### 6.1 Additive `kylver-tokens` (`theme.toml`) Extensions

All new fields carry `#[serde(default)]` for backwards compatibility:

- `[effects]` additions: `glow_enabled: Option<bool>`, `bar_glow: bool`, `shadow_enabled: Option<bool>`, `bar_shadow: bool`, `panel_border: bool`, `bar_border: bool` (decoupling toggling glow/shadow off from erasing the user's preferred blur/spread values).
- New `ThemeStore` methods:
  - `persist_user_override(&self, patch: &ThemeOverride) -> Result<(), TokenError>` (merges non-`None` sparse fields atomically without clobbering unrelated user keys).
  - `reset_user_overrides(&self) -> Result<(), TokenError>` (keeps active `preset`, clears sparse overrides).

### 6.2 Additive `kylver-services` (`shell.toml`) Extensions

Extending `ShellConfig` (`crates/kylver-services/src/config.rs`) with `#[serde(default)]` sections:

- `[general]`: `editor: Option<String>`
- `[bar]`: `floating_margin_x: f32`, `floating_margin_y: f32`, `fullscreen_passthrough: bool`, `display_cutouts_enabled: bool`, `layout: Option<BarLayoutConfig>` (`left`, `center_begin`, `center`, `center_end`, `right`)
- `[launcher]`: `pinned_layout: PinnedLayout` (`tiles` | `list`), `top_inset_auto: bool`, `top_inset_px: f32`, `backdrop_dim: u8`
- `[scrollbars]`: `expand_on_hover: bool`, `hover_width: u32` (`6..=24`, default `8`)
- `[notifications]`: `NotificationsConfig` (reuses existing `kylver_services::notifications::NotificationsConfig`)
- `[idle]`: `IdleConfig { screensaver_secs: u64, lock_secs: u64 }`
- `[extensions]`: `disabled: Vec<String>`, `settings: BTreeMap<String, toml::Table>`

### 6.3 Keybind Override Store (`~/.config/kylver/keybinds.toml`)

Small pure data module in `kylver-luau` (or `kylver-core` / `kylver-services`):

- `KeybindOverrides { resize_step_px: Option<i32>, bindings: BTreeMap<String, String> }`
- Atomic load/save + `KeyChord::parse` validation + conflict detection across active bindings.
- Watched by `kylver-compositor` alongside `workflows/` so saves immediately reload `WorkflowEngine`.

### 6.4 Decoupled Host Trait (`KylverSettingsHost`)

All UI pages interact exclusively through `Arc<dyn KylverSettingsHost>` (`LiveSettingsHost` in production, `InMemorySettingsHost` in headless tests), covering:

- Theme snapshots, catalog, preset switch, sparse override patch, reset
- `ShellConfig` read/update, `PinStore` read/unpin, launcher refresh
- Keybind descriptors (action ID, category, label, default chord, current chord, override status), chord update, reset, `resize_step_px`
- Compositor IPC: status, bar visibility, workspace layout, decoration packs, wallpaper fit/clear/picker, workflow/decoration reload
- Shell IPC (`target = "settings"`): `list-extensions`, `set-extension-enabled`, `reload-extension`, `update-extension-setting`, `notifications-status`, `set-dnd`, `send-test-notification`, `set-stay-awake`, `bar-state`
- Luau config discovery & `open_in_editor(&EditorTarget)`
- Diagnostics, `reload_all`, `reset_defaults(page)`, `resolve_font_families`

### 6.5 Protocol & CLI Additions

- **`protocols/kylver-rune-surface-v1.xml`** + `kylver-protocol` client/server bindings (`kylver_rune_surface_v1`).
- **`ControlRequest::Settings { page: Option<String> }`** + **`ControlRequest::WorkflowReload`** (or extending `ShellReload` / `ReloadAll`) + **`kylverctl settings [page]`**.
- **`kylver-shell`** `"settings"` `shell_command` handler (over existing `ControlRequest::ShellDispatch` — zero `kylver_shell_v1` XML changes needed).

---

## 7. Crate & Module Structure

Preserves all 5 workspace layering invariants (`unsafe_code = "deny"`, `kylver-shell` and `kylver-settings` both 100% GPU-free, `kylverctl` tiny):

```text
protocols/
└── kylver-rune-surface-v1.xml        # Unprivileged memfd Rune surface protocol for xdg_toplevel apps

crates/kylver-settings/               # Layer 4 — Standalone GPU-Free Settings App & UI Library
├── Cargo.toml                        # Deps: kylver-tokens, kylver-protocol (client), kylver-kit,
│                                     #       kylver-services, kylver-shell-core (CpuPanelRuntime),
│                                     #       rune, rune-kit, wayland-client, wayland-protocols,
│                                     #       calloop, calloop-wayland-source, notify, clap, serde_json
└── src/
    ├── main.rs                       # Thin CLI + single-instance socket + Wayland calloop runner
    ├── lib.rs                        # Public exports & run_settings()
    ├── wayland_app.rs                # GPU-free xdg_toplevel + kylver_rune_surface_v1 + wl_seat host
    ├── host.rs                       # KylverSettingsHost trait, LiveSettingsHost, InMemorySettingsHost
    ├── instance.rs                   # Single-instance Unix socket + live focus/navigate messaging
    ├── watcher.rs                    # Live notify watcher for theme.toml, shell.toml, keybinds.toml, pins.toml
    ├── state.rs                      # SettingsState, SettingsPage, poll(), handle_key(), search
    ├── view.rs                       # Root window, left rail, topbar, banners, scroll viewport
    ├── controls.rs                   # Switch, segmented, slider+field, stepper, choice_menu, keybind_capture, cards
    ├── font_picker.rs                # Searchable virtualized Rune font family popover
    └── pages/
        ├── mod.rs
        ├── appearance.rs             # Theme library, swatches, wallpaper, decoration, fonts, shape, glass, effects
        ├── bar.rs                    # Edge, background, floating margins, toggles, 5-zone builder
        ├── launcher.rs               # StartMenu/Omacast, pinned layout, inset, pins.toml, reload
        ├── notifications.rs          # D-Bus badge, test toast, anchor, decks, timeouts, behavior, muted pills
        ├── keybinds.rs               # Declarative chord capture, conflict checks, keybinds.luau editor button
        ├── extensions.rs             # Layouts/decorations editor handoff + shell extension list & scalar schema UI
        ├── system.rs                 # Idle/stay-awake, preferred editor, IPC & portal diagnostics
        └── about.rs                  # Identity card, extension health pills, config paths w/ editor buttons, maintenance
```

Supporting file:

- `data/kylver-settings.desktop` (`StartupWMClass=org.kylver.Settings`, `Exec=kylver-settings`, `Categories=Settings;DesktopSettings;`).

---

## 8. Verification & Phased Implementation Roadmap

### Testing Strategy (100% Headless & Isolated)

1. **`kylver_rune_surface_v1` Compositor & `memfd` Integration Tests (`kylver-compositor`, `kylver-protocol`):**
   - Headless Wayland client binds `kylver_rune_surface_manager_v1`, creates an `xdg_toplevel`, attaches a `ShmRingWriter` `memfd`, commits a `CpuPanelRuntime` frame, and verifies compositor `WindowId` mapping, `frame_done` delivery, `WindowPose` sizing, and clean cleanup on disconnect.
   - Verify unprivileged client still cannot view `kylver_shell_manager_v1`.
2. **Pure Token, Config, Keybind & Editor Unit Tests (`kylver-tokens`, `kylver-luau`, `kylver-services`):**
   - `ThemeStore::persist_user_override` & `reset_user_overrides` atomic round-trips.
   - `ShellConfig` backwards-compatible TOML parsing & atomic persistence.
   - `keybinds.toml` override resolution in `WorkflowEngine` (`kylver.chord`), conflict detection, and non-interference with custom `keybinds.luau`.
   - `editor::resolve_editor_command` (custom editor, `$VISUAL`, `$EDITOR` TUI terminal wrapping, GUI fallback, `xdg-open`) and copy-on-edit in `TempDir`.
3. **Headless Settings UI Tests (`crates/kylver-settings`):**
   - Driven by `InMemorySettingsHost` + `CpuPanelRuntime<SettingsState>`:
     - Cross-page search filtering, `"Match"` pills, empty-state navigation hints.
     - Live theme switches updating `KylverLook` colors, polarity, roundness, transparency, and font families.
     - Bar 5-zone add/move/reorder/remove and duplicate prevention.
     - Notification anchor, timeout clamping, DND, and muted-app chip removal.
     - Keybind capture recording, conflict warning, reset, and `"Open keybinds.luau in Editor"` dispatch.
     - Extension toggle, reload, traceback expand, scalar schema updates, and copy-on-edit editor launch.
4. **Full Workspace Gate:** `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`).

### Phased Rollout

1. **Phase 1 — `kylver_rune_surface_v1` `memfd` Window Bridge (`kylver-protocol`, `kylver-compositor`):** Add `protocols/kylver-rune-surface-v1.xml`, wire server-side attachment onto `xdg_toplevel` `wl_surface` backed by `MemfdPanelHost`, render through step `5b` of `render.rs` with `WindowPose` + SDF corners + SSD, add headless compositor tests.
2. **Phase 2 — Config, Theme, Keybinds & Editor Foundations (`kylver-tokens`, `kylver-luau`, `kylver-services`, `kylver-kit`):** Sparse `ThemeStore` patch/reset + explicit effect toggle flags, additive `ShellConfig` sections, `keybinds.toml` + `kylver.chord()` in `workflows/keybinds/keybinds.luau`, native `editor` copy-on-edit helper, missing Lucide icons.
3. **Phase 3 — IPC & Shell Wiring (`kylver-protocol`, `kylver-compositor`, `kylver-shell`, `kylverctl`):** `ControlRequest::Settings`, `kylver-shell` `"settings"` command handler, `shell.ui.open_settings` & Start Menu `Ctrl+,` wiring, `[bar.layout]` zone ordering in `LuauBarExtensions`.
4. **Phase 4 — `kylver-settings` App & All 8 Pages (`crates/kylver-settings`, `data/kylver-settings.desktop`):** GPU-free `wayland_app.rs` (`xdg_toplevel` + `kylver_rune_surface_v1` + `CpuPanelRuntime`), `KylverLook` live theme sync + `notify` watcher, single-instance socket, `controls.rs`, `font_picker.rs`, all 8 pages, and full headless + integration test suite.
