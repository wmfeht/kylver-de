--!strict
-- SPDX-License-Identifier: MIT


-- Bundled `kylver.scroll` stateful Niri-parity horizontal scrolling layout plugin.
-- Maintains per-workspace columns, per-column widths, vertical stacks, per-window heights,
-- tabbed columns, persistent camera & centering modes, interactive move/resize drags,
-- 3-finger horizontal swipe inertia, and hot-reload state migration.

type LayoutValue = boolean | number | string | { LayoutValue } | { [string]: LayoutValue }

type Rect = {
	x: number,
	y: number,
	width: number,
	height: number,
}

type Anchor = {
	x: number,
	y: number,
}

type DecorationStyle = "none" | "tiling_border" | "tab_strip" | "floating_titlebar"
type Direction = "left" | "right" | "up" | "down"
type GesturePhase = "begin" | "update" | "end" | "cancel"
type TabPosition = "left" | "right" | "top" | "bottom"
type ColumnDisplay = "tiled" | "tabbed"
type CenterMode = "never" | "on-overflow" | "always"
type WorkspaceTarget = number | "up" | "down"

type TabEntryPose = {
	id: number,
	active: boolean,
	urgent: boolean?,
}

type TabStripPose = {
	position: TabPosition,
	place_within_column: boolean?,
	tabs: { TabEntryPose },
}

type WindowPose = {
	rect: Rect,
	scale: number?,
	anchor: Anchor?,
	rotation: number?,
	z_index: number?,
	opacity: number?,
	decorations: DecorationStyle?,
	hidden: boolean?,
	hover_focusable: boolean?,
	tab_strip: TabStripPose?,
}

type LayoutWindow = {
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

type LayoutContext = {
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
	defaults: { [string]: any },
}

type ResizeEdges = {
	left: boolean,
	right: boolean,
	top: boolean,
	bottom: boolean,
}

type MovedWindow = {
	id: number,
	app_id: string,
	title: string,
}

type LayoutEvent =
	| { type: "window_added", id: number, app_id: string, title: string }
	| { type: "windows_moved_in", windows: { MovedWindow }, metadata: any }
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

type LayoutEffects = {
	handled: boolean?,
	focus: number?,
	close: { number }?,
	toggle_floating: number?,
	set_fullscreen: { id: number, fullscreen: boolean }?,
	move_to_workspace: { windows: { number }, target: WorkspaceTarget, metadata: any }?,
	switch_workspace: WorkspaceTarget?,
	snap_springs: boolean?,
	drop_preview: Rect?,
}

type ColumnWidth =
	| { kind: "proportion", value: number }
	| { kind: "fixed", px: number }
	| { kind: "auto" }

type WindowHeight =
	| { kind: "auto", weight: number }
	| { kind: "proportion", value: number }
	| { kind: "fixed", px: number }

type ScrollWindow = {
	id: number,
	height: WindowHeight,
	preset_height_idx: number?,
	maximized_to_edges: boolean,
}

type ScrollColumn = {
	windows: { ScrollWindow },
	width: ColumnWidth,
	preset_width_idx: number?,
	saved_width: ColumnWidth?,
	maximized: boolean,
	display: ColumnDisplay,
	active_window_idx: number,
}

type ColumnBoundary = {
	y: number,
	half_band: number,
	insert_idx: number,
}

type DragGeometry = {
	spans: { ColumnSpan },
	displays: { ColumnDisplay },
	boundaries: { { ColumnBoundary } },
	total_w: number,
}

type DropTarget = {
	kind: "new_col" | "stack_top" | "stack_bottom" | "stack_insert" | "tab",
	col_idx: number,
	insert_idx: number?,
}

type SavedWindowHeight = {
	id: number,
	height: WindowHeight,
	preset_height_idx: number?,
}

type VerticalResizePair = {
	upper_id: number,
	lower_id: number,
	upper_sign: number,
}

type VerticalPairStep = {
	start_upper: number,
	start_lower: number,
	target_upper: number,
}

type VerticalPairBounds = {
	min_upper: number,
	min_lower: number,
	max_upper_hint: number?,
	max_lower_hint: number?,
}

type VerticalPairRange = {
	hard_lo: number,
	hard_hi: number,
	lo_min: number,
	hi_min: number,
	pair_sum: number,
}

type ActiveDrag = {
	kind: "move" | "resize",
	window: number,
	start_x: number,
	start_y: number,
	start_col_w: number?,
	start_win_heights: { [number]: number }?,
	start_camera_x: number,
	start_manual_camera: boolean,
	horizontal_applied: boolean,
	vertical_applied: boolean,
	orig_col_width: ColumnWidth?,
	orig_col_maximized: boolean?,
	orig_col_saved_width: ColumnWidth?,
	orig_col_preset_width_idx: number?,
	orig_win_heights: { SavedWindowHeight }?,
	vertical_pair: VerticalResizePair?,
	resize_edges: ResizeEdges?,
	drop_target: DropTarget?,
	drag_geometry: DragGeometry?,
}

type ScrollWorkspaceState = {
	version: number,
	columns: { ScrollColumn },
	camera_x: number,
	prev_focused_col: number?,
	focused_col: number?,
	last_focused_id: number?,
	center_focused_column_override: CenterMode?,
	gesture_start_camera_x: number?,
	gesture_offset_x: number,
	manual_camera: boolean,
	active_drag: ActiveDrag?,
}

type ScrollConfig = {
	read default_column_width: ColumnWidth,
	read preset_column_widths: { ColumnWidth },
	read preset_window_heights: { WindowHeight },
	read default_column_display: ColumnDisplay,
	read center_focused_column: CenterMode,
	read always_center_single_column: boolean,
	read focus_follows_mouse_max_scroll: number,
	read strut_left: number,
	read strut_right: number,
	read strut_top: number,
	read strut_bottom: number,
	read tab_indicator_position: TabPosition,
	read tab_indicator_place_within_column: boolean,
	read tab_indicator_hide_when_single: boolean,
	read focus_window_or_workspace_edge: boolean,
}

type Viewport = {
	x0: number,
	y0: number,
	w: number,
	h: number,
	top_inset: number,
	outer: number,
	inner: number,
}

type ColumnSpan = {
	left: number,
	right: number,
	width: number,
}

local STATE_VERSION = 1
local MIN_COL_WIDTH_PX = 160
local MIN_WIN_HEIGHT_PX = 100
local DRAG_EDGE_SCROLL_ZONE_PX = 48
local DRAG_EDGE_SCROLL_STEP_PX = 24
local SWIPE_INERTIA_SEC = 0.14

local function is_finite(value: any): boolean
	return type(value) == "number"
		and value == value
		and value ~= math.huge
		and value ~= -math.huge
end

local function clamp(value: number, lo: number, hi: number): number
	if not is_finite(value) then
		return lo
	end
	if value < lo then
		return lo
	elseif value > hi then
		return hi
	end
	return value
end

local function round(value: number): number
	if not is_finite(value) then
		return 0
	end
	return math.floor(value + 0.5)
end

local function trim(s: string): string
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function copy_column_width(w: ColumnWidth): ColumnWidth
	if w.kind == "proportion" then
		return { kind = "proportion", value = w.value }
	elseif w.kind == "fixed" then
		return { kind = "fixed", px = w.px }
	end
	return { kind = "auto" }
end

local function copy_window_height(h: WindowHeight): WindowHeight
	if h.kind == "proportion" then
		return { kind = "proportion", value = h.value }
	elseif h.kind == "fixed" then
		return { kind = "fixed", px = h.px }
	end
	return { kind = "auto", weight = h.weight }
end

local function make_scroll_window(id: number): ScrollWindow
	return {
		id = id,
		height = { kind = "auto", weight = 1.0 },
		preset_height_idx = nil,
		maximized_to_edges = false,
	}
end

local function parse_column_width_token(raw: any): ColumnWidth?
	if is_finite(raw) then
		if raw > 0 and raw <= 1.0 then
			return { kind = "proportion", value = clamp(raw, 0.05, 1.0) }
		elseif raw > 1.0 then
			return { kind = "fixed", px = math.max(MIN_COL_WIDTH_PX, round(raw)) }
		end
		return nil
	end
	if type(raw) ~= "string" then
		return nil
	end
	local s = string.lower(trim(raw))
	if s == "" then
		return nil
	end
	if s == "auto" then
		return { kind = "auto" }
	end
	local pct = string.match(s, "^([%d%.]+)%%$")
	if pct then
		local n = tonumber(pct)
		if is_finite(n) and (n :: number) > 0 then
			return { kind = "proportion", value = clamp((n :: number) / 100.0, 0.05, 1.0) }
		end
		return nil
	end
	local px = string.match(s, "^([%d%.]+)px$")
	if px then
		local n = tonumber(px)
		if is_finite(n) and (n :: number) > 0 then
			return { kind = "fixed", px = math.max(MIN_COL_WIDTH_PX, round(n :: number)) }
		end
		return nil
	end
	local bare = tonumber(s)
	if is_finite(bare) and (bare :: number) > 0 then
		local num = bare :: number
		if num <= 1.0 then
			return { kind = "proportion", value = clamp(num, 0.05, 1.0) }
		else
			return { kind = "fixed", px = math.max(MIN_COL_WIDTH_PX, round(num)) }
		end
	end
	return nil
end

local function parse_window_height_token(raw: any): WindowHeight?
	if is_finite(raw) then
		if raw > 0 and raw <= 1.0 then
			return { kind = "proportion", value = clamp(raw, 0.05, 1.0) }
		elseif raw > 1.0 then
			return { kind = "fixed", px = math.max(MIN_WIN_HEIGHT_PX, round(raw)) }
		end
		return nil
	end
	if type(raw) ~= "string" then
		return nil
	end
	local s = string.lower(trim(raw))
	if s == "" then
		return nil
	end
	if s == "auto" then
		return { kind = "auto", weight = 1.0 }
	end
	local pct = string.match(s, "^([%d%.]+)%%$")
	if pct then
		local n = tonumber(pct)
		if is_finite(n) and (n :: number) > 0 then
			return { kind = "proportion", value = clamp((n :: number) / 100.0, 0.05, 1.0) }
		end
		return nil
	end
	local px = string.match(s, "^([%d%.]+)px$")
	if px then
		local n = tonumber(px)
		if is_finite(n) and (n :: number) > 0 then
			return { kind = "fixed", px = math.max(MIN_WIN_HEIGHT_PX, round(n :: number)) }
		end
		return nil
	end
	local bare = tonumber(s)
	if is_finite(bare) and (bare :: number) > 0 then
		local num = bare :: number
		if num <= 1.0 then
			return { kind = "proportion", value = clamp(num, 0.05, 1.0) }
		else
			return { kind = "fixed", px = math.max(MIN_WIN_HEIGHT_PX, round(num)) }
		end
	end
	return nil
end

local function parse_preset_column_widths(raw: any): { ColumnWidth }
	local out: { ColumnWidth } = {}
	if type(raw) == "string" then
		for token in string.gmatch(raw, "[^,]+") do
			local parsed = parse_column_width_token(token)
			if parsed ~= nil then
				table.insert(out, parsed)
			end
		end
	end
	if #out == 0 then
		return {
			{ kind = "proportion", value = 0.33333 },
			{ kind = "proportion", value = 0.5 },
			{ kind = "proportion", value = 0.66667 },
		}
	end
	return out
end

local function parse_preset_window_heights(raw: any): { WindowHeight }
	local out: { WindowHeight } = {}
	if type(raw) == "string" then
		for token in string.gmatch(raw, "[^,]+") do
			local parsed = parse_window_height_token(token)
			if parsed ~= nil then
				table.insert(out, parsed)
			end
		end
	end
	if #out == 0 then
		return {
			{ kind = "proportion", value = 0.33333 },
			{ kind = "proportion", value = 0.5 },
			{ kind = "proportion", value = 0.66667 },
		}
	end
	return out
end

local function parse_center_mode(raw: any): CenterMode?
	if raw == "never" or raw == "on-overflow" or raw == "always" then
		return raw
	end
	return nil
end

local function parse_tab_position(raw: any): TabPosition
	if raw == "left" or raw == "right" or raw == "top" or raw == "bottom" then
		return raw
	end
	return "left"
end

local function parse_column_display(raw: any): ColumnDisplay
	if raw == "tabbed" then
		return "tabbed"
	end
	return "tiled"
end

type CachedConfigEntry = {
	defaults_ref: { [string]: any },
	defaults_frozen: boolean,
	raw_default_column_width: any,
	raw_preset_column_widths: any,
	raw_preset_window_heights: any,
	raw_default_column_display: any,
	raw_center_focused_column: any,
	raw_always_center_single_column: any,
	raw_focus_follows_mouse_max_scroll: any,
	raw_strut_left: any,
	raw_strut_right: any,
	raw_strut_top: any,
	raw_strut_bottom: any,
	raw_tab_indicator_position: any,
	raw_tab_indicator_place_within_column: any,
	raw_tab_indicator_hide_when_single: any,
	raw_focus_window_or_workspace_edge: any,
	base: ScrollConfig,
	override_configs: { [CenterMode]: ScrollConfig },
}

local EMPTY_DEFAULTS: { [string]: any } = {}
table.freeze(EMPTY_DEFAULTS)
local cached_config_entry: CachedConfigEntry? = nil

local function defaults_match_cache(d: { [string]: any }, cached: CachedConfigEntry): boolean
	return d.default_column_width == cached.raw_default_column_width
		and d.preset_column_widths == cached.raw_preset_column_widths
		and d.preset_window_heights == cached.raw_preset_window_heights
		and d.default_column_display == cached.raw_default_column_display
		and d.center_focused_column == cached.raw_center_focused_column
		and d.always_center_single_column == cached.raw_always_center_single_column
		and d.focus_follows_mouse_max_scroll == cached.raw_focus_follows_mouse_max_scroll
		and d.strut_left == cached.raw_strut_left
		and d.strut_right == cached.raw_strut_right
		and d.strut_top == cached.raw_strut_top
		and d.strut_bottom == cached.raw_strut_bottom
		and d.tab_indicator_position == cached.raw_tab_indicator_position
		and d.tab_indicator_place_within_column == cached.raw_tab_indicator_place_within_column
		and d.tab_indicator_hide_when_single == cached.raw_tab_indicator_hide_when_single
		and d.focus_window_or_workspace_edge == cached.raw_focus_window_or_workspace_edge
end

local function parse_base_config(d: { [string]: any }): ScrollConfig
	local default_w: ColumnWidth = parse_column_width_token(d.default_column_width)
		or { kind = "proportion", value = 0.5 }

	local center_mode: CenterMode = parse_center_mode(d.center_focused_column) or "never"

	local always_center_single = true
	if type(d.always_center_single_column) == "boolean" then
		always_center_single = d.always_center_single_column
	end

	local max_scroll = 0.0
	if is_finite(d.focus_follows_mouse_max_scroll) then
		max_scroll = math.max(0.0, d.focus_follows_mouse_max_scroll)
	end

	local strut_left = if is_finite(d.strut_left) then math.max(0, round(d.strut_left)) else 0
	local strut_right = if is_finite(d.strut_right) then math.max(0, round(d.strut_right)) else 0
	local strut_top = if is_finite(d.strut_top) then math.max(0, round(d.strut_top)) else 0
	local strut_bottom = if is_finite(d.strut_bottom) then math.max(0, round(d.strut_bottom)) else 0

	local place_within = false
	if type(d.tab_indicator_place_within_column) == "boolean" then
		place_within = d.tab_indicator_place_within_column
	end

	local hide_single = true
	if type(d.tab_indicator_hide_when_single) == "boolean" then
		hide_single = d.tab_indicator_hide_when_single
	end

	local focus_edge = true
	if type(d.focus_window_or_workspace_edge) == "boolean" then
		focus_edge = d.focus_window_or_workspace_edge
	end

	local preset_widths: { ColumnWidth } = parse_preset_column_widths(d.preset_column_widths)
	table.freeze(preset_widths)
	local preset_heights: { WindowHeight } = parse_preset_window_heights(d.preset_window_heights)
	table.freeze(preset_heights)

	local base: ScrollConfig = {
		default_column_width = default_w,
		preset_column_widths = preset_widths,
		preset_window_heights = preset_heights,
		default_column_display = parse_column_display(d.default_column_display),
		center_focused_column = center_mode,
		always_center_single_column = always_center_single,
		focus_follows_mouse_max_scroll = max_scroll,
		strut_left = strut_left,
		strut_right = strut_right,
		strut_top = strut_top,
		strut_bottom = strut_bottom,
		tab_indicator_position = parse_tab_position(d.tab_indicator_position),
		tab_indicator_place_within_column = place_within,
		tab_indicator_hide_when_single = hide_single,
		focus_window_or_workspace_edge = focus_edge,
	}
	table.freeze(base)
	return base
end

local function with_center_mode(base: ScrollConfig, mode: CenterMode): ScrollConfig
	local copy: ScrollConfig = {
		default_column_width = base.default_column_width,
		preset_column_widths = base.preset_column_widths,
		preset_window_heights = base.preset_window_heights,
		default_column_display = base.default_column_display,
		center_focused_column = mode,
		always_center_single_column = base.always_center_single_column,
		focus_follows_mouse_max_scroll = base.focus_follows_mouse_max_scroll,
		strut_left = base.strut_left,
		strut_right = base.strut_right,
		strut_top = base.strut_top,
		strut_bottom = base.strut_bottom,
		tab_indicator_position = base.tab_indicator_position,
		tab_indicator_place_within_column = base.tab_indicator_place_within_column,
		tab_indicator_hide_when_single = base.tab_indicator_hide_when_single,
		focus_window_or_workspace_edge = base.focus_window_or_workspace_edge,
	}
	table.freeze(copy)
	return copy
end

local function get_cached_config_entry(d: { [string]: any }): CachedConfigEntry
	local cached = cached_config_entry
	if cached ~= nil then
		if d == cached.defaults_ref and cached.defaults_frozen then
			return cached
		end
		if defaults_match_cache(d, cached) then
			cached.defaults_ref = d
			cached.defaults_frozen = table.isfrozen(d)
			return cached
		end
	end

	local entry: CachedConfigEntry = {
		defaults_ref = d,
		defaults_frozen = table.isfrozen(d),
		raw_default_column_width = d.default_column_width,
		raw_preset_column_widths = d.preset_column_widths,
		raw_preset_window_heights = d.preset_window_heights,
		raw_default_column_display = d.default_column_display,
		raw_center_focused_column = d.center_focused_column,
		raw_always_center_single_column = d.always_center_single_column,
		raw_focus_follows_mouse_max_scroll = d.focus_follows_mouse_max_scroll,
		raw_strut_left = d.strut_left,
		raw_strut_right = d.strut_right,
		raw_strut_top = d.strut_top,
		raw_strut_bottom = d.strut_bottom,
		raw_tab_indicator_position = d.tab_indicator_position,
		raw_tab_indicator_place_within_column = d.tab_indicator_place_within_column,
		raw_tab_indicator_hide_when_single = d.tab_indicator_hide_when_single,
		raw_focus_window_or_workspace_edge = d.focus_window_or_workspace_edge,
		base = parse_base_config(d),
		override_configs = {},
	}
	cached_config_entry = entry
	return entry
end

local function read_config(ctx: LayoutContext, state: ScrollWorkspaceState?): ScrollConfig
	local d = ctx.defaults or EMPTY_DEFAULTS
	local entry = get_cached_config_entry(d)
	local base = entry.base

	if state ~= nil then
		local override = state.center_focused_column_override
		if override ~= nil and override ~= base.center_focused_column then
			local overridden = entry.override_configs[override]
			if overridden == nil then
				local created = with_center_mode(base, override)
				entry.override_configs[override] = created
				return created
			end
			return overridden
		end
	end

	return base
end

local function compute_viewport(ctx: LayoutContext, cfg: ScrollConfig): Viewport
	local top_inset = if is_finite(ctx.gaps.top_inset)
		then math.max(0, round(ctx.gaps.top_inset :: number))
		else 0
	local outer = if is_finite(ctx.gaps.outer) then math.max(0, round(ctx.gaps.outer)) else 0
	local inner = if is_finite(ctx.gaps.inner) then math.max(0, round(ctx.gaps.inner)) else 0
	local out_w = if is_finite(ctx.output.width) then math.max(1, round(ctx.output.width)) else 1
	local out_h = if is_finite(ctx.output.height) then math.max(1, round(ctx.output.height)) else 1
	local x0 = cfg.strut_left + outer
	local y0 = top_inset + cfg.strut_top + outer
	local w = math.max(1, out_w - cfg.strut_left - cfg.strut_right - outer * 2)
	local h = math.max(1, out_h - top_inset - cfg.strut_top - cfg.strut_bottom - outer * 2)
	return {
		x0 = x0,
		y0 = y0,
		w = w,
		h = h,
		top_inset = top_inset,
		outer = outer,
		inner = inner,
	}
end

local function build_window_map(ctx: LayoutContext): { [number]: LayoutWindow }
	local map: { [number]: LayoutWindow } = {}
	for i = 1, #ctx.windows do
		local w = ctx.windows[i]
		map[w.id] = w
	end
	return map
end

local function resolve_width_spec(
	spec: ColumnWidth,
	vp: Viewport,
	committed_w: number?
): number
	local min_w = math.min(MIN_COL_WIDTH_PX, vp.w)
	if spec.kind == "proportion" then
		local p = clamp(spec.value, 0.05, 1.0)
		local raw_w = math.floor((vp.w + vp.inner) * p - vp.inner + 1e-6)
		return clamp(raw_w, min_w, vp.w)
	elseif spec.kind == "fixed" then
		return clamp(round(spec.px), min_w, vp.w)
	else
		-- "auto": client-committed width fallback, else 0.5 proportion.
		if committed_w ~= nil and committed_w > 0 then
			return clamp(round(committed_w), min_w, vp.w)
		end
		local fallback_w = math.floor((vp.w + vp.inner) * 0.5 - vp.inner + 1e-6)
		return clamp(fallback_w, min_w, vp.w)
	end
end

local function column_width_bounds(
	col: ScrollColumn,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): (number, number)
	local base_min_w = math.min(MIN_COL_WIDTH_PX, vp.w)
	local hint_min_w = 0
	local hint_max_w: number? = nil
	for i = 1, #col.windows do
		local lw = win_map[col.windows[i].id]
		if lw ~= nil then
			local w_min = if type(lw.min_width) == "number" and lw.min_width > 0
				then round(lw.min_width)
				else 0
			local w_max = if type(lw.max_width) == "number" and lw.max_width > 0
				then round(lw.max_width)
				else 0
			if w_max > 0 and w_min > w_max then
				w_max = w_min
			end
			if w_min > hint_min_w then
				hint_min_w = w_min
			end
			if w_max > 0 then
				if hint_max_w == nil or w_max < (hint_max_w :: number) then
					hint_max_w = w_max
				end
			end
		end
	end

	local min_w = base_min_w
	if hint_min_w > 0 then
		if hint_max_w ~= nil and (hint_max_w :: number) < base_min_w then
			min_w = clamp(hint_min_w, 1, vp.w)
		else
			min_w = clamp(math.max(base_min_w, hint_min_w), 1, vp.w)
		end
	elseif hint_max_w ~= nil and (hint_max_w :: number) < base_min_w then
		min_w = clamp(hint_max_w :: number, 1, vp.w)
	end

	local max_w = vp.w
	if hint_max_w ~= nil then
		max_w = clamp(hint_max_w :: number, min_w, vp.w)
	end

	return min_w, max_w
end

local function resolve_column_width(
	col: ScrollColumn,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): number
	if col.maximized then
		return vp.w
	end
	local committed_w: number? = nil
	if #col.windows > 0 then
		local active_idx = clamp(col.active_window_idx, 1, #col.windows)
		local lw = win_map[col.windows[active_idx].id]
		if lw ~= nil and lw.committed ~= nil and lw.committed.width > 0 then
			committed_w = lw.committed.width
		end
	end
	local min_w, max_w = column_width_bounds(col, vp, win_map)
	return clamp(resolve_width_spec(col.width, vp, committed_w), min_w, max_w)
end

local function window_min_heights(
	col: ScrollColumn,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): ({ number }, number)
	local n = math.max(1, #col.windows)
	local total_inner = vp.inner * (n - 1)
	local avail_h = math.max(n, vp.h - total_inner)
	local base_min_h = math.min(MIN_WIN_HEIGHT_PX, math.max(1, math.floor(avail_h / n)))
	local raw_mins: { number } = {}
	local sum_min = 0
	for i = 1, #col.windows do
		local lw = win_map[col.windows[i].id]
		local hint_min = if lw ~= nil and type(lw.min_height) == "number" and lw.min_height > 0
			then round(lw.min_height)
			else 0
		local hint_max = if lw ~= nil and type(lw.max_height) == "number" and lw.max_height > 0
			then round(lw.max_height)
			else 0
		if hint_max > 0 and hint_min > hint_max then
			hint_max = hint_min
		end
		local mh = base_min_h
		if hint_min > 0 then
			if hint_max > 0 and hint_max < base_min_h then
				mh = math.max(1, hint_min)
			else
				mh = math.max(base_min_h, hint_min)
			end
		elseif hint_max > 0 and hint_max < base_min_h then
			mh = math.max(1, hint_max)
		end
		raw_mins[i] = mh
		sum_min += mh
	end
	if sum_min <= avail_h then
		return raw_mins, avail_h
	end
	local scaled: { number } = {}
	local used = 0
	for i = 1, #col.windows do
		if i == #col.windows then
			scaled[i] = math.max(1, avail_h - used)
		else
			local rem_after = #col.windows - i
			local max_i = math.max(1, avail_h - used - rem_after)
			local v = clamp(math.floor(raw_mins[i] * (avail_h / sum_min)), 1, max_i)
			scaled[i] = v
			used += v
		end
	end
	return scaled, avail_h
end

local function window_height_bounds_for_idx(
	col: ScrollColumn,
	win_idx: number,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): (number, number)
	local mins, avail_h = window_min_heights(col, vp, win_map)
	local min_h = mins[win_idx] or 1
	local other_min_sum = 0
	for i = 1, #mins do
		if i ~= win_idx then
			other_min_sum += mins[i]
		end
	end
	local max_h = math.max(min_h, avail_h - other_min_sum)
	local sw = col.windows[win_idx]
	local lw = if sw ~= nil then win_map[sw.id] else nil
	if lw ~= nil and type(lw.max_height) == "number" and lw.max_height > 0 then
		local hint_max = round(lw.max_height)
		max_h = clamp(hint_max, min_h, max_h)
	end
	return min_h, max_h
end

local function proportion_to_height_px(
	value: number,
	vp: Viewport,
	min_h: number,
	max_h: number?
): number
	local p = clamp(value, 0.05, 1.0)
	local raw = round((vp.h + vp.inner) * p - vp.inner)
	if max_h ~= nil then
		return clamp(raw, min_h, max_h)
	end
	return math.max(min_h, raw)
end

local function resolve_column_heights(
	col: ScrollColumn,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): { number }
	local n = #col.windows
	local heights: { number } = {}
	if n == 0 then
		return heights
	end
	if n == 1 then
		heights[1] = vp.h
		return heights
	end

	local mins, avail_h = window_min_heights(col, vp, win_map)

	local explicit_h: { [number]: number } = {}
	local explicit_indices: { number } = {}
	local explicit_sum = 0
	local explicit_min_sum = 0
	local auto_indices: { number } = {}
	local auto_weight_sum = 0.0
	local reserved_for_auto = 0

	for i = 1, n do
		local min_i = mins[i] or 1
		local h = col.windows[i].height
		if h.kind == "proportion" then
			local desired = proportion_to_height_px(h.value, vp, min_i, nil)
			explicit_h[i] = desired
			table.insert(explicit_indices, i)
			explicit_sum += desired
			explicit_min_sum += min_i
		elseif h.kind == "fixed" then
			local desired = math.max(min_i, round(h.px))
			explicit_h[i] = desired
			table.insert(explicit_indices, i)
			explicit_sum += desired
			explicit_min_sum += min_i
		else
			table.insert(auto_indices, i)
			auto_weight_sum += math.max(0.1, h.weight)
			reserved_for_auto += min_i
		end
	end

	local auto_count = #auto_indices
	local explicit_count = #explicit_indices
	if auto_count > 0 then
		if explicit_sum + reserved_for_auto <= avail_h then
			for i, val in pairs(explicit_h) do
				heights[i] = val
			end
			local rem = avail_h - explicit_sum
			local used = 0
			local rem_min = reserved_for_auto
			for k = 1, auto_count do
				local idx = auto_indices[k]
				local min_i = mins[idx] or 1
				rem_min -= min_i
				if k == auto_count then
					heights[idx] = math.max(min_i, rem - used)
				else
					local hw = col.windows[idx].height
					local w_val = if hw.kind == "auto" then math.max(0.1, hw.weight) else 1.0
					local max_share = math.max(min_i, rem - used - rem_min)
					local share = clamp(round(rem * (w_val / auto_weight_sum)), min_i, max_share)
					heights[idx] = share
					used += share
				end
			end
		else
			-- Scale explicit heights down cleanly while guaranteeing >= mins[i] for every window.
			local budget_explicit = math.max(explicit_min_sum, avail_h - reserved_for_auto)
			local scale = if explicit_sum > 0 then budget_explicit / explicit_sum else 1.0
			local used = 0
			local rem_exp_min = explicit_min_sum
			for k = 1, explicit_count do
				local idx = explicit_indices[k]
				local min_i = mins[idx] or 1
				rem_exp_min -= min_i
				if k == explicit_count then
					heights[idx] = math.max(min_i, budget_explicit - used)
					used += heights[idx]
				else
					local max_scaled = math.max(min_i, budget_explicit - used - rem_exp_min)
					local scaled = clamp(round((explicit_h[idx] or min_i) * scale), min_i, max_scaled)
					heights[idx] = scaled
					used += scaled
				end
			end
			local rem = math.max(reserved_for_auto, avail_h - used)
			local auto_used = 0
			local rem_auto_min = reserved_for_auto
			for k = 1, auto_count do
				local idx = auto_indices[k]
				local min_i = mins[idx] or 1
				rem_auto_min -= min_i
				if k == auto_count then
					heights[idx] = math.max(min_i, rem - auto_used)
				else
					local max_share = math.max(min_i, rem - auto_used - rem_auto_min)
					local share = clamp(round(rem / auto_count), min_i, max_share)
					heights[idx] = share
					auto_used += share
				end
			end
		end
	else
		-- Every window has an explicit height; normalize proportionally without starving any window.
		local scale = if explicit_sum > 0 then avail_h / explicit_sum else 1.0
		local used = 0
		local rem_min = explicit_min_sum
		for i = 1, n do
			local min_i = mins[i] or 1
			rem_min -= min_i
			if i == n then
				heights[i] = math.max(min_i, avail_h - used)
			else
				local max_val = math.max(min_i, avail_h - used - rem_min)
				local val = clamp(round((explicit_h[i] or min_i) * scale), min_i, max_val)
				heights[i] = val
				used += val
			end
		end
	end

	return heights
end

local function compute_column_spans(
	columns: { ScrollColumn },
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): ({ ColumnSpan }, number)
	local spans: { ColumnSpan } = {}
	local cursor = 0
	for i = 1, #columns do
		local w = resolve_column_width(columns[i], vp, win_map)
		local left = cursor
		local right = left + w
		spans[i] = { left = left, right = right, width = w }
		cursor = right + vp.inner
	end
	local total_w = if #spans > 0 then spans[#spans].right else 0
	return spans, total_w
end

local function find_window(state: ScrollWorkspaceState, id: number): (number?, number?)
	for c = 1, #state.columns do
		local wins = state.columns[c].windows
		for w = 1, #wins do
			if wins[w].id == id then
				return c, w
			end
		end
	end
	return nil, nil
end

local function make_new_column(id: number, cfg: ScrollConfig, width_override: ColumnWidth?): ScrollColumn
	local w = if width_override ~= nil
		then copy_column_width(width_override)
		else copy_column_width(cfg.default_column_width)
	return {
		windows = { make_scroll_window(id) },
		width = w,
		preset_width_idx = nil,
		saved_width = nil,
		maximized = false,
		display = cfg.default_column_display,
		active_window_idx = 1,
	}
end

local function get_ctx_focused_id(ctx: LayoutContext): number?
	if ctx.focused_id ~= nil then
		return ctx.focused_id
	end
	for i = 1, #ctx.windows do
		if ctx.windows[i].focused then
			return ctx.windows[i].id
		end
	end
	return nil
end

local function resolve_focused_location(
	state: ScrollWorkspaceState,
	ctx: LayoutContext
): (number?, number?)
	local fid = get_ctx_focused_id(ctx)
	if fid ~= nil then
		local c, w = find_window(state, fid)
		if c ~= nil and w ~= nil then
			return c, w
		end
	end
	if state.last_focused_id ~= nil then
		local c, w = find_window(state, state.last_focused_id)
		if c ~= nil and w ~= nil then
			return c, w
		end
	end
	if state.focused_col ~= nil and state.focused_col >= 1 and state.focused_col <= #state.columns then
		local col = state.columns[state.focused_col]
		if #col.windows > 0 then
			return state.focused_col, clamp(col.active_window_idx, 1, #col.windows)
		end
	end
	if #state.columns > 0 and #state.columns[1].windows > 0 then
		return 1, clamp(state.columns[1].active_window_idx, 1, #state.columns[1].windows)
	end
	return nil, nil
end

local function resolve_focused_tiled_location(
	state: ScrollWorkspaceState,
	ctx: LayoutContext
): (number?, number?)
	local fid = get_ctx_focused_id(ctx)
	if fid ~= nil then
		-- When a specific window is focused (e.g. a floating window), only target it
		-- if it actually lives in the tiled strip; never fall back to a background column.
		return find_window(state, fid)
	end
	return resolve_focused_location(state, ctx)
end

local function remove_window_from_column(
	col: ScrollColumn,
	removed_idx: number,
	was_focused: boolean
): ScrollWindow?
	local removed = table.remove(col.windows, removed_idx)
	if #col.windows == 0 then
		col.active_window_idx = 1
		return removed
	end
	if was_focused or col.active_window_idx == removed_idx then
		col.active_window_idx = math.min(removed_idx, #col.windows)
	elseif col.active_window_idx > removed_idx then
		col.active_window_idx -= 1
	end
	col.active_window_idx = clamp(col.active_window_idx, 1, #col.windows)
	return removed
end

local function reconcile_windows(
	state: ScrollWorkspaceState,
	ctx: LayoutContext,
	cfg: ScrollConfig,
	exclude_id: number?,
	exclude_set: { [number]: boolean }?
): { [number]: LayoutWindow }
	local win_map = build_window_map(ctx)
	local tracked: { [number]: boolean } = {}

	-- 1. Prune removed/unlisted/floating windows and empty columns.
	local c = 1
	while c <= #state.columns do
		local col = state.columns[c]
		local w = 1
		while w <= #col.windows do
			local wid = col.windows[w].id
			local lw = win_map[wid]
			if lw == nil or lw.floating or tracked[wid] then
				remove_window_from_column(col, w, false)
			else
				tracked[wid] = true
				w += 1
			end
		end
		if #col.windows == 0 then
			table.remove(state.columns, c)
		else
			col.active_window_idx = clamp(col.active_window_idx, 1, #col.windows)
			c += 1
		end
	end

	-- 2. Append any untracked tiled windows present in ctx.windows.
	for i = 1, #ctx.windows do
		local lw = ctx.windows[i]
		if
			not lw.floating
			and not tracked[lw.id]
			and lw.id ~= exclude_id
			and (exclude_set == nil or not exclude_set[lw.id])
		then
			table.insert(state.columns, make_new_column(lw.id, cfg, nil))
			tracked[lw.id] = true
		end
	end

	if state.focused_col ~= nil and (#state.columns == 0 or state.focused_col > #state.columns) then
		state.focused_col = if #state.columns > 0 then #state.columns else nil
	end
	if state.prev_focused_col ~= nil and (#state.columns == 0 or state.prev_focused_col > #state.columns) then
		state.prev_focused_col = nil
	end

	return win_map
end

local function apply_minimal_scroll(
	state: ScrollWorkspaceState,
	left: number,
	right: number,
	width: number,
	viewport_w: number,
	total_strip_w: number
)
	if width >= viewport_w then
		state.camera_x = left
		return
	end
	local max_scroll = math.max(0, total_strip_w - viewport_w)
	local cam = clamp(state.camera_x, 0, max_scroll)
	if left < cam then
		cam = left
	elseif right > cam + viewport_w then
		cam = right - viewport_w
	end
	state.camera_x = clamp(round(cam), 0, max_scroll)
end

local function update_camera_for_focus(
	state: ScrollWorkspaceState,
	focused_col_idx: number?,
	prev_col_idx: number?,
	vp: Viewport,
	cfg: ScrollConfig,
	spans: { ColumnSpan },
	total_strip_w: number
)
	local n = #spans
	if n == 0 or focused_col_idx == nil or focused_col_idx < 1 or focused_col_idx > n then
		state.camera_x = 0
		return
	end

	local span = spans[focused_col_idx]
	local col = state.columns[focused_col_idx]

	-- Single-column centering rule.
	if n == 1 then
		if cfg.always_center_single_column and not col.maximized and span.width < vp.w then
			state.camera_x = round(span.left + (span.width - vp.w) * 0.5)
		else
			state.camera_x = 0
		end
		return
	end

	local mode = cfg.center_focused_column
	if mode == "always" then
		if span.width >= vp.w then
			state.camera_x = span.left
		else
			state.camera_x = round(span.left + (span.width - vp.w) * 0.5)
		end
	elseif mode == "on-overflow" then
		if span.width >= vp.w then
			state.camera_x = span.left
		elseif prev_col_idx ~= nil and prev_col_idx >= 1 and prev_col_idx <= n and prev_col_idx ~= focused_col_idx then
			local prev_span = spans[prev_col_idx]
			local combined_left = math.min(prev_span.left, span.left)
			local combined_right = math.max(prev_span.right, span.right)
			if combined_right - combined_left <= vp.w then
				apply_minimal_scroll(state, span.left, span.right, span.width, vp.w, total_strip_w)
			else
				state.camera_x = round(span.left + (span.width - vp.w) * 0.5)
			end
		else
			if span.left >= state.camera_x and span.right <= state.camera_x + vp.w then
				-- Keep current camera if already fully visible.
			else
				state.camera_x = round(span.left + (span.width - vp.w) * 0.5)
			end
		end
	else
		-- "never" (Niri default): minimal scroll to bring focused column fully into view.
		apply_minimal_scroll(state, span.left, span.right, span.width, vp.w, total_strip_w)
	end
end

local function required_scroll_px(cam_x: number, left: number, right: number, viewport_w: number): number
	local width = right - left
	if width >= viewport_w then
		if left <= cam_x and right >= cam_x + viewport_w then
			return 0
		end
		return math.abs(left - cam_x)
	end
	if left >= cam_x and right <= cam_x + viewport_w then
		return 0
	elseif left < cam_x then
		return cam_x - left
	else
		return right - (cam_x + viewport_w)
	end
end

local function compute_column_boundaries(
	col: ScrollColumn,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): { ColumnBoundary }
	local out: { ColumnBoundary } = {}
	if col.display == "tabbed" or #col.windows < 2 then
		return out
	end
	local heights = resolve_column_heights(col, vp, win_map)
	local cur_y = vp.y0
	local gap_half = vp.inner * 0.5
	for j = 1, #col.windows - 1 do
		local h_above = heights[j] or vp.h
		local h_below = heights[j + 1] or vp.h
		local seam_y = cur_y + h_above + gap_half
		-- Scale hit band with adjacent windows so short or unequal stacks stay targetable.
		local half_band = math.max(gap_half + 8, math.min(h_above, h_below) * 0.25)
		table.insert(out, {
			y = seam_y,
			half_band = half_band,
			insert_idx = j + 1,
		})
		cur_y += h_above + vp.inner
	end
	return out
end

local function expected_boundary_count(col: ScrollColumn): number
	if col.display == "tabbed" or #col.windows < 2 then
		return 0
	end
	return #col.windows - 1
end

local function drag_geometry_matches_columns(geo: DragGeometry, columns: { ScrollColumn }): boolean
	if #geo.spans ~= #columns or #geo.displays ~= #columns or #geo.boundaries ~= #columns then
		return false
	end
	for i = 1, #columns do
		local col = columns[i]
		if geo.displays[i] ~= col.display then
			return false
		end
		if #geo.boundaries[i] ~= expected_boundary_count(col) then
			return false
		end
	end
	return true
end

local function snapshot_drag_geometry(
	columns: { ScrollColumn },
	spans: { ColumnSpan },
	total_w: number,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): DragGeometry
	local frozen_spans = table.create(#spans) :: { ColumnSpan }
	local frozen_displays = table.create(#columns) :: { ColumnDisplay }
	local frozen_boundaries = table.create(#columns) :: { { ColumnBoundary } }
	for i = 1, #spans do
		local s = spans[i]
		frozen_spans[i] = { left = s.left, right = s.right, width = s.width }
	end
	for i = 1, #columns do
		frozen_displays[i] = columns[i].display
		frozen_boundaries[i] = compute_column_boundaries(columns[i], vp, win_map)
	end
	return {
		spans = frozen_spans,
		displays = frozen_displays,
		boundaries = frozen_boundaries,
		total_w = total_w,
	}
end

local function find_stack_insert_boundary(boundaries: { ColumnBoundary }?, py: number): number?
	if boundaries == nil or #boundaries == 0 then
		return nil
	end
	local best_idx: number? = nil
	local best_dist = math.huge
	for k = 1, #boundaries do
		local b = boundaries[k]
		local dist = math.abs(py - b.y)
		if dist <= b.half_band and dist < best_dist then
			best_dist = dist
			best_idx = b.insert_idx
		end
	end
	return best_idx
end

local function clone_columns_for_preview(columns: { ScrollColumn }): { ScrollColumn }
	local out = table.create(#columns) :: { ScrollColumn }
	for i = 1, #columns do
		local src = columns[i]
		local wins = table.create(#src.windows) :: { ScrollWindow }
		for j = 1, #src.windows do
			wins[j] = src.windows[j]
		end
		out[i] = {
			windows = wins,
			width = src.width,
			preset_width_idx = src.preset_width_idx,
			saved_width = src.saved_width,
			maximized = src.maximized,
			display = src.display,
			active_window_idx = src.active_window_idx,
		}
	end
	return out
end

local function compute_drag_drop_target(
	state: ScrollWorkspaceState,
	vp: Viewport,
	geo: DragGeometry,
	px: number,
	py: number
): DropTarget
	local spans = geo.spans
	local col_displays = geo.displays
	local cam_x = state.camera_x + state.gesture_offset_x
	local sx = px - vp.x0 + cam_x
	local vy = clamp((py - vp.y0) / math.max(1, vp.h), 0.0, 1.0)
	local n = #spans

	if n == 0 then
		return { kind = "new_col", col_idx = 1 }
	end

	-- Left of first column.
	if sx < spans[1].left then
		return { kind = "new_col", col_idx = 1 }
	end

	for i = 1, n do
		local span = spans[i]
		local display = col_displays[i] or "tiled"

		if sx >= span.left and sx <= span.right then
			local rel_x = (sx - span.left) / math.max(1, span.width)
			if rel_x < 0.18 then
				return { kind = "new_col", col_idx = i }
			elseif rel_x > 0.82 then
				return { kind = "new_col", col_idx = i + 1 }
			end

			-- Check stacked interior seams before outer top/bottom bands so short top/bottom
			-- windows and 4+ window stacks keep their boundary slots reachable.
			local insert_idx = find_stack_insert_boundary(geo.boundaries[i], py)
			if insert_idx ~= nil then
				return { kind = "stack_insert", col_idx = i, insert_idx = insert_idx }
			elseif vy < 0.25 then
				return { kind = "stack_top", col_idx = i }
			elseif vy > 0.75 then
				return { kind = "stack_bottom", col_idx = i }
			elseif display == "tabbed" then
				return { kind = "tab", col_idx = i }
			else
				local insert_col = if rel_x < 0.5 then i else i + 1
				return { kind = "new_col", col_idx = insert_col }
			end
		end

		-- Gap between column i and i + 1.
		if i < n and sx > span.right and sx < spans[i + 1].left then
			return { kind = "new_col", col_idx = i + 1 }
		end
	end

	-- Right of last column.
	return { kind = "new_col", col_idx = n + 1 }
end

local function apply_move_drop(
	state: ScrollWorkspaceState,
	win_id: number,
	target: DropTarget,
	vp: Viewport,
	cfg: ScrollConfig,
	win_map: { [number]: LayoutWindow },
	is_preview: boolean
)
	local src_col_idx, src_win_idx = find_window(state, win_id)
	if src_col_idx == nil or src_win_idx == nil then
		return
	end

	local src_col = state.columns[src_col_idx]
	local target_idx = target.col_idx

	-- Dropping a single-window column back onto itself is a no-op.
	if #src_col.windows == 1 then
		if target.kind ~= "new_col" and target_idx == src_col_idx then
			return
		end
		if target.kind == "new_col" and (target_idx == src_col_idx or target_idx == src_col_idx + 1) then
			return
		end
	end

	-- Dropping a stacked window onto either of its own adjacent boundaries is a no-op.
	if target.kind == "stack_insert" and target_idx == src_col_idx then
		local raw_idx = target.insert_idx
		if raw_idx == nil or raw_idx == src_win_idx or raw_idx == src_win_idx + 1 then
			return
		end
	end

	local moved_win = remove_window_from_column(src_col, src_win_idx, false)
	if moved_win == nil then
		return
	end
	local src_width = copy_column_width(src_col.width)
	local removed_src_col = false
	if #src_col.windows == 0 then
		table.remove(state.columns, src_col_idx)
		removed_src_col = true
	end

	if removed_src_col and src_col_idx < target_idx then
		target_idx -= 1
	end

	local final_col_idx = 1
	if target.kind == "new_col" then
		local insert_at = clamp(target_idx, 1, #state.columns + 1)
		local new_col: ScrollColumn = {
			windows = { moved_win },
			width = src_width,
			preset_width_idx = nil,
			saved_width = nil,
			maximized = false,
			display = cfg.default_column_display,
			active_window_idx = 1,
		}
		table.insert(state.columns, insert_at, new_col)
		final_col_idx = insert_at
	else
		local dest_idx = clamp(target_idx, 1, math.max(1, #state.columns))
		if #state.columns == 0 then
			table.insert(state.columns, make_new_column(moved_win.id, cfg, src_width))
			final_col_idx = 1
		else
			local dest_col = state.columns[dest_idx]
			if target.kind == "stack_top" then
				table.insert(dest_col.windows, 1, moved_win)
				dest_col.active_window_idx = 1
			elseif target.kind == "stack_bottom" then
				table.insert(dest_col.windows, moved_win)
				dest_col.active_window_idx = #dest_col.windows
			elseif target.kind == "stack_insert" then
				local raw_idx = target.insert_idx or (#dest_col.windows + 1)
				if src_col_idx == target.col_idx and src_win_idx < raw_idx then
					raw_idx -= 1
				end
				local insert_at = clamp(raw_idx, 1, #dest_col.windows + 1)
				table.insert(dest_col.windows, insert_at, moved_win)
				dest_col.active_window_idx = insert_at
			else
				-- "tab"
				dest_col.display = "tabbed"
				local prev_active = clamp(dest_col.active_window_idx, 1, math.max(1, #dest_col.windows))
				table.insert(dest_col.windows, moved_win)
				-- During live preview, keep the hovered column's existing active tab visible
				-- (with the updated tab strip count) rather than hiding it under the cursor.
				dest_col.active_window_idx = if is_preview then prev_active else #dest_col.windows
			end
			final_col_idx = dest_idx
		end
	end

	if not is_preview then
		state.prev_focused_col = state.focused_col
		state.focused_col = final_col_idx
		state.last_focused_id = win_id
		state.manual_camera = false

		local spans, total_w = compute_column_spans(state.columns, vp, win_map)
		update_camera_for_focus(state, final_col_idx, state.prev_focused_col, vp, cfg, spans, total_w)
	end
end

local function commit_move_drop(
	state: ScrollWorkspaceState,
	win_id: number,
	target: DropTarget,
	vp: Viewport,
	cfg: ScrollConfig,
	win_map: { [number]: LayoutWindow }
)
	apply_move_drop(state, win_id, target, vp, cfg, win_map, false)
end

local function step_focus_direction(
	state: ScrollWorkspaceState,
	dir: Direction,
	ctx: LayoutContext,
	cfg: ScrollConfig
): LayoutEffects
	local fid = get_ctx_focused_id(ctx)
	local col_idx, win_idx = resolve_focused_tiled_location(state, ctx)
	if col_idx == nil or win_idx == nil then
		if fid ~= nil then
			return { handled = false }
		end
		if #state.columns == 0 and #ctx.windows == 0 then
			if (dir == "up" or dir == "down") and cfg.focus_window_or_workspace_edge then
				return { handled = true, switch_workspace = dir }
			end
			return { handled = true }
		end
		return { handled = false }
	end

	if dir == "left" then
		if col_idx > 1 then
			local target_col = state.columns[col_idx - 1]
			local tidx = clamp(target_col.active_window_idx, 1, #target_col.windows)
			return { handled = true, focus = target_col.windows[tidx].id }
		end
		return { handled = true }
	elseif dir == "right" then
		if col_idx < #state.columns then
			local target_col = state.columns[col_idx + 1]
			local tidx = clamp(target_col.active_window_idx, 1, #target_col.windows)
			return { handled = true, focus = target_col.windows[tidx].id }
		end
		return { handled = true }
	elseif dir == "up" then
		local col = state.columns[col_idx]
		if win_idx > 1 then
			col.active_window_idx = win_idx - 1
			return { handled = true, focus = col.windows[win_idx - 1].id }
		elseif cfg.focus_window_or_workspace_edge then
			return { handled = true, switch_workspace = "up" }
		end
		return { handled = true }
	else
		-- "down"
		local col = state.columns[col_idx]
		if win_idx < #col.windows then
			col.active_window_idx = win_idx + 1
			return { handled = true, focus = col.windows[win_idx + 1].id }
		elseif cfg.focus_window_or_workspace_edge then
			return { handled = true, switch_workspace = "down" }
		end
		return { handled = true }
	end
end

local function serialize_scroll_window(sw: ScrollWindow, reset_height: boolean): { [string]: any }
	return {
		id = sw.id,
		height = if reset_height then { kind = "auto", weight = 1.0 } else copy_window_height(sw.height),
		preset_height_idx = if reset_height then nil else sw.preset_height_idx,
		maximized_to_edges = sw.maximized_to_edges,
	}
end

local function serialize_column_metadata(col: ScrollColumn, focused_win_idx: number?): { [string]: any }
	local wins: { any } = {}
	for i = 1, #col.windows do
		table.insert(wins, serialize_scroll_window(col.windows[i], false))
	end
	local active_idx = if focused_win_idx ~= nil
		then clamp(focused_win_idx, 1, math.max(1, #col.windows))
		else clamp(col.active_window_idx, 1, math.max(1, #col.windows))
	return {
		kind = "scroll_column",
		version = STATE_VERSION,
		windows = wins,
		width = copy_column_width(col.width),
		preset_width_idx = col.preset_width_idx,
		saved_width = if col.saved_width ~= nil then copy_column_width(col.saved_width) else nil,
		maximized = col.maximized,
		display = col.display,
		active_window_idx = active_idx,
	}
end

local function serialize_edge_move_metadata(
	col: ScrollColumn,
	win_idx: number,
	cfg: ScrollConfig
): { [string]: any }
	if #col.windows == 1 then
		return serialize_column_metadata(col, 1)
	end
	local sw = col.windows[win_idx]
	local width: ColumnWidth
	local preset_idx: number? = nil
	if col.maximized then
		width = copy_column_width(
			if col.saved_width ~= nil then col.saved_width else cfg.default_column_width
		)
	else
		width = copy_column_width(col.width)
		preset_idx = col.preset_width_idx
	end
	return {
		kind = "scroll_column",
		version = STATE_VERSION,
		windows = { serialize_scroll_window(sw, true) },
		width = width,
		preset_width_idx = preset_idx,
		saved_width = nil,
		maximized = false,
		display = cfg.default_column_display,
		active_window_idx = 1,
	}
end

local function step_move_direction(
	state: ScrollWorkspaceState,
	dir: Direction,
	ctx: LayoutContext,
	vp: Viewport,
	cfg: ScrollConfig,
	win_map: { [number]: LayoutWindow }
): LayoutEffects
	local col_idx, win_idx = resolve_focused_tiled_location(state, ctx)
	if col_idx == nil or win_idx == nil then
		return { handled = false }
	end

	local col = state.columns[col_idx]
	local focused_id = col.windows[win_idx].id

	if dir == "left" then
		if col_idx > 1 then
			state.columns[col_idx], state.columns[col_idx - 1] =
				state.columns[col_idx - 1], state.columns[col_idx]
			local next_col = col_idx - 1
			state.prev_focused_col = col_idx
			state.focused_col = next_col
			state.manual_camera = false
			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			update_camera_for_focus(state, next_col, col_idx, vp, cfg, spans, total_w)
		end
		return { handled = true }
	elseif dir == "right" then
		if col_idx < #state.columns then
			state.columns[col_idx], state.columns[col_idx + 1] =
				state.columns[col_idx + 1], state.columns[col_idx]
			local next_col = col_idx + 1
			state.prev_focused_col = col_idx
			state.focused_col = next_col
			state.manual_camera = false
			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			update_camera_for_focus(state, next_col, col_idx, vp, cfg, spans, total_w)
		end
		return { handled = true }
	elseif dir == "up" then
		if win_idx > 1 then
			col.windows[win_idx], col.windows[win_idx - 1] =
				col.windows[win_idx - 1], col.windows[win_idx]
			col.active_window_idx = win_idx - 1
			return { handled = true }
		end
		if not cfg.focus_window_or_workspace_edge then
			return { handled = true }
		end
		return {
			handled = true,
			move_to_workspace = {
				windows = { focused_id },
				target = "up",
				metadata = serialize_edge_move_metadata(col, win_idx, cfg),
			},
			switch_workspace = "up",
			focus = focused_id,
		}
	else
		-- "down"
		if win_idx < #col.windows then
			col.windows[win_idx], col.windows[win_idx + 1] =
				col.windows[win_idx + 1], col.windows[win_idx]
			col.active_window_idx = win_idx + 1
			return { handled = true }
		end
		if not cfg.focus_window_or_workspace_edge then
			return { handled = true }
		end
		return {
			handled = true,
			move_to_workspace = {
				windows = { focused_id },
				target = "down",
				metadata = serialize_edge_move_metadata(col, win_idx, cfg),
			},
			switch_workspace = "down",
			focus = focused_id,
		}
	end
end

local function apply_column_width_spec(
	col: ScrollColumn,
	spec_raw: string,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): boolean
	local s = string.lower(trim(spec_raw))
	if s == "" then
		return false
	end

	local cur_w = resolve_column_width(col, vp, win_map)
	local min_w, max_w = column_width_bounds(col, vp, win_map)

	if s == "auto" then
		col.width = { kind = "auto" }
		col.maximized = false
		col.saved_width = nil
		col.preset_width_idx = nil
		return true
	end

	-- Relative percentage: "+10%" or "-10%"
	local sign_pct, val_pct = string.match(s, "^([%+%-])([%d%.]+)%%$")
	if sign_pct and val_pct then
		local delta = tonumber(val_pct)
		if is_finite(delta) then
			local dir = if sign_pct == "-" then -1.0 else 1.0
			local denom = math.max(1, vp.w + vp.inner)
			local cur_p = (cur_w + vp.inner) / denom
			local lo_p = clamp((min_w + vp.inner) / denom, 0.05, 1.0)
			local hi_p = clamp((max_w + vp.inner) / denom, lo_p, 1.0)
			local next_p = clamp(cur_p + dir * ((delta :: number) / 100.0), lo_p, hi_p)
			col.width = { kind = "proportion", value = next_p }
			col.maximized = false
			col.saved_width = nil
			col.preset_width_idx = nil
			return true
		end
	end

	-- Relative pixels: "+64px", "-64px", "+64", "-64" (explicitly reject "+64p" / "+64x").
	local sign_px, val_px = string.match(s, "^([%+%-])([%d%.]+)px$")
	if sign_px == nil then
		sign_px, val_px = string.match(s, "^([%+%-])([%d%.]+)$")
	end
	if sign_px and val_px then
		local delta = tonumber(val_px)
		if is_finite(delta) then
			local dir = if sign_px == "-" then -1.0 else 1.0
			local next_px = clamp(round(cur_w + dir * (delta :: number)), min_w, max_w)
			col.width = { kind = "fixed", px = next_px }
			col.maximized = false
			col.saved_width = nil
			col.preset_width_idx = nil
			return true
		end
	end

	-- Absolute width token: "50%", "1000px", "0.5", "800"
	local parsed = parse_column_width_token(s)
	if parsed ~= nil then
		if parsed.kind == "fixed" then
			col.width = { kind = "fixed", px = clamp(parsed.px, min_w, max_w) }
		else
			col.width = parsed
		end
		col.maximized = false
		col.saved_width = nil
		col.preset_width_idx = nil
		return true
	end

	return false
end

local function find_window_in_column(col: ScrollColumn, id: number): number?
	for i = 1, #col.windows do
		if col.windows[i].id == id then
			return i
		end
	end
	return nil
end

local function window_max_height_hint(
	win_id: number,
	win_map: { [number]: LayoutWindow }
): number?
	local lw = win_map[win_id]
	if lw ~= nil and type(lw.max_height) == "number" and lw.max_height > 0 then
		return round(lw.max_height)
	end
	return nil
end

local function resolve_vertical_resize_pair(
	col: ScrollColumn,
	win_idx: number,
	edges: ResizeEdges?
): VerticalResizePair?
	local n = #col.windows
	if n < 2 or col.display ~= "tiled" or edges == nil or edges.top == edges.bottom then
		return nil
	end
	if edges.top then
		if win_idx > 1 then
			return {
				upper_id = col.windows[win_idx - 1].id,
				lower_id = col.windows[win_idx].id,
				upper_sign = 1.0,
			}
		end
		return {
			upper_id = col.windows[1].id,
			lower_id = col.windows[2].id,
			upper_sign = -1.0,
		}
	end
	if win_idx < n then
		return {
			upper_id = col.windows[win_idx].id,
			lower_id = col.windows[win_idx + 1].id,
			upper_sign = 1.0,
		}
	end
	return {
		upper_id = col.windows[n - 1].id,
		lower_id = col.windows[n].id,
		upper_sign = -1.0,
	}
end

local function clamp_vertical_pair_feasible(
	step: VerticalPairStep,
	range: VerticalPairRange,
	bounds: VerticalPairBounds
): number
	local cur_c = clamp(step.start_upper, range.hard_lo, range.hard_hi)
	local tgt_c = clamp(step.target_upper, range.hard_lo, range.hard_hi)
	local eff_max_hi = range.hi_min
	if bounds.max_upper_hint ~= nil then
		local cap = if cur_c <= bounds.max_upper_hint then bounds.max_upper_hint else cur_c
		eff_max_hi = clamp(cap, range.hard_lo, range.hard_hi)
	end
	local eff_max_lo = range.lo_min
	if bounds.max_lower_hint ~= nil then
		local cur_lower = range.pair_sum - cur_c
		local floor = if cur_lower <= bounds.max_lower_hint then range.pair_sum - bounds.max_lower_hint else cur_c
		eff_max_lo = clamp(floor, range.hard_lo, range.hard_hi)
	end
	local combined_lo = math.max(range.lo_min, eff_max_lo)
	local combined_hi = math.min(range.hi_min, eff_max_hi)
	if combined_lo <= combined_hi then
		return clamp(tgt_c, combined_lo, combined_hi)
	end

	local base = clamp(tgt_c, range.lo_min, range.hi_min)
	local cur_in_min = clamp(cur_c, range.lo_min, range.hi_min)
	if base > cur_in_min and bounds.max_upper_hint ~= nil then
		local cap = clamp(bounds.max_upper_hint, range.lo_min, range.hi_min)
		return math.min(base, math.max(cur_in_min, cap))
	end
	if base < cur_in_min and bounds.max_lower_hint ~= nil then
		local floor = clamp(range.pair_sum - bounds.max_lower_hint, range.lo_min, range.hi_min)
		return math.max(base, math.min(cur_in_min, floor))
	end
	return base
end

local function clamp_vertical_pair_upper_height(
	step: VerticalPairStep,
	bounds: VerticalPairBounds
): (number, number)
	local pair_sum = step.start_upper + step.start_lower
	local hard_lo = math.min(1, pair_sum)
	local hard_hi = math.max(hard_lo, pair_sum - hard_lo)
	if hard_lo >= hard_hi then
		return hard_lo, pair_sum - hard_lo
	end
	local cur_c = clamp(step.start_upper, hard_lo, hard_hi)
	local tgt_c = clamp(step.target_upper, hard_lo, hard_hi)
	local lo_min = clamp(bounds.min_upper, hard_lo, hard_hi)
	local hi_min = clamp(pair_sum - bounds.min_lower, hard_lo, hard_hi)

	local new_upper: number
	if lo_min > hi_min then
		-- Impossible to satisfy both minimums; never push an already-undersized side lower.
		if cur_c < hi_min then
			new_upper = clamp(tgt_c, cur_c, hi_min)
		elseif cur_c > lo_min then
			new_upper = clamp(tgt_c, lo_min, cur_c)
		else
			new_upper = cur_c
		end
	else
		new_upper = clamp_vertical_pair_feasible(step, {
			hard_lo = hard_lo,
			hard_hi = hard_hi,
			lo_min = lo_min,
			hi_min = hi_min,
			pair_sum = pair_sum,
		}, bounds)
	end
	return new_upper, pair_sum - new_upper
end

local function sibling_heights_match(
	col: ScrollColumn,
	upper_idx: number,
	lower_idx: number,
	resolved: { number },
	start_heights: { [number]: number }
): boolean
	for i = 1, #col.windows do
		if i ~= upper_idx and i ~= lower_idx then
			local expected = start_heights[col.windows[i].id]
			if expected ~= nil and resolved[i] ~= expected then
				return false
			end
		end
	end
	return true
end

local function materialize_sibling_heights(
	col: ScrollColumn,
	upper_idx: number,
	lower_idx: number,
	start_heights: { [number]: number }
)
	for i = 1, #col.windows do
		if i ~= upper_idx and i ~= lower_idx then
			local expected = start_heights[col.windows[i].id]
			if expected ~= nil then
				col.windows[i].height = { kind = "fixed", px = expected }
				col.windows[i].preset_height_idx = nil
			end
		end
	end
end

local function apply_vertical_resize_drag(
	col: ScrollColumn,
	drag: ActiveDrag,
	dy: number,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
)
	local pair = drag.vertical_pair
	local start_heights = drag.start_win_heights
	if pair == nil or start_heights == nil or #col.windows < 2 or col.display ~= "tiled" then
		return
	end
	local upper_idx = find_window_in_column(col, pair.upper_id)
	local lower_idx = find_window_in_column(col, pair.lower_id)
	if upper_idx == nil or lower_idx == nil or upper_idx == lower_idx then
		return
	end
	local start_upper = start_heights[pair.upper_id]
	local start_lower = start_heights[pair.lower_id]
	if start_upper == nil or start_lower == nil then
		return
	end

	local mins, _ = window_min_heights(col, vp, win_map)
	local target_upper = round(start_upper + dy * pair.upper_sign)
	local new_upper, new_lower = clamp_vertical_pair_upper_height({
		start_upper = start_upper,
		start_lower = start_lower,
		target_upper = target_upper,
	}, {
		min_upper = mins[upper_idx] or 1,
		min_lower = mins[lower_idx] or 1,
		max_upper_hint = window_max_height_hint(pair.upper_id, win_map),
		max_lower_hint = window_max_height_hint(pair.lower_id, win_map),
	})

	col.windows[upper_idx].height = { kind = "fixed", px = new_upper }
	col.windows[upper_idx].preset_height_idx = nil
	col.windows[lower_idx].height = { kind = "fixed", px = new_lower }
	col.windows[lower_idx].preset_height_idx = nil

	-- Materialize sibling heights only if oversubscribed explicit heights or auto rounding
	-- would shift any non-participating window from its pre-drag height.
	local resolved = resolve_column_heights(col, vp, win_map)
	local exact = resolved[upper_idx] == new_upper
		and resolved[lower_idx] == new_lower
		and sibling_heights_match(col, upper_idx, lower_idx, resolved, start_heights)
	if not exact then
		materialize_sibling_heights(col, upper_idx, lower_idx, start_heights)
	end
end

local function rebalance_explicit_siblings_for_height(
	col: ScrollColumn,
	win_idx: number,
	cur_heights: { number },
	target_h: number,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
)
	local n = #col.windows
	if n < 2 then
		return
	end
	for i = 1, n do
		if i ~= win_idx and col.windows[i].height.kind == "auto" then
			return
		end
	end

	local mins, avail_h = window_min_heights(col, vp, win_map)
	local target_other_total = avail_h - target_h
	local cur_other_total = 0
	local other_min_sum = 0
	local last_other = 0
	for i = 1, n do
		if i ~= win_idx then
			cur_other_total += cur_heights[i] or (mins[i] or 1)
			other_min_sum += mins[i] or 1
			last_other = i
		end
	end
	if target_other_total < other_min_sum or last_other == 0 then
		return
	end

	local scale = if cur_other_total > 0 then target_other_total / cur_other_total else 1.0
	local used = 0
	local rem_min = other_min_sum
	local denom = math.max(1, vp.h + vp.inner)
	for i = 1, n do
		if i ~= win_idx then
			local min_i = mins[i] or 1
			rem_min -= min_i
			local cur_i = cur_heights[i] or min_i
			local next_i: number
			if i == last_other then
				next_i = math.max(min_i, target_other_total - used)
			else
				local max_i = math.max(min_i, target_other_total - used - rem_min)
				next_i = clamp(round(cur_i * scale), min_i, max_i)
			end
			local sibling = col.windows[i]
			if sibling.height.kind == "proportion" then
				local expected_px = proportion_to_height_px(sibling.height.value, vp, min_i, nil)
				if math.abs(expected_px - next_i) > 1 then
					sibling.height = {
						kind = "proportion",
						value = clamp((next_i + vp.inner) / denom, 0.05, 1.0),
					}
					sibling.preset_height_idx = nil
				end
			elseif sibling.height.kind == "fixed" and (next_i ~= cur_i or round(sibling.height.px) ~= next_i) then
				sibling.height = { kind = "fixed", px = next_i }
				sibling.preset_height_idx = nil
			end
			used += next_i
		end
	end
end

local function apply_window_height_spec(
	col: ScrollColumn,
	win_idx: number,
	heights: { number },
	spec_raw: string,
	vp: Viewport,
	win_map: { [number]: LayoutWindow }
): boolean
	local win = col.windows[win_idx]
	if win == nil then
		return false
	end
	local s = string.lower(trim(spec_raw))
	if s == "" then
		return false
	end

	local cur_h = heights[win_idx] or vp.h
	local min_h, max_h = window_height_bounds_for_idx(col, win_idx, vp, win_map)

	if s == "auto" then
		win.height = { kind = "auto", weight = 1.0 }
		win.preset_height_idx = nil
		return true
	end

	local sign_pct, val_pct = string.match(s, "^([%+%-])([%d%.]+)%%$")
	if sign_pct and val_pct then
		local delta = tonumber(val_pct)
		if is_finite(delta) then
			local dir = if sign_pct == "-" then -1.0 else 1.0
			local denom = math.max(1, vp.h + vp.inner)
			local cur_p = (cur_h + vp.inner) / denom
			local lo_p = clamp((min_h + vp.inner) / denom, 0.05, 1.0)
			local hi_p = clamp((max_h + vp.inner) / denom, lo_p, 1.0)
			local next_p = clamp(cur_p + dir * ((delta :: number) / 100.0), lo_p, hi_p)
			win.height = { kind = "proportion", value = next_p }
			win.preset_height_idx = nil
			local desired_px = proportion_to_height_px(next_p, vp, min_h, max_h)
			rebalance_explicit_siblings_for_height(col, win_idx, heights, desired_px, vp, win_map)
			return true
		end
	end

	local sign_px, val_px = string.match(s, "^([%+%-])([%d%.]+)px$")
	if sign_px == nil then
		sign_px, val_px = string.match(s, "^([%+%-])([%d%.]+)$")
	end
	if sign_px and val_px then
		local delta = tonumber(val_px)
		if is_finite(delta) then
			local dir = if sign_px == "-" then -1.0 else 1.0
			local next_px = clamp(round(cur_h + dir * (delta :: number)), min_h, max_h)
			win.height = { kind = "fixed", px = next_px }
			win.preset_height_idx = nil
			rebalance_explicit_siblings_for_height(col, win_idx, heights, next_px, vp, win_map)
			return true
		end
	end

	local parsed = parse_window_height_token(s)
	if parsed ~= nil then
		if parsed.kind == "fixed" then
			local next_px = clamp(parsed.px, min_h, max_h)
			win.height = { kind = "fixed", px = next_px }
			rebalance_explicit_siblings_for_height(col, win_idx, heights, next_px, vp, win_map)
		elseif parsed.kind == "proportion" then
			win.height = parsed
			local desired_px = proportion_to_height_px(parsed.value, vp, min_h, max_h)
			rebalance_explicit_siblings_for_height(col, win_idx, heights, desired_px, vp, win_map)
		else
			win.height = parsed
		end
		win.preset_height_idx = nil
		return true
	end

	return false
end

local function sanitize_column_width(raw: any, fallback: ColumnWidth): ColumnWidth
	if type(raw) ~= "table" then
		return copy_column_width(fallback)
	end
	if raw.kind == "proportion" and is_finite(raw.value) then
		return { kind = "proportion", value = clamp(raw.value, 0.05, 1.0) }
	elseif raw.kind == "fixed" and is_finite(raw.px) then
		return { kind = "fixed", px = math.max(MIN_COL_WIDTH_PX, round(raw.px)) }
	elseif raw.kind == "auto" then
		return { kind = "auto" }
	end
	return copy_column_width(fallback)
end

local function sanitize_window_height(raw: any): WindowHeight
	if type(raw) ~= "table" then
		return { kind = "auto", weight = 1.0 }
	end
	if raw.kind == "proportion" and is_finite(raw.value) then
		return { kind = "proportion", value = clamp(raw.value, 0.05, 1.0) }
	elseif raw.kind == "fixed" and is_finite(raw.px) then
		return { kind = "fixed", px = math.max(MIN_WIN_HEIGHT_PX, round(raw.px)) }
	elseif raw.kind == "auto" and is_finite(raw.weight) then
		return { kind = "auto", weight = math.max(0.1, raw.weight) }
	end
	return { kind = "auto", weight = 1.0 }
end

local function ordered_sequence_values(tbl: any): { any }
	local out: { any } = {}
	if type(tbl) ~= "table" then
		return out
	end
	local seq_len = #tbl
	if seq_len > 0 then
		for i = 1, seq_len do
			local v = tbl[i]
			if v ~= nil then
				table.insert(out, v)
			end
		end
		return out
	end
	type SequenceEntry = { idx: number, val: any }
	local entries: { SequenceEntry } = {}
	for k, v in pairs(tbl) do
		local n: number? = nil
		if type(k) == "number" then
			n = k
		elseif type(k) == "string" then
			n = tonumber(k)
		end
		if is_finite(n) then
			local num = n :: number
			if num >= 1 and math.floor(num) == num then
				table.insert(entries, { idx = num, val = v })
			end
		end
	end
	table.sort(entries, function(a: SequenceEntry, b: SequenceEntry): boolean
		return a.idx < b.idx
	end)
	for i = 1, #entries do
		table.insert(out, entries[i].val)
	end
	return out
end

local function deserialize_column_metadata(
	raw: any,
	valid_arriving_set: { [number]: boolean },
	valid_arriving_order: { number },
	cfg: ScrollConfig
): ScrollColumn?
	if type(raw) ~= "table" or raw.kind ~= "scroll_column" then
		return nil
	end

	local raw_wins = ordered_sequence_values(raw.windows)
	local orig_active_idx = if is_finite(raw.active_window_idx)
		then round(raw.active_window_idx)
		else 1
	local orig_active_id: number? = nil
	if orig_active_idx >= 1 and orig_active_idx <= #raw_wins then
		local active_rw = raw_wins[orig_active_idx]
		if type(active_rw) == "table" and is_finite(active_rw.id) then
			orig_active_id = round(active_rw.id)
		end
	end

	local wins: { ScrollWindow } = {}
	local seen: { [number]: boolean } = {}
	for i = 1, #raw_wins do
		local rw = raw_wins[i]
		if type(rw) == "table" and is_finite(rw.id) then
			local wid = round(rw.id)
			if valid_arriving_set[wid] and not seen[wid] then
				seen[wid] = true
				local preset_h_idx: number? = nil
				if is_finite(rw.preset_height_idx) then
					local phi = round(rw.preset_height_idx)
					if phi >= 1 and phi <= #cfg.preset_window_heights then
						preset_h_idx = phi
					end
				end
				table.insert(wins, {
					id = wid,
					height = sanitize_window_height(rw.height),
					preset_height_idx = preset_h_idx,
					maximized_to_edges = if type(rw.maximized_to_edges) == "boolean"
						then rw.maximized_to_edges
						else false,
				})
			end
		end
	end

	for i = 1, #valid_arriving_order do
		local wid = valid_arriving_order[i]
		if not seen[wid] then
			seen[wid] = true
			table.insert(wins, make_scroll_window(wid))
		end
	end

	if #wins == 0 then
		return nil
	end

	local active_idx: number? = nil
	if orig_active_id ~= nil then
		for i = 1, #wins do
			if wins[i].id == orig_active_id then
				active_idx = i
				break
			end
		end
	end
	if active_idx == nil then
		active_idx = clamp(orig_active_idx, 1, #wins)
	end

	local preset_w_idx: number? = nil
	if is_finite(raw.preset_width_idx) then
		local pwi = round(raw.preset_width_idx)
		if pwi >= 1 and pwi <= #cfg.preset_column_widths then
			preset_w_idx = pwi
		end
	end

	local saved_w: ColumnWidth? = nil
	if type(raw.saved_width) == "table" then
		saved_w = sanitize_column_width(raw.saved_width, cfg.default_column_width)
	end

	return {
		windows = wins,
		width = sanitize_column_width(raw.width, cfg.default_column_width),
		preset_width_idx = preset_w_idx,
		saved_width = saved_w,
		maximized = if type(raw.maximized) == "boolean" then raw.maximized else false,
		display = parse_column_display(raw.display),
		active_window_idx = active_idx :: number,
	}
end

local ScrollLayout = {}

ScrollLayout.commands = {
	switch_preset_column_width = { description = "Cycle focused column through preset widths" },
	set_column_width = { description = "Set focused column width (+10%, -10%, 50%, 1000px, +64px, auto)" },
	maximize_column = { description = "Toggle maximizing focused column to full viewport width" },
	expand_column_to_available_width = { description = "Expand focused column into remaining free viewport width" },
	toggle_maximize_window_to_edges = { description = "Toggle maximizing focused window edge-to-edge" },
	switch_preset_window_height = { description = "Cycle focused stacked window through preset heights" },
	reset_window_height = { description = "Reset focused window height to auto" },
	set_window_height = { description = "Set focused window height (+10%, -10%, 50%, 400px, auto)" },
	consume_or_expel_left = { description = "Consume window into left column or expel it to a new left column" },
	consume_or_expel_right = { description = "Consume window into right column or expel it to a new right column" },
	consume_window_into_column = { description = "Pull top window from right neighbor column into focused column" },
	expel_window_from_column = { description = "Expel focused window out into a new column to the right" },
	toggle_column_tabbed_display = { description = "Toggle focused column between tiled stack and tabbed display" },
	center_column = { description = "Center the focused column in the viewport" },
	center_visible_columns = { description = "Center all currently visible columns as a group" },
	focus_column_first = { description = "Focus the first column in the strip" },
	focus_column_last = { description = "Focus the last column in the strip" },
	focus_column_index = { description = "Focus the 1-based column index" },
	move_column_to_first = { description = "Move the focused column to the start of the strip" },
	move_column_to_last = { description = "Move the focused column to the end of the strip" },
	move_column_to_index = { description = "Move the focused column to a 1-based index" },
	move_column_to_workspace = { description = "Move all windows in the focused column to a target workspace" },
	set_center_focused_column = { description = "Set column centering mode (never, on-overflow, always)" },
}

function ScrollLayout.init_workspace(_ctx: LayoutContext): ScrollWorkspaceState
	return {
		version = STATE_VERSION,
		columns = {},
		camera_x = 0,
		prev_focused_col = nil,
		focused_col = nil,
		last_focused_id = nil,
		center_focused_column_override = nil,
		gesture_start_camera_x = nil,
		gesture_offset_x = 0,
		manual_camera = false,
		active_drag = nil,
	}
end

function ScrollLayout.migrate_workspace(saved: any, ctx: LayoutContext): ScrollWorkspaceState
	local state = ScrollLayout.init_workspace(ctx)
	if type(saved) ~= "table" then
		return state
	end

	local cfg = read_config(ctx, nil)

	if is_finite(saved.camera_x) then
		state.camera_x = saved.camera_x
	end
	if is_finite(saved.prev_focused_col) then
		state.prev_focused_col = round(saved.prev_focused_col)
	end
	if is_finite(saved.focused_col) then
		state.focused_col = round(saved.focused_col)
	end
	if is_finite(saved.last_focused_id) then
		state.last_focused_id = round(saved.last_focused_id)
	end
	if type(saved.center_focused_column_override) == "string" then
		state.center_focused_column_override = parse_center_mode(saved.center_focused_column_override)
	end
	if type(saved.manual_camera) == "boolean" then
		state.manual_camera = saved.manual_camera
	end

	local raw_cols = ordered_sequence_values(saved.columns)
	for i = 1, #raw_cols do
		local raw_col = raw_cols[i]
		if type(raw_col) == "table" and type(raw_col.windows) == "table" then
			local wins: { ScrollWindow } = {}
			local raw_wins = ordered_sequence_values(raw_col.windows)
			for j = 1, #raw_wins do
				local rw = raw_wins[j]
				if type(rw) == "table" and is_finite(rw.id) then
					table.insert(wins, {
						id = round(rw.id),
						height = sanitize_window_height(rw.height),
						preset_height_idx = if is_finite(rw.preset_height_idx)
							then round(rw.preset_height_idx)
							else nil,
						maximized_to_edges = if type(rw.maximized_to_edges) == "boolean"
							then rw.maximized_to_edges
							else false,
					})
				end
			end

			if #wins > 0 then
				local saved_w: ColumnWidth? = nil
				if type(raw_col.saved_width) == "table" then
					saved_w = sanitize_column_width(raw_col.saved_width, cfg.default_column_width)
				end
				local active_idx = if is_finite(raw_col.active_window_idx)
					then clamp(round(raw_col.active_window_idx), 1, #wins)
					else 1
				table.insert(state.columns, {
					windows = wins,
					width = sanitize_column_width(raw_col.width, cfg.default_column_width),
					preset_width_idx = if is_finite(raw_col.preset_width_idx)
						then round(raw_col.preset_width_idx)
						else nil,
					saved_width = saved_w,
					maximized = if type(raw_col.maximized) == "boolean" then raw_col.maximized else false,
					display = parse_column_display(raw_col.display),
					active_window_idx = active_idx,
				})
			end
		end
	end

	if state.focused_col ~= nil and (#state.columns == 0 or state.focused_col < 1 or state.focused_col > #state.columns) then
		state.focused_col = if #state.columns > 0 then clamp(state.focused_col, 1, #state.columns) else nil
	end
	if state.prev_focused_col ~= nil and (#state.columns == 0 or state.prev_focused_col < 1 or state.prev_focused_col > #state.columns) then
		state.prev_focused_col = nil
	end

	return state
end

function ScrollLayout.on_event(
	state: ScrollWorkspaceState,
	event: LayoutEvent,
	ctx: LayoutContext
): (ScrollWorkspaceState, LayoutEffects?)
	local cfg = read_config(ctx, state)
	local vp = compute_viewport(ctx, cfg)

	if event.type == "window_added" then
		local win_map = reconcile_windows(state, ctx, cfg, event.id)
		local added_win = win_map[event.id]
		if added_win ~= nil and added_win.floating then
			return state, { handled = true }
		end
		local existing_c, _ = find_window(state, event.id)
		if existing_c ~= nil then
			return state, { handled = true }
		end

		-- Determine currently focused column prior to inserting the new column right of it.
		local prev_col: number? = nil
		if state.last_focused_id ~= nil and state.last_focused_id ~= event.id then
			local c, _ = find_window(state, state.last_focused_id)
			prev_col = c
		end
		if prev_col == nil and ctx.focused_id ~= nil and ctx.focused_id ~= event.id then
			local c, _ = find_window(state, ctx.focused_id)
			prev_col = c
		end
		if prev_col == nil and state.focused_col ~= nil and state.focused_col >= 1 and state.focused_col <= #state.columns then
			prev_col = state.focused_col
		end
		if prev_col == nil and #state.columns > 0 then
			prev_col = #state.columns
		end

		local insert_idx = if prev_col ~= nil then prev_col + 1 else 1
		local new_col = make_new_column(event.id, cfg, nil)
		table.insert(state.columns, insert_idx, new_col)
		if state.active_drag ~= nil then
			state.active_drag.drag_geometry = nil
		end

		state.prev_focused_col = prev_col
		state.focused_col = insert_idx
		state.last_focused_id = event.id
		state.manual_camera = false

		local spans, total_w = compute_column_spans(state.columns, vp, win_map)
		update_camera_for_focus(state, insert_idx, prev_col, vp, cfg, spans, total_w)
		return state, { handled = true }

	elseif event.type == "windows_moved_in" then
		if type(event.metadata) ~= "table" or event.metadata.kind ~= "scroll_column" then
			return state, { handled = false }
		end

		local arriving_set: { [number]: boolean } = {}
		local arriving_ids: { number } = {}
		local raw_event_wins = ordered_sequence_values(event.windows)
		for i = 1, #raw_event_wins do
			local ew = raw_event_wins[i]
			if type(ew) == "table" and is_finite(ew.id) then
				local wid = round(ew.id)
				if not arriving_set[wid] then
					arriving_set[wid] = true
					table.insert(arriving_ids, wid)
				end
			end
		end

		local win_map = reconcile_windows(state, ctx, cfg, nil, arriving_set)

		local valid_arriving_set: { [number]: boolean } = {}
		local valid_arriving_order: { number } = {}
		for i = 1, #arriving_ids do
			local wid = arriving_ids[i]
			local lw = win_map[wid]
			local existing_c, _ = find_window(state, wid)
			if lw ~= nil and not lw.floating and existing_c == nil then
				valid_arriving_set[wid] = true
				table.insert(valid_arriving_order, wid)
			end
		end

		if #valid_arriving_order == 0 then
			return state, { handled = true }
		end

		local new_col = deserialize_column_metadata(
			event.metadata,
			valid_arriving_set,
			valid_arriving_order,
			cfg
		)
		if new_col == nil then
			return state, { handled = false }
		end

		-- Determine currently focused column prior to inserting the moved column right of it.
		local prev_col: number? = nil
		if state.last_focused_id ~= nil and not valid_arriving_set[state.last_focused_id] then
			local c, _ = find_window(state, state.last_focused_id)
			prev_col = c
		end
		if prev_col == nil and ctx.focused_id ~= nil and not valid_arriving_set[ctx.focused_id] then
			local c, _ = find_window(state, ctx.focused_id)
			prev_col = c
		end
		if prev_col == nil and state.focused_col ~= nil and state.focused_col >= 1 and state.focused_col <= #state.columns then
			prev_col = state.focused_col
		end
		if prev_col == nil and #state.columns > 0 then
			prev_col = #state.columns
		end

		local insert_idx = if prev_col ~= nil then prev_col + 1 else 1
		table.insert(state.columns, insert_idx, new_col)
		if state.active_drag ~= nil then
			state.active_drag.drag_geometry = nil
		end

		local active_win_id = new_col.windows[new_col.active_window_idx].id
		state.prev_focused_col = prev_col
		state.focused_col = insert_idx
		state.last_focused_id = active_win_id
		state.manual_camera = false

		local spans, total_w = compute_column_spans(state.columns, vp, win_map)
		update_camera_for_focus(state, insert_idx, prev_col, vp, cfg, spans, total_w)
		return state, { handled = true, focus = active_win_id }

	elseif event.type == "window_removed" then
		if state.active_drag ~= nil then
			if state.active_drag.window == event.id then
				state.active_drag = nil
			else
				state.active_drag.drag_geometry = nil
			end
		end
		local col_idx, win_idx = find_window(state, event.id)
		if col_idx == nil or win_idx == nil then
			reconcile_windows(state, ctx, cfg, nil)
			return state, nil
		end

		local was_focused = (state.last_focused_id == event.id)
			or (ctx.focused_id == event.id)
			or (ctx.focused_id == nil and state.focused_col == col_idx)

		local col = state.columns[col_idx]
		remove_window_from_column(col, win_idx, was_focused)

		local next_focus: number? = nil
		local next_col_idx: number? = nil

		if #col.windows > 0 then
			next_focus = col.windows[col.active_window_idx].id
			next_col_idx = col_idx
		else
			table.remove(state.columns, col_idx)
			if #state.columns > 0 then
				-- Prefer right neighbor (now at col_idx), else left neighbor.
				local neighbor_idx = math.min(col_idx, #state.columns)
				local neighbor = state.columns[neighbor_idx]
				neighbor.active_window_idx = clamp(neighbor.active_window_idx, 1, #neighbor.windows)
				next_focus = neighbor.windows[neighbor.active_window_idx].id
				next_col_idx = neighbor_idx
			end
		end

		local win_map = build_window_map(ctx)
		if was_focused then
			state.prev_focused_col = nil
			state.focused_col = next_col_idx
			state.last_focused_id = next_focus
			state.manual_camera = false
			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			update_camera_for_focus(state, next_col_idx, nil, vp, cfg, spans, total_w)
			if next_focus ~= nil then
				return state, { handled = true, focus = next_focus }
			end
		else
			-- Keep focus on whatever window is still focused, just update column index & camera.
			local cur_c, _ = resolve_focused_location(state, ctx)
			state.focused_col = cur_c
			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			if not state.manual_camera then
				update_camera_for_focus(state, cur_c, nil, vp, cfg, spans, total_w)
			end
		end
		return state, { handled = true }

	elseif event.type == "window_focused" then
		local win_map = reconcile_windows(state, ctx, cfg, nil)
		if event.id == nil then
			state.last_focused_id = nil
			return state, nil
		end

		local col_idx, win_idx = find_window(state, event.id)
		if col_idx == nil or win_idx == nil then
			return state, nil
		end

		local prev_col: number? = nil
		if event.prev_id ~= nil and event.prev_id ~= event.id then
			local pc, _ = find_window(state, event.prev_id)
			prev_col = pc
		end
		if prev_col == nil then
			if state.focused_col ~= nil and state.focused_col ~= col_idx then
				prev_col = state.focused_col
			else
				prev_col = state.prev_focused_col
			end
		end

		state.columns[col_idx].active_window_idx = win_idx
		state.prev_focused_col = prev_col
		state.focused_col = col_idx
		state.last_focused_id = event.id
		state.manual_camera = false

		local spans, total_w = compute_column_spans(state.columns, vp, win_map)
		update_camera_for_focus(state, col_idx, prev_col, vp, cfg, spans, total_w)
		return state, { handled = true }

	elseif event.type == "window_floating_changed" then
		if state.active_drag ~= nil and state.active_drag.window == event.id then
			state.active_drag = nil
		end
		local win_map = build_window_map(ctx)
		if event.floating then
			local col_idx, win_idx = find_window(state, event.id)
			if col_idx ~= nil and win_idx ~= nil then
				local col = state.columns[col_idx]
				local was_focused = (state.last_focused_id == event.id)
				remove_window_from_column(col, win_idx, was_focused)
				if #col.windows == 0 then
					table.remove(state.columns, col_idx)
				end
				if state.active_drag ~= nil then
					state.active_drag.drag_geometry = nil
				end
				local cur_c, _ = resolve_focused_location(state, ctx)
				state.focused_col = cur_c
				local spans, total_w = compute_column_spans(state.columns, vp, win_map)
				update_camera_for_focus(state, cur_c, nil, vp, cfg, spans, total_w)
			end
			return state, { handled = true }
		else
			local existing_c, _ = find_window(state, event.id)
			if existing_c == nil then
				local prev_col = state.focused_col
				if prev_col ~= nil and (prev_col < 1 or prev_col > #state.columns) then
					prev_col = if #state.columns > 0 then #state.columns else nil
				end
				local insert_idx = if prev_col ~= nil then prev_col + 1 else 1
				table.insert(state.columns, insert_idx, make_new_column(event.id, cfg, nil))
				if state.active_drag ~= nil then
					state.active_drag.drag_geometry = nil
				end
				state.prev_focused_col = prev_col
				state.focused_col = insert_idx
				state.last_focused_id = event.id
				state.manual_camera = false
				local spans, total_w = compute_column_spans(state.columns, vp, win_map)
				update_camera_for_focus(state, insert_idx, prev_col, vp, cfg, spans, total_w)
			end
			return state, { handled = true }
		end

	elseif event.type == "focus_direction" then
		reconcile_windows(state, ctx, cfg, nil)
		return state, step_focus_direction(state, event.dir, ctx, cfg)

	elseif event.type == "move_direction" then
		local win_map = reconcile_windows(state, ctx, cfg, nil)
		return state, step_move_direction(state, event.dir, ctx, vp, cfg, win_map)

	elseif event.type == "resize_focused" then
		if not is_finite(event.dx) or not is_finite(event.dy) then
			return state, { handled = false }
		end
		local win_map = reconcile_windows(state, ctx, cfg, nil)
		local col_idx, win_idx = resolve_focused_tiled_location(state, ctx)
		if col_idx == nil or win_idx == nil then
			return state, { handled = false }
		end

		local col = state.columns[col_idx]
		if event.dx ~= 0 then
			local cur_w = resolve_column_width(col, vp, win_map)
			local min_w, max_w = column_width_bounds(col, vp, win_map)
			local next_w = clamp(round(cur_w + event.dx), min_w, max_w)
			if next_w ~= cur_w then
				col.width = { kind = "fixed", px = next_w }
				col.maximized = false
				col.saved_width = nil
				col.preset_width_idx = nil
			end
		end

		if event.dy ~= 0 and #col.windows > 1 then
			local heights = resolve_column_heights(col, vp, win_map)
			local cur_h = heights[win_idx] or vp.h
			local min_h, max_h = window_height_bounds_for_idx(col, win_idx, vp, win_map)
			local next_h = clamp(round(cur_h + event.dy), min_h, max_h)
			if next_h ~= cur_h then
				col.windows[win_idx].height = { kind = "fixed", px = next_h }
				col.windows[win_idx].preset_height_idx = nil
				rebalance_explicit_siblings_for_height(col, win_idx, heights, next_h, vp, win_map)
			end
		end

		state.manual_camera = false
		local spans, total_w = compute_column_spans(state.columns, vp, win_map)
		update_camera_for_focus(state, col_idx, state.prev_focused_col, vp, cfg, spans, total_w)
		return state, { handled = true }

	elseif event.type == "drag_begin" then
		if not is_finite(event.x) or not is_finite(event.y) then
			return state, { handled = false }
		end
		local win_map = reconcile_windows(state, ctx, cfg, nil)
		local col_idx, win_idx = find_window(state, event.window)
		if col_idx == nil or win_idx == nil then
			return state, { handled = false }
		end

		local col = state.columns[col_idx]
		local spans, total_w = compute_column_spans(state.columns, vp, win_map)
		if event.kind == "move" then
			local geo = snapshot_drag_geometry(state.columns, spans, total_w, vp, win_map)
			local target = compute_drag_drop_target(state, vp, geo, event.x, event.y)
			state.active_drag = {
				kind = "move",
				window = event.window,
				start_x = event.x,
				start_y = event.y,
				start_col_w = spans[col_idx].width,
				start_win_heights = nil,
				start_camera_x = state.camera_x,
				start_manual_camera = state.manual_camera,
				horizontal_applied = false,
				vertical_applied = false,
				orig_col_width = nil,
				orig_col_maximized = nil,
				orig_col_saved_width = nil,
				orig_col_preset_width_idx = nil,
				orig_win_heights = nil,
				vertical_pair = nil,
				resize_edges = nil,
				drop_target = target,
				drag_geometry = geo,
			}
			return state, { handled = true }
		else
			local heights = resolve_column_heights(col, vp, win_map)
			local start_win_heights: { [number]: number } = {}
			local orig_win_heights = table.create(#col.windows) :: { SavedWindowHeight }
			for i = 1, #col.windows do
				local win_entry = col.windows[i]
				start_win_heights[win_entry.id] = heights[i] or vp.h
				orig_win_heights[i] = {
					id = win_entry.id,
					height = copy_window_height(win_entry.height),
					preset_height_idx = win_entry.preset_height_idx,
				}
			end
			state.active_drag = {
				kind = "resize",
				window = event.window,
				start_x = event.x,
				start_y = event.y,
				start_col_w = spans[col_idx].width,
				start_win_heights = start_win_heights,
				start_camera_x = state.camera_x,
				start_manual_camera = state.manual_camera,
				horizontal_applied = false,
				vertical_applied = false,
				orig_col_width = copy_column_width(col.width),
				orig_col_maximized = col.maximized,
				orig_col_saved_width = if col.saved_width ~= nil
					then copy_column_width(col.saved_width)
					else nil,
				orig_col_preset_width_idx = col.preset_width_idx,
				orig_win_heights = orig_win_heights,
				vertical_pair = resolve_vertical_resize_pair(col, win_idx, event.edges),
				resize_edges = event.edges,
				drop_target = nil,
				drag_geometry = nil,
			}
			return state, { handled = true, snap_springs = true }
		end

	elseif event.type == "drag_update" then
		if not is_finite(event.x) or not is_finite(event.y) then
			return state, { handled = false }
		end
		local win_map = reconcile_windows(state, ctx, cfg, nil)
		local drag = state.active_drag
		if drag == nil or drag.kind ~= event.kind or drag.window ~= event.window then
			return state, { handled = false }
		end

		if event.kind == "move" then
			-- When the pointer leaves this output (e.g. cross-output drag), clear the local
			-- drop target so surrounding columns revert cleanly without auto-scrolling.
			if event.x < 0 or event.x > ctx.output.width or event.y < 0 or event.y > ctx.output.height then
				drag.drop_target = nil
				return state, { handled = true }
			end

			local geo_opt = drag.drag_geometry
			local geo: DragGeometry
			if geo_opt == nil or not drag_geometry_matches_columns(geo_opt, state.columns) then
				local live_spans, live_total_w = compute_column_spans(state.columns, vp, win_map)
				geo = snapshot_drag_geometry(state.columns, live_spans, live_total_w, vp, win_map)
				drag.drag_geometry = geo
			else
				geo = geo_opt
			end

			-- Auto-scroll when dragging near left/right output edges.
			if event.x < DRAG_EDGE_SCROLL_ZONE_PX then
				state.camera_x = math.max(-round(vp.w * 0.5), state.camera_x - DRAG_EDGE_SCROLL_STEP_PX)
				state.manual_camera = true
			elseif event.x > ctx.output.width - DRAG_EDGE_SCROLL_ZONE_PX then
				local hi = math.max(0, geo.total_w - round(vp.w * 0.5))
				state.camera_x = math.min(hi, state.camera_x + DRAG_EDGE_SCROLL_STEP_PX)
				state.manual_camera = true
			end

			local target = compute_drag_drop_target(state, vp, geo, event.x, event.y)
			drag.drop_target = target
			return state, { handled = true }
		else
			local spans, _ = compute_column_spans(state.columns, vp, win_map)
			local col_idx, win_idx = find_window(state, event.window)
			if col_idx == nil or win_idx == nil then
				return state, { handled = false }
			end
			local col = state.columns[col_idx]
			local dx = event.x - drag.start_x
			local dy = event.y - drag.start_y
			local edges = drag.resize_edges

			if (edges == nil or edges.left ~= edges.right) and (drag.horizontal_applied or dx ~= 0) then
				drag.horizontal_applied = true
				local is_left = edges ~= nil and edges.left and not edges.right
				local sign_x = if is_left then -1.0 else 1.0
				local min_w, max_w = column_width_bounds(col, vp, win_map)
				local base_w = drag.start_col_w or spans[col_idx].width
				local next_w = clamp(round(base_w + dx * sign_x), min_w, max_w)
				col.width = { kind = "fixed", px = next_w }
				col.maximized = false
				col.saved_width = nil
				col.preset_width_idx = nil
				if is_left then
					state.camera_x = drag.start_camera_x + (next_w - base_w)
					state.manual_camera = true
				end
			end

			if drag.vertical_applied or dy ~= 0 then
				drag.vertical_applied = true
				apply_vertical_resize_drag(col, drag, dy, vp, win_map)
			end

			return state, { handled = true, snap_springs = true }
		end

	elseif event.type == "drag_end" then
		local win_map = reconcile_windows(state, ctx, cfg, nil)
		local drag = state.active_drag
		state.active_drag = nil
		if drag == nil then
			return state, { handled = false }
		end

		if drag.kind == "move" then
			if event.cancelled then
				state.camera_x = drag.start_camera_x
				state.manual_camera = drag.start_manual_camera
			elseif drag.drop_target ~= nil then
				commit_move_drop(state, drag.window, drag.drop_target, vp, cfg, win_map)
			end
		elseif drag.kind == "resize" then
			local col_idx, _ = find_window(state, drag.window)
			if event.cancelled then
				state.camera_x = drag.start_camera_x
				state.manual_camera = drag.start_manual_camera
				if col_idx ~= nil then
					local col = state.columns[col_idx]
					if drag.orig_col_width ~= nil then
						col.width = copy_column_width(drag.orig_col_width)
					end
					if drag.orig_col_maximized ~= nil then
						col.maximized = drag.orig_col_maximized
					end
					col.saved_width = if drag.orig_col_saved_width ~= nil
						then copy_column_width(drag.orig_col_saved_width)
						else nil
					col.preset_width_idx = drag.orig_col_preset_width_idx
					if drag.orig_win_heights ~= nil then
						for i = 1, #drag.orig_win_heights do
							local saved = drag.orig_win_heights[i]
							local idx = find_window_in_column(col, saved.id)
							if idx ~= nil then
								col.windows[idx].height = copy_window_height(saved.height)
								col.windows[idx].preset_height_idx = saved.preset_height_idx
							end
						end
					end
				end
			elseif col_idx ~= nil and drag.horizontal_applied then
				state.manual_camera = false
				local spans, total_w = compute_column_spans(state.columns, vp, win_map)
				update_camera_for_focus(state, col_idx, state.prev_focused_col, vp, cfg, spans, total_w)
			end
		end

		return state, { handled = true, snap_springs = false }

	elseif event.type == "gesture_swipe" then
		if event.fingers ~= 3 then
			return state, { handled = false }
		end

		if event.phase == "begin" then
			state.gesture_start_camera_x = state.camera_x
			state.gesture_offset_x = 0
			return state, { handled = true, snap_springs = true }
		elseif event.phase == "update" then
			if not is_finite(event.dx) then
				return state, { handled = true, snap_springs = true }
			end
			if state.gesture_start_camera_x == nil then
				state.gesture_start_camera_x = state.camera_x
			end
			state.gesture_offset_x += event.dx
			return state, { handled = true, snap_springs = true }
		elseif event.phase == "end" then
			local win_map = reconcile_windows(state, ctx, cfg, nil)
			local base_cam = state.gesture_start_camera_x or state.camera_x
			local vx = if is_finite(event.vx) then event.vx else 0
			local projected_cam = base_cam + state.gesture_offset_x + vx * SWIPE_INERTIA_SEC
			state.gesture_start_camera_x = nil
			state.gesture_offset_x = 0
			state.manual_camera = false

			if #state.columns == 0 then
				return state, { handled = true, snap_springs = false }
			end

			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			local target_center = projected_cam + vp.w * 0.5
			local best_idx = 1
			local best_dist = math.huge
			for i = 1, #spans do
				local col_center = (spans[i].left + spans[i].right) * 0.5
				local dist = math.abs(col_center - target_center)
				if dist < best_dist then
					best_dist = dist
					best_idx = i
				end
			end

			local prev_col = state.focused_col
			local best_col = state.columns[best_idx]
			local active_idx = clamp(best_col.active_window_idx, 1, #best_col.windows)
			local target_id = best_col.windows[active_idx].id

			state.camera_x = round(projected_cam)
			state.prev_focused_col = prev_col
			state.focused_col = best_idx
			state.last_focused_id = target_id
			update_camera_for_focus(state, best_idx, prev_col, vp, cfg, spans, total_w)

			return state, {
				handled = true,
				snap_springs = false,
				focus = target_id,
			}
		else
			-- "cancel"
			state.gesture_start_camera_x = nil
			state.gesture_offset_x = 0
			return state, { handled = true, snap_springs = false }
		end

	elseif event.type == "scroll_axis" then
		if not event.mod_key then
			return state, { handled = false }
		end
		if not is_finite(event.dx) or not is_finite(event.dy) then
			return state, { handled = false }
		end
		local win_map = reconcile_windows(state, ctx, cfg, nil)
		local delta = if math.abs(event.dx) > math.abs(event.dy) then event.dx else event.dy
		if delta == 0 then
			return state, { handled = true }
		end
		local dir: Direction = if delta > 0 then "right" else "left"
		if event.ctrl then
			return state, step_move_direction(state, dir, ctx, vp, cfg, win_map)
		end
		return state, step_focus_direction(state, dir, ctx, cfg)

	elseif event.type == "workspace_deactivated" then
		state.active_drag = nil
		state.gesture_start_camera_x = nil
		state.gesture_offset_x = 0
		return state, nil

	elseif event.type == "workspace_activated" then
		reconcile_windows(state, ctx, cfg, nil)
		return state, nil
	end

	return state, nil
end

function ScrollLayout.on_command(
	state: ScrollWorkspaceState,
	command: string,
	args: { [string]: any },
	ctx: LayoutContext
): (ScrollWorkspaceState, LayoutEffects?)
	if ScrollLayout.commands[command] == nil then
		return state, { handled = false }
	end

	local cfg = read_config(ctx, state)
	local vp = compute_viewport(ctx, cfg)
	local win_map = reconcile_windows(state, ctx, cfg, nil)

	if command == "set_center_focused_column" then
		local mode = parse_center_mode(args.mode)
		if mode ~= nil then
			state.center_focused_column_override = mode
			state.manual_camera = false
			local updated_cfg = read_config(ctx, state)
			local col_idx, _ = resolve_focused_location(state, ctx)
			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			update_camera_for_focus(state, col_idx, state.prev_focused_col, vp, updated_cfg, spans, total_w)
			return state, { handled = true }
		end
		return state, { handled = false }
	end

	if command == "focus_column_first" then
		if #state.columns == 0 then
			return state, { handled = true }
		end
		local target = state.columns[1]
		local tidx = clamp(target.active_window_idx, 1, #target.windows)
		return state, { handled = true, focus = target.windows[tidx].id }

	elseif command == "focus_column_last" then
		if #state.columns == 0 then
			return state, { handled = true }
		end
		local target = state.columns[#state.columns]
		local tidx = clamp(target.active_window_idx, 1, #target.windows)
		return state, { handled = true, focus = target.windows[tidx].id }

	elseif command == "focus_column_index" then
		if not is_finite(args.index) then
			return state, { handled = false }
		end
		if #state.columns == 0 then
			return state, { handled = true }
		end
		local idx = clamp(round(args.index), 1, #state.columns)
		local target = state.columns[idx]
		local tidx = clamp(target.active_window_idx, 1, #target.windows)
		return state, { handled = true, focus = target.windows[tidx].id }
	end

	if #state.columns == 0 then
		return state, { handled = false }
	end

	local col_idx, win_idx = resolve_focused_tiled_location(state, ctx)
	if col_idx == nil or win_idx == nil then
		return state, { handled = false }
	end
	local col = state.columns[col_idx]
	local sw = col.windows[win_idx]

	if command == "switch_preset_column_width" then
		local presets = cfg.preset_column_widths
		local n = #presets
		if n == 0 then
			return state, { handled = true }
		end
		local backwards = args.backwards == true
		local next_idx: number
		if col.preset_width_idx ~= nil and not col.maximized then
			if backwards then
				next_idx = ((col.preset_width_idx - 2) % n) + 1
			else
				next_idx = (col.preset_width_idx % n) + 1
			end
		else
			local cur_w = resolve_column_width(col, vp, win_map)
			local matched_idx: number? = nil
			for i = 1, n do
				local pw = resolve_width_spec(presets[i], vp, nil)
				if math.abs(pw - cur_w) <= 2 then
					matched_idx = i
					break
				end
			end
			if matched_idx ~= nil then
				if backwards then
					next_idx = ((matched_idx - 2) % n) + 1
				else
					next_idx = (matched_idx % n) + 1
				end
			elseif backwards then
				next_idx = n
				for i = n, 1, -1 do
					if resolve_width_spec(presets[i], vp, nil) < cur_w - 2 then
						next_idx = i
						break
					end
				end
			else
				next_idx = 1
				for i = 1, n do
					if resolve_width_spec(presets[i], vp, nil) > cur_w + 2 then
						next_idx = i
						break
					end
				end
			end
		end

		col.maximized = false
		col.saved_width = nil
		col.preset_width_idx = next_idx
		col.width = copy_column_width(presets[next_idx])
		state.manual_camera = false
		local spans, total_w = compute_column_spans(state.columns, vp, win_map)
		update_camera_for_focus(state, col_idx, state.prev_focused_col, vp, cfg, spans, total_w)
		return state, { handled = true }

	elseif command == "set_column_width" then
		if type(args.spec) == "string" and apply_column_width_spec(col, args.spec, vp, win_map) then
			state.manual_camera = false
			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			update_camera_for_focus(state, col_idx, state.prev_focused_col, vp, cfg, spans, total_w)
			return state, { handled = true }
		end
		return state, { handled = false }

	elseif command == "maximize_column" then
		if col.maximized then
			col.maximized = false
			if col.saved_width ~= nil then
				col.width = copy_column_width(col.saved_width)
			else
				col.width = copy_column_width(cfg.default_column_width)
			end
			col.saved_width = nil
		else
			col.saved_width = copy_column_width(col.width)
			col.maximized = true
		end
		state.manual_camera = false
		local spans, total_w = compute_column_spans(state.columns, vp, win_map)
		update_camera_for_focus(state, col_idx, state.prev_focused_col, vp, cfg, spans, total_w)
		return state, { handled = true }

	elseif command == "expand_column_to_available_width" then
		local spans, _ = compute_column_spans(state.columns, vp, win_map)
		local cam_x = state.camera_x + state.gesture_offset_x
		local used_other_w = 0
		local visible_other_count = 0
		local first_vis_col: number = col_idx

		for i = 1, #spans do
			if i ~= col_idx then
				local sp = spans[i]
				if sp.left >= cam_x - 1 and sp.right <= cam_x + vp.w + 1 then
					used_other_w += sp.width
					visible_other_count += 1
					if i < first_vis_col then
						first_vis_col = i
					end
				end
			end
		end

		local avail_w = vp.w - used_other_w - vp.inner * visible_other_count
		local min_w = math.min(MIN_COL_WIDTH_PX, vp.w)
		local target_w = clamp(avail_w, min_w, vp.w)

		col.maximized = false
		col.saved_width = nil
		col.preset_width_idx = nil
		if target_w >= vp.w then
			col.width = { kind = "proportion", value = 1.0 }
		else
			col.width = { kind = "fixed", px = target_w }
		end

		state.manual_camera = false
		local next_spans, next_total = compute_column_spans(state.columns, vp, win_map)
		if visible_other_count > 0 then
			state.camera_x = next_spans[first_vis_col].left
		else
			update_camera_for_focus(state, col_idx, state.prev_focused_col, vp, cfg, next_spans, next_total)
		end
		return state, { handled = true }

	elseif command == "toggle_maximize_window_to_edges" then
		sw.maximized_to_edges = not sw.maximized_to_edges
		return state, { handled = true }

	elseif command == "switch_preset_window_height" then
		local presets = cfg.preset_window_heights
		local n = #presets
		if n == 0 then
			return state, { handled = true }
		end
		local backwards = args.backwards == true
		local next_idx: number
		if sw.preset_height_idx ~= nil then
			if backwards then
				next_idx = ((sw.preset_height_idx - 2) % n) + 1
			else
				next_idx = (sw.preset_height_idx % n) + 1
			end
		else
			next_idx = if backwards then n else 1
		end
		local heights = resolve_column_heights(col, vp, win_map)
		local next_spec = copy_window_height(presets[next_idx])
		sw.preset_height_idx = next_idx
		sw.height = next_spec
		if next_spec.kind ~= "auto" then
			local min_h, max_h = window_height_bounds_for_idx(col, win_idx, vp, win_map)
			local desired_px = if next_spec.kind == "fixed"
				then clamp(next_spec.px, min_h, max_h)
				else proportion_to_height_px(next_spec.value, vp, min_h, max_h)
			rebalance_explicit_siblings_for_height(col, win_idx, heights, desired_px, vp, win_map)
		end
		return state, { handled = true }

	elseif command == "reset_window_height" then
		sw.height = { kind = "auto", weight = 1.0 }
		sw.preset_height_idx = nil
		return state, { handled = true }

	elseif command == "set_window_height" then
		if type(args.spec) == "string" then
			local heights = resolve_column_heights(col, vp, win_map)
			if apply_window_height_spec(col, win_idx, heights, args.spec, vp, win_map) then
				return state, { handled = true }
			end
		end
		return state, { handled = false }

	elseif command == "consume_or_expel_left" then
		if #col.windows > 1 then
			-- Expel focused window into a new column immediately to the LEFT.
			local expelled = remove_window_from_column(col, win_idx, true)
			if expelled ~= nil then
				expelled.height = { kind = "auto", weight = 1.0 }
				expelled.preset_height_idx = nil
				local new_col: ScrollColumn = {
					windows = { expelled },
					width = copy_column_width(if col.maximized then cfg.default_column_width else col.width),
					preset_width_idx = nil,
					saved_width = nil,
					maximized = false,
					display = cfg.default_column_display,
					active_window_idx = 1,
				}
				table.insert(state.columns, col_idx, new_col)
				state.prev_focused_col = col_idx + 1
				state.focused_col = col_idx
				state.last_focused_id = expelled.id
				state.manual_camera = false
				local spans, total_w = compute_column_spans(state.columns, vp, win_map)
				update_camera_for_focus(state, col_idx, state.prev_focused_col, vp, cfg, spans, total_w)
			end
		elseif col_idx > 1 then
			-- Consume single-window column into the column to the LEFT.
			local moved = col.windows[1]
			table.remove(state.columns, col_idx)
			local dest = state.columns[col_idx - 1]
			table.insert(dest.windows, moved)
			dest.active_window_idx = #dest.windows
			state.prev_focused_col = nil
			state.focused_col = col_idx - 1
			state.last_focused_id = moved.id
			state.manual_camera = false
			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			update_camera_for_focus(state, col_idx - 1, nil, vp, cfg, spans, total_w)
		end
		return state, { handled = true }

	elseif command == "consume_or_expel_right" then
		if #col.windows > 1 then
			-- Expel focused window into a new column immediately to the RIGHT.
			local expelled = remove_window_from_column(col, win_idx, true)
			if expelled ~= nil then
				expelled.height = { kind = "auto", weight = 1.0 }
				expelled.preset_height_idx = nil
				local new_col: ScrollColumn = {
					windows = { expelled },
					width = copy_column_width(if col.maximized then cfg.default_column_width else col.width),
					preset_width_idx = nil,
					saved_width = nil,
					maximized = false,
					display = cfg.default_column_display,
					active_window_idx = 1,
				}
				table.insert(state.columns, col_idx + 1, new_col)
				state.prev_focused_col = col_idx
				state.focused_col = col_idx + 1
				state.last_focused_id = expelled.id
				state.manual_camera = false
				local spans, total_w = compute_column_spans(state.columns, vp, win_map)
				update_camera_for_focus(state, col_idx + 1, col_idx, vp, cfg, spans, total_w)
			end
		elseif col_idx < #state.columns then
			-- Consume single-window column into the column to the RIGHT.
			local moved = col.windows[1]
			table.remove(state.columns, col_idx)
			local dest = state.columns[col_idx]
			table.insert(dest.windows, moved)
			dest.active_window_idx = #dest.windows
			state.prev_focused_col = nil
			state.focused_col = col_idx
			state.last_focused_id = moved.id
			state.manual_camera = false
			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			update_camera_for_focus(state, col_idx, nil, vp, cfg, spans, total_w)
		end
		return state, { handled = true }

	elseif command == "consume_window_into_column" then
		if col_idx < #state.columns then
			local right_col = state.columns[col_idx + 1]
			local pulled = remove_window_from_column(right_col, 1, false)
			if #right_col.windows == 0 then
				table.remove(state.columns, col_idx + 1)
			end
			if pulled ~= nil then
				table.insert(col.windows, pulled)
			end
			state.manual_camera = false
			local spans, total_w = compute_column_spans(state.columns, vp, win_map)
			update_camera_for_focus(state, col_idx, nil, vp, cfg, spans, total_w)
		end
		return state, { handled = true }

	elseif command == "expel_window_from_column" then
		if #col.windows > 1 then
			local expelled = remove_window_from_column(col, win_idx, true)
			if expelled ~= nil then
				expelled.height = { kind = "auto", weight = 1.0 }
				expelled.preset_height_idx = nil
				local new_col: ScrollColumn = {
					windows = { expelled },
					width = copy_column_width(if col.maximized then cfg.default_column_width else col.width),
					preset_width_idx = nil,
					saved_width = nil,
					maximized = false,
					display = cfg.default_column_display,
					active_window_idx = 1,
				}
				table.insert(state.columns, col_idx + 1, new_col)
				state.prev_focused_col = col_idx
				state.focused_col = col_idx + 1
				state.last_focused_id = expelled.id
				state.manual_camera = false
				local spans, total_w = compute_column_spans(state.columns, vp, win_map)
				update_camera_for_focus(state, col_idx + 1, col_idx, vp, cfg, spans, total_w)
			end
		end
		return state, { handled = true }

	elseif command == "toggle_column_tabbed_display" then
		col.display = if col.display == "tabbed" then "tiled" else "tabbed"
		col.active_window_idx = win_idx
		return state, { handled = true }

	elseif command == "center_column" then
		local spans, _ = compute_column_spans(state.columns, vp, win_map)
		local span = spans[col_idx]
		if span ~= nil then
			if span.width >= vp.w then
				state.camera_x = span.left
			else
				state.camera_x = round(span.left + (span.width - vp.w) * 0.5)
			end
			state.manual_camera = true
		end
		return state, { handled = true }

	elseif command == "center_visible_columns" then
		local spans, _ = compute_column_spans(state.columns, vp, win_map)
		local cam_x = state.camera_x + state.gesture_offset_x
		local group_left = spans[col_idx].left
		local group_right = spans[col_idx].right

		for i = 1, #spans do
			local sp = spans[i]
			if sp.left >= cam_x - 1 and sp.right <= cam_x + vp.w + 1 then
				group_left = math.min(group_left, sp.left)
				group_right = math.max(group_right, sp.right)
			end
		end

		local group_w = group_right - group_left
		state.camera_x = round(group_left + (group_w - vp.w) * 0.5)
		state.manual_camera = true
		return state, { handled = true }

	elseif command == "move_column_to_first" then
		if col_idx > 1 then
			local moved = table.remove(state.columns, col_idx)
			if moved ~= nil then
				table.insert(state.columns, 1, moved)
				state.prev_focused_col = col_idx
				state.focused_col = 1
				state.manual_camera = false
				local spans, total_w = compute_column_spans(state.columns, vp, win_map)
				update_camera_for_focus(state, 1, col_idx, vp, cfg, spans, total_w)
			end
		end
		return state, { handled = true }

	elseif command == "move_column_to_last" then
		if col_idx < #state.columns then
			local moved = table.remove(state.columns, col_idx)
			if moved ~= nil then
				table.insert(state.columns, moved)
				local dest = #state.columns
				state.prev_focused_col = col_idx
				state.focused_col = dest
				state.manual_camera = false
				local spans, total_w = compute_column_spans(state.columns, vp, win_map)
				update_camera_for_focus(state, dest, col_idx, vp, cfg, spans, total_w)
			end
		end
		return state, { handled = true }

	elseif command == "move_column_to_index" then
		if is_finite(args.index) then
			local dest = clamp(round(args.index), 1, #state.columns)
			if dest ~= col_idx then
				local moved = table.remove(state.columns, col_idx)
				if moved ~= nil then
					table.insert(state.columns, dest, moved)
					state.prev_focused_col = col_idx
					state.focused_col = dest
					state.manual_camera = false
					local spans, total_w = compute_column_spans(state.columns, vp, win_map)
					update_camera_for_focus(state, dest, col_idx, vp, cfg, spans, total_w)
				end
			end
			return state, { handled = true }
		end
		return state, { handled = false }

	elseif command == "move_column_to_workspace" then
		local raw_target = args.target
		local target: WorkspaceTarget? = nil
		if is_finite(raw_target) then
			target = math.max(1, round(raw_target))
		elseif raw_target == "up" or raw_target == "down" then
			target = raw_target
		end
		if target == nil then
			return state, { handled = false }
		end

		local win_ids: { number } = {}
		for i = 1, #col.windows do
			table.insert(win_ids, col.windows[i].id)
		end
		return state, {
			handled = true,
			move_to_workspace = {
				windows = win_ids,
				target = target,
				metadata = serialize_column_metadata(col, win_idx),
			},
		}
	end

	return state, { handled = false }
end

function ScrollLayout.overview_order(state: ScrollWorkspaceState, ctx: LayoutContext): { number }
	local cfg = read_config(ctx, state)
	reconcile_windows(state, ctx, cfg, nil)

	local order: { number } = {}
	for c = 1, #state.columns do
		local wins = state.columns[c].windows
		for w = 1, #wins do
			table.insert(order, wins[w].id)
		end
	end
	return order
end

local function build_tab_strip(col: ScrollColumn, cfg: ScrollConfig): TabStripPose?
	if cfg.tab_indicator_hide_when_single and #col.windows <= 1 then
		return nil
	end
	local tabs: { TabEntryPose } = {}
	for j = 1, #col.windows do
		tabs[j] = {
			id = col.windows[j].id,
			active = (j == col.active_window_idx),
			urgent = false,
		}
	end
	return {
		position = cfg.tab_indicator_position,
		place_within_column = cfg.tab_indicator_place_within_column,
		tabs = tabs,
	}
end

function ScrollLayout.compute(ctx: LayoutContext, state_opt: ScrollWorkspaceState?): { [number]: WindowPose }
	local poses: { [number]: WindowPose } = {}
	if #ctx.windows == 0 then
		return poses
	end

	local state: ScrollWorkspaceState = if state_opt ~= nil
		then state_opt
		else ScrollLayout.init_workspace(ctx)

	local cfg = read_config(ctx, state)
	local vp = compute_viewport(ctx, cfg)
	local win_map = reconcile_windows(state, ctx, cfg, nil)
	local spans, total_w = compute_column_spans(state.columns, vp, win_map)

	-- Clear stale drag state if the dragged window disappeared, floated, or entered fullscreen.
	local active_drag = state.active_drag
	if active_drag ~= nil then
		local drag_lw = win_map[active_drag.window]
		if drag_lw == nil or drag_lw.floating or drag_lw.fullscreen then
			state.active_drag = nil
			active_drag = nil
		end
	end

	-- Keep focus and camera synchronized even if caller invokes `compute` directly without events.
	local ctx_focus = get_ctx_focused_id(ctx)
	if active_drag == nil then
		if ctx_focus ~= nil and ctx_focus ~= state.last_focused_id then
			local f_col, f_win = find_window(state, ctx_focus)
			if f_col ~= nil and f_win ~= nil then
				local prev_col = state.focused_col
				state.columns[f_col].active_window_idx = f_win
				state.prev_focused_col = prev_col
				state.focused_col = f_col
				state.last_focused_id = ctx_focus
				state.manual_camera = false
				update_camera_for_focus(state, f_col, prev_col, vp, cfg, spans, total_w)
			end
		elseif #state.columns == 1 and not state.manual_camera and state.gesture_start_camera_x == nil then
			update_camera_for_focus(state, 1, nil, vp, cfg, spans, total_w)
		end
	end

	-- Live layout-shift preview: during an active move drag with a resolved drop target, lay out a
	-- shallow-cloned virtual copy of `state.columns` with the pending drop applied while keeping
	-- the real `state.columns` and `state.camera_x` completely untouched until `drag_end`.
	local render_columns = state.columns
	local render_spans: { ColumnSpan } = spans
	if active_drag ~= nil and active_drag.kind == "move" and active_drag.drop_target ~= nil then
		local src_c, _ = find_window(state, active_drag.window)
		if src_c ~= nil then
			local preview_state: ScrollWorkspaceState = {
				version = state.version,
				columns = clone_columns_for_preview(state.columns),
				camera_x = state.camera_x,
				prev_focused_col = state.prev_focused_col,
				focused_col = state.focused_col,
				last_focused_id = state.last_focused_id,
				center_focused_column_override = state.center_focused_column_override,
				gesture_start_camera_x = state.gesture_start_camera_x,
				gesture_offset_x = state.gesture_offset_x,
				manual_camera = state.manual_camera,
				active_drag = nil,
			}
			apply_move_drop(preview_state, active_drag.window, active_drag.drop_target, vp, cfg, win_map, true)
			render_columns = preview_state.columns
			render_spans, _ = compute_column_spans(render_columns, vp, win_map)
		end
	end

	local cam_x = state.camera_x + state.gesture_offset_x
	local max_scroll_px = math.max(0.0, cfg.focus_follows_mouse_max_scroll) * vp.w
	local full_edge_h = math.max(1, ctx.output.height - vp.top_inset)

	for i = 1, #render_columns do
		local col = render_columns[i]
		local span = render_spans[i]
		local col_x = vp.x0 + span.left - cam_x
		local col_w = span.width
		col.active_window_idx = clamp(col.active_window_idx, 1, #col.windows)

		local scroll_needed = required_scroll_px(cam_x, span.left, span.right, vp.w)
		local col_hover_focusable = scroll_needed <= max_scroll_px + 0.001

		if col.display == "tabbed" then
			local tab_strip = build_tab_strip(col, cfg)

			for j = 1, #col.windows do
				local sw = col.windows[j]
				local is_active = (j == col.active_window_idx)
				local is_focused = (sw.id == ctx_focus)
				local is_dragged_move = active_drag ~= nil
					and active_drag.kind == "move"
					and sw.id == active_drag.window

				if is_dragged_move then
					-- Keep the actively dragged window visible with tiling border decorations even
					-- when previewing a drop into a tabbed column as an inactive background tab.
					poses[sw.id] = {
						rect = {
							x = col_x,
							y = vp.y0,
							width = col_w,
							height = vp.h,
						},
						scale = 1.0,
						anchor = { x = 0.5, y = 0.5 },
						rotation = 0.0,
						z_index = if is_focused then 10 else 0,
						opacity = 1.0,
						decorations = "tiling_border",
						hidden = false,
						hover_focusable = false,
					}
				elseif is_active and sw.maximized_to_edges then
					poses[sw.id] = {
						rect = {
							x = 0,
							y = vp.top_inset,
							width = ctx.output.width,
							height = full_edge_h,
						},
						scale = 1.0,
						anchor = { x = 0.5, y = 0.5 },
						rotation = 0.0,
						z_index = 40,
						opacity = 1.0,
						decorations = "none",
						hidden = false,
						hover_focusable = true,
					}
				elseif is_active then
					poses[sw.id] = {
						rect = {
							x = col_x,
							y = vp.y0,
							width = col_w,
							height = vp.h,
						},
						scale = 1.0,
						anchor = { x = 0.5, y = 0.5 },
						rotation = 0.0,
						z_index = if is_focused then 10 else 0,
						opacity = 1.0,
						decorations = if tab_strip ~= nil then "tab_strip" else "tiling_border",
						hidden = false,
						hover_focusable = col_hover_focusable,
						tab_strip = tab_strip,
					}
				else
					-- Background tab keeps the exact same rect size for zero client reflow on switch.
					poses[sw.id] = {
						rect = {
							x = col_x,
							y = vp.y0,
							width = col_w,
							height = vp.h,
						},
						scale = 1.0,
						anchor = { x = 0.5, y = 0.5 },
						rotation = 0.0,
						z_index = -100,
						opacity = 0.0,
						decorations = "none",
						hidden = true,
						hover_focusable = false,
					}
				end
			end
		else
			local heights = resolve_column_heights(col, vp, win_map)
			local cur_y = vp.y0
			for j = 1, #col.windows do
				local sw = col.windows[j]
				local h = heights[j] or vp.h
				local is_focused = (sw.id == ctx_focus)

				if sw.maximized_to_edges then
					poses[sw.id] = {
						rect = {
							x = 0,
							y = vp.top_inset,
							width = ctx.output.width,
							height = full_edge_h,
						},
						scale = 1.0,
						anchor = { x = 0.5, y = 0.5 },
						rotation = 0.0,
						z_index = 40,
						opacity = 1.0,
						decorations = "none",
						hidden = false,
						hover_focusable = true,
					}
				else
					poses[sw.id] = {
						rect = {
							x = col_x,
							y = cur_y,
							width = col_w,
							height = h,
						},
						scale = 1.0,
						anchor = { x = 0.5, y = 0.5 },
						rotation = 0.0,
						z_index = if is_focused then 10 else 0,
						opacity = 1.0,
						decorations = "tiling_border",
						hidden = false,
						hover_focusable = col_hover_focusable,
					}
				end

				cur_y += h + vp.inner
			end
		end
	end

	-- Pinned floating windows sit cleanly above tiled and maximized-to-edges columns.
	local floating_windows: { LayoutWindow } = {}
	for i = 1, #ctx.windows do
		local lw = ctx.windows[i]
		if lw.floating then
			table.insert(floating_windows, lw)
		end
	end
	local float_count = #floating_windows
	if float_count > 0 then
		local float_base_z = 100
		local default_fw = clamp(round(vp.w * 0.65), math.min(MIN_COL_WIDTH_PX, vp.w), vp.w)
		local default_fh = clamp(round(vp.h * 0.68), math.min(MIN_WIN_HEIGHT_PX, vp.h), vp.h)
		for idx = 1, float_count do
			local lw = floating_windows[idx]
			local is_focused = lw.focused or (lw.id == ctx_focus)
			local rect: Rect
			if lw.floating_rect ~= nil then
				rect = {
					x = lw.floating_rect.x,
					y = lw.floating_rect.y,
					width = math.max(1, lw.floating_rect.width),
					height = math.max(1, lw.floating_rect.height),
				}
			else
				rect = {
					x = vp.x0 + round((vp.w - default_fw) * 0.5),
					y = vp.y0 + round((vp.h - default_fh) * 0.5),
					width = default_fw,
					height = default_fh,
				}
			end

			poses[lw.id] = {
				rect = rect,
				scale = 1.0,
				anchor = { x = 0.5, y = 0.5 },
				rotation = 0.0,
				z_index = if is_focused then float_base_z + float_count + 10 else float_base_z + idx - 1,
				opacity = 1.0,
				decorations = "floating_titlebar",
				hidden = false,
				hover_focusable = true,
			}
		end
	end

	return poses
end

return ScrollLayout
