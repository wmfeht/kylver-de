# kylver-de

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

An opinionated, unified Wayland desktop environment built in Rust on [Smithay](https://github.com/Smithay/smithay), Vulkan (`ash`), `wgpu`, and Rune UI.

> **Status:** Stage B single-pass Vulkan/`wgpu` desktop environment implemented — bare-metal DRM/KMS + zero-copy Direct Scanout, nested `winit` + `wgpu::Surface`, and headless backends (zero GLES/EGL), in-compositor Rune SSD (`kylver-ssd`), out-of-process GPU-free Rune shell (`kylver-shell`) with sandboxed Luau extensions and frosted-glass backdrop blur, native `wgpu` screenshots/recordings/`zwlr_screencopy_v1`, and `kylverctl` D-Bus/IPC control.

## Guiding Principles

### 1. Unified Vertical Stack
Own both the compositor and the desktop shell (bar, centered launcher, notifications, and window chrome) as one tightly coupled stack, eliminating `wlr-layer-shell` and pruning unused Wayland protocols. The shell runs as a separate, GPU-free supervised process for crash isolation and streams `rune::render::Instance` buffers and incremental glyph atlas rows over `memfd` into the compositor's single-pass Vulkan/`wgpu` pipeline.

### 2. Rust + Smithay + Vulkan / `wgpu`
Use **Smithay** for Wayland, DRM/KMS, and input protocol plumbing. Initialize **Vulkan** directly via `ash` to control DMA-BUF imports, DRM format modifiers, and explicit sync (`linux-drm-syncobj-v1`), then wrap that Vulkan device into `wgpu` via `wgpu-hal` so client surfaces and Rune UI render together in a single zero-copy pass.

### 3. Elm-Style Reducer & Spring Reconciler
Drive all compositor and shell state transitions through a pure loop:

```text
(State, Action) -> (DesiredState, Effects[])
```

The Rust host executes emitted side effects asynchronously and continuously reconciles `current_visual_state` toward `DesiredState` using critically damped springs—while snapping 1:1 with zero lag during live pointer drags and resizes.

### 4. Transform-Rich `WindowPose` & Luau Layouts
Sandboxed **Luau** layout plugins emit a transform-rich `WindowPose` rather than flat integer rectangles:

- `rect`
- `scale`
- `anchor` (normalized)
- `rotation`
- `z_index`
- `opacity`
- `decorations`

Scaling and peripheral shrinking happen purely in the `wgpu` transform pass—avoiding expensive client reflows—while normalized anchors let edge windows expand inward over neighbors without cursor oscillation. Floating, tiling, and experimental layouts all share this single contract.

### 5. Layout-Aware Rune SSD
Render Server-Side Decorations directly in **Rune**—full titlebars for floating windows, tab strips for stacked/tabbed containers, and 1px borders for tiling—automatically inheriting compositor transforms and semantic theme tokens.

### 6. Semantic Tokens & Parametric Roundness
Drive the **Kylver shell** and window chrome from a single dark-first semantic token schema:

- `surface.*`
- `border.*`
- `text.*`
- `type.*`
- `space.*`
- `motion.*`

A `0–200%` parametric roundness multiplier is enforced consistently via concentric inner-radius math and compositor-level `wgpu` SDF clipping.

### 7. Zero-Bash Desktop Glue & Standard Packaging
Replace shell-script desktop glue with:

- A native Rust control daemon and CLI (`kylverctl`) using `zbus` for D-Bus and atomic TOML theme reloads.
- Capability-gated **Luau** for user workflows and automation.
- `systemd --user` for session and daemon supervision.
- Standard distro packaging with immutable defaults in `/usr/share/` and user overrides strictly in `~/.config/`, eliminating configuration migration scripts.

## High-Level Architecture

```mermaid
flowchart LR
    Inputs["Wayland / DRM / Input (Smithay)"] --> Reducer["Pure Reducer\n(State, Action) -> (DesiredState, Effects[])"]
    Luau["Sandboxed Luau\nLayout Plugins (WindowPose)"] --> Reducer
    Control["kylverctl / D-Bus (zbus)\n& Atomic TOML Tokens"] --> Reducer
    Shell["Kylver Shell Process (GPU-free)\nRune Instance + Atlas memfd Stream"] --> Pipeline

    Reducer --> Effects["Async Rust Effect Host"]
    Reducer --> Spring["Critically Damped\nSpring Reconciler"]

    Spring --> Pipeline["Single-Pass GPU Pipeline\nash + wgpu-hal -> wgpu + Rune Renderer\n(Direct Scanout Bypass when Unobstructed)"]
    Tokens["Semantic Tokens &\nParametric Roundness (SDF)"] --> Pipeline
    Pipeline --> Output["Client Surfaces + Kylver Shell + Rune SSD"]
```

## Architecture Docs

See [docs/architecture/](docs/architecture/README.md) for detailed design documents and research findings:

- [Workspace Architecture & Crate Layering](docs/architecture/workspace.md)
- [ADR-001: Process Boundary, In-Compositor SSD, and `kylver_shell_v1`](docs/architecture/decisions/adr-001-shell-boundary-and-protocol.md)
- [Embedding Rune Out-of-Process in a Smithay Compositor: Findings & Optimization Roadmap](docs/architecture/decisions/poc-rune-out-of-process.md)

## Session Lifecycle & Shell Ownership

`kylver` supports two active shell ownership modes (plus `--no-shell` for headless/testing runs):

| Mode | Trigger | How `kylver-shell` Connects & Recovers |
| --- | --- | --- |
| **`CompositorOwned`** (default) | `kylver`, `mise run dev`, `kylver --session --no-systemd` | The compositor spawns `kylver-shell` directly over a pre-authenticated `WAYLAND_SOCKET` pair and supervises crashes with bounded exponential backoff (`250ms` → `4s`, resetting after `30s` healthy uptime) and a `5`-crash / `60s` circuit breaker. Recover manually with `kylverctl shell restart`. |
| **`ExternalSystemd`** | `kylver --external-shell` (used by `systemd/kylver.service`) | `systemd --user` owns `kylver-shell.service` alongside `kylver.service` under `kylver-session.target`. The compositor never spawns a shell child and authenticates incoming connections on `WAYLAND_DISPLAY` via `SO_PEERCRED` (matching UID + canonical `/proc/<pid>/exe`). Restart via `systemctl --user restart kylver-shell.service`. |

### Login Entrypoint (`kylver --session`)

`kylver --session` (invoked by `wayland-sessions/kylver.desktop` for GDM / SDDM / greetd or directly from a Linux TTY) bootstraps a complete login session:

- When `systemd --user` and `kylver.service` are available, it imports login environment variables, starts `kylver-session.target`, and waits cleanly until session logout (`SIGTERM` / `kylver_shell_manager_v1.quit_session`).
- When `systemd --user` is unavailable or `--no-systemd` is passed, it falls back seamlessly to standalone in-process `CompositorOwned` supervision with optional native XDG autostart (`--no-autostart` to disable) and `gnome-keyring-daemon` unlocking (`--no-keyring` to disable).

## Diagnostics & Installation

```bash
# Run environment, asset, packaging, hardware/seat, systemd/D-Bus, and live IPC diagnostics
kylverctl doctor           # human-readable report (--json for machine output, --strict to fail on warnings)

# Manually reset the crash-loop circuit breaker and restart a compositor-owned kylver-shell
kylverctl shell restart

# Build and install locally into ~/.local and ~/.config/systemd/user (pure-Rust crates/xtask)
mise run install-local     # supports --dry-run, --skip-build, --enable-systemd
mise run uninstall-local   # reversible uninstall (--purge-config also removes ~/.config/kylver)

# Stage an FHS distribution install (e.g. Arch PKGBUILD $pkgdir)
mise run install-destdir -- --destdir /tmp/kylver-stage --prefix /usr
```

## Default shortcuts

`Mod` is **Super**. The nested development backend also accepts **Alt** when the host
owns Super. Write `Mod` in `~/.config/kylver/keybinds.toml`; overrides apply across layouts.
`Mod+/` shows the shortcut list.

Master, dwindle, floating and scroll share these shortcuts. Hold `Mod` for each:

| Action | Keys |
| --- | --- |
| Terminal / launcher | Enter / Space |
| Close | W or Q |
| Focus / move tiled window or column | Arrows / Shift+Arrows |
| Float / fullscreen | T / F |
| Resize width / height | − or = / Shift+− or Shift+= (Ctrl triples the step) |
| Move / resize with the mouse | Left drag / right drag |
| Cycle layout / open overview | L / O |
| Cycle windows | Backspace (Shift reverses) |
| Next / previous workspace | Tab / Shift+Tab |
| Return to last workspace | Ctrl+Tab |
| Switch workspace / send window | 1–0 / Shift+1–0 |
| Settings / emoji | Comma / Period |
| Clipboard / record | Shift+V / Shift+R |

On scroll, `Mod+G` toggles column tabs, `Mod+R` cycles widths, `Mod+Ctrl+M`
maximizes a column, and `Mod+[` / `Mod+]` move windows into or out of adjacent
columns. `Mod+Ctrl+1–0` sends a whole column to a workspace.
In the launcher, `Ctrl+1–9` opens pinned items.

## Development

Tooling and quality checks are managed with [mise](https://mise.jdx.dev/):

```bash
# Install the pinned toolchain, including Luau and luau-lsp
mise install

# Run all local pre-push checks (fmt, compile, clippy, doc, headless test, deny, typos, luau-check)
mise run check

# Launch an isolated nested dev compositor window (with terminal auto-spawned)
# Alt+Return (terminal), Alt+Slash (shortcuts), Alt+Shift+E (quit)
mise run dev

# Run headless Wayland compositor integration tests (never touches host display)
mise run test-compositor

# Individual checks
mise run fmt
mise run compile
mise run clippy
mise run test
mise run deny
mise run typos
mise run luau-check

# Build all release binaries (kylver, kylver-shell, kylver-settings, kylverctl)
mise run build
```

`luau-check` compiles the bundled plugins and runs `luau-lsp analyze` with
each plugin family's host definitions from `types/`. The standalone
`luau-analyze` CLI cannot load these definitions. `luau-lsp.json` makes
imports from `init.luau` resolve inside the plugin directory, as they do
in Kylver's sandbox.

### Nested compositor benchmark

The nested backend wakes on host input, Wayland connections (including sandbox
listeners) and requests, control connections, XWayland and shutdown signals. It
flushes protocol replies before acquiring a surface texture. The 16 ms frame clock
paces drawing and frame callbacks; the 4 ms fallback for in-flight control requests
only shortens the wait for services. Each turn accepts at most 32 connections per
main listener. The Wayland library drains already-connected clients in a single
dispatch call, so an unbounded request stream or blocking GPU work can still delay
the next turn.

```bash
mise run bench-compositors -- --runs 4 --json target/compositor-samples.json
```

Requires Linux, Python 3, Sway, niri, Hyprland (Lua configuration) and a GPU render
node (`--device /dev/dri/renderD128` by default). The runner creates private homes,
Wayland sockets and disconnected D-Bus addresses. Headless Sway hosts niri, which
provides the `xdg_wm_base` version required by Hyprland. Each pair runs release
Kylver and installed Hyprland sequentially, reversing order every pair. Both use
Master, no desktop shell or X11 clients, and a verified 1280×720 60 Hz output.

The table shows pooled medians and nearest-rank p95 for the client timings. Each run measures:

- Startup through a client registry and output check, then compositor-only idle CPU
  (100% = one core, two seconds after one second settling) and proportional memory (PSS).
- 100 sequential Wayland sync round trips and 120 full-damage 640×360 shared-memory
  commits to frame callback, after 30 warmups.
- 30 cycles opening a second toplevel alongside the first, 225 ms apart. Initial
  configure and first callback are timed from creation. The client targets close
  at 125 ms and synchronizes before the next cycle.

Frame callbacks signal when the client may draw again. They do not measure presentation
or input-to-photon latency. The nested event loops and host pacing affect these numbers;
use them for nested comparisons, not bare-metal DRM performance.

## License

Kylver is licensed under the [MIT License](LICENSE). See
[third-party notices](THIRD_PARTY_LICENSES.md) for bundled assets, embedded
fonts and vendored dependencies.
