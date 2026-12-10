--!strict

-- Bundled `kylver.dwindle` layout plugin.
-- Recursively splits the remaining workspace region along its longer axis (BSP / Fibonacci spiral).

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

type WindowPose = {
	rect: Rect,
	scale: number?,
	anchor: Anchor?,
	rotation: number?,
	z_index: number?,
	opacity: number?,
	decorations: string?,
}

type LayoutWindow = {
	id: number,
	order: number,
	focused: boolean,
	weight: number,
	committed: { width: number, height: number },
}

type LayoutContext = {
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
	local count = #ctx.windows
	if count == 0 then
		return poses
	end

	local top_inset = if type(ctx.gaps.top_inset) == "number"
		then math.max(0, ctx.gaps.top_inset)
		else 0
	local outer = math.max(0, ctx.gaps.outer)
	local inner = math.max(0, ctx.gaps.inner)

	local rx = outer
	local ry = top_inset + outer
	local rw = math.max(1, ctx.output.width - outer * 2)
	local rh = math.max(1, ctx.output.height - top_inset - outer * 2)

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
		local win = ctx.windows[i]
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
			}
			break
		end

		local ratio = if i == 1
			then clamp(ctx.master_ratio, min_ratio, max_ratio)
			else subsplit

		if rw >= rh then
			local avail_w = math.max(2, rw - inner)
			local first_w = clamp(round(avail_w * ratio), 1, avail_w - 1)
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
			}
			rx = rx + first_w + inner
			rw = rest_w
		else
			local avail_h = math.max(2, rh - inner)
			local first_h = clamp(round(avail_h * ratio), 1, avail_h - 1)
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
			}
			ry = ry + first_h + inner
			rh = rest_h
		end
	end

	return poses
end

return DwindleLayout
