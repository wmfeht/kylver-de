---
name: kylver-dev-verify
description: >-
  Use this skill when verifying features, reproducing bugs, inspecting rendered
  UI or screenshots, or running end-to-end tests during kylver-de development
  with isolated headless drivers and private automation endpoints.
---

# Kylver Development Verification

Use this runbook to pick the fastest reliable verification layer during
`kylver-de` development. For detailed `kylverctl drive` JSONL wire payloads and
safety rules, see [kylver-computer-use](../kylver-computer-use/SKILL.md) and
[docs/architecture/computer-use.md](../../../docs/architecture/computer-use.md).

## Choose the Right Verification Layer

Start at the lowest layer that exercises the behavior you changed. Reserve live
PC checks for final hardware, GPU, and installed-package verification.

1. **Layer 1 — Headless unit & model tests**
   - `mise run test` (never bare `cargo test`, so tests stay isolated from the
     host Wayland/D-Bus session).
   - `mise run test-compositor` for headless Wayland compositor tests.
   - `mise run test-harness` for Rune shell/bar/widget tests.
   - `mise run test-tear-all` for Tear model-based state-machine suites.
2. **Layer 2 — Offline & headless JSONL scenarios (default autonomous loop)**
   - `mise run test-scenarios` runs all suites under
     `tests/scenarios/{audio,bluetooth,desktop,launcher,settings}/*.jsonl`.
   - Validate and list without launching fixtures:
     `mise run test-scenarios -- --list tests/scenarios/desktop/*.jsonl`.
   - Run one variant:
     `mise run test-scenarios -- --select switch-workspace/virtual tests/scenarios/desktop/*.jsonl`.
   - Add or extend a JSONL scenario whenever fixing compositor, layout, output,
     modal, launcher, settings, or audio regressions.
3. **Layer 3 — Isolated real-app & service E2E (autonomous, zero human clicks)**
   - Isolated runs create a private Wayland display, private D-Bus, and a
     private AT-SPI bus with `IsEnabled=true`, leaving the host desktop
     untouched.
   - Shell panels: `mise run test-panel-inspection` (isolated v12 `observe_panel`).
   - PipeWire audio: `mise run test-audio-inspection` (private PipeWire server).
   - GTK4 / modals: `mise run test-zenity`.
   - Browser / forms: `mise run test-firefox`.
   - Strata flows: `mise run demo-strata` (supports `--overlays`, `--create`,
     `--rename`, `--record`).
   - Strata QA bundle: `mise run qa-strata -- --desktop --record --video`
     (writes logs, JSONL traces, PNGs, and optional MP4s).
   - Multi-app focus/input: `mise run demo-desktop` (Strata, Firefox, Settings).
   - Compositor live-channel interruption/lock/release tests: `live_` tests in
     `kylver-compositor`.
4. **Layer 4 — Ad-hoc headless UI inspection**
   - Launch `kylver-dev-driver --isolated --stdio` against the target app or
     fixture (see [kylver-computer-use](../kylver-computer-use/SKILL.md) for
     `--app-exec`, `--with-firefox`, `--with-settings`, and `--record`).
   - Drive a single session: `hello` → `desktop.snapshot` → `ui.wait` →
     `ui.inspect` / `ui.find` → `ui.screenshot` (with `annotate` marks) →
     `input.perform` / `window.manage` / `desktop.manage`.
   - Save delivered PNGs (or `--record` MP4s) inside an owner-only scratch
     directory and inspect them directly.
5. **Layer 5 — Diagnostics on a running desktop**
   - Check broker readiness without prompting or stealing focus:
     `kylverctl doctor --automation --json` and a zero-grant `hello`
     (`"request": []`).
   - Kylver ships no built-in consent modal, approval service, or STOP badge.
     Connecting with a non-empty `hello.request` returns `"granted": []`
     immediately, and non-diagnostic requests return a structured `denied`
     refusal.
   - Never retry against the live desktop after a private socket fails, or
     mutate user desktop settings (such as `org.a11y.Status.IsEnabled`) without
     asking.
   - On any active compositor live integration channel, `Super+Escape`, lock,
     protected surfaces, suspend, device removal, or disconnect terminate
     access and atomically release held keys and pointer buttons.

## Quick Lookup by Subsystem Changed

| Subsystem changed | Primary autonomous checks | Optional live check |
| --- | --- | --- |
| Compositor, layouts, outputs, modals | `mise run test-compositor`, `mise run test-scenarios`, `mise run test-tear-compositor`, `mise run test-tear-wayland-core` | `doctor --automation`, `desktop.snapshot`, `ui.screenshot` |
| Shell UI, bar, launcher, settings | `mise run test-harness`, `mise run test-panel-inspection`, `tests/scenarios/{launcher,settings}/*.jsonl`, `mise run test-tear-ui` | Capture target output/window and visually inspect |
| Broker, AT-SPI, marks, live channel | `kylver-broker` tests via `mise run test`, `kylver-compositor` `live_` tests, `mise run demo-strata -- --overlays` | `doctor --automation --json` (verifies `granted: []`, `atspi_bus`, `atspi_registry`) |
| PipeWire / audio services | `mise run test-audio-inspection`, `tests/scenarios/audio/*.jsonl` | Offline/isolated verification only; live audio has no built-in consent prompt |
| Wayland apps, focus, input | `mise run test-zenity`, `mise run test-firefox`, `mise run qa-strata`, `mise run demo-desktop` | Only for GPU/hardware behavior not reproducible headlessly |

## Visual & AT-SPI Verification Checklist

- **Chunked image delivery:** Call `image.read` on `image.handle` from offset
  `0` until `next_offset` is `null`. Verify the PNG signature, dimensions, and
  byte count before saving.
- **Inspect rendered pixels:** Open saved PNGs (and mark overlays) to confirm
  layout, legibility, clipping, and non-overlapping tag placement. Do not rely
  only on JSON status fields.
- **Verify isolation & coverage:** Check `"isolation"` in `hello` and
  `coverage` (`complete` vs. `frame_only` vs. `unreachable`) in
  `doctor.automation`.
- **AT-SPI prerequisites & limits:**
  - Do not enable `org.a11y.Status.IsEnabled` globally on the host desktop.
    Isolated `kylver-dev-driver --isolated` sessions run a private AT-SPI bus
    with `IsEnabled=true` without touching the host setting.
  - Apps without an accessible tree (or Chromium/Electron without bridge flags)
    remain verifiable via screenshots and pointer/keyboard input where
    supported.
- **Stale references & mutations:** Re-observe after focus changes, frame
  drifts, or revocations. Never replay an uncertain mutation automatically.

## Pre-Finish Quality Gates

Before finishing code changes:

1. Run `code_health_review` on edited source files and
   `pre_commit_code_health_safeguard` before committing (target Code Health
   10.0 via the [`codescene`](../codescene/SKILL.md) skill).
2. Run `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`,
   `typos`, `luau-check`).
