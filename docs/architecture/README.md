# Architecture Documentation

Design notes, proof-of-concept findings, and architecture decision records for `kylver-de`.

## Index

- [Workspace Architecture & Crate Layering](./workspace.md) — 14-crate virtual workspace layout, dependency DAG, strict layering invariants, and planned non-crate directories.
- [ADR-001: Process Boundary, In-Compositor SSD, and `kylver_shell_v1`](./adr-001-shell-boundary-and-protocol.md) — Decisions keeping Rune SSD in-compositor, running `kylver-shell` GPU-free out-of-process, and unifying shell input/lifecycle/`memfd` streaming over a privileged `kylver_shell_v1` Wayland extension.
- [Embedding Rune Out-of-Process in a Smithay Compositor: Findings & Optimization Roadmap](./poc-rune-out-of-process.md) — PoC validation of the GPU-free Rune shell process (`memfd` instance + glyph atlas streaming), single-device Vulkan + `wgpu-hal` DMA-BUF interop, Direct Scanout bypass, benchmarks, gotchas, and P0–P2 production roadmap.
- [Overview Filtering & Vertical Workspace Slide Animation](./overview-filtering-and-workspace-slide.md) — Design doc for native type-to-filter in overview (with layout-controlled overview display via `compute_overview`) and critically damped vertical workspace slide transitions in both normal and overview modes.
- [Global Overview v2 (`Mod+O`), Window Stash (`Mod+S`), Fuzzy Filtering & Ghost App Launch](./overview-v2-and-window-stash.md) — Design doc for hidden window stashing with hybrid Wayland `Suspended` + `systemd` `FreezeUnit`/`ThawUnit` suspension, a global multi-monitor uniform-square wrapping overview with vertically centered active workspace and labeled dividers, a single centered fuzzy-filtered row, pull promotion on `Shift+Enter`/unstash, and ghost app launcher cards.
- [Kylver Desktop Settings App (`kylver-settings`)](./settings-app.md) — Design doc for the standalone GPU-free Wayland Settings app rendered over `kylver_rune_surface_v1` (`memfd` bridge), matching RuneShell visually, bound live to `kylver-tokens` / `KylverLook`, supporting declarative keybind chord rebinding, and delegating programmatic `.luau` scripts to the user's text editor.
- [External Theme & Settings Sync (`kylver-sync`)](./external-theme-sync.md) — Architecture for syncing desktop theme tokens, ANSI 16 palettes, cursor/font settings, and per-app overrides to external applications (GTK, Qt, terminals, editors) via pure, sandboxed `--!strict` `.luau` reducers, `manifest.toml` path/signal allowlists, template bundles, structured config patchers, and an atomic state ledger with dry-run diffing and revert.
