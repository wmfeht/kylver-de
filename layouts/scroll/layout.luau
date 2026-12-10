--!strict

-- Bundled `kylver.scroll` layout plugin.
-- Places windows in a horizontal scrolling strip of fixed-width columns (`ctx.master_ratio`) and
-- glides the camera smoothly to center the focused window while keeping edge columns flush.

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

local ScrollLayout = {}

function ScrollLayout.compute(ctx: LayoutContext): { [number]: WindowPose }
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

	local min_col = if type(ctx.defaults.min_column_ratio) == "number"
		then ctx.defaults.min_column_ratio
		else 0.35
	local max_col = if type(ctx.defaults.max_column_ratio) == "number"
		then ctx.defaults.max_column_ratio
		else 0.92

	local col_ratio = clamp(ctx.master_ratio, min_col, max_col)
	local col_w = clamp(round(usable_w * col_ratio), 160, usable_w)
	local stride = col_w + inner
	local total_strip_w = count * col_w + (count - 1) * inner

	-- Find the focused window index (1-based), defaulting to the first column.
	local focused_idx = 1
	for i = 1, count do
		if ctx.windows[i].focused or ctx.windows[i].id == ctx.focused_id then
			focused_idx = i
			break
		end
	end

	-- Center the focused column in the viewport, clamped so edge columns sit flush with outer gaps.
	local focused_center = (focused_idx - 1) * stride + col_w * 0.5
	local max_scroll = math.max(0, total_strip_w - usable_w)
	local camera_x = clamp(round(focused_center - usable_w * 0.5), 0, max_scroll)

	for i = 1, count do
		local win = ctx.windows[i]
		local is_focused = (i == focused_idx)
		local col_x = outer + (i - 1) * stride - camera_x
		poses[win.id] = {
			rect = {
				x = col_x,
				y = origin_y,
				width = col_w,
				height = usable_h,
			},
			scale = 1.0,
			anchor = { x = 0.5, y = 0.5 },
			rotation = 0.0,
			z_index = if is_focused then 10 else i - 1,
			opacity = 1.0,
			decorations = "tiling_border",
		}
	end

	return poses
end

return ScrollLayout
