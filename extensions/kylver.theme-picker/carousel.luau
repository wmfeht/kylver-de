--!strict
-- kylver.theme-picker/carousel.luau
-- Frameless 3D depth-cascade coverflow carousel + matched dot rail + on-demand filter pill.

local Card = require("./card")
local Confirm = require("./confirm")

type ThemePickerState = Card.ThemePickerState
type CardTransform = Card.CardTransform

local Carousel = {}

local VISIBLE_RADIUS = 4
local MAX_DOTS = 15

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

function Carousel.compute_metrics(modal_ctx: any): (number, number, number, number)
	local mon_w: number = if type(modal_ctx) == "table"
			and type(modal_ctx.monitor_width) == "number"
			and modal_ctx.monitor_width > 0
		then modal_ctx.monitor_width
		else 1920
	local hero_w = math.clamp(math.floor(mon_w * 0.34), 400, 580)
	local hero_h = math.floor(hero_w * 0.68)
	local stage_w = math.floor(math.min(mon_w * 0.94, hero_w * 2.55))
	local stage_h = hero_h + 72
	return hero_w, hero_h, stage_w, stage_h
end

local function card_transform(delta: number, hero_w: number, stage_w: number): CardTransform
	local abs_d = math.abs(delta)
	local sign = if delta < 0 then -1 elseif delta > 0 then 1 else 0

	local tx = 0
	if abs_d == 1 then
		tx = sign * hero_w * 0.64
	elseif abs_d >= 2 then
		tx = sign * (hero_w * 0.64 + (abs_d - 1) * hero_w * 0.44)
	end

	local ty = 0
	if abs_d == 1 then
		ty = 10
	elseif abs_d == 2 then
		ty = 20
	elseif abs_d >= 3 then
		ty = 28
	end

	local scale = 1.0
	if abs_d == 1 then
		scale = 0.84
	elseif abs_d == 2 then
		scale = 0.72
	elseif abs_d >= 3 then
		scale = 0.62
	end

	local opacity = 1.0
	if abs_d == 3 then
		opacity = 0.45
	elseif abs_d >= 4 then
		opacity = 0.25
	end

	return {
		x = math.floor((stage_w - hero_w) * 0.5),
		y = 24,
		translate_x = tx,
		translate_y = ty,
		scale = scale,
		opacity = opacity,
		z_index = 100 - abs_d * 10,
		abs_delta = abs_d,
		is_active = abs_d == 0,
	}
end

local function render_diffuse_backdrop(
	hero_w: number,
	hero_h: number,
	stage_w: number,
	modal_ctx: any
): ViewNode
	local is_light: boolean = type(modal_ctx) == "table" and modal_ctx.is_light == true
	local backdrop_w = math.floor(hero_w * 0.92)
	local backdrop_h = math.floor(hero_h * 0.82)
	local backdrop_r = math.floor(backdrop_h * 0.5)
	local shadows: { BoxShadowSpec } = if is_light
		then {
			{ x = 0, y = 10, blur = 112, spread = 16, color = "#00000034" },
			{ x = 0, y = 14, blur = 52, spread = 2, color = "#00000020" },
		}
		else {
			{ x = 0, y = 12, blur = 128, spread = 24, color = "#00000078" },
			{ x = 0, y = 16, blur = 64, spread = 4, color = "#00000054" },
		}
	return ui.box({
		key = "theme-carousel-diffuse-backdrop",
		x = math.floor((stage_w - backdrop_w) * 0.5),
		y = math.floor(24 + (hero_h - backdrop_h) * 0.5),
		width = backdrop_w,
		height = backdrop_h,
		radius = backdrop_r,
		shadow = shadows,
		z_index = 1,
	})
end

local function render_filter_pill(state: ThemePickerState, modal_ctx: any): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = type(modal_ctx) == "table" and modal_ctx.reduce_motion == true
	local pill_radius = if corner_radius <= 0 then 0 else 999

	local total = #state.filtered
	local current = if total > 0 then state.selected else 0
	local count_label = string.format("%d / %d", current, total)

	local pill_motion: SpringSpec = if reduce_motion then "none" else "snap"
	local pill_transition: TransitionSpec? = if reduce_motion
		then nil
		else {
			opacity = 0.0,
			offset_y = -8,
			enter_spring = "snap",
			exit_spring = "snap",
		}

	return ui.row({
		key = "theme-filter-pill",
		padding = { v = 8, h = 16 },
		gap = 10,
		align = "center",
		justify = "center",
		bg = "surface.base",
		backdrop_blur = 14,
		radius = pill_radius,
		surface_effects = "panel",
		motion = pill_motion,
		transition = pill_transition,
	}, {
		ui.icon({
			key = "theme-filter-icon",
			glyph = "󰍉",
			size = 14,
			color = "accent.fg",
		}),
		ui.text(state.filter, {
			key = "theme-filter-text",
			font_size = 13,
			font_weight = "medium",
			color = "text.strong",
		}),
		ui.text(count_label, {
			key = "theme-filter-count",
			font_size = 12,
			color = "text.muted",
		}),
	})
end

local function render_dot_rail(count: number, selected: number, modal_ctx: any): ViewNode?
	if count <= 1 then
		return nil
	end
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = type(modal_ctx) == "table" and modal_ctx.reduce_motion == true
	local dot_radius = if corner_radius <= 0 then 0 else 999

	local win_start = 1
	local win_end = count
	if count > MAX_DOTS then
		local half = math.floor(MAX_DOTS / 2)
		win_start = math.clamp(selected - half, 1, count - MAX_DOTS + 1)
		win_end = win_start + MAX_DOTS - 1
	end

	local dot_motion: SpringSpec = if reduce_motion then "none" else "reflow"
	local dots: { ViewNode } = {}
	for i = win_start, win_end do
		if i == selected then
			table.insert(
				dots,
				ui.box({
					key = "theme-dot-active",
					width = 22,
					height = 6,
					radius = dot_radius,
					bg = "surface.accent",
					matched_id = "theme-carousel-dot",
					matched_in_place = true,
					motion = dot_motion,
				})
			)
		else
			table.insert(
				dots,
				ui.box({
					key = "theme-dot:" .. tostring(i),
					width = 6,
					height = 6,
					radius = dot_radius,
					bg = "text.muted",
					opacity = 0.45,
					on_press = ui.action("select_dot", { index = i }),
				})
			)
		end
	end

	return ui.row({
		key = "theme-dot-rail",
		gap = 6,
		align = "center",
		justify = "center",
		padding = { v = 4, h = 8 },
	}, dots)
end

function Carousel.render(state: ThemePickerState, modal_ctx: any): ViewNode
	local hero_w, hero_h, stage_w, stage_h = Carousel.compute_metrics(modal_ctx)
	state.last_hero_w = hero_w

	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local total = #state.filtered

	local stage_children: { ViewNode } = {}
	if total > 0 then
		local selected = math.clamp(state.selected, 1, total)
		local first_idx = math.max(1, selected - VISIBLE_RADIUS)
		local last_idx = math.min(total, selected + VISIBLE_RADIUS)

		for idx = first_idx, last_idx do
			local entry = state.filtered[idx]
			local delta = idx - selected
			local transform = card_transform(delta, hero_w, stage_w)
			local safe_preview = Card.sanitize_local_image_path(entry.preview_path)
			local allow_fallback = safe_preview ~= nil and state.allow_direct_fallback[safe_preview] == true
			table.insert(
				stage_children,
				Card.render(entry, idx, hero_w, hero_h, transform, modal_ctx, allow_fallback)
			)
		end
	else
		local empty_msg = if state.filter ~= "" then "No matching themes" else "No themes found"
		local empty_w = 320
		local empty_h = 110
		table.insert(
			stage_children,
			ui.col({
				key = "theme-empty-state",
				x = math.floor((stage_w - empty_w) * 0.5),
				y = math.floor((stage_h - empty_h) * 0.5),
				width = empty_w,
				height = empty_h,
				padding = { v = 20, h = 24 },
				align = "center",
				justify = "center",
				bg = "surface.base",
				backdrop_blur = 14,
				radius = resolve_radius(corner_radius, 12),
				surface_effects = "panel",
			}, {
				ui.text(empty_msg, {
					key = "theme-empty-label",
					font_size = 15,
					font_weight = "semibold",
					color = "text.strong",
					align = "center",
				}),
			})
		)
	end

	local column_children: { ViewNode } = {}
	if state.filter ~= "" then
		table.insert(column_children, render_filter_pill(state, modal_ctx))
	end

	local stage_el = ui.stack({
		key = "theme-carousel-stage",
		width = stage_w,
		height = stage_h,
		clip = true,
		clip_fade = { 96, 0, 96, 0 },
		z_index = 10,
		on_wheel = "carousel_wheel",
		on_drag = "carousel_drag",
	}, stage_children)

	if state.diffuse_backdrop ~= false and total > 0 then
		table.insert(
			column_children,
			ui.stack({
				key = "theme-carousel-stage-wrap",
				width = stage_w,
				height = stage_h,
			}, {
				render_diffuse_backdrop(hero_w, hero_h, stage_w, modal_ctx),
				stage_el,
			})
		)
	else
		table.insert(column_children, stage_el)
	end

	local dot_rail = render_dot_rail(total, state.selected, modal_ctx)
	if dot_rail ~= nil then
		table.insert(column_children, dot_rail)
	end

	local root_children: { ViewNode } = {
		ui.col({
			key = "theme-picker-layout",
			align = "center",
			justify = "center",
			gap = 12,
		}, column_children),
	}

	if state.confirm_delete ~= nil then
		table.insert(
			root_children,
			ui.box({
				key = "theme-delete-overlay",
				width = stage_w,
				height = stage_h,
				align = "center",
				justify = "center",
				z_index = 190,
			}, {
				Confirm.render(state.confirm_delete, state.confirm_choice, modal_ctx),
			})
		)
	end

	return ui.stack({
		key = "theme-picker-root",
		align = "center",
		justify = "center",
	}, root_children)
end

return Carousel
