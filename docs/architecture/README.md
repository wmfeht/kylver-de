# Architecture Documentation

Settled architecture references, design records, and active proposals for `kylver-de`.

## High-Level Architecture

```mermaid
flowchart LR
    Inputs["Wayland / DRM / Input (Smithay)"] --> Reducer["Pure Reducer\n(State, Action) -> (DesiredState, Effects[])"]
    Luau["Sandboxed Luau\nLayout Plugins (WindowPose)"] --> Reducer
    Control["kylverctl / D-Bus (zbus)\n& Atomic TOML Tokens"] --> Reducer
    Shell["Kylver Shell & Settings (GPU-free)\nRune Instance + Atlas memfd Stream"] --> Pipeline

    Reducer --> Effects["Async Rust Effect Host"]
    Reducer --> Spring["Critically Damped\nSpring Reconciler"]

    Spring --> Pipeline["Single-Pass GPU Pipeline\nash + wgpu-hal -> wgpu + Rune Renderer\n(Direct Scanout Bypass when Unobstructed)"]
    Tokens["Semantic Tokens &\nParametric Roundness (SDF)"] --> Pipeline
    Pipeline --> Output["Client Surfaces + Kylver Shell + Rune SSD"]
```

## Guiding Principles

1. **Unified Vertical Stack:** Own both the compositor and the desktop shell (bar, launcher, quick settings, notifications, OSD, and window chrome) as one tightly coupled stack without `wlr-layer-shell`. The shell runs as a separate, GPU-free supervised process for crash isolation and streams `rune::render::Instance` buffers and incremental `R8` glyph atlas rows over `memfd` into the compositor's single-pass Vulkan/`wgpu` pipeline.
2. **Rust + Smithay + Vulkan / `wgpu`:** Use Smithay for Wayland, DRM/KMS, and input protocol plumbing; initialize Vulkan directly via `ash` for DMA-BUF imports, DRM format modifiers, and explicit sync (`linux-drm-syncobj-v1`); wrap that `VkDevice` into `wgpu` via `wgpu-hal` so client surfaces, HDR linear compositing, and Rune UI render together in a single zero-copy pass.
3. **Elm-Style Reducer & Spring Reconciler:** Drive compositor state transitions through a pure `(State, Action) -> (DesiredState, Effects[])` loop. The imperative Rust host executes side effects asynchronously while critically damped springs reconcile `current_visual_state` toward `DesiredState` (snapping 1:1 during live pointer drags and resizes).
4. **Transform-Rich `WindowPose` & Luau Layouts:** Sandboxed `--!strict` Luau layout plugins emit `WindowPose` (`rect`, `scale`, `anchor`, `rotation`, `z_index`, `opacity`, `decorations`) rather than flat integer rectangles. Scaling and transitions run in the `wgpu` transform pass without forcing client reflows.
5. **Layout-Aware Rune SSD:** Render Server-Side Decorations in-compositor with Rune (floating titlebars, stacked/tabbed strips, 1px tiling borders, overview cards) inheriting compositor transforms and semantic theme tokens automatically.
6. **Semantic Tokens & Parametric Roundness:** Drive the shell, settings app, and window chrome from one dark-first semantic token schema (`surface.*`, `border.*`, `text.*`, `type.*`, `space.*`, `motion.*`) with a `0–200%` parametric roundness multiplier enforced via concentric inner-radius math and `wgpu` SDF clipping.
7. **Zero-Bash Desktop Glue & Standard Packaging:** Replace shell-script desktop glue with `kylverctl` + `zbus`, capability-gated Luau workflows/extensions/sync targets, `systemd --user` session supervision, and standard packaging with immutable defaults in `/usr/share/kylver/` and sparse overrides in `~/.config/kylver/`.

## Index

### Core Architecture

- [Workspace Architecture & Crate Layering](./workspace.md) — 18-crate virtual workspace layout, dependency DAG, portal/Polkit service contracts, session lifecycle & shell ownership modes, layering & `unsafe` invariants, non-crate directories, and nested compositor benchmark methodology.

### Implemented Subsystems

- [Global Overview (`Mod+O`), Window Stash (`Mod+S`), Fuzzy Filtering & Ghost App Launch](./overview-v2-and-window-stash.md) — Hidden window stashing with hybrid Wayland `Suspended` + `systemd` `FreezeUnit`/`ThawUnit` suspension, multi-workspace uniform-square overview grid, single centered fuzzy-filtered row, ghost app launcher cards, and vertical workspace slide animation.
- [Kylver Desktop Settings App (`kylver-settings`)](./settings-app.md) — Standalone GPU-free 15-page Settings app rendered over `kylver_rune_surface_v1` (`memfd` bridge), bound live to `kylver-tokens` / `KylverLook`, routing live hardware/daemon state through `kylver-shell` with zero duplicate daemons.
- [External Theme & Settings Sync (`kylver-sync`)](./external-theme-sync.md) — Syncing theme tokens, ANSI 16 palettes, and per-app overrides to external applications (GTK, Qt, terminals, editors, desktop apps) via pure `--!strict` `.luau` reducers, static path/signal allowlists, and an atomic state ledger with dry-run diffing and revert.

### Decisions & Historical Reference

- [ADR-001: Process Boundary, In-Compositor SSD, and `kylver_shell_v1`](./adr-001-shell-boundary-and-protocol.md) — Accepted architectural decisions keeping Rune SSD in-compositor, running `kylver-shell` GPU-free out-of-process, and unifying shell input/lifecycle/`memfd` streaming over `kylver_shell_v1`.
- [Embedding Rune Out-of-Process in a Smithay Compositor: PoC Findings](./poc-rune-out-of-process.md) — Historical PoC benchmark measurements, Vulkan/`wgpu-hal` interop gotchas, and initial production optimization priorities.

### Active Proposals (`docs/proposals/`)

Unimplemented designs whose contracts are finalized and ready for implementation:

- [Multi-Monitor Identity, Contiguous Topology & Hotplug](../proposals/multi-monitor-identity-and-topology.md) — Layer-0 KWin Plasma 6 identity cascade, physical vs. logical output binding, contiguous layout compaction with non-destructive `[[setups]]`, Model A hotplug workspace migration, clamshell/KVM/zero-output lifecycle, and contracts for per-monitor workspaces (`#292`) and wallpapers (`#294`).
- [Unified Window Rules (`rules/*.toml`), Dialog Floating & Window Transparency](../proposals/window-rules-and-transparency.md) — Layered one-file-per-rule `rules/*.toml` engine with independent 6-tier domain resolution, explicit opt-in transparency with 3-layer native detection and two-tier safe `wgpu`/WGSL blur (`#301`), protocol-first dialog auto-floating (`#279`), and screenshot annotation (`#280`).
