--!strict
-- SPDX-License-Identifier: MIT

-- Strict Luau type definitions for `kylver-de` external theme & settings sync plugins.
-- Place plugins in `~/.config/kylver/sync/<name>/` with a `manifest.toml` (`kind = "sync"`).
--
-- Used by `luau-lsp` and `luau-analyze --defs=types/kylver-sync.d.luau` for all
-- bundled and user sync reducers under `sync/**/*.luau` and `~/.config/kylver/sync/**/*.luau`.

--------------------------------------------------------------------------------
-- Theme Tone & Token Context Types
--------------------------------------------------------------------------------

--- Global or per-target tone/contrast adjustment applied to resolved theme tokens.
export type ThemeTone = "default" | "darker" | "lighter" | "contrast"

export type SyncSurfaceTokens = {
	base: string,
	raised: string,
	bar: string,
	elevated: string,
	overlay: string,
	accent: string,
	scrim: string,
}

export type SyncBorderTokens = {
	subtle: string,
	base: string,
	accent: string,
	danger: string,
}

export type SyncTextTokens = {
	strong: string,
	base: string,
	muted: string,
	accent: string,
	danger: string,
	warning: string,
	success: string,
}

export type SyncTypographyTokens = {
	sans: string,
	mono: string,
	base_size: number,
}

export type SyncSpaceTokens = {
	xs: number,
	sm: number,
	md: number,
	lg: number,
	xl: number,
	bar_height: number,
}

export type SyncMotionTokens = {
	animations_enabled: boolean,
	spring_stiffness: number,
	spring_damping: number,
}

export type SyncTransparencyTokens = {
	surface_opacity: number,
	raised_opacity: number,
	frosted_glass: boolean,
	backdrop_blur: number,
}

--- 16-color ANSI terminal palette supporting both numeric indices `0..15` and named keys.
export type SyncAnsiPalette = {
	[number]: string,
	black: string,
	red: string,
	green: string,
	yellow: string,
	blue: string,
	magenta: string,
	cyan: string,
	white: string,
	bright_black: string,
	bright_red: string,
	bright_green: string,
	bright_yellow: string,
	bright_blue: string,
	bright_magenta: string,
	bright_cyan: string,
	bright_white: string,
}

--- 15-color semantic palette summary derived from the tone-adjusted tokens.
export type SyncPaletteSummary = {
	background: string,
	dark_background: string,
	darker_background: string,
	lighter_background: string,
	foreground: string,
	accent: string,
	selection: string,
	muted: string,
	red: string,
	orange: string,
	yellow: string,
	green: string,
	cyan: string,
	blue: string,
	magenta: string,
	[string]: string,
}

--- Unshifted base color tokens before the active `ThemeTone` transformation is applied.
export type SyncThemeRawTokens = {
	surface: SyncSurfaceTokens,
	border: SyncBorderTokens,
	text: SyncTextTokens,
}

export type SyncThemeContext = {
	name: string,
	slug: string,
	is_light: boolean,
	tone: ThemeTone,
	roundness: number,
	base_radius: number,
	surface: SyncSurfaceTokens,
	border: SyncBorderTokens,
	text: SyncTextTokens,
	palette: SyncPaletteSummary,
	ansi: SyncAnsiPalette,
	typography: SyncTypographyTokens,
	space: SyncSpaceTokens,
	motion: SyncMotionTokens,
	transparency: SyncTransparencyTokens,
	external: { [string]: { [string]: string } },
	raw: SyncThemeRawTokens,
}

--------------------------------------------------------------------------------
-- Sync Context Types
--------------------------------------------------------------------------------

export type SyncWallpaperFit = "cover" | "contain" | "stretch" | "center"

export type SyncWallpaperContext = {
	path: string?,
	fit: SyncWallpaperFit,
}

export type SyncInputContext = {
	cursor_theme: string,
	cursor_size: number,
	repeat_delay_ms: number,
	repeat_rate: number,
}

export type ColorSchemePreference = "prefer-dark" | "prefer-light"

export type SyncAppearanceContext = {
	color_scheme: ColorSchemePreference,
	accent: string,
	high_contrast: boolean,
	reduce_motion: boolean,
	icon_theme: string?,
	font_dpi: number,
}

export type SyncPathsContext = {
	home: string,
	config_home: string,
	data_home: string,
	cache_home: string,
	state_home: string,
}

export type SyncContext = {
	theme: SyncThemeContext,
	wallpaper: SyncWallpaperContext,
	input: SyncInputContext,
	appearance: SyncAppearanceContext,
	paths: SyncPathsContext,
	files: { [string]: string? },
	settings: { [string]: any },
	templates: { [string]: string },
}

--------------------------------------------------------------------------------
-- Declarative Sync Plan IR (`SyncOp` & `ReloadAction`)
--------------------------------------------------------------------------------

--- Atomically writes a complete Kylver-owned file.
export type WriteOp = {
	kind: "write",
	path: string,
	content: string,
	mode: number?,
}

export type ManagedBlockPlacement = "top" | "bottom"

--- Inserts or updates a delimited managed block inside a user-owned config file.
export type ManagedBlockOp = {
	kind: "managed_block",
	path: string,
	marker: string,
	comment: string,
	content: string,
	create_if_missing: boolean?,
	placement: ManagedBlockPlacement?,
}

--- Deep-merges keys into a JSON or JSONC file while preserving unrelated user keys.
export type MergeJsonOp = {
	kind: "merge_json",
	path: string,
	patch: { [string]: any },
	create_if_missing: boolean?,
}

--- Deep-merges keys and tables into a TOML file while preserving unrelated user sections.
export type MergeTomlOp = {
	kind: "merge_toml",
	path: string,
	patch: { [string]: any },
	create_if_missing: boolean?,
	--- Dot-separated TOML key paths whose arrays union-append unique entries instead of replacing existing user arrays.
	append_arrays: { string }?,
}

--- Updates `[section] key = value` entries in an INI/desktop file while preserving comments.
export type MergeIniOp = {
	kind: "merge_ini",
	path: string,
	sections: { [string]: { [string]: string | number | boolean } },
	create_if_missing: boolean?,
}

--- Creates or updates a symlink pointing to a Kylver-managed target path.
export type SymlinkOp = {
	kind: "symlink",
	path: string,
	target: string,
}

--- Removes a previously Kylver-owned file recorded in the sync state ledger.
export type RemoveOp = {
	kind: "remove",
	path: string,
}

--- Sets a GSettings key under a manifest-allowlisted schema.
export type GSettingsOp = {
	kind: "gsettings",
	schema: string,
	key: string,
	value: string | number | boolean,
}

export type SyncOp =
	WriteOp
	| ManagedBlockOp
	| MergeJsonOp
	| MergeTomlOp
	| MergeIniOp
	| SymlinkOp
	| RemoveOp
	| GSettingsOp

export type SyncSignal = "USR1" | "USR2" | "HUP"

--- Sends an allowlisted POSIX signal to matching same-UID processes via `/proc`.
export type SignalReload = {
	kind: "signal",
	process: string,
	signal: SyncSignal,
}

--- Executes an allowlisted non-shell reload command with explicit argv.
export type CommandReload = {
	kind: "command",
	program: string,
	args: { string }?,
}

--- Invokes a session D-Bus reload method.
export type DbusReload = {
	kind: "dbus",
	destination: string,
	path: string,
	interface: string,
	method: string,
	args: { any }?,
}

export type ReloadAction = SignalReload | CommandReload | DbusReload

export type SyncPlan = {
	ops: { SyncOp },
	reload: { ReloadAction }?,
}

export type SyncPlugin = {
	reduce: (ctx: SyncContext) -> SyncPlan,
}

--------------------------------------------------------------------------------
-- Sandboxed Host Helper Namespace (`kylver`)
--------------------------------------------------------------------------------

export type RgbColor = {
	r: number,
	g: number,
	b: number,
}

export type KylverColorApi = {
	--- Strips a leading `#` prefix from a hex color string (e.g. `"#5e9cff"` -> `"5e9cff"`).
	strip_hash: (hex: string) -> string,
	--- Parses a hex color into 8-bit RGB channels (`0..255`).
	rgb: (hex: string) -> RgbColor,
	--- Parses a hex color into normalized floating-point RGB channels (`0..1`).
	rgb_f: (hex: string) -> RgbColor,
	--- Formats a hex color as a CSS `rgba(r, g, b, a)` string with optional alpha override (`0..1`).
	rgba_css: (hex: string, alpha: number?) -> string,
	--- Formats a hex color as `#AARRGGBB` with optional alpha override (`0..1`).
	argb_hex: (hex: string, alpha: number?) -> string,
	--- Linearly blends hex colors `a` and `b` by factor `t` in `[0, 1]`.
	blend: (a: string, b: string, t: number) -> string,
	--- Lightens a hex color by `delta` in `[0, 1]`.
	lighten: (hex: string, delta: number) -> string,
	--- Darkens a hex color by `delta` in `[0, 1]`.
	darken: (hex: string, delta: number) -> string,
	--- Returns a `#RRGGBBAA` hex color with alpha set to `alpha` in `[0, 1]`.
	with_alpha: (hex: string, alpha: number) -> string,
	--- Computes WCAG relative luminance in `[0, 1]`.
	luminance: (hex: string) -> number,
	--- Computes WCAG contrast ratio between two hex colors in `[1, 21]`.
	contrast_ratio: (a: string, b: string) -> number,
	--- Selects the higher-contrast foreground between `dark_fg` and `light_fg` against `bg`.
	readable_on: (bg: string, dark_fg: string?, light_fg: string?) -> string,
}

export type KylverTemplateApi = {
	--- Renders a deterministic `{{ path }}` template string with optional pipe filters.
	render: (template_str: string, vars: { [string]: any }) -> string,
}

export type KylverSyncHelpers = {
	color: KylverColorApi,
	template: KylverTemplateApi,
}

declare kylver: KylverSyncHelpers
