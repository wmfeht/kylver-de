--!strict
-- Interactive 2D canvas drag-to-arrange monitor layout map for kylver.monitor

export type MonitorMode = {
	width: number,
	height: number,
	refresh: number,
	refresh_mhz: number,
	rate_str: string?,
}

export type MonitorInfo = {
	id: number,
	name: string,
	description: string,
	make: string?,
	model: string?,
	serial: string?,
	internal: boolean,
	focused: boolean,
	enabled: boolean,
	active_workspace: number?,
	gamma_controlled: boolean,
	width: number,
	height: number,
	refresh: number,
	refresh_mhz: number,
	scale: number,
	scale_120: number,
	x: number,
	y: number,
	transform: number, -- 0=0°, 1=90°, 2=180°, 3=270°
	brightness: number,
	brightness_available: boolean?,
	brightness_backend: string?,
	mirror_of: string?,
	ppi: number?,
	width_mm: number?,
	height_mm: number?,
	modes: { MonitorMode },
}

export type CanvasRect = {
	index: number,
	name: string,
	x: number,
	y: number,
	w: number,
	h: number,
}

export type LayoutMapTransform = {
	min_x: number,
	min_y: number,
	scale: number,
	offset_x: number,
	offset_y: number,
	rects: { CanvasRect },
}

export type DragSession = {
	monitor_index: number,
	inv_scale: number,
	origin_x: number,
	origin_y: number,
	snapshot: { { x: number, y: number } },
}

local LayoutMap = {}

function LayoutMap.logical_size(mon: MonitorInfo): (number, number)
	local s = if mon.scale and mon.scale > 0 then mon.scale else 1
	local lw = mon.width / s
	local lh = mon.height / s
	local rot = (mon.transform or 0) % 4
	if rot == 1 or rot == 3 then
		return lh, lw
	end
	return lw, lh
end

function LayoutMap.rotation_degrees(transform: number?): number
	local t = (transform or 0) % 4
	if t == 1 then
		return 90
	elseif t == 2 then
		return 180
	elseif t == 3 then
		return 270
	end
	return 0
end

function LayoutMap.compute_projection(monitors: { MonitorInfo }, canvas_w: number, canvas_h: number): LayoutMapTransform
	local pad = 16
	if #monitors == 0 then
		return {
			min_x = 0,
			min_y = 0,
			scale = 1,
			offset_x = pad,
			offset_y = pad,
			rects = {},
		}
	end

	local min_x = math.huge
	local min_y = math.huge
	local max_x = -math.huge
	local max_y = -math.huge

	for _, mon in ipairs(monitors) do
		local lw, lh = LayoutMap.logical_size(mon)
		local mx = mon.x or 0
		local my = mon.y or 0
		if mx < min_x then
			min_x = mx
		end
		if my < min_y then
			min_y = my
		end
		if mx + lw > max_x then
			max_x = mx + lw
		end
		if my + lh > max_y then
			max_y = my + lh
		end
	end

	local world_w = math.max(1, max_x - min_x)
	local world_h = math.max(1, max_y - min_y)
	local avail_w = math.max(1, canvas_w - pad * 2)
	local avail_h = math.max(1, canvas_h - pad * 2)
	local scale = math.min(avail_w / world_w, avail_h / world_h)
	local draw_w = world_w * scale
	local draw_h = world_h * scale
	local offset_x = (canvas_w - draw_w) / 2
	local offset_y = (canvas_h - draw_h) / 2

	local rects: { CanvasRect } = {}
	for i, mon in ipairs(monitors) do
		local lw, lh = LayoutMap.logical_size(mon)
		local rx = offset_x + ((mon.x or 0) - min_x) * scale
		local ry = offset_y + ((mon.y or 0) - min_y) * scale
		local rw = math.max(24, lw * scale)
		local rh = math.max(18, lh * scale)
		table.insert(rects, {
			index = i,
			name = mon.name,
			x = rx,
			y = ry,
			w = rw,
			h = rh,
		})
	end

	return {
		min_x = min_x,
		min_y = min_y,
		scale = scale,
		offset_x = offset_x,
		offset_y = offset_y,
		rects = rects,
	}
end

function LayoutMap.hit_test(monitors: { MonitorInfo }, canvas_w: number, canvas_h: number, px: number, py: number): number?
	local proj = LayoutMap.compute_projection(monitors, canvas_w, canvas_h)
	for i = #proj.rects, 1, -1 do
		local r = proj.rects[i]
		if px >= r.x and px <= r.x + r.w and py >= r.y and py <= r.y + r.h then
			return r.index
		end
	end
	return nil
end

function LayoutMap.normalize_origin(monitors: { MonitorInfo })
	if #monitors == 0 then
		return
	end
	local min_x = math.huge
	local min_y = math.huge
	for _, mon in ipairs(monitors) do
		if (mon.x or 0) < min_x then
			min_x = mon.x or 0
		end
		if (mon.y or 0) < min_y then
			min_y = mon.y or 0
		end
	end
	for _, mon in ipairs(monitors) do
		mon.x = math.floor((mon.x or 0) - min_x + 0.5)
		mon.y = math.floor((mon.y or 0) - min_y + 0.5)
	end
end

function LayoutMap.snap_direction(monitors: { MonitorInfo }, selected_idx: number, dir: string): boolean
	if #monitors < 2 then
		return false
	end
	local target = monitors[selected_idx]
	if target == nil then
		return false
	end
	local tw, th = LayoutMap.logical_size(target)

	local anchor: MonitorInfo? = nil
	local best_dist = math.huge
	for i, other in ipairs(monitors) do
		if i ~= selected_idx then
			local dx = (other.x or 0) - (target.x or 0)
			local dy = (other.y or 0) - (target.y or 0)
			local d = dx * dx + dy * dy
			if d < best_dist then
				best_dist = d
				anchor = other
			end
		end
	end
	if anchor == nil then
		return false
	end
	local aw, ah = LayoutMap.logical_size(anchor)
	local ax = anchor.x or 0
	local ay = anchor.y or 0

	if dir == "left" then
		target.x = math.floor(ax - tw + 0.5)
		target.y = math.floor(ay + (ah - th) / 2 + 0.5)
	elseif dir == "right" then
		target.x = math.floor(ax + aw + 0.5)
		target.y = math.floor(ay + (ah - th) / 2 + 0.5)
	elseif dir == "up" then
		target.x = math.floor(ax + (aw - tw) / 2 + 0.5)
		target.y = math.floor(ay - th + 0.5)
	elseif dir == "down" then
		target.x = math.floor(ax + (aw - tw) / 2 + 0.5)
		target.y = math.floor(ay + ah + 0.5)
	else
		return false
	end

	LayoutMap.normalize_origin(monitors)
	return true
end

local function snap_target_edges(monitors: { MonitorInfo }, selected_idx: number)
	local target = monitors[selected_idx]
	if target == nil or #monitors < 2 then
		return
	end
	local tw, th = LayoutMap.logical_size(target)
	local snap_threshold = 180
	for i, other in ipairs(monitors) do
		if i ~= selected_idx then
			local ow, oh = LayoutMap.logical_size(other)
			local ox = other.x or 0
			local oy = other.y or 0
			if math.abs(target.x - (ox + ow)) < snap_threshold then
				target.x = math.floor(ox + ow + 0.5)
			elseif math.abs((target.x + tw) - ox) < snap_threshold then
				target.x = math.floor(ox - tw + 0.5)
			elseif math.abs(target.x - ox) < snap_threshold then
				target.x = ox
			end
			if math.abs(target.y - (oy + oh)) < snap_threshold then
				target.y = math.floor(oy + oh + 0.5)
			elseif math.abs((target.y + th) - oy) < snap_threshold then
				target.y = math.floor(oy - th + 0.5)
			elseif math.abs(target.y - oy) < snap_threshold then
				target.y = oy
			end
		end
	end
	LayoutMap.normalize_origin(monitors)
end

function LayoutMap.begin_drag(
	monitors: { MonitorInfo },
	selected_idx: number,
	canvas_w: number,
	canvas_h: number,
	px: number?,
	py: number?
): (DragSession?, number)
	if #monitors == 0 then
		return nil, selected_idx
	end
	local target_idx = selected_idx
	if px ~= nil and py ~= nil then
		local hit = LayoutMap.hit_test(monitors, canvas_w, canvas_h, px, py)
		if hit ~= nil then
			target_idx = hit
		end
	end
	local target = monitors[target_idx]
	if target == nil then
		return nil, selected_idx
	end
	local proj = LayoutMap.compute_projection(monitors, canvas_w, canvas_h)
	local inv_scale = if proj.scale > 0 then (1 / proj.scale) else 1
	local snapshot: { { x: number, y: number } } = {}
	for i, mon in ipairs(monitors) do
		snapshot[i] = { x = mon.x or 0, y = mon.y or 0 }
	end
	return {
		monitor_index = target_idx,
		inv_scale = inv_scale,
		origin_x = target.x or 0,
		origin_y = target.y or 0,
		snapshot = snapshot,
	},
		target_idx
end

function LayoutMap.cancel_drag(monitors: { MonitorInfo }, session: DragSession?)
	if session == nil then
		return
	end
	for i, saved in ipairs(session.snapshot) do
		local mon = monitors[i]
		if mon ~= nil then
			mon.x = saved.x
			mon.y = saved.y
		end
	end
end

function LayoutMap.apply_drag_session(
	monitors: { MonitorInfo },
	session: DragSession?,
	selected_idx: number,
	canvas_w: number,
	canvas_h: number,
	dx_px: number,
	dy_px: number,
	finalize: boolean
): boolean
	local target_idx = if session ~= nil then session.monitor_index else selected_idx
	local target = monitors[target_idx]
	if target == nil then
		return false
	end

	if session ~= nil then
		target.x = math.floor(session.origin_x + dx_px * session.inv_scale + 0.5)
		target.y = math.floor(session.origin_y + dy_px * session.inv_scale + 0.5)
	else
		local proj = LayoutMap.compute_projection(monitors, canvas_w, canvas_h)
		local inv_scale = if proj.scale > 0 then (1 / proj.scale) else 1
		target.x = math.floor((target.x or 0) + dx_px * inv_scale + 0.5)
		target.y = math.floor((target.y or 0) + dy_px * inv_scale + 0.5)
	end

	if finalize then
		snap_target_edges(monitors, target_idx)
	end
	return true
end

function LayoutMap.render(
	monitors: { MonitorInfo },
	selected_idx: number,
	canvas_w: number,
	canvas_h: number,
	mirror: boolean
): any
	local ops: { any } = {}

	local step = 32
	local gx = step
	while gx < canvas_w do
		table.insert(
			ops,
			ui.draw.line({
				x1 = gx,
				y1 = 1,
				x2 = gx,
				y2 = canvas_h - 1,
				stroke = "border.muted",
				stroke_width = 1,
			})
		)
		gx += step
	end
	local gy = step
	while gy < canvas_h do
		table.insert(
			ops,
			ui.draw.line({
				x1 = 1,
				y1 = gy,
				x2 = canvas_w - 1,
				y2 = gy,
				stroke = "border.muted",
				stroke_width = 1,
			})
		)
		gy += step
	end

	local stack_children: { any } = {
		ui.canvas({
			key = "monitor_layout_grid",
			x = 0,
			y = 0,
			width = canvas_w,
			height = canvas_h,
			ops = ops,
		}),
	}

	local proj = LayoutMap.compute_projection(monitors, canvas_w, canvas_h)
	for _, r in ipairs(proj.rects) do
		local mon = monitors[r.index]
		local is_selected = (r.index == selected_idx)
		local is_enabled = (mon.enabled ~= false)
		local fill = if not is_enabled
			then "surface.base"
			elseif is_selected then "accent.bg"
			else "surface.raised"
		local stroke = if is_selected then "accent" elseif not is_enabled then "border.muted" else "border"
		local stroke_w = if is_selected then 1.5 else 1

		local deg = LayoutMap.rotation_degrees(mon.transform)
		local rot_tag = if deg ~= 0 then string.format(" %d°", deg) else ""
		local label = string.format("%d · %s%s", r.index, mon.name, rot_tag)
		local sub = if not is_enabled
			then "Disabled"
			elseif mon.mirror_of ~= nil and mon.mirror_of ~= "" then ("Mirrors " .. mon.mirror_of)
			elseif mirror then "Mirrored"
			else string.format("%d×%d", mon.width, mon.height)

		table.insert(
			stack_children,
			ui.box({
				key = "monitor_layout_box_" .. tostring(r.index),
				x = r.x,
				y = r.y,
				width = r.w,
				height = r.h,
				align = "center",
				justify = "center",
				padding = { v = 2, h = 4 },
				gap = 2,
				bg = fill,
				opacity = if is_enabled then 1.0 else 0.55,
				border_color = stroke,
				border_width = stroke_w,
				radius = 4,
				clip = true,
			}, {
				ui.text(label, {
					font_size = 10,
					font_weight = if is_selected then "semibold" else "medium",
					color = if is_selected and is_enabled then "accent.fg" else "bar.fg",
					ellipsize = true,
				}),
				ui.text(sub, {
					font_size = 9,
					color = if is_selected and is_enabled then "bar.fg" else "text.muted",
					ellipsize = true,
				}),
			})
		)
	end

	return ui.stack({
		key = "monitor_layout_canvas",
		width = canvas_w,
		height = canvas_h,
		bg = "surface.deep",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
		clip = true,
		tooltip = "Drag to arrange · Right-click or 'r' to rotate · Ctrl+h/j/k/l to snap",
		on_press = "layout_press",
		on_secondary_press = "toggle_rotate_menu",
		on_drag = "layout_drag",
	}, stack_children)
end

return LayoutMap
