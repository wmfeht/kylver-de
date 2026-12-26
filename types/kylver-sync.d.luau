--!strict
-- SPDX-License-Identifier: MIT

-- Theme Tone & Token Context Types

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

-- Sync Context Types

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

-- Declarative Sync Plan IR (`SyncOp` & `ReloadAction`)

export type WriteOp = {
	kind: "write",
	path: string,
	content: string,
	mode: number?,
}

export type ManagedBlockPlacement = "top" | "bottom"

export type ManagedBlockOp = {
	kind: "managed_block",
	path: string,
	marker: string,
	comment: string,
	content: string,
	create_if_missing: boolean?,
	placement: ManagedBlockPlacement?,
}

export type MergeJsonOp = {
	kind: "merge_json",
	path: string,
	patch: { [string]: any },
	create_if_missing: boolean?,
}

export type MergeTomlOp = {
	kind: "merge_toml",
	path: string,
	patch: { [string]: any },
	create_if_missing: boolean?,
	append_arrays: { string }?,
}

export type MergeIniOp = {
	kind: "merge_ini",
	path: string,
	sections: { [string]: { [string]: string | number | boolean } },
	create_if_missing: boolean?,
}

export type SymlinkOp = {
	kind: "symlink",
	path: string,
	target: string,
}

export type RemoveOp = {
	kind: "remove",
	path: string,
}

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

export type SignalReload = {
	kind: "signal",
	process: string,
	signal: SyncSignal,
}

export type CommandReload = {
	kind: "command",
	program: string,
	args: { string }?,
}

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

-- Sandboxed Host Helper Namespace (`kylver`)

export type RgbColor = {
	r: number,
	g: number,
	b: number,
}

export type KylverColorApi = {
	strip_hash: (hex: string) -> string,
	rgb: (hex: string) -> RgbColor,
	rgb_f: (hex: string) -> RgbColor,
	rgba_css: (hex: string, alpha: number?) -> string,
	argb_hex: (hex: string, alpha: number?) -> string,
	blend: (a: string, b: string, t: number) -> string,
	lighten: (hex: string, delta: number) -> string,
	darken: (hex: string, delta: number) -> string,
	with_alpha: (hex: string, alpha: number) -> string,
	luminance: (hex: string) -> number,
	contrast_ratio: (a: string, b: string) -> number,
	readable_on: (bg: string, dark_fg: string?, light_fg: string?) -> string,
}

export type KylverTemplateApi = {
	render: (template_str: string, vars: { [string]: any }) -> string,
}

export type KylverSyncHelpers = {
	color: KylverColorApi,
	template: KylverTemplateApi,
}

declare kylver: KylverSyncHelpers
