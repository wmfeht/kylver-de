# ADR-001: Process Boundary, In-Compositor SSD, and `kylver_shell_v1`

- **Status:** Accepted
- **Related:** [Embedding Rune Out-of-Process in a Smithay Compositor](./poc-rune-out-of-process.md)

## Context

`kylver-de` owns both the compositor and desktop shell without supporting `wlr-layer-shell`. We need:

1. Crash isolation and minimal memory footprint for shell UI (bar, centered launcher, quick settings, dock, notifications, OSD).
2. Zero-latency visual coupling for window Server-Side Decorations (SSD) during critically damped spring animations and 1:1 live pointer drags/resizes.
3. Full desktop input semantics for interactive shell panels (pointer, keyboard focus/grabs, IME via `text-input-v3`, clipboard, and output scale/VSync pacing) without re-implementing an input stack over an ad-hoc IPC protocol.

## Decisions

### 1. Keep Rune SSD in the Compositor; Run Shell UI in a Separate GPU-Free Process

- **Compositor (`kylver`):** Renders layout-aware Rune SSD (floating titlebars, stacked/tabbed strips, 1px tiling borders) directly inside the compositor's `rune::render::Renderer` pass. Decorations inherit `WindowPose` transforms, semantic tokens, and live drag/resize updates with zero IPC latency.
- **Shell (`kylver-shell`):** Runs as a separate `systemd --user`-supervised process with no Vulkan/`wgpu` context (`FontSmoothing::Off`, CPU-side Taffy layout, Parley shaping, and `rune-motion` springs). A panic or slow I/O path in the shell cannot crash the Wayland session or user windows.

### 2. Use a Private Wayland Extension (`kylver_shell_v1`) + `memfd` Streaming

Instead of `wlr-layer-shell` or a separate JSON control socket, `kylver-shell` connects as a Wayland client and speaks a private Wayland extension (`kylver_shell_v1`):

- **Why a Wayland extension:** Reuses Smithay's native `wl_seat` (pointer, keyboard, focus, grabs), `text-input-v3` (IME for the launcher), `wl_data_device` (clipboard), output geometry/scale events, and `wayland-scanner` typed binary framing—eliminating the need to re-implement input routing or custom binary socket framing.
- **Zero-GPU frame delivery:** Wayland natively supports `fd` arguments (`SCM_RIGHTS`). Each shell panel registers its double-buffered `memfd` shared-memory backing store(s) over `kylver_shell_v1` and submits compact frame updates (`slot_index`, `frame_seq`, `instance_count`, dirty `R8` glyph atlas row range, `PanelGlassSpec`, `wants_next_frame`) on the same connection.
- **Single-pass compositing & Direct Scanout:** The compositor reads instances and incremental atlas rows directly from the active `memfd` slot into its shared Vulkan/`wgpu` + `rune::render::Renderer` pass, enabling frosted-glass backdrop blur over live DMA-BUF client textures while preserving zero-copy Direct Scanout when no shell panels obscure a fullscreen client.
- **Access control:** `kylver_shell_v1` is restricted to the trusted `kylver-shell` process (e.g., via a compositor-spawned pre-connected socketpair / `WAYLAND_SOCKET` FD or credential check) so arbitrary Wayland clients cannot bind privileged shell roles.

## Consequences

- **Positive:**
  - Shell crashes are isolated and transparently recovered by `systemd --user` without dropping client windows.
  - Window chrome never lags behind client surfaces during drags, resizes, or spring transitions.
  - Replaces the PoC's JSON control socket with Wayland's native binary wire format + `SCM_RIGHTS` FD passing (fulfilling the P1 binary-framing optimization naturally).
  - Launcher and interactive panels get IME, keyboard layout/repeat, pointer cursors, and clipboard for free via standard Wayland seat plumbing.
- **Trade-offs / Things to Design Carefully:**
  - `kylver-shell` needs a clean startup/reconnect handshake (compositor passes a privileged socket FD or validates peer credentials, and re-syncs theme tokens + atlas state after shell restart or GPU reset).
  - Protocol XML for `kylver_shell_v1` must stay versioned and minimal—avoid letting it grow into a generic `wlr-layer-shell` clone.
