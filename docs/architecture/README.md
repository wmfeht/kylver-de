# Architecture Documentation

Settled system architecture, design records, and active proposals for `kylver-de`.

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

1. **Unified Vertical Stack:** Own both the compositor and desktop shell without `wlr-layer-shell`. The shell and Settings app run GPU-free out-of-process for crash isolation and stream `rune::render::Instance` + incremental `R8` glyph atlas rows over `memfd` into the compositor's single Vulkan/`wgpu` pass.
2. **Rust + Smithay + Vulkan / `wgpu`:** Smithay handles Wayland, DRM/KMS, and input; Vulkan via `ash` handles DMA-BUF imports, format modifiers, and explicit sync (`linux-drm-syncobj-v1`); `wgpu-hal` shares that exact `VkDevice` with `wgpu` and Rune for zero-copy single-pass rendering.
3. **Elm-Style Reducer & Spring Reconciler:** Core state transitions stay pure and deterministic (`(State, Action) -> (DesiredState, Vec<Effect>)`) while critically damped springs reconcile visual state smoothly (snapping 1:1 during live drags and resizes).
4. **Transform-Rich `WindowPose` & Sandboxed Luau:** `--!strict` Luau plugins emit `WindowPose` layouts, decoration recipes, declarative `ViewNode` shell UI, workflows, and external theme sync plans under strict budgets and static allowlists.
5. **Layout-Aware Rune SSD & Semantic Tokens:** In-compositor Rune decorations and GPU-free shell surfaces share one dark-first semantic token schema and `0–200%` concentric roundness multiplier.
6. **Zero-Bash Desktop Glue & Standard Packaging:** Native Rust IPC (`kylverctl`), `systemd --user` supervision, quarantined `kylver-portal`, immutable `/usr/share/kylver/` defaults, and sparse `~/.config/kylver/` overrides.

## Architecture Stack

Read in order from workspace boundaries down through the runtime stack:

1. **[Workspace & Crate Layering](./workspace.md)** — 20-crate virtual workspace, dependency DAG, `deny.toml` isolation rules, `unsafe_code` quarantine map, and repository layout.
2. **[Compositor, Elm Core & GPU Pipeline](./compositor-and-rendering.md)** — Pure Elm reducer, three-geometry window model, spring reconciler & workspace slide strip, single-pass Vulkan/`wgpu`/Rune pipeline, in-compositor SSD, HDR & color management, Global Overview & Window Stash, and backends.
3. **[Out-of-Process Shell, Settings App & Protocols](./shell-and-protocols.md)** — Zero-GPU `memfd` streaming bridge, `kylver_shell_v1` (manager v10) & `kylver_rune_surface_v1` (v2) trust model, `kylver-services` bus, `kylver-shell-ui`, headless harness, and the 15-page `kylver-settings` Control Center.
4. **[Semantic Tokens, External Sync & Luau Platform](./theming-and-plugins.md)** — `kylver-tokens`, concentric roundness, sandboxed `mlua` Luau runtime, all five `--!strict` plugin families, and `kylver-sync` (16 bundled targets + SHA-256 ledger).
5. **[Session Lifecycle, Security, Portals & Packaging](./session-and-portals.md)** — Shell ownership modes, `kylver --session` bootstrap, `ext-session-lock-v1` + `LockerSupervisor`, native PAM & PolicyKit1, PipeWire-quarantined `kylver-portal`, `kylverctl`, `xtask`, and Arch/QEMU packaging.
6. **[Computer use](./computer-use.md)** — Broker and driver boundaries, JSONL sessions, headless checks, and release gates.

## Decisions & Historical Reference

- **[ADR-001: Process Boundary, In-Compositor SSD, and `kylver_shell_v1`](./decisions/adr-001-shell-boundary-and-protocol.md)** — Foundational decisions separating compositor GPU ownership from the GPU-free shell process.
- **[Embedding Rune Out-of-Process in a Smithay Compositor: PoC Findings](./decisions/poc-rune-out-of-process.md)** — Historical pre-implementation PoC benchmarks and Vulkan/`wgpu-hal` interop findings.

## Active Proposals (`docs/proposals/`)

Design drafts and finalized proposals for review or implementation:

- **[Computer Use for UI Testing and Desktop Automation](../proposals/computer-use-and-desktop-automation.md)** — Versioned JSONL automation protocol (`kylver-protocol::automation`), first-class `kylver-broker` daemon + `kylverctl drive` / `doctor --automation`, dev-only `kylver-dev-driver` offline/isolated scenario runner, compositor protected-surface & presentation guarantees, and staged live consent.
- **[HDR Color Accuracy, 3D LUT Calibration & Profiling Utility](../proposals/hdr-color-accuracy-and-calibration.md)** (draft) — Output `.cube` 3D LUT + PQ shaper pass, compositor raw calibration patch protocol, ArgyllCMS orchestration, `moxcms` input ICC ingestion, Oklab gamut mapping, and guided `kylver-settings` calibration wizard ([technical spec](../proposals/hdr-color-calibration-spec.md)).
- **[Multi-Monitor Identity, Contiguous Topology & Hotplug](../proposals/multi-monitor-identity-and-topology.md)** — Layer-0 KWin Plasma 6 identity cascade, contiguous `[[setups]]`, Model A hotplug migration, and contracts for per-monitor workspaces (`#292`) and wallpapers (`#294`).
- **[Unified Window Rules (`rules/*.toml`), Dialog Floating & Window Transparency](../proposals/window-rules-and-transparency.md)** — One-file-per-rule `rules/*.toml` engine, explicit opt-in transparency + safe `wgpu`/WGSL blur (`#301`), protocol-first dialog auto-floating (`#279`), and Satty screenshot annotation (`#280`).
- **[Service Restart Resilience & Session Recovery](../proposals/service-restart-and-session-recovery.md)** — Systemd socket activation (`LISTEN_FDS`), restart-aware `kylver --session` supervision, fail-closed crash-lock & stash-thaw recovery, `kylver-settings`/service reconnect, and `xdg-session-management-v1` restoration.
