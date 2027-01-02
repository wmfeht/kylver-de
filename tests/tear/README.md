# Tear model-based tests

This directory is one Cargo workspace, kept separate from the root workspace so `tear-host` stays out of the production `Cargo.lock` and `cargo deny`. All suites share `Cargo.lock`, `target/`, the dependency versions, and the dev profile in `Cargo.toml`.

## Suites

| Directory | Covers | Command |
| --- | --- | --- |
| `core` | Core reducers, protocol, tokens, Luau layouts, workflows, extensions, and services | `mise run test-tear` |
| `ui` | Shell UI, settings, SSD, shell-core, and kit state | `mise run test-tear-ui` |
| `compositor` | Compositor internals and GPU policy | `mise run test-tear-compositor` |
| `wayland-core` | Wayland shell, seat, security, shell-protocol, output, color, presentation, syncobj, and frame-pacing models | `mise run test-tear-wayland-core` |
| `wayland-input` | Wayland input, IME, clipboard, and XWayland bridge protocols | `mise run test-tear-wayland-input` |
| `portal-capture` | Image capture, session lock and idle, and XDG Desktop Portal models | `mise run test-tear-portal-capture` |

`mise run test-tear-all` runs every suite. All tasks build through `build.sh`, which compiles `core` on its own and all other suites together, so switching tasks reuses the same build. Per-suite tasks forward arguments to `tear test`, for example `mise run test-tear --test keybinds --runs 100`.

## Adding a model

1. Pick the suite above and add a module under its `src/`.
2. Register the model in that suite's `src/main.rs`.
3. Add new dependencies to `[workspace.dependencies]` in `Cargo.toml` and inherit them with `.workspace = true`.
4. Give each independent Wayland or portal protocol its own `Test` so it keeps a full step budget.

## Shared harnesses

`support` (`kylver-tear-support`) holds helpers used by more than one model:

- `LocalBox` keeps `!Send` state on a dedicated thread.
- `composite` combines related single-host models into one `Test`. Each `Part` keeps its own host and step budget.
- `dbus::DbusDaemonGuard` starts a private session bus.
- `repo_path` resolves a path from the repository root.
- `wayland` (feature `wayland`) creates headless displays, connects clients, pumps event queues, and allocates SHM buffers. The `wl_dispatch!` and `impl_client_dispatch!` macros remove `Dispatch` boilerplate.
- `wire` (feature `wayland`) drives an `IsolatedCompositor` with raw Wayland messages.
- `portal` (feature `wayland`) provides `CompositorServer`, `PortalPeer`, `BridgePeer`, `SurfacePeer`, and bridge gating checks.
