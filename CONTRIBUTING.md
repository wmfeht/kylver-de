# Contributing to Kylver

Thanks for helping build Kylver. The project is early, so discuss large changes in an issue before investing in an implementation.

## Development setup

Install [mise](https://mise.jdx.dev), then install the pinned toolchain (Rust
1.100.1, `cargo-deny`, `typos`, `luau`, `luau-lsp`):

```bash
mise install
```

System Wayland, DRM/KMS, Vulkan, libinput, libxkbcommon, seatd, PAM, PipeWire,
a C/Clang toolchain, and `pkg-config` still come from the system package
manager. On Arch Linux:

```bash
sudo pacman -S --needed base-devel clang pkgconf libdrm libinput libxkbcommon mesa pam pipewire seatd systemd-libs vulkan-headers vulkan-icd-loader wayland wayland-protocols
```

Launch an isolated nested development compositor window (with out-of-process
`kylver-shell`, `kylver-settings`, and a terminal; `Alt` works alongside
`Super` as `Mod`, and `Alt+Shift+E` quits):

```bash
mise run dev
```

Useful variants:

```bash
mise run dev:release    # nested release compositor window
mise run harness        # offline Rune shell/bar/widget development harness
mise run vt:debug       # bare-metal TTY/DRM debug session
```

## Branching and pull requests

All changes to `master` go through a pull request. The normal process is:

1. Create or select a GitHub issue and assign it before starting work.
2. Update your local `master` branch, then create a branch from it.
3. Name the branch `<type>/<issue-number>-<short-kebab-description>`, such as `feat/42-vrr-adaptive-sync` or `fix/283-async-brightness`.
4. Make focused Conventional Commits and push the branch.
5. Open a pull request that references the issue and wait for checks.
6. The maintainer tests the pull request before it is merged. Do not push directly to `master`.

Use the Conventional Commit form for commit messages and pull request titles:

```text
<type>(optional-scope): <imperative description>
```

Common types are `feat`, `fix`, `docs`, `refactor`, `test`, `perf`, `build`, `ci`, and `chore`. Examples:

```text
feat(compositor): add per-output VRR toggle
fix(shell): flush glyph atlas on monitor rescale
```

Use `!` after the type or scope and add a `BREAKING CHANGE:` footer when a change is incompatible. Keep unrelated changes in separate commits.

Commits must be authored by the contributor submitting them. Do not submit
commits authored or co-authored by an AI coding agent. If an agent created
commits, remove them and recreate the changes and commits as your own work under
your own identity before opening or updating the pull request.

## Required checks

Before opening a pull request:

```bash
mise run check
```

This runs the full pre-push gate:

- `mise run fmt` (`cargo fmt --all --check`)
- `mise run compile` (`cargo check --workspace --all-targets --all-features`)
- `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`)
- `mise run doc` (`RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features`)
- `mise run test` (headless workspace tests isolated from your desktop session)
- `mise run deny` (`cargo-deny` for advisories, dependency licenses, duplicate versions, unapproved sources, and crate layering)
- `mise run typos` (`typos` for spelling)
- `mise run luau-check` (`luau-compile` and `luau-lsp analyze` for all five bundled `--!strict` Luau plugin families against `types/kylver-*.d.luau`)

Always run tests via `mise run test` rather than bare `cargo test` so they stay
headless and isolated from your live Wayland display, compositor sockets,
session D-Bus, and user XDG directories.

See [`docs/architecture/workspace.md`](docs/architecture/workspace.md) for the crate layering enforced by `cargo-deny`.

`mise install` provides `cargo-deny`, `typos`, `luau`, and `luau-lsp`. Without mise, install `cargo-deny` and `typos` with:

```bash
cargo install --locked cargo-deny
cargo install --locked typos-cli
```

## Headless compositor, shell, and VM tests

In addition to `mise run test`, targeted integration and model-based suites are
available:

```bash
mise run test-compositor      # headless Wayland compositor integration tests
mise run test-harness         # headless Rune shell/bar/widget integration tests
mise run test-tear-all        # Tear model-based suites (core, shell/UI, compositor/GPU, Wayland, portals)
```

For full packaging and login-session verification:

```bash
mise run pkg:arch:container   # build and verify the Arch Linux package via Docker/Podman
mise run qemu:arch            # interactive Arch Linux QEMU VM session
mise run qemu:arch:verify     # headless QMP login verification in QEMU
```

See [`packaging/arch/qemu/README.md`](packaging/arch/qemu/README.md) for QEMU VM setup and verification details.

## Engineering expectations

- Keep core state transitions pure and testable: prefer Elm-style `(State, Action) -> (DesiredState, Vec<Effect>)` reducers (as in `kylver-core`) and execute side effects at the imperative host boundary.
- Keep `kylver-shell` and `kylver-settings` GPU-free out-of-process (`FontSmoothing::Off`, zero Vulkan/`wgpu` initialization) and keep PipeWire/`libspa` quarantined inside `kylver-portal`.
- Respect the crate layering in [`docs/architecture/workspace.md`](docs/architecture/workspace.md) and `deny.toml`; never add `gtk4`/`gdk4` or GLES/EGL fallbacks.
- Keep blocking I/O, D-Bus calls, and background probes off the compositor and UI loops, and make asynchronous work cancellable or discard stale results.
- Write bundled Luau scripts with `--!strict` and keep them clean under `mise run luau-check`.
- Add an abstraction only for real variation, isolation, or testability.
- Add focused tests for reducer transitions, protocol edge cases, and error paths.
- Avoid `unwrap`, `todo!`, `unimplemented!`, and `dbg!` in committed code.
- Keep `unsafe` rare, minimal, and isolated to dedicated FFI/GPU/buffer boundaries with `#[expect(unsafe_code, reason = "...")]` and `// SAFETY:` comments; never use `#[allow(unsafe_code)]`.
- Add `SPDX-License-Identifier: MIT` to all new source files (after `--!strict` in `.luau`, after the shebang in scripts).
- Preserve licensing and attribution for every new asset and dependency.

See the [architecture documentation](docs/architecture/README.md) before making
structural changes. Track planned work in GitHub issues rather than committed
task checklists, and do not reference ephemeral plan labels in code, comments,
or docs (only GitHub issue or PR references such as `#123`).

For user-visible PRs, upload sanitized before/after screenshots or a short video
through GitHub's description/comment editor and include the generated attachment
links in the Visual evidence section. Keep review captures and reports out of Git;
use local scratch or ignored `target/` paths while preparing them. The GitHub CLI
can embed existing URLs, but `gh pr create`/`gh pr edit` do not upload local media.
If an owner must complete the upload, explicitly mark the evidence as pending.
Maintained README media and visual-regression test baselines remain versioned.

## Asset policy

Only package assets Kylver uses. Record the upstream origin and license text of
every bundled asset, font, icon set, protocol definition, and vendored
dependency in [third-party notices](THIRD_PARTY_LICENSES.md) and
`data/licenses/`. Do not add generated placeholders or assets of unclear
provenance.
