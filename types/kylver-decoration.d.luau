-- SPDX-License-Identifier: MIT

-- Strict Luau type definitions for `kylver-de` compositor window decoration packs.
-- Place packs in `~/.config/kylver/decorations/<name>/` with a `manifest.toml` (`kind = "decoration"`).

export type SemanticColorToken =
	"surface.base"
	| "surface.raised"
	| "surface.bar"
	| "surface.elevated"
	| "surface.overlay"
	| "surface.accent"
	| "surface.scrim"
	| "accent"
	| "border.subtle"
	| "border.base"
	| "border"
	| "border.accent"
	| "border.danger"
	| "text.strong"
	| "text.base"
	| "text.muted"
	| "text.accent"
	| "text.danger"
	| "text.warning"
	| "text.success"
	| "transparent"
	| "white"
	| "black"

export type ColorTokenSpec = {
	token: SemanticColorToken | string,
	alpha: number?,
	lighten: number?,
}

--- Accepts a semantic token name, a `#RGB` / `#RRGGBB` / `#RRGGBBAA` hex literal, or a
--- modified token table `{ token = "...", alpha = 0.25, lighten = 0.06 }`.
export type ColorRef = SemanticColorToken | string | ColorTokenSpec

export type CornerRadiusTable = {
	token: "base_radius"?,
	scale: number?,
	all: number?,
	tl: number?,
	tr: number?,
	br: number?,
	bl: number?,
	continuous: boolean?,
	scale_with_roundness: boolean?,
}

export type CornerRadiusSpec = number | { number } | CornerRadiusTable

export type BorderPlacement = "outside" | "center" | "inside"

export type BorderSidesWidth = {
	top: number?,
	right: number?,
	bottom: number?,
	left: number?,
}

export type GradientStop = {
	pos: number?,
	color: ColorRef,
}

export type BorderGradientSpec = {
	kind: ("linear" | "conic")?,
	angle_deg: number?,
	angle: number?,
	speed_deg_per_sec: number?,
	speed: number?,
	stops: { GradientStop | ColorRef },
}

export type BorderLayerSpec = {
	enabled: boolean?,
	width: (number | BorderSidesWidth)?,
	placement: BorderPlacement?,
	inset: number?,
	color: ColorRef?,
	gradient: BorderGradientSpec?,
	style: ("solid" | "dashed")?,
	dash: number?,
	gap: number?,
	phase: number?,
	speed: number?,
	opacity: number?,
}

export type ShadowLayerSpec = {
	enabled: boolean?,
	x: number?,
	y: number?,
	blur: number?,
	spread: number?,
	color: ColorRef?,
	opacity: number?,
	punch_out: boolean?,
}

export type GlowPulseSpec = {
	period: number?,
	period_secs: number?,
	min_opacity: number?,
	max_opacity: number?,
}

export type GlowLayerSpec = {
	enabled: boolean?,
	placement: ("outer" | "inner")?,
	x: number?,
	y: number?,
	blur: number?,
	spread: number?,
	color: ColorRef?,
	opacity: number?,
	pulse: GlowPulseSpec?,
}

export type TransitionSpec = boolean | {
	enabled: boolean?,
	stiffness: number?,
	damping: number?,
}

export type DecorationPatch = {
	enabled: boolean?,
	radius: CornerRadiusSpec?,
	border: (boolean | BorderLayerSpec | { BorderLayerSpec })?,
	borders: { BorderLayerSpec }?,
	shadow: (boolean | ShadowLayerSpec | { ShadowLayerSpec })?,
	shadows: { ShadowLayerSpec }?,
	glow: (boolean | GlowLayerSpec | { GlowLayerSpec })?,
	glows: { GlowLayerSpec }?,
	transition: TransitionSpec?,
}

export type DecorationStyle = "none" | "tiling_border" | "tab_strip" | "floating_titlebar"

export type RulePredicate = {
	focused: boolean?,
	grabbed: boolean?,
	drop_target: boolean?,
	floating: boolean?,
	tiled: boolean?,
	fullscreen: boolean?,
	urgent: boolean?,
	solo: boolean?,
	xwayland: boolean?,
	is_light: boolean?,
	decoration_style: (DecorationStyle | { DecorationStyle })?,
	layout_id: (string | { string })?,
	app_id: (string | { string })?,
	title: (string | { string })?,
	workspace: (number | { number })?,
}

export type DecorationRule = DecorationPatch & {
	when: RulePredicate?,
}

export type WindowDecorationContext = {
	id: number,
	focused: boolean,
	grabbed: boolean,
	drop_target: boolean,
	floating: boolean,
	tiled: boolean,
	fullscreen: boolean,
	urgent: boolean,
	solo: boolean,
	xwayland: boolean,
	is_light: boolean,
	decoration_style: DecorationStyle,
	layout_id: string,
	workspace: number,
	window_count: number,
	app_id: string,
	title: string,
	defaults: { [string]: boolean | number | string },
}

export type DecorationPlugin = DecorationPatch & {
	base: DecorationPatch?,
	rules: { DecorationRule }?,
	resolve: ((ctx: WindowDecorationContext) -> DecorationPatch?)?,
}
