--!strict
-- SPDX-License-Identifier: MIT

-- Strict Luau type definitions for `kylver-de` compositor layout plugins (stateless & stateful).

export type LayoutValue = boolean | number | string | { LayoutValue } | { [string]: LayoutValue }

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

export type Direction = "left" | "right" | "up" | "down"

export type GesturePhase = "begin" | "update" | "end" | "cancel"

export type TabPosition = "left" | "right" | "top" | "bottom"

export type TabEntryPose = {
	id: number,
	active: boolean,
	urgent: boolean?,
}

export type TabStripPose = {
	position: TabPosition,
	place_within_column: boolean?,
	tabs: { TabEntryPose },
}

export type WindowPose = {
	rect: Rect,
	scale: number?,
	scale_x: number?,
	scale_y: number?,
	anchor: Anchor?,
	rotation: number?,
	rotate_x: number?,
	rotate_y: number?,
	perspective: number?,
	z_index: number?,
	opacity: number?,
	decorations: DecorationStyle?,
	hidden: boolean?,
	hover_focusable: boolean?,
	tab_strip: TabStripPose?,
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
	app_id: string,
	title: string,
	floating: boolean,
	fullscreen: boolean,
	floating_rect: Rect?,
	min_width: number?,
	min_height: number?,
	max_width: number?,
	max_height: number?,
}

export type LayoutContext = {
	workspace: number,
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
	defaults: { [string]: LayoutValue },
}

export type ResizeEdges = {
	left: boolean,
	right: boolean,
	top: boolean,
	bottom: boolean,
}

export type MovedWindow = {
	id: number,
	app_id: string,
	title: string,
}

export type LayoutEvent =
	| { type: "window_added", id: number, app_id: string, title: string }
	| { type: "windows_moved_in", windows: { MovedWindow }, metadata: LayoutValue? }
	| { type: "window_removed", id: number }
	| { type: "window_focused", id: number?, prev_id: number? }
	| { type: "window_floating_changed", id: number, floating: boolean }
	| { type: "focus_direction", dir: Direction }
	| { type: "move_direction", dir: Direction }
	| { type: "resize_focused", dx: number, dy: number }
	| {
		type: "drag_begin",
		kind: "move" | "resize",
		window: number,
		x: number,
		y: number,
		edges: ResizeEdges?,
	}
	| { type: "drag_update", kind: "move" | "resize", window: number, x: number, y: number }
	| {
		type: "drag_end",
		kind: "move" | "resize",
		window: number,
		x: number,
		y: number,
		cancelled: boolean,
	}
	| {
		type: "gesture_swipe",
		phase: GesturePhase,
		fingers: number,
		dx: number,
		dy: number,
		vx: number,
		vy: number,
	}
	| {
		type: "scroll_axis",
		dx: number,
		dy: number,
		mod_key: boolean,
		shift: boolean,
		ctrl: boolean,
	}
	| { type: "workspace_activated" }
	| { type: "workspace_deactivated" }

export type WorkspaceTarget = number | "up" | "down"

export type LayoutEffects = {
	handled: boolean?,
	focus: number?,
	close: { number }?,
	toggle_floating: number?,
	set_fullscreen: { id: number, fullscreen: boolean }?,
	move_to_workspace: { windows: { number }, target: WorkspaceTarget, metadata: LayoutValue? }?,
	switch_workspace: WorkspaceTarget?,
	snap_springs: boolean?,
	drop_preview: Rect?,
}

export type OverviewWindow = {
	id: number,
	width: number,
	height: number,
	selected: boolean,
	hovered: boolean,
	floating: boolean,
	app_id: string,
	title: string,
}

export type OverviewContext = {
	workspace: number,
	output: {
		width: number,
		height: number,
	},
	top_inset: number,
	top_hud_inset: number,
	items: { OverviewWindow },
	camera_x: number,
	manual_pan: boolean,
	zoom: number,
	card_gap: number,
	label_height: number,
	label_gap: number,
	defaults: { [string]: LayoutValue },
}

export type OverviewResult = {
	poses: { [number]: WindowPose },
	camera_x: number?,
}

export type LayoutPlugin<S = any> = {
	init_workspace: ((ctx: LayoutContext) -> S)?,
	migrate_workspace: ((saved: any, ctx: LayoutContext) -> S)?,
	on_event: ((state: S, event: LayoutEvent, ctx: LayoutContext) -> (S, LayoutEffects?))?,
	on_command: ((
		state: S,
		command: string,
		args: { [string]: LayoutValue },
		ctx: LayoutContext
	) -> (S, LayoutEffects?))?,
	commands: { [string]: { description: string } }?,
	overview_order: ((state: S, ctx: LayoutContext) -> { number })?,
	compute_overview: ((state: S?, ctx: OverviewContext) -> OverviewResult?)?,
	compute: (ctx: LayoutContext, state: S?) -> { [number]: WindowPose },
}
