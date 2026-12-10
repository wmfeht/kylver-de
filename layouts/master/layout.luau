--!strict

-- Default `kylver.master` layout plugin.
-- Places the primary window in the left master column (`ctx.master_ratio`) and stacks remaining
-- windows vertically on the right according to each window's relative `weight`.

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
	gaps: { outer: number, inner: number },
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
	local count = #ctx.windows
	if count == 0 then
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

	-- Single window fills the usable workspace area.
	if count == 1 then
		local only = ctx.windows[1]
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
		}
		return poses
	end

	local min_ratio = if type(ctx.defaults.min_master_ratio) == "number"
		then ctx.defaults.min_master_ratio
		else 0.20
	local max_ratio = if type(ctx.defaults.max_master_ratio) == "number"
		then ctx.defaults.max_master_ratio
		else 0.80

	local ratio = clamp(ctx.master_ratio, min_ratio, max_ratio)
	local avail_w = math.max(2, usable_w - inner)
	local master_w = clamp(round(avail_w * ratio), 1, avail_w - 1)
	local stack_w = math.max(1, avail_w - master_w)
	local stack_x = outer + master_w + inner

	-- Master window (left column, anchor pinned left so inward expansion never oscillates).
	local master = ctx.windows[1]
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
	}

	-- Stack column (right column, vertically distributed by per-window weight).
	local stack_count = count - 1
	local total_inner = inner * (stack_count - 1)
	local avail_h = math.max(stack_count, usable_h - total_inner)

	local total_weight = 0.0
	for i = 2, count do
		total_weight += math.max(0.1, ctx.windows[i].weight)
	end
	total_weight = math.max(0.1, total_weight)

	local cur_y = origin_y
	for i = 2, count do
		local win = ctx.windows[i]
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
		}
		cur_y += h + inner
	end

	return poses
end

return MasterLayout
