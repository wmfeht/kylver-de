# Architecture Documentation

Design notes, proof-of-concept findings, and architecture decision records for `kylver-de`.

## Index

- [Embedding Rune Out-of-Process in a Smithay Compositor: Findings & Optimization Roadmap](./poc-rune-out-of-process.md) — PoC validation of the GPU-free Rune shell process (`memfd` instance + glyph atlas streaming), single-device Vulkan + `wgpu-hal` DMA-BUF interop, Direct Scanout bypass, benchmarks, gotchas, and P0–P2 production roadmap.
