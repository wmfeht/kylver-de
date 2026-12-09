# Architecture Documentation

Design notes, proof-of-concept findings, and architecture decision records for `kylver-de`.

## Index

- [Workspace Architecture & Crate Layering](./workspace.md) — 14-crate virtual workspace layout, dependency DAG, strict layering invariants, and planned non-crate directories.
- [ADR-001: Process Boundary, In-Compositor SSD, and `kylver_shell_v1`](./adr-001-shell-boundary-and-protocol.md) — Decisions keeping Rune SSD in-compositor, running `kylver-shell` GPU-free out-of-process, and unifying shell input/lifecycle/`memfd` streaming over a privileged `kylver_shell_v1` Wayland extension.
- [Embedding Rune Out-of-Process in a Smithay Compositor: Findings & Optimization Roadmap](./poc-rune-out-of-process.md) — PoC validation of the GPU-free Rune shell process (`memfd` instance + glyph atlas streaming), single-device Vulkan + `wgpu-hal` DMA-BUF interop, Direct Scanout bypass, benchmarks, gotchas, and P0–P2 production roadmap.
