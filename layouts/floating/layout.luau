--!strict

-- Bundled `kylver.floating` layout plugin.
-- Arranges windows as cascaded free-floating panes (centered for a single window, diagonal cascade
-- for multiple windows) and raises the focused window cleanly above its peers.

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

local FloatingLayout = {}

function FloatingLayout.compute(ctx: LayoutContext): { [number]: WindowPose }
	local poses: { [number]: WindowPose } = {}
	local count = #ctx.windows
	if count == 0 then
		return poses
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
		local is_focused = win.focused or (win.id == ctx.focused_id)
		local offset_idx = (i - 1) % 6
		local x = clamp(base_x + offset_idx * step, origin_x, origin_x + slack_x)
		local y = clamp(base_y + offset_idx * step, origin_y, origin_y + slack_y)

		poses[win.id] = {
			rect = {
				x = x,
				y = y,
				width = win_w,
				height = win_h,
			},
			scale = 1.0,
			anchor = { x = 0.5, y = 0.5 },
			rotation = 0.0,
			z_index = if is_focused then 50 else i,
			opacity = 1.0,
			decorations = "floating_titlebar",
		}
	end

	return poses
end

return FloatingLayout
