--!strict
-- SPDX-License-Identifier: MIT


-- Default `kylver.master` layout plugin.
-- Places the primary tiled window in the left master column (`ctx.master_ratio`), stacks remaining
-- tiled windows vertically on the right according to each window's relative `weight`, and layers
-- pinned floating windows cleanly above the tiled layer.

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

local MasterLayout = {}

function MasterLayout.compute(ctx: LayoutContext): { [number]: WindowPose }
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
	if count == 1 then
		-- Single tiled window fills the usable workspace area.
		local only = tiled[1]
		poses[only.id] = {
			rect = {
				x = outer,
				y = origin_y,
				width = usable_w,
				height = usable_h,
			},
			scale = 1.0,
			anchor = { x = 0.5, y = 0.5 },
			rotation = 0.0,
			z_index = 0,
			opacity = 1.0,
			decorations = "tiling_border",
			hover_focusable = true,
		}
	elseif count >= 2 then
		local min_ratio = if type(ctx.defaults.min_master_ratio) == "number"
			then ctx.defaults.min_master_ratio
			else 0.20
		local max_ratio = if type(ctx.defaults.max_master_ratio) == "number"
			then ctx.defaults.max_master_ratio
			else 0.80

		local ratio = clamp(ctx.master_ratio, min_ratio, max_ratio)
		local avail_w = math.max(2, usable_w - inner)
		local master_w = clamp(round(avail_w * ratio), 1, avail_w - 1)
		local min_width = tiled[1].min_width
		local master_min_w = if type(min_width) == "number" and min_width > 0 then round(min_width) else 0
		local stack_min_w = 0
		for i = 2, count do
			local mw = tiled[i].min_width
			if type(mw) == "number" and mw > 0 then
				local rounded = round(mw)
				if rounded > stack_min_w then
					stack_min_w = rounded
				end
			end
		end
		if master_min_w > 0 or stack_min_w > 0 then
			local ratio_lo_w = clamp(round(avail_w * min_ratio), 1, avail_w - 1)
			local ratio_hi_w = clamp(round(avail_w * max_ratio), ratio_lo_w, avail_w - 1)
			local lo_w = clamp(math.max(ratio_lo_w, master_min_w), ratio_lo_w, ratio_hi_w)
			local hi_w = clamp(math.min(ratio_hi_w, avail_w - stack_min_w), ratio_lo_w, ratio_hi_w)
			if lo_w <= hi_w then
				master_w = clamp(master_w, lo_w, hi_w)
			end
		end
		local stack_w = math.max(1, avail_w - master_w)
		local stack_x = outer + master_w + inner

		-- Master window (left column, anchor pinned left so inward expansion never oscillates).
		local master = tiled[1]
		poses[master.id] = {
			rect = {
				x = outer,
				y = origin_y,
				width = master_w,
				height = usable_h,
			},
			scale = 1.0,
			anchor = { x = 0.0, y = 0.5 },
			rotation = 0.0,
			z_index = 0,
			opacity = 1.0,
			decorations = "tiling_border",
			hover_focusable = true,
		}

		-- Stack column (right column, vertically distributed by per-window weight).
		local stack_count = count - 1
		local total_inner = inner * (stack_count - 1)
		local avail_h = math.max(stack_count, usable_h - total_inner)

		local total_weight = 0.0
		for i = 2, count do
			total_weight += math.max(0.1, tiled[i].weight)
		end
		total_weight = math.max(0.1, total_weight)

		local cur_y = origin_y
		for i = 2, count do
			local win = tiled[i]
			local is_last = (i == count)
			local h: number
			if is_last then
				h = math.max(1, origin_y + usable_h - cur_y)
			else
				local frac = math.max(0.1, win.weight) / total_weight
				h = math.max(1, round(avail_h * frac))
			end

			poses[win.id] = {
				rect = {
					x = stack_x,
					y = cur_y,
					width = stack_w,
					height = h,
				},
				scale = 1.0,
				anchor = { x = 1.0, y = 0.5 },
				rotation = 0.0,
				z_index = i - 1,
				opacity = 1.0,
				decorations = "tiling_border",
				hover_focusable = true,
			}
			cur_y += h + inner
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

return MasterLayout
