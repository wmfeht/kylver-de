# AGENTS.md

## Repository Overview

`kylver-de` is a unified Wayland desktop environment in Rust (Smithay, Vulkan `ash`, `wgpu`, Rune UI, and sandboxed Luau).

- **Workspace layering** (see `Cargo.toml` and `docs/architecture/workspace.md`):
  - Layer 0: `kylver-tokens`, `kylver-protocol`, `kylver-core`
  - Layer 1: `kylver-luau`, `kylver-kit`
  - Layer 2: `kylver-gpu`, `kylver-ssd`, `kylver-compositor`
  - Layer 3: `kylver-services`, `kylver-shell-core`, `kylver-shell-ui`
  - Layer 4: `kylver`, `kylver-portal`, `kylver-shell`, `kylver-settings`, `kylver-shell-harness`, `kylverctl`
- **Local quality gates**: run `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`). Tests must stay headless and isolated from the host Wayland/D-Bus session.

---

## CodeScene Code Health

### TL;DR

- **Code Health is authoritative.** Treat it as the single source of truth for maintainability.
- **Target Code Health 10.0.** This is the standard for human- and AI-friendly code. 9+ is not "good enough."
- **Safeguard all AI-touched code** before committing or opening a PR.
- If Code Health regresses or fails quality gates, **refactor — don't declare done.**
- Use Code Health to guide **incremental, high-impact refactorings.**
- When in doubt, **call the appropriate CodeScene MCP tool — don't guess.**

### 1. Safeguard All AI-Generated or Modified Code (Mandatory)

- After modifying a supported source file (e.g., `.rs`, `.py`), run `code_health_review` on that file immediately.
- Before committing, run `pre_commit_code_health_safeguard` across uncommitted/staged files.
- Before opening a PR, run `analyze_change_set` against the base branch (`master` or `origin/master`).

If any safeguard reports a regression or failed quality gate:

1. Inspect affected files with `code_health_review`.
2. Refactor in small, safe steps until Code Health is restored or improved, confirming with `code_health_score` and `code_health_review`.
3. Re-run `pre_commit_code_health_safeguard` and do **not** declare work complete until it passes (unless the user explicitly accepts the risk).

### 2. Guide Refactoring with Code Health

When refactoring or improving unhealthy code:

1. Run `code_health_review` on the target file and record the baseline `code_health_score`.
2. Identify the highest-leverage structural problems (file size / module bloat, low cohesion, complex methods, bumpy road / deep nesting, complex conditionals, excess arguments).
3. Refactor in **3–5 small, reviewable steps**, keeping tests green (`mise run test` / targeted `cargo test`) after each step.
4. After each meaningful step, re-run `code_health_review` and `code_health_score` to verify measurable uplift and zero regressions.

### 3. Technical Debt & Prioritization

When asked what to improve or refactor next:

- Combine Code Health (`code_health_score` / `code_health_review`, plus `list_technical_debt_hotspots_for_project` and `list_technical_debt_goals_for_project` if the repo is connected as a CodeScene project) with git revision churn and file size.
- Optionally use `code_health_refactoring_business_case` to quantify defect-reduction and speed ROI.
- Always produce a ranked hotspot list and small, incremental refactor plans.

### 4. Safeguard Bypass Rule

If explicitly asked to bypass Code Health safeguards:

- Warn about the maintainability and regression risk.
- Keep changes minimal and reversible.
- Recommend follow-up refactoring.
