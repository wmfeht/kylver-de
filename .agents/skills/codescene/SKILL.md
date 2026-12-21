---
name: codescene
description: >-
  Use when safeguarding modified source files, refactoring unhealthy code toward
  Code Health 10.0, prioritizing technical debt hotspots, or running pre-commit
  and pre-PR CodeScene MCP checks.
---

# CodeScene Code Health

Use the CodeScene MCP tools as the single source of truth for structural
maintainability. Target **Code Health 10.0** — 9+ is not "good enough." Always
call the appropriate MCP tool rather than guessing.

> If CodeScene MCP tools are unavailable in the current session, do not invent
> scores; tell the user CodeScene checks were skipped and rely on `mise run check`.

## 1. Safeguard AI-Generated and Modified Code

Run safeguards at three points in the workflow:

1. **After editing a supported source file** (e.g., `.rs`, `.py`): run
   `code_health_review` on the file immediately.
2. **Before committing**: run `pre_commit_code_health_safeguard` across
   uncommitted/staged files.
3. **Before opening a PR**: run `analyze_change_set` against `master` (or
   `origin/master`).

If any safeguard reports a regression or failed quality gate:

1. Inspect affected files with `code_health_review`.
2. Refactor in small, safe steps until Code Health is restored or improved,
   confirming with `code_health_score` and `code_health_review`.
3. Re-run `pre_commit_code_health_safeguard` and do not declare work complete
   until it passes (unless the user explicitly accepts the risk).

## 2. Guide Refactoring with Code Health

When refactoring or uplifting unhealthy code toward 10.0:

1. Run `code_health_review` on the target file and record the baseline
   `code_health_score`.
2. Target the highest-leverage structural problems first (file size / module
   bloat, low cohesion, complex methods, bumpy road / deep nesting, complex
   conditionals, excess arguments).
3. Refactor in **3–5 small, reviewable steps**, keeping tests green
   (`mise run test` or targeted `cargo test`) after each step.
4. Re-run `code_health_review` and `code_health_score` after each meaningful
   step to confirm measurable uplift and zero regressions.

## 3. Prioritize Technical Debt

When asked what to improve or refactor next:

- Combine `code_health_score` / `code_health_review` with git revision churn and
  file size.
- If the repository is connected as a CodeScene project, also run
  `list_technical_debt_hotspots_for_project` and
  `list_technical_debt_goals_for_project` (selecting the project first via
  `select_project` if needed).
- Optionally run `code_health_refactoring_business_case` to quantify
  defect-reduction and velocity ROI.
- Return a ranked hotspot list paired with small, incremental refactor plans.

## 4. Safeguard Bypass Rule

If the user explicitly asks to bypass Code Health safeguards:

- Warn about the maintainability and regression risk.
- Keep changes minimal and reversible.
- Recommend follow-up refactoring.
