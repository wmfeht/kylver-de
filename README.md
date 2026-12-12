# kylver-de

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
- [ADR-001: Process Boundary, In-Compositor SSD, and `kylver_shell_v1`](docs/architecture/adr-001-shell-boundary-and-protocol.md)
- [Embedding Rune Out-of-Process in a Smithay Compositor: Findings & Optimization Roadmap](docs/architecture/poc-rune-out-of-process.md)

## Development

Tooling and quality checks are managed with [mise](https://mise.jdx.dev/):

```bash
# Run all local pre-push checks (fmt, compile, clippy, doc, headless test, deny, typos, luau-check)
mise run check

# Launch an isolated nested dev compositor window (with terminal auto-spawned)
# Shortcuts (Mod = Alt): Mod+Return (terminal), Mod+W (close), Mod+Arrows / Mod+Shift+HJKL (resize),
# Mod+LeftDrag (move/swap), Mod+RightDrag (resize), Mod+F (float), Mod+Tab (focus), Mod+Shift+E (quit)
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

# Build all release binaries (kylver, kylver-shell, kylverctl)
mise run build
```
