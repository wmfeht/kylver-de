--!strict
-- SPDX-License-Identifier: MIT

local Card = require("./card")

type WallpaperPickerState = Card.WallpaperPickerState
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
local RAIL_HEIGHT = DOT_TARGET_SIZE
local RAIL_GAP = 12

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

local function positive(value: any, fallback: number): number
	return if type(value) == "number" and value > 0 then value else fallback
end

local function compute_metrics(mon_w: number, mon_h: number, has_rail: boolean, extra_h: number)
	-- Match the frameless modal envelope and leave a visible strip of each neighbour.
	local max_w = math.floor(mon_w * 0.94)
	local max_h = math.floor(mon_h * 0.85) - (if has_rail then RAIL_GAP + RAIL_HEIGHT else 0) - extra_h
	local preferred_w = math.clamp(mon_w * 0.40, 440, 660)
	-- Collapse the shadow margins to 8px above and 16px below before scaling down.
	local hero_w = math.max(1, math.floor(math.min(preferred_w, max_w * 0.8, (max_h - 24) * 16 / 9)))
	local hero_h = math.round(hero_w * 9 / 16)
	local inset = math.clamp(math.floor((max_h - hero_h) / 3), 8, 24)
	return {
		hero_w = hero_w,
		hero_h = hero_h,
		stage_w = math.min(max_w, math.floor(hero_w * 2.55)),
		stage_h = hero_h + 3 * inset,
		inset = inset,
	}
end

type Metrics = typeof(compute_metrics(1920, 1080, true, 0))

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

local function render_diffuse_backdrop(metrics: Metrics, modal_ctx: any): any
	local is_light: boolean = modal_ctx.is_light == true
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
		key = "wp-carousel-diffuse-backdrop",
		x = math.floor((metrics.stage_w - backdrop_w) * 0.5),
		y = math.floor(metrics.inset + (metrics.hero_h - backdrop_h) * 0.5),
		width = backdrop_w,
		height = backdrop_h,
		radius = backdrop_r,
		shadow = shadows,
		z_index = 1,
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

local function render_dot_rail(state: WallpaperPickerState, selected: number, stage_w: number, modal_ctx: any): any?
	local count = #state.wallpapers
	if count <= 1 then
		return nil
	end
	local corner_radius: number = if type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 10
	local reduce_motion: boolean = modal_ctx.reduce_motion == true
	local dot_radius = if corner_radius <= 0 then 0 else 999

	local win_start, win_end = dot_window(count, selected, stage_w)

	local dots: { any } = {}
	for i = win_start, win_end do
		local entry = state.wallpapers[i]
		local description = Card.description(entry, i, count, i == selected, Card.is_applied(state, entry))
		if i == selected then
			table.insert(
				dots,
				ui.box({
					key = "wp-dot-active-slot",
					width = DOT_TARGET_SIZE,
					height = DOT_TARGET_SIZE,
					align = "center",
					justify = "center",
				}, {
					ui.box({
						key = "wp-dot-active",
						tooltip = description,
						width = ACTIVE_DOT_W,
						height = ACTIVE_DOT_H,
						radius = dot_radius,
						bg = "surface.accent",
						matched_id = "wp-carousel-dot",
						matched_in_place = true,
						motion = if reduce_motion then "none" else "reflow",
					}),
				})
			)
		else
			table.insert(
				dots,
				ui.box({
					key = "wp-dot:" .. tostring(i),
					tooltip = "Go to " .. description,
					width = DOT_TARGET_SIZE,
					height = DOT_TARGET_SIZE,
					align = "center",
					justify = "center",
					on_press = ui.action("select_dot", { index = i }),
				}, {
					ui.box({
						key = "wp-dot-mark:" .. tostring(i),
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
		key = "wp-dot-rail",
		height = RAIL_HEIGHT,
		gap = DOT_GAP,
		align = "center",
		justify = "center",
		padding = { v = 0, h = RAIL_PAD_H },
	}, dots)
end

local MODE_OPTIONS = {
	{ id = "same", label = "Same" },
	{ id = "per-monitor", label = "Per Monitor" },
	{ id = "span", label = "Span" },
}

local function render_pill_button(
	key: string,
	label: string,
	active: boolean,
	action_id: string,
	payload: any,
	corner_radius: number
): any
	local pill_radius = if corner_radius <= 0 then 0 else 999
	return ui.box({
		key = key,
		padding = { v = 5, h = 12 },
		radius = pill_radius,
		bg = if active then "surface.accent" else "surface.raised",
		border = if active then nil else { width = 1, color = "border.subtle" },
		on_press = ui.action(action_id, payload),
	}, {
		ui.text(label, {
			font_size = 12,
			font_weight = if active then "semibold" else "normal",
			color = if active then "surface.base" else "text.base",
			align = "center",
		}),
	})
end

local function build_library_action_pills(state: WallpaperPickerState, corner_radius: number): { any }
	local pills: { any } = {}
	if state.can_choose_image then
		table.insert(
			pills,
			render_pill_button(
				"wp-action:choose-image",
				"Choose Image",
				false,
				"choose_image",
				nil,
				corner_radius
			)
		)
	end
	if state.can_open_folder then
		table.insert(
			pills,
			render_pill_button(
				"wp-action:open-folder",
				"Open Folder",
				false,
				"open_folder",
				nil,
				corner_radius
			)
		)
	end
	return pills
end

local function output_strip_kind(state: WallpaperPickerState): string
	if state.mode ~= "per-monitor" then
		return "none"
	end
	if #state.outputs >= 1 then
		return "selector"
	end
	if not state.outputs_available and type(state.fallback_output) == "string" and state.fallback_output ~= "" then
		return "selector_unavailable"
	end
	return "unavailable"
end

local function output_strip_extra_height(kind: string): number
	if kind == "selector" then
		return 42
	elseif kind == "selector_unavailable" then
		return 72
	elseif kind == "unavailable" then
		return 30
	end
	return 0
end

local function render_output_selector_row(names: { string }, active_target: string?, corner_radius: number): any
	local out_pills: { any } = {
		render_pill_button(
			"wp-target:all",
			"All",
			active_target == "all",
			"set_target_output",
			{ output = "all" },
			corner_radius
		),
	}
	for _, name in ipairs(names) do
		table.insert(
			out_pills,
			render_pill_button(
				"wp-target:" .. name,
				name,
				active_target == name,
				"set_target_output",
				{ output = name },
				corner_radius
			)
		)
	end
	return ui.row({
		key = "wp-output-selector",
		gap = 6,
		align = "center",
		justify = "center",
		padding = { v = 4, h = 8 },
		radius = resolve_radius(corner_radius, 12),
		bg = "surface.base",
		surface_effects = "panel",
	}, out_pills)
end

local function render_output_unavailable_note(message: string, corner_radius: number): any
	return ui.row({
		key = "wp-output-unavailable",
		align = "center",
		justify = "center",
		padding = { v = 4, h = 10 },
		radius = resolve_radius(corner_radius, 10),
		bg = "surface.base",
		surface_effects = "panel",
	}, {
		ui.text(message, {
			font_size = 11,
			color = "text.muted",
			align = "center",
		}),
	})
end

local function render_mode_controls(state: WallpaperPickerState, modal_ctx: any, mon_w: number): any?
	local corner_radius: number = if type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 10
	local mode_pills: { any } = {}
	for _, opt in ipairs(MODE_OPTIONS) do
		table.insert(
			mode_pills,
			render_pill_button(
				"wp-mode:" .. opt.id,
				opt.label,
				state.mode == opt.id,
				"set_mode",
				{ mode = opt.id },
				corner_radius
			)
		)
	end
	local mode_row = ui.row({
		key = "wp-mode-switch",
		gap = 6,
		align = "center",
		justify = "center",
		padding = { v = 4, h = 8 },
		radius = resolve_radius(corner_radius, 12),
		bg = "surface.base",
		surface_effects = "panel",
	}, mode_pills)

	local action_pills = build_library_action_pills(state, corner_radius)
	local rows: { any } = {}
	if #action_pills > 0 then
		local action_row = ui.row({
			key = "wp-library-actions",
			gap = 6,
			align = "center",
			justify = "center",
			padding = { v = 4, h = 8 },
			radius = resolve_radius(corner_radius, 12),
			bg = "surface.base",
			surface_effects = "panel",
		}, action_pills)
		if mon_w >= 600 then
			table.insert(
				rows,
				ui.row({
					key = "wp-controls-bar",
					gap = 8,
					align = "center",
					justify = "center",
				}, { mode_row, action_row })
			)
		else
			table.insert(rows, mode_row)
			table.insert(rows, action_row)
		end
	else
		table.insert(rows, mode_row)
	end

	local strip_kind = output_strip_kind(state)
	if strip_kind == "selector" then
		local names: { string } = {}
		for _, out in ipairs(state.outputs) do
			table.insert(names, out.name)
		end
		table.insert(rows, render_output_selector_row(names, state.target_output, corner_radius))
	elseif strip_kind == "selector_unavailable" and state.fallback_output ~= nil then
		table.insert(
			rows,
			render_output_selector_row({ state.fallback_output }, state.target_output, corner_radius)
		)
		table.insert(rows, render_output_unavailable_note("Output list unavailable", corner_radius))
	elseif strip_kind == "unavailable" then
		local note = if state.outputs_available
			then "No independent displays available — changes apply to all displays."
			else "Output list unavailable — changes apply to all displays."
		table.insert(rows, render_output_unavailable_note(note, corner_radius))
	end

	return ui.col({
		key = "wp-mode-controls",
		align = "center",
		justify = "center",
		gap = 6,
	}, rows)
end

local DEFAULT_WALLPAPER_DIR_HINT = "~/.config/kylver/wallpapers"

local function empty_state_copy(can_choose: boolean, can_open: boolean): (string, string)
	if not can_choose and not can_open then
		return "No wallpaper folders configured",
			"File actions unavailable. Add an image to this folder and reopen the picker."
	elseif can_choose and can_open then
		return "Wallpaper folder is empty", "Choose an image or add one to this folder."
	elseif can_open then
		return "Wallpaper folder is empty",
			"Image picker unavailable. Open this folder to add an image, or add one and reopen the picker."
	else
		return "Wallpaper folder is empty",
			"Folder opening unavailable. Choose an image to add it to your wallpaper folder."
	end
end

local function build_empty_footer_buttons(can_choose: boolean, can_open: boolean): { any }
	local buttons: { any } = {
		ui.button({
			key = "wp-empty-close",
			label = "Close",
			variant = "default",
			bg = "surface.base",
			color = "text.strong",
			border_width = 1,
			border_color = "text.muted",
			min_width = 68,
			on_press = "close_picker",
		}),
	}
	if can_open then
		local open_primary = not can_choose
		table.insert(
			buttons,
			ui.button({
				key = "wp-empty-open-folder",
				label = "Open Folder",
				icon = "folder-open",
				variant = if open_primary then "primary" else "default",
				bg = if open_primary then "surface.accent" else "surface.base",
				color = if open_primary then "text.inverse" else "text.strong",
				border_width = if open_primary then nil else 1,
				border_color = if open_primary then nil else "text.muted",
				on_press = "open_folder",
			})
		)
	end
	if can_choose then
		table.insert(
			buttons,
			ui.button({
				key = "wp-empty-choose",
				label = "Choose Image",
				icon = "image-plus",
				variant = "primary",
				bg = "surface.accent",
				color = "text.inverse",
				on_press = "choose_image",
			})
		)
	end
	return buttons
end

local function render_empty_state(state: WallpaperPickerState, modal_ctx: any, mon_w: number): any
	local corner_radius: number = if type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 10
	local font_scale = positive(modal_ctx.font_scale, 1.0)
	local can_choose = state.can_choose_image
	local can_open = state.can_open_folder
	local title, copy = empty_state_copy(can_choose, can_open)
	local hint_dirs = if #state.user_wallpaper_dirs > 0
		then state.user_wallpaper_dirs
		else state.wallpaper_dirs
	local hint_text = if #hint_dirs > 0
		then table.concat(hint_dirs, "\n")
		else DEFAULT_WALLPAPER_DIR_HINT
	local max_card_w = math.floor(mon_w * 0.94)
	local card_w = math.min(math.round(440 * math.max(1.0, font_scale)), max_card_w)

	local body = ui.col({
		key = "wp-empty-body",
		padding = { top = 19, right = 21, bottom = 18, left = 21 },
		gap = 14,
		align = "stretch",
	}, {
		ui.col({
			key = "wp-empty-header",
			gap = 6,
			align = "stretch",
		}, {
			ui.text(title, {
				key = "wp-empty-label",
				font_size = 15,
				font_weight = "bold",
				color = "text.strong",
				align = "left",
				wrap = true,
			}),
			ui.text(copy, {
				key = "wp-empty-copy",
				wrap = true,
				font_size = 13,
				color = "text.base",
				align = "left",
			}),
		}),
		ui.row({
			key = "wp-empty-path-box",
			bg = "surface.deep",
			border_width = 1,
			border_color = "text.muted",
			radius = resolve_radius(corner_radius, 8),
			padding = { v = 10, h = 12 },
			gap = 8,
			align = "center",
		}, {
			ui.icon({
				key = "wp-empty-path-icon",
				name = "folder",
				size = 16,
				color = "text.muted",
			}),
			ui.text(hint_text, {
				key = "wp-empty-hint",
				wrap = true,
				flex = 1,
				min_width = 0,
				font_size = 13,
				color = "text.base",
				align = "left",
			}),
		}),
	})

	local card_r = resolve_radius(corner_radius, 12)
	local footer_r = math.max(0, card_r - 1)
	local footer_buttons = build_empty_footer_buttons(can_choose, can_open)
	local min_row_w = (if #footer_buttons == 3 then 390 elseif #footer_buttons == 2 then 250 else 110) * font_scale
		+ 36
	local footer = if card_w >= min_row_w
		then ui.row({
			key = "wp-empty-actions",
			bg = "surface.bar",
			corners = { 0, 0, footer_r, footer_r },
			padding = { top = 12, right = 17, bottom = 11, left = 17 },
			gap = 8,
			align = "center",
			justify = "end",
		}, footer_buttons)
		else ui.col({
			key = "wp-empty-actions",
			bg = "surface.bar",
			corners = { 0, 0, footer_r, footer_r },
			padding = { top = 12, right = 17, bottom = 11, left = 17 },
			gap = 8,
			align = "end",
		}, footer_buttons)

	return ui.col({
		key = "wp-empty-state",
		width = card_w,
		max_width = max_card_w,
		padding = 1,
		align = "stretch",
		bg = "surface.base",
		border_width = 1,
		border_color = "text.muted",
		backdrop_blur = 14,
		radius = card_r,
		surface_effects = "panel",
	}, {
		body,
		ui.box({
			key = "wp-empty-divider",
			height = 1,
			bg = "border.base",
		}),
		footer,
	})
end

function Carousel.render(state: WallpaperPickerState, modal_ctx: any): any
	local mon_w = positive(modal_ctx.monitor_width, 1920)
	local total = #state.wallpapers

	if total == 0 then
		return render_empty_state(state, modal_ctx, mon_w)
	end

	local output_extra_h = output_strip_extra_height(output_strip_kind(state))
	local has_stacked_actions = mon_w < 600 and (state.can_choose_image or state.can_open_folder)
	local mode_extra_h = RAIL_GAP
		+ 36
		+ output_extra_h
		+ (if has_stacked_actions then 42 else 0)
	local metrics = compute_metrics(mon_w, positive(modal_ctx.monitor_height, 1080), total > 1, mode_extra_h)
	local hero_w, hero_h = metrics.hero_w, metrics.hero_h
	local stage_w, stage_h = metrics.stage_w, metrics.stage_h
	state.last_hero_w = hero_w
	local selected = math.clamp(state.selected, 1, total)
	local first_idx = math.max(1, selected - VISIBLE_RADIUS)
	local last_idx = math.min(total, selected + VISIBLE_RADIUS)

	local stage_children: { any } = {}
	for idx = first_idx, last_idx do
		local transform = card_transform(idx - selected, metrics)
		table.insert(stage_children, Card.render(state, idx, hero_w, hero_h, transform, modal_ctx))
	end

	-- Fade the side cards only, even when the selected wallpaper fills the stage.
	local fade = math.max(0, math.min(96, math.floor((stage_w - hero_w) / 2)))
	local stage_el = ui.stack({
		key = "wp-carousel-stage",
		width = stage_w,
		height = stage_h,
		clip = true,
		clip_fade = { fade, 0, fade, 0 },
		z_index = 10,
		on_wheel = "carousel_wheel",
		on_drag = "carousel_drag",
	}, stage_children)

	local stage_slot = if state.diffuse_backdrop ~= false
		then ui.stack({
			key = "wp-carousel-stage-wrap",
			width = stage_w,
			height = stage_h,
		}, {
			render_diffuse_backdrop(metrics, modal_ctx),
			stage_el,
		})
		else stage_el

	local column_children: { any } = {
		stage_slot,
	}

	local dot_rail = render_dot_rail(state, selected, stage_w, modal_ctx)
	if dot_rail ~= nil then
		table.insert(column_children, dot_rail)
	end

	local mode_controls = render_mode_controls(state, modal_ctx, mon_w)
	if mode_controls ~= nil then
		table.insert(column_children, mode_controls)
	end

	return ui.col({
		key = "wp-picker-root",
		align = "center",
		justify = "center",
		gap = RAIL_GAP,
	}, column_children)
end

return Carousel
