-- Strict Luau type definitions for `kylver-de` compositor layout plugins.

export type Rect = {
	x: number,
	y: number,
	width: number,
	height: number,
}

export type Anchor = {
	x: number,
	y: number,
}

export type DecorationStyle = "none" | "tiling_border" | "tab_strip" | "floating_titlebar"

export type WindowPose = {
	rect: Rect,
	scale: number?,
	anchor: Anchor?,
	rotation: number?,
	z_index: number?,
	opacity: number?,
	decorations: DecorationStyle?,
}

export type LayoutWindow = {
	id: number,
	order: number,
	focused: boolean,
	weight: number,
	committed: {
		width: number,
		height: number,
	},
}

export type LayoutContext = {
	output: {
		width: number,
		height: number,
	},
	gaps: {
		outer: number,
		inner: number,
		top_inset: number?,
	},
	master_ratio: number,
	focused_id: number?,
	windows: { LayoutWindow },
	defaults: { [string]: boolean | number | string },
}

export type LayoutPlugin = {
	compute: (ctx: LayoutContext) -> { [number]: WindowPose },
}
