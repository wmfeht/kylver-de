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

## Features & Why You Should Care

- **Layouts that adapt per workspace** — Switch any workspace independently between `master`, `dwindle`, `scroll` (horizontal columns with stacked tabs and preset widths), and `floating`. Window chrome adapts automatically—titlebars when floating, tab strips when stacked, clean borders when tiled—with fluid animations that stay 1:1 during mouse drags.
- **A complete built-in shell** — 5-zone status bar with per-widget popups, centered Start Menu launcher (apps, open windows, streaming file search, inline calculator, command runner, and item hiding), notifications & Do Not Disturb, native OSDs, clipboard history, emoji/theme/wallpaper pickers, native lock screen, and system authentication and screen-share dialogs.
- **Global Overview (`Mod+O`) & Window Stash (`Mod+S`)** — Zoom out across every workspace with fuzzy search and instant app-launch cards when no open window matches. Stash windows out of your workspace rotation to save resources while automatically keeping active audio, media, clipboard, tray, and terminal apps alive.
- **One Settings app for everything (`Mod+,`)** — A 17-page Control Center covering Appearance, App Sync, Bar, Launcher, Notifications, Window Styles, Windows & Workspaces, Keybinds, Extensions, Displays & Color, Input, Audio, Network/VPN, Bluetooth, Power, Startup Apps, and System & Diagnostics.
- **Displays, HDR & color that work cleanly** — Mix SDR and HDR windows on the same desktop with per-window live tuning (`Mod+H`), per-monitor ICC/ICM profiles, Night Light, an on-screen display identify overlay, and a 15-second revert safety banner so bad display changes never leave you stranded.
- **Built-in audio routing & screen capture** — Route per-app audio visually with a drag-to-wire cable graph, monitor live microphone levels, boost volume up to 150%, and capture screenshots, regions, colors, or SDR/HDR10 screen recordings without third-party helpers.
- **Hybrid-laptop & multi-GPU ready** — Keeps discrete GPUs asleep when idle to save battery, lets you offload individual apps from the launcher or CLI, and handles multi-monitor setups cleanly across unplugs and reconnects.
- **One theme, extensible without bash glue** — A single theme drives the whole desktop and can optionally sync to 17 external apps, while layouts, decorations, bar widgets, search providers, and keybind workflows are all extensible in sandboxed Luau.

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
- **Window Rules (`~/.config/kylver/rules/*.toml`):** One-file-per-rule TOML definitions layer over `/usr/share/kylver/rules/*.toml` to configure `[placement]`, opt-in `[transparency]`, and `[hdr]` per app or window. Inspect active rules with `kylverctl rules list`.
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

- **GPU-free out-of-process UI via compositor render server *(similar to macOS WindowServer / Core Animation)***
  Instead of every bar, popup, and settings window initializing its own Vulkan/EGL context and consuming hundreds of megabytes of VRAM, `kylver-shell` and `kylver-settings` run out-of-process with **0 MiB client GPU memory** (`FontSmoothing::Off`). They run Taffy layout, Parley text shaping, and springs on the CPU and stream compact 128-byte `rune::render::Instance` slices plus incremental `R8` glyph atlas rows over double-buffered Linux `memfd` (`kylver_shell_v1` / `kylver_rune_surface_v1`) into `kylver`'s single Vulkan/`wgpu` pass. This provides crash isolation, scissor-clipped frosted-glass backdrop blur over live windows, and automatic bypass to zero-copy **Direct Scanout** whenever an unobstructed fullscreen window matches KMS plane capabilities.
- **Single-pass linear-light Vulkan / `wgpu` HDR pipeline *(similar to macOS XDR / EDR)***
  Smithay drives Wayland, DRM/KMS, and libinput, while `kylver-gpu` is the sole crate containing GPU `unsafe` (zero GLES/EGL). It binds `ash` directly to Rune's Vulkan loader for DMA-BUF import, format modifiers, and explicit sync (`linux-drm-syncobj-v1`). SDR and HDR surfaces composite together in unified linear-light space (`wp_color_manager_v1` including ICC v2/v4, plus `frog_color_management_v1`), with per-output `.cube` 3D LUT + PQ/SDR shaper passes, hardware CRTC CTM Night Light offload (preserving Direct Scanout), and compositor-native raw calibration patches backing `kylverctl hdr calibrate` / `verify`.
- **Multi-GPU (Optimus) architecture**
  Zero-Vulkan sysfs seat discovery selects the primary render GPU (defaulting hybrid laptops to the iGPU) and keeps idle secondary GPUs `Dormant` with zero open DRM/GBM/Vulkan handles so PCIe RTD3 (`D3cold`) stays active. Cross-GPU outputs automatically probe a three-tier transfer ladder (`ZeroCopy`, `GpuBlit` via an isolated `ash` transfer context, or `CpuFallback`), and per-surface `zwp_linux_dmabuf_feedback_v1` enables native scanout tranches for dGPU fullscreen apps.
- **Pure Elm reducer, three-geometry model & critically damped springs**
  `kylver-core` has zero Smithay, Vulkan, `wgpu`, Rune, or I/O dependencies. State transitions flow through `(State, Action) -> (DesiredState, Vec<Effect>)` over a three-geometry window model (configured, committed, and visual `WindowPose`), with inverse-transformed pointer hit-testing and critically damped springs (`SpringReconciler` plus a virtual vertical workspace slide strip) that settle to zero idle ticks and snap 1:1 during active drags.
- **In-compositor SSD & race-free Window Stash**
  `kylver-ssd` renders window chrome in safe CPU Rust inside the compositor so borders, titlebars, shadows, and tab strips move in lockstep with `WindowPose` transforms. Window Stash pairs `xdg_toplevel::State::Suspended` with optional isolated `systemd --user` `app-*.scope` freezing via `SO_PEERPIDFD` / `pidfd_open`, automatically exempting PipeWire streams (`pipewire.sec.pid`), MPRIS players, clipboard/SNI tray owners, idle inhibitors, and active screen captures, and unconditionally thawing frozen scopes on exit.
- **Quarantined portals, native auth & automation broker**
  `deny.toml` quarantines `pipewire` and `libspa` strictly to `kylver-portal`. Session locking implements `ext-session-lock-v1` directly with a crash-resilient `LockerSupervisor` and quarantined `libpam` FFI (no setuid helpers), and the built-in PolicyKit1 agent wipes passwords via `zeroize`. The automation broker (`kylver-broker`) listens on `$XDG_RUNTIME_DIR/kylver-broker.sock`, defaults to zero grants (`granted: []`), and supports non-intrusive readiness checks via `kylverctl doctor --automation` (see [Computer Use](docs/architecture/computer-use.md)).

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
