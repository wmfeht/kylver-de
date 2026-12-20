--!strict
-- SPDX-License-Identifier: MIT


-- Bundled `kylver.floating` layout plugin.
-- Arranges all workspace windows (including pinned floating windows) as free-floating panes with
-- click-to-focus (`hover_focusable = false`) and a unified MRU z-order stack so pinned floating
-- windows never override z-index in floating mode.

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
}

type LayoutWindow = {
	id: number,
	order: number,
	focused: boolean,
	weight: number,
	committed: { width: number, height: number },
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
	output: { width: number, height: number },
	gaps: { outer: number, inner: number, top_inset: number? },
	master_ratio: number,
	focused_id: number?,
	windows: { LayoutWindow },
	defaults: { [string]: any },
}

type LayoutEvent =
	| { type: "window_added", id: number, app_id: string, title: string }
	| { type: "window_removed", id: number }
	| { type: "window_focused", id: number?, prev_id: number? }
	| { type: "window_floating_changed", id: number, floating: boolean }
	| { type: string, [string]: any }

type FloatingWorkspaceState = {
	version: number,
	z_order: { number },
}

local STATE_VERSION = 1

local function is_finite(value: any): boolean
	return type(value) == "number"
		and value == value
		and value ~= math.huge
		and value ~= -math.huge
end

local function clamp(value: number, lo: number, hi: number): number
	if value < lo then
		return lo
	elseif value > hi then
		return hi
	end
	return value
end

local function round(value: number): number
	return math.floor(value + 0.5)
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

local function get_focused_id(ctx: LayoutContext): number?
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

local function promote_to_top(z_order: { number }, id: number)
	for i = #z_order, 1, -1 do
		if z_order[i] == id then
			if i == #z_order then
				return
			end
			table.remove(z_order, i)
			break
		end
	end
	table.insert(z_order, id)
end

local function remove_from_stack(z_order: { number }, id: number)
	for i = #z_order, 1, -1 do
		if z_order[i] == id then
			table.remove(z_order, i)
		end
	end
end

local function reconcile_z_order(
	state: FloatingWorkspaceState,
	ctx: LayoutContext,
	promote_id: number?
)
	local valid: { [number]: boolean } = {}
	for i = 1, #ctx.windows do
		valid[ctx.windows[i].id] = true
	end

	local next_order: { number } = {}
	local seen: { [number]: boolean } = {}
	for i = 1, #state.z_order do
		local id = state.z_order[i]
		if valid[id] and not seen[id] then
			seen[id] = true
			table.insert(next_order, id)
		end
	end

	for i = 1, #ctx.windows do
		local id = ctx.windows[i].id
		if not seen[id] then
			seen[id] = true
			table.insert(next_order, id)
		end
	end

	state.z_order = next_order

	if promote_id ~= nil and valid[promote_id] then
		promote_to_top(state.z_order, promote_id)
	end
end

local FloatingLayout = {}

function FloatingLayout.init_workspace(_ctx: LayoutContext): FloatingWorkspaceState
	return {
		version = STATE_VERSION,
		z_order = {},
	}
end

function FloatingLayout.migrate_workspace(saved: any, ctx: LayoutContext): FloatingWorkspaceState
	local state = FloatingLayout.init_workspace(ctx)
	if type(saved) ~= "table" then
		return state
	end

	local raw_order = ordered_sequence_values(saved.z_order)
	local seen: { [number]: boolean } = {}
	for i = 1, #raw_order do
		local raw_id = raw_order[i]
		if is_finite(raw_id) then
			local id = round(raw_id)
			if id >= 1 and not seen[id] then
				seen[id] = true
				table.insert(state.z_order, id)
			end
		end
	end

	return state
end

function FloatingLayout.on_event(
	state: FloatingWorkspaceState,
	event: LayoutEvent,
	ctx: LayoutContext
): (FloatingWorkspaceState, any)
	if event.type == "window_added" then
		reconcile_z_order(state, ctx, event.id)
	elseif event.type == "window_removed" then
		remove_from_stack(state.z_order, event.id)
		reconcile_z_order(state, ctx, get_focused_id(ctx))
	elseif event.type == "window_focused" then
		reconcile_z_order(state, ctx, event.id)
	elseif event.type == "window_floating_changed" then
		-- Toggling a window's pinned-floating flag must not override z-order in floating mode.
		reconcile_z_order(state, ctx, get_focused_id(ctx))
	end
	return state, nil
end

function FloatingLayout.compute(
	ctx: LayoutContext,
	state_opt: FloatingWorkspaceState?
): { [number]: WindowPose }
	local poses: { [number]: WindowPose } = {}
	local count = #ctx.windows
	if count == 0 then
		return poses
	end

	local state: FloatingWorkspaceState = if state_opt ~= nil
		then state_opt
		else FloatingLayout.init_workspace(ctx)

	local focused_id = get_focused_id(ctx)
	reconcile_z_order(state, ctx, focused_id)

	local z_by_id: { [number]: number } = {}
	for idx = 1, #state.z_order do
		z_by_id[state.z_order[idx]] = idx
	end

	local top_inset = if type(ctx.gaps.top_inset) == "number"
		then math.max(0, ctx.gaps.top_inset)
		else 0
	local outer = math.max(0, ctx.gaps.outer)
	local origin_x = outer
	local origin_y = top_inset + outer
	local usable_w = math.max(160, ctx.output.width - outer * 2)
	local usable_h = math.max(120, ctx.output.height - top_inset - outer * 2)

	local w_ratio = if type(ctx.defaults.width_ratio) == "number"
		then clamp(ctx.defaults.width_ratio, 0.35, 0.92)
		else 0.68
	local h_ratio = if type(ctx.defaults.height_ratio) == "number"
		then clamp(ctx.defaults.height_ratio, 0.35, 0.92)
		else 0.72
	local step = if type(ctx.defaults.cascade_step_px) == "number"
		then math.max(12, ctx.defaults.cascade_step_px)
		else 36

	local win_w = clamp(round(usable_w * w_ratio), 160, usable_w)
	local win_h = clamp(round(usable_h * h_ratio), 120, usable_h)

	local slack_x = math.max(0, usable_w - win_w)
	local slack_y = math.max(0, usable_h - win_h)

	-- Center a single floating window; gently cascade multiple windows from upper-left slack.
	local total_cascade_x = math.min(slack_x, step * math.max(0, count - 1))
	local total_cascade_y = math.min(slack_y, step * math.max(0, count - 1))
	local base_x = origin_x + round((slack_x - total_cascade_x) * 0.5)
	local base_y = origin_y + round((slack_y - total_cascade_y) * 0.5)

	for i = 1, count do
		local win = ctx.windows[i]
		local rect: Rect
		if win.floating_rect ~= nil then
			rect = {
				x = win.floating_rect.x,
				y = win.floating_rect.y,
				width = math.max(1, win.floating_rect.width),
				height = math.max(1, win.floating_rect.height),
			}
		else
			local w = win_w
			local h = win_h
			local min_w = if type(win.min_width) == "number" and win.min_width > 0
				then round(win.min_width)
				else 0
			local max_w = if type(win.max_width) == "number" and win.max_width > 0
				then round(win.max_width)
				else 0
			if max_w > 0 and min_w > max_w then
				max_w = min_w
			end
			if min_w > 0 then
				w = math.max(w, math.min(min_w, usable_w))
			end
			if max_w > 0 then
				w = math.min(w, math.max(1, math.min(max_w, usable_w)))
			end

			local min_h = if type(win.min_height) == "number" and win.min_height > 0
				then round(win.min_height)
				else 0
			local max_h = if type(win.max_height) == "number" and win.max_height > 0
				then round(win.max_height)
				else 0
			if max_h > 0 and min_h > max_h then
				max_h = min_h
			end
			if min_h > 0 then
				h = math.max(h, math.min(min_h, usable_h))
			end
			if max_h > 0 then
				h = math.min(h, math.max(1, math.min(max_h, usable_h)))
			end

			local offset_idx = (i - 1) % 6
			local win_slack_x = math.max(0, usable_w - w)
			local win_slack_y = math.max(0, usable_h - h)
			local x = clamp(base_x + offset_idx * step, origin_x, origin_x + win_slack_x)
			local y = clamp(base_y + offset_idx * step, origin_y, origin_y + win_slack_y)
			rect = {
				x = x,
				y = y,
				width = w,
				height = h,
			}
		end

		poses[win.id] = {
			rect = rect,
			scale = 1.0,
			anchor = { x = 0.5, y = 0.5 },
			rotation = 0.0,
			z_index = z_by_id[win.id] or i,
			opacity = 1.0,
			decorations = "floating_titlebar",
			hover_focusable = false,
		}
	end

	return poses
end

return FloatingLayout
