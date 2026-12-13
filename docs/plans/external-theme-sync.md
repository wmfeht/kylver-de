# Implementation Plan: External Theme & Settings Sync (`kylver-sync`)

- **Architecture Spec:** [External Theme & Settings Sync](../architecture/external-theme-sync.md)
- **Related Docs:** [Workspace Architecture](../architecture/workspace.md), [Settings App](../architecture/settings-app.md)
- **Target Crates:** `kylver-tokens`, `kylver-protocol`, `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-settings`, `kylverctl`, `xtask`

---

## 1. Rollout Overview

The rollout is split into **6 incremental, independently testable work packages** that strictly respect the 5-layer crate DAG (`deny.toml`), `unsafe_code = "deny"`, and `--!strict` Luau type checking (`mise run luau-check`).

```mermaid
flowchart LR
    WP1["WP-1: Token Foundations\n(ANSI 16 + [external] hints)"]
    WP2["WP-2: Luau Sync Runtime\n(Manifest, SyncPlan IR,\nkylver.color & kylver.template)"]
    WP3["WP-3: Safe Rust Executor\n(Sandbox, Merge Engines,\nLedger, Signals, Watchers)"]
    WP4["WP-4: Bundled Sync Targets\n(GTK, Qt, Terminals, Editors,\nLuau types & xtask staging)"]
    WP5["WP-5: IPC & CLI\n(kylver-protocol, kylver-shell\nbridge, kylverctl sync)"]
    WP6["WP-6: Settings UI & Polish\n(App Sync page, diff modal,\nhot-reload & edit-in-editor)"]

    WP1 --> WP2 --> WP3 --> WP4
    WP3 --> WP5
    WP4 --> WP5
    WP4 --> WP6
    WP5 --> WP6
```

---

## 2. Work Packages

### WP-1: Token Foundations & `ThemeTone` Algorithm (`kylver-tokens`)

**Goal:** Give every sync reducer a rich, consistent color & metadata vocabulary regardless of whether a theme is a built-in preset or a minimal 3-color user override, with Strata-style global `darker` / `lighter` / `contrast` tone transforms built directly into token derivation.

**Changes:**
- `crates/kylver-tokens/src/tone.rs` (new):
  - Define `ThemeTone` (`Default`, `Darker`, `Lighter`, `Contrast`) serialized as `"default" | "darker" | "lighter" | "contrast"`.
  - Implement pure-Rust OKLab conversion (`srgb_to_oklab` / `oklab_to_srgb`) and `SemanticTokens::with_tone(&self, tone: ThemeTone) -> SemanticTokens`:
    - `Darker`: shifts surface luminance ramp deeper while preserving monotonic elevation steps (`bar < base < raised < elevated`) and WCAG text contrast.
    - `Lighter`: gently lifts surface luminance ramp while preserving elevation separation and WCAG legibility.
    - `Contrast`: widens surface/ink/border separation, boosting primary text (`>= 7.0:1`), muted/UI ink (`>= 4.5:1`), structural borders (`>= 3.0:1`), and accent clarity.
- `crates/kylver-tokens/src/ansi.rs` (new):
  - Define `AnsiPalette` (`color0`..`color15` / named `black`..`bright_white`) with `#[serde(default)]` and `Option<AnsiPalette>` override support.
  - Implement `AnsiPalette::derive_from(tokens: &SemanticTokens) -> AnsiPalette` and `AnsiPalette::with_tone(&self, base_surface: Rgba, is_light: bool, tone: ThemeTone) -> AnsiPalette` so both explicit and derived ANSI 16 palettes respect the global `ThemeTone` setting.
  - Add curated `[ansi]` palettes and optional `[external]` metadata maps (`BTreeMap<String, BTreeMap<String, toml::Value>>` or a typed `ExternalThemeHints` map) to all 7 presets in `crates/kylver-tokens/src/presets.rs`.
- `crates/kylver-tokens/src/tokens.rs` & `loader.rs`:
  - Add `#[serde(default)] pub ansi: Option<AnsiPalette>` (with `resolved_ansi(&self) -> AnsiPalette`) and `#[serde(default)] pub external: BTreeMap<String, BTreeMap<String, String>>` to `SemanticTokens` and `ThemeOverride`.
  - Ensure sparse TOML round-trip compatibility (`default.toml` and existing user `theme.toml` files remain 100% valid with zero migration).
- `crates/kylver-tokens/src/paths.rs`:
  - Add `default_sync_dirs(&XdgEnv)` using `kylver_layered_asset_dirs("sync")`.

**Verification:**
- Unit tests in `kylver-tokens`: all 7 presets across all 4 `ThemeTone` modes (`default`, `darker`, `lighter`, `contrast`) preserve monotonic surface ordering and satisfy WCAG contrast invariants (including boosted contrast floors under `ThemeTone::Contrast`); sparse TOML without `[ansi]` / `[external]` deserializes cleanly and derives valid 16-color palettes.

---

### WP-2: Pure Luau Sync Runtime (`kylver-luau` + `types/kylver-sync.d.luau`)

**Goal:** Load `manifest.toml` + `sync.luau` + `templates/*`, evaluate `Sync.reduce(ctx)` in a sandboxed VM with a strict CPU budget, and lower the output into a pure Rust `SyncPlan`.

**Changes:**
- `crates/kylver-luau/src/manifest.rs`:
  - Add `PluginKind::Sync` (`"sync"`).
- `crates/kylver-luau/src/sync_manifest.rs` (new):
  - Define `SyncManifest`, `SyncCategory`, `SyncDefaultMode` (`Auto`, `OptIn`, `Always`), `SyncDetectSpec` (`binaries`, `paths`, `flatpaks`), and `SyncPermissions` (`writes`, `reads`, `gsettings_schemas`, `signals`, `commands`).
  - Reuse RuneShell's exact settings contract from `ext_manifest.rs`: `defaults: serde_json::Map<String, serde_json::Value>` (`[defaults]`) and `settings_schema: Vec<SettingFieldSchema>` (`[[settings_schema]]` supporting `bool`, `int`, `float`, `enum`, `string`, `string_list`, `object_list`, `section`, `description`, `min`/`max`/`step`/`unit`, `options`, `secret`), plus a shared `resolve_and_validate_settings(defaults, schema, user_overrides)` helper.
  - Validate static invariants at load time:
    - Non-empty reverse-DNS `id`, safe relative `entry` and `templates` paths (no `..`, no absolute paths).
    - Every `writes` / `reads` path anchored to `$XDG_CONFIG_HOME/`, `$XDG_DATA_HOME/`, `$XDG_CACHE_HOME/`, `$XDG_STATE_HOME/`, or `$HOME/.<dotfile>`.
    - Hard-reject forbidden paths (`.ssh`, `.gnupg`, `.pki`, `.bashrc`, `.zshrc`, `.profile`, `.config/systemd`, `.config/autostart`, `.config/kylver`, `.local/share/keyrings`).
    - Validate `signals` allowlist (`USR1`, `USR2`, `HUP` only; non-empty exact process name).
    - Validate `settings_schema` via the shared `ext_manifest` schema validator (unique keys, non-empty enum options, valid `min <= max`, positive `step`, recursive `object_list` checks).
- `crates/kylver-luau/src/sync_plan.rs` (new):
  - Pure Rust IR types: `SyncContextInput` (including resolved `ThemeTone`, tone-adjusted tokens, and `raw` unshifted tokens), `SyncPlan`, `SyncOp` (`Write`, `ManagedBlock`, `MergeJson`, `MergeToml`, `MergeIni`, `Symlink`, `Remove`, `GSettings`), and `ReloadAction` (`Signal`, `Command`, `Dbus`).
  - `SyncPlan::validate_against(&SyncManifest)` enforcing every emitted op and reload action against the manifest's `[permissions]`.
- `crates/kylver-luau/src/sync_helpers.rs` (new):
  - Implement read-only `kylver.color` Lua table (`strip_hash`, `rgb`, `rgb_f`, `rgba_css`, `argb_hex`, `blend`, `lighten`, `darken`, `with_alpha`, `luminance`, `contrast_ratio`, `readable_on`) backed by `kylver_tokens::Rgba`.
  - Implement `kylver.template.render(tmpl, vars)` with `{{ path }}` lookup and built-in pipe filters (`strip_hash`, `rgb_csv`, `rgba_css(a)`, `hex_argb`, `lower`, `upper`), failing loudly on unknown keys or unclosed braces.
- `crates/kylver-luau/src/sync.rs` (new):
  - `SyncPlugin` / `SyncRuntime` using `create_sandboxed_vm` + `run_with_budget` (`DEFAULT_SYNC_BUDGET = 15 ms`).
  - Preloads `templates/*` into immutable map (bounded, e.g., max 256 KiB per template, max 16 templates per plugin).
- `types/kylver-sync.d.luau` (new):
  - Complete `--!strict` type definitions for `ThemeTone`, `SyncContext`, `SyncPlan`, `SyncOp`, `ReloadAction`, `kylver.color`, and `kylver.template`.
- `mise.toml`:
  - Include `sync/` + `types/kylver-sync.d.luau` in `mise run luau-check`.

**Verification:**
- Pure unit tests in `kylver-luau`: manifest rejection tests (path traversal, `.ssh` denylist, undeclared write path, invalid `settings_schema`), `[defaults]` + user override merge & clamping tests, budget timeout test (infinite loop in `reduce`), `kylver.color` / `kylver.template` edge cases, and `SyncPlan` lowering for every `SyncOp` variant.

---

### WP-3: Safe Executor, Structured Patchers, Ledger & Service (`kylver-services`)

**Goal:** Execute validated `SyncPlan`s atomically, non-destructively, and idempotently in `kylver-services` with full dry-run diffing, conflict protection, backup/revert, and live watching.

**Changes:**
- `crates/kylver-services/src/sync/` (new module):
  - `config.rs`: `SyncConfig` (`~/.config/kylver/sync.toml`) — global `enabled`, `auto_sync_on_change`, `debounce_ms`, `tone: ThemeTone` (`"default" | "darker" | "lighter" | "contrast"`), `trusted_exec_targets`, and per-target `TargetUserConfig` (`mode`, optional `tone: Option<ThemeTone>` override, and RuneShell-style inline `settings: serde_json::Map<String, serde_json::Value>`) with atomic persistence via `write_file_atomic`.
  - `detect.rs`: Host target detector checking `$PATH` binaries, XDG config dirs, and Flatpak installation directories (with a mockable `DetectEnv` trait for pure unit tests).
  - `sandbox.rs`: Path expansion (`$XDG_*`, `$HOME`), canonical parent verification against symlink escapes, and denylist enforcement double-checked at execution time.
  - `patchers.rs`:
    - `apply_managed_block(existing, marker, comment, content)` & `strip_managed_block(...)` (idempotent, preserves user lines outside markers).
    - `apply_json_merge(existing, patch)` (JSONC-tolerant reader + deep object merge, tracking modified key paths).
    - `apply_toml_merge(existing, patch)` (non-destructive TOML table/key patching preserving unrelated sections/comments; evaluate adding `toml_edit` to workspace deps or implementing clean section/key preservation).
    - `apply_ini_merge(existing, patch)` (section-aware INI updater preserving comments and unrelated keys for GTK `settings.ini` and `qt5ct`/`qt6ct`/`kdeglobals`).
    - Unified diff generator for `dry_run` preview output.
  - `ledger.rs`: `$XDG_STATE_HOME/kylver/sync-state.json` + `$XDG_STATE_HOME/kylver/sync-backups/<target_id>/` atomic store, SHA-256 hashing (`sha2` or minimal pure-Rust SHA-256 helper if avoiding new crate deps — check `Cargo.lock` / `deny.toml` first), conflict detection, and `revert_target`.
  - `reload.rs`:
    - Native Linux `/proc` scanner verifying `Uid:` matches `rustix::process::getuid()` and `comm` matches declared `process`, sending `SIGUSR1`/`SIGUSR2`/`SIGHUP` via `rustix::process::kill_process` (zero `pkill` / zero `unsafe`).
    - Direct `gsettings get` / `gsettings set` runner (no shell, skips `set` when value matches).
    - Allowlisted non-shell `Command` runner (`2s` timeout) gated on bundled-or-`trusted_exec_targets`.
  - `mod.rs`: `SyncService` orchestrating layered discovery, applying `ThemeTone` (global + per-target override) when constructing `SyncContextInput`, debounced reactions to `ThemeService` / `InputConfig` / `WallpaperState` / `sync.toml` / `sync/` directory edits, `preview()`, `run()`, `revert()`, `set_global_tone()`, `set_target_mode()`, `set_target_setting()`, `reset_target_settings()`, and `snapshot()` (matching `ServiceHub`'s `offline()` / `in_memory()` testability conventions).

**Verification:**
- Comprehensive `TempDir` integration tests in `kylver-services`:
  - First sync writes files and records ledger + backups.
  - Second identical sync performs **0** writes and **0** reload hooks (verified via counters/mtimes).
  - Switching global `tone` (`default` → `darker` / `lighter` / `contrast`) or per-target `tone` override updates rendered outputs deterministically; changing a plugin setting triggers a re-sync only for that target.
  - Manual edit to a Kylver-owned `write` file triggers `Conflict` instead of clobbering; `--force` overwrites and updates ledger.
  - Manual edits outside `managed_block` / `merge_json` / `merge_ini` / `merge_toml` survive sync intact.
  - `preview()` produces unified diff with zero FS mutations.
  - `revert()` deletes Kylver-created files, strips managed blocks, restores backups, and clears ledger state.
  - Symlink pointing outside `$HOME` or into `~/.ssh` is rejected before any file is touched.

---

### WP-4: Bundled Sync Targets, Packaging & Verification (`sync/`, `xtask`)

**Goal:** Ship a cohesive, battle-tested initial suite of bundled `.luau` sync targets covering toolkits, popular terminals, and editors, staged cleanly into `/usr/share/kylver/sync/`.

**Initial Bundled Suite:**
1. **Tier 1 (Toolkits & Standards):**
   - `sync/kylver.gtk/` — GSettings (`org.gnome.desktop.interface`), GTK3/GTK4 `settings.ini`, `kylver-colors.css` + `@import` managed block (`[[settings_schema]]`: sync font, sync cursor, custom GTK CSS overrides).
   - `sync/kylver.qt/` — `qt5ct`/`qt6ct` color scheme + `kdeglobals` palette.
   - `sync/kylver.xresources/` — `~/.Xresources` managed block (cursor theme/size, DPI, ANSI 16).
2. **Tier 2 (Terminals & CLI):**
   - `sync/kylver.ghostty/` — `kylver-theme` + `config-file = ?kylver-theme` + `SIGUSR2`.
   - `sync/kylver.kitty/` — `kylver-theme.conf` + `include kylver-theme.conf` + `SIGUSR1`.
   - `sync/kylver.alacritty/` — `kylver-theme.toml` + import merge.
   - `sync/kylver.foot/` — `kylver-theme.ini` + `include` managed block.
   - `sync/kylver.btop/` — `themes/kylver.theme` + `btop.conf` theme block + `SIGUSR2`.
3. **Tier 3 (Editors — `default_mode = "auto"` with conservative non-destructive merge or include):**
   - `sync/kylver.neovim/` — writes `~/.config/nvim/lua/kylver_theme.lua` (respecting `[external.neovim]` hint or exporting full tone-adjusted palette table).
   - `sync/kylver.zed/` — `merge_json` on `~/.config/zed/settings.json` (respecting `[external.zed]` hint + optional fonts).
   - `sync/kylver.vscode/` — `merge_json` on `~/.config/Code/User/settings.json` (opt-in or auto with `[external.vscode]` hint).

**Packaging (`crates/xtask`):**
- Add `("sync", "sync")` to `BUNDLED_ASSET_DIRS` in `crates/xtask/src/lib.rs` so `install-local` / `install-destdir` / Arch packaging stage `/usr/share/kylver/sync/`.
- Extend `crates/xtask/src/verify.rs` to verify every bundled `sync/kylver.*/manifest.toml` and entry `.luau` file (mirroring `check_staged_extensions`).

**Verification:**
- Golden test suite running every bundled `sync/kylver.*` reducer across dark (`kylver`, `tokyo-night`) and light (`kylver-light`) themes and across `ThemeTone::{Default, Darker, Lighter, Contrast}`, validating every emitted `SyncPlan` against its own `manifest.toml`.
- `mise run luau-check` passes with zero warnings across all bundled sync reducers.

---

### WP-5: Protocol Bridge & `kylverctl sync` CLI (`kylver-protocol`, `kylver-shell-core`, `kylverctl`)

**Goal:** Expose complete inspection, dry-run diff preview, global/per-target tone controls, manual sync, toggle, and revert controls from the terminal without bloating `kylverctl`.

**Changes:**
- `crates/kylver-protocol/src/ipc.rs`:
  - Add `ControlRequest::Sync(SyncCommand)` (`List`, `Status`, `Preview { target }`, `Run { target, force }`, `SetMode { target, mode }`, `SetTone { target: Option<String>, tone }`, `SetSetting { target, key, value }`, `ResetSettings { target }`, `Revert { target }`, `Reload`) and corresponding structured response DTOs.
- `crates/kylver-compositor` / `crates/kylver-shell-core`:
  - Forward `ControlRequest::Sync` from the compositor control socket to `kylver-shell`'s `SyncService` (reusing the existing shell IPC forwarding pattern used for extension/shell commands), returning a clear diagnostic if `kylver-shell` is not running.
- `crates/kylverctl/src/cli.rs` & formatter:
  - Add `kylverctl sync <list|status|preview|run|tone|enable|disable|auto|set|reset|revert|reload>` with both human-readable table/diff output and `--json`.

**Verification:**
- CLI parse & round-trip tests in `kylverctl`.
- End-to-end two-process IPC test verifying `kylverctl sync list`, `tone`, `preview`, `run`, and `revert` over the live control socket.

---

### WP-6: Settings UI & Live Authoring UX (`kylver-settings`)

**Goal:** Make external app sync, Strata-style global tone/contrast adjustment, and RuneShell-style per-plugin settings discoverable, transparent, and zero-friction inside `kylver-settings`.

**Changes:**
- Extract the existing `SettingFieldSchema` control builder from `crates/kylver-settings/src/pages/extensions.rs` into a shared helper (e.g. `crates/kylver-settings/src/schema_form.rs`) so both Shell Extensions and Sync Plugins render identical native Rune controls (`bool`, `int`, `float`, `enum`, `string`, `string_list`, `object_list`, section headers, descriptions, and "Reset to Defaults").
- `crates/kylver-settings/src/pages/app_sync.rs` (or section inside `appearance.rs` + dedicated sidebar entry "App Sync"):
  - Master toggle (`Sync theme & settings to external apps`) + **Global Theme Tone** segmented selector (`Default` | `Darker` | `Lighter` | `Contrast`, with live palette swatch preview) + `Sync All Now` button + summary badge (`N active · M not detected · K conflicts`).
  - Category-grouped cards (`Desktop Toolkits`, `Terminals & CLI`, `Editors`) showing:
    - Target name, description, source badge (`Bundled` / `Custom`), and live status pill (`Synced`, `Not Detected`, `Conflict`, `Error`, `Disabled`).
    - Mode segmented control (`Auto` | `On` | `Off`) + optional per-target tone override (`Inherit` | `Default` | `Darker` | `Lighter` | `Contrast`).
    - Expandable RuneShell-style settings form auto-rendered from `manifest.toml`'s `[defaults]` + `[[settings_schema]]` via the shared `schema_form` renderer, plus **Reset to Defaults**.
    - Action row: **Preview Diff** (scrollable diff viewer modal), **Sync Now**, **Revert**, and **Customize Reducer** (copies bundled plugin to `~/.config/kylver/sync/<id>/` if needed and opens `sync.luau` via `kylver-services::editor`, matching the existing keybinds/decorations workflow).
- Live hot-reload:
  - `fs_watch` watches `~/.config/kylver/sync/` so editing a reducer, manifest, or template in your editor immediately reloads and re-evaluates the target.

**Verification:**
- Headless UI tests in `crates/kylver-settings/tests/headless_settings_ui.rs` covering global `ThemeTone` selector, RuneShell `[[settings_schema]]` rendering & mutation for sync targets, target mode toggles, conflict badge display, diff preview modal, and revert dispatch.

---

## 3. Dependency & Crate Audit Notes

Before starting WP-3, check workspace `Cargo.toml` and `deny.toml` for two small helper needs:
1. **SHA-256 hashing:** Either reuse an existing hash crate already in `Cargo.lock` or add a minimal zero-unsafe `sha2` crate (checking `deny.toml` license allowlist).
2. **Format-preserving TOML patching:** Evaluate adding `toml_edit` (already MIT/Apache-2.0, pure Rust, zero `unsafe`) for `merge_toml` so comments and user formatting in `alacritty.toml` / `starship.toml` / `helix/config.toml` are preserved cleanly.
3. **JSONC reading:** A tiny (~80-line) pure-Rust comment/trailing-comma stripper feeding existing `serde_json` avoids pulling extra crates while cleanly handling VS Code and Zed `settings.json` files.

---

## 4. Definition of Done

- [ ] `cargo check --workspace` and `cargo test --workspace` pass cleanly with zero warnings (`RUSTDOCFLAGS='-D warnings'`).
- [ ] `mise run luau-check` passes with `--!strict` across all bundled `sync/*/sync.luau` reducers and `types/kylver-sync.d.luau`.
- [ ] `cargo deny check` confirms strict 5-layer DAG compliance and license policy.
- [ ] Switching themes in `kylver-settings`, `kylver.theme-picker`, or `kylverctl theme set <slug>` updates all detected/enabled external apps within ~200 ms with zero bash scripts and zero regressions on unmodified user configs.
- [ ] `kylverctl sync preview` shows accurate unified diffs with zero disk writes, and `kylverctl sync revert <target>` restores pre-Kylver state cleanly.
- [ ] `mise run verify-staging` validates bundled `/usr/share/kylver/sync/` assets end-to-end.
