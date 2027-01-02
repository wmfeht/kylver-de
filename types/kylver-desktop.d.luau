--!strict
-- SPDX-License-Identifier: MIT

export type DesktopValue =
	nil
	| boolean
	| number
	| string
	| { DesktopValue }
	| { [string]: DesktopValue }

export type Box4 = { number }

export type Clock = {
	unix_s: number,
	time: string,
	weekday: string,
	date: string,
	timezone: string?,
	hour: number?,
	minute: number?,
	second: number?,
	millis: number?,
}

export type ThemeSurface = {
	base: string,
	raised: string,
	elevated: string,
	bar: string,
	overlay: string,
	accent: string,
	scrim: string,
}

export type ThemeText = {
	strong: string,
	base: string,
	muted: string,
	accent: string,
	success: string,
	warning: string,
	danger: string,
}

export type ThemeBorder = {
	subtle: string,
	base: string,
	accent: string,
	danger: string,
}

export type ThemeTypography = {
	sans: string,
	mono: string,
	base_size: number,
	font_scale: number,
}

export type ThemeScale = {
	xs: number,
	sm: number,
	md: number,
	lg: number,
	xl: number,
}

export type ThemeMotion = {
	animations_enabled: boolean,
	spring_stiffness: number,
	spring_damping: number,
}

export type ThemeTransparency = {
	enabled: boolean,
	surface_opacity: number,
	raised_opacity: number,
	frosted_glass: boolean,
	backdrop_blur: number,
}

export type ThemeEffects = {
	shadow_enabled: boolean,
	shadow_blur: number,
	shadow_spread: number,
	shadow_offset_y: number,
	glow_enabled: boolean,
	glow_blur: number,
	glow_spread: number,
}

export type Theme = {
	revision: string,
	name: string,
	is_light: boolean,
	surface: ThemeSurface,
	text: ThemeText,
	border: ThemeBorder,
	typography: ThemeTypography,
	space: ThemeScale,
	radius: ThemeScale,
	roundness: number,
	motion: ThemeMotion,
	transparency: ThemeTransparency,
	effects: ThemeEffects,
}

export type PermissionState = "granted" | "denied" | "unavailable" | "pending"

export type ServiceSource = "system.cpu" | "power.battery" | "media.now_playing" | string

export type Context = {
	clock: Clock,
	theme: Theme,
	settings: { [string]: any },
	bounds: Box4,
	scale: number,
	locale: string,
	permissions: { [string]: PermissionState },
	snapshots: { [string]: DesktopValue }?,
}

export type MessageBinding = {
	tag: string,
	include: string?,
}

export type Subscription =
	| {
		kind: "wall_clock",
		key: string,
		step_ms: number,
		tag: string,
	}
	| {
		kind: "every",
		key: string,
		interval_ms: number,
		tag: string,
	}
	| {
		kind: "frames",
		key: string,
		max_hz: number,
		purpose: "decorative" | "simulation",
		tag: string,
	}
	| {
		kind: "service",
		key: string,
		source: ServiceSource,
		tag: string,
	}
	| {
		kind: "pointer",
		key: string,
		node: string,
		events: { "enter" | "leave" | "move" }?,
		tag: string,
	}
	| {
		kind: "ipc.receive",
		key: string,
		rule: string,
		tag: string,
	}
	| {
		kind: "context_changed",
		key: string,
		fields: { string },
		tag: string,
	}

export type Effect =
	| {
		kind: "after",
		key: string,
		delay_ms: number,
		tag: string,
	}
	| {
		kind: "cancel",
		key: string,
	}
	| {
		kind: "request",
		key: string,
		source: ServiceSource,
		payload: DesktopValue?,
		tag: string,
	}
	| {
		kind: "ipc.call",
		key: string,
		rule: string,
		args: { DesktopValue }?,
		tag: string,
	}
	| {
		kind: "process.run",
		key: string,
		rule: string,
		tag: string,
	}

export type GradientStop = {
	pos: number,
	color: string,
}

export type MeshPoint = {
	x: number,
	y: number,
	color: string,
}

export type SolidPaint = {
	kind: "solid",
	color: string,
}

export type LinearPaint = {
	kind: "linear",
	angle_deg: number?,
	stops: { GradientStop },
}

export type RadialPaint = {
	kind: "radial",
	cx: number?,
	cy: number?,
	r: number?,
	stops: { GradientStop },
}

export type ConicPaint = {
	kind: "conic",
	cx: number?,
	cy: number?,
	start_deg: number?,
	stops: { GradientStop },
}

export type MeshPaint = {
	kind: "mesh",
	rows: number,
	cols: number,
	points: { MeshPoint },
}

export type Paint = SolidPaint | LinearPaint | RadialPaint | ConicPaint | MeshPaint

export type Fill = string | Paint

export type EaseName = "linear" | "ease_in" | "ease_out" | "ease_in_out" | "spring"

export type TweenSpec = {
	fields: { string },
	ms: number,
	ease: EaseName?,
	delay_ms: number?,
	on_complete: MessageBinding?,
}

export type Keyframe = {
	offset: number,
	value: number,
}

export type KeyframesSpec = {
	key: string,
	field: string,
	ms: number,
	ease: EaseName?,
	keyframes: { Keyframe },
	on_complete: MessageBinding?,
}

export type LoopSpec = {
	key: string,
	field: string,
	period_ms: number,
	direction: ("forward" | "reverse" | "alternate")?,
	rest: number,
	keyframes: { Keyframe },
}

export type Track = TweenSpec | KeyframesSpec | LoopSpec

export type TransformSpec = {
	translate_x: number?,
	translate_y: number?,
	scale_x: number?,
	scale_y: number?,
	rotate_deg: number?,
	origin_x: number?,
	origin_y: number?,
}

export type StrokeSpec = {
	color: Fill,
	width: number,
	cap: ("butt" | "round" | "square")?,
	join: ("miter" | "round" | "bevel")?,
	dash: { number }?,
	trim_start: number?,
	trim_end: number?,
}

export type NodeBase = {
	key: string,
	box: Box4?,
	opacity: number?,
	clip: boolean?,
	transform: TransformSpec?,
	tween: TweenSpec?,
	keyframes: KeyframesSpec?,
	loop: LoopSpec?,
}

export type SceneNode = NodeBase & {
	kind: "scene",
	box: Box4,
	children: { Node },
}

export type GroupNode = NodeBase & {
	kind: "group",
	children: { Node },
}

export type LayoutAlign = "start" | "center" | "end" | "stretch"
export type LayoutJustify = "start" | "center" | "end" | "space-between"

export type RowNode = NodeBase & {
	kind: "row",
	gap: number?,
	padding: number?,
	align: LayoutAlign?,
	justify: LayoutJustify?,
	children: { Node },
}

export type ColumnNode = NodeBase & {
	kind: "column",
	gap: number?,
	padding: number?,
	align: LayoutAlign?,
	justify: LayoutJustify?,
	children: { Node },
}

export type StackNode = NodeBase & {
	kind: "stack",
	align: LayoutAlign?,
	children: { Node },
}

export type RectNode = NodeBase & {
	kind: "rect",
	box: Box4,
	radius: number?,
	fill: Fill?,
	stroke: StrokeSpec?,
}

export type CircleNode = NodeBase & {
	kind: "circle",
	cx: number,
	cy: number,
	r: number,
	fill: Fill?,
	stroke: StrokeSpec?,
}

export type ArcNode = NodeBase & {
	kind: "arc",
	cx: number,
	cy: number,
	r: number,
	start_deg: number,
	end_deg: number,
	stroke: StrokeSpec,
}

export type PathNode = NodeBase & {
	kind: "path",
	d: string,
	fill: Fill?,
	stroke: StrokeSpec?,
}

export type PolylineNode = NodeBase & {
	kind: "polyline",
	points: { { number } },
	fill: Fill?,
	stroke: StrokeSpec?,
}

export type TextNode = NodeBase & {
	kind: "text",
	x: number,
	y: number,
	text: string,
	font: string?,
	size: number?,
	color: string,
	align: ("left" | "center" | "right")?,
	tabular: boolean?,
	weight: ("thin" | "light" | "normal" | "medium" | "semibold" | "bold" | "extrabold")?,
	max_width: number?,
}

export type IconNode = NodeBase & {
	kind: "icon",
	name: string,
	x: number,
	y: number,
	size: number,
	color: string,
}

export type ImageNode = NodeBase & {
	kind: "image",
	asset: string,
	box: Box4,
	fit: ("contain" | "cover" | "fill" | "none")?,
	radius: number?,
}

export type ButtonNode = NodeBase & {
	kind: "button",
	box: Box4,
	label: string,
	pressed: boolean?,
	disabled: boolean?,
	on_activate: MessageBinding?,
}

export type SliderNode = NodeBase & {
	kind: "slider",
	box: Box4,
	label: string,
	value: number,
	min: number,
	max: number,
	step: number?,
	disabled: boolean?,
	on_change: MessageBinding?,
}

export type ToggleNode = NodeBase & {
	kind: "toggle",
	box: Box4,
	label: string,
	checked: boolean,
	disabled: boolean?,
	on_change: MessageBinding?,
}

export type Node =
	SceneNode
	| GroupNode
	| RowNode
	| ColumnNode
	| StackNode
	| RectNode
	| CircleNode
	| ArcNode
	| PathNode
	| PolylineNode
	| TextNode
	| IconNode
	| ImageNode
	| ButtonNode
	| SliderNode
	| ToggleNode

export type DesktopWidgetModule<Model = any, Msg = any> = {
	init: (ctx: Context) -> (Model, { Effect }),
	subscriptions: (model: Model, ctx: Context) -> { Subscription },
	update: (model: Model, msg: Msg, ctx: Context) -> (Model, { Effect }),
	view: (model: Model, ctx: Context) -> SceneNode,
}

export type DesktopApi = {
	scene: (props: { key: string, box: Box4, children: { Node }, opacity: number?, clip: boolean? }) -> SceneNode,
	group: (props: {
		key: string,
		children: { Node },
		box: Box4?,
		opacity: number?,
		clip: boolean?,
		transform: TransformSpec?,
		tween: TweenSpec?,
		keyframes: KeyframesSpec?,
		loop: LoopSpec?,
	}) -> GroupNode,
	row: (props: {
		key: string,
		children: { Node },
		gap: number?,
		padding: number?,
		align: LayoutAlign?,
		justify: LayoutJustify?,
		box: Box4?,
		opacity: number?,
	}) -> RowNode,
	column: (props: {
		key: string,
		children: { Node },
		gap: number?,
		padding: number?,
		align: LayoutAlign?,
		justify: LayoutJustify?,
		box: Box4?,
		opacity: number?,
	}) -> ColumnNode,
	stack: (props: {
		key: string,
		children: { Node },
		align: LayoutAlign?,
		box: Box4?,
		opacity: number?,
	}) -> StackNode,
	rect: (props: {
		key: string,
		box: Box4,
		radius: number?,
		fill: Fill?,
		stroke: StrokeSpec?,
		opacity: number?,
		tween: TweenSpec?,
	}) -> RectNode,
	circle: (props: {
		key: string,
		cx: number,
		cy: number,
		r: number,
		fill: Fill?,
		stroke: StrokeSpec?,
		opacity: number?,
		tween: TweenSpec?,
	}) -> CircleNode,
	arc: (props: {
		key: string,
		cx: number,
		cy: number,
		r: number,
		start_deg: number,
		end_deg: number,
		stroke: StrokeSpec,
		opacity: number?,
		tween: TweenSpec?,
	}) -> ArcNode,
	path: (props: {
		key: string,
		d: string,
		fill: Fill?,
		stroke: StrokeSpec?,
		opacity: number?,
		tween: TweenSpec?,
	}) -> PathNode,
	polyline: (props: {
		key: string,
		points: { { number } },
		fill: Fill?,
		stroke: StrokeSpec?,
		opacity: number?,
		tween: TweenSpec?,
	}) -> PolylineNode,
	text: (props: {
		key: string,
		x: number,
		y: number,
		text: string,
		color: string,
		font: string?,
		size: number?,
		align: ("left" | "center" | "right")?,
		tabular: boolean?,
		weight: ("thin" | "light" | "normal" | "medium" | "semibold" | "bold" | "extrabold")?,
		max_width: number?,
		opacity: number?,
	}) -> TextNode,
	icon: (props: {
		key: string,
		name: string,
		x: number,
		y: number,
		size: number,
		color: string,
		opacity: number?,
	}) -> IconNode,
	image: (props: {
		key: string,
		asset: string,
		box: Box4,
		fit: ("contain" | "cover" | "fill" | "none")?,
		radius: number?,
		opacity: number?,
	}) -> ImageNode,
	button: (props: {
		key: string,
		box: Box4,
		label: string,
		pressed: boolean?,
		disabled: boolean?,
		on_activate: MessageBinding?,
	}) -> ButtonNode,
	slider: (props: {
		key: string,
		box: Box4,
		label: string,
		value: number,
		min: number,
		max: number,
		step: number?,
		disabled: boolean?,
		on_change: MessageBinding?,
	}) -> SliderNode,
	toggle: (props: {
		key: string,
		box: Box4,
		label: string,
		checked: boolean,
		disabled: boolean?,
		on_change: MessageBinding?,
	}) -> ToggleNode,
	mesh: (rows: number, cols: number, points: { MeshPoint }) -> MeshPaint,
	linear: (stops: { GradientStop }, angle_deg: number?) -> LinearPaint,
	radial: (stops: { GradientStop }, cx: number?, cy: number?, r: number?) -> RadialPaint,
	conic: (stops: { GradientStop }, cx: number?, cy: number?, start_deg: number?) -> ConicPaint,
}

declare desktop: DesktopApi
