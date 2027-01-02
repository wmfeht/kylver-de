# kylver-de

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A unified Wayland desktop environment for Linux built around its own compositor in Rust.

Instead of stitching together a standalone compositor, status bar, launcher, notification daemon, lock screen, settings panels, and shell scripts from separate projects, Kylver ships them as one cohesive stack. Windows, animations, themes, displays, audio, and system dialogs share one design language and work together out of the box.

<p align="center">
  <a href="docs/screenshots/tiling.webp"><img src="docs/screenshots/tiling.webp" width="49%" alt="Tokyo Night: Neovim and Fastfetch tiled side by side in Master Stack over a neon city street"></a>
  <a href="docs/screenshots/calendar.webp"><img src="docs/screenshots/calendar.webp" width="49%" alt="Retro 82: floating bar and calendar over the Industrial Moon skyline"></a><br>
  <a href="docs/screenshots/floating.webp"><img src="docs/screenshots/floating.webp" width="49%" alt="Nord: a floating image viewer showing a fjord over Strata’s wallpaper grid in 10xer mode"></a>
  <a href="docs/screenshots/dwindle.webp"><img src="docs/screenshots/dwindle.webp" width="49%" alt="Gruvbox: Zed beside stacked Fastfetch and shell terminals in the Dwindle layout over red rock cliffs"></a><br>
  <a href="docs/screenshots/workspace.webp"><img src="docs/screenshots/workspace.webp" width="49%" alt="Master Stack with Zed editing the Kylver README beside OpenCode, btop, and Kylver Settings"></a>
  <a href="docs/screenshots/overview.webp"><img src="docs/screenshots/overview.webp" width="49%" alt="Kylver overview with window thumbnails grouped by workspace and two apps in the stash"></a>
</p>

> **Early alpha · Requirements:** 64-bit Linux (`x86_64` or `aarch64`), Wayland (with XWayland for X11 apps), and a Vulkan-capable GPU (no GLES/EGL fallback). Kylver is daily-driver capable for enthusiasts, but still iterating rapidly—expect occasional rough edges and evolving configuration.

## Features

- **Per-workspace & hot-pluggable layouts** — Switch any workspace independently between built-in `master`, `dwindle`, `floating`, and `scroll` (horizontal columns with tabs and preset widths) layouts—or drop in hot-pluggable `.luau` custom window layouts that reload live. Window chrome adapts automatically (titlebars when floating, tab strips when stacked, clean borders when tiled) with fluid animations.
- **A complete built-in shell** — 5-zone status bar with per-widget popups, centered Start Menu launcher (apps, open windows, streaming file search, inline calculator, command runner, and item hiding), notifications & Do Not Disturb, native OSDs, clipboard history, emoji/theme/wallpaper pickers, native lock screen, and system authentication and screen-share dialogs.
- **Minimized windows and Floating dock** — Minimized windows stay on their workspace. Restore them from Overview, the launcher’s window search, or the dock on Floating.
- **Global Overview (`Mod+O`) & Window Stash (`Mod+S`)** — Zoom out across every workspace with fuzzy search. Stash windows onto a quiet shelf in Overview instead of toggling a hidden overlay workspace—they stay out of your workspace rotation until you pull the one you want back into your current workspace.
- **Integrated Settings app (`Mod+,`)** — A native, themed system control panel for configuring your desktop and hardware, with all changes persisted to clean dotfiles under `~/.config/kylver/` for easy editing, backup, and version control.
- **Displays, HDR & color that work cleanly** — Mix SDR and HDR windows on the same desktop with per-window live tuning (`Mod+H`), per-monitor ICC/ICM profiles, and built-in display calibration.
- **Built-in screen capture** — Take region or window screenshots (saving simultaneous SDR and HDR copies on HDR displays), pick colors, or record SDR and HDR10 video without third-party helpers.
- **Extensible theme sync & Luau plugins** — One theme drives the whole desktop, with extensible opt-in `.luau` sync plugins for third-party applications (17 bundled), plus sandboxed Luau plugins for layouts, decorations, bar widgets, search providers, and keybinds.

## Installation

> **Note:** Dedicated installation and upgrade flows are still in progress. Instructions in this section will expand once packaging and upgrades settle.

- **Pre-release package:** [`v0.1.0-alpha.1`](https://github.com/wmfeht/kylver-de/releases/tag/v0.1.0-alpha.1) provides a prebuilt Arch Linux `x86_64` package (`kylver-de-0.1.0.alpha.1-1-x86_64.pkg.tar.zst`) with `SHA256SUMS`.
- **Arch Linux & Omarchy script:** An early installer is available in [`install.sh`](install.sh) (`./install.sh --dry-run` to preview, `--from-source` to build locally, `--uninstall` to revert).
- **Try safely from source (nested window):** On any Linux system with a Vulkan GPU, Wayland/DRM/PAM/PipeWire development libraries (see [CONTRIBUTING.md](CONTRIBUTING.md) for package lists), and [mise](https://mise.jdx.dev/):

```bash
mise install
mise run dev      # launches a nested compositor window (Alt also acts as Mod; Alt+Shift+E quits)
```

For local user installs or local Arch packaging from a checkout, see `mise run install-local`, `mise run pkg:arch`, and `mise run install-destdir` in [`mise.toml`](mise.toml).

## Usage & Integration Guide

### Starting a Session & Health Check

- **Display manager:** After a system package install, select **Kylver** in GDM, SDDM, or greetd (`/usr/share/wayland-sessions/kylver.desktop`).
- **Linux TTY:** Run `kylver --session`.

When `systemd --user` is available, Kylver starts `kylver-session.target` (`kylver.service`, `kylver-shell.service`, `kylver-broker.service`, and `xdg-desktop-portal-kylver.service`). Otherwise it falls back to standalone supervision (`--no-systemd`).

```bash
# Check binaries, Vulkan/seat readiness, systemd/D-Bus units, assets, and live IPC
kylverctl doctor                # --json for scripts, --strict to fail on warnings

# Restart a compositor-owned shell (under systemd, use: systemctl --user restart kylver-shell)
kylverctl shell restart
```

Live health checks and a redacted diagnostics report are also available in **Settings → System & Diagnostics**.

### Default Shortcuts

`Mod` is **Super** (in nested dev mode, **Alt** also acts as `Mod`). Rebind any shortcut in **Settings → Keybinds** (`Mod+,`) or `~/.config/kylver/keybinds.toml`. Press `Mod+/` at any time for the in-desktop shortcut list.

Hold `Mod` unless noted:

| Action | Keys |
| --- | --- |
| Terminal / Launcher | `Enter` / `Space` |
| Global Overview / Stash window | `O` / `S` |
| Minimize / Restore last on this workspace | `M` / `Shift+M` |
| Close window | `W` or `Q` |
| Focus / move tiled window or column | `Arrows` / `Shift+Arrows` |
| Float / Fullscreen | `T` / `F` |
| Switch focus between floating & tiled | `Ctrl+V` |
| Resize width / height | `-` or `=` / `Shift+-` or `Shift+=` (`Ctrl` triples step) |
| Move / resize with mouse | `Left drag` / `Right drag` |
| Cycle layout / cycle windows | `L` / `Backspace` (`Shift` reverses) |
| Next / previous / last workspace | `Tab` / `Shift+Tab` / `Ctrl+Tab` |
| Switch workspace / send window | `1–0` / `Shift+1–0` |
| HDR quick popover / toggle output HDR | `H` / `Ctrl+Shift+H` |
| Settings / Emoji picker | `,` / `.` |
| Theme picker / Wallpaper picker | `Shift+T` / `Shift+W` |
| Next wallpaper / Toggle bar | `Ctrl+Space` / `Shift+B` |
| Screenshot overlay / Toggle recording | `Print` (no `Mod`) or `Mod+Shift+S` / `Shift+R` |
| Clipboard history / Power menu | `Shift+V` / `Shift+P` |
| Toggle Do Not Disturb / Dismiss notification | `Shift+N` / `Ctrl+N` |
| Lock session / Quit session | `Esc` / `Shift+E` |

On the **`floating`** layout, drag a titlebar to a screen edge for a half or a corner for a quarter. Release to accept the preview. Drag a shared border to resize both sides while keeping the configured gaps. Drag the titlebar away to restore the previous size. From the terminal, use `kylverctl layout cmd snap zone=top-right` or `kylverctl layout cmd unsnap`.

The Floating dock groups pinned and running applications on the current workspace. Click an app to launch it or bring a window forward. Middle-click requests a new window. Right-click to choose a window, minimize, pin or unpin, or close the app’s windows on this workspace. Drag between pinned apps to reorder them. Use the wheel to reach more icons or menu entries, arrows to navigate an open menu, and Esc to dismiss it. The smaller icons beyond the divider restore individual windows. Trash opens in the desktop file manager.

Use `kylverctl window minimize [ID]` to minimize a window or `kylverctl window restore [ID]` to restore it. With no ID, these act on the focused window and the most recently minimized window on the current workspace, respectively.

On the **`scroll`** layout: `Mod+G` toggles column tabs, `Mod+R` cycles preset widths, `Mod+Ctrl+M` maximizes a column, `Mod+[` / `Mod+]` move windows into or out of adjacent columns, and `Mod+Ctrl+1–0` moves an entire column to a workspace.

### Launcher Prefixes

Open the launcher with `Mod+Space` and type to search apps, menus, settings pages, open windows, and recent files—or narrow results with prefixes:

| Prefix | Scope |
| --- | --- |
| `/` | Streaming, permission-aware file search |
| `@` | Open windows across workspaces |
| `=` | Inline calculator (also activates automatically on math expressions) |
| `>` | `$PATH` command runner with recent command history |
| `Ctrl+1–9` | Launch pinned items directly |

### Desktop Integration, Window Rules & CLI

- **XDG Desktop Portals (`kylver-portal`):** Implements `ScreenCast`, `Screenshot` (including `PickColor`), `Settings` (color scheme, accent color, contrast), and `GlobalShortcuts`, while delegating `FileChooser`, `OpenURI`, `Access`, `Background`, and `Notification` to `xdg-desktop-portal-gtk`.
- **Window Rules (`~/.config/kylver/rules/*.toml`):** One-file-per-rule TOML definitions layer over `/usr/share/kylver/rules/*.toml` to configure `[placement]`, opt-in `[transparency]`, and `[hdr]` per app or window. Your rules always take precedence over the bundled defaults; among your own rules, the highest `priority` wins first, followed by the most specific match. Inspect active rules with `kylverctl rules list`.
- **Sparse configuration:** Immutable defaults live in `/usr/share/kylver/`; user overrides live sparsely in `~/.config/kylver/` (`theme.toml`, `shell.toml`, `keybinds.toml`, `input.toml`, `monitors.toml`, `hdr.toml`, `night_light.toml`, `layouts.toml`, `sync.toml`, `wallpapers.toml`, `pins.toml`, plus `rules/`). Changes hot-reload automatically.
- **Control CLI (`kylverctl`):** Script or inspect a running session from any terminal:

```bash
kylverctl status                          # session, outputs, workspaces, and GPU summary
kylverctl layout set kylver.scroll        # switch the active workspace layout
kylverctl theme set tokyo-night           # switch theme live
kylverctl capture screenshot              # take a screenshot (supports --region, --window, --annotate)
kylverctl launch --gpu dgpu <command>     # launch an app on the discrete GPU
kylverctl sync preview                    # dry-run external app theme sync
```

## Plugins Guide

Kylver replaces ad-hoc shell hooks with sandboxed `--!strict` Luau plugins. Plugins have zero ambient filesystem or shell access, run under strict execution budgets, declare static capabilities in `manifest.toml`, and hot-reload automatically when edited.

### The Six Plugin Families

| Family | Directory | Bundled | What It Controls |
| --- | --- | --- | --- |
| **Layouts** | `layouts/` | 4 (`master`, `dwindle`, `scroll`, `floating`) | Window placement and transforms (`WindowPose`); falls back to Rust on error. |
| **Decorations** | `decorations/` | 3 (`default`, `minimal`, `neon`) | Window chrome recipes (borders, gradients, glow, shadows, titlebars). |
| **Workflows** | `workflows/` | 1 (`keybinds`) | Scripted keybind handlers merged with `keybinds.toml` overrides. |
| **Shell Extensions** | `extensions/` | 18 | Bar widgets, popups, and system modals rendered as declarative `ViewNode` trees. |
| **External Sync** | `sync/` | 17 | Pure theme-sync reducers emitting declarative `SyncPlan` operations for external apps. |
| **Search Providers** | `search_providers/` | 6 | Launcher search sources (`apps`, `menu`, `windows`, `files`, `calculator`, `command-runner`) and custom prefixes. |

### Customizing & Writing Plugins

1. **Override a bundled plugin:** Copy any bundled plugin from `/usr/share/kylver/<family>/<id>/` into `~/.config/kylver/<family>/<id>/` with the same ID—or click **Edit** in **Settings → Extensions** / **App Sync** / **Keybinds** to safely copy-on-edit into `~/.config/kylver/`.
2. **Create a new plugin:** Add a folder at `~/.config/kylver/<family>/<id>/` containing:
   - `manifest.toml` declaring `id`, `name`, `entry`, required `capabilities` (or `[permissions]` for sync targets), `defaults`, and an optional `[[settings_schema]]`—Settings automatically renders native toggles, sliders, dropdowns, and text fields from your schema.
   - A `--!strict` `.luau` entry script implementing the family's contract.
3. **Type-check against the host API:** Every plugin family ships Luau type definitions under `types/kylver-*.d.luau`. From a repo checkout, run `mise run luau-check` to compile and statically analyze all six families with `luau-compile` and `luau-lsp`.

See [Semantic Tokens, External Sync & Luau Platform](docs/architecture/theming-and-plugins.md) for manifest schemas, conflict rules, and capability boundaries.

## Theming

### Built-In Presets, Wallpapers & Window Styles

Kylver ships **9 built-in themes**—`everfjord` (default), `everforest`, `tokyo-night`, `kylver-dark`, `catppuccin-mocha`, `nord`, `gruvbox-dark`, `kylver-light`, and `osaka-jade`—each paired with curated wallpapers under `data/wallpapers/`. Switch themes and wallpapers live from **Settings → Appearance**, `Mod+Shift+T` / `Mod+Shift+W`, or `kylverctl theme set <name>`.

Every surface shares one semantic token model (`surface.*`, `border.*`, `text.*`, `space.*`, `typography.*`, `motion.*`, `transparency.*`, `effects.*`, plus optional `[ansi]` and `[external.<app>]` hints) and a `0–200%` parametric roundness multiplier (`kylverctl theme roundness 100`). For per-state window chrome—borders, outer/inner glows, layered shadows, and animated shader border effects (`Solid`, `PlasmaLightning`, `Fire`, `LiquidMetal`)—use **Settings → Window styles**.

### Sparse Overrides & Custom Themes

Override any subset of tokens in `~/.config/kylver/theme.toml`; omitted keys inherit from the active preset and reload live:

```toml
preset = "tokyo-night"
roundness = 100

[typography]
sans = "Inter"
mono = "FiraCode Nerd Font"
```

To add a standalone custom theme, drop a TOML file in `~/.config/kylver/themes/<name>.toml` (see [`data/themes/osaka-jade.toml`](data/themes/osaka-jade.toml) for a full example). Drop custom wallpapers in `~/.config/kylver/wallpapers/` (or `~/Pictures/Wallpapers`).

### External App Sync (`kylver-sync`)

`kylver-sync` propagates your active theme, fonts, cursor, and derived ANSI-16 palette to **17 first-party targets**:

- **Toolkits:** GTK, Qt (`qt5ct`/`qt6ct`/`kdeglobals`), Xresources
- **Terminals & CLI:** Ghostty, Kitty, Alacritty, Foot, btop, Fastfetch, tmux, OpenCode CLI
- **Editors:** Neovim, Zed, VS Code
- **Desktop apps:** Obsidian, OpenCode Desktop, Strata

All sync targets are **opt-in by default**—Kylver never modifies external app configs until you enable a target in **Settings → App Sync** or via `kylverctl sync`:

```bash
kylverctl sync enable kylver.ghostty    # opt in to a target
kylverctl sync preview kylver.ghostty   # inspect planned changes without writing
kylverctl sync run                      # apply enabled targets
kylverctl sync revert kylver.ghostty    # cleanly undo managed edits
```

Every write is tracked in a SHA-256 ledger so manual edits to target files trigger a safe conflict pause instead of silent overwrites.

## Technical Overview

For contributors and anyone curious about how Kylver is built under the hood:

- **Out-of-process UI rendered by the compositor**
  The shell (`kylver-shell`) and Settings app (`kylver-settings`) run as separate processes for crash isolation, but neither creates a GPU context. Both perform layout, text shaping, and animation on the CPU and stream draw commands and glyph atlas updates over shared memory (`memfd`) into `kylver`'s single Vulkan/`wgpu` render pass. That keeps client VRAM at zero while still allowing real frosted-glass blur over live windows and automatic Direct Scanout bypass when a fullscreen window is unobstructed.
- **Single-pass Vulkan / `wgpu` rendering and color management**
  Wayland, DRM/KMS, and input are handled through Smithay, while `kylver-gpu` owns the Vulkan device and DMA-BUF / explicit-sync interop via `ash` and `wgpu` (with no GLES/EGL fallback). SDR and HDR windows composite together in a unified linear-light scene supporting `wp_color_manager_v1` (including ICC profiles) and `frog_color_management_v1`, with per-output 3D LUT calibration passes and hardware CRTC color transforms for Night Light.
- **Multi-GPU presentation**
  On multi-GPU systems, Kylver selects a primary render GPU via sysfs without waking secondary GPUs, leaving idle discrete GPUs unreferenced so runtime power management can put them to sleep. Displays attached to secondary GPUs are driven through an automatic fallback ladder (direct cross-GPU import, GPU blit, or CPU fallback), and fullscreen apps rendered on a discrete GPU can bypass compositing via native scanout feedback.
- **Pure state reducer and spring-driven motion**
  Core window management (`kylver-core`) is isolated from Wayland, GPU, and I/O code behind a pure `(State, Action) -> (DesiredState, Effects)` reducer. Windows maintain separate configured, committed, and visual transforms so layouts and animations can move or scale surfaces smoothly on the GPU using critically damped springs without forcing client reflows, while snapping immediately during pointer drags.
- **In-compositor window chrome and safe Window Stash**
  Server-side decorations (`kylver-ssd`) render inside the compositor so borders, titlebars, shadows, and tab strips move in lockstep with window transforms. Stashed windows are suspended via Wayland and can optionally have their isolated `systemd` scopes frozen, automatically exempting windows with active audio, media playback, clipboard ownership, tray icons, idle inhibitors, or screen captures.
- **Process isolation, portals, and system auth**
  PipeWire and screen-capture dependencies are quarantined in `kylver-portal` so stream consumers cannot stall the compositor or inflate shell memory. Session locking uses `ext-session-lock-v1` with a supervised locker process and native `libpam` authentication (no setuid helpers), and the built-in PolicyKit agent clears entered credentials from memory immediately. An automation broker (`kylver-broker`) exposes fail-closed diagnostics for headless verification and tooling.

### Development Commands

```bash
# Run all pre-push quality gates (fmt, compile, clippy, doc, headless test, deny, typos, luau-check)
mise run check

# Run headless Wayland compositor integration tests (isolated from host display)
mise run test-compositor

# Run the offline Rune shell/bar/widget development harness
mise run harness

# Build release binaries (kylver, kylver-broker, kylver-portal, kylver-shell, kylver-settings, kylverctl)
mise run build
```

## Documentation, Contributing & License

Start with [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request. Architecture references:

- [Architecture Overview & Reading Guide](docs/architecture/README.md)
- [Workspace & Crate Layering](docs/architecture/workspace.md)
- [Compositor, Elm Core & GPU Pipeline](docs/architecture/compositor-and-rendering.md)
- [Out-of-Process Shell, Settings App & Protocols](docs/architecture/shell-and-protocols.md)
- [Semantic Tokens, External Sync & Luau Platform](docs/architecture/theming-and-plugins.md)
- [Session Lifecycle, Security, Portals & Packaging](docs/architecture/session-and-portals.md)
- [Computer Use & Headless Verification](docs/architecture/computer-use.md)

Kylver is licensed under the [MIT License](LICENSE). See [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) for bundled assets, embedded fonts, and vendored dependencies, and [docs/screenshots/README.md](docs/screenshots/README.md) for screenshot wallpaper credits.
