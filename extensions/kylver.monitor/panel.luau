--!strict
-- SPDX-License-Identifier: MIT

local LayoutMap = require("layout_map")

type MonitorInfo = LayoutMap.MonitorInfo
type MonitorMode = LayoutMap.MonitorMode

export type OutputBrightness = {
	available: boolean,
	percent: number,
	backend: string,
	device: string?,
}

export type ConnectorBrightness = {
	available: boolean,
	percent: number,
	backend_kind: string?,
	device: string?,
}

export type NightLightState = {
	enabled: boolean,
	active: boolean,
	mode: string,
	effective_kelvin: number,
	target_night_kelvin: number,
	hardware_ctm_active: boolean,
	yielded_outputs: { string },
}

export type BrightnessHold = {
	dragging: boolean,
	percent: number,
	stale_percent: number?,
	emitted_values: { [number]: boolean },
	until_sec: number,
}

export type MonitorState = {
	config: { [string]: any },
	monitors: { MonitorInfo },
	selected_index: number,
	text_size_px: number,
	brightness_available: boolean,
	brightness_percent: number,
	brightness_by_output: { [string]: OutputBrightness },
	brightness_by_connector: { [string]: ConnectorBrightness },
	brightness_holds: { [string]: BrightnessHold },
	night_light_available: boolean,
	night_light_enabled: boolean,
	night_light_temp_k: number,
	night_light: NightLightState,
	mirror: boolean,
	details_expanded: boolean,
	rotate_menu_open: boolean,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	canvas_width: number,
	canvas_height: number,
	drag_session: LayoutMap.DragSession?,
}

local Panel = {}

local CARD_PAD_H = 12
local CARD_PAD_V = 7
local CARD_RADIUS = 8
local CHECK_SLOT_W = 14

Panel.TEXT_SIZE_STOPS = { 9, 10, 11, 12, 14, 16, 20 }
Panel.NIGHT_LIGHT_MIN_K = 2500
Panel.NIGHT_LIGHT_MAX_K = 6500
Panel.NIGHT_LIGHT_STEP_K = 100
Panel.NIGHT_LIGHT_DEFAULT_K = 4000

local SCALE_CANDIDATES: { { label: string, value: number, scale_120: number, num: number, den: number } } = {
	{ label = "1", value = 1.0, scale_120 = 120, num = 1, den = 1 },
	{ label = "1.25", value = 1.25, scale_120 = 150, num = 5, den = 4 },
	{ label = "1.5", value = 1.5, scale_120 = 180, num = 3, den = 2 },
	{ label = "1.6", value = 1.6, scale_120 = 192, num = 8, den = 5 },
	{ label = "2", value = 2.0, scale_120 = 240, num = 2, den = 1 },
	{ label = "3", value = 3.0, scale_120 = 360, num = 3, den = 1 },
	{ label = "4", value = 4.0, scale_120 = 480, num = 4, den = 1 },
}

type ResolutionOption = { label: string, width: number, height: number }

local RESOLUTION_PRESETS: { ResolutionOption } = {
	{ label = "1080p", width = 1920, height = 1080 },
	{ label = "1440p", width = 2560, height = 1440 },
	{ label = "4K", width = 3840, height = 2160 },
	{ label = "5K", width = 5120, height = 2880 },
	{ label = "6K", width = 6016, height = 3384 },
	{ label = "8K", width = 7680, height = 4320 },
}

local ROTATION_OPTIONS: { { transform: number, degrees: number, label: string } } = {
	{ transform = 0, degrees = 0, label = "0° (Landscape)" },
	{ transform = 1, degrees = 90, label = "90° (Portrait)" },
	{ transform = 2, degrees = 180, label = "180° (Flipped)" },
	{ transform = 3, degrees = 270, label = "270° (Portrait Flipped)" },
}

local function format_rate_str(rate: number): string
	local rounded = math.floor(rate * 100 + 0.5) / 100
	local s = string.format("%.2f", rounded)
	s = string.gsub(s, "0+$", "")
	s = string.gsub(s, "%.$", "")
	return s
end

function Panel.is_exact_scale(width: number, height: number, num: number, den: number): boolean
	if width <= 0 or height <= 0 or num <= 0 or den <= 0 then
		return false
	end
	return ((width * den) % num == 0) and ((height * den) % num == 0)
end

function Panel.valid_scales_for(mon: MonitorInfo): { { label: string, value: number, scale_120: number } }
	local out: { { label: string, value: number, scale_120: number } } = {}
	for _, cand in ipairs(SCALE_CANDIDATES) do
		if Panel.is_exact_scale(mon.width, mon.height, cand.num, cand.den) then
			table.insert(out, { label = cand.label, value = cand.value, scale_120 = cand.scale_120 })
		end
	end
	if #out == 0 then
		table.insert(out, { label = "1", value = 1.0, scale_120 = 120 })
	end
	return out
end

function Panel.text_size_to_stop_index(px: number): number
	local best_idx = 4
	local best_diff = math.huge
	for i, stop in ipairs(Panel.TEXT_SIZE_STOPS) do
		local diff = math.abs(stop - px)
		if diff < best_diff then
			best_diff = diff
			best_idx = i
		end
	end
	return best_idx
end

local function resolution_label(w: number, h: number): string
	if h >= 4320 then
		return "8K"
	elseif w >= 6000 then
		return "6K"
	elseif w >= 5120 and h >= 2880 then
		return "5K"
	elseif w >= 5120 and h >= 2160 then
		return "5K2K"
	elseif w >= 3840 and h >= 2160 then
		return "4K"
	end
	for _, preset in ipairs(RESOLUTION_PRESETS) do
		if preset.width == w and preset.height == h then
			return preset.label
		end
	end
	return tostring(h) .. "p"
end

local function larger_resolution_first(a: ResolutionOption, b: ResolutionOption): boolean
	local area_a = a.width * a.height
	local area_b = b.width * b.height
	if area_a ~= area_b then
		return area_a > area_b
	end
	return a.width > b.width
end

local function available_resolutions(mon: MonitorInfo): { ResolutionOption }
	local seen: { [string]: ResolutionOption } = {}
	local all: { ResolutionOption } = {}

	if mon.modes and #mon.modes > 0 then
		for _, mode in ipairs(mon.modes) do
			if mode.width > 0 and mode.height > 0 then
				local key = string.format("%dx%d", mode.width, mode.height)
				if not seen[key] then
					local entry = {
						label = resolution_label(mode.width, mode.height),
						width = mode.width,
						height = mode.height,
					}
					seen[key] = entry
					table.insert(all, entry)
				end
			end
		end
	else
		local curr_key = string.format("%dx%d", mon.width, mon.height)
		local curr_entry = {
			label = resolution_label(mon.width, mon.height),
			width = mon.width,
			height = mon.height,
		}
		seen[curr_key] = curr_entry
		table.insert(all, curr_entry)
		for _, preset in ipairs(RESOLUTION_PRESETS) do
			local key = string.format("%dx%d", preset.width, preset.height)
			if not seen[key] and preset.width <= mon.width then
				local entry = {
					label = preset.label,
					width = preset.width,
					height = preset.height,
				}
				seen[key] = entry
				table.insert(all, entry)
			end
		end
	end

	table.sort(all, larger_resolution_first)

	if #all == 0 then
		return all
	end

	local native_aspect: number
	if mon.width > 0 and mon.height > 0 then
		native_aspect = mon.width / mon.height
	elseif mon.modes and mon.modes[1] and mon.modes[1].width > 0 and mon.modes[1].height > 0 then
		native_aspect = mon.modes[1].width / mon.modes[1].height
	else
		native_aspect = all[1].width / all[1].height
	end

	local out: { ResolutionOption } = {}
	local in_out: { [string]: boolean } = {}
	for _, entry in ipairs(all) do
		local aspect = entry.width / entry.height
		if entry.height >= 1080 and math.abs(aspect - native_aspect) < 0.01 then
			local key = string.format("%dx%d", entry.width, entry.height)
			in_out[key] = true
			table.insert(out, entry)
			if #out >= 5 then
				break
			end
		end
	end

	local cur_key = string.format("%dx%d", mon.width, mon.height)
	if not in_out[cur_key] then
		local cur_entry = seen[cur_key]
			or {
				label = resolution_label(mon.width, mon.height),
				width = mon.width,
				height = mon.height,
			}
		table.insert(out, cur_entry)
		table.sort(out, larger_resolution_first)
	end

	return out
end

export type RefreshOption = {
	hz: number,
	refresh: number,
	refresh_mhz: number,
	rate_str: string,
}

local function available_refresh_rates(mon: MonitorInfo): { RefreshOption }
	local by_whole: { [number]: RefreshOption } = {}
	if mon.modes and #mon.modes > 0 then
		for _, mode in ipairs(mon.modes) do
			if mode.width == mon.width and mode.height == mon.height and mode.refresh >= 59.5 then
				local whole = math.floor(mode.refresh + 0.5)
				local existing = by_whole[whole]
				if existing == nil or mode.refresh > existing.refresh then
					by_whole[whole] = {
						hz = whole,
						refresh = mode.refresh,
						refresh_mhz = mode.refresh_mhz,
						rate_str = mode.rate_str or format_rate_str(mode.refresh),
					}
				end
			end
		end
	end

	local cur_rate = mon.refresh or 60
	local cur_hz = math.floor(cur_rate + 0.5)
	if cur_hz > 0 and by_whole[cur_hz] == nil then
		by_whole[cur_hz] = {
			hz = cur_hz,
			refresh = cur_rate,
			refresh_mhz = mon.refresh_mhz or math.floor(cur_rate * 1000 + 0.5),
			rate_str = format_rate_str(cur_rate),
		}
	end

	local out: { RefreshOption } = {}
	for _, opt in pairs(by_whole) do
		table.insert(out, opt)
	end
	table.sort(out, function(a: RefreshOption, b: RefreshOption)
		return a.hz > b.hz
	end)
	return out
end

local function resolve_brightness_backend(mon: MonitorInfo, entry: OutputBrightness?): string
	if entry ~= nil then
		return entry.backend
	elseif type(mon.brightness_backend) == "string" then
		return mon.brightness_backend
	elseif mon.internal then
		return "sysfs"
	else
		return "ddc-ci"
	end
end

local function clean_display_title(mon: MonitorInfo): string
	local raw = if mon.description and mon.description ~= "" then mon.description else mon.name
	local suffix = " (" .. mon.name .. ")"
	if #raw > #suffix and string.sub(raw, -#suffix) == suffix then
		return string.sub(raw, 1, #raw - #suffix)
	end
	return raw
end

local function display_meta_line(index: number, mon: MonitorInfo, backend: string, avail: boolean): string
	local parts: { string } = { tostring(index), mon.name }
	if avail and backend == "ddc-ci" then
		table.insert(parts, "DDC/CI")
	end
	if mon.enabled == false then
		table.insert(parts, "Off")
	elseif mon.mirror_of ~= nil and mon.mirror_of ~= "" then
		table.insert(parts, "Mirror")
	end
	return table.concat(parts, " · ")
end

local function render_header(inner_width: number): any
	return ui.row({
		key = "monitor_hero",
		width = inner_width,
		height = 26,
		align = "center",
		gap = 8,
	}, {
		ui.icon({
			name = "monitor",
			size = 16,
			color = "accent.fg",
		}),
		ui.text("Displays", {
			key = "monitor_hero_title",
			flex = 1,
			min_width = 0,
			font_size = 14,
			font_weight = "semibold",
			color = "text.strong",
			ellipsize = true,
		}),
		ui.button({
			key = "monitor_settings_btn",
			label = "",
			icon = "settings",
			variant = "ghost",
			width = 28,
			height = 28,
			padding = 0,
			justify = "center",
			a11y_label = "Display settings",
			tooltip = "Open display settings",
			on_press = "open_settings",
		}),
	})
end

local function render_brightness_row(
	state: MonitorState,
	index: number,
	mon: MonitorInfo,
	inner_width: number,
	font_scale: number
): any
	local is_selected = (index == state.selected_index)
	local entry = state.brightness_by_output[mon.name]
	local avail = if entry ~= nil then entry.available else (mon.brightness_available == true)
	local backend = resolve_brightness_backend(mon, entry)
	local min_pct = if backend == "sysfs" then 1 else 0
	local pct = if entry ~= nil
		then math.clamp(math.floor(entry.percent + 0.5), min_pct, 100)
		else math.clamp(math.floor((mon.brightness or 100) + 0.5), min_pct, 100)

	local row_inner_w = math.max(80, inner_width - 2 * CARD_PAD_H)
	local display_title = clean_display_title(mon)
	local meta = display_meta_line(index, mon, backend, avail)
	local info_h = math.max(34, math.floor(34 * font_scale + 0.5))

	local check_slot: any = if is_selected
		then ui.icon({
			key = "selected_check:" .. mon.name,
			name = "check",
			size = CHECK_SLOT_W,
			color = "accent.fg",
		})
		else ui.box({
			width = CHECK_SLOT_W,
			height = CHECK_SLOT_W,
		})

	local info_children: { any } = {
		check_slot,
		ui.col({ flex = 1, min_width = 0, gap = 2 }, {
			ui.text(display_title, {
				key = "display_title:" .. mon.name,
				font_size = 13,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
			ui.text(meta, {
				key = "display_meta:" .. mon.name,
				font_size = 11,
				color = "text.base",
				ellipsize = true,
			}),
		}),
	}
	if avail then
		table.insert(
			info_children,
			ui.text(string.format("%d%%", pct), {
				key = "brightness_value:" .. mon.name,
				font_size = 12,
				color = "text.base",
			})
		)
	end

	local selector = ui.stack({
		key = "display_select_stack:" .. mon.name,
		width = inner_width,
		height = info_h + CARD_PAD_V,
	}, {
		ui.button({
			key = "select_monitor:" .. mon.name,
			label = "",
			variant = "ghost",
			width = inner_width,
			height = info_h + CARD_PAD_V,
			padding = 0,
			radius = 0,
			press_scale = 1.0,
			a11y_label = string.format("Select %s (%s)", display_title, mon.name),
			on_press = ui.action("select_monitor", { index = index }),
		}),
		ui.row({
			x = 0,
			y = 0,
			width = inner_width,
			height = info_h + CARD_PAD_V,
			padding = { top = CARD_PAD_V, right = CARD_PAD_H, bottom = 0, left = CARD_PAD_H },
			align = "center",
			gap = 8,
		}, info_children),
	})

	local row_children: { any } = { selector }
	if avail then
		table.insert(
			row_children,
			ui.box({
				width = inner_width,
				padding = { h = CARD_PAD_H },
			}, {
				ui.slider({
					key = "brightness_slider:" .. mon.name,
					tooltip = "Brightness for " .. mon.name,
					width = row_inner_w,
					min = min_pct,
					max = 100,
					step = 1,
					value = pct,
					on_change = ui.action("output_brightness_change", { output = mon.name }),
					on_commit = ui.action("output_brightness_commit", { output = mon.name }),
				}),
			})
		)
	end

	return ui.col({
		key = "brightness_row:" .. mon.name,
		width = inner_width,
		padding = if avail then { bottom = 5 } else nil,
		gap = 2,
		bg = if is_selected then "accent.bg" else "surface.raised",
	}, row_children)
end

local function render_brightness_section(
	state: MonitorState,
	inner_width: number,
	font_scale: number
): any?
	local any_avail = false
	for _, m in ipairs(state.monitors) do
		local entry = state.brightness_by_output[m.name]
		if (if entry ~= nil then entry.available else (m.brightness_available == true)) then
			any_avail = true
			break
		end
	end
	if #state.monitors == 1 and not any_avail then
		return nil
	end

	local rows: { any } = {}
	for i, m in ipairs(state.monitors) do
		if i > 1 then
			table.insert(rows, ui.separator({ width = inner_width }))
		end
		table.insert(rows, render_brightness_row(state, i, m, inner_width, font_scale))
	end

	return ui.col({
		key = "brightness_section",
		width = inner_width,
		gap = 4,
	}, {
		ui.section_header({ width = inner_width, title = "Brightness" }),
		ui.col({
			key = "brightness_group",
			width = inner_width,
			border_color = "border.subtle",
			border_width = 1,
			radius = CARD_RADIUS,
			clip = true,
		}, rows),
	})
end

local function render_all_displays_section(
	state: MonitorState,
	mon: MonitorInfo,
	inner_width: number
): any
	local card_inner_w = math.max(80, inner_width - 2 * CARD_PAD_H)
	local group_children: { any } = {}

	if state.night_light_available then
		local nl = state.night_light
		local nl_enabled = state.night_light_enabled == true
		local target_k = math.clamp(
			math.floor((state.night_light_temp_k or Panel.NIGHT_LIGHT_DEFAULT_K) + 0.5),
			Panel.NIGHT_LIGHT_MIN_K,
			Panel.NIGHT_LIGHT_MAX_K
		)
		local eff_k = math.clamp(
			math.floor((nl.effective_kelvin or 6500) + 0.5),
			Panel.NIGHT_LIGHT_MIN_K,
			Panel.NIGHT_LIGHT_MAX_K
		)
		local is_yielded = mon.gamma_controlled == true
		if not is_yielded and type(nl.yielded_outputs) == "table" then
			for _, out_name in ipairs(nl.yielded_outputs) do
				if out_name == mon.name then
					is_yielded = true
					break
				end
			end
		end

		local mode_tag = if nl.mode == "auto-solar"
			then "Auto Solar"
			elseif nl.mode == "schedule" then "Scheduled"
			elseif nl_enabled then "Warm"
			else "Off"

		local meta_lines: { any } = {
			ui.text("Night Light", {
				key = "night_light_title",
				font_size = 13,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
		}

		local status_line = if not nl_enabled
			then "Off · 6500 K"
			elseif nl.active and eff_k ~= target_k then string.format("%s · %d K", mode_tag, eff_k)
			elseif not nl.active and (nl.mode == "auto-solar" or nl.mode == "schedule") then mode_tag .. " · Standby"
			else mode_tag

		table.insert(
			meta_lines,
			ui.text(status_line, {
				key = "night_light_mode_label",
				font_size = 11,
				color = "text.base",
				ellipsize = true,
			})
		)
		if is_yielded then
			table.insert(
				meta_lines,
				ui.text("Yielded to gamma client", {
					key = "night_light_yielded_label",
					font_size = 11,
					color = "text.base",
					ellipsize = true,
				})
			)
		end

		local nl_children: { any } = {
			ui.row({
				key = "night_light_header_row",
				width = card_inner_w,
				align = "center",
				gap = 10,
			}, {
				ui.col({ flex = 1, min_width = 0, gap = 2 }, meta_lines),
				ui.toggle({
					key = "night_light_toggle",
					label = "",
					a11y_label = "Night Light",
					width = 34,
					padding = 0,
					gap = 0,
					checked = nl_enabled,
					on_change = "toggle_night_light",
				}),
			}),
		}

		if nl_enabled then
			table.insert(
				nl_children,
				ui.col({ width = card_inner_w, gap = 2 }, {
					ui.row({ width = card_inner_w, align = "center", justify = "space-between" }, {
						ui.text("Warmth", {
							font_size = 12,
							font_weight = "medium",
							color = "text.strong",
						}),
						ui.text(string.format("%d K", target_k), {
							key = "night_light_temp_value",
							font_size = 12,
							color = "text.base",
						}),
					}),
					ui.slider({
						key = "night_light_temp_slider",
						tooltip = "Night Light temperature",
						width = card_inner_w,
						min = Panel.NIGHT_LIGHT_MIN_K,
						max = Panel.NIGHT_LIGHT_MAX_K,
						step = Panel.NIGHT_LIGHT_STEP_K,
						value = target_k,
						on_change = "night_light_temp_change",
						on_commit = "night_light_temp_commit",
					}),
				})
			)
		end

		table.insert(
			group_children,
			ui.col({
				key = "night_light_section",
				width = inner_width,
				padding = { top = CARD_PAD_V, right = CARD_PAD_H, bottom = 5, left = CARD_PAD_H },
				gap = 5,
			}, nl_children)
		)
		table.insert(group_children, ui.separator({ width = inner_width }))
	end

	table.insert(
		group_children,
		ui.col({
			key = "text_size_section",
			width = inner_width,
			padding = { top = CARD_PAD_V, right = CARD_PAD_H, bottom = 5, left = CARD_PAD_H },
			gap = 2,
		}, {
			ui.row({ width = card_inner_w, align = "center", justify = "space-between" }, {
				ui.text("Text size", {
					font_size = 12.5,
					font_weight = "semibold",
					color = "text.strong",
				}),
				ui.text(string.format("%d px", state.text_size_px), {
					key = "text_size_value",
					font_size = 12,
					color = "text.base",
				}),
			}),
			ui.slider({
				key = "text_size_slider",
				tooltip = "Text size",
				width = card_inner_w,
				min = 1,
				max = #Panel.TEXT_SIZE_STOPS,
				step = 1,
				value = Panel.text_size_to_stop_index(state.text_size_px),
				on_change = "text_size_change",
				on_commit = "text_size_commit",
			}),
		})
	)

	return ui.col({
		key = "all_displays_section",
		width = inner_width,
		gap = 4,
	}, {
		ui.section_header({ width = inner_width, title = "All Displays" }),
		ui.col({
			key = "all_displays_group",
			width = inner_width,
			bg = "surface.raised",
			border_color = "border.subtle",
			border_width = 1,
			radius = CARD_RADIUS,
			clip = true,
		}, group_children),
	})
end

local function render_details_disclosure(
	state: MonitorState,
	mon: MonitorInfo,
	inner_width: number,
	font_scale: number
): any
	local expanded = state.details_expanded == true
	local hz_int = math.floor((mon.refresh or 60) + 0.5)
	local summary = string.format("%s · %d×%d · %d Hz", mon.name, mon.width, mon.height, hz_int)
	local row_h = math.max(46, math.floor(46 * font_scale + 0.5))
	local chevron = if expanded then "chevron-down" else "chevron-right"

	return ui.stack({
		key = "display_details_disclosure",
		width = inner_width,
		height = row_h,
	}, {
		ui.button({
			key = "display_details_toggle",
			label = "",
			width = inner_width,
			height = row_h,
			variant = "default",
			bg = "surface.raised",
			border_color = "border.subtle",
			border_width = 1,
			radius = CARD_RADIUS,
			press_scale = 1.0,
			a11y_label = "Display details",
			tooltip = if expanded then "Hide display details" else "Show display details",
			on_press = "toggle_details",
		}),
		ui.row({
			x = 0,
			y = 0,
			width = inner_width,
			height = row_h,
			padding = { v = 8, h = CARD_PAD_H },
			gap = 10,
			align = "center",
		}, {
			ui.icon({
				name = "sliders",
				size = 16,
				color = "text.base",
			}),
			ui.col({ flex = 1, min_width = 0, gap = 2 }, {
				ui.text("Display details", {
					font_size = 13,
					font_weight = "semibold",
					color = "text.strong",
					ellipsize = true,
				}),
				ui.text(summary, {
					key = "display_details_summary",
					font_size = 11,
					color = "text.base",
					ellipsize = true,
				}),
			}),
			ui.icon({
				name = chevron,
				size = 14,
				color = "text.base",
			}),
		}),
	})
end

local function render_details_body(state: MonitorState, mon: MonitorInfo, inner_width: number): any
	local hz_int = math.floor((mon.refresh or 60) + 0.5)
	local children: { any } = {
		ui.row({
			key = "rotation_row",
			width = inner_width,
			align = "center",
			justify = "space-between",
		}, {
			ui.text("Rotation", {
				font_size = 12,
				font_weight = "medium",
				color = "text.strong",
			}),
			ui.button({
				key = "rotate_btn",
				label = string.format("%d°", LayoutMap.rotation_degrees(mon.transform)),
				variant = "pill",
				font_size = 11,
				padding = { h = 10 },
				tooltip = "Rotation (r)",
				on_press = "toggle_rotate_menu",
			}),
		}),
	}

	if state.rotate_menu_open then
		local rot_rows: { any } = {}
		local cur_t = (mon.transform or 0) % 4
		for _, opt in ipairs(ROTATION_OPTIONS) do
			table.insert(
				rot_rows,
				ui.menu_row({
					key = "rotate:" .. tostring(opt.transform),
					label = opt.label,
					checked = (cur_t == opt.transform),
					on_press = ui.action("set_rotation", {
						monitor = mon.name,
						transform = opt.transform,
						degrees = opt.degrees,
					}),
				})
			)
		end
		table.insert(
			children,
			ui.col({
				key = "rotation_menu",
				width = inner_width,
				padding = 6,
				gap = 2,
				bg = "surface.raised",
				border_color = "accent",
				border_width = 1,
				radius = 6,
			}, rot_rows)
		)
	end

	local valid_scales = Panel.valid_scales_for(mon)
	local scale_gap = 6
	local scale_w = (inner_width - scale_gap * (#valid_scales - 1)) / #valid_scales
	local scale_btns: { any } = {}
	for _, sc in ipairs(valid_scales) do
		local is_active = math.abs((mon.scale or 1) - sc.value) < 0.01
		table.insert(
			scale_btns,
			ui.button({
				key = "scale:" .. sc.label,
				label = sc.label .. "×",
				variant = "pill",
				width = scale_w,
				font_size = 11,
				padding = { h = 4 },
				active = is_active,
				on_press = ui.action("set_scale", {
					monitor = mon.name,
					scale = sc.value,
					scale_120 = sc.scale_120,
				}),
			})
		)
	end
	table.insert(children, ui.section_header({ width = inner_width, title = "Scale" }))
	table.insert(children, ui.row({ key = "scale_pills", width = inner_width, gap = scale_gap }, scale_btns))

	local resolutions = available_resolutions(mon)
	if #resolutions > 0 then
		local res_gap = 6
		local res_w = (inner_width - res_gap * (#resolutions - 1)) / #resolutions
		local res_btns: { any } = {}
		for _, res in ipairs(resolutions) do
			local is_active = (mon.width == res.width and mon.height == res.height)
			table.insert(
				res_btns,
				ui.button({
					key = string.format("res:%dx%d", res.width, res.height),
					label = res.label,
					variant = "pill",
					width = res_w,
					font_size = 11,
					padding = { h = 4 },
					active = is_active,
					on_press = ui.action("set_resolution", {
						monitor = mon.name,
						width = res.width,
						height = res.height,
					}),
				})
			)
		end
		table.insert(
			children,
			ui.section_header({
				width = inner_width,
				title = "Resolution",
				trailing = ui.text(string.format("%d×%d", mon.width, mon.height), { font_size = 11, color = "text.base" }),
			})
		)
		table.insert(children, ui.row({ key = "resolution_pills", width = inner_width, gap = res_gap }, res_btns))
	end

	local refresh_opts = available_refresh_rates(mon)
	if #refresh_opts > 0 then
		local hz_gap = 6
		local hz_w = (inner_width - hz_gap * (#refresh_opts - 1)) / #refresh_opts
		local hz_btns: { any } = {}
		for _, opt in ipairs(refresh_opts) do
			local is_active = (hz_int == opt.hz)
			table.insert(
				hz_btns,
				ui.button({
					key = "hz:" .. tostring(opt.hz),
					label = tostring(opt.hz) .. " Hz",
					variant = "pill",
					width = hz_w,
					font_size = 11,
					padding = { h = 4 },
					active = is_active,
					on_press = ui.action("set_refresh", {
						monitor = mon.name,
						width = mon.width,
						height = mon.height,
						refresh = opt.refresh,
						refresh_mhz = opt.refresh_mhz,
					}),
				})
			)
		end
		table.insert(
			children,
			ui.section_header({
				width = inner_width,
				title = "Refresh Rate",
				trailing = ui.text(string.format("%d Hz", hz_int), { font_size = 11, color = "text.base" }),
			})
		)
		table.insert(children, ui.row({ key = "refresh_pills", width = inner_width, gap = hz_gap }, hz_btns))
	end

	if #state.monitors > 1 then
		local enabled_independent = 0
		for _, m in ipairs(state.monitors) do
			if m.enabled ~= false and (m.mirror_of == nil or m.mirror_of == "") then
				enabled_independent += 1
			end
		end
		local can_toggle_head = (mon.enabled == false)
			or (mon.mirror_of ~= nil and mon.mirror_of ~= "")
			or (enabled_independent > 1)
		local head_desc = if mon.enabled == false
			then "Output head is disabled"
			elseif not can_toggle_head then "Primary active display"
			else "Active in desktop layout"

		table.insert(
			children,
			ui.toggle({
				key = "monitor_enabled:" .. mon.name,
				width = inner_width,
				label = "Display Enabled",
				description = head_desc,
				checked = (mon.enabled ~= false),
				disabled = not can_toggle_head,
				on_change = "set_monitor_enabled",
			})
		)
		table.insert(
			children,
			ui.segmented({
				key = "mirror_extend_toggle",
				width = inner_width,
				selected = if state.mirror then "mirror" else "extend",
				options = {
					{ value = "extend", label = "Extend" },
					{ value = "mirror", label = "Mirror" },
				},
				on_change = "set_mirror_mode",
			})
		)
	end

	table.insert(
		children,
		ui.section_header({
			width = inner_width,
			title = "Arrangement",
			trailing = ui.text("Ctrl+hjkl · r rotate", { font_size = 10, color = "text.base" }),
		})
	)
	table.insert(
		children,
		LayoutMap.render(state.monitors, state.selected_index, inner_width, state.canvas_height, state.mirror)
	)

	return ui.col({
		key = "display_details_body",
		width = inner_width,
		gap = 10,
	}, children)
end

function Panel.render(state: MonitorState, panel_ctx: any): any
	local mon = state.monitors[state.selected_index] or state.monitors[1]
	local inner_width = if panel_ctx and panel_ctx.width and panel_ctx.width > 0 then panel_ctx.width else 336
	local font_scale = if panel_ctx and type(panel_ctx.font_scale) == "number" and panel_ctx.font_scale > 0
		then math.clamp(panel_ctx.font_scale, 0.5, 2.5)
		else 1.0
	state.canvas_width = inner_width

	if mon == nil then
		return ui.col({
			key = "monitor_panel_empty",
			width = inner_width,
			gap = 10,
			on_key = "panel_key",
		}, {
			render_header(inner_width),
			ui.separator({ width = inner_width }),
			ui.panel_hero({
				icon = "monitor",
				icon_size = 24,
				title = "No displays detected",
				subtitle = "Waiting for compositor output",
			}),
		})
	end

	local children: { any } = {
		render_header(inner_width),
		ui.separator({ width = inner_width }),
	}

	local brightness_section = render_brightness_section(state, inner_width, font_scale)
	if brightness_section ~= nil then
		table.insert(children, brightness_section)
	end

	table.insert(children, render_all_displays_section(state, mon, inner_width))
	table.insert(children, render_details_disclosure(state, mon, inner_width, font_scale))

	if state.details_expanded then
		table.insert(children, render_details_body(state, mon, inner_width))
	end

	return ui.col({
		key = "monitor_panel_root",
		width = inner_width,
		gap = 7,
		on_key = "panel_key",
	}, children)
end

return Panel
