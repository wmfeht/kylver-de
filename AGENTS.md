# AGENTS.md

`kylver-de` is a unified Wayland desktop environment in Rust (Smithay, Vulkan `ash`, `wgpu`, Rune UI, and sandboxed Luau). See `Cargo.toml`, `deny.toml`, and `docs/architecture/workspace.md` for workspace crate layering and boundaries.

## Architecture & Conventions

- **UI work**: Before designing, implementing, or reviewing a UI change, read the [Kylver UI style guide](docs/ui-style-guide/README.md). Apply the relevant examples and verify the change against its [review checklist](docs/ui-style-guide/README.md#review-checklist).
- **Elm-style state**: prefer pure `(State, Action) -> (State, Vec<Effect>)` reducers (as in `kylver-core`) for managing state; keep business logic pure and testable, and execute side effects at the imperative host boundary.
- **Quarantined `unsafe`**: keep `unsafe` Rust rare, minimal, and isolated to dedicated FFI/GPU/buffer boundaries with `#[expect(unsafe_code, reason = "...")]` and `// SAFETY:` comments.
- **Wayland-first**: dogfood standard Wayland protocols whenever an appropriate spec exists; only add small private Wayland extensions or peer-authenticated `kylver-protocol` IPC where no standard spec fits, and never expose privileged control paths over untrusted session D-Bus.
- **Protocol & specification verification**: every implementation of a protocol or external specification (e.g., Wayland protocols, XDG portals, D-Bus specs) must include verification by a subagent using `anomalyco/tear` (`tests/tear/`, see `tests/tear/README.md`; wired into `mise run test-tear-all`), with the Tear model and tests delivered as part of the change.
- **Quality gates**: run `mise run check` before finishing. Run tests via `mise run test` (not bare `cargo test`) so they stay headless and isolated from the host Wayland/D-Bus session.
- **License headers**: add `SPDX-License-Identifier: MIT` to all new source files (after `--!strict` in `.luau`, after the shebang in scripts).
- **Minimal comments**: write no comments or rustdoc (`///`, `//!`) except file headers, required `// SAFETY:` comments on `unsafe`, and short comments explaining non-obvious choices.
- **No plan identifiers**: never reference ephemeral plan labels (e.g., `Wave 1`, `Stage 1`, `Phase 2`, `WP-01`, `WI-3A`) in code, comments, or docs; only GitHub issue or PR references (e.g., `#123`) are permitted when tracking context is needed.

## CodeScene Code Health

- **Target Code Health 10.0** (9+ is not enough) and treat CodeScene MCP as the source of truth — call the tools rather than guessing.
- **Safeguard all edits**: run `code_health_review` after editing supported source files (`.rs`, `.py`), `pre_commit_code_health_safeguard` before committing, and `analyze_change_set` against `master` / `origin/master` before opening a PR.
- **Never ship regressions**: refactor before declaring work complete if Code Health drops or a gate fails.
- Follow the [`codescene`](.agents/skills/codescene/SKILL.md) skill for full safeguarding, refactoring, hotspot-prioritization, and safeguard-bypass procedures.
