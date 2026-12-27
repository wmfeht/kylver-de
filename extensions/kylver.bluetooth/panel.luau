--!strict
-- SPDX-License-Identifier: MIT

export type BluetoothAdapter = {
	path: string,
	alias: string,
	powered: boolean,
	discovering: boolean,
	discoverable: boolean,
}

export type BluetoothDevice = {
	path: string,
	address: string,
	name: string,
	alias: string,
	icon: string?,
	paired: boolean,
	trusted: boolean,
	connected: boolean,
	blocked: boolean,
	rssi: number?,
	battery_pct: number?,
}

export type BluetoothState = {
	config: { [string]: any },
	auto_scan_on_open: boolean,
	show_badge: boolean,
	available: boolean,
	adapters: { BluetoothAdapter },
	devices: { BluetoothDevice },
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	owns_discovery: boolean,
	discovery_confirmed: boolean,
	paired_expanded: boolean,
	available_expanded: boolean,
	expanded_address: string?,
	confirm_forget_address: string?,
	status_message: string?,
	fingerprint: string,
	destroyed: boolean,
}

local Panel = {}

function Panel.default_adapter(state: BluetoothState): BluetoothAdapter?
	return state.adapters[1]
end

function Panel.device_display_name(dev: BluetoothDevice): string
	if type(dev.alias) == "string" and dev.alias ~= "" then
		return dev.alias
	end
	if type(dev.name) == "string" and dev.name ~= "" then
		return dev.name
	end
	if type(dev.address) == "string" and dev.address ~= "" then
		return dev.address
	end
	return "Bluetooth Device"
end

function Panel.device_icon(dev: BluetoothDevice): string
	local icon = string.lower(dev.icon or "")
	local label = string.lower((dev.alias or "") .. " " .. (dev.name or ""))

	if
		icon == "audio-headphones"
		or icon == "audio-headset"
		or string.find(icon, "headphone", 1, true) ~= nil
		or string.find(icon, "headset", 1, true) ~= nil
		or string.find(label, "headphone", 1, true) ~= nil
		or string.find(label, "headset", 1, true) ~= nil
		or string.find(label, "airpod", 1, true) ~= nil
		or string.find(label, "earbud", 1, true) ~= nil
		or string.find(label, "buds", 1, true) ~= nil
		or string.find(label, "wh-1000", 1, true) ~= nil
		or string.find(label, "wf-1000", 1, true) ~= nil
	then
		return "󰋋"
	elseif
		icon == "audio-card"
		or icon == "audio-speakers"
		or string.find(icon, "speaker", 1, true) ~= nil
		or string.find(icon, "audio", 1, true) ~= nil
		or string.find(label, "speaker", 1, true) ~= nil
		or string.find(label, "soundbar", 1, true) ~= nil
		or string.find(label, "homepod", 1, true) ~= nil
	then
		return "󰓃"
	elseif
		icon == "input-keyboard"
		or string.find(icon, "keyboard", 1, true) ~= nil
		or string.find(label, "keyboard", 1, true) ~= nil
		or string.find(label, "keychron", 1, true) ~= nil
		or string.find(label, "hhkb", 1, true) ~= nil
	then
		return "󰌌"
	elseif
		icon == "input-mouse"
		or icon == "input-tablet"
		or string.find(icon, "mouse", 1, true) ~= nil
		or string.find(label, "mouse", 1, true) ~= nil
		or string.find(label, "mx master", 1, true) ~= nil
		or string.find(label, "trackpad", 1, true) ~= nil
	then
		return "󰍽"
	elseif
		icon == "input-gaming"
		or string.find(icon, "gaming", 1, true) ~= nil
		or string.find(icon, "joystick", 1, true) ~= nil
		or string.find(label, "controller", 1, true) ~= nil
		or string.find(label, "gamepad", 1, true) ~= nil
		or string.find(label, "xbox", 1, true) ~= nil
		or string.find(label, "dualsense", 1, true) ~= nil
		or string.find(label, "dualshock", 1, true) ~= nil
		or string.find(label, "joy-con", 1, true) ~= nil
		or string.find(label, "8bitdo", 1, true) ~= nil
	then
		return "󰊴"
	elseif
		icon == "phone"
		or string.find(icon, "phone", 1, true) ~= nil
		or string.find(label, "iphone", 1, true) ~= nil
		or string.find(label, "pixel", 1, true) ~= nil
		or string.find(label, "galaxy", 1, true) ~= nil
		or string.find(label, "phone", 1, true) ~= nil
	then
		return "󰏲"
	elseif
		string.find(icon, "computer", 1, true) ~= nil
		or string.find(icon, "laptop", 1, true) ~= nil
		or string.find(label, "macbook", 1, true) ~= nil
		or string.find(label, "thinkpad", 1, true) ~= nil
	then
		return "󰟀"
	end

	return if dev.connected then "󰂱" else "󰂯"
end

function Panel.device_icon_name(dev: BluetoothDevice): string
	local icon = string.lower(dev.icon or "")
	local label = string.lower((dev.alias or "") .. " " .. (dev.name or ""))

	if
		icon == "audio-headphones"
		or icon == "audio-headset"
		or string.find(icon, "headphone", 1, true) ~= nil
		or string.find(icon, "headset", 1, true) ~= nil
		or string.find(label, "headphone", 1, true) ~= nil
		or string.find(label, "headset", 1, true) ~= nil
		or string.find(label, "airpod", 1, true) ~= nil
		or string.find(label, "earbud", 1, true) ~= nil
		or string.find(label, "buds", 1, true) ~= nil
		or string.find(label, "wh-1000", 1, true) ~= nil
		or string.find(label, "wf-1000", 1, true) ~= nil
	then
		return "headphones"
	elseif
		icon == "input-keyboard"
		or string.find(icon, "keyboard", 1, true) ~= nil
		or string.find(label, "keyboard", 1, true) ~= nil
		or string.find(label, "keychron", 1, true) ~= nil
		or string.find(label, "hhkb", 1, true) ~= nil
	then
		return "keyboard"
	elseif
		icon == "input-mouse"
		or icon == "input-tablet"
		or string.find(icon, "mouse", 1, true) ~= nil
		or string.find(label, "mouse", 1, true) ~= nil
		or string.find(label, "mx master", 1, true) ~= nil
		or string.find(label, "trackpad", 1, true) ~= nil
	then
		return "mouse"
	end

	local fallback = Panel.device_icon(dev)
	if fallback == "󰂱" or fallback == "󰂯" then
		return "bluetooth"
	end
	return fallback
end

function Panel.rssi_label(rssi: number?): string?
	if type(rssi) ~= "number" then
		return nil
	end
	return string.format("%d dBm", math.floor(rssi + 0.5))
end

local function compare_by_name(a: BluetoothDevice, b: BluetoothDevice): boolean
	local na = string.lower(Panel.device_display_name(a))
	local nb = string.lower(Panel.device_display_name(b))
	if na ~= nb then
		return na < nb
	end
	return a.address < b.address
end

local function compare_available(a: BluetoothDevice, b: BluetoothDevice): boolean
	if a.rssi ~= nil and b.rssi ~= nil and a.rssi ~= b.rssi then
		return a.rssi > b.rssi
	elseif a.rssi ~= nil and b.rssi == nil then
		return true
	elseif a.rssi == nil and b.rssi ~= nil then
		return false
	end
	return compare_by_name(a, b)
end

local function trim_str(value: string): string
	local s = string.gsub(value, "^%s+", "")
	local trimmed = string.gsub(s, "%s+$", "")
	return trimmed
end

local function is_address_like(value: string): boolean
	local s = trim_str(value)
	return string.match(s, "^%x%x[:-]%x%x[:-]%x%x[:-]%x%x[:-]%x%x[:-]%x%x$") ~= nil
end

local function is_uuid_like(value: string): boolean
	local s = trim_str(value)
	if s == "" then
		return false
	end
	if string.match(s, "^%x%x%x%x%x%x%x%x%-%x%x%x%x%-%x%x%x%x%-%x%x%x%x%-%x%x%x%x%x%x%x%x%x%x%x%x$") ~= nil then
		return true
	end
	if #s == 32 and string.match(s, "^%x+$") ~= nil then
		return true
	end
	if string.match(s, "^0[xX]%x+$") ~= nil and #s >= 6 and #s <= 34 then
		return true
	end
	return false
end

local function is_human_label(value: any): boolean
	if type(value) ~= "string" then
		return false
	end
	local candidate = trim_str(value)
	if candidate == "" then
		return false
	end
	return not is_address_like(candidate) and not is_uuid_like(candidate)
end

function Panel.has_human_name(dev: BluetoothDevice): boolean
	return is_human_label(dev.name) or is_human_label(dev.alias)
end

function Panel.categorize_devices(
	state: BluetoothState
): ({ BluetoothDevice }, { BluetoothDevice }, { BluetoothDevice })
	local connected: { BluetoothDevice } = {}
	local paired: { BluetoothDevice } = {}
	local available: { BluetoothDevice } = {}

	for _, dev in ipairs(state.devices) do
		if dev.connected then
			table.insert(connected, dev)
		elseif dev.paired or dev.trusted then
			table.insert(paired, dev)
		elseif not dev.blocked and Panel.has_human_name(dev) then
			table.insert(available, dev)
		end
	end

	table.sort(connected, compare_by_name)
	table.sort(paired, compare_by_name)
	table.sort(available, compare_available)
	return connected, paired, available
end

function Panel.bar_glyph(state: BluetoothState, connected_count: number): (string, string?, number)
	local adapter = Panel.default_adapter(state)
	if not state.available or adapter == nil or not adapter.powered then
		return "󰂲", nil, 0.55
	end
	if connected_count > 0 then
		return "󰂱", "accent", 1.0
	end
	return "󰂯", nil, 1.0
end

function Panel.bar_badge_label(state: BluetoothState, connected: { BluetoothDevice }): string?
	local adapter = Panel.default_adapter(state)
	local powered = state.available and adapter ~= nil and adapter.powered
	if not powered or not state.show_badge or #connected == 0 then
		return nil
	end

	for _, dev in ipairs(connected) do
		if type(dev.battery_pct) == "number" then
			return string.format("%d%%", math.clamp(math.floor(dev.battery_pct + 0.5), 0, 100))
		end
	end

	return tostring(#connected)
end

function Panel.bar_tooltip(state: BluetoothState, connected: { BluetoothDevice }): string
	local adapter = Panel.default_adapter(state)
	if not state.available or adapter == nil then
		return "Bluetooth · Unavailable"
	end
	if not adapter.powered then
		return "Bluetooth · Off"
	end
	if #connected == 0 then
		if adapter.discovering then
			return "Bluetooth · Scanning…"
		end
		return "Bluetooth · No devices connected"
	end

	local lines: { string } = { "Bluetooth · Connected" }
	for _, dev in ipairs(connected) do
		local name = Panel.device_display_name(dev)
		if type(dev.battery_pct) == "number" then
			table.insert(lines, string.format("%s · %d%%", name, math.clamp(math.floor(dev.battery_pct + 0.5), 0, 100)))
		else
			table.insert(lines, name)
		end
	end
	return table.concat(lines, "\n")
end

function Panel.render_bar(state: BluetoothState, monitor_ctx: MonitorCtx): ViewNode?
	if not state.available or #state.adapters == 0 then
		return nil
	end

	local connected = Panel.categorize_devices(state)
	local glyph, color, opacity = Panel.bar_glyph(state, #connected)
	local label = Panel.bar_badge_label(state, connected)
	local tooltip = Panel.bar_tooltip(state, connected)
	local monitor_name = monitor_ctx.monitor_name
	local active_on_monitor = monitor_ctx.panel_open == true

	if monitor_ctx.vertical == true and label ~= nil then
		local bar_w = if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
			then monitor_ctx.bar_thickness
			else 32
		local fg_color: string? = color or (if active_on_monitor then "accent" else nil)
		return ui.col({
			key = "bt_bar_btn",
			a11y_label = tooltip,
			width = bar_w,
			align = "center",
			justify = "center",
			gap = 1,
			padding = { v = 4, h = 2 },
			radius = 6,
			bg = if active_on_monitor then "accent.bg" else nil,
			opacity = opacity,
			hover_bg = "hover",
			tooltip = tooltip,
			on_press = ui.action("toggle_panel", { monitor = monitor_name }),
			on_middle_press = "toggle_power",
		}, {
			ui.icon({
				glyph = glyph,
				size = 13,
				color = fg_color,
			}),
			ui.text(label, {
				font_size = 9.5,
				font_weight = "medium",
				color = fg_color or "bar.fg",
			}),
		})
	end

	return ui.bar_icon_button({
		key = "bt_bar_btn",
		a11y_label = tooltip,
		glyph = glyph,
		label = label,
		slot = "icon",
		active = active_on_monitor,
		color = color,
		opacity = opacity,
		tooltip = tooltip,
		on_press = ui.action("toggle_panel", { monitor = monitor_name }),
		on_middle_press = "toggle_power",
	})
end

local CARD_RADIUS = 8
local DEVICE_ICON_SIZE = 18
local DEVICE_ROW_PAD_X = 12
local DEVICE_ROW_PAD_Y = 9
local DEVICE_PRIMARY_PAD_X = 2
local DEVICE_ICON_GAP = 10

local function battery_inline(dev: BluetoothDevice): ViewNode?
	if type(dev.battery_pct) ~= "number" then
		return nil
	end
	local pct = math.clamp(math.floor(dev.battery_pct + 0.5), 0, 100)
	local low = pct <= 20
	local icon_fg = if low then "warning" else "text.base"
	local text_fg = if low then "text.strong" else "text.base"
	return ui.row({
		key = "bt_battery:" .. dev.address,
		align = "center",
		gap = 5,
	}, {
		ui.icon({
			glyph = if low then "battery-low" else "battery",
			size = 15,
			color = icon_fg,
		}),
		ui.text(string.format("%d%%", pct), {
			font_size = 12,
			font_weight = if low then "medium" else "normal",
			color = text_fg,
		}),
	})
end

local function build_secondary_actions(
	state: BluetoothState,
	dev: BluetoothDevice,
	name: string,
	actions_w: number
): ViewNode
	local confirming = state.confirm_forget_address == dev.address
	local trust_label = if dev.trusted then "Untrust" else "Trust"
	local trust_icon = if dev.trusted then "󰦝" else "󰦞"
	local trust_btn = ui.button({
		key = "bt_trust:" .. dev.address,
		label = trust_label,
		a11y_label = trust_label .. " " .. name,
		icon = trust_icon,
		variant = "ghost",
		padding = { h = 8 },
		tooltip = if dev.trusted then ("Remove trust from " .. name) else ("Trust " .. name),
		on_press = ui.action("toggle_trust", { address = dev.address, trusted = not dev.trusted }),
	})

	if confirming then
		return ui.col({
			key = "bt_dev_actions:" .. dev.address,
			width = actions_w,
			gap = 6,
			padding = { top = 6 },
		}, {
			ui.row({ width = actions_w, align = "center", gap = 4 }, { trust_btn }),
			ui.row({ width = actions_w, align = "center", gap = 6 }, {
				ui.spacer(1),
				ui.button({
					key = "bt_forget_cancel:" .. dev.address,
					label = "Cancel",
					a11y_label = "Cancel forgetting " .. name,
					variant = "ghost",
					padding = { h = 8 },
					on_press = "cancel_forget",
				}),
				ui.button({
					key = "bt_forget_confirm:" .. dev.address,
					label = "Confirm Forget",
					a11y_label = "Confirm forgetting " .. name,
					variant = "danger",
					padding = { h = 8 },
					tooltip = "Confirm removing device",
					on_press = ui.action("forget_device", { address = dev.address }),
				}),
			}),
		})
	end

	return ui.row({
		key = "bt_dev_actions:" .. dev.address,
		width = actions_w,
		align = "center",
		gap = 4,
		padding = { top = 6 },
	}, {
		trust_btn,
		ui.spacer(1),
		ui.button({
			key = "bt_forget:" .. dev.address,
			label = "Forget",
			a11y_label = "Forget " .. name,
			icon = "󰅙",
			variant = "ghost",
			padding = { h = 8 },
			tooltip = "Forget " .. name,
			on_press = ui.action("forget_device", { address = dev.address }),
		}),
	})
end

local function options_button(dev: BluetoothDevice, name: string, expanded: boolean): ViewNode
	local label = (if expanded then "Hide options for " else "Show options for ") .. name
	return ui.button({
		key = "bt_more:" .. dev.address,
		label = "",
		a11y_label = label,
		icon = "more-horizontal",
		variant = "ghost",
		width = 26,
		height = 26,
		padding = 0,
		tooltip = label,
		on_press = ui.action("toggle_device_expand", { address = dev.address }),
	})
end

local function build_connected_row(state: BluetoothState, dev: BluetoothDevice, row_w: number): ViewNode
	local name = Panel.device_display_name(dev)
	local disconnect_label = "Disconnect " .. name
	local is_expanded = state.expanded_address == dev.address or state.confirm_forget_address == dev.address

	local identity_row = ui.row({
		key = "bt_primary:" .. dev.address,
		align = "center",
		gap = DEVICE_ICON_GAP,
		padding = { v = 2, h = DEVICE_PRIMARY_PAD_X },
		radius = 4,
		hover_bg = "hover",
		a11y_label = name .. ", disconnect",
		tooltip = disconnect_label,
		on_press = ui.action("disconnect_device", { address = dev.address }),
	}, {
		ui.icon({
			key = "bt_icon:" .. dev.address,
			glyph = Panel.device_icon_name(dev),
			size = DEVICE_ICON_SIZE,
			color = "accent.fg",
		}),
		ui.text(name, {
			key = "bt_name:" .. dev.address,
			flex = 1,
			min_width = 0,
			font_size = 13,
			font_weight = "semibold",
			color = "text.strong",
			wrap = true,
		}),
	})

	local action_children: { ViewNode } = {}
	local batt = battery_inline(dev)
	if batt ~= nil then
		table.insert(action_children, batt)
	end
	table.insert(action_children, ui.spacer(1))
	table.insert(
		action_children,
		ui.button({
			key = "bt_disconnect:" .. dev.address,
			label = "Disconnect",
			a11y_label = disconnect_label,
			variant = "default",
			height = 30,
			padding = { h = 10 },
			on_press = ui.action("disconnect_device", { address = dev.address }),
		})
	)
	table.insert(action_children, options_button(dev, name, is_expanded))

	local actions_w = math.max(120, row_w - 2 * DEVICE_ROW_PAD_X)
	local col_children: { ViewNode } = {
		identity_row,
		ui.row({
			align = "center",
			gap = 6,
			padding = { left = DEVICE_PRIMARY_PAD_X },
		}, action_children),
	}
	if is_expanded then
		table.insert(col_children, ui.separator({}))
		table.insert(col_children, build_secondary_actions(state, dev, name, actions_w))
	end

	return ui.col({
		key = "bt_dev_connected:" .. dev.address,
		width = row_w,
		gap = 6,
		padding = { v = DEVICE_ROW_PAD_Y, h = DEVICE_ROW_PAD_X },
	}, col_children)
end

local function build_paired_row(state: BluetoothState, dev: BluetoothDevice, row_w: number): ViewNode
	local name = Panel.device_display_name(dev)
	local connect_label = "Connect to " .. name
	local is_expanded = state.expanded_address == dev.address or state.confirm_forget_address == dev.address

	local identity_row = ui.row({
		key = "bt_primary:" .. dev.address,
		align = "center",
		gap = DEVICE_ICON_GAP,
		padding = { v = 2, h = DEVICE_PRIMARY_PAD_X },
		radius = 4,
		hover_bg = "hover",
		a11y_label = name .. ", connect",
		tooltip = connect_label,
		on_press = ui.action("connect_device", { address = dev.address }),
	}, {
		ui.icon({
			key = "bt_icon:" .. dev.address,
			glyph = Panel.device_icon_name(dev),
			size = DEVICE_ICON_SIZE,
			color = "text.base",
		}),
		ui.text(name, {
			key = "bt_name:" .. dev.address,
			flex = 1,
			min_width = 0,
			font_size = 13,
			font_weight = "medium",
			color = "text.strong",
			wrap = true,
		}),
	})

	local action_children: { ViewNode } = {}
	local batt = battery_inline(dev)
	if batt ~= nil then
		table.insert(action_children, batt)
	elseif dev.trusted then
		table.insert(
			action_children,
			ui.text("Trusted", {
				font_size = 11.5,
				color = "text.base",
			})
		)
	end
	table.insert(action_children, ui.spacer(1))
	table.insert(
		action_children,
		ui.button({
			key = "bt_connect:" .. dev.address,
			label = "Connect",
			a11y_label = connect_label,
			variant = "default",
			height = 30,
			padding = { h = 10 },
			on_press = ui.action("connect_device", { address = dev.address }),
		})
	)
	table.insert(action_children, options_button(dev, name, is_expanded))

	local actions_w = math.max(120, row_w - 2 * DEVICE_ROW_PAD_X)
	local col_children: { ViewNode } = {
		identity_row,
		ui.row({
			align = "center",
			gap = 6,
			padding = { left = DEVICE_PRIMARY_PAD_X },
		}, action_children),
	}
	if is_expanded then
		table.insert(col_children, ui.separator({}))
		table.insert(col_children, build_secondary_actions(state, dev, name, actions_w))
	end

	return ui.col({
		key = "bt_dev_paired:" .. dev.address,
		width = row_w,
		gap = 6,
		padding = { v = DEVICE_ROW_PAD_Y, h = DEVICE_ROW_PAD_X },
	}, col_children)
end

local function build_available_row(dev: BluetoothDevice, row_w: number): ViewNode
	local name = Panel.device_display_name(dev)
	local pair_label = "Pair and connect to " .. name
	local rssi_text = Panel.rssi_label(dev.rssi)
	local address_text = if dev.address ~= "" and dev.address ~= name then dev.address else ""

	local meta_children: { ViewNode } = {}
	if address_text ~= "" then
		table.insert(
			meta_children,
			ui.text(address_text, {
				key = "bt_meta:" .. dev.address,
				min_width = 0,
				font_size = 11,
				color = "text.base",
				ellipsize = true,
			})
		)
	end
	if rssi_text ~= nil then
		if #meta_children > 0 then
			table.insert(
				meta_children,
				ui.text("·", {
					font_size = 11,
					color = "text.base",
				})
			)
		end
		table.insert(
			meta_children,
			ui.icon({
				key = "bt_rssi_icon:" .. dev.address,
				glyph = "wifi",
				size = 12,
				color = "text.base",
			})
		)
		table.insert(
			meta_children,
			ui.text(rssi_text, {
				key = "bt_rssi:" .. dev.address,
				font_size = 11,
				color = "text.base",
			})
		)
	end
	if #meta_children == 0 then
		table.insert(
			meta_children,
			ui.text("Nearby device", {
				key = "bt_meta:" .. dev.address,
				min_width = 0,
				font_size = 11,
				color = "text.base",
				ellipsize = true,
			})
		)
	end

	local identity_row = ui.row({
		key = "bt_primary:" .. dev.address,
		align = "center",
		gap = DEVICE_ICON_GAP,
		padding = { v = 2, h = DEVICE_PRIMARY_PAD_X },
		radius = 4,
		hover_bg = "hover",
		a11y_label = name .. ", pair and connect",
		tooltip = pair_label,
		on_press = ui.action("pair_device", { address = dev.address }),
	}, {
		ui.icon({
			key = "bt_icon:" .. dev.address,
			glyph = Panel.device_icon_name(dev),
			size = DEVICE_ICON_SIZE,
			color = "text.base",
		}),
		ui.text(name, {
			key = "bt_name:" .. dev.address,
			flex = 1,
			min_width = 0,
			font_size = 13,
			font_weight = "medium",
			color = "text.strong",
			wrap = true,
		}),
	})

	return ui.col({
		key = "bt_dev_available:" .. dev.address,
		width = row_w,
		gap = 6,
		padding = { v = DEVICE_ROW_PAD_Y, h = DEVICE_ROW_PAD_X },
	}, {
		identity_row,
		ui.row({
			align = "center",
			gap = 8,
			padding = { left = DEVICE_PRIMARY_PAD_X },
		}, {
			ui.row({
				flex = 1,
				min_width = 0,
				align = "center",
				gap = 4,
			}, meta_children),
			ui.button({
				key = "bt_pair:" .. dev.address,
				label = "Pair",
				variant = "primary",
				height = 30,
				padding = { h = 10 },
				a11y_label = pair_label,
				tooltip = pair_label,
				on_press = ui.action("pair_device", { address = dev.address }),
			}),
		}),
	})
end

local function disclosure_header(
	key: string,
	width: number,
	title: string,
	summary: string,
	expanded: boolean,
	corners: { number },
	action: string
): ViewNode
	return ui.row({
		key = key,
		width = width,
		height = 38,
		align = "center",
		gap = 8,
		padding = { v = 8, h = DEVICE_ROW_PAD_X },
		corners = corners,
		hover_bg = "hover",
		a11y_label = string.format("%s %s, %s", if expanded then "Collapse" else "Expand", title, summary),
		on_press = action,
	}, {
		ui.text(title, {
			font_size = 13,
			font_weight = "semibold",
			color = "text.strong",
		}),
		ui.spacer(1),
		ui.text(summary, {
			key = key .. "_summary",
			font_size = 12,
			color = "text.base",
			ellipsize = true,
			min_width = 0,
		}),
		ui.icon({
			key = key .. "_chevron",
			glyph = if expanded then "chevron-down" else "chevron-right",
			size = 14,
			color = "text.base",
		}),
	})
end

function Panel.render(state: BluetoothState, panel_ctx: PanelCtx): ViewNode
	local raw_width = if type(panel_ctx.width) == "number" and panel_ctx.width > 0 then panel_ctx.width else 320
	local inner_width = math.max(220, raw_width)
	local raw_max_h = if type(panel_ctx.max_height) == "number" and panel_ctx.max_height > 0
		then panel_ctx.max_height
		else 520
	local font_scale = if type(panel_ctx.font_scale) == "number" and panel_ctx.font_scale > 0
		then panel_ctx.font_scale
		else 1.0
	local reduce_motion = panel_ctx.reduce_motion == true
	local card_inner_w = math.max(160, inner_width - 2)
	local hero_h = math.max(34, 4 + 19 * font_scale)
	local discovery_h = math.max(34, 4 + 16 * font_scale)
	local footer_btn_h = 12 + 17 * font_scale
	local chrome_h = math.ceil(62 + hero_h + discovery_h + footer_btn_h + 4)
	local scroll_max_h = math.max(160, raw_max_h - chrome_h)

	local adapter = Panel.default_adapter(state)
	local has_adapter = state.available and adapter ~= nil
	local powered = has_adapter and adapter ~= nil and adapter.powered
	local discovering = powered and adapter ~= nil and adapter.discovering
	local connected, paired, available = Panel.categorize_devices(state)

	local adapter_tooltip = if adapter ~= nil and adapter.alias ~= ""
		then adapter.alias
		elseif has_adapter then "Bluetooth"
		else "Bluetooth · Unavailable"

	local power_toggle: ViewNode? = nil
	if has_adapter then
		power_toggle = ui.toggle({
			key = "bt_power_toggle",
			label = "",
			a11y_label = "Bluetooth power",
			width = 44,
			padding = { h = 0 },
			gap = 0,
			tooltip = if powered then "Turn Bluetooth off" else "Turn Bluetooth on",
			checked = powered,
			on_change = "toggle_power",
		})
	end

	local header_children: { ViewNode } = {
		ui.row({
			key = "bt_hero_identity",
			flex = 1,
			min_width = 0,
			align = "center",
			gap = 10,
			tooltip = adapter_tooltip,
		}, {
			ui.icon({
				key = "bt_hero_icon",
				glyph = if powered then "bluetooth" else "bluetooth-off",
				size = 18,
				color = if powered then "accent.fg" else "text.base",
			}),
			ui.text("Bluetooth", {
				key = "bt_hero_title",
				flex = 1,
				min_width = 0,
				font_size = 15,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
		}),
	}
	if power_toggle ~= nil then
		table.insert(header_children, power_toggle)
	end

	local root_children: { ViewNode } = {
		ui.row({
			key = "bt_hero",
			width = inner_width,
			align = "center",
			justify = "space-between",
			gap = 8,
			padding = { v = 2, h = 0 },
		}, header_children),
		ui.separator({ width = inner_width }),
	}

	if powered then
		local scan_pulse: LoopOpacitySpec? = if discovering and not reduce_motion
			then { period = 1.4, low = 0.82, high = 1.0 }
			else nil

		table.insert(
			root_children,
			ui.row({
				key = "bt_discovery_bar",
				width = inner_width,
				align = "center",
				justify = "space-between",
				gap = 8,
				padding = { v = 2, h = 0 },
			}, {
				ui.row({ flex = 1, min_width = 0, align = "center", gap = 8 }, {
					ui.icon({
						key = "bt_scan_indicator",
						glyph = if discovering then "󰀂" else "search",
						size = 16,
						color = if discovering then "accent.fg" else "text.base",
						loop_opacity = scan_pulse,
					}),
					ui.text(if discovering then "Scanning nearby..." else "Discovery idle", {
						key = "bt_discovery_label",
						flex = 1,
						min_width = 0,
						font_size = 12.5,
						color = "text.base",
						ellipsize = true,
					}),
				}),
				ui.button({
					key = "bt_scan_btn",
					label = if discovering then "Stop" else "Scan",
					variant = "default",
					height = 30,
					padding = { h = 12 },
					tooltip = if discovering then "Stop scanning" else "Scan for nearby devices",
					on_press = "toggle_scan",
				}),
			})
		)
	end

	if type(state.status_message) == "string" and state.status_message ~= "" then
		table.insert(
			root_children,
			ui.row({
				key = "bt_status_banner",
				width = inner_width,
				align = "center",
				gap = 6,
				padding = { v = 6, h = 10 },
				bg = "urgent.bg",
				border_color = "urgent",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({ glyph = "warning", size = 14, color = "warning" }),
				ui.text(state.status_message, {
					key = "bt_status_message",
					flex = 1,
					min_width = 0,
					font_size = 11.5,
					color = "text.strong",
					wrap = true,
				}),
			})
		)
	end

	local footer = ui.col({
		key = "bt_footer",
		width = inner_width,
		gap = 12,
	}, {
		ui.separator({ width = inner_width }),
		ui.row({
			key = "bt_settings_btn",
			width = inner_width,
			align = "center",
			gap = 8,
			padding = { v = 6, h = 2 },
			radius = 6,
			hover_bg = "hover",
			a11y_label = "Bluetooth settings",
			tooltip = "Open Bluetooth settings",
			on_press = "open_settings",
		}, {
			ui.icon({
				glyph = "settings",
				size = 15,
				color = "accent.fg",
			}),
			ui.text("Bluetooth settings", {
				font_size = 13,
				font_weight = "medium",
				color = "accent.fg",
			}),
		}),
	})

	if not has_adapter then
		table.insert(
			root_children,
			ui.col({
				key = "bt_unavailable_state",
				width = inner_width,
				align = "center",
				justify = "center",
				padding = { v = 24, h = 16 },
				gap = 6,
				bg = "surface.raised",
				border_color = "border.subtle",
				border_width = 1,
				radius = CARD_RADIUS,
			}, {
				ui.icon({ glyph = "bluetooth-off", size = 24, color = "text.base" }),
				ui.text("Bluetooth unavailable", {
					font_size = 13,
					font_weight = "semibold",
					color = "text.strong",
				}),
				ui.text("No Bluetooth adapter or BlueZ service detected.", {
					font_size = 11.5,
					color = "text.base",
					wrap = true,
					align = "center",
				}),
			})
		)
		table.insert(root_children, footer)
		return ui.col({
			key = "bt_panel_root",
			width = inner_width,
			gap = 12,
			on_key = "panel_key",
		}, root_children)
	end

	if not powered then
		table.insert(
			root_children,
			ui.col({
				key = "bt_off_state",
				width = inner_width,
				align = "center",
				justify = "center",
				padding = { v = 24, h = 16 },
				gap = 8,
				bg = "surface.raised",
				border_color = "border.subtle",
				border_width = 1,
				radius = CARD_RADIUS,
			}, {
				ui.icon({ glyph = "bluetooth-off", size = 24, color = "text.base" }),
				ui.text("Bluetooth is off", {
					font_size = 13,
					font_weight = "semibold",
					color = "text.strong",
				}),
				ui.text("Turn on Bluetooth to connect to paired or nearby devices.", {
					font_size = 11.5,
					color = "text.base",
					wrap = true,
					align = "center",
				}),
				ui.button({
					key = "bt_turn_on_btn",
					label = "Turn On",
					a11y_label = "Turn Bluetooth on",
					variant = "primary",
					padding = { h = 14 },
					on_press = "toggle_power",
				}),
			})
		)
		table.insert(root_children, footer)
		return ui.col({
			key = "bt_panel_root",
			width = inner_width,
			gap = 12,
			on_key = "panel_key",
		}, root_children)
	end

	local list_children: { ViewNode } = {}

	if #connected > 0 then
		local card_rows: { ViewNode } = {}
		for idx, dev in ipairs(connected) do
			if idx > 1 then
				table.insert(card_rows, ui.separator({ width = card_inner_w }))
			end
			table.insert(card_rows, build_connected_row(state, dev, card_inner_w))
		end
		table.insert(
			list_children,
			ui.col({ width = inner_width, gap = 8 }, {
				ui.text(string.format("CONNECTED · %d", #connected), {
					key = "bt_connected_header",
					font_size = 11,
					font_weight = "bold",
					color = "text.base",
				}),
				ui.col({
					key = "bt_connected_section",
					width = inner_width,
					gap = 0,
					padding = 1,
					bg = "surface.raised",
					border_color = "border.subtle",
					border_width = 1,
					radius = CARD_RADIUS,
					clip = true,
				}, card_rows),
			})
		)
	end

	local has_paired_row = #paired > 0
	local has_available_row = discovering or #available > 0

	if has_paired_row or has_available_row then
		local disc_rows: { ViewNode } = {}

		local inner_r = CARD_RADIUS - 1
		if has_paired_row then
			local paired_summary = if #paired == 1
				then Panel.device_display_name(paired[1])
				else string.format("%d paired", #paired)
			local paired_bottom_r = if (not state.paired_expanded and not has_available_row) then inner_r else 0
			table.insert(
				disc_rows,
				disclosure_header(
					"bt_paired_disclosure",
					card_inner_w,
					"Paired",
					paired_summary,
					state.paired_expanded,
					{ inner_r, inner_r, paired_bottom_r, paired_bottom_r },
					"toggle_paired_section"
				)
			)
			if state.paired_expanded then
				local paired_content: { ViewNode } = {}
				for idx, dev in ipairs(paired) do
					if idx > 1 then
						table.insert(paired_content, ui.separator({ width = card_inner_w }))
					end
					table.insert(paired_content, build_paired_row(state, dev, card_inner_w))
				end
				table.insert(disc_rows, ui.separator({ width = card_inner_w }))
				table.insert(
					disc_rows,
					ui.col({ key = "bt_paired_section", width = card_inner_w, gap = 0 }, paired_content)
				)
			end
		end

		if has_paired_row and has_available_row then
			table.insert(disc_rows, ui.separator({ width = card_inner_w }))
		end

		if has_available_row then
			local available_summary = if #available == 0
				then (if discovering then "Searching..." else "None")
				else string.format("%d nearby", #available)
			local avail_top_r = if has_paired_row then 0 else inner_r
			local avail_bottom_r = if state.available_expanded then 0 else inner_r
			table.insert(
				disc_rows,
				disclosure_header(
					"bt_available_disclosure",
					card_inner_w,
					"Available",
					available_summary,
					state.available_expanded,
					{ avail_top_r, avail_top_r, avail_bottom_r, avail_bottom_r },
					"toggle_available_section"
				)
			)
			if state.available_expanded then
				table.insert(disc_rows, ui.separator({ width = card_inner_w }))
				if #available > 0 then
					local avail_content: { ViewNode } = {}
					for idx, dev in ipairs(available) do
						if idx > 1 then
							table.insert(avail_content, ui.separator({ width = card_inner_w }))
						end
						table.insert(avail_content, build_available_row(dev, card_inner_w))
					end
					table.insert(
						disc_rows,
						ui.col({ key = "bt_available_section", width = card_inner_w, gap = 0 }, avail_content)
					)
				else
					table.insert(
						disc_rows,
						ui.col({
							key = "bt_available_section",
							width = card_inner_w,
							padding = { v = 10, h = DEVICE_ROW_PAD_X },
						}, {
							ui.text("No nearby devices yet", {
								key = "bt_scanning_hint",
								font_size = 11.5,
								color = "text.base",
							}),
						})
					)
				end
			end
		end

		table.insert(
			list_children,
			ui.col({
				key = "bt_disclosures_card",
				width = inner_width,
				gap = 0,
				padding = 1,
				bg = "surface.raised",
				border_color = "border.subtle",
				border_width = 1,
				radius = CARD_RADIUS,
				clip = true,
			}, disc_rows)
		)
	end

	if #list_children == 0 then
		table.insert(
			list_children,
			ui.text("No Bluetooth devices found. Click Scan to search nearby.", {
				key = "bt_empty_devices",
				font_size = 11.5,
				color = "text.base",
				wrap = true,
			})
		)
	end

	table.insert(
		root_children,
		ui.scroll({
			key = "bt_device_scroll",
			width = inner_width,
			axis = "vertical",
			max_height = scroll_max_h,
			clip = true,
			gap = 12,
		}, list_children)
	)
	table.insert(root_children, footer)

	return ui.col({
		key = "bt_panel_root",
		width = inner_width,
		gap = 12,
		on_key = "panel_key",
	}, root_children)
end

return Panel
