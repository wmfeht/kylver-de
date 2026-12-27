--!strict
-- SPDX-License-Identifier: MIT

export type BatteryInfo = {
	is_present: boolean,
	percentage: number,
	state: string,
	time_to_empty: number,
	time_to_full: number,
	energy: number,
	energy_rate: number,
	energy_full: number,
	energy_full_design: number,
	capacity: number,
}

export type HourlyBucket = {
	hour_epoch: number,
	avg_percentage: number,
	min_percentage: number,
	max_percentage: number,
	charging: boolean,
	sample_count: number,
}

export type PowerState = {
	config: { [string]: any },
	show_percentage: boolean,
	available: boolean,
	on_battery: boolean,
	battery: BatteryInfo,
	profiles_available: boolean,
	active_profile: string,
	profiles: { string },
	charge_limit_supported: boolean,
	charge_limit_writable: boolean,
	charge_limit_enabled: boolean,
	charge_limit_percent: number,
	charge_limit_min_percent: number,
	charge_limit_max_percent: number,
	charge_limit_device: string?,
	top_up_once: boolean,
	status_message: string?,
	usage_24h: { HourlyBucket },
	hovered_bucket_idx: number?,
	history_expanded: boolean,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
}

local Panel = {}

local DISCHARGING_GLYPHS = { "󰂎", "󰁺", "󰁻", "󰁼", "󰁽", "󰁾", "󰁿", "󰂀", "󰂁", "󰂂", "󰁹" }
local CHARGING_GLYPHS = { "󰢟", "󰢜", "󰂆", "󰂇", "󰂈", "󰢝", "󰂉", "󰢞", "󰂊", "󰂋", "󰂅" }
local CHARGE_LIMIT_PRESETS = { 60, 80, 90 }
local CHARGE_LIMIT_READONLY_HINT = "Hardware supports charge limit; configure udev permissions to edit"
local HISTORY_LABEL = "History & power readings"

local PROFILE_META: { [string]: { label: string, icon: string } } = {
	["power-saver"] = { label = "Power Saver", icon = "󰌪" },
	["balanced"] = { label = "Balanced", icon = "󰊚" },
	["performance"] = { label = "Performance", icon = "󰓅" },
}

function Panel.is_charging(batt_state: string): boolean
	return batt_state == "charging" or batt_state == "pending-charge"
end

function Panel.is_full(batt_state: string): boolean
	return batt_state == "fully-charged"
end

function Panel.battery_glyph(batt: BatteryInfo): string
	local pct = math.clamp(batt.percentage or 0, 0, 100)
	local idx = math.clamp(math.floor(pct / 10 + 0.5) + 1, 1, 11)
	if Panel.is_full(batt.state) then
		return "󰁹"
	elseif Panel.is_charging(batt.state) then
		return CHARGING_GLYPHS[idx]
	end
	return DISCHARGING_GLYPHS[idx]
end

local function header_icon_name(state: PowerState): string
	if not state.battery.is_present then
		return "power"
	end
	local pct = math.clamp(state.battery.percentage or 0, 0, 100)
	if Panel.is_charging(state.battery.state) then
		return "battery-charging"
	elseif state.battery.state == "discharging" and pct <= 10 then
		return "battery-low"
	end
	return "battery"
end

function Panel.profile_glyph(profile: string): string
	local meta = PROFILE_META[profile]
	if meta ~= nil then
		return meta.icon
	end
	return "󰊚"
end

function Panel.format_duration(secs: number): string
	if not secs or secs <= 0 then
		return "--"
	end
	local total_mins = math.floor(secs / 60 + 0.5)
	local hours = math.floor(total_mins / 60)
	local mins = total_mins % 60
	if hours > 0 and mins > 0 then
		return string.format("%dh %dm", hours, mins)
	elseif hours > 0 then
		return string.format("%dh", hours)
	end
	return string.format("%dm", math.max(1, mins))
end

function Panel.status_phrase(state: PowerState): string
	local b = state.battery
	if not b.is_present then
		if state.profiles_available and #state.profiles > 0 then
			local meta = PROFILE_META[state.active_profile]
			return if meta ~= nil then meta.label else state.active_profile
		end
		return "Desktop / AC Power"
	end
	if b.state == "charging" then
		return "Charging"
	elseif b.state == "fully-charged" then
		return "Fully charged"
	elseif b.state == "pending-charge" then
		if state.charge_limit_supported and state.charge_limit_enabled then
			return string.format("Plugged in (%d%% limit)", state.charge_limit_percent)
		end
		return "Plugged in"
	elseif b.state == "empty" then
		return "Empty"
	elseif b.state == "discharging" or b.state == "pending-discharge" then
		return "Discharging"
	end
	return if state.on_battery then "On battery" else "On AC power"
end

function Panel.bar_tooltip(state: PowerState): string
	if not state.battery.is_present then
		if state.profiles_available and #state.profiles > 0 then
			return "Power profile: " .. Panel.status_phrase(state)
		end
		return "Power"
	end
	local pct = math.floor(math.clamp(state.battery.percentage or 0, 0, 100) + 0.5)
	local phrase = Panel.status_phrase(state)
	if Panel.is_charging(state.battery.state) and state.battery.time_to_full > 0 then
		return string.format("%d%% · %s · %s to full", pct, phrase, Panel.format_duration(state.battery.time_to_full))
	elseif state.battery.state == "discharging" and state.battery.time_to_empty > 0 then
		return string.format("%d%% · %s · %s left", pct, phrase, Panel.format_duration(state.battery.time_to_empty))
	end
	return string.format("%d%% · %s", pct, phrase)
end

local function battery_health_pct(b: BatteryInfo): number
	if b.capacity and b.capacity > 0 then
		return math.clamp(b.capacity, 0, 100)
	end
	if b.energy_full_design and b.energy_full_design > 0 and b.energy_full and b.energy_full > 0 then
		return math.clamp((b.energy_full / b.energy_full_design) * 100, 0, 100)
	end
	return 100
end

local function stat_tile(label: string, value: string, color: string?, tile_w: number): ViewNode
	return ui.col({
		width = tile_w,
		padding = { v = 8, h = 10 },
		gap = 2,
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
	}, {
		ui.text(label, { font_size = 10, color = "text.muted", wrap = true }),
		ui.text(value, { font_size = 13, font_weight = "semibold", color = color or "text.strong", wrap = true }),
	})
end

function Panel.build_usage_chart(state: PowerState, width: number, height: number): ViewNode
	local pad_left = 30
	local pad_right = 12
	local pad_top = 12
	local pad_bottom = 22
	local plot_w = math.max(1, width - pad_left - pad_right)
	local plot_h = math.max(1, height - pad_top - pad_bottom)

	local ops: { CanvasOp } = {}

	for _, ref in ipairs({
		{ pct = 100, label = "100", est_w = 14 },
		{ pct = 50, label = "50", est_w = 10 },
		{ pct = 0, label = "0", est_w = 5 },
	}) do
		local y = pad_top + plot_h * (1 - ref.pct / 100)
		table.insert(
			ops,
			ui.draw.line({
				x1 = pad_left,
				y1 = y,
				x2 = pad_left + plot_w,
				y2 = y,
				stroke = "border.muted",
				stroke_width = 1,
			})
		)
		table.insert(
			ops,
			ui.draw.text({
				x = math.max(4, pad_left - 6 - ref.est_w),
				y = y - 5,
				text = ref.label,
				color = "text.muted",
				font_size = 8,
			})
		)
	end

	if state.charge_limit_supported and state.charge_limit_enabled and state.charge_limit_percent > 0 then
		local ly = pad_top + plot_h * (1 - math.clamp(state.charge_limit_percent, 0, 100) / 100)
		table.insert(
			ops,
			ui.draw.line({
				x1 = pad_left,
				y1 = ly,
				x2 = pad_left + plot_w,
				y2 = ly,
				stroke = "accent",
				stroke_width = 1,
			})
		)
	end

	local buckets = state.usage_24h
	local n = math.min(#buckets, 24)
	if n > 0 then
		local slots = 24
		local slot_w = plot_w / slots
		local bar_w = math.max(3, slot_w - 3)
		local bar_inset = (slot_w - bar_w) / 2
		local start_slot = slots - n
		local line_points: { CanvasPoint } = {}

		for i = 1, n do
			local b = buckets[i]
			local pct = math.clamp(b.avg_percentage or 0, 0, 100)
			local bar_h = math.max(2, plot_h * (pct / 100))
			local bx = pad_left + (start_slot + i - 1) * slot_w + bar_inset
			local by = pad_top + plot_h - bar_h
			local bar_color = if pct <= 15
				then "urgent"
				elseif b.charging then "accent"
				else "bar.fg"
			local is_hovered = (state.hovered_bucket_idx == i)

			table.insert(
				ops,
				ui.draw.rect({
					x = bx,
					y = by,
					width = bar_w,
					height = bar_h,
					fill = bar_color,
					stroke = if is_hovered then "bar.fg" else nil,
					stroke_width = if is_hovered then 1 else nil,
					radius = 2,
				})
			)

			table.insert(line_points, { x = bx + bar_w / 2, y = by })
		end

		if #line_points >= 2 then
			table.insert(
				ops,
				ui.draw.polyline({
					points = line_points,
					stroke = "accent",
					stroke_width = 1.5,
				})
			)
		end
	else
		table.insert(
			ops,
			ui.draw.text({
				x = math.max(pad_left + 4, pad_left + (plot_w - 154) / 2),
				y = pad_top + plot_h / 2 - 6,
				text = "Collecting 24h battery history...",
				color = "text.muted",
				font_size = 10,
			})
		)
	end

	local label_y = pad_top + plot_h + 6
	table.insert(
		ops,
		ui.draw.text({
			x = pad_left,
			y = label_y,
			text = "-24h",
			color = "text.muted",
			font_size = 8,
		})
	)
	table.insert(
		ops,
		ui.draw.text({
			x = pad_left + plot_w / 2 - 8.5,
			y = label_y,
			text = "-12h",
			color = "text.muted",
			font_size = 8,
		})
	)
	table.insert(
		ops,
		ui.draw.text({
			x = math.max(pad_left, pad_left + plot_w - 18),
			y = label_y,
			text = "Now",
			color = "text.muted",
			font_size = 8,
		})
	)

	return ui.canvas({
		key = "battery_usage_chart",
		width = width,
		height = height,
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
		clip = true,
		ops = ops,
		tooltip = "24-hour battery history",
		on_hover_change = "chart_hover",
	})
end

local function build_charge_limit_preset_options(min_pct: number, max_pct: number): { ChoiceOption }
	local lo = math.clamp(math.floor(min_pct + 0.5), 1, 100)
	local hi = math.clamp(math.floor(max_pct + 0.5), lo, 100)
	local seen: { [number]: boolean } = {}
	local options: { ChoiceOption } = {}
	for _, raw_preset in ipairs(CHARGE_LIMIT_PRESETS) do
		local pct = math.clamp(raw_preset, lo, hi)
		if not seen[pct] then
			seen[pct] = true
			table.insert(options, {
				value = tostring(pct),
				label = string.format("%d%%", pct),
			})
		end
	end
	return options
end

local function build_panel_header(state: PowerState, panel_width: number, low: boolean): ViewNode
	return ui.row({
		key = "power_panel_header",
		width = panel_width,
		gap = 8,
		align = "center",
	}, {
		ui.icon({
			name = header_icon_name(state),
			size = 18,
			color = if low then "urgent" else "accent.fg",
		}),
		ui.text("Power", {
			key = "power_panel_title",
			font_size = 15,
			font_weight = "bold",
			color = "text.strong",
		}),
	})
end

local function build_history_disclosure(state: PowerState, panel_width: number, font_scale: number): ViewNode
	local expanded = state.history_expanded == true
	local scale = math.clamp(if font_scale > 0 then font_scale else 1.0, 0.5, 2.5)
	-- Reserve space for wrapped disclosure text on narrow panels or scaled fonts.
	local avail_text_w = math.max(40, panel_width - 70)
	local chars_per_line = math.max(8, math.floor(avail_text_w / (6.3 * scale)))
	local lines = math.max(1, math.ceil(#HISTORY_LABEL / chars_per_line))
	local row_h = math.max(math.floor(38 * scale + 0.5), math.floor(lines * 18 * scale + 16))
	local chevron = if expanded then "chevron-down" else "chevron-right"

	return ui.stack({
		key = "power_history_disclosure",
		width = panel_width,
		height = row_h,
	}, {
		ui.button({
			key = "power_history_toggle",
			a11y_label = HISTORY_LABEL,
			label = "",
			width = panel_width,
			height = row_h,
			variant = "default",
			bg = "surface.raised",
			border_color = "border.muted",
			border_width = 1,
			radius = 6,
			press_scale = 1.0,
			tooltip = if expanded then "Hide history & power readings" else "Show history & power readings",
			on_press = "toggle_history",
		}),
		ui.row({
			x = 0,
			y = 0,
			width = panel_width,
			height = row_h,
			padding = { v = 6, h = 12 },
			gap = 8,
			align = "center",
		}, {
			ui.icon({
				name = "activity",
				size = 15,
				color = "text.muted",
			}),
			ui.text(HISTORY_LABEL, {
				flex = 1,
				min_width = 0,
				font_size = 12.5,
				font_weight = "medium",
				color = "text.strong",
				wrap = true,
			}),
			ui.icon({
				name = chevron,
				size = 14,
				color = "text.muted",
			}),
		}),
	})
end

local function build_battery_hero(state: PowerState, panel_width: number): (ViewNode, ViewNode)
	local b = state.battery
	local pct = math.clamp(b.percentage or 0, 0, 100)
	local rounded_pct = math.floor(pct + 0.5)
	local charging = Panel.is_charging(b.state)
	local low = (b.state == "discharging" and pct <= 10)
	local time_secs = if charging then b.time_to_full else b.time_to_empty
	local time_value = Panel.format_duration(time_secs)
	local has_eta = time_value ~= "--"
	local phrase = Panel.status_phrase(state)

	local primary_text = if has_eta
		then (time_value .. (if charging then " to full" else " remaining"))
		else phrase
	local secondary_text: string? = if has_eta
		then phrase
		elseif not state.on_battery and b.state == "fully-charged" then "AC power"
		else nil

	local meta_children: { ViewNode } = {
		ui.text(primary_text, {
			key = "power_hero_status",
			font_size = 13.5,
			font_weight = "semibold",
			color = "text.strong",
			wrap = true,
		}),
	}
	if secondary_text ~= nil then
		table.insert(
			meta_children,
			ui.text(secondary_text, {
				key = "power_hero_subtitle",
				font_size = 12,
				color = "text.muted",
				wrap = true,
			})
		)
	end

	local hero = ui.row({
		key = "power_hero",
		width = panel_width,
		gap = 12,
		align = "center",
	}, {
		ui.text(string.format("%d%%", rounded_pct), {
			key = "power_hero_pct",
			font_size = 28,
			font_weight = "bold",
			color = if low then "urgent" else "accent.fg",
		}),
		ui.col({
			flex = 1,
			min_width = 0,
			gap = 2,
		}, meta_children),
	})

	local progress = ui.progress({
		key = "battery_progress",
		fraction = pct / 100,
		pulsing = charging,
		height = 6,
		color = if low then "urgent" else "accent",
	})

	return hero, progress
end

local function build_charging_card(state: PowerState, panel_width: number): ViewNode
	local writable = state.charge_limit_writable == true
	local saver_desc = if writable then nil else CHARGE_LIMIT_READONLY_HINT
	local can_toggle_top_up = writable and (state.charge_limit_enabled or state.top_up_once)
	-- Align toggle text and switches (8px inner inset) with sibling controls at 12px from the card edge.
	local inner_w = math.max(0, panel_width - 8)
	local content_w = math.max(0, panel_width - 24)
	local saver_label = if state.charge_limit_enabled
		then "Battery Saver"
		else string.format("Battery Saver (%d%% limit)", state.charge_limit_percent)

	local card_children: { ViewNode } = {
		ui.toggle({
			key = "charge_limit_toggle",
			label = saver_label,
			description = saver_desc,
			checked = state.charge_limit_enabled,
			disabled = not writable,
			on_change = if writable then "toggle_charge_limit" else nil,
		}),
	}

	if state.charge_limit_enabled then
		local preset_options =
			build_charge_limit_preset_options(state.charge_limit_min_percent, state.charge_limit_max_percent)
		table.insert(
			card_children,
			ui.col({
				width = inner_w,
				padding = { h = 8 },
			}, {
				ui.segmented({
					key = "charge_limit_presets",
					width = content_w,
					selected = tostring(math.floor(state.charge_limit_percent + 0.5)),
					options = preset_options,
					disabled = not writable,
					on_change = if writable then "set_charge_limit_percent" else nil,
				}),
			})
		)
	end

	table.insert(
		card_children,
		ui.col({
			width = inner_w,
			padding = { h = 8 },
		}, {
			ui.separator({ key = "charge_limit_separator", width = content_w }),
		})
	)

	table.insert(
		card_children,
		ui.toggle({
			key = "top_up_once_toggle",
			label = "Top up to 100% once",
			checked = state.top_up_once,
			disabled = not can_toggle_top_up,
			on_change = if can_toggle_top_up then "top_up_once" else nil,
		})
	)

	return ui.col({
		key = "charging_card",
		width = panel_width,
		padding = { v = 8, h = 4 },
		gap = 8,
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 8,
	}, card_children)
end

function Panel.render(state: PowerState, panel_ctx: PanelCtx): ViewNode
	local panel_width = if type(panel_ctx.width) == "number" and panel_ctx.width > 0 then panel_ctx.width else 330
	local font_scale = if type(panel_ctx.font_scale) == "number" and panel_ctx.font_scale > 0
		then panel_ctx.font_scale
		else 1.0
	local stat_gap = 8
	local stat_cols = if panel_width >= 260 then 3 else 2
	local stat_w = math.max(0, math.floor((panel_width - stat_gap * (stat_cols - 1)) / stat_cols))

	local has_profiles = state.profiles_available or #state.profiles > 0
	local available_profiles = if #state.profiles > 0
		then state.profiles
		else { "power-saver", "balanced", "performance" }
	local profile_options: { ChoiceOption } = {}
	if has_profiles then
		for _, prof in ipairs(available_profiles) do
			local meta = PROFILE_META[prof]
			table.insert(profile_options, {
				value = prof,
				label = if meta then meta.label else prof,
				icon = if meta then meta.icon else nil,
			})
		end
	end

	local low = state.battery.is_present
		and state.battery.state == "discharging"
		and math.clamp(state.battery.percentage or 0, 0, 100) <= 10

	local children: { ViewNode } = {
		build_panel_header(state, panel_width, low),
		ui.separator({ key = "power_header_separator", width = panel_width }),
	}

	if state.battery.is_present then
		local b = state.battery
		local hero, progress = build_battery_hero(state, panel_width)
		table.insert(children, hero)
		table.insert(children, progress)
		table.insert(children, build_history_disclosure(state, panel_width, font_scale))

		if state.history_expanded then
			table.insert(
				children,
				ui.grid({
					key = "power_stats_grid",
					width = panel_width,
					columns = stat_cols,
					col_gap = stat_gap,
					row_gap = 8,
				}, {
					stat_tile("Capacity", string.format("%.1f Wh", b.energy_full or 0), nil, stat_w),
					stat_tile("Health", string.format("%d%%", math.floor(battery_health_pct(b) + 0.5)), nil, stat_w),
					stat_tile("Power Rate", string.format("%.1f W", b.energy_rate or 0), nil, stat_w),
				})
			)
			table.insert(children, Panel.build_usage_chart(state, panel_width, 106))
		end
	else
		table.insert(
			children,
			ui.col({
				key = "power_hero",
				width = panel_width,
				gap = 2,
			}, {
				ui.text("Desktop / AC Power", {
					key = "power_hero_status",
					font_size = 13.5,
					font_weight = "semibold",
					color = "text.strong",
					wrap = true,
				}),
				ui.text("No battery detected", {
					key = "power_hero_subtitle",
					font_size = 12,
					color = "text.muted",
					wrap = true,
				}),
			})
		)
	end

	if has_profiles then
		table.insert(
			children,
			ui.col({
				key = "power_profile_section",
				width = panel_width,
				padding = { top = 8 },
				gap = 6,
			}, {
				ui.section_header({ key = "power_profile_header", width = panel_width, title = "Power Profile" }),
				ui.segmented({
					key = "power_profile_picker",
					width = panel_width,
					selected = state.active_profile,
					options = profile_options,
					on_change = "set_power_profile",
				}),
			})
		)
	end

	if state.charge_limit_supported then
		table.insert(
			children,
			ui.col({
				key = "charging_section",
				width = panel_width,
				padding = { top = 8 },
				gap = 6,
			}, {
				ui.section_header({ key = "charging_header", width = panel_width, title = "Charging" }),
				build_charging_card(state, panel_width),
			})
		)
	end

	local status_msg = state.status_message
	if type(status_msg) == "string" and status_msg ~= "" then
		table.insert(
			children,
			ui.row({
				key = "power_status_banner",
				width = panel_width,
				align = "center",
				gap = 6,
				padding = { v = 6, h = 10 },
				bg = "urgent.bg",
				border_color = "urgent",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({ name = "warning", size = 13, color = "urgent" }),
				ui.text(status_msg, {
					key = "power_status_message",
					flex = 1,
					min_width = 0,
					font_size = 11,
					color = "text.strong",
					wrap = true,
				}),
			})
		)
	end

	return ui.col({
		key = "power_panel_root",
		width = panel_width,
		gap = 8,
		on_key = "panel_key",
	}, children)
end

return Panel
