--!strict
-- SPDX-License-Identifier: MIT

-- Common JSON & Action Types

export type JsonValue = nil | boolean | number | string | { JsonValue } | { [string]: JsonValue }
export type JsonObject = { [string]: JsonValue }

export type ActionRef = string | {
	handler: string,
	payload: JsonValue?,
}

export type EdgeInsets = number | {
	top: number?,
	right: number?,
	bottom: number?,
	left: number?,
	v: number?,
	h: number?,
	vertical: number?,
	horizontal: number?,
}

export type Align = "start" | "center" | "end" | "stretch"
export type Justify = "start" | "center" | "end" | "space-between" | "space-around" | "space-evenly"
export type ScrollAxis = "vertical" | "horizontal" | "both"
export type FontWeight = "thin" | "light" | "normal" | "medium" | "semibold" | "bold" | "extrabold"
export type TextAlign = "left" | "center" | "right"
export type ImageFit = "contain" | "cover" | "fill" | "none"
export type ImageAnchor =
	"center"
	| "top"
	| "bottom"
	| "left"
	| "right"
	| "top-left"
	| "top-right"
	| "bottom-left"
	| "bottom-right"
	| { "start" | "center" | "end" | "left" | "right" | "top" | "bottom" }
export type BarSlotKind = "icon" | "status"
export type ButtonVariant = "default" | "primary" | "ghost" | "danger" | "pill"
export type OverlayInputMode = "none" | "regions" | "all"
export type SurfaceEffectsRole = "none" | "panel" | "card"

export type SpringPreset =
	"instant"
	| "snap"
	| "settle"
	| "reflow"
	| "glide"
	| "morph"
	| "pop"
	| "drift"
	| "none"

export type SpringSpec = SpringPreset | {
	duration: number,
	bounce: number?,
}

export type TransitionSpec = {
	opacity: number?,
	scale: number?,
	offset_x: number?,
	offset_y: number?,
	blur: number?,
	enter_spring: SpringSpec?,
	exit_spring: SpringSpec?,
	enter_in_instant: boolean?,
}

export type LoopOpacitySpec = {
	period: number,
	low: number?,
	high: number?,
	fps: number?,
}

export type LoopRotateSpec = {
	period: number,
	fps: number?,
}

export type EffectSequencePreset = "shake" | "jitter" | "pop-up" | "none"

export type EffectSequenceSpec =
	EffectSequencePreset
	| {
		preset: EffectSequencePreset,
		amplitude: number?,
		trigger: number?,
	}

export type BoxShadowSpec = {
	x: number?,
	y: number?,
	blur: number?,
	spread: number?,
	color: string,
	inset: boolean?,
}

export type LinearGradientStop = {
	pos: number,
	color: string,
}

export type LinearGradientSpec = {
	angle_deg: number?,
	stops: { LinearGradientStop },
}

export type Origin2D = { number } | { x: number, y: number }

export type ClipFade = number | { number } | {
	left: number?,
	top: number?,
	right: number?,
	bottom: number?,
}

export type CornerRadii = { number } | {
	tl: number?,
	tr: number?,
	br: number?,
	bl: number?,
}

export type NodeStyleBase = {
	width: number?,
	height: number?,
	min_width: number?,
	max_width: number?,
	min_height: number?,
	max_height: number?,
	flex: number?,
	padding: EdgeInsets?,
	margin: EdgeInsets?,
	gap: number?,
	justify: Justify?,
	clip: boolean?,
	opacity: number?,
	bg: string?,
	border_color: string?,
	border_width: number?,
	radius: number?,
	corners: CornerRadii?,
	color: string?,
	font_family: string?,
	font_size: number?,
	font_weight: FontWeight?,
	italic: boolean?,
	wrap: boolean?,
	ellipsize: boolean?,
	z_index: number?,
	x: number?,
	y: number?,
	translate_x: number?,
	translate_y: number?,
	scale: number?,
	rotate_deg: number?,
	origin: Origin2D?,
	press_scale: number?,
	motion: SpringSpec?,
	transition: TransitionSpec?,
	matched_id: string?,
	matched_in_place: boolean?,
	enter_delay: number?,
	loop_opacity: LoopOpacitySpec?,
	loop_rotate: LoopRotateSpec?,
	effect_sequence: EffectSequenceSpec?,
	clip_fade: ClipFade?,
	backdrop_blur: number?,
	gradient: LinearGradientSpec?,
	shadow: (BoxShadowSpec | { BoxShadowSpec })?,
	surface_effects: SurfaceEffectsRole?,
	hover_bg: string?,
	hover_border: string?,
	raise: boolean?,
	cache: boolean?,
}

-- Build a single table type so Luau can contextually type widget literals.
-- Widget fields refine defaults (e.g. canvas dimensions are required).
type function mergeProps(base, fields)
	local result = types.copy(base)
	for name, prop in fields:properties() do
		result:setproperty(name, prop.read)
	end
	return result
end

export type NodeStyle = mergeProps<NodeStyleBase, {
	align: Align?,
}>

export type EventProps = {
	key: string?,
	a11y_label: string?,
	tooltip: string?,
	hit_region: boolean?,
	on_press: ActionRef?,
	on_secondary_press: ActionRef?,
	on_middle_press: ActionRef?,
	on_double_press: ActionRef?,
	on_wheel: ActionRef?,
	on_hover_change: ActionRef?,
	-- Fires on a settled layout report with zero width or height, including initial layout.
	on_collapsed: ActionRef?,
	on_drag: ActionRef?,
	on_key: ActionRef?,
	focus_after_press: string?,
	style: NodeStyle?,
}

-- Declarative ViewNode IR & 2D Canvas Primitives

export type CanvasPoint = { x: number, y: number } | { number }

export type CanvasRectOp = {
	op: "rect",
	x: number?,
	y: number?,
	width: number,
	height: number,
	fill: string?,
	stroke: string?,
	stroke_width: number?,
	radius: number?,
}

export type CanvasCircleOp = {
	op: "circle",
	cx: number?,
	cy: number?,
	x: number?,
	y: number?,
	radius: number,
	fill: string?,
	stroke: string?,
	stroke_width: number?,
}

export type CanvasArcOp = {
	op: "arc",
	cx: number?,
	cy: number?,
	x: number?,
	y: number?,
	radius: number,
	start_angle: number,
	end_angle: number,
	fill: string?,
	stroke: string?,
	stroke_width: number?,
}

export type CanvasLineOp = {
	op: "line",
	x1: number,
	y1: number,
	x2: number,
	y2: number,
	stroke: string?,
	stroke_width: number?,
}

export type CanvasPolylineOp = {
	op: "polyline",
	points: { CanvasPoint },
	stroke: string?,
	stroke_width: number?,
	closed: boolean?,
}

export type CanvasPolygonOp = {
	op: "polygon" | "poly",
	points: { CanvasPoint },
	fill: string?,
	stroke: string?,
	stroke_width: number?,
}

export type CanvasTextOp = {
	op: "text",
	x: number?,
	y: number?,
	text: string,
	color: string?,
	font_size: number?,
	font_family: string?,
	align: TextAlign?,
}

export type CanvasPixelsOp = {
	op: "pixels",
	x: number?,
	y: number?,
	width: number,
	height: number,
	draw_width: number?,
	draw_height: number?,
	rgba: buffer | string | { number },
}

export type CanvasOp =
	CanvasRectOp
	| CanvasCircleOp
	| CanvasArcOp
	| CanvasLineOp
	| CanvasPolylineOp
	| CanvasPolygonOp
	| CanvasTextOp
	| CanvasPixelsOp

export type ChoiceOption = string | {
	value: string,
	label: string?,
	icon: string?,
	disabled: boolean?,
}

export type SliderTick = number | {
	value: number,
	label: string?,
	snap: boolean?,
	snap_threshold: number?,
}

export type ViewNode = {
	__node: string,
	[string]: any,
}

export type ViewNodeList = { ViewNode } | { ViewNode? }

export type WidgetProps = mergeProps<NodeStyle, EventProps>

export type ContainerProps = mergeProps<WidgetProps, {
	children: ViewNodeList?,
	child: ViewNode?,
}>

export type ScrollProps = mergeProps<ContainerProps, {
	axis: ScrollAxis?,
}>

export type GridProps = mergeProps<ContainerProps, {
	columns: number?,
	row_gap: number?,
	col_gap: number?,
}>

export type BarIconButtonProps = mergeProps<WidgetProps, {
	glyph: string?,
	svg: string?,
	font_family: string?,
	slot: BarSlotKind?,
	active: boolean?,
	opacity: number?,
	color: string?,
	label: string?,
}>

export type TextProps = mergeProps<mergeProps<NodeStyleBase, EventProps>, {
	text: string?,
	align: TextAlign?,
}>

export type IconProps = mergeProps<WidgetProps, {
	glyph: string?,
	svg: string?,
	name: string?,
	size: number?,
	font_family: string?,
	color: string?,
}>

export type MarqueeProps = mergeProps<WidgetProps, {
	text: string,
	max_width: number?,
	speed_px_per_sec: number?,
	paused: boolean?,
	gap: number?,
}>

export type ImageProps = mergeProps<WidgetProps, {
	source: string,
	width: number?,
	height: number?,
	symbolic_tint: boolean?,
	fit: ImageFit?,
	decode_width: number?,
	decode_height: number?,
	placeholder_bg: string?,
	anchor: ImageAnchor?,
}>

export type DotProps = mergeProps<WidgetProps, {
	diameter: number?,
	fill: string?,
	border_color: string?,
	border_width: number?,
}>

export type ButtonProps = mergeProps<WidgetProps, {
	label: string,
	icon: string?,
	icon_color: string?,
	variant: ButtonVariant?,
	disabled: boolean?,
	active: boolean?,
}>

export type ToggleProps = mergeProps<WidgetProps, {
	label: string,
	description: string?,
	checked: boolean?,
	disabled: boolean?,
	on_change: ActionRef?,
}>

export type SliderProps = mergeProps<WidgetProps, {
	label: string?,
	min: number?,
	max: number?,
	step: number?,
	value: number?,
	unit: string?,
	ticks: { SliderTick }?,
	muted: boolean?,
	disabled: boolean?,
	on_change: ActionRef?,
	on_commit: ActionRef?,
}>

export type DropdownProps = mergeProps<WidgetProps, {
	label: string?,
	icon: string?,
	icon_color: string?,
	selected: string?,
	options: { ChoiceOption },
	placeholder: string?,
	disabled: boolean?,
	on_change: ActionRef?,
}>

export type SegmentedProps = mergeProps<WidgetProps, {
	selected: string?,
	options: { ChoiceOption },
	disabled: boolean?,
	on_change: ActionRef?,
}>

export type TextFieldProps = mergeProps<WidgetProps, {
	value: string?,
	placeholder: string?,
	secret: boolean?,
	autofocus: boolean?,
	disabled: boolean?,
	on_change: ActionRef?,
	on_submit: ActionRef?,
}>

export type NumberFieldProps = mergeProps<WidgetProps, {
	label: string?,
	value: number?,
	min: number?,
	max: number?,
	step: number?,
	unit: string?,
	disabled: boolean?,
	on_change: ActionRef?,
	on_commit: ActionRef?,
}>

export type ProgressProps = mergeProps<WidgetProps, {
	fraction: number,
	tick: number?,
	pulsing: boolean?,
	striped: boolean?,
	height: number?,
	color: string?,
	track_color: string?,
}>

export type PanelHeroProps = mergeProps<WidgetProps, {
	icon: string?,
	icon_font_family: string?,
	icon_size: number?,
	title: string,
	subtitle: string?,
	trailing: ViewNode?,
}>

export type SectionHeaderProps = mergeProps<WidgetProps, {
	title: string,
	trailing: ViewNode?,
}>

export type SeparatorProps = mergeProps<WidgetProps, {
	vertical: boolean?,
}>

export type MenuRowProps = mergeProps<WidgetProps, {
	label: string,
	subtitle: string?,
	icon: string?,
	trailing_text: string?,
	checked: boolean?,
	has_submenu: boolean?,
	disabled: boolean?,
	danger: boolean?,
}>

export type CanvasProps = mergeProps<WidgetProps, {
	width: number,
	height: number,
	ops: { CanvasOp }?,
	draw: { CanvasOp }?,
}>

export type UiDrawModule = {
	rect: (props: {
		x: number?,
		y: number?,
		width: number,
		height: number,
		fill: string?,
		stroke: string?,
		stroke_width: number?,
		radius: number?,
	}) -> CanvasRectOp,
	circle: (props: {
		cx: number?,
		cy: number?,
		x: number?,
		y: number?,
		radius: number,
		fill: string?,
		stroke: string?,
		stroke_width: number?,
	}) -> CanvasCircleOp,
	arc: (props: {
		cx: number?,
		cy: number?,
		x: number?,
		y: number?,
		radius: number,
		start_angle: number,
		end_angle: number,
		fill: string?,
		stroke: string?,
		stroke_width: number?,
	}) -> CanvasArcOp,
	line: (props: {
		x1: number,
		y1: number,
		x2: number,
		y2: number,
		stroke: string?,
		stroke_width: number?,
	}) -> CanvasLineOp,
	polyline: (props: {
		points: { CanvasPoint },
		stroke: string?,
		stroke_width: number?,
		closed: boolean?,
	}) -> CanvasPolylineOp,
	polygon: (props: {
		points: { CanvasPoint },
		fill: string?,
		stroke: string?,
		stroke_width: number?,
	}) -> CanvasPolygonOp,
	text: (props: {
		x: number?,
		y: number?,
		text: string,
		color: string?,
		font_size: number?,
		font_family: string?,
		align: TextAlign?,
	}) -> CanvasTextOp,
	pixels: (props: {
		x: number?,
		y: number?,
		width: number,
		height: number,
		draw_width: number?,
		draw_height: number?,
		rgba: buffer | string | { number },
	}) -> CanvasPixelsOp,
}

export type UiModule = {
	row: (props: ContainerProps?, children: ViewNodeList?) -> ViewNode,
	col: (props: ContainerProps?, children: ViewNodeList?) -> ViewNode,
	stack: (props: ContainerProps?, children: ViewNodeList?) -> ViewNode,
	box: (props: ContainerProps?, children: ViewNodeList?) -> ViewNode,
	scroll: (props: ScrollProps?, children: ViewNodeList?) -> ViewNode,
	grid: (props: GridProps?, children: ViewNodeList?) -> ViewNode,
	spacer: (flexOrProps: (number | WidgetProps)?) -> ViewNode,
	bar_icon_button: (props: BarIconButtonProps) -> ViewNode,
	text: (textOrProps: string | TextProps, props: TextProps?) -> ViewNode,
	icon: (props: IconProps) -> ViewNode,
	marquee: (props: MarqueeProps) -> ViewNode,
	image: (props: ImageProps) -> ViewNode,
	dot: (props: DotProps) -> ViewNode,
	button: (props: ButtonProps) -> ViewNode,
	toggle: (props: ToggleProps) -> ViewNode,
	slider: (props: SliderProps) -> ViewNode,
	dropdown: (props: DropdownProps) -> ViewNode,
	segmented: (props: SegmentedProps) -> ViewNode,
	text_field: (props: TextFieldProps) -> ViewNode,
	number_field: (props: NumberFieldProps) -> ViewNode,
	progress: (props: ProgressProps) -> ViewNode,
	panel_hero: (props: PanelHeroProps) -> ViewNode,
	section_header: (props: SectionHeaderProps) -> ViewNode,
	separator: (props: SeparatorProps?) -> ViewNode,
	menu_row: (props: MenuRowProps) -> ViewNode,
	canvas: (props: CanvasProps) -> ViewNode,
	action: (handler: string, payload: JsonValue?) -> { handler: string, payload: JsonValue? },
	draw: UiDrawModule,
}

-- Extension Lifecycle Contexts & Module Interface

export type InitCtx = {
	id: string,
	name: string,
	version: string,
	dir: string,
	config: JsonObject,
}

export type MonitorCtx = {
	monitor_name: string,
	width: number,
	height: number,
	scale: number,
	bar_position: "top" | "bottom" | "left" | "right",
	bar_thickness: number,
	available_bar_span: number?,
	font_scale: number,
	vertical: boolean,
	panel_open: boolean,
	fullscreen: boolean,
	reduce_motion: boolean,
}

export type PanelCtx = {
	monitor_name: string,
	panel_id: string?,
	width: number,
	max_height: number,
	font_scale: number,
	reduce_motion: boolean,
}

export type OverlayCtx = {
	monitor_name: string,
	width: number,
	height: number,
	scale: number,
	font_scale: number,
	reduce_motion: boolean,
}

export type ModalCloseReason = "escape" | "outside-click" | "apply" | "replaced" | "ipc" | string

export type ModalCtx = {
	monitor_name: string,
	monitor_width: number,
	monitor_height: number,
	scale: number,
	font_scale: number,
	corner_radius: number,
	card_border_width: number?,
	reduce_motion: boolean,
	is_light: boolean,
	emoji_font: boolean?,
	caps_lock: boolean?,
	lid_closed: boolean?,
	xkb_layout: string?,
	open_generation: number,
	args: JsonValue,
}

export type ModalOpenOutcome = {
	cancel: boolean?,
	notify: string?,
}

export type ModalKeyEvent = {
	key: string,
	text: string?,
	shift: boolean,
	ctrl: boolean,
	alt: boolean,
	super: boolean,
	["repeat"]: boolean,
}

export type ExtensionModule<State = any> = {
	init: ((ctx: InitCtx) -> State)?,
	render_bar: ((state: State, monitor_ctx: MonitorCtx) -> ViewNode?)?,
	render_panel: ((state: State, panel_ctx: PanelCtx) -> ViewNode?)?,
	render_hud: ((state: State, overlay_ctx: OverlayCtx) -> ViewNode?)?,
	render_overlay: ((state: State, overlay_ctx: OverlayCtx) -> ViewNode?)?,
	on_open: ((state: State, args: JsonValue, modal_ctx: ModalCtx) -> (ModalOpenOutcome | boolean)?)?,
	on_close: ((state: State, reason: ModalCloseReason) -> ())?,
	render_modal: ((state: State, modal_ctx: ModalCtx) -> ViewNode?)?,
	-- A handled modal key may also return an element key to reveal in its scroll viewport.
	on_key: (((state: State, key_event: ModalKeyEvent) -> boolean?)
		| ((state: State, key_event: ModalKeyEvent) -> (boolean, string?)))?,
	on_action: ((state: State, action_id: string, payload: JsonValue) -> ())?,
	on_event: ((state: State, topic: string, payload: JsonValue) -> boolean?)?,
	on_ipc: ((state: State, action: string, args: { JsonValue }) -> JsonValue)?,
	on_config_changed: ((state: State, new_config: JsonObject) -> ())?,
	destroy: ((state: State) -> ())?,
}

-- Host Capability Modules (`shell.*`)

export type TopicCallback = (payload: JsonValue, topic: string, state: any) -> ()
export type IpcCallback = (action: string, args: { JsonValue }, state: any) -> JsonValue

export type XdgPaths = {
	home: string,
	config_home: string,
	state_home: string,
	cache_home: string,
	data_home: string,
	runtime_dir: string?,
}

export type ProcessRunOpts = {
	stdin: string?,
	timeout_ms: number?,
	cwd: string?,
	env: { [string]: string }?,
}

export type ProcessRunOutput = {
	exit_code: number,
	stdout: string,
	stderr: string,
	timed_out: boolean,
}

export type ProcessSpawnOpts = {
	detached: boolean?,
	cwd: string?,
	env: { [string]: string }?,
	topic: string?,
}

export type HttpGetOpts = {
	headers: { [string]: string }?,
	timeout_ms: number?,
}

export type HttpResponse = {
	status: number,
	body: string,
	headers: { [string]: string },
}

export type TcpConnectOpts = {
	nodelay: boolean?,
}

export type ShellLogModule = {
	debug: (msg: string) -> (),
	info: (msg: string) -> (),
	warn: (msg: string) -> (),
	error: (msg: string) -> (),
}

export type ShellConfigModule = {
	get: () -> JsonObject,
	update_self: (patch: JsonObject) -> JsonObject,
	call: (method: string, params: JsonValue?) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type ThemePalette = {
	background: string?,
	dark_background: string?,
	darker_background: string?,
	lighter_background: string?,
	foreground: string?,
	accent: string?,
	selection: string?,
	muted: string?,
	red: string?,
	orange: string?,
	yellow: string?,
	green: string?,
	cyan: string?,
	blue: string?,
	magenta: string?,
	cursor: string?,
	selection_background: string?,
	selection_foreground: string?,
	[string]: string?,
}

export type ThemeEntry = {
	slug: string,
	name: string,
	dir: string,
	is_user: boolean,
	is_stock: boolean,
	deletable: boolean,
	is_active: boolean,
	is_light: boolean,
	preview_path: string?,
	preview_file_size: number?,
	thumbnail_path: string?,
	background_count: number,
	palette: ThemePalette,
}

export type ThemeCurrent = {
	slug: string,
	name: string,
	is_light: boolean,
	background: string?,
}

export type BackgroundsOpts = {
	theme: string?,
	all_themes: boolean?,
}

export type BackgroundEntry = {
	path: string,
	filename: string,
	label: string,
	theme_slug: string,
	is_user: boolean,
	is_video: boolean,
	is_hdr: boolean?,
	is_active: boolean,
	thumbnail_path: string?,
	width: number?,
	height: number?,
	file_size: number?,
}

export type WallpaperDirsInfo = {
	dirs: { string },
	user_dirs: { string },
	primary_dir: string?,
	can_choose_image: boolean,
	can_open_folder: boolean,
}

export type WallpaperOutputTarget = {
	name: string,
	wallpaper: string?,
	source: string?,
}

export type WallpaperOutputsInfo = {
	available: boolean,
	mode: string,
	default_wallpaper: string?,
	span_wallpaper: string?,
	outputs: { WallpaperOutputTarget },
	mirrored: { [string]: string },
}

export type ShellThemeModule = {
	tokens: () -> JsonObject,
	on_change: (cb: TopicCallback?) -> (),
	call: (method: string, params: JsonValue?) -> JsonValue,
	list: () -> { ThemeEntry },
	current: () -> ThemeCurrent,
	backgrounds: (opts: BackgroundsOpts?) -> { BackgroundEntry },
	current_background: () -> string?,
	wallpaper_dirs: () -> WallpaperDirsInfo,
	choose_wallpaper_image: () -> JsonValue,
	open_wallpaper_folder: () -> JsonValue,
	wallpaper_mode: () -> string,
	wallpaper_outputs: () -> WallpaperOutputsInfo,
	set_wallpaper_mode: (mode: string) -> JsonValue,
	apply: (slug: string) -> JsonValue,
	preview_colors: (slug: string?) -> JsonValue,
	set_background: (path: string, fitOrOpts: (string | JsonObject)?) -> JsonValue,
	clear_background: (output: string?) -> JsonValue,
	next_background: () -> JsonValue,
	remove: (slug: string) -> JsonValue,
	prefetch_thumbnails: (paths: { string }, max_px: number?) -> JsonValue,
	text_size: () -> number,
	set_text_size: (pxOrOpts: number | { size: number }) -> JsonValue,
}

export type ShellUiModule = {
	toggle_panel: (panel_id: string?, monitor: string?) -> JsonValue,
	open_panel: (panel_id: string?, monitor: string?) -> JsonValue,
	close_panel: (panel_id: string?) -> JsonValue,
	toggle_popup: (popup_id: string?, monitor: string?) -> JsonValue,
	open_popup: (popup_id: string?, monitor: string?) -> JsonValue,
	close_popup: (popup_id: string?) -> JsonValue,
	open_modal: (modal_id: string, args: JsonValue?, monitor: string?) -> JsonValue,
	toggle_modal: (modal_id: string, args: JsonValue?, monitor: string?) -> JsonValue,
	close_modal: (modal_id: string?, reason: string?) -> JsonValue,
	set_overlay: (visible: boolean, monitor: string?) -> JsonValue,
	set_input_mode: (mode: OverlayInputMode) -> JsonValue,
	show_tooltip: (text: string) -> JsonValue,
	hide_tooltip: () -> JsonValue,
	open_settings: (page: string?) -> JsonValue,
	command: (name: string, payload: JsonValue?) -> JsonValue,
}

export type ClipboardEntry = {
	id: string,
	type: "text" | "image",
	text: string?,
	path: string?,
	mime: string?,
	captured_at: string?,
	capturedAt: string?,
	inode: string?,
	gen: number?,
	pinned: boolean?,
	width: number?,
	height: number?,
	size_bytes: number?,
}

export type ShellClipboardModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	list: () -> { ClipboardEntry },
	copy: (textOrSpec: string | { id: string }) -> JsonValue,
	copy_entry: (id: string) -> JsonValue,
	paste_entry: (id: string) -> JsonValue,
	read: () -> JsonValue,
	pin: (id: string) -> JsonValue,
	unpin: (id: string) -> JsonValue,
	toggle_pin: (id: string) -> JsonValue,
	delete: (id: string) -> boolean,
	clear: (include_pinned: (boolean | { include_pinned: boolean? })?) -> { ok: boolean, include_pinned: boolean },
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellIpcModule = {
	register: (target: string, handler: IpcCallback?) -> (),
	call: (target: string, action: string, args: { JsonValue }?) -> JsonValue,
}

-- Policy bounds: after_ms >= 50 ms, every_ms >= 1000 ms, wall_clock >= 1000 ms,
-- and all durations <= 7 days (604,800,000 ms); out-of-range values are clamped with
-- a host warning. Up to 8 simultaneous active timers per extension; all timers owned
-- by an extension are automatically cancelled on disable, reload, or destroy.
export type ShellTimerModule = {
	after_ms: (delay_ms: number, topic: string, cb: TopicCallback?) -> string,
	every_ms: (interval_ms: number, topic: string, cb: TopicCallback?) -> string,
	wall_clock: (step_ms: number, topic: string?, cb: TopicCallback?) -> string,
	cancel: (timer_id: string) -> boolean,
}

export type ShellFsModule = {
	read: (path: string) -> string,
	read_bytes: (path: string) -> buffer,
	write_atomic: (path: string, data: buffer | string) -> (),
	exists: (path: string) -> boolean,
	watch: (path: string, topic: string?, cb: TopicCallback?) -> string,
	xdg_paths: () -> XdgPaths,
}

export type ShellProcessModule = {
	run: (
		cmdOrTable: string | { string } | ({ program: string, args: { string }? } & ProcessRunOpts),
		args: { string }?,
		opts: ProcessRunOpts?
	) -> ProcessRunOutput,
	spawn: (
		cmdOrTable: string | { string } | ({ program: string, args: { string }? } & ProcessSpawnOpts),
		args: { string }?,
		opts: ProcessSpawnOpts?
	) -> number,
	spawn_detached: (
		cmdOrTable: string | { string } | ({ program: string, args: { string }? } & ProcessSpawnOpts),
		args: { string }?,
		opts: ProcessSpawnOpts?
	) -> number,
	watch_lines: (program: string, args: { string }?, topic: string, cb: TopicCallback?) -> number,
}

export type ShellHttpModule = {
	get: (url: string, opts: HttpGetOpts?) -> HttpResponse,
	download_cached: (url: string, ttl_secs: number?) -> string,
}

export type ShellTcpSocketModule = {
	connect: (host: string, port: number, opts: TcpConnectOpts?) -> string,
	send: (handle: string, data: buffer | string) -> number,
	send_bytes: (handle: string, data: buffer | string) -> number,
	recv: (handle: string, max_bytes: number?, timeout_ms: number?) -> buffer,
	recv_bytes: (handle: string, max_bytes: number?, timeout_ms: number?) -> buffer,
	close: (handle: string) -> (),
}

export type ShellUnixSocketModule = {
	connect: (path: string) -> string,
	send: (handle: string, data: buffer | string) -> number,
	send_bytes: (handle: string, data: buffer | string) -> number,
	recv: (handle: string, max_bytes: number?, timeout_ms: number?) -> buffer,
	recv_bytes: (handle: string, max_bytes: number?, timeout_ms: number?) -> buffer,
	close: (handle: string) -> (),
}

export type ShellSocketModule = {
	tcp: ShellTcpSocketModule,
	unix: ShellUnixSocketModule,
	tcp_connect: (host: string, port: number, opts: TcpConnectOpts?) -> string,
	unix_connect: (path: string) -> string,
}

export type ShellTzModule = {
	query: (action: string, params: JsonValue?) -> JsonValue,
	offset: (params: JsonValue?) -> JsonValue,
	list_zones: () -> { string },
	coordinates: (zone: string) -> JsonValue,
	transitions: (params: JsonValue?) -> JsonValue,
	local_zone: () -> string,
}

-- Kylver-Native Desktop & System Service Modules

export type WorkspaceSnapshot = {
	id: number,
	name: string,
	layout_id: string,
	window_count: number,
	active: boolean,
	urgent: boolean,
}

export type WindowSummary = {
	id: number,
	app_id: string,
	title: string,
	workspace_id: number,
	focused: boolean,
	floating: boolean,
	fullscreen: boolean,
}

export type OutputModeSummary = {
	width: number,
	height: number,
	refresh_mhz: number,
	preferred: boolean?,
}

export type OutputSummary = {
	name: string,
	width: number,
	height: number,
	refresh_mhz: number,
	scale_120: number,
	focused: boolean,
	x: number?,
	y: number?,
	transform: number?,
	physical_width_mm: number?,
	physical_height_mm: number?,
	internal: boolean?,
	make: string?,
	model: string?,
	serial: string?,
	description: string?,
	mirror_of: string?,
	available_modes: { OutputModeSummary }?,
	enabled: boolean?,
	active_workspace: number?,
	active_layout: string?,
	workspaces: { WorkspaceSnapshot }?,
	gamma_controlled: boolean?,
	fps: number?,
}

export type NightLightMode = "off" | "manual" | "schedule" | "auto-solar" | string

export type NightLightSnapshot = {
	enabled: boolean,
	active: boolean,
	mode: NightLightMode,
	effective_kelvin: number,
	target_night_kelvin: number,
	hardware_ctm_active: boolean,
	yielded_outputs: { string },
	next_transition_unix: number?,
}

export type NightLightStatus = NightLightSnapshot

export type NightLightPatch = {
	enabled: boolean?,
	temperature_k: number?,
	mode: NightLightMode?,
}

export type MonitorSetPatch = {
	name: string?,
	monitor: string?,
	width: number?,
	height: number?,
	refresh_mhz: number?,
	refresh: number?,
	scale_120: number?,
	scale: number?,
	transform: number?,
	x: number?,
	y: number?,
	mirror_of: string?,
	enabled: boolean?,
}

export type PanelSummary = {
	id: string,
	role: string,
	output_name: string?,
	visible: boolean,
}

export type BrightnessBackend =
	{ kind: "sysfs", device: string }
	| { kind: "ddc-ci", bus: number }
	| { kind: "unavailable" }

export type DisplayBrightnessInfo = {
	connector: string?,
	output_name: string?,
	available: boolean,
	percent: number,
	device: string?,
	backend: BrightnessBackend?,
}

export type MonitorBrightnessEntry = {
	output_name: string,
	backend: BrightnessBackend,
	available: boolean,
	percent: number,
	device: string?,
}

export type BacklightStatus = {
	available: boolean,
	percent: number,
	device: string?,
}

export type KbdBacklightStatus = {
	available: boolean,
	percent: number,
	device: string?,
}

export type MonitorSnapshot = {
	display_backlight: BacklightStatus,
	kbd_backlight: KbdBacklightStatus,
	night_light_enabled: boolean,
	night_light_kelvin: number,
}

export type KeybindEntry = {
	id: string,
	chord: string,
	default_chord: string,
	label: string,
	description: string,
	category: string,
	overridden: boolean,
}

export type XkbLayoutEntry = {
	index: number,
	code: string,
	variant: string,
	name: string,
	short_code: string,
}

export type KeyboardLayoutSnapshot = {
	active_index: number,
	active_name: string,
	active_short_code: string,
	layouts: { XkbLayoutEntry },
	model: string,
	options: string,
	repeat_delay: number,
	repeat_rate: number,
}

export type XkbState = KeyboardLayoutSnapshot

export type InputDeviceSummary = {
	sysname: string,
	name: string,
	kind: string,
	vendor_id: number,
	product_id: number,
	tap_supported: boolean,
	natural_scroll_supported: boolean,
	mapped_output: string?,
}

export type CursorSnapshot = {
	theme: string,
	size: number,
}

export type InputSnapshot = {
	keyboard: KeyboardLayoutSnapshot,
	cursor: CursorSnapshot,
	devices: { InputDeviceSummary },
}

export type KeyboardLockState = {
	caps_lock: boolean,
	num_lock: boolean,
}

export type CompositorSnapshot = {
	wayland_display: string,
	active_workspace: number,
	active_layout: string,
	available_layouts: { string },
	focused_window_id: number?,
	shell_connected: boolean,
	theme_name: string,
	roundness_percent: number,
	workspace_count: number?,
	workspace_switching: ("independent" | "linked")?,
	workspaces: { WorkspaceSnapshot },
	windows: { WindowSummary },
	outputs: { OutputSummary },
	panels: { PanelSummary },
	night_light: NightLightSnapshot?,
	brightness_by_connector: { [string]: DisplayBrightnessInfo }?,
	monitor: MonitorSnapshot?,
	locked: boolean?,
	dpms_on: boolean?,
	input: InputSnapshot?,
	keyboard_locks: KeyboardLockState?,
}

export type ShellCompositorModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	snapshot: () -> CompositorSnapshot,
	input_snapshot: () -> InputSnapshot,
	monitor_snapshot: () -> MonitorSnapshot,
	workspaces: () -> { WorkspaceSnapshot },
	outputs: () -> { OutputSummary },
	windows: () -> { WindowSummary },
	active_window: () -> WindowSummary?,
	active_layout: () -> string,
	switch_workspace: (workspace_id: number | { id: number, output: string? }) -> JsonValue,
	cycle_layout: (opts: ({ output: string? })?) -> JsonValue,
	set_layout: (layout_id: string | { layout: string, output: string? }) -> JsonValue,
	switch_keyboard_layout: (delta: number?) -> JsonValue,
	cycle_xkb_layout: (delta: number?) -> JsonValue,
	set_keyboard_layout: (index: number) -> JsonValue,
	set_xkb_layout: (index: number) -> JsonValue,
	focus_window: (window_id: number) -> JsonValue,
	close_window: (window_id: number) -> JsonValue,
	toggle_float: (window_id: number) -> JsonValue,
	set_monitor: (patch: MonitorSetPatch) -> JsonValue,
	brightness_list: () -> { MonitorBrightnessEntry },
	brightness_get: (
		connectorOrParams: (string | { connector: string?, monitor: string?, name: string?, output: string? })?
	) -> DisplayBrightnessInfo,
	brightness_set: (
		percentOrParams: number | { percent: number, connector: string?, monitor: string?, output: string? },
		connector: string?
	) -> DisplayBrightnessInfo,
	brightness_adjust: (
		deltaOrParams: number | { delta: number, connector: string?, monitor: string?, output: string? },
		connector: string?
	) -> DisplayBrightnessInfo,
	kbd_brightness_get: () -> KbdBacklightStatus,
	kbd_brightness_set: (percentOrParams: number | { percent: number }) -> KbdBacklightStatus,
	kbd_brightness_adjust: (deltaOrParams: number | { delta: number?, step: number? }) -> KbdBacklightStatus,
	night_light_get: () -> NightLightSnapshot,
	night_light_status: () -> NightLightSnapshot,
	night_light_set: (patchOrEnabled: NightLightPatch | boolean, kelvin: number?) -> JsonValue,
	set_night_light: (patchOrEnabled: NightLightPatch | boolean, kelvin: number?) -> JsonValue,
	toggle_night_light: () -> JsonValue,
	keybinds: () -> { KeybindEntry },
	on_event: (eventOrCb: string | TopicCallback?, cb: TopicCallback?) -> (),
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellMonitorModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	snapshot: () -> MonitorSnapshot,
	brightness_list: () -> { MonitorBrightnessEntry },
	brightness_get: (
		connectorOrParams: (string | { connector: string?, monitor: string?, name: string?, output: string? })?
	) -> DisplayBrightnessInfo,
	brightness_set: (
		percentOrParams: number | { percent: number, connector: string?, monitor: string?, output: string? },
		connector: string?
	) -> DisplayBrightnessInfo,
	brightness_adjust: (
		deltaOrParams: number | { delta: number, connector: string?, monitor: string?, output: string? },
		connector: string?
	) -> DisplayBrightnessInfo,
	kbd_brightness_get: () -> KbdBacklightStatus,
	kbd_brightness_set: (percentOrParams: number | { percent: number }) -> KbdBacklightStatus,
	kbd_brightness_adjust: (deltaOrParams: number | { delta: number?, step: number? }) -> KbdBacklightStatus,
	night_light_get: () -> NightLightSnapshot,
	night_light_status: () -> NightLightSnapshot,
	night_light_set: (patchOrEnabled: NightLightPatch | boolean, kelvin: number?) -> JsonValue,
	set_night_light: (patchOrEnabled: NightLightPatch | boolean, kelvin: number?) -> JsonValue,
	toggle_night_light: () -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type ClockSnapshot = {
	time_short: string,
	time_seconds: string,
	date_short: string,
	date_iso: string,
	unix_seconds: number,
}

export type ShellClockModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	now: () -> ClockSnapshot,
	format: (fmt: string?) -> string,
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellLauncherModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	toggle: (route: string?) -> JsonValue,
	summon: (route: string?) -> JsonValue,
	close: () -> JsonValue,
	settings: (page: string?) -> JsonValue,
	is_visible: () -> boolean,
	on_visibility_change: (cb: TopicCallback?) -> (),
	on_change: (cb: TopicCallback?) -> (),
}

export type NotificationStatus = {
	owned_dbus: boolean,
	dbus_owned: boolean?,
	owner_name: string?,
	dnd: boolean,
	fullscreen_quiet_active: boolean?,
	active_count: number,
	history_count: number,
	unread_count: number,
	muted_apps: { string }?,
}

export type NotificationActionItem = {
	key: string,
	label: string,
	icon_name: string?,
}

export type NotificationOverlayHint = {
	value: number?,
	glyph: string?,
	sticky: boolean?,
	action_icons: boolean?,
	transient: boolean?,
	resident: boolean?,
	sync_tag: string?,
}

export type NotificationItem = {
	id: number,
	app_name: string,
	desktop_entry: string?,
	source_origin: string?,
	category: string?,
	app_icon: string?,
	app_icon_path: string?,
	app_icon_symbolic: boolean?,
	image_path: string?,
	summary: string,
	body_plain: string,
	body: string?,
	urgency: "low" | "normal" | "critical" | string,
	actions: { NotificationActionItem },
	overlay: NotificationOverlayHint?,
	sender_pid: number?,
	created_at_ms: number,
	silenced: boolean,
	read: boolean,
	is_active: boolean?,
}

export type ShellNotificationsModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
	status: () -> NotificationStatus,
	list_active: () -> { NotificationItem },
	list_history: (limit: number?) -> { NotificationItem },
	is_dnd: () -> boolean,
	set_dnd: (enabled: boolean) -> boolean,
	toggle_dnd: () -> boolean,
	dismiss: (id: number?) -> boolean,
	dismiss_all: () -> number,
	invoke: (id: number?) -> boolean,
	invoke_action: (id: number, key: string) -> boolean,
	mark_read: (id: number) -> boolean,
	mark_read_ids: (ids: { number }) -> number,
	mark_all_read: () -> (),
	remove_history: (id: number) -> boolean,
	clear_history: () -> (),
	set_app_muted: (app_name: string, muted: boolean) -> (),
	send_test: () -> number,
}

export type NotificationsApi = ShellNotificationsModule

export type TrayPixmapMeta = {
	width: number,
	height: number,
	byte_len: number,
	has_pixels: boolean,
}

export type TrayMenuItem = {
	id: number,
	label: string,
	enabled: boolean,
	visible: boolean,
	icon_name: string?,
	toggle_type: string?,
	toggle_state: number?,
	is_separator: boolean,
	children: { TrayMenuItem }?,
}

export type TrayItem = {
	service_key: string,
	bus_name: string,
	object_path: string,
	id: string,
	title: string,
	status: "passive" | "active" | "needs-attention" | string,
	icon_name: string?,
	icon_theme_path: string?,
	icon_path: string?,
	is_symbolic: boolean,
	pixmap: TrayPixmapMeta?,
	tooltip_title: string?,
	tooltip_description: string?,
	item_is_menu: boolean,
	menu_path: string?,
}

export type TraySnapshot = {
	available: boolean,
	watcher_hosted: boolean,
	items: { TrayItem },
}

export type ShellTrayModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	items: () -> { TrayItem },
	activate: (id: string, x: number?, y: number?) -> JsonValue,
	secondary_activate: (id: string, x: number?, y: number?) -> JsonValue,
	scroll: (id: string, delta: number, orientation: string?) -> JsonValue,
	open_dbusmenu: (id: string) -> JsonValue,
	click_menu_item: (id: string, menu_id: number) -> JsonValue,
	context_menu_fallback: (id: string, x: number?, y: number?) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type MediaPlayer = {
	key: string,
	bus_name: string,
	identity: string,
	playback_status: "playing" | "paused" | "stopped" | string,
	status: ("playing" | "paused" | "stopped" | string)?,
	title: string?,
	artist: string?,
	album: string?,
	art_url: string?,
	track_id: string?,
	length_us: number?,
	position_us: number?,
	position_updated_at_ms: number?,
	can_play: boolean?,
	can_pause: boolean?,
	can_go_next: boolean?,
	can_go_previous: boolean?,
	can_seek: boolean?,
	can_control: boolean?,
	is_proxy: boolean?,
	has_active_audio_stream: boolean?,
}

export type ShellMediaModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	players: () -> { MediaPlayer },
	active: () -> MediaPlayer?,
	select: (key: string) -> JsonValue,
	play_pause: () -> JsonValue,
	play: () -> JsonValue,
	pause: () -> JsonValue,
	next: () -> JsonValue,
	previous: () -> JsonValue,
	seek: (offset_us: number) -> JsonValue,
	set_position: (position_us: number) -> JsonValue,
	refresh_position: () -> { ok: boolean, position_us: number? },
	on_change: (cb: TopicCallback?) -> (),
}

export type ConnectivityState = "unknown" | "none" | "portal" | "limited" | "full"
export type NetworkKind = "disconnected" | "ethernet" | "wifi"

export type WifiAccessPoint = {
	ssid: string,
	bssid: string,
	strength: number,
	frequency_mhz: number,
	band: string,
	secured: boolean,
	active: boolean,
	known: boolean?,
	eap: boolean?,
}

export type NetworkDeviceInfo = {
	object_path: string,
	iface: string,
	kind: NetworkKind,
	state: number,
	connected: boolean,
	ipv4_address: string?,
	gateway: string?,
	speed_mbps: number?,
}

export type VpnConnection = {
	uuid: string,
	name: string,
	vpn_type: "vpn" | "wireguard" | string,
	active: boolean,
	state: number,
	settings_path: string?,
	active_path: string?,
}

export type NetworkStats = {
	iface: string,
	rx_bytes: number,
	tx_bytes: number,
	rx_bytes_per_sec: number,
	tx_bytes_per_sec: number,
}

export type NetworkSnapshot = {
	available: boolean,
	wireless_enabled: boolean,
	connectivity: ConnectivityState,
	active_kind: NetworkKind,
	active_iface: string?,
	active_ssid: string?,
	signal_strength: number,
	ethernet_speed_mbps: number?,
	ipv4_address: string?,
	gateway: string?,
	devices: { NetworkDeviceInfo },
	access_points: { WifiAccessPoint },
	vpns: { VpnConnection }?,
	active_vpn: string?,
	stats: NetworkStats?,
}

export type ShellNetworkModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	status: () -> NetworkSnapshot,
	wifi_list: () -> { WifiAccessPoint },
	vpn_list: () -> { VpnConnection },
	vpn_connect: (uuid_or_name: string) -> JsonValue,
	vpn_disconnect: (uuid_or_name: string) -> JsonValue,
	scan: () -> JsonValue,
	connect: (params: JsonValue) -> JsonValue,
	disconnect: (iface: string?) -> JsonValue,
	forget: (ssid: string) -> JsonValue,
	set_radio: (enabled: boolean) -> JsonValue,
	stats: (iface: string?) -> NetworkStats?,
	on_connectivity: (cb: TopicCallback?) -> (),
	on_change: (cb: TopicCallback?) -> (),
}

export type BatteryState =
	"unknown"
	| "charging"
	| "discharging"
	| "empty"
	| "fully-charged"
	| "pending-charge"
	| "pending-discharge"

export type BatterySnapshot = {
	is_present: boolean,
	percentage: number,
	state: BatteryState | string,
	time_to_empty: number,
	time_to_full: number,
	energy: number,
	energy_rate: number,
	energy_full: number,
	energy_full_design: number,
	capacity: number,
}

export type PowerProfileSnapshot = {
	available: boolean,
	active_profile: string,
	profiles: { string },
}

export type HourlyBatteryBucket = {
	hour_epoch: number,
	avg_percentage: number,
	min_percentage: number,
	max_percentage: number,
	charging: boolean,
	sample_count: number,
}

export type ChargeLimitSnapshot = {
	supported: boolean,
	writable: boolean,
	enabled: boolean,
	percent: number,
	min_percent: number,
	max_percent: number,
	top_up_active: boolean,
	device: string?,
}

export type PowerSnapshot = {
	available: boolean,
	on_battery: boolean,
	battery: BatterySnapshot,
	power_profiles: PowerProfileSnapshot,
	usage_24h: { HourlyBatteryBucket },
	charge_limit: ChargeLimitSnapshot?,
	charge_limit_supported: boolean?,
	charge_limit_enabled: boolean?,
	charge_limit_percent: number?,
	top_up_active: boolean?,
	lid_closed: boolean?,
}

export type PowerCapabilities = {
	can_suspend: boolean,
	can_reboot: boolean,
	can_poweroff: boolean,
}

export type SessionPowerAction = "lock" | "logout" | "suspend" | "reboot" | "shutdown"

export type ShellPowerModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	state: () -> PowerSnapshot,
	capabilities: () -> PowerCapabilities,
	session_action: (
		actionOrParams: SessionPowerAction | { action: SessionPowerAction, skip_confirm: boolean? },
		skip_confirm: boolean?
	) -> JsonValue,
	set_charge_limit: (enabled: boolean, percent: number?) -> JsonValue,
	top_up_once: () -> JsonValue,
	cancel_top_up: () -> JsonValue,
	profiles: () -> { string },
	active_profile: () -> string,
	set_profile: (profile: string) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type PipeWireNode = {
	id: number,
	name: string,
	description: string,
	media_class: string,
	app_name: string?,
	state: string,
	is_active_playback: boolean,
	is_recording_mic: boolean,
}

export type AudioDevice = {
	id: number,
	name: string,
	description: string,
	volume: number,
	volume_pct: number,
	muted: boolean,
	is_default: boolean,
	active_port: string?,
	profile: string?,
	state: string,
}

export type AudioStream = {
	id: number,
	name: string,
	description: string,
	app_name: string?,
	direction: "playback" | "record" | string,
	volume: number,
	volume_pct: number,
	muted: boolean,
	state: string,
}

export type MicPeakSnapshot = {
	active: boolean,
	dbfs: number,
	normalized: number,
	node_id: number?,
	recorder_app: string?,
}

export type PipeWireSnapshot = {
	available: boolean,
	nodes: { PipeWireNode },
	active_playback_apps: { string },
	mic_peak: MicPeakSnapshot,
	sinks: { AudioDevice },
	sources: { AudioDevice },
	streams: { AudioStream },
	default_sink_id: number?,
	default_source_id: number?,
}

export type ShellPipeWireModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	state: () -> PipeWireSnapshot,
	snapshot: () -> PipeWireSnapshot,
	audio_status: () -> PipeWireSnapshot,
	nodes: () -> { PipeWireNode },
	sinks: () -> { AudioDevice },
	sources: () -> { AudioDevice },
	streams: () -> { AudioStream },
	peak_level: (node_id: number?) -> MicPeakSnapshot,
	set_default_sink: (id: number) -> JsonValue,
	set_default_source: (id: number) -> JsonValue,
	set_volume: (node_id: number, volume: number) -> JsonValue,
	set_muted: (node_id: number, muted: boolean) -> JsonValue,
	toggle_mute: (node_id: number) -> JsonValue,
	set_stream_volume: (id: number, volume: number) -> JsonValue,
	set_stream_muted: (id: number, muted: boolean) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

-- status() and idle.changed share stay_awake (manual), active_inhibitors
-- (ScreenSaver cookie count, possibly including our own), app_inhibitors
-- ({app, reason} D-Bus leases), and wayland_inhibitors (active app labels).
-- toggle() and set_inhibited() affect only stay_awake.
export type ShellIdleModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	status: () -> JsonValue,
	is_inhibited: () -> boolean,
	set_inhibited: (inhibited: boolean) -> JsonValue,
	set_stay_awake: (inhibited: boolean) -> JsonValue,
	toggle: () -> JsonValue,
	toggle_stay_awake: () -> JsonValue,
	monitor_status: () -> JsonValue,
	set_enabled: (enabled: boolean) -> JsonValue,
	toggle_enabled: () -> JsonValue,
	set_config: (config: JsonObject) -> JsonValue,
	on_change: (cb: TopicCallback?) -> (),
}

export type Fcitx5InputMethod = {
	name: string,
	layout: string,
	short_label: string,
	is_keyboard: boolean,
}

export type Fcitx5Group = {
	name: string,
	default_layout: string,
	default_im: string,
	items: { Fcitx5InputMethod },
}

export type Fcitx5Snapshot = {
	available: boolean,
	active_im: string,
	short_label: string,
	is_ime_active: boolean,
	groups: { Fcitx5Group },
	input_methods: { Fcitx5InputMethod },
}

export type ShellFcitx5Module = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	state: () -> Fcitx5Snapshot,
	status: () -> Fcitx5Snapshot,
	cycle: () -> Fcitx5Snapshot,
	toggle: () -> Fcitx5Snapshot,
	set_current_im: (im_name: string) -> Fcitx5Snapshot,
	set_im: (name: string) -> Fcitx5Snapshot,
	on_change: (cb: TopicCallback?) -> (),
}

export type BluetoothAdapter = {
	path: string,
	alias: string,
	powered: boolean,
	discovering: boolean,
	discoverable: boolean,
}

export type BluetoothDevice = {
	path: string,
	address: string,
	name: string,
	alias: string,
	icon: string?,
	paired: boolean,
	trusted: boolean,
	connected: boolean,
	blocked: boolean,
	rssi: number?,
	battery_pct: number?,
}

export type BluetoothStatus = {
	available: boolean,
	adapters: { BluetoothAdapter },
	devices: { BluetoothDevice },
}

export type ShellBluetoothModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	status: () -> BluetoothStatus,
	set_powered: (powered: boolean) -> boolean,
	set_discovery: (discovering: boolean) -> boolean,
	connect: (address: string) -> boolean,
	disconnect: (address: string) -> boolean,
	pair: (address: string) -> boolean,
	remove: (address: string) -> boolean,
	set_trusted: (address: string, trusted: boolean) -> boolean,
	on_change: (cb: TopicCallback?) -> (),
	on_error: (cb: TopicCallback?) -> (),
}

export type PolkitIdentity = {
	kind: string,
	uid: number?,
	username: string,
}

export type PolkitPromptKind =
	{ kind: "polkit" }
	| { kind: "drive-unlock", device: string, label: string }

export type PolkitPromptStatus =
	{ state: "awaiting-input" }
	| { state: "authenticating" }
	| { state: "error", message: string }

export type PolkitRequester = {
	id: string,
	name: string,
	pid: number?,
}

export type PolkitPrompt = {
	cookie: string,
	kind: PolkitPromptKind,
	action_id: string,
	message: string,
	icon_name: string,
	details: { [string]: string }?,
	identities: { PolkitIdentity },
	selected_identity: string,
	status: PolkitPromptStatus,
	prompt_text: string?,
	echo_on: boolean,
	info_message: string?,
	error_message: string?,
	session_active: boolean?,
	requester: PolkitRequester?,
	expected_reason: string?,
}

export type PolkitSnapshot = {
	registered: boolean,
	active: PolkitPrompt?,
	queue: { PolkitPrompt },
}

export type PolkitSubmitOutcome = {
	ok: boolean,
	outcome: "succeeded" | "needs-input" | "failed" | "cancelled" | string,
	error: string?,
	prompt_text: string?,
	echo_on: boolean?,
	info_message: string?,
	error_message: string?,
}

export type ShellPolkitModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	snapshot: () -> PolkitSnapshot,
	state: () -> PolkitSnapshot,
	status: () -> PolkitSnapshot,
	active: () -> PolkitPrompt?,
	queue: () -> { PolkitPrompt },
	respond: (
		cookieOrPayload: string | JsonObject,
		usernameOrPassword: string?,
		password: string?
	) -> PolkitSubmitOutcome,
	submit: (
		cookieOrPayload: string | JsonObject,
		usernameOrPassword: string?,
		password: string?
	) -> PolkitSubmitOutcome,
	retry: (cookie: string?) -> boolean,
	cancel: (cookie: string?) -> boolean,
	select_identity: (cookieOrUsername: string, username: string?) -> boolean,
	unlock_drive: (device: string, label: string?) -> string,
	on_change: (cb: TopicCallback?) -> (),
}

export type PortalSourceKind = "monitor" | "window"

export type PortalCandidate = {
	id: string,
	kind: PortalSourceKind,
	title: string,
	subtitle: string,
	app_id: string?,
	width: number,
	height: number,
	thumbnail_path: string?,
	icon_name: string?,
	icon_path: string?,
}

export type PortalPickerMode = "screen-cast" | "wallpaper-preview"

export type WallpaperPreviewSpec = {
	target: "background" | "lockscreen" | "both" | string,
	filename: string,
	preview_path: string?,
	width: number,
	height: number,
}

export type PortalPickerRequest = {
	request_id: string,
	app_id: string,
	mode: PortalPickerMode?,
	allow_monitors: boolean,
	allow_windows: boolean,
	multiple: boolean,
	allow_persist: boolean,
	cursor_mode: number,
	candidates: { PortalCandidate },
	wallpaper: WallpaperPreviewSpec?,
}

export type PortalPickerSnapshot = {
	active: PortalPickerRequest?,
	queue_len: number,
}

export type ShellPortalModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	snapshot: () -> PortalPickerSnapshot,
	active: () -> PortalPickerRequest?,
	confirm: (
		requestIdOrPayload: string | {
			request_id: string,
			selected_ids: { string },
			persist: boolean?,
		},
		selected_ids: { string }?,
		persist: boolean?
	) -> boolean,
	cancel: (request_id: string?) -> boolean,
	on_change: (cb: TopicCallback?) -> (),
}

export type LockStatus = {
	locked: boolean,
	dpms_on: boolean?,
	phase: ("unlocked" | "locking" | "locked" | "locked-crashed" | string)?,
}

export type ShellLockModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	status: () -> LockStatus,
	is_locked: () -> boolean,
	lock: () -> boolean,
	on_change: (cb: TopicCallback?) -> (),
}

export type CaptureAudioMode = "none" | "system" | "mic" | "both" | string

export type CaptureTarget =
	{ kind: "full-screen" }
	| { kind: "region", x: number, y: number, width: number, height: number }
	| { kind: "window", id: number }
	| JsonObject

export type CaptureStatusSnapshot = {
	recording: boolean,
	target: CaptureTarget?,
	region: { number }?,
	audio: CaptureAudioMode,
	fps: number,
	include_cursor: boolean,
	output_path: string?,
	encoder: string?,
	started_at_unix_ms: number?,
	elapsed_ms: number,
	frames_written: number,
	last_screenshot_path: string?,
	last_recording_path: string?,
}

export type CaptureRecentItem = {
	kind: "screenshot" | "recording" | string,
	path: string,
	filename: string,
	width: number,
	height: number,
	duration_ms: number?,
	timestamp_unix_ms: number,
}

export type CaptureStatus = {
	status: CaptureStatusSnapshot,
	recent: { CaptureRecentItem },
	last_event: JsonValue?,
}

export type ScreenshotOptions = {
	target: CaptureTarget?,
	include_cursor: boolean?,
	copy_to_clipboard: boolean?,
	save_path: string?,
}

export type RecordingStartOptions = {
	target: CaptureTarget?,
	include_cursor: boolean?,
	audio: CaptureAudioMode?,
	fps: number?,
	save_path: string?,
}

export type ShellCaptureModule = {
	call: (method: string, params: JsonValue?) -> JsonValue,
	status: () -> CaptureStatus,
	recent: () -> { CaptureRecentItem },
	open_overlay: (opts: (string | { mode: string? })?) -> JsonValue,
	close_overlay: () -> JsonValue,
	screenshot: (opts: ScreenshotOptions?) -> JsonValue,
	record_start: (opts: RecordingStartOptions?) -> JsonValue,
	record_stop: () -> JsonValue,
	record_toggle: (opts: {
		target: CaptureTarget?,
		include_cursor: boolean?,
		audio: CaptureAudioMode?,
		fps: number?,
	}?) -> JsonValue,
	open_path: (pathOrOpts: string | { path: string }) -> JsonValue,
	open_folder: (pathOrOpts: (string | { path: string? })?) -> JsonValue,
	on_event: (cb: TopicCallback?) -> (),
	on_change: (cb: TopicCallback?) -> (),
}

export type ShellModule = {
	on: (topic: string, cb: TopicCallback?) -> (),
	log: ShellLogModule,
	config: ShellConfigModule,
	theme: ShellThemeModule,
	ui: ShellUiModule,
	clipboard: ShellClipboardModule,
	ipc: ShellIpcModule,
	timer: ShellTimerModule,
	fs: ShellFsModule,
	process: ShellProcessModule,
	http: ShellHttpModule,
	socket: ShellSocketModule,
	tz: ShellTzModule,
	compositor: ShellCompositorModule,
	monitor: ShellMonitorModule,
	clock: ShellClockModule,
	launcher: ShellLauncherModule,
	notifications: ShellNotificationsModule,
	tray: ShellTrayModule,
	media: ShellMediaModule,
	network: ShellNetworkModule,
	power: ShellPowerModule,
	pipewire: ShellPipeWireModule,
	idle: ShellIdleModule,
	fcitx5: ShellFcitx5Module,
	bluetooth: ShellBluetoothModule,
	capture: ShellCaptureModule,
	polkit: ShellPolkitModule,
	portal: ShellPortalModule,
	lock: ShellLockModule,
}

declare ui: UiModule
declare shell: ShellModule
