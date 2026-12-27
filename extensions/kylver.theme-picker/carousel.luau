--!strict
-- SPDX-License-Identifier: MIT

local Card = require("./card")
local Confirm = require("./confirm")

type ThemePickerState = Card.ThemePickerState
type CardTransform = Card.CardTransform

local Carousel = {}

local VISIBLE_RADIUS = 4
local MAX_DOTS = 15
local DOT_TARGET_SIZE = 24
local DOT_MARK_SIZE = 6
local ACTIVE_DOT_SIZE = 10
local DOT_GAP = 2
local RAIL_PAD_H = 4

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
	local font_scale = math.max(1, positive(ctx.font_scale, 1))
	local compact = mon_h < 460
	local narrow = mon_w < 680
	local show_footer = not (compact and font_scale > 1.8)

	local pad_h = if narrow then 10 else 20
	local pad_top = if compact then 8 else 18
	local pad_bottom = if compact then 8 else 16
	local layout_gap = if compact then 6 else 14
	local nav_btn_w = if narrow then 28 else 48
	local nav_btn_h = if narrow then 44 else 64
	local nav_gap = if narrow then 6 else 12
	local side_chrome = pad_h + nav_btn_w + nav_gap
	local filter_h = (if compact then 12 else 22) + math.ceil(22 * font_scale)
	local rail_h = math.max(DOT_TARGET_SIZE, math.ceil(16 * font_scale))
	local footer_h = if show_footer then math.max(32, math.ceil(26 * font_scale) + 6) else 0
	local sep_h = if show_footer then 1 else 0
	local gap_count = if show_footer then 4 else 2
	local chrome_h = pad_top + pad_bottom + filter_h + rail_h + sep_h + footer_h + gap_count * layout_gap

	local stage_limit = math.floor(mon_h * 0.85) - chrome_h
	local panel_w_max = math.floor(mon_w * 0.94)
	local stage_w_max = math.max(1, panel_w_max - 2 * side_chrome)
	local hero_w = math.min(math.clamp(math.floor(mon_w * 0.34), 400, 580), math.floor(stage_w_max * 0.85))
	local natural_h = math.floor(hero_w * 0.68)
	local inset = math.clamp(math.floor((stage_limit - natural_h) / 2), 10, 20)
	local hero_h = math.max(1, math.min(natural_h, stage_limit - 2 * inset))
	local stage_w = math.min(stage_w_max, math.floor(hero_w * 2.12))
	local panel_w = stage_w + 2 * side_chrome

	return {
		hero_w = hero_w,
		hero_h = hero_h,
		panel_w = panel_w,
		stage_w = stage_w,
		stage_h = hero_h + 2 * inset,
		inner_w = math.max(1, panel_w - 2 * pad_h),
		inset = inset,
		pad_h = pad_h,
		pad_top = pad_top,
		pad_bottom = pad_bottom,
		layout_gap = layout_gap,
		filter_h = filter_h,
		rail_h = rail_h,
		footer_h = footer_h,
		show_footer = show_footer,
		font_scale = font_scale,
		nav_btn_w = nav_btn_w,
		nav_btn_h = nav_btn_h,
		nav_gap = nav_gap,
		nav_icon_size = if narrow then 16 else 20,
	}
end

type Metrics = typeof(compute_metrics(nil))

local function card_transform(delta: number, metrics: Metrics): CardTransform
	local hero_w = metrics.hero_w
	local abs_d = math.abs(delta)
	local sign = if delta < 0 then -1 elseif delta > 0 then 1 else 0

	local tx = 0
	if abs_d == 1 then
		tx = sign * hero_w * 0.58
	elseif abs_d >= 2 then
		tx = sign * (hero_w * 0.58 + (abs_d - 1) * hero_w * 0.32)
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

local function render_search_bar(state: ThemePickerState, metrics: Metrics, modal_ctx: any): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local search_radius = resolve_radius(corner_radius, 8)
	local clear_radius = resolve_radius(corner_radius, 5)
	local has_query = state.filter ~= ""

	local children: { ViewNode } = {
		ui.icon({
			key = "theme-filter-icon",
			name = "search",
			size = math.min(18, math.ceil(15 * metrics.font_scale)),
			color = "text.base",
		}),
	}

	if has_query then
		local text_max_w = math.max(1, metrics.inner_w - 110)
		table.insert(
			children,
			ui.row({
				key = "theme-filter-query-wrap",
				gap = 1,
				align = "center",
			}, {
				ui.text(state.filter, {
					key = "theme-filter-text",
					max_width = text_max_w,
					ellipsize = true,
					font_size = 14,
					font_weight = "medium",
					color = "text.strong",
				}),
				ui.box({
					key = "theme-filter-caret",
					width = 2,
					height = math.ceil(16 * metrics.font_scale),
					bg = "border.focus",
				}),
			})
		)
		table.insert(children, ui.spacer({ flex = 1 }))
		table.insert(
			children,
			ui.box({
				key = "theme-filter-clear",
				width = 28,
				height = 28,
				radius = clear_radius,
				align = "center",
				justify = "center",
				hover_bg = "hover",
				tooltip = "Clear search (Esc)",
				on_press = "clear_filter",
			}, {
				ui.icon({
					name = "close",
					size = 15,
					color = "text.base",
				}),
			})
		)
	else
		table.insert(
			children,
			ui.text("Type to search themes", {
				key = "theme-filter-placeholder",
				flex = 1,
				min_width = 0,
				ellipsize = true,
				font_size = 14,
				color = "text.muted",
			})
		)
	end

	return ui.row({
		key = "theme-filter-pill",
		width = metrics.inner_w,
		height = metrics.filter_h,
		padding = { v = 0, h = 16 },
		gap = 10,
		align = "center",
		bg = "surface.deep",
		border_width = 2,
		border_color = "border.focus",
		radius = search_radius,
	}, children)
end

local function render_nav_button(
	key: string,
	icon_name: string,
	tooltip: string,
	action_id: string,
	enabled: boolean,
	metrics: Metrics,
	corner_radius: number
): ViewNode
	local props: ContainerProps = {
		key = key,
		width = metrics.nav_btn_w,
		height = metrics.nav_btn_h,
		radius = resolve_radius(corner_radius, 8),
		bg = "surface.raised",
		border_width = 1,
		border_color = if enabled then "text.muted" else "border.base",
		opacity = if enabled then 1.0 else 0.45,
		align = "center",
		justify = "center",
	}
	if enabled then
		props.hover_bg = "hover"
		props.tooltip = tooltip
		props.on_press = action_id
	end
	return ui.box(props, {
		ui.icon({
			name = icon_name,
			size = metrics.nav_icon_size,
			color = if enabled then "text.strong" else "text.muted",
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

local function render_dot_rail(state: ThemePickerState, metrics: Metrics, modal_ctx: any): ViewNode
	local count = #state.filtered
	local current = if count > 0 then math.clamp(state.selected, 1, count) else 0
	local count_label = string.format("%d of %d", current, count)
	local count_slot_w = math.min(
		math.floor(metrics.inner_w * 0.25),
		math.max(52, math.ceil((#count_label * 7.5 + 8) * metrics.font_scale))
	)
	local dots_max_w = math.max(DOT_TARGET_SIZE, metrics.inner_w - 2 * count_slot_w - 16)

	local reduce_motion: boolean = type(modal_ctx) == "table" and modal_ctx.reduce_motion == true
	local dot_motion: SpringSpec = if reduce_motion then "none" else "reflow"
	local dots: { ViewNode } = {}

	if count > 0 then
		local win_start, win_end = dot_window(count, current, dots_max_w)
		for i = win_start, win_end do
			if i == current then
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
							width = ACTIVE_DOT_SIZE,
							height = ACTIVE_DOT_SIZE,
							align = "center",
							justify = "center",
							matched_id = "theme-carousel-dot",
							matched_in_place = true,
							motion = dot_motion,
						}, {
							ui.dot({
								diameter = ACTIVE_DOT_SIZE,
								fill = "surface.accent",
							}),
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
						ui.dot({
							key = "theme-dot-mark:" .. tostring(i),
							diameter = DOT_MARK_SIZE,
							fill = "text.muted",
						}),
					})
				)
			end
		end
	end

	return ui.row({
		key = "theme-dot-rail",
		width = metrics.inner_w,
		height = metrics.rail_h,
		align = "center",
		justify = "space-between",
		padding = { v = 0, h = RAIL_PAD_H },
	}, {
		ui.box({ width = count_slot_w, height = 1 }),
		ui.row({
			key = "theme-dots-group",
			flex = 1,
			gap = DOT_GAP,
			align = "center",
			justify = "center",
		}, dots),
		ui.box({
			width = count_slot_w,
			align = "end",
			justify = "center",
		}, {
			ui.text(count_label, {
				key = "theme-count-label",
				font_size = 12,
				color = "text.base",
			}),
		}),
	})
end

local function render_keycap(
	key: string,
	cap_label: string?,
	cap_icon: string?,
	corner_radius: number,
	font_scale: number
): ViewNode
	local child: ViewNode
	if type(cap_icon) == "string" and cap_icon ~= "" then
		child = ui.icon({
			name = cap_icon,
			size = math.min(18, math.ceil(14 * font_scale)),
			color = "text.strong",
		})
	else
		child = ui.text(cap_label or "", {
			font_size = 12,
			font_weight = "medium",
			color = "text.strong",
		})
	end
	return ui.row({
		key = key,
		bg = "surface.deep",
		border_width = 1,
		border_color = "text.muted",
		radius = resolve_radius(corner_radius, 5),
		min_width = math.ceil(28 * font_scale),
		height = math.ceil(26 * font_scale),
		padding = { h = 8, v = 2 },
		align = "center",
		justify = "center",
	}, { child })
end

local function render_footer_hints(state: ThemePickerState, metrics: Metrics, modal_ctx: any): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local total = #state.filtered
	local esc_label = if state.filter ~= "" then "Clear search" else "Cancel"

	return ui.row({
		key = "theme-footer-hints",
		width = metrics.inner_w,
		height = metrics.footer_h,
		align = "center",
		justify = "space-between",
		gap = 12,
	}, {
		ui.row({
			key = "theme-hint-browse",
			align = "center",
			gap = 8,
			opacity = if total > 1 then 1.0 else 0.45,
		}, {
			ui.row({ align = "center", gap = 4 }, {
				render_keycap("theme-key-left", nil, "arrow-left", corner_radius, metrics.font_scale),
				render_keycap("theme-key-right", nil, "arrow-right", corner_radius, metrics.font_scale),
			}),
			ui.text("Browse", {
				font_size = 12,
				color = "text.base",
			}),
		}),
		ui.row({
			key = "theme-hint-apply",
			align = "center",
			gap = 8,
			opacity = if total > 0 then 1.0 else 0.45,
		}, {
			render_keycap("theme-key-enter", "Enter", nil, corner_radius, metrics.font_scale),
			ui.text("Apply", {
				font_size = 12,
				color = "text.base",
			}),
		}),
		ui.row({
			key = "theme-hint-escape",
			align = "center",
			gap = 8,
		}, {
			render_keycap("theme-key-esc", "Esc", nil, corner_radius, metrics.font_scale),
			ui.text(esc_label, {
				font_size = 12,
				color = "text.base",
			}),
		}),
	})
end

local function render_empty_state(state: ThemePickerState, metrics: Metrics, corner_radius: number): ViewNode
	local has_query = state.filter ~= ""
	local empty_msg = if has_query then "No matching themes" else "No themes found"
	local empty_w = math.min(360, math.max(200, metrics.stage_w - 24))
	local empty_h = math.min(148, math.max(96, metrics.stage_h - 16))
	local children: { ViewNode } = {
		ui.text(empty_msg, {
			key = "theme-empty-label",
			font_size = 15,
			font_weight = "semibold",
			color = "text.strong",
			align = "center",
		}),
	}
	if has_query then
		table.insert(
			children,
			ui.text(string.format('No themes match "%s"', state.filter), {
				key = "theme-empty-query",
				max_width = empty_w - 40,
				ellipsize = true,
				font_size = 12,
				color = "text.base",
				align = "center",
			})
		)
		table.insert(
			children,
			ui.button({
				key = "theme-empty-clear",
				label = "Clear search",
				variant = "default",
				border_width = 1,
				border_color = "text.muted",
				on_press = "clear_filter",
			})
		)
	end
	return ui.col({
		key = "theme-empty-state",
		x = math.floor((metrics.stage_w - empty_w) * 0.5),
		y = math.floor((metrics.stage_h - empty_h) * 0.5),
		width = empty_w,
		height = empty_h,
		padding = { v = 16, h = 20 },
		gap = 8,
		align = "center",
		justify = "center",
		bg = "surface.raised",
		border_width = 1,
		border_color = "border.base",
		radius = resolve_radius(corner_radius, 12),
	}, children)
end

function Carousel.render(state: ThemePickerState, modal_ctx: any): ViewNode
	local metrics = compute_metrics(modal_ctx)
	local hero_w, hero_h = metrics.hero_w, metrics.hero_h
	local panel_w = metrics.panel_w
	local stage_w, stage_h = metrics.stage_w, metrics.stage_h
	state.last_hero_w = hero_w

	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local total = #state.filtered
	local selected = if total > 0 then math.clamp(state.selected, 1, total) else 0

	local stage_children: { ViewNode } = {}
	if total > 0 then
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
		table.insert(stage_children, render_empty_state(state, metrics, corner_radius))
	end

	local fade = math.min(40, math.floor((stage_w - hero_w) / 2))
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

	local stage_wrap_children: { ViewNode } = {}
	if state.diffuse_backdrop ~= false and total > 0 then
		table.insert(stage_wrap_children, render_diffuse_backdrop(metrics, modal_ctx))
	end
	table.insert(stage_wrap_children, stage_el)

	local column_children: { ViewNode } = {
		render_search_bar(state, metrics, modal_ctx),
		ui.row({
			key = "theme-carousel-stage-wrap",
			width = metrics.inner_w,
			height = stage_h,
			gap = metrics.nav_gap,
			align = "center",
			justify = "space-between",
		}, {
			render_nav_button(
				"theme-nav-prev",
				"chevron-left",
				"Previous theme",
				"prev_card",
				total > 0 and selected > 1,
				metrics,
				corner_radius
			),
			ui.stack({
				key = "theme-carousel-viewport",
				width = stage_w,
				height = stage_h,
			}, stage_wrap_children),
			render_nav_button(
				"theme-nav-next",
				"chevron-right",
				"Next theme",
				"next_card",
				total > 0 and selected < total,
				metrics,
				corner_radius
			),
		}),
		render_dot_rail(state, metrics, modal_ctx),
	}

	if metrics.show_footer then
		table.insert(
			column_children,
			ui.box({
				key = "theme-footer-sep",
				width = metrics.inner_w,
				height = 1,
				bg = "border.base",
			})
		)
		table.insert(column_children, render_footer_hints(state, metrics, modal_ctx))
	end

	local root_children: { ViewNode } = {
		ui.col({
			key = "theme-picker-layout",
			width = panel_w,
			padding = { top = metrics.pad_top, right = metrics.pad_h, bottom = metrics.pad_bottom, left = metrics.pad_h },
			align = "center",
			justify = "center",
			gap = metrics.layout_gap,
			bg = "surface.base",
			backdrop_blur = 14,
			border_width = 1,
			border_color = "border.base",
			radius = resolve_radius(corner_radius, 14),
			surface_effects = "panel",
		}, column_children),
	}

	if state.confirm_delete ~= nil then
		table.insert(
			root_children,
			ui.box({
				key = "theme-delete-overlay",
				width = panel_w,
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
