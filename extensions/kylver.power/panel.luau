--!strict
-- SPDX-License-Identifier: MIT

-- kylver.power/panel.luau
-- Battery telemetry, 24h usage canvas chart, and power profile selector panel.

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

export type SessionCapabilities = {
	can_suspend: boolean,
	can_reboot: boolean,
	can_poweroff: boolean,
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
	capabilities: SessionCapabilities,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
}

local Panel = {}

local DISCHARGING_GLYPHS = { "󰂎", "󰁺", "󰁻", "󰁼", "󰁽", "󰁾", "󰁿", "󰂀", "󰂁", "󰂂", "󰁹" }
local CHARGING_GLYPHS = { "󰢟", "󰢜", "󰂆", "󰂇", "󰂈", "󰢝", "󰂉", "󰢞", "󰂊", "󰂋", "󰂅" }
local CHARGE_LIMIT_PRESETS = { 60, 80, 90 }
local CHARGE_LIMIT_READONLY_HINT = "Hardware supports charge limit; configure udev permissions to edit"

local PROFILE_META: { [string]: { label: string, icon: string } } = {
	["power-saver"] = { label = "Power Saver", icon = "󰌪" },
	["balanced"] = { label = "Balanced", icon = "󰊚" },
	["performance"] = { label = "Performance", icon = "󰓅" },
}

type SessionActionSpec = {
	action: SessionPowerAction,
	glyph: string,
	label: string,
	danger: boolean,
}

local SESSION_ACTIONS: { SessionActionSpec } = {
	{ action = "lock", glyph = "󰌾", label = "Lock", danger = false },
	{ action = "suspend", glyph = "󰤄", label = "Suspend", danger = false },
	{ action = "logout", glyph = "󰍃", label = "Log Out", danger = false },
	{ action = "reboot", glyph = "󰜉", label = "Reboot", danger = false },
	{ action = "shutdown", glyph = "󰐥", label = "Shut Down", danger = true },
}

local function is_session_action_enabled(caps: SessionCapabilities, action: SessionPowerAction): boolean
	if action == "suspend" then
		return caps.can_suspend == true
	elseif action == "reboot" then
		return caps.can_reboot == true
	elseif action == "shutdown" then
		return caps.can_poweroff == true
	end
	return true
end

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
		return "Power & Session"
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
		ui.text(label, { font_size = 10, color = "text.muted" }),
		ui.text(value, { font_size = 13, font_weight = "semibold", color = color or "text.strong" }),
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

function Panel.build_session_footer(state: PowerState, panel_width: number): ViewNode
	local btn_count = #SESSION_ACTIONS
	-- Tighten gaps before shrinking the square icon targets on narrow outputs.
	local btn_gap = math.clamp(math.floor((panel_width - btn_count * 32) / (btn_count - 1)), 0, 6)
	local btn_w = math.floor((panel_width - btn_gap * (btn_count - 1)) / btn_count)
	local buttons: { ViewNode } = {}

	for _, item in ipairs(SESSION_ACTIONS) do
		local enabled = is_session_action_enabled(state.capabilities, item.action)
		local tip = if enabled then item.label else (item.label .. " unavailable")
		local variant: ButtonVariant = if item.danger and enabled then "danger" else "default"
		local action_payload: JsonObject = { action = item.action }
		local on_press: ActionRef? = if enabled then ui.action("session_action", action_payload) else nil

		table.insert(
			buttons,
			ui.button({
				key = "power_session_" .. item.action,
				a11y_label = item.label,
				label = "",
				icon = item.glyph,
				variant = variant,
				disabled = not enabled,
				width = btn_w,
				height = 32,
				justify = "center",
				tooltip = tip,
				on_press = on_press,
			})
		)
	end

	return ui.row({
		key = "power_session_strip",
		width = panel_width,
		gap = btn_gap,
		align = "center",
		justify = "space-between",
	}, buttons)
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

function Panel.render(state: PowerState, panel_ctx: PanelCtx): ViewNode
	local panel_width = if type(panel_ctx.width) == "number" and panel_ctx.width > 0 then panel_ctx.width else 330
	local chart_width = panel_width
	local stat_gap = 8
	local half_w = math.max(0, math.floor((panel_width - stat_gap) / 2))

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

	local children: { ViewNode } = {}

	if state.battery.is_present then
		local b = state.battery
		local pct = math.clamp(b.percentage or 0, 0, 100)
		local rounded_pct = math.floor(pct + 0.5)
		local charging = Panel.is_charging(b.state)
		local low = (b.state == "discharging" and pct <= 10)
		local glyph = Panel.battery_glyph(b)
		local time_label = if charging then "Time to full" else "Time left"
		local time_secs = if charging then b.time_to_full else b.time_to_empty
		local time_value = Panel.format_duration(time_secs)
		local charge_limit_fraction: number? = if state.charge_limit_supported and state.charge_limit_enabled
			then math.clamp(state.charge_limit_percent / 100, 0, 1)
			else nil

		table.insert(
			children,
			ui.panel_hero({
				key = "power_hero",
				icon = glyph,
				icon_size = 24,
				title = Panel.status_phrase(state),
				subtitle = if time_value ~= "--"
					then (time_value .. (if charging then " to full" else " remaining"))
					else nil,
				color = if low then "urgent" else nil,
				trailing = ui.text(string.format("%d%%", rounded_pct), {
					key = "power_hero_pct",
					font_size = 26,
					font_weight = "bold",
					color = if low then "urgent" else nil,
				}),
			})
		)
		table.insert(
			children,
			ui.progress({
				key = "battery_progress",
				fraction = pct / 100,
				tick = charge_limit_fraction,
				pulsing = charging,
				height = 8,
				color = if low then "urgent" else "accent",
			})
		)
		table.insert(
			children,
			ui.grid({
				key = "power_stats_grid",
				width = panel_width,
				columns = 2,
				col_gap = stat_gap,
				row_gap = 8,
			}, {
				stat_tile("Capacity", string.format("%.1f Wh", b.energy_full or 0), nil, half_w),
				stat_tile("Health", string.format("%d%%", math.floor(battery_health_pct(b) + 0.5)), nil, half_w),
				stat_tile(time_label, time_value, nil, half_w),
				stat_tile("Power Rate", string.format("%.1f W", b.energy_rate or 0), nil, half_w),
			})
		)
		table.insert(children, ui.section_header({ width = panel_width, title = "Last 24 Hours" }))
		table.insert(children, Panel.build_usage_chart(state, chart_width, 106))
	else
		table.insert(
			children,
			ui.panel_hero({
				key = "power_hero",
				icon = if has_profiles then Panel.profile_glyph(state.active_profile) else "󰐥",
				icon_size = 24,
				title = if has_profiles then "Power Profile" else "Power & Session",
				subtitle = "Desktop / AC Power",
			})
		)
	end

	if state.charge_limit_supported then
		local writable = state.charge_limit_writable == true
		local saver_desc = if writable
			then "Cap charging threshold to preserve battery health"
			else CHARGE_LIMIT_READONLY_HINT
		local top_up_desc = if writable
			then "Temporarily charge to 100% for the current cycle"
			else nil
		local can_toggle_top_up = writable and (state.charge_limit_enabled or state.top_up_once)

		table.insert(children, ui.separator({ key = "charge_limit_separator", width = panel_width }))
		table.insert(
			children,
			ui.toggle({
				key = "charge_limit_toggle",
				label = string.format("Battery Saver (%d%% limit)", state.charge_limit_percent),
				description = saver_desc,
				checked = state.charge_limit_enabled,
				disabled = not writable,
				on_change = if writable then "toggle_charge_limit" else nil,
			})
		)
		if state.charge_limit_enabled then
			local preset_options =
				build_charge_limit_preset_options(state.charge_limit_min_percent, state.charge_limit_max_percent)
			table.insert(
				children,
				ui.segmented({
					key = "charge_limit_presets",
					width = panel_width,
					selected = tostring(math.floor(state.charge_limit_percent + 0.5)),
					options = preset_options,
					disabled = not writable,
					on_change = if writable then "set_charge_limit_percent" else nil,
				})
			)
		end
		table.insert(
			children,
			ui.toggle({
				key = "top_up_once_toggle",
				label = "Top up to 100% once",
				description = top_up_desc,
				checked = state.top_up_once,
				disabled = not can_toggle_top_up,
				on_change = if can_toggle_top_up then "top_up_once" else nil,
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
				ui.icon({ glyph = "󰀦", size = 13, color = "urgent" }),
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

	if has_profiles then
		table.insert(
			children,
			ui.section_header({ key = "power_profile_header", width = panel_width, title = "Power Profile" })
		)
		table.insert(
			children,
			ui.segmented({
				key = "power_profile_picker",
				width = panel_width,
				selected = state.active_profile,
				options = profile_options,
				on_change = "set_power_profile",
			})
		)
	end

	table.insert(children, ui.separator({ width = panel_width }))
	table.insert(children, ui.section_header({ key = "power_session_header", width = panel_width, title = "Session" }))
	table.insert(children, Panel.build_session_footer(state, panel_width))

	return ui.col({
		key = "power_panel_root",
		width = panel_width,
		gap = 10,
		on_key = "panel_key",
	}, children)
end

return Panel
