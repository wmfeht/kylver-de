--!strict
-- SPDX-License-Identifier: MIT


-- Bundled `kylver.dwindle` layout plugin.
-- Recursively splits the remaining workspace region along its longer axis (BSP / Fibonacci spiral)
-- for tiled windows, and layers pinned floating windows cleanly above the tiled layer.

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

local DwindleLayout = {}

function DwindleLayout.compute(ctx: LayoutContext): { [number]: WindowPose }
	local poses: { [number]: WindowPose } = {}
	if #ctx.windows == 0 then
		return poses
	end

	local top_inset = if type(ctx.gaps.top_inset) == "number"
		then math.max(0, ctx.gaps.top_inset)
		else 0
	local outer = math.max(0, ctx.gaps.outer)
	local inner = math.max(0, ctx.gaps.inner)

	local origin_y = top_inset + outer
	local usable_w = math.max(1, ctx.output.width - outer * 2)
	local usable_h = math.max(1, ctx.output.height - top_inset - outer * 2)

	local tiled: { LayoutWindow } = {}
	local floating: { LayoutWindow } = {}
	for i = 1, #ctx.windows do
		local win = ctx.windows[i]
		if win.floating then
			table.insert(floating, win)
		else
			table.insert(tiled, win)
		end
	end

	local count = #tiled
	if count > 0 then
		local rx = outer
		local ry = origin_y
		local rw = usable_w
		local rh = usable_h

		local min_ratio = if type(ctx.defaults.min_split_ratio) == "number"
			then ctx.defaults.min_split_ratio
			else 0.20
		local max_ratio = if type(ctx.defaults.max_split_ratio) == "number"
			then ctx.defaults.max_split_ratio
			else 0.80
		local subsplit = if type(ctx.defaults.subsplit_ratio) == "number"
			then clamp(ctx.defaults.subsplit_ratio, min_ratio, max_ratio)
			else 0.50

		for i = 1, count do
			local win = tiled[i]
			if i == count then
				poses[win.id] = {
					rect = {
						x = rx,
						y = ry,
						width = math.max(1, rw),
						height = math.max(1, rh),
					},
					scale = 1.0,
					anchor = { x = 0.5, y = 0.5 },
					rotation = 0.0,
					z_index = i - 1,
					opacity = 1.0,
					decorations = "tiling_border",
					hover_focusable = true,
				}
				break
			end

			local ratio = if i == 1
				then clamp(ctx.master_ratio, min_ratio, max_ratio)
				else subsplit

			if rw >= rh then
				local avail_w = math.max(2, rw - inner)
				local first_w = clamp(round(avail_w * ratio), 1, avail_w - 1)
				if i == 1 then
					local first_min_w = if type(win.min_width) == "number" and win.min_width > 0
						then round(win.min_width)
						else 0
					local rest_min_w = 0
					for j = 2, count do
						local mw = tiled[j].min_width
						if type(mw) == "number" and mw > 0 then
							local rounded = round(mw)
							if rounded > rest_min_w then
								rest_min_w = rounded
							end
						end
					end
					if first_min_w > 0 or rest_min_w > 0 then
						local ratio_lo_w = clamp(round(avail_w * min_ratio), 1, avail_w - 1)
						local ratio_hi_w = clamp(round(avail_w * max_ratio), ratio_lo_w, avail_w - 1)
						local lo_w = clamp(math.max(ratio_lo_w, first_min_w), ratio_lo_w, ratio_hi_w)
						local hi_w = clamp(math.min(ratio_hi_w, avail_w - rest_min_w), ratio_lo_w, ratio_hi_w)
						if lo_w <= hi_w then
							first_w = clamp(first_w, lo_w, hi_w)
						end
					end
				end
				local rest_w = math.max(1, avail_w - first_w)
				poses[win.id] = {
					rect = {
						x = rx,
						y = ry,
						width = first_w,
						height = math.max(1, rh),
					},
					scale = 1.0,
					anchor = { x = 0.0, y = 0.5 },
					rotation = 0.0,
					z_index = i - 1,
					opacity = 1.0,
					decorations = "tiling_border",
					hover_focusable = true,
				}
				rx = rx + first_w + inner
				rw = rest_w
			else
				local avail_h = math.max(2, rh - inner)
				-- The reducer transfers weight between neighboring stack entries
				-- when a horizontal divider moves. Equal weights keep the preset.
				if i > 1 then
					local upper = math.max(0.1, win.weight)
					local lower = math.max(0.1, tiled[i + 1].weight)
					ratio = clamp(subsplit + upper / (upper + lower) - 0.5, min_ratio, max_ratio)
				end
				local first_h = clamp(round(avail_h * ratio), 1, avail_h - 1)
				if i == 1 then
					local first_min_h = if type(win.min_height) == "number" and win.min_height > 0
						then round(win.min_height)
						else 0
					local rest_min_h = 0
					for j = 2, count do
						local mh = tiled[j].min_height
						if type(mh) == "number" and mh > 0 then
							local rounded = round(mh)
							if rounded > rest_min_h then
								rest_min_h = rounded
							end
						end
					end
					if first_min_h > 0 or rest_min_h > 0 then
						local ratio_lo_h = clamp(round(avail_h * min_ratio), 1, avail_h - 1)
						local ratio_hi_h = clamp(round(avail_h * max_ratio), ratio_lo_h, avail_h - 1)
						local lo_h = clamp(math.max(ratio_lo_h, first_min_h), ratio_lo_h, ratio_hi_h)
						local hi_h = clamp(math.min(ratio_hi_h, avail_h - rest_min_h), ratio_lo_h, ratio_hi_h)
						if lo_h <= hi_h then
							first_h = clamp(first_h, lo_h, hi_h)
						end
					end
				end
				local rest_h = math.max(1, avail_h - first_h)
				poses[win.id] = {
					rect = {
						x = rx,
						y = ry,
						width = math.max(1, rw),
						height = first_h,
					},
					scale = 1.0,
					anchor = { x = 0.5, y = 0.0 },
					rotation = 0.0,
					z_index = i - 1,
					opacity = 1.0,
					decorations = "tiling_border",
					hover_focusable = true,
				}
				ry = ry + first_h + inner
				rh = rest_h
			end
		end
	end

	-- Pinned floating windows sit above the tiled layer.
	local float_count = #floating
	if float_count > 0 then
		local float_base_z = math.max(100, count + 10)
		local default_fw = clamp(round(usable_w * 0.65), math.min(160, usable_w), usable_w)
		local default_fh = clamp(round(usable_h * 0.68), math.min(120, usable_h), usable_h)
		for idx = 1, float_count do
			local win = floating[idx]
			local is_focused = win.focused or (win.id == ctx.focused_id)
			local rect: Rect
			if win.floating_rect ~= nil then
				rect = {
					x = win.floating_rect.x,
					y = win.floating_rect.y,
					width = math.max(1, win.floating_rect.width),
					height = math.max(1, win.floating_rect.height),
				}
			else
				rect = {
					x = outer + round((usable_w - default_fw) * 0.5),
					y = origin_y + round((usable_h - default_fh) * 0.5),
					width = default_fw,
					height = default_fh,
				}
			end

			poses[win.id] = {
				rect = rect,
				scale = 1.0,
				anchor = { x = 0.5, y = 0.5 },
				rotation = 0.0,
				z_index = if is_focused then float_base_z + float_count + 10 else float_base_z + idx - 1,
				opacity = 1.0,
				decorations = "floating_titlebar",
				hover_focusable = true,
			}
		end
	end

	return poses
end

return DwindleLayout
