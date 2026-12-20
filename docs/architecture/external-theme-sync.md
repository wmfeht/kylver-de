# Architecture: External Theme & Settings Sync (`kylver-sync`)

- **Status:** Implemented
- **Scope:** `kylver-tokens`, `kylver-luau`, `kylver-protocol`, `kylver-services`, `kylver-shell-core`, `kylver-settings`, `kylverctl`, `xtask`, `sync/`, `types/kylver-sync.d.luau`
- **Related:** [Workspace Architecture](./workspace.md), [ADR-001: Shell Boundary & Protocol](./adr-001-shell-boundary-and-protocol.md), [Settings App](./settings-app.md)

---

## 1. Summary & Motivation

`kylver-de` already maintains a single, live-reloaded source of truth for desktop appearance and preferences:

- **Theme tokens** (`~/.config/kylver/theme.toml` → `kylver-tokens::SemanticTokens`),
- **Wallpaper state** (`~/.config/kylver/wallpaper.toml` → `WallpaperState`),
- **Input & cursor settings** (`~/.config/kylver/input.toml` → `InputConfig`),
- **Shell preferences** (`~/.config/kylver/shell.toml` → `ShellConfig`), and
- **XDG Desktop Portal `Settings`** (`org.freedesktop.appearance`: `color-scheme`, `accent-color`, `contrast` via `kylver-portal`).

However, portal hints alone only reach modern portal-aware apps (libadwaita, Firefox, Chrome). Terminals (Ghostty, Kitty, Alacritty, Foot, WezTerm), editors (Neovim, Zed, VS Code), GTK3/GTK4 CSS & GSettings, Qt5/Qt6 (`qt5ct`/`qt6ct`/`kdeglobals`), CLI tools (`btop`, `tmux`, `starship`), and legacy XWayland apps (`~/.Xresources`) each expect their own config format, file location, and reload mechanism.

Projects like Omarchy solve this with ad-hoc directories of bash scripts, `sed`/`awk` regexes, hardcoded paths, and `pkill` invocations—which are fragile, hard to test, prone to clobbering user customizations, and difficult to reason about or revert.

`kylver-de` solves this with the same pure-reducer architecture that powers `kylver-core` and `kylver-luau` layouts/decorations:

> **Every external sync target is a sandboxed `--!strict` `.luau` reducer with a `manifest.toml` and optional `templates/` bundle.**
> It maps an immutable `SyncContext` to a declarative `SyncPlan` of typed filesystem, structured-merge, GSettings, and reload operations.
> **Zero shell scripts, zero filesystem I/O, and zero process execution occur inside Luau.**

### Design Goals

1. **Pure, Deterministic, Testable Reducers:** `(SyncContext, Templates, TargetSettings) -> SyncPlan`. Every bundled and user sync target can be golden-tested in milliseconds with zero filesystem or D-Bus side effects.
2. **Zero Bash Glue:** No `sh -c`, no `sed` pipelines, no `pkill` scripts. File writes are atomic, structured merges (`json`/`jsonc`/`toml`/`ini`) and `managed_block` updates are native Rust, and reload signals are sent natively via `/proc` + `rustix` (same-UID only).
3. **Manifest-Enforced Sandboxing:** Every path read/written, GSettings prefix touched, and reload signal/hook triggered must be declared statically in `manifest.toml` and enforced by the Rust executor before any side effect occurs.
4. **Non-Destructive Coexistence & Clean Revert:** Prefer app-native include files and delimited managed blocks over full-file overwrites. Track SHA-256 content hashes and first-touch backups in a state ledger (`$XDG_STATE_HOME/kylver/sync-state.json`) so hand-edited files are never silently clobbered, unchanged runs perform zero disk writes/reloads, and any target can be previewed (`--dry-run` unified diff) or cleanly reverted.
5. **Works for Any Theme Automatically, with Native Overrides When Available:** Derive a complete 16-color ANSI palette + surface/accent tokens automatically from any `SemanticTokens` theme, while letting themes optionally declare `[external.<target>]` hints (e.g. a native Neovim colorscheme or Zed built-in theme name).
6. **Strict Layering Compliance (`deny.toml`):** Zero `kylver-services` or external sync I/O inside the `kylver` compositor; zero `mlua`/`tokio` inside `kylverctl`; `unsafe_code = "deny"` preserved everywhere.

### Non-Goals

- Arbitrary shell-script execution or imperative post-install hooks inside sync plugins.
- Writing system-wide files outside `$HOME` (e.g. `/etc/*` or `/usr/*` — SDDM/Plymouth system-level theming requires Polkit elevation and is explicitly out of scope for v1).
- Replacing `org.freedesktop.impl.portal.Settings` in `kylver-portal` (portal settings remain authoritative for `org.freedesktop.appearance`; `kylver-sync` complements them for non-portal apps and toolkits).

---

## 2. System Architecture & Data Flow

```mermaid
flowchart TB
    subgraph Sources["Canonical Desktop State (Layer 0 / Layer 3)"]
        Theme["theme.toml\n(SemanticTokens + ANSI 16 + [external])"]
        Input["input.toml\n(cursor theme/size, repeat)"]
        Wall["wallpaper.toml\n(active wallpaper path & fit)"]
        SyncCfg["sync.toml\n(global + per-target toggles & settings)"]
    end

    subgraph Runtime["SyncService (kylver-services, hosted in kylver-shell)"]
        Watch["Debounce & Change Trigger\n(inotify + ThemeService / ConfigService)"]
        Disc["Layered Plugin Discovery\n(/usr/share/kylver/sync -> ~/.config/kylver/sync)"]
        Detect["Target Detector\n(PATH probe, config dir, Flatpak, reads)"]
        VM["kylver-luau SyncRuntime\n(sandboxed --!strict VM, 15ms budget)\n(SyncContext, Templates, Settings) -> SyncPlan"]
        Guard["Policy & Scope Validator\n(manifest path allowlist, no traversal,\nno symlink escape, dconf prefix check)"]
        Diff["Hash Diff & Conflict Engine\n(sync-state.json ledger + backups)"]
        Exec["Atomic Rust Executor\n(write_file_atomic, JSON/TOML/INI merge,\nmanaged_block, symlink, gsettings, rustix SIGUSR)"]
    end

    subgraph Surfaces["Control & Inspection Surfaces"]
        Settings["kylver-settings\n(App Sync page + live diff/status)"]
        CLI["kylverctl sync\n(list, status, preview, run, revert)"]
    end

    Theme & Input & Wall & SyncCfg --> Watch
    Watch --> Disc --> Detect --> VM --> Guard --> Diff --> Exec
    Exec --> Ledger[("$XDG_STATE_HOME/kylver/sync-state.json\n+ backups/")]
    Settings <--> Runtime
    CLI <-->|"IPC via kylver -> kylver-shell"| Runtime
```

### Process Ownership & Crate Placement

| Crate | Layer | Responsibility |
| --- | --- | --- |
| `kylver-tokens` | Layer 0 | Optional `[ansi]` 16-color terminal palette on `SemanticTokens` (with deterministic OKLab/HSL fallback derivation), optional `[external]` per-app theme hint table, and `kylver_layered_asset_dirs("sync")` helper. |
| `kylver-protocol` | Layer 0 | Wire IPC request/response types for `kylverctl sync` (`SyncCommand`: `List`, `Status`, `Preview`, `Run`, `SetEnabled`, `Revert`, `Reload`). |
| `kylver-luau` | Layer 1 | `SyncManifest` parser & validator (`sync_manifest.rs`), pure `SyncPlan` IR (`sync_plan.rs`), sandboxed `SyncRuntime` (`sync.rs`), built-in `kylver.color` color-math module, and safe `kylver.template` renderer. **Zero host FS mutation or process spawning.** |
| `kylver-services` | Layer 3 | `SyncService` (`sync/`): layered discovery, app detection, debounced watchers on `theme.toml`/`input.toml`/`wallpaper.toml`/`sync.toml`, path/symlink sandbox enforcement, structured `json`/`toml`/`ini`/`managed_block` engines, SHA-256 ledger & backups, native `/proc`+`rustix` reload signaling, and `gsettings`/`dconf` applicator. |
| `kylver-shell-core` | Layer 3 | Hosts `SyncService` inside `ServiceHub`, bridges `kylverctl sync` IPC requests, and exposes read-only sync status snapshots to shell extensions / notifications if desired. |
| `kylver-settings` | Layer 4 | "App Sync" UI inside Appearance (or dedicated Sync page): per-target status badges, enable/disable/auto mode, `[[settings_schema]]` controls, live preview diff modal, "Sync Now", and "Revert". |
| `kylverctl` | Layer 4 | Thin CLI subcommand `kylverctl sync <list|status|preview|run|enable|disable|revert|reload>` forwarding over existing IPC (zero `mlua` or `tokio`). |
| `xtask` | Tooling | Stages bundled `sync/` directory into `/usr/share/kylver/sync/` and validates every bundled `manifest.toml` + `.luau` in `verify`. |

### Why `kylver-shell` (`kylver-services`) Owns Execution

- The `kylver` compositor never stalls a DRM VSync frame on disk writes, JSON merges, or `gsettings` calls, and never imports `kylver-services`.
- `kylver-shell` already hosts `ThemeService`, `ConfigService`, `fs_watch`, `io_host`, and `tokio` + `zbus`.
- On `kylver-shell` startup or restart, `SyncService` runs an idempotent reconciliation pass: because every output is content-hashed against `sync-state.json`, a restart with unchanged state executes **zero** writes and **zero** app reload signals, while catching up automatically if `theme.toml` was edited offline.

---

## 3. Sync Plugin Anatomy & Layered Discovery

### Directory Layout

Bundled sync plugins live under top-level `sync/` (matching `layouts/`, `decorations/`, `workflows/`, and `extensions/`). Each plugin is a self-contained directory:

```text
sync/
  kylver.kitty/
    manifest.toml          # Metadata, detection, path/dconf/reload allowlists, settings_schema
    sync.luau              # Pure --!strict Luau reducer
    templates/
      theme.conf.tmpl      # Optional template assets loaded by host into ctx/templates
  kylver.gtk/
    manifest.toml
    sync.luau
    templates/
      gtk-colors.css.tmpl
  kylver.zed/
    manifest.toml
    sync.luau
```

### Layered Precedence

Discovered via `kylver_layered_asset_dirs("sync")` in ascending priority (higher overrides lower by matching `manifest.id`):

1. `/usr/share/kylver/sync/<dir>/` (immutable system defaults via `$XDG_DATA_DIRS`)
2. `$XDG_DATA_HOME/kylver/sync/<dir>/` (user-installed sync packs)
3. `$XDG_CONFIG_HOME/kylver/sync/<dir>/` (user overrides & custom reducers)

---

## 4. Manifest Schema (`manifest.toml`)

Every sync plugin declares its identity, detection rules, **static security boundaries**, and optional user settings schema in `manifest.toml`:

```toml
id = "kylver.kitty"
name = "Kitty Terminal"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "terminal"        # toolkit | terminal | editor | cli | browser | desktop
description = "Syncs Kylver theme colors, ANSI 16 palette, font, and opacity to Kitty."

# Automatic activation mode when the user has not explicitly pinned enabled/disabled in sync.toml.
# "auto" = active only when `detect` matches; "opt-in" = disabled until user enables; "always" = active unconditionally.
default_mode = "auto"

# Static list of template files inside this plugin's directory (validated relative, no `..`).
templates = [
    "templates/theme.conf.tmpl",
]

# Declarative host-side app detection (any matching rule marks the target as detected).
[detect]
binaries = ["kitty"]
paths = ["$XDG_CONFIG_HOME/kitty"]
# Optional: flatpaks = ["org.example.App"]

# Static capability & path allowlists enforced by the Rust executor.
[permissions]
# Every file written, symlinked, patched, or removed by SyncPlan MUST match one of these paths.
writes = [
    "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
    "$XDG_CONFIG_HOME/kitty/kitty.conf",
]
# Optional read-only files passed into `ctx.files` (bounded to 512 KiB per file).
reads = [
    "$XDG_CONFIG_HOME/kitty/kitty.conf",
]
# Optional GSettings schema allowlist (e.g. ["org.gnome.desktop.interface"]).
gsettings_schemas = []
# Optional reload signals allowed for this target (same-UID processes only).
signals = [
    { process = "kitty", signal = "USR1" },
]
# Optional allowlisted non-shell commands (requires explicit capability + user trust for non-bundled plugins).
commands = []

# RuneShell-compatible default setting values merged under user overrides in `sync.toml`.
[defaults]
sync_font = true
sync_opacity = true
opacity_override = 0.0
palette_style = "semantic"

# RuneShell-compatible declarative schema (`kylver-luau::ext_manifest::SettingFieldSchema`).
# Supports `type = "bool" | "int" | "float" | "enum" | "string" | "string_list" | "object_list"`,
# optional `section` grouping, `description`, `min`/`max`/`step`/`unit`, `options`, and `secret`.
[[settings_schema]]
key = "sync_font"
label = "Sync Monospace Font"
description = "Write Kylver's monospace typography token into Kitty's theme include."
section = "Appearance"
type = "bool"

[[settings_schema]]
key = "sync_opacity"
label = "Sync Background Opacity"
description = "Mirror Kylver's surface opacity token to Kitty's background_opacity."
section = "Appearance"
type = "bool"

[[settings_schema]]
key = "opacity_override"
label = "Custom Opacity Override"
description = "Leave at 0 to follow Kylver's surface opacity token, or set an explicit Kitty opacity."
section = "Appearance"
type = "float"
min = 0.0
max = 1.0
step = 0.05

[[settings_schema]]
key = "palette_style"
label = "Palette Style"
description = "Choose between full semantic colors or desaturated muted accents."
section = "Colors"
type = "enum"
options = [
    { value = "semantic", label = "Semantic", description = "Match Kylver theme colors directly" },
    { value = "muted", label = "Muted", description = "Soften ANSI saturation for long terminal sessions" },
]
```

### RuneShell-Compatible Plugin Settings Model

Sync plugins reuse the **exact** settings contract already established by RuneShell and `kylver-luau::ext_manifest`:

- **`[defaults]`** (`serde_json::Map<String, serde_json::Value>`): declares every setting key's default value in `manifest.toml`.
- **`[[settings_schema]]`** (`Vec<SettingFieldSchema>`): reuses `SettingFieldKind` (`bool`, `int`, `float`, `enum`, `string`, `string_list`, `object_list` with recursive `item_fields`), `section` grouping, and `description` tooltips verbatim.
- **Resolution & Validation:** At evaluation time, the host deep-merges user overrides from `[targets."<id>".settings]` in `~/.config/kylver/sync.toml` over `manifest.defaults`, validates/clamps values against `settings_schema` (`min`/`max`, valid enum `value`, type checks), and injects the resolved table into `ctx.settings`.
- **Shared Settings UI Renderer:** `kylver-settings` renders sync plugin settings using the exact same `SettingFieldSchema` control builder already powering `pages/extensions.rs` (including section headers, sliders with units, enum pickers, string/object list editors, and "Reset to Defaults").

### Security & Path Boundary Invariants

The Rust validator rejects any manifest or `SyncPlan` operation that violates these rules:

1. **Allowed Path Roots Only:** Every path in `permissions.writes` and `permissions.reads` must begin with a recognized user-scoped anchor: `$XDG_CONFIG_HOME/`, `$XDG_DATA_HOME/`, `$XDG_CACHE_HOME/`, `$XDG_STATE_HOME/`, or an explicit `$HOME/.<app-dotfile>` allowlisted pattern. Absolute paths outside `$HOME`, `..` components, NUL bytes, and glob wildcards (`*`) in `writes` are rejected.
2. **Sensitive Path Denylist:** Even under `$HOME`, the executor unconditionally blocks writes to sensitive security/shell-init paths (`.ssh`, `.gnupg`, `.pki`, `.bashrc`, `.zshrc`, `.profile`, `.bash_profile`, `.zprofile`, `.config/autostart`, `.config/systemd`, `.local/share/keyrings`, `.config/kylver/*`).
3. **Symlink Escape Prevention:** Before any write, the executor canonicalizes the nearest existing parent directory and verifies it remains inside `$HOME` and does not traverse into a forbidden directory. Writing through a symlink whose target lies outside the allowed root is rejected (unless the operation itself is replacing a Kylver-owned symlink recorded in `sync-state.json`).
4. **No Shell Execution:** `signals` use native `/proc/<pid>/comm` + `Uid:` inspection and `rustix::process::kill_process` strictly for `uid == getuid()`. `commands` (rare, e.g. `tmux source-file` or `xrdb -merge`) are invoked via `Command::new(program).args(args)` directly—never `sh -c`—with a hard `2s` timeout, and user-installed (non-bundled) plugins declaring `commands` require explicit user confirmation in `sync.toml` / `kylver-settings`.

---

## 5. `SyncContext` & Token Extensions

### 5.1 ANSI 16 Terminal Palette & External Hints (`kylver-tokens`)

Today `SemanticTokens` provides 18 semantic UI colors (`surface.*`, `border.*`, `text.*`) plus typography, spacing, roundness, transparency, motion, and surface effects. External terminals, editors, and CLI tools also need a full 16-color ANSI palette (`color0`–`color15`).

We extend `SemanticTokens` (backward-compatible via `#[serde(default)]`) with two optional sections:

```toml
# Optional explicit ANSI 16 palette in any theme.toml.
# When omitted, kylver-tokens deterministically derives all 16 colors from SemanticTokens.
[ansi]
black = "#15161e"
red = "#f7768e"
green = "#9ece6a"
yellow = "#e0af68"
blue = "#7aa2f7"
magenta = "#bb9af7"
cyan = "#7dcfff"
white = "#a9b1d6"
bright_black = "#414868"
bright_red = "#ff899d"
bright_green = "#b9f27c"
bright_yellow = "#ff9e64"
bright_blue = "#8db0ff"
bright_magenta = "#c7a9ff"
bright_cyan = "#a4daff"
bright_white = "#c0caf5"

# Optional per-target native theme hints (like Omarchy's per-app overrides, without bash).
# Reducers inspect `ctx.theme.external.<target>` and may select a native app theme or fall back to generated tokens.
[external.neovim]
colorscheme = "tokyonight-night"

[external.zed]
theme = "Tokyo Night"

[external.vscode]
theme = "Tokyo Night"
```

- All 7 bundled presets (`kylver`, `kylver-dark`, `kylver-light`, `tokyo-night`, `catppuccin-mocha`, `gruvbox-dark`, `nord`) ship curated `[ansi]` palettes and optional `[external]` hints.
- Any custom user theme with only `[surface]` / `[text]` / `[border]` automatically gets a WCAG-checked derived `[ansi]` palette via `AnsiPalette::derive_from(tokens)`, so **every sync plugin works on every theme with zero manual authoring**.

### 5.2 Strata-Style Global Theme Tone / Contrast Adjustment (`ThemeTone`)

Inspired by Strata's palette derivation controls, `kylver-tokens` provides a single, deterministic tone/contrast transformation applied to the theme derivation algorithm before handing tokens to sync reducers (and reusable across Kylver itself):

```rust
/// Global tone/contrast modifier applied to resolved SemanticTokens and derived palettes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeTone {
    /// Unmodified base theme tokens and derived ramps.
    #[default]
    Default,
    /// Deeper surface luminance ramp (OLED-friendly / richer darks; slightly toned-down glare on light themes)
    /// while preserving monotonic elevation steps (`bar < base < raised < elevated`) and WCAG text contrast.
    Darker,
    /// Lifted, softer surface luminance ramp (reduces harsh contrast on dark themes; airier bright surfaces on
    /// light themes) while keeping elevation separation and WCAG AA text legibility intact.
    Lighter,
    /// High-contrast separation: pushes surfaces toward deeper/cleaner extremes, sharpens borders (`border.subtle`,
    /// `border.base`) and muted ink to meet elevated WCAG floors (`>= 7.0:1` primary text, `>= 4.5:1` muted/UI
    /// ink, `>= 3.0:1` structural borders), and increases ANSI/accent clarity.
    Contrast,
}
```

#### How `SemanticTokens::with_tone(tone)` Works
1. **Perceptual OKLab Lightness & Contrast Transform:** Rather than naive RGB scaling (which shifts hues and muddies saturated accents), surface, border, text, and ANSI tokens are adjusted in perceptual OKLab (`L` lightness & bounded `C` chroma) with hue preserved.
2. **Elevation Ramp Preservation:** Surface tiers (`surface.bar`, `surface.base`, `surface.raised`, `surface.elevated`, `surface.overlay`) maintain their relative ordering and minimum perceptual step so cards, bars, and split borders never collapse into a flat slab under `darker` or `lighter`.
3. **Guaranteed WCAG Contrast Floors:** After shifting surfaces, the algorithm verifies and gently re-targets `text.strong`, `text.base`, `text.muted`, `border.*`, and `ansi.*` against `surface.base` (standard AA/AAA floors for `default`/`darker`/`lighter`, and strict boosted floors for `contrast`).
4. **Global Default + Optional Per-Target Override:**
   - Configured globally as `tone = "default" | "darker" | "lighter" | "contrast"` in `~/.config/kylver/sync.toml` (and optionally synced with or inheriting from a global appearance preference in `theme.toml`).
   - Individual targets may optionally override `tone = "inherit" | "default" | "darker" | "lighter" | "contrast"` in `sync.toml` (for example, keeping terminals `darker` while GTK/editors follow the global tone).
   - Every reducer receives the already tone-adjusted palette in `ctx.theme.*`, **plus** `ctx.theme.tone` (the active tone slug) and `ctx.theme.raw` (the unshifted base tokens) so native-theme reducers (e.g. Neovim/Zed) can react to `ctx.theme.tone` or fall back to generated colors when a non-default tone is active.

### 5.3 `SyncContext` Passed to Luau Reducers

```luau
export type ThemeTone = "default" | "darker" | "lighter" | "contrast"

export type SyncContext = {
	theme: {
		name: string,
		slug: string,
		is_light: boolean,
		tone: ThemeTone,               -- active Strata-style tone/contrast modifier applied to tokens below
		roundness: number,
		base_radius: number,
		surface: { base: string, raised: string, bar: string, elevated: string, overlay: string, accent: string, scrim: string },
		border: { subtle: string, base: string, accent: string, danger: string },
		text: { strong: string, base: string, muted: string, accent: string, danger: string, warning: string, success: string },
		palette: { [string]: string }, -- 15-color summary (derived from tone-adjusted tokens)
		ansi: { [number]: string },    -- 0..15 hex strings + named aliases (tone-adjusted)
		typography: { sans: string, mono: string, base_size: number },
		space: { xs: number, sm: number, md: number, lg: number, xl: number, bar_height: number },
		motion: { animations_enabled: boolean, spring_stiffness: number, spring_damping: number },
		transparency: { surface_opacity: number, raised_opacity: number, frosted_glass: boolean, backdrop_blur: number },
		external: { [string]: { [string]: any } }, -- optional [external.<target>] hints from active theme.toml
		raw: {                         -- unshifted base tokens before `tone` transformation (for custom overrides)
			surface: { [string]: string },
			border: { [string]: string },
			text: { [string]: string },
		},
	},
	wallpaper: {
		path: string?,
		fit: string,
	},
	input: {
		cursor_theme: string,
		cursor_size: number,
		repeat_delay_ms: number,
		repeat_rate: number,
	},
	appearance: {
		color_scheme: "prefer-dark" | "prefer-light",
		accent: string,
		high_contrast: boolean,
		reduce_motion: boolean,
		icon_theme: string?,
		font_dpi: number,
	},
	paths: {
		home: string,
		config_home: string,
		data_home: string,
		cache_home: string,
		state_home: string,
	},
	files: { [string]: string? },       -- read-only contents of manifest-declared `permissions.reads`
	settings: { [string]: any },        -- resolved per-target values from `sync.toml` + `settings_schema` defaults
	templates: { [string]: string },    -- immutable raw contents of manifest-declared `templates`
}
```

### 5.3 Sandboxed Helper Modules (`kylver.color` & `kylver.template`)

Injected read-only into the sandboxed Luau VM so reducers stay concise and declarative:

- **`kylver.color`**:
  - `strip_hash(hex)` → `"5e9cff"`
  - `rgb(hex)` → `{ r = 94, g = 156, b = 255 }` (`0..255`)
  - `rgb_f(hex)` → `{ r = 0.369, g = 0.612, b = 1.0 }` (`0..1`)
  - `rgba_css(hex, alpha?)` → `"rgba(94, 156, 255, 0.94)"`
  - `argb_hex(hex, alpha?)` → `"#f05e9cff"` (for Qt/KDE/Hypr formats)
  - `blend(a, b, t)`, `lighten(hex, delta)`, `darken(hex, delta)`, `with_alpha(hex, a)`
  - `luminance(hex)`, `contrast_ratio(a, b)`, `readable_on(bg, dark_fg?, light_fg?)`
- **`kylver.template`**:
  - `render(template_str, vars)` — deterministic, non-Turing-complete `{{ path }}` substitution with optional built-in filters (`{{ surface.base | strip_hash }}`, `{{ surface.base | rgb_csv }}`, `{{ surface.base | rgba_css(0.92) }}`, `{{ surface.base | hex_argb }}`). Missing keys raise a clear `LuauError` caught during testing/validation instead of writing literal `{{typo}}` into user configs.

---

## 6. Pure Luau Reducer Contract & `SyncPlan` IR

Every sync plugin exports a `reduce(ctx: SyncContext): SyncPlan` function (evaluated inside `create_sandboxed_vm` + `run_with_budget` with a `15 ms` timeout):

### Example 1: Kitty Terminal (`sync/kylver.kitty/sync.luau`)

```luau
--!strict

local Sync = {}

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local vars = {
		theme_name = t.name,
		bg = t.surface.base,
		fg = t.text.strong,
		cursor = t.surface.accent,
		selection_bg = t.palette.selection,
		selection_fg = t.text.strong,
		active_border = t.border.accent,
		inactive_border = t.border.subtle,
		tab_active_bg = t.surface.accent,
		tab_active_fg = kylver.color.readable_on(t.surface.accent),
		tab_inactive_bg = t.surface.raised,
		tab_inactive_fg = t.text.muted,
		ansi = t.ansi,
		font_line = if ctx.settings.sync_font
			then ("font_family " .. t.typography.mono)
			else "# font sync disabled",
		opacity_line = if ctx.settings.sync_opacity
			then string.format("background_opacity %.2f", t.transparency.surface_opacity)
			else "# opacity sync disabled",
	}

	local rendered = kylver.template.render(ctx.templates["templates/theme.conf.tmpl"], vars)

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
				content = rendered,
			},
			{
				kind = "managed_block",
				path = "$XDG_CONFIG_HOME/kitty/kitty.conf",
				marker = "kylver.kitty",
				comment = "#",
				create_if_missing = false,
				content = "include kylver-theme.conf",
			},
		},
		reload = {
			{ kind = "signal", process = "kitty", signal = "USR1" },
		},
	}
end

return Sync
```

### Example 2: Zed Editor (`sync/kylver.zed/sync.luau`) — Structured JSON Merge

```luau
--!strict

local Sync = {}

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local hint = t.external and t.external.zed
	local zed_theme = if hint and type(hint.theme) == "string"
		then hint.theme
		else (if t.is_light then "One Light" else "One Dark")

	local patch: { [string]: any } = {
		theme = {
			mode = "system",
			light = if t.is_light then zed_theme else nil,
			dark = if not t.is_light then zed_theme else nil,
		},
	}
	if ctx.settings.sync_fonts then
		patch.ui_font_family = t.typography.sans
		patch.buffer_font_family = t.typography.mono
	end

	return {
		ops = {
			{
				kind = "merge_json",
				path = "$XDG_CONFIG_HOME/zed/settings.json",
				create_if_missing = false,
				patch = patch,
			},
		},
	}
end

return Sync
```

### Complete `SyncPlan` Operation Vocabulary

| `op.kind` | Purpose | Safety / Preservation Guarantee |
| --- | --- | --- |
| `write` | Atomically write a complete Kylver-owned file (e.g. `kylver-theme.conf`, `gtk-colors.css`, `kylver_theme.lua`). | Content-hashed; skips if unchanged; refuses to overwrite if user manually edited a previously synced file without `--force`. |
| `managed_block` | Insert/update a delimited section (`# BEGIN KYLVER SYNC <marker>` … `# END KYLVER SYNC <marker>`) inside a user-owned config file. | Preserves 100% of user content outside markers; clean removal on `revert`; optional `create_if_missing` flag (defaults to `false` for user-owned configs). |
| `merge_json` | Deep-merge specified keys into a JSON/JSONC file (e.g. Zed, VS Code). | Preserves unrelated user keys; records touched key paths in ledger for clean revert; strips/tolerates JSONC comments & trailing commas safely. |
| `merge_toml` | Deep-merge specified keys/tables into a TOML file (e.g. Alacritty, Helix, Starship). | Format-preserving TOML edit (`toml_edit` or clean key-path patch) keeping unrelated user tables intact. |
| `merge_ini` | Set `[section] key = value` entries in an INI/desktop file (e.g. GTK `settings.ini`, `qt5ct.conf`, `qt6ct.conf`, `kdeglobals`). | Preserves unrelated sections/keys and comments. |
| `symlink` | Point a target path to a Kylver-managed file or existing asset (e.g. switching a theme symlink). | Target path must be in `permissions.writes`; link destination verified safe; never clobbers a regular user file without backup. |
| `remove` | Remove a previously Kylver-owned file (e.g. when a setting disables an optional override). | Only removes paths recorded as Kylver-owned in `sync-state.json`. |
| `gsettings` | Set `{ schema, key, value }` entries (e.g. `org.gnome.desktop.interface`). | Schema must be in `permissions.gsettings_schemas`; compares current value before setting; executed without shell via direct `gsettings` argv (or native `dconf` D-Bus if available). |

---

## 7. State Ledger, Conflict Detection, Dry-Run & Revert

All runtime state is persisted atomically in `$XDG_STATE_HOME/kylver/sync-state.json` (with pre-first-edit backups in `$XDG_STATE_HOME/kylver/sync-backups/<target_id>/`):

```json
{
  "schema_version": 1,
  "last_context_hash": "sha256:...",
  "targets": {
    "kylver.kitty": {
      "enabled_effective": true,
      "detected": true,
      "last_run_unix": 1797200000,
      "last_status": "ok",
      "last_plan_hash": "sha256:...",
      "owned_files": {
        "/home/user/.config/kitty/kylver-theme.conf": {
          "op_kind": "write",
          "last_written_sha256": "sha256:...",
          "existed_before": false,
          "backup_path": null
        },
        "/home/user/.config/kitty/kitty.conf": {
          "op_kind": "managed_block",
          "marker": "kylver.kitty",
          "last_block_sha256": "sha256:...",
          "existed_before": true,
          "backup_path": "/home/user/.local/state/kylver/sync-backups/kylver.kitty/kitty.conf.orig"
        }
      }
    }
  }
}
```

### Key Guarantees

1. **Idempotent No-Op Fast Path:** Before writing a file, the executor computes the exact resulting bytes in memory and compares SHA-256 against the on-disk file. If identical, **no write happens** and reload signals are only fired if at least one file or setting for that target actually changed.
2. **Conflict Guard:** For `write` targets, if the on-disk file's SHA-256 differs from `last_written_sha256`, Kylver marks the target as `conflict` (surfaced in `kylver-settings` and `kylverctl sync status`) instead of silently destroying manual user edits. Users can inspect the diff (`kylverctl sync preview <id>`) and choose `--force` or disable that target.
3. **True Dry-Run (`preview`):** Because reducers are pure and the executor renders final file contents in memory before committing, `kylverctl sync preview [target]` and the Settings UI "Preview Diff" button run the exact same pipeline with `dry_run = true` and emit clean unified diffs + planned GSettings/reload actions with **zero** side effects.
4. **Clean Revert (`revert`):** Disabling or reverting a target removes Kylver-created files, strips `managed_block` markers, restores backed-up originals (or removes merged keys), and cleans its ledger entry.

---

## 8. Configuration (`~/.config/kylver/sync.toml`), CLI & Settings UX

### Configuration (`sync.toml`)

```toml
enabled = true
auto_sync_on_change = true
debounce_ms = 150

# Strata-style global tone/contrast variant applied to the palette derivation algorithm:
# "default" | "darker" | "lighter" | "contrast"
tone = "default"

# User-installed (non-bundled) plugins that have been explicitly approved for `commands` reload hooks.
trusted_exec_targets = []

[targets."kylver.kitty"]
mode = "auto"          # "auto" | "enabled" | "disabled"
tone = "darker"        # optional per-target override: "inherit" (omitted) | "default" | "darker" | "lighter" | "contrast"

# RuneShell-compatible inline settings map merged over `manifest.toml`'s `[defaults]`.
[targets."kylver.kitty".settings]
sync_font = true
sync_opacity = true
opacity_override = 0.0
palette_style = "semantic"

[targets."kylver.zed"]
mode = "disabled"
```

### CLI (`kylverctl sync`)

- `kylverctl sync list` — Lists all discovered targets, source (`bundled`/`user`), category, detection state, effective tone, and effective mode (`auto (active)`, `auto (not installed)`, `enabled`, `disabled`).
- `kylverctl sync status` — Shows global tone, last sync timestamp, per-target result (`ok`, `skipped`, `conflict`, `error`), and active context hash.
- `kylverctl sync tone <default|darker|lighter|contrast> [--target <id>]` — Sets the global Strata-style theme tone/contrast modifier (or sets/clears a per-target override with `--target <id>` / `inherit`) and reconciles.
- `kylverctl sync preview [target]` — Runs reducers in dry-run mode and prints unified diffs of planned file changes, GSettings mutations, and reload hooks.
- `kylverctl sync run [target] [--force]` — Executes sync immediately (all active targets or one specific target).
- `kylverctl sync enable <target>` / `disable <target>` / `auto <target>` — Updates `sync.toml` and reconciles.
- `kylverctl sync set <target> <key> <value>` / `reset <target>` — Updates or resets RuneShell-style per-target plugin settings validated against `[[settings_schema]]`.
- `kylverctl sync revert <target>` — Cleanly undoes all Kylver-managed changes for `<target>` using `sync-state.json`.
- `kylverctl sync reload` — Re-discovers manifests/reducers/templates from disk (and runs automatically via `inotify` when editing `~/.config/kylver/sync/`).

### Settings UI (`kylver-settings`)

An **App Sync** panel (linked from Appearance and/or top-level navigation) built with `kylver-kit`:

- Global master toggle (`Sync theme & settings to external apps`), **Global Theme Tone** segmented picker (`Default` | `Darker` | `Lighter` | `Contrast` with live derived palette swatch preview), and "Sync All Now" action button.
- Grouped target list by category (`Toolkits`, `Terminals`, `Editors`, `CLI Tools`):
  - Select a target or press **Enter** or **Space** to open its configuration drawer directly below the row. Select it again to close it, or select another target to switch drawers.
  - Status pill (`Synced`, `Not Detected`, `Conflict`, `Error`, `Disabled`).
  - Mode selector (`Auto` / `On` / `Off`) and optional per-target Tone override (`Inherit` / `Default` / `Darker` / `Lighter` / `Contrast`).
  - Expandable per-target settings auto-rendered via the shared RuneShell `SettingFieldSchema` control builder (`pages/extensions.rs` → shared `schema_form.rs`), supporting `bool`, `int`, `float`, `enum`, `string`, `string_list`, `object_list`, `section` headers, descriptions, and **Reset to Defaults**.
  - Per-target actions: **Preview Diff**, **Sync Now**, **Revert**, and **Edit Reducer** (opens `~/.config/kylver/sync/<id>/sync.luau`, copying from bundled template on first edit via the existing `editor` service!).

---

## 9. Bundled First-Party Sync Targets

| Tier | Target ID | Detection | Strategy | Live Reload |
| --- | --- | --- | --- | --- |
| **1 — Desktop Toolkits** | `kylver.gtk` | `gsettings` or `~/.config/gtk-{3,4}.0` | `gsettings` (`org.gnome.desktop.interface`) + `settings.ini` (`merge_ini`) + `kylver-colors.css` + `@import` (`managed_block` in `gtk.css`) | Instant (GSettings + portal) |
| **1 — Desktop Toolkits** | `kylver.qt` | `qt5ct` / `qt6ct` / `kdeglobals` | `write` color scheme `.conf` + `merge_ini` in `qt5ct.conf`/`qt6ct.conf`/`kdeglobals` | Next launch / Qt live palette |
| **1 — Desktop Toolkits** | `kylver.xresources` | XWayland / `xrdb` | `managed_block` in `~/.Xresources` (cursor theme/size, DPI, ANSI 16) | Optional `xrdb -merge` |
| **2 — Terminals & CLI** | `kylver.ghostty` | `ghostty` / `~/.config/ghostty` | `write` `kylver-theme` + `managed_block` `config-file = ?kylver-theme` | `SIGUSR2` (native `/proc` + `rustix`) |
| **2 — Terminals & CLI** | `kylver.kitty` | `kitty` / `~/.config/kitty` | `write` `kylver-theme.conf` + `managed_block` `include kylver-theme.conf` | `SIGUSR1` (native `/proc` + `rustix`) |
| **2 — Terminals & CLI** | `kylver.alacritty` | `alacritty` / `~/.config/alacritty` | `write` `kylver-theme.toml` + `merge_toml` import list | Native file watch in Alacritty |
| **2 — Terminals & CLI** | `kylver.foot` | `foot` / `~/.config/foot` | `write` `kylver-theme.ini` + `managed_block` `include=...` | Next window / OSC optional |
| **2 — Terminals & CLI** | `kylver.btop` | `btop` / `~/.config/btop` | `write` `themes/kylver.theme` + `managed_block` in `btop.conf` | `SIGUSR2` |
| **2 — Terminals & CLI** | `kylver.tmux` | `tmux` / `~/.config/tmux` | `write` `kylver-theme.conf` + `managed_block` `source-file` | Optional allowlisted `tmux source-file` |
| **2 — Terminals & CLI** | `kylver.opencode-cli` | `opencode` / `~/.config/opencode` | Write `opencode/themes/kylver.json` and optionally merge the theme name and mode into `opencode/cli.json` | OpenCode CLI config reload |
| **3 — Editors** | `kylver.neovim` | `nvim` / `~/.config/nvim` | `write` `lua/kylver_theme.lua` (uses `[external.neovim]` hint or generated palette) | Optional user autocommand / file watch |
| **3 — Editors** | `kylver.zed` | `zed` / `~/.config/zed` | `merge_json` (`theme`, `ui_font_family`, `buffer_font_family`) | Native live watch in Zed |
| **3 — Editors** | `kylver.vscode` | `code` / `~/.config/Code` | `merge_json` (`workbench.colorTheme` / `colorCustomizations` + font) | Native live watch in VS Code |
| **4 — Desktop apps** | `kylver.obsidian` | `obsidian` / `~/.config/obsidian` / `md.obsidian.Obsidian` | Write `manifest.json` and `theme.css` under `obsidian/themes/Kylver` | Link the theme into each vault and select it in Appearance |
| **4 — Desktop apps** | `kylver.opencode-desktop` | `opencode-dev` / `opencode-desktop` / Rune OpenCode data directory | Write `opencode/kylver-desktop-theme.json` | Rune builds that watch the Kylver theme file |
| **4 — Desktop apps** | `kylver.strata` | `strata` / `~/.config/strata` | Write `strata/themes/kylver.toml` and merge enabled appearance preferences into existing `strata/settings.toml` | Strata theme watcher |

The generated files above are relative to `$XDG_CONFIG_HOME` (normally `~/.config`). For Obsidian, link the generated `obsidian/themes/Kylver` directory to `<vault>/.obsidian/themes/Kylver`. Kylver leaves vault contents and theme selection to the user.

A plugin in `~/.config/kylver/sync/` takes precedence over a bundled plugin with the same ID. Move any local copy outside the sync directory to use the bundled version. Per-target settings in `sync.toml` still apply.

---

## 10. Architectural Invariants & Failure Modes

| Failure Mode | Mitigation |
| --- | --- |
| Buggy or infinite-loop user `.luau` reducer | Sandboxed VM + `15 ms` interrupt budget (`run_with_budget`); failure isolates strictly to that single target (`last_status = "error"`) without affecting any other target or crashing `kylver-shell`. |
| Rapid slider scrubbing in `kylver-settings` (e.g. roundness/opacity) | `debounce_ms` (default `150 ms`) coalesces bursts into one sync pass; unchanged content hashes skip writes & reload signals completely. |
| Path traversal or malicious third-party sync plugin | Manifest static path validation + sensitive path denylist + canonical parent symlink check + zero shell execution + explicit trust opt-in for `commands`. |
| User edits a config file after Kylver synced it | `managed_block` / `merge_*` keep user edits untouched; full `write` files detect SHA-256 mismatch and pause with a `conflict` status instead of overwriting. |
| App not installed on user's machine | `default_mode = "auto"` skips execution completely unless `detect` succeeds — zero unwanted `~/.config/<unused-app>` clutter. |
| `kylver-shell` crashes or restarts | Ledger hash check makes startup reconciliation a zero-write no-op when already in sync. |
