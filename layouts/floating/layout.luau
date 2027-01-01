--!strict
-- SPDX-License-Identifier: MIT

type Rect = { x: number, y: number, width: number, height: number }
type Window = {
	id: number, focused: boolean, floating: boolean, fullscreen: boolean, floating_rect: Rect?,
	min_width: number?, min_height: number?, max_width: number?, max_height: number?,
}
type Context = {
	windows: { Window }, focused_id: number?, output: { width: number, height: number },
	gaps: { outer: number, inner: number, top_inset: number? }, defaults: { [string]: number },
}
type Area = { x: number, y: number, width: number, height: number, gap: number }
type Pane = { rect: Rect, restore: Rect?, z: number, pending: boolean? }
type Boundary = { sides: { [number]: number }, low: number, high: number, reach: number, stops: { number } }
type Drag = {
	window: number, kind: string, x: number, y: number,
	horizontal: Boundary?, vertical: Boundary?, live: { [number]: Rect },
}
type State = {
	panes: { [string]: Pane }, area: Area?, drag: Drag?, serial: number,
}
type Event = { type: string, [string]: any }
type Effects = { handled: boolean, snap_springs: boolean?, drop_preview: Rect? }
type Zone = { x: number, y: number }

local Layout = {}
local round, clamp = math.round, math.clamp
local function rect(x: number, y: number, w: number, h: number): Rect
	return { x = x, y = y, width = w, height = h }
end

local function viewport(ctx: Context): Area
	local w = math.max(1, ctx.output.width)
	local top = clamp(ctx.gaps.top_inset or 0, 0, math.max(0, ctx.output.height - 1))
	local h = math.max(1, ctx.output.height - top)
	local outer = clamp(round(ctx.gaps.outer), 0, math.floor((math.min(w, h) - 1) / 2))
	return {
		x = outer, y = top + outer, width = w - outer * 2, height = h - outer * 2,
		gap = math.max(0, round(ctx.gaps.inner)),
	}
end

local function limits(win: Window, a: Area, horizontal: boolean): (number, number)
	local extent = if horizontal then a.width else a.height
	local minSize = (if horizontal then win.min_width else win.min_height) or 0
	local maxSize = (if horizontal then win.max_width else win.max_height) or 0
	local low = math.min(extent, math.max(if horizontal then 160 else 100, minSize))
	local high = if maxSize > 0 then math.min(maxSize, extent) else extent
	return math.min(low, high), high
end

local function fit(r: Rect, win: Window, a: Area): Rect
	local w = clamp(round(r.width), limits(win, a, true))
	local h = clamp(round(r.height), limits(win, a, false))
	return rect(clamp(round(r.x), a.x, a.x + a.width - w), clamp(round(r.y), a.y, a.y + a.height - h), w, h)
end

local function initial(win: Window, ctx: Context, a: Area, i: number): Rect
	if win.floating_rect then return table.clone(win.floating_rect) end
	local w = round(a.width * ctx.defaults.width_ratio)
	local h = round(a.height * ctx.defaults.height_ratio)
	local step = ctx.defaults.cascade_step_px
	local offset = ((i - 1) % 6 - math.min(5, #ctx.windows - 1) / 2) * step
	return fit(rect(a.x + (a.width - w) / 2 + offset, a.y + (a.height - h) / 2 + offset, w, h), win, a)
end

local function remap(r: Rect, old: Area, a: Area): Rect
	-- Measure each trailing edge with its gutter so adjacent windows round to the same split.
	local sx = (a.width + a.gap) / (old.width + old.gap)
	local sy = (a.height + a.gap) / (old.height + old.gap)
	local x, y = round((r.x - old.x) * sx), round((r.y - old.y) * sy)
	local right = round((r.x + r.width + old.gap - old.x) * sx)
	local bottom = round((r.y + r.height + old.gap - old.y) * sy)
	return rect(a.x + x, a.y + y, right - x - a.gap, bottom - y - a.gap)
end

local function raise(state: State, p: Pane)
	if p.z ~= state.serial then
		state.serial += 1
		p.z = state.serial
	end
end

local function sync(state: State, ctx: Context): Area
	local a, old = viewport(ctx), state.area
	local changed = old and (old.x ~= a.x or old.y ~= a.y or old.width ~= a.width
		or old.height ~= a.height or old.gap ~= a.gap)
	if changed then state.drag = nil end
	state.area = a
	for i, win in ctx.windows do
		local key = tostring(win.id)
		local p = state.panes[key]
		if not p then
			p = { rect = initial(win, ctx, a, i), z = -i } :: Pane
			state.panes[key] = p
		elseif changed and old and p.restore then
			p.rect = fit(remap(p.rect, old, a), win, a)
		elseif win.floating_rect and not p.restore and not p.pending and not state.drag then
			-- A client may round its buffer to character cells. Keep snapped dividers exact.
			p.rect = table.clone(win.floating_rect)
		end
		p.pending = nil
	end
	if ctx.focused_id then
		local p = state.panes[tostring(ctx.focused_id)]
		if p then raise(state, p) end
	end
	return a
end

local function side(point: number, start: number, length: number, reach: number): number
	if point <= start + reach then return -1 end
	if point >= start + length - reach then return 1 end
	return 0
end

local function zoneAt(ctx: Context, x: number, y: number): Zone?
	local top = ctx.gaps.top_inset or 0
	local w, h = ctx.output.width, ctx.output.height - top
	local trigger = math.min(ctx.defaults.edge_trigger_px, w / 6, h / 6)
	local sx, sy = side(x, 0, w, trigger), side(y, top, h, trigger)
	if sx == 0 and sy == 0 then return nil end
	local reach = ctx.defaults.corner_reach_px
	return {
		x = side(x, 0, w, math.min(reach, w / 4)),
		y = side(y, top, h, math.min(reach, h / 4)),
	}
end

local function span(r: Rect, horizontal: boolean): (number, number)
	if horizontal then return r.x, r.x + r.width end
	return r.y, r.y + r.height
end

local function snapAxis(state: State, ctx: Context, a: Area, win: Window, horizontal: boolean, s: number): (number, number)
	local first, last = span(a, horizontal)
	if s == 0 then return first, last - first end
	local split = first + math.floor((last - first - a.gap) / 2)
	local highest = -math.huge
	for _, other in ctx.windows do
		local p = state.panes[tostring(other.id)]
		if other.id == win.id or other.fullscreen or not p or not p.restore or p.z <= highest then continue end
		local start, stop = span(p.rect, horizontal)
		if start == first and stop < last then
			split, highest = stop, p.z
		elseif stop == last and start > first then
			split, highest = start - a.gap, p.z
		end
	end
	if s < 0 then return first, split - first end
	return split + a.gap, last - split - a.gap
end

local function snapped(state: State, ctx: Context, a: Area, win: Window, zone: Zone): Rect?
	local x, w = snapAxis(state, ctx, a, win, true, zone.x)
	local y, h = snapAxis(state, ctx, a, win, false, zone.y)
	local minW, maxW = limits(win, a, true)
	local minH, maxH = limits(win, a, false)
	if w < minW or w > maxW or h < minH or h > maxH then return nil end
	return rect(x, y, w, h)
end

local function overlap(one: Rect, two: Rect, horizontal: boolean): number
	local l, r = span(one, horizontal)
	local start, stop = span(two, horizontal)
	return math.min(r, stop) - math.max(l, start)
end

local function magnet(state: State, ctx: Context, a: Area, id: number, r: Rect, horizontal: boolean): number
	local lo, hi = span(r, horizontal)
	local first, last = span(a, horizontal)
	local best, distance = 0, ctx.defaults.magnet_px + 1
	local function consider(delta: number)
		if math.abs(delta) < distance and lo + delta >= first and hi + delta <= last then
			best, distance = delta, math.abs(delta)
		end
	end
	consider(first - lo)
	consider(last - hi)
	for _, win in ctx.windows do
		local p = state.panes[tostring(win.id)]
		if win.id == id or win.fullscreen or not p or overlap(r, p.rect, not horizontal) <= 0 then continue end
		local start, stop = span(p.rect, horizontal)
		consider(stop + a.gap - lo)
		consider(start - a.gap - hi)
	end
	return best
end

local function moved(state: State, ctx: Context, a: Area, win: Window, d: Drag, x: number, y: number): Rect
	local pane = state.panes[tostring(win.id)]
	local start = pane.rect
	local r = pane.restore or start
	local u = clamp((d.x - start.x) / start.width, 0, 1)
	local v = if d.y - start.y <= 48 then d.y - start.y else (d.y - start.y) * r.height / start.height
	-- Leave a grabbable strip on this output while the rest can span another monitor.
	local w = clamp(round(r.width), limits(win, a, true))
	local h = clamp(round(r.height), limits(win, a, false))
	local visibleX, visibleY = math.min(w, 48), math.min(h, 32)
	local left = clamp(round(x - u * w), a.x + visibleX - w, a.x + a.width - visibleX)
	local top = clamp(round(y - v), a.y, a.y + a.height - visibleY)
	local result = rect(left, top, w, h)
	local dx = magnet(state, ctx, a, win.id, result, true)
	local dy = magnet(state, ctx, a, win.id, result, false)
	result.x += dx
	result.y += dy
	return result
end

local function resizeStops(state: State, ctx: Context, a: Area, id: number, horizontal: boolean, s: number): { number }
	local base = state.panes[tostring(id)].rect
	local start, stop = span(base, horizontal)
	local first, last = span(a, horizontal)
	local stops = { if s < 0 then first - start else last - stop }
	for _, win in ctx.windows do
		local p = state.panes[tostring(win.id)]
		if not p or win.id == id or win.fullscreen or overlap(base, p.rect, not horizontal) <= 0 then continue end
		local left, right = span(p.rect, horizontal)
		table.insert(stops, if s < 0 then right + a.gap - start else left - a.gap - stop)
	end
	return stops
end

local function resizeDelta(b: Boundary, delta: number): number
	local shift = clamp(round(delta), b.low, b.high)
	if shift == 0 then return 0 end
	local best, distance = shift, b.reach + 1
	for _, stop in b.stops do
		if stop >= b.low and stop <= b.high and math.abs(stop - shift) < distance then
			best, distance = stop, math.abs(stop - shift)
		end
	end
	return best
end

local function boundary(state: State, ctx: Context, a: Area, id: number, horizontal: boolean, s: number): Boundary?
	if s == 0 then return nil end
	local root = state.panes[tostring(id)]
	local lo, hi = span(root.rect, horizontal)
	local line = if s > 0 then hi else lo - a.gap
	local first, last = span(a, horizontal)
	local b: Boundary = {
		sides = { [id] = s }, low = -math.huge, high = math.huge, reach = ctx.defaults.magnet_px, stops = {},
	}
	local queue = { id }
	local i = 1
	while i <= #queue do
		local source = state.panes[tostring(queue[i])]
		local direction = b.sides[queue[i]]
		i += 1
		for _, win in ctx.windows do
			local p = state.panes[tostring(win.id)]
			if not p or win.fullscreen or b.sides[win.id] then continue end
			local start, stop = span(p.rect, horizontal)
			local edge = if start == line + a.gap then -1 elseif stop == line then 1 else 0
			if edge == 0 then continue end
			local common = overlap(source.rect, p.rect, not horizontal)
			local connected = edge ~= direction and common > 0
			local continuation = edge == direction and source.restore and p.restore and common == -a.gap
			if connected or continuation then
				b.sides[win.id] = edge
				table.insert(queue, win.id)
			end
		end
	end

	-- Intersect the allowed deltas before moving any edge of the shared boundary.
	for _, win in ctx.windows do
		local edge = b.sides[win.id]
		if not edge then continue end
		local start, stop = span(state.panes[tostring(win.id)].rect, horizontal)
		local low, high = limits(win, a, horizontal)
		local length = stop - start
		if edge > 0 then
			b.low = math.max(b.low, low - length)
			b.high = math.min(b.high, high - length, last - stop)
		else
			b.low = math.max(b.low, length - high, first - start)
			b.high = math.min(b.high, length - low)
		end
	end
	b.low, b.high = math.min(b.low, 0), math.max(b.high, 0)
	if #queue == 1 then b.stops = resizeStops(state, ctx, a, id, horizontal, s) end
	return b
end

local function changeAxis(state: State, live: { [number]: Rect }, boundaryInfo: Boundary?, horizontal: boolean, delta: number)
	if not boundaryInfo then return end
	local shift = resizeDelta(boundaryInfo, delta)
	for id, s in boundaryInfo.sides do
		local p = state.panes[tostring(id)]
		if not p then continue end
		local r = live[id] or table.clone(p.rect)
		local offset = if s < 0 then shift else 0
		if horizontal then
			r.x, r.width = p.rect.x + offset, p.rect.width + s * shift
		else
			r.y, r.height = p.rect.y + offset, p.rect.height + s * shift
		end
		live[id] = r
	end
end

local function resize(state: State, d: Drag, dx: number, dy: number)
	changeAxis(state, d.live, d.horizontal, true, dx)
	changeAxis(state, d.live, d.vertical, false, dy)
end

local function begin(state: State, ctx: Context, a: Area, e: Event): Drag
	local d: Drag = { window = e.window, kind = e.kind, x = e.x, y = e.y, live = {} }
	local edges = e.edges
	if d.kind == "resize" and edges then
		local sx = if edges.left then -1 elseif edges.right then 1 else 0
		local sy = if edges.top then -1 elseif edges.bottom then 1 else 0
		d.horizontal = boundary(state, ctx, a, d.window, true, sx)
		d.vertical = boundary(state, ctx, a, d.window, false, sy)
		local pane = state.panes[tostring(d.window)]
		if pane.restore and d.horizontal and d.vertical then
			local r = pane.rect
			local outsideX = if sx < 0 then r.x == a.x else r.x + r.width == a.x + a.width
			local outsideY = if sy < 0 then r.y == a.y else r.y + r.height == a.y + a.height
			if outsideX and not outsideY then d.horizontal = nil end
			if outsideY and not outsideX then d.vertical = nil end
		end
	end
	return d
end

local function findWindow(ctx: Context, id: number?): Window?
	for _, win in ctx.windows do
		if win.id == id and not win.fullscreen then return win end
	end
	return nil
end

local function update(state: State, ctx: Context, a: Area, d: Drag, e: Event): Rect?
	local dx, dy = e.x - d.x, e.y - d.y
	if d.kind == "resize" then
		resize(state, d, dx, dy)
		return nil
	end
	local win = findWindow(ctx, d.window)
	if not win or dx * dx + dy * dy < 16 then
		d.live[d.window] = nil
		return nil
	end
	d.live[d.window] = moved(state, ctx, a, win, d, e.x, e.y)
	local zone = zoneAt(ctx, e.x, e.y)
	return if zone then snapped(state, ctx, a, win, zone) else nil
end

local function commit(state: State, d: Drag, target: Rect?)
	for id, r in d.live do
		local pane = state.panes[tostring(id)]
		if not pane then continue end
		if d.kind == "move" then
			pane.restore = if target then pane.restore or pane.rect else nil
		end
		pane.rect = target or r
		pane.pending = true
	end
end

function Layout.init_workspace(_ctx: Context): State
	return { panes = {}, serial = 0 }
end

local function validRect(r: any): boolean
	return type(r) == "table" and type(r.x) == "number" and type(r.y) == "number"
		and type(r.width) == "number" and r.width > 0 and type(r.height) == "number" and r.height > 0
end

function Layout.migrate_workspace(saved: any, ctx: Context): State
	local state = Layout.init_workspace(ctx)
	if type(saved) ~= "table" or type(saved.panes) ~= "table" then return state end
	if validRect(saved.area) and type(saved.area.gap) == "number" then state.area = saved.area end
	for key, value in pairs(saved.panes) do
		local p: any = value
		if type(p) == "table" and validRect(p.rect) and type(p.z) == "number" then
			local pane: Pane = { rect = p.rect, z = p.z }
			if validRect(p.restore) then pane.restore = p.restore end
			state.panes[tostring(key)] = pane
			state.serial = math.max(state.serial, p.z)
		end
	end
	return state
end

function Layout.on_event(state: State, e: Event, ctx: Context): (State, Effects?)
	if e.type == "drag_update" or e.type == "drag_end" then
		local d, a = state.drag, state.area
		if not d or not a or d.window ~= e.window or d.kind ~= e.kind then return state, nil end
		if e.type == "drag_end" then
			if not e.cancelled then commit(state, d, update(state, ctx, a, d, e)) end
			state.drag = nil
			return state, { handled = true }
		end
		return state, { handled = true, snap_springs = true, drop_preview = update(state, ctx, a, d, e) }
	end
	if e.type == "workspace_deactivated" then state.drag = nil end
	if e.type == "window_removed" or e.type == "window_floating_changed" then
		state.panes[tostring(e.id)] = nil
		local d = state.drag
		if d and (d.window == e.id or (d.horizontal and d.horizontal.sides[e.id])
			or (d.vertical and d.vertical.sides[e.id])) then state.drag = nil end
		return state, nil
	end
	if e.type == "window_focused" or e.type == "window_added" then
		local p = state.panes[tostring(e.id)]
		if p then raise(state, p) end
		return state, nil
	end
	if e.type ~= "drag_begin" and e.type ~= "resize_focused" then return state, nil end
	local win = findWindow(ctx, e.window or ctx.focused_id)
	if not win then return state, nil end
	local a = sync(state, ctx)
	local p = state.panes[tostring(win.id)]
	raise(state, p)
	if e.type == "resize_focused" then
		local r = p.rect
		local left = r.x + r.width == a.x + a.width and r.x > a.x
		local top = r.y + r.height == a.y + a.height and r.y > a.y
		local d = begin(state, ctx, a, {
			type = "drag_begin", window = win.id, kind = "resize", x = 0, y = 0,
			edges = { left = left, right = not left, top = top, bottom = not top },
		})
		resize(state, d, if left then -e.dx else e.dx, if top then -e.dy else e.dy)
		commit(state, d, nil)
		return state, { handled = true }
	end
	state.drag = begin(state, ctx, a, e)
	return state, { handled = true, snap_springs = true }
end

local zones: { [string]: Zone } = {
	left = { x = -1, y = 0 }, right = { x = 1, y = 0 },
	top = { x = 0, y = -1 }, bottom = { x = 0, y = 1 },
	["top-left"] = { x = -1, y = -1 }, ["top-right"] = { x = 1, y = -1 },
	["bottom-left"] = { x = -1, y = 1 }, ["bottom-right"] = { x = 1, y = 1 },
}

Layout.commands = {
	snap = { description = "Snap the focused window to an edge or corner (zone=left, top-right, etc.)" },
	unsnap = { description = "Restore the focused window to its original floating bounds" },
}

function Layout.on_command(state: State, command: string, args: { [string]: any }, ctx: Context): (State, Effects?)
	local win = findWindow(ctx, ctx.focused_id)
	if not win or state.drag then return state, nil end
	local a = sync(state, ctx)
	local pane = state.panes[tostring(win.id)]
	if command == "unsnap" and pane.restore then
		pane.rect = fit(pane.restore, win, a)
		pane.restore = nil
	elseif command == "snap" and zones[args.zone] then
		local target = snapped(state, ctx, a, win, zones[args.zone])
		if not target then return state, nil end
		pane.restore = pane.restore or pane.rect
		pane.rect = target
	else
		return state, nil
	end
	pane.pending = true
	return state, { handled = true }
end

function Layout.compute(ctx: Context, state: State): { [number]: any }
	sync(state, ctx)
	local poses: { [number]: any } = {}
	for _, win in ctx.windows do
		local p = state.panes[tostring(win.id)]
		if not p then continue end
		local live = if state.drag then state.drag.live[win.id] else nil
		poses[win.id] = {
			rect = live or p.rect, chrome = "titlebar", z_index = p.z,
			hover_focusable = false,
		}
	end
	return poses
end

return Layout
