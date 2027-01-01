# Semantic Tokens, External Sync & Luau Platform

Kylver drives all visual styling from a single semantic token schema (`kylver-tokens`) and replaces bash desktop glue with six sandboxed, statically typed `--!strict` Luau plugin families (`kylver-luau`).

## 1. Semantic Tokens & Layered Configuration (`kylver-tokens`)

- **Dark-first semantic schema:** One TOML token model drives the compositor SSD, shell panels, notifications, lock screen, Settings app, and external theme sync:
  - `surface.*`, `border.*`, `text.*`, `space.*`, `typography.*`, `motion.*`, `transparency.*`, `effects.*`
  - Curated dark and light presets ship in `data/themes/`; tone/contrast transforms (`default`, `darker`, `lighter`, `contrast`) derive palette variants deterministically (`tone/`).
  - **ANSI 16 palette (`ansi.rs`):** Deterministically derived from `SemanticTokens` unless explicitly overridden via `[ansi]`, alongside optional `[external.<target>]` hints for native app themes.
- **Parametric roundness (`0–200%`):** A single roundness multiplier computes concentric inner radii consistently across `kylver-gpu` SDF window clipping, `kylver-ssd` chrome, and `kylver-kit` surfaces.
- **Layered immutable defaults + atomic hot-reload (`loader/`, `paths.rs`):** Immutable defaults live in `/usr/share/kylver/`; user overrides live sparsely in `~/.config/kylver/`. Merging defaults + overrides at load time removes configuration migration scripts, and atomic write-rename + `inotify` reload keeps every component live-synced without restarts.

## 2. Sandboxed Luau Runtime (`kylver-luau`)

All scripting runs inside a vendored `mlua` Luau VM (`sandbox.rs`) enforcing strict isolation:

- **Zero ambient I/O:** Standard `os`, `io`, `package`, and shell execution APIs are removed. Every host interaction goes through an explicit, capability-gated API defined per plugin family.
- **Execution budgets:** Every plugin invocation runs under instruction and wall-clock time budgets (`run_with_budget`); an infinite loop or runtime error isolates to that plugin without stalling the compositor or crashing `kylver-shell`.
- **Declarative manifests & settings schemas:** Each plugin carries a `manifest.toml` declaring metadata, capabilities, defaults, and an optional `settings_schema` (`bool`, `int`, `float`, `enum`, `string`, `string_list`, `object_list` with descriptions, bounds, units, and section headers) that `kylver-settings` renders automatically into native controls.
- **Layered discovery & hot-reload:** User plugins in `~/.config/kylver/<family>/<id>/` override bundled `/usr/share/kylver/<family>/<id>/` plugins of the same ID. `inotify` watchers (`watcher.rs`, `ext_watcher.rs`) hot-reload changes automatically.
- **Static typing (`types/`):** Every plugin family has a dedicated host definition file (`types/kylver-{layout,decoration,shell,workflow,sync}.d.luau`) verified by `luau-compile` and `luau-lsp analyze` in `mise run luau-check`.

## 3. The Six Plugin Families

| Family | Bundled Dir | Host Defs | Runtime Contract |
| --- | --- | --- | --- |
| **Layouts** | `layouts/` (`dwindle`, `floating`, `master`, `scroll`) | `types/kylver-layout.d.luau` | Pure layout calculation returning transform-rich `WindowPose` tables; falls back to Rust layouts on error. |
| **Decorations** | `decorations/` (`default`, `compact`, `left`) | `types/kylver-decoration.d.luau` | Pure declarative titlebar and tab-strip chrome recipes consumed by `kylver-ssd` and aligned with `hit_test.rs`. Window frame borders, shadows, glows, corner radii, overview cards, and drop-target highlights come exclusively from `kylver-tokens` (`window_styles` + `SemanticTokens`). |
| **Workflows & Keybinds** | `workflows/` (`keybinds`) | `types/kylver-workflow.d.luau` | Registers `kylver.chord(id, default_keys)` bindings merged with declarative `~/.config/kylver/keybinds.toml` overrides and `[lockscreen]` policy, allowing GUI chord rebinding while preserving scripted workflow logic. |
| **Shell Extensions** | `extensions/` (18 bundled) | `types/kylver-shell.d.luau` | Emit declarative `ViewNode` UI trees (bar widgets, popups, carousels, modals) rendered by `kylver-shell-ui` against `ShellSnapshot` and `HostBridge`. Includes system modals (`kylver.polkit`, `kylver.portal-picker`, `kylver.menu-dialog`) and daily-driver widgets (`audio`, `bluetooth`, `capture`, `clock`, `indicators`, `keyboard-layout`, `media`, `monitor`, `network`, `notifications`, `perf`, `power`, `stay-awake`, `tray`, `workspaces`). Theme Picker, Wallpaper Picker, On-Screen Display (OSD), Clipboard History, and Emoji Picker are native Rust/Rune overlays in `kylver-shell-ui` (`kylver.theme-picker`, `kylver.wallpaper-picker`, `osd-hud`, `kylver.clipboard`, `kylver.emojis`). |
| **External Theme Sync** | `sync/` (17 bundled) | `types/kylver-sync.d.luau` | Pure reducers emitting declarative `SyncPlan` IR executed by Rust (`kylver-services::sync`). |
| **Launcher Search Providers** | `search_providers/` (`kylver.apps`, `kylver.menu`, `kylver.windows`, `kylver.calculator`, `kylver.command-runner`) + native Rust `kylver.files` | `types/kylver-search.d.luau` | Pure query handlers returning bounded, validated rows and typed actions; see §3.1 below. |

### 3.1 Launcher Search Providers

Most default search features ship as independent `--!strict` `.luau` plugins under `search_providers/` (installed to `/usr/share/kylver/search_providers/` or overridden via `$KYLVER_SEARCH_PROVIDERS_DIR`); `kylver.files` ships as a native Rust bundled provider in `kylver-services` backed directly by the streaming `file_index` and `PathMatcher` engine (and remains overridable via the same plugin ID or `prefix:/`):

- **Install or add a custom prefix:** place a folder containing `manifest.toml` and `init.luau` in `~/.config/kylver/search_providers/<id>/`. See `tests/fixtures/search_providers/user.bookmarks/` for a custom prefix (`bm:` with alias `b:`) example.
- **Replace a built-in provider:** use the same `id` in `~/.config/kylver/search_providers/<id>/` to override a bundled provider cleanly without triggering a conflict.
- **Enable or disable:** set `enabled_by_default = false` in `manifest.toml`, or toggle built-in feature flags (`show_open_windows`, `enable_calculator`, `enable_command_runner`, `max_recent`) in **Settings → Launcher**.
- **Conflict resolution:** a predicate (`prefix:@`, `prefix:/`, `prefix:=`, `prefix:>`, `named:calculator.implicit`, or any custom prefix/alias) allows at most one active replacement plugin. If two or more plugins claim the same predicate (or collide dynamically), Kylver rejects every competing claimant without calling any of them, routes directly to the trusted built-in default (or literal built-in search for custom-only prefixes), keeps disabled defaults disabled, emits a deduplicated notification with a **Manage** action, and shows the diagnostic in both the launcher and **Settings → Launcher** without moving the launcher's top edge. Removing a conflicting plugin restores the survivor and clears the diagnostic immediately.

## 4. External Theme & Settings Sync (`kylver-sync`)

`kylver-sync` propagates theme tokens, ANSI 16 palettes, fonts, cursor settings, and per-app hints to external Linux apps without shell scripts:

```mermaid
flowchart LR
    Tokens["kylver-tokens +\nsync.toml"] --> Context["SyncContext\n(tokens, ANSI 16, tone, fonts,\ncursor, bounded read-only files)"]
    Context --> Reducer["Sandboxed sync.luau\n(15 ms budget, pure)"]
    Reducer --> Plan["SyncPlan IR\n(write, managed_block, merge_*,\ngsettings, signal, command)"]
    Plan --> Exec["Rust Sync Executor\n(manifest allowlists + SHA-256 ledger)"]
    Exec --> Apps["External App Configs +\nSame-UID Reload Signals"]
```

- **Pure reducer + declarative `SyncPlan` IR (`kylver-luau::sync`, `sync_plan.rs`):** Each target's `sync.luau` inspects `SyncContext` and returns structured operations (`write`, `managed_block`, `merge_ini`, `merge_toml`, `merge_json`, `symlink`, `remove`, `gsettings`, `signal`, `command`). Reducers never touch the filesystem or spawn processes directly.
- **Static security boundaries (`sync_manifest.rs`, `kylver-services::sync::execute`):**
  - Every mutated path, read-only input (capped at 512 KiB), GSettings schema, reload signal, and allowlisted non-shell command must be statically declared in `manifest.toml`.
  - The Rust executor enforces a sensitive-path denylist, canonical parent symlink checks, same-UID process signaling via `/proc` + `rustix`, and explicit user approval in `sync.toml` before running commands from non-bundled plugins.
- **Atomic ledger, conflict safety & revert (`ledger.rs`, `preview.rs`):**
  - `debounce_ms` (default 150 ms) coalesces rapid theme/slider edits; unchanged content hashes make startup reconciliation and repeat runs zero-write no-ops.
  - `managed_block` and `merge_*` preserve user edits; full `write` files detect SHA-256 drift and pause in `conflict` state rather than overwriting manual changes.
  - Supports dry-run diffs (`kylverctl sync preview`), immediate runs, and clean revert (`kylverctl sync revert`), plus auto-rendered controls and "Edit Reducer" copy-on-edit inside `kylver-settings`.
- **17 bundled first-party targets (all `default_mode = "opt-in"`; plugins stay disabled until explicitly enabled by the user):**
  - **Toolkits:** `kylver.gtk` (GSettings + `settings.ini` + `kylver-colors.css`), `kylver.qt` (`qt5ct`/`qt6ct`/`kdeglobals`), `kylver.xresources`.
  - **Terminals & CLI:** `kylver.ghostty` (`SIGUSR2`), `kylver.kitty` (`SIGUSR1`), `kylver.alacritty`, `kylver.foot`, `kylver.btop` (`SIGUSR2`), `kylver.fastfetch`, `kylver.tmux`, `kylver.opencode-cli`.
  - **Editors:** `kylver.neovim`, `kylver.zed`, `kylver.vscode`.
  - **Desktop apps:** `kylver.obsidian`, `kylver.opencode-desktop`, `kylver.strata`.

## 5. Theme & Window Chrome Separation

Window frame styling and chrome geometry are strictly separated (#825):

- **Frame styling (`kylver-tokens`):** `window_styles` and `SemanticTokens` are the single source of truth for window frame borders, shadows, glows, corner radii, motion springs, overview card highlights, drag `drop_target` highlights, floating elevation lift, and shell-surface inheritance (`kylver-shell-ui::decoration_bridge`).
- **Chrome recipes (`decorations/`):** Luau decoration packs (`kylver.default`, `kylver.compact`, `kylver.left`) are pure declarative recipes governing only floating titlebar and tab-strip chrome (`height`, `padding`, `title_align`, `button_side`, ordered `buttons`, `button_style`, `divider`, `background`, tab `style`, `close_visibility`, active/urgent/hover colors, icon/title truncation, and conditional `when` rules).
- **Layout contract (`layouts/`):** `WindowPose` exposes only structural `chrome: ("none" | "titlebar")?` alongside `tab_strip: TabStripPose?`, with no style names leaking from layouts.
