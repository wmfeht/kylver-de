--!strict
-- SPDX-License-Identifier: MIT

-- kylver.theme-picker/carousel.luau
-- Frameless 3D depth-cascade coverflow carousel + matched dot rail + on-demand filter pill.

local Card = require("./card")
local Confirm = require("./confirm")

type ThemePickerState = Card.ThemePickerState
type CardTransform = Card.CardTransform

local Carousel = {}

local VISIBLE_RADIUS = 4
local MAX_DOTS = 15
local DOT_TARGET_SIZE = 24
local DOT_MARK_SIZE = 6
local ACTIVE_DOT_W = 22
local ACTIVE_DOT_H = 6
local DOT_GAP = 2
local RAIL_PAD_H = 4
local LAYOUT_GAP = 12
local RAIL_HEIGHT = DOT_TARGET_SIZE

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

local function positive(value: any, fallback: number): number
	return if type(value) == "number" and value > 0 then value else fallback
end

local function compute_metrics(modal_ctx: any)
	local ctx = if type(modal_ctx) == "table" then modal_ctx else {}
	local mon_w = positive(ctx.monitor_width, 1920)
	local mon_h = positive(ctx.monitor_height, 1080)
	local filter_h = 16 + math.ceil(20 * math.max(1, positive(ctx.font_scale, 1)))
	-- Reserve both controls even before typing so narrowing the results never resizes the preview.
	local stage_limit = math.floor(mon_h * 0.85) - filter_h - RAIL_HEIGHT - 2 * LAYOUT_GAP
	local stage_w = math.floor(mon_w * 0.94)
	local hero_w = math.min(math.clamp(math.floor(mon_w * 0.34), 400, 580), math.floor(stage_w * 0.8))
	local natural_h = math.floor(hero_w * 0.68)
	-- Collapse the shadow margins first, keeping twice as much space below as above.
	local inset = math.clamp(math.floor((stage_limit - natural_h) / 3), 8, 24)
	local hero_h = math.max(1, math.min(natural_h, stage_limit - 3 * inset))
	return {
		hero_w = hero_w,
		hero_h = hero_h,
		stage_w = math.min(stage_w, math.floor(hero_w * 2.55)),
		stage_h = hero_h + 3 * inset,
		inset = inset,
		filter_h = filter_h,
	}
end

type Metrics = typeof(compute_metrics(nil))

local function card_transform(delta: number, metrics: Metrics): CardTransform
	local hero_w = metrics.hero_w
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
		x = math.floor((metrics.stage_w - hero_w) * 0.5),
		y = metrics.inset,
		translate_x = tx,
		translate_y = ty,
		scale = scale,
		opacity = opacity,
		z_index = 100 - abs_d * 10,
		abs_delta = abs_d,
		is_active = abs_d == 0,
	}
end

local function render_diffuse_backdrop(metrics: Metrics, modal_ctx: any): ViewNode
	local is_light: boolean = type(modal_ctx) == "table" and modal_ctx.is_light == true
	local backdrop_w = math.floor(metrics.hero_w * 0.92)
	local backdrop_h = math.floor(metrics.hero_h * 0.82)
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
		x = math.floor((metrics.stage_w - backdrop_w) * 0.5),
		y = math.floor(metrics.inset + (metrics.hero_h - backdrop_h) * 0.5),
		width = backdrop_w,
		height = backdrop_h,
		radius = backdrop_r,
		shadow = shadows,
		z_index = 1,
	})
end

local function render_filter_pill(state: ThemePickerState, metrics: Metrics, modal_ctx: any): ViewNode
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
		height = metrics.filter_h,
		max_width = metrics.stage_w,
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
			name = "search",
			size = 14,
			color = "accent.fg",
		}),
		ui.text(state.filter, {
			key = "theme-filter-text",
			max_width = math.max(1, metrics.stage_w - 160),
			ellipsize = true,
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

local function dot_window(count: number, selected: number, max_width: number): (number, number)
	local avail = max_width - 2 * RAIL_PAD_H
	local fit = math.max(1, math.floor((avail + DOT_GAP) / (DOT_TARGET_SIZE + DOT_GAP)))
	local limit = math.min(MAX_DOTS, fit)
	if count <= limit then
		return 1, count
	end
	local half = math.floor(limit / 2)
	local win_start = math.clamp(selected - half, 1, count - limit + 1)
	return win_start, win_start + limit - 1
end

local function render_dot_rail(state: ThemePickerState, metrics: Metrics, modal_ctx: any): ViewNode?
	local count = #state.filtered
	if count <= 1 then
		return nil
	end
	local selected = math.clamp(state.selected, 1, count)
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = type(modal_ctx) == "table" and modal_ctx.reduce_motion == true
	local dot_radius = if corner_radius <= 0 then 0 else 999

	local win_start, win_end = dot_window(count, selected, metrics.stage_w)

	local dot_motion: SpringSpec = if reduce_motion then "none" else "reflow"
	local dots: { ViewNode } = {}
	for i = win_start, win_end do
		if i == selected then
			table.insert(
				dots,
				ui.box({
					key = "theme-dot-active-slot",
					width = DOT_TARGET_SIZE,
					height = DOT_TARGET_SIZE,
					align = "center",
					justify = "center",
				}, {
					ui.box({
						key = "theme-dot-active",
						tooltip = state.filtered[i].name .. ", selected",
						width = ACTIVE_DOT_W,
						height = ACTIVE_DOT_H,
						radius = dot_radius,
						bg = "surface.accent",
						matched_id = "theme-carousel-dot",
						matched_in_place = true,
						motion = dot_motion,
					}),
				})
			)
		else
			table.insert(
				dots,
				ui.box({
					key = "theme-dot:" .. tostring(i),
					tooltip = "Go to " .. state.filtered[i].name .. ", not selected",
					width = DOT_TARGET_SIZE,
					height = DOT_TARGET_SIZE,
					align = "center",
					justify = "center",
					on_press = ui.action("select_dot", { index = i }),
				}, {
					ui.box({
						key = "theme-dot-mark:" .. tostring(i),
						width = DOT_MARK_SIZE,
						height = DOT_MARK_SIZE,
						radius = dot_radius,
						bg = "text.muted",
						opacity = 0.45,
					}),
				})
			)
		end
	end

	return ui.row({
		key = "theme-dot-rail",
		height = RAIL_HEIGHT,
		gap = DOT_GAP,
		align = "center",
		justify = "center",
		padding = { v = 0, h = RAIL_PAD_H },
	}, dots)
end

function Carousel.render(state: ThemePickerState, modal_ctx: any): ViewNode
	local metrics = compute_metrics(modal_ctx)
	local hero_w, hero_h = metrics.hero_w, metrics.hero_h
	local stage_w, stage_h = metrics.stage_w, metrics.stage_h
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
			local transform = card_transform(delta, metrics)
			local safe_preview = Card.sanitize_local_image_path(entry.preview_path)
			local allow_fallback = safe_preview ~= nil and state.allow_direct_fallback[safe_preview] == true
			table.insert(
				stage_children,
				Card.render(entry, idx, hero_w, hero_h, transform, modal_ctx, allow_fallback)
			)
		end
	else
		local empty_msg = if state.filter ~= "" then "No matching themes" else "No themes found"
		local empty_w = math.min(320, hero_w)
		local empty_h = math.min(110, stage_h)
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
		table.insert(column_children, render_filter_pill(state, metrics, modal_ctx))
	end

	local fade = math.min(96, math.floor((stage_w - hero_w) / 2))
	local stage_el = ui.stack({
		key = "theme-carousel-stage",
		width = stage_w,
		height = stage_h,
		clip = true,
		clip_fade = { fade, 0, fade, 0 },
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
				render_diffuse_backdrop(metrics, modal_ctx),
				stage_el,
			})
		)
	else
		table.insert(column_children, stage_el)
	end

	local dot_rail = render_dot_rail(state, metrics, modal_ctx)
	if dot_rail ~= nil then
		table.insert(column_children, dot_rail)
	end

	local root_children: { ViewNode } = {
		ui.col({
			key = "theme-picker-layout",
			align = "center",
			justify = "center",
			gap = LAYOUT_GAP,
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
