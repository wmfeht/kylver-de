# kylver-de

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

An opinionated, unified Wayland desktop environment for Linux, built in Rust on [Smithay](https://github.com/Smithay/smithay), Vulkan (`ash`), `wgpu`, Rune UI, and sandboxed Luau.

Kylver ships the compositor, desktop shell, Settings app, XDG Desktop Portal backend, lock screen, and CLI as one cohesive stack—so you get a fast, animated, HDR-capable Wayland desktop out of the box without stitching together separate bars, launchers, notification daemons, and shell scripts.

<p align="center">
  <a href="docs/screenshots/tiling.webp"><img src="docs/screenshots/tiling.webp" width="49%" alt="Tokyo Night: Neovim and Fastfetch tiled side by side in Master Stack over a neon city street"></a>
  <a href="docs/screenshots/calendar.webp"><img src="docs/screenshots/calendar.webp" width="49%" alt="Retro 82: floating bar and calendar over the Industrial Moon skyline"></a><br>
  <a href="docs/screenshots/floating.webp"><img src="docs/screenshots/floating.webp" width="49%" alt="Nord: a floating image viewer showing a fjord over Strata’s wallpaper grid in 10xer mode"></a>
  <a href="docs/screenshots/dwindle.webp"><img src="docs/screenshots/dwindle.webp" width="49%" alt="Gruvbox: Zed beside stacked Fastfetch and shell terminals in the Dwindle layout over red rock cliffs"></a><br>
  <a href="docs/screenshots/workspace.webp"><img src="docs/screenshots/workspace.webp" width="49%" alt="Master Stack with Zed editing the Kylver README beside OpenCode, btop, and Kylver Settings"></a>
  <a href="docs/screenshots/overview.webp"><img src="docs/screenshots/overview.webp" width="49%" alt="Kylver overview with window thumbnails grouped by workspace and two apps in the stash"></a>
</p>

## What You Get

- **Tiling, scrolling, and floating layouts** — Switch per workspace between `master`, `dwindle`, `scroll` (column-based, with tab stacks and preset widths), and `floating`, with layout-aware Server-Side Decorations (full titlebars for floating windows, tab strips for stacked columns, crisp borders for tiled windows).
- **Integrated desktop shell** — 5-zone status bar, centered Start Menu launcher (apps, open windows, recent files, inline calculator, `>` command runner), quick settings, dock, notifications & DND, OSDs, clipboard history, emoji/theme/wallpaper pickers, native lock screen (PAM), and native PolicyKit1 & ScreenCast modals.
- **Global Overview (`Mod+O`) & Window Stash (`Mod+S`)** — Multi-workspace visual overview with fuzzy search and ghost app-launcher cards when no open window matches. Stash windows out of your workspace rotation with safe Wayland `Suspended` throttling and optional isolated `systemd` scope freezing (automatically keeping audio, media, clipboard, tray, and terminal apps alive).
- **Standalone Settings app (`Mod+,`)** — 15-page Control Center covering Appearance, Bar, Launcher, Notifications, Keybinds, Extensions, Displays & Color (with a 15-second revert safety banner), Input, Audio, Network/VPN, Bluetooth, Power & Lock, Startup Apps, and Diagnostics.
- **Built-in capture & desktop portals** — Native screenshots, region overlay, screen recording (SDR & HDR10), color picker, and an out-of-process PipeWire `ScreenCast` / `Settings` / `GlobalShortcuts` portal backend.
- **External app theme sync (`kylver-sync`)** — Propagates your active theme, fonts, cursor, and ANSI palette to 16 first-party targets (GTK, Qt, Xresources, Ghostty, Kitty, Alacritty, Foot, btop, tmux, Neovim, Zed, VS Code, Obsidian, OpenCode, Strata) with dry-run previews, conflict detection, and clean revert.

## What Makes Kylver Different

A few architectural choices set Kylver apart from typical Linux compositor + bar setups:

- **A compositor render server for GPU-free UI *(similar to macOS's WindowServer / Core Animation render server)***
  Instead of every bar, popup, and settings window initializing its own Vulkan/EGL context and eating hundreds of megabytes of VRAM, `kylver-shell` and `kylver-settings` run out-of-process with **0 MiB client GPU memory**. They compute layout, text shaping, and springs on the CPU and stream compact draw instances and incremental glyph atlas rows over Linux `memfd` into `kylver`'s single Vulkan/`wgpu` render pass. You get crash isolation, real frosted-glass backdrop blur over live windows, and automatic bypass to zero-copy **Direct Scanout** whenever a fullscreen game or video is unobstructed.
- **Linear-light HDR compositing with per-window control *(similar to macOS's XDR / EDR display pipeline)***
  Rather than treating HDR as an all-or-nothing mode switch that washes out the desktop, Kylver composites SDR and HDR windows together in a unified linear-light Vulkan/`wgpu` scene space (`wp_color_manager_v1` and `frog_color_management_v1`). You can calibrate per-output SDR white level and display peak brightness, tune SDR-to-HDR or native HDR rendering per window live via `Mod+H` (with instant A/B comparison), offload Night Light to hardware CRTC CTM without breaking Direct Scanout, and capture dual SDR/HDR screenshots or HDR10 recordings.
- **Pure Elm state + critically damped springs**
  Compositor state transitions run through a pure `(State, Action) -> (DesiredState, Effects[])` reducer while critically damped springs smoothly reconcile window poses and vertical workspace slides—handling rapid mid-flight reversals cleanly while snapping 1:1 during pointer drags and resizes.
- **Sandboxed `--!strict` Luau instead of bash glue**
  Layouts, window decorations, shell extensions (23 bundled), keybind workflows, and external theme sync targets (16 bundled) are all written in statically checked Luau running under strict execution budgets and static capability allowlists—never arbitrary shell hooks.
- **One semantic theme, zero config migrations**
  A single dark-first semantic token schema and `0–200%` parametric roundness slider drive window chrome, shell panels, Settings, and external app sync. Immutable defaults live in `/usr/share/kylver/` and user overrides live sparsely in `~/.config/kylver/`.

For the full technical deep dive, see the [Architecture Documentation](docs/architecture/README.md).

## What to Expect

- **Platform & hardware:** 64-bit Linux (`x86_64` or `aarch64`), Wayland-only (XWayland is supported for X11 apps), with a Vulkan-capable GPU (bare-metal DRM/KMS or nested inside an existing desktop). Zero GLES/EGL fallback.
- **Project maturity:** Daily-driver capable for Linux enthusiasts comfortable building from source or via the Arch Linux `PKGBUILD`. The project is early and actively iterating, so expect occasional rough edges and evolving configuration or internal APIs as things settle.

## Getting Started

Prerequisites: Linux with a Vulkan render node, standard Wayland/DRM/PAM/PipeWire development libraries, and [mise](https://mise.jdx.dev/) (which installs the pinned Rust toolchain, `cargo-deny`, `typos`, Luau, and `luau-lsp`).

### Try it safely in a nested window

```bash
# Install the pinned toolchain
mise install

# Launch an isolated nested dev compositor window (with a terminal)
# In nested mode, Alt works as Mod alongside Super (Alt+Shift+E quits)
mise run dev
```

### Local install (TTY launch only)

Installs binaries into `~/.local/bin`, bundled assets into `~/.local/share/kylver`, and user units into `~/.config/systemd/user`. This mode **does not** install `/usr/share/wayland-sessions/kylver.desktop` (or `/etc/pam.d/kylver-lock`, which falls back to `/etc/pam.d/login`), so **Kylver** will not appear in GDM, SDDM, or greetd.

```bash
# Build and install for the current user
mise run install-local          # supports --dry-run, --skip-build, --enable-systemd
mise run uninstall-local        # reversible (--purge-config also removes ~/.config/kylver)
```

Start a local session from a Linux TTY with `kylver --session` (ensure `~/.local/bin` is on `PATH`, or invoke `~/.local/bin/kylver --session`).

### System install (display-manager login)

Display managers discover sessions from `/usr/share/wayland-sessions/kylver.desktop`. That entry (along with `/etc/pam.d/kylver-lock`) is present only after installing a system package or deploying a staged FHS tree into `/`.

#### Arch Linux and Omarchy installer

For an automated, idempotent install (or clean revert) on **Vanilla Arch Linux** or **Omarchy**, use [`install.sh`](install.sh). It auto-detects the distro, prints a preflight plan before running `sudo`, verifies release SHA-256 checksums (or builds locally with `--from-source`), handles Omarchy SDDM session handoff with reversible backups (`--session-mode=autologin|picker|keep`), and runs `kylverctl doctor`:

```bash
./install.sh --dry-run            # preview planned actions without modifying the system
./install.sh                      # install (or pass --from-source, --minimal, --yes)
./install.sh --uninstall          # restore SDDM backups and remove kylver-de (add --purge-config to delete ~/.config/kylver)
```

#### Arch Linux package

These commands **build and verify** the package archive and a local `pacman` repository database under `${CARGO_TARGET_DIR:-target}/arch-pkg/`—they do **not** install the package:

```bash
# Build on Arch Linux (requires makepkg and repo-add)
mise run pkg:arch

# Or build inside an Arch Linux container from any Linux host (Docker/Podman)
mise run pkg:arch:container
```

Install the built archive with `pacman` (replace `<pkgver>-<pkgrel>-<arch>` with the filename written to `target/arch-pkg/`, or `$CARGO_TARGET_DIR/arch-pkg/` if `CARGO_TARGET_DIR` is set):

```bash
sudo pacman -U target/arch-pkg/kylver-de-<pkgver>-<pkgrel>-<arch>.pkg.tar.zst
```

After installation, **Kylver** appears in GDM, SDDM, and greetd via `/usr/share/wayland-sessions/kylver.desktop` (restart your greeter or reboot if it caches session lists).

#### Other distributions (FHS staging)

Stage an FHS tree (including `usr/share/wayland-sessions/kylver.desktop` and `etc/pam.d/kylver-lock`) under a temporary directory for custom packaging. This command does **not** install into `/`:

```bash
mise run install-destdir -- --destdir /tmp/kylver-stage --prefix /usr
```

Package `/tmp/kylver-stage` with your distro's package manager and install that package to enable display-manager login.

### Start a login session & check health

- **From a display manager:** After a system package install above, select **Kylver** in GDM / SDDM / greetd.
- **From a Linux TTY:** Run `kylver --session` (works with either a local or system install).

When `systemd --user` is available, Kylver starts `kylver-session.target` (`kylver.service`, `kylver-shell.service`, `kylver-broker.service`, and `xdg-desktop-portal-kylver.service`). Otherwise it uses standalone supervision (`--no-systemd`).

The automation broker listens on `$XDG_RUNTIME_DIR/kylver-broker.sock` for the current user. Sessions expire after two minutes. Readiness checks (`doctor.automation`) are available with zero grants. Kylver ships no built-in consent modal or approval service; unconfigured clients receive `granted: []` immediately, and live inspection, capture and actions return structured `denied` refusals without prompting. Opt-in journals store timestamps, broker call numbers, operations, rehearsal flags and outcomes under `$XDG_STATE_HOME/kylver-broker` (default `~/.local/state/kylver-broker`). At 1 MiB the broker stops appending and reports `journal_error`. Run `kylver-broker --clear-journal` to delete the journal.

```bash
# Verify binaries, Vulkan/seat readiness, systemd/D-Bus units, assets, and live IPC
kylverctl doctor                # --json for scripts, --strict to fail on warnings

# Restart a compositor-owned shell (in systemd mode, use systemctl --user restart kylver-shell)
kylverctl shell restart
```

## Default Shortcuts

`Mod` is **Super** (the nested dev backend also accepts **Alt** when your host owns Super). Customize shortcuts in Settings (`Mod+,`) or `~/.config/kylver/keybinds.toml`. Press `Mod+/` at any time for the in-desktop shortcut list.

Hold `Mod` unless noted:

| Action | Keys |
| --- | --- |
| Terminal / Launcher | `Enter` / `Space` |
| Global Overview / Stash window | `O` / `S` |
| Close window | `W` or `Q` |
| Focus / move tiled window or column | `Arrows` / `Shift+Arrows` |
| Float / Fullscreen | `T` (or `V`) / `F` |
| Resize width / height | `-` or `=` / `Shift+-` or `Shift+=` (`Ctrl` triples step) |
| Move / resize with mouse | `Left drag` / `Right drag` |
| Cycle layout / cycle windows | `L` / `Backspace` (`Shift` reverses) |
| Next / previous / last workspace | `Tab` / `Shift+Tab` / `Ctrl+Tab` |
| Switch workspace / send window | `1–0` / `Shift+1–0` |
| HDR quick popover / toggle output HDR | `H` / `Ctrl+Shift+H` |
| Settings / Emoji picker | `,` / `.` |
| Theme picker / Wallpaper picker | `Shift+T` / `Shift+W` |
| Screenshot overlay / Toggle recording | `Print` (or `Shift+S`) / `Shift+R` |
| Clipboard history / Power menu | `Shift+V` / `Shift+P` |
| Lock session / Quit session | `Esc` / `Shift+E` |

On the **`scroll`** layout: `Mod+G` toggles column tabs, `Mod+R` cycles preset widths, `Mod+Ctrl+M` maximizes a column, `Mod+[` / `Mod+]` move windows into or out of adjacent columns, and `Mod+Ctrl+1–0` moves a whole column to a workspace. In the launcher, `Ctrl+1–9` opens pinned items.

## Customization

- **Settings UI (`Mod+,`):** Configure themes, roundness, bar layout, keybinds, displays/HDR, audio, network, Bluetooth, power/lock, startup apps, extension settings, and `kylver-sync` targets.
- **Files:** User overrides live in `~/.config/kylver/` (`theme.toml`, `shell.toml`, `keybinds.toml`, `hdr.toml`, `sync.toml`, `monitors.toml`, `input.toml`, plus custom Luau plugins under `layouts/`, `decorations/`, `extensions/`, `workflows/`, `sync/`). Editing any bundled `.luau` script from Settings safely copies it into `~/.config/kylver/` first.
- **CLI (`kylverctl`):** Control layouts, workspaces, stashed windows, themes, external sync previews/reverts, captures, and diagnostics from scripts or your terminal.

## Development & Architecture

```bash
# Run all pre-push quality gates (fmt, compile, clippy, doc, headless test, deny, typos, luau-check)
mise run check

# Run headless Wayland compositor integration tests (never touches host display)
mise run test-compositor

# Run the offline Rune shell/bar/widget development harness
mise run harness

# Build release binaries (kylver, kylver-broker, kylver-portal, kylver-shell, kylver-settings, kylverctl)
mise run build
```

Start with [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request. Architecture references:

- [Architecture Overview & Reading Guide](docs/architecture/README.md)
- [Workspace & Crate Layering](docs/architecture/workspace.md)
- [Compositor, Elm Core & GPU Pipeline](docs/architecture/compositor-and-rendering.md)
- [Out-of-Process Shell, Settings App & Protocols](docs/architecture/shell-and-protocols.md)
- [Semantic Tokens, External Sync & Luau Platform](docs/architecture/theming-and-plugins.md)
- [Session Lifecycle, Security, Portals & Packaging](docs/architecture/session-and-portals.md)

## License

Kylver is licensed under the [MIT License](LICENSE). See [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) for bundled assets, embedded fonts, and vendored dependencies.
