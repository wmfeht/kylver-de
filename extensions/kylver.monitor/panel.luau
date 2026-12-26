--!strict
-- SPDX-License-Identifier: MIT

-- kylver.monitor popup panel builder mirroring RuneShell's omarchy.monitor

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
	rotate_menu_open: boolean,
	panel_open: boolean,
	canvas_width: number,
	canvas_height: number,
	drag_session: LayoutMap.DragSession?,
}

local Panel = {}

local SECTION_INSET = 8

Panel.TEXT_SIZE_STOPS = { 9, 10, 11, 12, 14, 16, 20 }
Panel.NIGHT_LIGHT_MIN_K = 2500
Panel.NIGHT_LIGHT_MAX_K = 6500
Panel.NIGHT_LIGHT_STEP_K = 100
Panel.NIGHT_LIGHT_DEFAULT_K = 4000

local NIGHT_LIGHT_TICKS: { SliderTick } = {
	{ value = 3000, label = "3000K" },
	{ value = 4000, label = "4000K" },
	{ value = 5000, label = "5000K" },
	{ value = 6500, label = "6500K" },
}

local NIGHT_LIGHT_PRESETS: { { label: string, kelvin: number } } = {
	{ label = "Warm 3500K", kelvin = 3500 },
	{ label = "Balanced 4500K", kelvin = 4500 },
	{ label = "Day 6500K", kelvin = 6500 },
}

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

local function compute_ppi(mon: MonitorInfo): number?
	if mon.ppi and mon.ppi > 0 then
		return math.floor(mon.ppi + 0.5)
	end
	if mon.width_mm and mon.height_mm and mon.width_mm > 0 and mon.height_mm > 0 and mon.width > 0 and mon.height > 0 then
		local across = mon.width / (mon.width_mm / 25.4)
		local down = mon.height / (mon.height_mm / 25.4)
		local max_axis = math.max(across, down)
		if max_axis > 0 and math.abs(across - down) / max_axis <= 0.1 then
			local ppi = math.floor((across + down) / 2 + 0.5)
			if ppi >= 50 and ppi <= 600 then
				return ppi
			end
		end
	end
	return nil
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

function Panel.render(state: MonitorState, panel_ctx: any): any
	local mon = state.monitors[state.selected_index] or state.monitors[1]
	local inner_width = if panel_ctx and panel_ctx.width and panel_ctx.width > 0 then panel_ctx.width else 336
	local section_width = math.max(0, inner_width - 2 * SECTION_INSET)
	state.canvas_width = inner_width

	if mon == nil then
		return ui.col({
			key = "monitor_panel_empty",
			width = inner_width,
			gap = 10,
			on_key = "panel_key",
		}, {
			ui.panel_hero({
				icon = "󰍹",
				icon_size = 24,
				title = "No displays detected",
				subtitle = "Waiting for compositor output",
			}),
		})
	end

	local hero_icon = if mon.internal then "󰌢" else "󰍹"
	local title = if mon.description and mon.description ~= "" then mon.description else mon.name
	local ppi = compute_ppi(mon)
	local hz_int = math.floor((mon.refresh or 60) + 0.5)
	local subtitle = if ppi
		then string.format("%d×%d · %d Hz · %d ppi", mon.width, mon.height, hz_int, ppi)
		else string.format("%d×%d · %d Hz", mon.width, mon.height, hz_int)

	local children: { any } = {
		ui.row({
			key = "monitor_hero",
			width = inner_width,
			align = "center",
			gap = 8,
		}, {
			ui.box({
				key = "monitor_hero_badge",
				width = 38,
				height = 38,
				align = "center",
				justify = "center",
				radius = 6,
				bg = "accent.bg",
				border_color = "accent",
				border_width = 1,
			}, {
				ui.icon({ glyph = hero_icon, size = 18, color = "accent.fg" }),
			}),
			ui.col({ flex = 1, min_width = 0, gap = 2 }, {
				ui.text(title, {
					key = "monitor_hero_title",
					font_size = 14,
					font_weight = "semibold",
					color = "text.strong",
					ellipsize = true,
				}),
				ui.text(subtitle, {
					key = "monitor_hero_subtitle",
					font_size = 11,
					color = "text.muted",
					ellipsize = true,
				}),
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

	-- Multi-display switcher
	if #state.monitors > 1 then
		local switcher_gap = 6
		local switcher_w = (inner_width - switcher_gap * (#state.monitors - 1)) / #state.monitors
		local switcher_btns: { any } = {}
		for i, m in ipairs(state.monitors) do
			local suffix = if m.enabled == false then " (Off)" else ""
			table.insert(
				switcher_btns,
				ui.button({
					key = "select_monitor:" .. m.name,
					label = string.format("%d · %s%s", i, m.name, suffix),
					icon = if m.internal then "󰌢" else "󰍹",
					variant = "pill",
					width = switcher_w,
					font_size = 11,
					padding = { h = 6 },
					active = (i == state.selected_index),
					on_press = ui.action("select_monitor", { index = i }),
				})
			)
		end
		table.insert(
			children,
			ui.row({ key = "monitor_switcher", width = inner_width, gap = switcher_gap }, switcher_btns)
		)
	end

	-- Per-monitor Brightness slider (reading brightness_by_output[selected.name]; hidden when unavailable)
	local sel_entry = state.brightness_by_output[mon.name]
	local sel_bright_avail = if sel_entry ~= nil then sel_entry.available else (mon.brightness_available == true)
	local sel_backend = resolve_brightness_backend(mon, sel_entry)
	local sel_min_pct = if sel_backend == "sysfs" then 1 else 0
	local sel_bright_pct = if sel_entry ~= nil
		then math.clamp(math.floor(sel_entry.percent + 0.5), sel_min_pct, 100)
		else math.clamp(math.floor((mon.brightness or 100) + 0.5), sel_min_pct, 100)

	if sel_bright_avail then
		local header_left: any
		if sel_backend == "ddc-ci" then
			header_left = ui.text("Brightness · DDC/CI", { font_size = 11, font_weight = "medium" })
		elseif sel_backend == "sysfs" then
			header_left = ui.row({ align = "center", gap = 6 }, {
				ui.text("Brightness", { font_size = 11, font_weight = "medium" }),
				ui.text("Internal", {
					key = "brightness_backend_tag:" .. mon.name,
					font_size = 10,
					color = "text.muted",
				}),
			})
		else
			header_left = ui.text("Brightness", { font_size = 11, font_weight = "medium" })
		end

		table.insert(
			children,
			ui.col({ key = "brightness_section:" .. mon.name, width = inner_width, gap = 4 }, {
				ui.row({ width = inner_width, align = "center", justify = "space-between" }, {
					header_left,
					ui.text(string.format("%d%%", sel_bright_pct), {
						key = "brightness_value:" .. mon.name,
						font_size = 11,
						color = "text.muted",
					}),
				}),
				ui.slider({
					key = "brightness_slider:" .. mon.name,
					tooltip = "Brightness for " .. mon.name,
					width = inner_width,
					min = sel_min_pct,
					max = 100,
					step = 1,
					value = sel_bright_pct,
					on_change = "brightness_change",
					on_commit = "brightness_commit",
				}),
			})
		)
	end

	-- Compact multi-monitor brightness list when >= 2 displays report available == true
	do
		local controllable: { { mon: MonitorInfo, percent: number, backend: string } } = {}
		for _, m in ipairs(state.monitors) do
			local entry = state.brightness_by_output[m.name]
			local avail = if entry ~= nil then entry.available else (m.brightness_available == true)
			if avail then
				local pct = if entry ~= nil
					then math.clamp(math.floor(entry.percent + 0.5), 0, 100)
					else math.clamp(math.floor((m.brightness or 100) + 0.5), 0, 100)
				local backend = resolve_brightness_backend(m, entry)
				table.insert(controllable, {
					mon = m,
					percent = pct,
					backend = backend,
				})
			end
		end

		if #controllable >= 2 then
			local list_items = controllable
			local list_title = "All Displays"
			local list_count_label = string.format("%d controllable", #controllable)
			if sel_bright_avail then
				local others: { { mon: MonitorInfo, percent: number, backend: string } } = {}
				for _, item in ipairs(controllable) do
					if item.mon.name ~= mon.name then
						table.insert(others, item)
					end
				end
				list_items = others
				list_title = "Other Displays"
				list_count_label = if #others == 1 then "1 other" else string.format("%d others", #others)
			end

			local multi_rows: { any } = {
				ui.row({ width = section_width, align = "center", justify = "space-between" }, {
					ui.text(list_title, { font_size = 11, font_weight = "medium" }),
					ui.text(list_count_label, {
						font_size = 10,
						color = "text.muted",
					}),
				}),
			}
			for _, item in ipairs(list_items) do
				local item_min_pct = if item.backend == "sysfs" then 1 else 0
				local item_pct = math.clamp(item.percent, item_min_pct, 100)
				local tag = if item.backend == "ddc-ci"
					then "DDC/CI"
					elseif item.backend == "sysfs" then "Internal"
					else nil
				local label_parts: { any } = {
					ui.text(item.mon.name, {
						font_size = 11,
						font_weight = if item.mon.name == mon.name then "semibold" else "normal",
					}),
				}
				if tag ~= nil then
					table.insert(
						label_parts,
						ui.text(tag, {
							key = "multi_brightness_tag:" .. item.mon.name,
							font_size = 10,
							color = "text.muted",
						})
					)
				end
				table.insert(
					multi_rows,
					ui.col({ key = "multi_brightness_row:" .. item.mon.name, width = section_width, gap = 2 }, {
						ui.row({ width = section_width, align = "center", justify = "space-between" }, {
							ui.row({ align = "center", gap = 6 }, label_parts),
							ui.text(string.format("%d%%", item_pct), {
								key = "multi_brightness_value:" .. item.mon.name,
								font_size = 11,
								color = "text.muted",
							}),
						}),
						ui.slider({
							key = "multi_brightness_slider:" .. item.mon.name,
							tooltip = list_title .. ": Brightness for " .. item.mon.name,
							width = section_width,
							min = item_min_pct,
							max = 100,
							step = 1,
							value = item_pct,
							on_change = ui.action("output_brightness_change", { output = item.mon.name }),
							on_commit = ui.action("output_brightness_commit", { output = item.mon.name }),
						}),
					})
				)
			end
			table.insert(
				children,
				ui.col({
					key = "multi_monitor_brightness_section",
					width = inner_width,
					padding = { v = 6, h = SECTION_INSET },
					gap = 6,
					bg = "surface.raised",
					border_color = "border.muted",
					border_width = 1,
					radius = 6,
				}, multi_rows)
			)
		end
	end

	-- Native Night Light toggle, temperature slider (2500K..6500K), and quick presets (shown when available)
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
		local nl_desc = if is_yielded
			then string.format("%s · Yielded to gamma client", mode_tag)
			elseif not nl_enabled then "Off · 6500K"
			elseif nl.active and eff_k ~= target_k then string.format("%s · %dK", mode_tag, eff_k)
			elseif not nl.active and (nl.mode == "auto-solar" or nl.mode == "schedule") then mode_tag .. " · Standby"
			else mode_tag

		local nl_children: { any } = {
			ui.toggle({
				key = "night_light_toggle",
				width = section_width,
				label = "Night Light",
				description = nl_desc,
				checked = nl_enabled,
				on_change = "toggle_night_light",
			}),
		}

		if nl_enabled then
			table.insert(
				nl_children,
				ui.row({ width = section_width, align = "center", justify = "space-between" }, {
					ui.text(
						if nl.mode == "auto-solar" then "Warmth · Auto Solar" else "Warmth",
						{ font_size = 11, font_weight = "medium", color = "text.muted" }
					),
					ui.text(string.format("%dK", target_k), {
						key = "night_light_temp_value",
						font_size = 11,
						color = if nl.active then "accent.fg" else "text.muted",
					}),
				})
			)
			table.insert(
				nl_children,
				ui.slider({
					key = "night_light_temp_slider",
					tooltip = "Night Light temperature",
					width = section_width,
					min = Panel.NIGHT_LIGHT_MIN_K,
					max = Panel.NIGHT_LIGHT_MAX_K,
					step = Panel.NIGHT_LIGHT_STEP_K,
					value = target_k,
					ticks = NIGHT_LIGHT_TICKS,
					on_change = "night_light_temp_change",
					on_commit = "night_light_temp_commit",
				})
			)

			local preset_gap = 6
			local preset_w = (section_width - preset_gap * (#NIGHT_LIGHT_PRESETS - 1)) / #NIGHT_LIGHT_PRESETS
			local preset_btns: { any } = {}
			for _, preset in ipairs(NIGHT_LIGHT_PRESETS) do
				table.insert(
					preset_btns,
					ui.button({
						key = "night_light_preset:" .. tostring(preset.kelvin),
						label = preset.label,
						variant = "pill",
						width = preset_w,
						font_size = 10,
						padding = { h = 4 },
						active = (target_k == preset.kelvin),
						on_press = ui.action("set_night_light_preset", {
							temperature_k = preset.kelvin,
						}),
					})
				)
			end
			table.insert(
				nl_children,
				ui.row({ key = "night_light_presets", width = section_width, gap = preset_gap }, preset_btns)
			)
		end

		table.insert(
			children,
			ui.col({
				key = "night_light_section",
				width = inner_width,
				padding = { v = 6, h = SECTION_INSET },
				gap = 6,
				bg = "surface.raised",
				border_color = if nl_enabled and nl.active then "accent" else "border.muted",
				border_width = 1,
				radius = 6,
			}, nl_children)
		)
	end

	-- 7-stop session Text Size slider ([9, 10, 11, 12, 14, 16, 20]px)
	local text_ticks: { any } = {}
	for i, stop in ipairs(Panel.TEXT_SIZE_STOPS) do
		table.insert(text_ticks, { value = i, label = tostring(stop) })
	end
	table.insert(
		children,
		ui.col({ key = "text_size_section", width = inner_width, gap = 4 }, {
			ui.row({ width = inner_width, align = "center", justify = "space-between" }, {
				ui.text("Text Size", { font_size = 11, font_weight = "medium" }),
				ui.text(string.format("%dpx", state.text_size_px), {
					key = "text_size_value",
					font_size = 11,
					color = "text.muted",
				}),
			}),
			ui.slider({
				key = "text_size_slider",
				tooltip = "Text Size",
				width = inner_width,
				min = 1,
				max = #Panel.TEXT_SIZE_STOPS,
				step = 1,
				value = Panel.text_size_to_stop_index(state.text_size_px),
				ticks = text_ticks,
				on_change = "text_size_change",
				on_commit = "text_size_commit",
			}),
		})
	)

	-- Exact fractional Scale pills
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

	-- Resolution pills (highest to lowest)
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
				trailing = ui.text(string.format("%d×%d", mon.width, mon.height), { font_size = 11, color = "text.muted" }),
			})
		)
		table.insert(children, ui.row({ key = "resolution_pills", width = inner_width, gap = res_gap }, res_btns))
	end

	-- Refresh Rate pills (highest to lowest)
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
				trailing = ui.text(string.format("%d Hz", hz_int), { font_size = 11, color = "text.muted" }),
			})
		)
		table.insert(children, ui.row({ key = "refresh_pills", width = inner_width, gap = hz_gap }, hz_btns))
	end

	-- Head Enable toggle & Mirror / Extend segmented control (multi-monitor)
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

	-- Interactive drag-to-arrange monitor layout map
	table.insert(
		children,
		ui.section_header({
			width = inner_width,
			title = "Arrangement",
			trailing = ui.text("Ctrl+hjkl · r rotate", { font_size = 10, color = "text.muted" }),
		})
	)
	table.insert(
		children,
		LayoutMap.render(state.monitors, state.selected_index, inner_width, state.canvas_height, state.mirror)
	)

	-- Quarter-turn rotation menu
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

	-- The popup viewport clips and scrolls this column at its natural height.
	return ui.col({
		key = "monitor_panel_root",
		width = inner_width,
		padding = { bottom = 4 },
		gap = 10,
		on_key = "panel_key",
	}, children)
end

return Panel
