--!strict
-- SPDX-License-Identifier: MIT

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

export type ColorRef = SemanticColorToken | string | ColorTokenSpec

export type ChromeMode = "none" | "titlebar" | "tab_strip"

export type TitlebarAlign = "left" | "center"

export type ButtonSide = "left" | "right"

export type TitlebarButton = "close" | "maximize" | "minimize" | "pin" | "icon"

export type ButtonStyle = "icons" | "dots" | "pills"

export type ChromeBackground = "bar" | "raised" | "base" | "transparent" | ColorRef

export type ChromeDivider = "subtle" | "base" | "accent" | "none"

export type TitlebarRecipe = {
	enabled: boolean?,
	height: number?,
	padding_x: number?,
	title_align: TitlebarAlign?,
	button_side: ButtonSide?,
	buttons: { TitlebarButton }?,
	button_style: ButtonStyle?,
	button_size: number?,
	button_gap: number?,
	background: ChromeBackground?,
	divider: ChromeDivider?,
	show_icon: boolean?,
	show_focus_dot: boolean?,
	show_title: boolean?,
}

export type TabStyle = "pills" | "folders" | "underline" | "compact"

export type TabCloseVisibility = "always" | "active" | "hover" | "never"

export type TabTruncation = "ellipsis" | "clip"

export type TabStripRecipe = {
	enabled: boolean?,
	height: number?,
	padding_x: number?,
	padding_y: number?,
	gap: number?,
	style: TabStyle?,
	close_visibility: TabCloseVisibility?,
	close_size: number?,
	indicator_height: number?,
	compact_indicator_thickness: number?,
	background: ChromeBackground?,
	divider: ChromeDivider?,
	active_background: ColorRef?,
	active_indicator: ColorRef?,
	urgent_indicator: ColorRef?,
	hover_background: ColorRef?,
	show_icon: boolean?,
	show_title: boolean?,
	truncate: TabTruncation?,
}

export type ChromePatch = {
	titlebar: TitlebarRecipe?,
	tab_strip: TabStripRecipe?,
}

export type RulePredicate = {
	focused: boolean?,
	moving: boolean?,
	grabbed: boolean?,
	drop_target: boolean?,
	floating: boolean?,
	tiled: boolean?,
	fullscreen: boolean?,
	urgent: boolean?,
	solo: boolean?,
	xwayland: boolean?,
	is_light: boolean?,
	chrome: (ChromeMode | { ChromeMode })?,
	layout_id: (string | { string })?,
	app_id: (string | { string })?,
	title: (string | { string })?,
	workspace: (number | { number })?,
}

export type ChromeRule = ChromePatch & {
	when: RulePredicate?,
}

export type DecorationPlugin = ChromePatch & {
	base: ChromePatch?,
	rules: { ChromeRule }?,
}
