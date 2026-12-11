--!strict
-- kylver.network
-- Native NetworkManager connectivity bar indicator and Wi-Fi list panel.

local Panel = require("panel")

type NetworkState = Panel.NetworkState
type AccessPoint = Panel.AccessPoint

local EXT_ID = "kylver.network"
local BAND_RING = { "auto", "2.4ghz", "5ghz", "6ghz" }

local M = {}

local function apply_access_points(state: NetworkState, raw_list: any)
	if type(raw_list) ~= "table" then
		return
	end
	local list: { AccessPoint } = {}
	for _, ap in ipairs(raw_list) do
		if type(ap) == "table" and type(ap.ssid) == "string" and ap.ssid ~= "" then
			if ap.active == true or ap.known == true then
				state.known_ssids[ap.ssid] = true
			end
			table.insert(list, {
				ssid = ap.ssid,
				bssid = if type(ap.bssid) == "string" then ap.bssid else "",
				strength = if type(ap.strength) == "number" then ap.strength else 0,
				frequency_mhz = if type(ap.frequency_mhz) == "number" then ap.frequency_mhz else 0,
				band = if type(ap.band) == "string" then ap.band else "",
				secured = ap.secured == true,
				active = ap.active == true,
				known = ap.known == true or state.known_ssids[ap.ssid] == true,
				eap = ap.eap == true,
			})
		end
	end
	state.access_points = list
end

local function apply_snapshot(state: NetworkState, snap: any)
	if type(snap) ~= "table" then
		return
	end
	if snap.available ~= nil then
		state.available = snap.available == true
	end
	if snap.wireless_enabled ~= nil then
		state.wireless_enabled = snap.wireless_enabled == true
	end
	if type(snap.connectivity) == "string" then
		state.connectivity = string.lower(snap.connectivity)
	end
	if type(snap.devices) == "table" then
		state.devices = snap.devices
	end

	local eth_dev: any = nil
	local wifi_dev: any = nil
	for _, dev in ipairs(state.devices) do
		if type(dev) == "table" and dev.connected == true then
			if dev.kind == "ethernet" and eth_dev == nil then
				eth_dev = dev
			elseif dev.kind == "wifi" and wifi_dev == nil then
				wifi_dev = dev
			end
		end
	end

	if eth_dev ~= nil then
		state.active_kind = "ethernet"
		state.active_iface = eth_dev.iface or snap.active_iface
		state.ethernet_speed_mbps = eth_dev.speed_mbps or snap.ethernet_speed_mbps
		state.ipv4_address = eth_dev.ipv4_address or snap.ipv4_address
		state.gateway = eth_dev.gateway or snap.gateway
	elseif type(snap.active_kind) == "string" then
		state.active_kind = string.lower(snap.active_kind)
		state.active_iface = snap.active_iface
		state.ethernet_speed_mbps = snap.ethernet_speed_mbps
		state.ipv4_address = snap.ipv4_address
		state.gateway = snap.gateway
	elseif wifi_dev ~= nil then
		state.active_kind = "wifi"
		state.active_iface = wifi_dev.iface
		state.ipv4_address = wifi_dev.ipv4_address
		state.gateway = wifi_dev.gateway
	end

	if snap.active_ssid ~= nil then
		state.active_ssid = snap.active_ssid
	elseif state.active_kind ~= "wifi" then
		state.active_ssid = nil
	end
	if state.active_kind == "disconnected" then
		state.stats = nil
	end
	if type(snap.signal_strength) == "number" then
		state.signal_strength = snap.signal_strength
	end
	if state.active_kind ~= "disconnected" and type(snap.stats) == "table" then
		state.stats = snap.stats
	end
	if type(snap.access_points) == "table" then
		apply_access_points(state, snap.access_points)
	end
end

local function refresh_status(state: NetworkState)
	local ok, snap = pcall(shell.network.status)
	if ok and type(snap) == "table" then
		apply_snapshot(state, snap)
	end
	if #state.access_points == 0 then
		local ok_wifi, aps = pcall(shell.network.wifi_list)
		if ok_wifi and type(aps) == "table" then
			apply_access_points(state, aps)
		end
	end
end

local function refresh_stats(state: NetworkState)
	if state.active_iface == nil then
		return
	end
	local ok, stats = pcall(shell.network.stats, state.active_iface)
	if ok and type(stats) == "table" then
		state.stats = stats
	end
end

local function start_stats_timer(state: NetworkState)
	if state.stats_timer_id ~= nil then
		return
	end
	local ok, tid = pcall(shell.timer.every_ms, 1500, "network.stats_tick")
	if ok and type(tid) == "string" then
		state.stats_timer_id = tid
	end
end

local function stop_stats_timer(state: NetworkState)
	if state.stats_timer_id ~= nil then
		pcall(shell.timer.cancel, state.stats_timer_id)
		state.stats_timer_id = nil
	end
end

local function cancel_copied_timer(state: NetworkState)
	if state.copied_timer_id ~= nil then
		pcall(shell.timer.cancel, state.copied_timer_id)
		state.copied_timer_id = nil
	end
end

local function close_panel_state(state: NetworkState)
	state.panel_open = false
	state.panel_open_by_monitor = {}
	stop_stats_timer(state)
end

local function is_stale_timer(expected_id: string?, payload: any): boolean
	if type(payload) == "table" and type(payload.timer_id) == "string" then
		return payload.timer_id ~= expected_id
	end
	return false
end

local function trigger_scan(state: NetworkState)
	state.scanning = true
	pcall(shell.network.scan)
	refresh_status(state)
	state.scanning = false
end

local function flat_aps(state: NetworkState): { AccessPoint }
	local known, other = Panel.ordered_access_points(state)
	local out: { AccessPoint } = {}
	for _, ap in ipairs(known) do
		table.insert(out, ap)
	end
	for _, ap in ipairs(other) do
		table.insert(out, ap)
	end
	return out
end

local function connect_wifi(state: NetworkState, ssid: string, password: string?, bssid: string?)
	local params: { [string]: any } = {
		ssid = ssid,
	}
	if password ~= nil and password ~= "" then
		params.password = password
	end
	if bssid ~= nil and bssid ~= "" then
		params.bssid = bssid
	end
	if state.selected_band ~= "auto" then
		params.band = state.selected_band
	end
	if state.prompt_eap and state.prompt_identity ~= "" then
		params.identity = state.prompt_identity
	end
	local ok = pcall(shell.network.connect, params)
	if ok then
		state.known_ssids[ssid] = true
		state.status_message = "Connecting to " .. ssid
	else
		state.status_message = "Failed to connect to " .. ssid
	end
	state.prompt_password = ""
	state.prompt_identity = ""
	state.prompt_ssid = nil
	state.prompt_bssid = nil
	state.prompt_eap = false
	state.show_password = false
	refresh_status(state)
end

function M.init(ctx: InitCtx): NetworkState
	local cfg = ctx.config or {}
	local state: NetworkState = {
		config = cfg,
		show_ssid = cfg.show_ssid == true,
		available = false,
		wireless_enabled = true,
		connectivity = "unknown",
		active_kind = "disconnected",
		active_iface = nil,
		active_ssid = nil,
		signal_strength = 0,
		ethernet_speed_mbps = nil,
		ipv4_address = nil,
		gateway = nil,
		devices = {},
		access_points = {},
		known_ssids = {},
		stats = nil,
		selected_band = "auto",
		meta_index = 0,
		copied_field = nil,
		scanning = false,
		panel_open = false,
		panel_open_by_monitor = {},
		focused_ap_index = 1,
		prompt_ssid = nil,
		prompt_bssid = nil,
		prompt_eap = false,
		prompt_identity = "",
		prompt_password = "",
		show_password = false,
		status_message = nil,
		stats_timer_id = nil,
		copied_timer_id = nil,
	}

	pcall(shell.network.on_change)
	pcall(shell.network.on_connectivity)
	pcall(shell.ipc.register, EXT_ID)
	refresh_status(state)
	return state
end

function M.render_bar(state: NetworkState, monitor_ctx: MonitorCtx): ViewNode
	local mon = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else "primary"
	local mon_open = monitor_ctx.panel_open == true
	state.panel_open_by_monitor[mon] = mon_open
	local any_open = false
	for _, open in pairs(state.panel_open_by_monitor) do
		if open then
			any_open = true
			break
		end
	end
	if any_open then
		if not state.panel_open then
			state.panel_open = true
			start_stats_timer(state)
		end
	elseif state.panel_open then
		close_panel_state(state)
	end

	local glyph, color, opacity = Panel.status_glyph(state)
	local label: string? = nil
	if
		monitor_ctx.vertical ~= true
		and state.show_ssid
		and state.active_kind == "wifi"
		and state.active_ssid ~= nil
		and state.active_ssid ~= ""
	then
		label = state.active_ssid
	end

	return ui.bar_icon_button({
		key = "network_bar_btn",
		glyph = glyph,
		label = label,
		slot = "icon",
		active = mon_open,
		color = color,
		opacity = opacity,
		tooltip = Panel.bar_tooltip(state),
		on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
		on_secondary_press = "scan_wifi",
	})
end

function M.render_panel(state: NetworkState, panel_ctx: PanelCtx): ViewNode
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: NetworkState, action_id: string, payload: JsonValue)
	local p: { [string]: any } = if type(payload) == "table" then payload :: { [string]: any } else {}

	if action_id == "toggle_panel" then
		local monitor: string? = if type(p.monitor) == "string" and p.monitor ~= "" then p.monitor else nil
		if state.panel_open then
			close_panel_state(state)
			pcall(shell.ui.toggle_panel, EXT_ID, monitor)
		else
			state.panel_open = true
			state.panel_open_by_monitor[monitor or "primary"] = true
			pcall(shell.ui.toggle_panel, EXT_ID, monitor)
			trigger_scan(state)
			refresh_stats(state)
			start_stats_timer(state)
		end
	elseif action_id == "scan_wifi" then
		trigger_scan(state)
	elseif action_id == "cycle_meta" then
		state.meta_index += 1
		state.status_message = nil
	elseif action_id == "toggle_radio" then
		local next_enabled = not state.wireless_enabled
		if type(payload) == "boolean" then
			next_enabled = payload
		elseif type(p.checked) == "boolean" then
			next_enabled = p.checked
		end
		state.wireless_enabled = next_enabled
		pcall(shell.network.set_radio, next_enabled)
		refresh_status(state)
	elseif action_id == "open_captive_portal" then
		pcall(shell.network.call, "open_captive_portal")
	elseif action_id == "copy_text" then
		if type(p.text) == "string" and p.text ~= "" then
			pcall(shell.clipboard.copy, p.text)
			state.copied_field = if type(p.field) == "string" then p.field else nil
			cancel_copied_timer(state)
			local ok, tid = pcall(shell.timer.after_ms, 1500, "network.clear_copied")
			if ok and type(tid) == "string" then
				state.copied_timer_id = tid
			end
		end
	elseif action_id == "set_band" then
		local band = if type(payload) == "table" then p.band else payload
		if type(band) == "string" and band ~= "" then
			state.selected_band = band
		end
	elseif action_id == "disconnect" then
		local iface: string? = if type(p.iface) == "string" then p.iface else state.active_iface
		pcall(shell.network.disconnect, iface)
		refresh_status(state)
	elseif action_id == "forget_wifi" then
		local ssid = if type(payload) == "table" then p.ssid else payload
		if type(ssid) == "string" and ssid ~= "" then
			pcall(shell.network.forget, ssid)
			state.known_ssids[ssid] = nil
			refresh_status(state)
		end
	elseif action_id == "select_ap" then
		if type(p.ssid) == "string" and p.ssid ~= "" then
			local secured = p.secured == true
			local known = p.known == true or state.known_ssids[p.ssid] == true
			local bssid: string? = if type(p.bssid) == "string" then p.bssid else nil
			if secured and not known then
				state.prompt_ssid = p.ssid
				state.prompt_bssid = bssid
				state.prompt_eap = p.eap == true
				state.prompt_identity = ""
				state.prompt_password = ""
				state.show_password = false
			else
				connect_wifi(state, p.ssid, nil, bssid)
			end
		end
	elseif action_id == "toggle_prompt_eap" then
		state.prompt_eap = not state.prompt_eap
	elseif action_id == "identity_change" then
		if type(payload) == "string" then
			state.prompt_identity = payload
		elseif type(p.value) == "string" then
			state.prompt_identity = p.value
		end
	elseif action_id == "password_change" then
		if type(payload) == "string" then
			state.prompt_password = payload
		elseif type(p.value) == "string" then
			state.prompt_password = p.value
		end
	elseif action_id == "toggle_password_visibility" then
		state.show_password = not state.show_password
	elseif action_id == "password_cancel" then
		state.prompt_ssid = nil
		state.prompt_bssid = nil
		state.prompt_password = ""
		state.prompt_identity = ""
		state.show_password = false
	elseif action_id == "password_submit" then
		if type(payload) == "string" then
			state.prompt_password = payload
		elseif type(p.value) == "string" then
			state.prompt_password = p.value
		end
		if state.prompt_ssid ~= nil then
			connect_wifi(state, state.prompt_ssid, state.prompt_password, state.prompt_bssid)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then tostring(p.key or "") else tostring(payload or "")
		local aps = flat_aps(state)
		if key == "j" or key == "Down" then
			if #aps > 0 then
				state.focused_ap_index = math.min(#aps, state.focused_ap_index + 1)
			end
		elseif key == "k" or key == "Up" then
			if #aps > 0 then
				state.focused_ap_index = math.max(1, state.focused_ap_index - 1)
			end
		elseif key == "h" or key == "Left" then
			local idx = 1
			for i, b in ipairs(BAND_RING) do
				if b == state.selected_band then
					idx = i
					break
				end
			end
			state.selected_band = BAND_RING[if idx <= 1 then #BAND_RING else idx - 1]
		elseif key == "l" or key == "Right" then
			local idx = 1
			for i, b in ipairs(BAND_RING) do
				if b == state.selected_band then
					idx = i
					break
				end
			end
			state.selected_band = BAND_RING[if idx >= #BAND_RING then 1 else idx + 1]
		elseif key == "r" then
			trigger_scan(state)
		elseif key == "w" then
			state.wireless_enabled = not state.wireless_enabled
			pcall(shell.network.set_radio, state.wireless_enabled)
			refresh_status(state)
		elseif key == "Escape" then
			if state.prompt_ssid ~= nil then
				state.prompt_ssid = nil
				state.prompt_password = ""
				state.show_password = false
			else
				close_panel_state(state)
				pcall(shell.ui.close_panel, EXT_ID)
			end
		end
	end
end

function M.on_event(state: NetworkState, topic: string, payload: JsonValue): boolean?
	if topic == "network.stats_tick" then
		if is_stale_timer(state.stats_timer_id, payload) then
			return false
		end
		if not state.panel_open then
			stop_stats_timer(state)
			return false
		end
		state.meta_index += 1
		refresh_stats(state)
		return true
	elseif topic == "network.clear_copied" then
		if is_stale_timer(state.copied_timer_id, payload) then
			return false
		end
		state.copied_timer_id = nil
		state.copied_field = nil
		return true
	elseif topic == "network.connectivity" then
		if type(payload) == "string" then
			state.connectivity = string.lower(payload)
		elseif type(payload) == "table" and type((payload :: any).connectivity) == "string" then
			state.connectivity = string.lower((payload :: any).connectivity)
		else
			refresh_status(state)
		end
		return true
	elseif string.sub(topic, 1, 7) == "network" then
		if type(payload) == "table" then
			apply_snapshot(state, payload)
		else
			refresh_status(state)
		end
		return true
	end
	return false
end

function M.on_ipc(state: NetworkState, action: string, args: { JsonValue }): JsonValue
	if action == "status" then
		return {
			active_kind = state.active_kind,
			active_ssid = state.active_ssid,
			active_iface = state.active_iface,
			connectivity = state.connectivity,
			signal_strength = state.signal_strength,
			wireless_enabled = state.wireless_enabled,
			ipv4_address = state.ipv4_address,
			gateway = state.gateway,
		}
	elseif action == "toggle" then
		if state.panel_open then
			close_panel_state(state)
		else
			state.panel_open = true
			trigger_scan(state)
			refresh_stats(state)
			start_stats_timer(state)
		end
		pcall(shell.ui.toggle_panel, EXT_ID)
		return { open = state.panel_open }
	elseif action == "scan" then
		trigger_scan(state)
		return { ok = true, count = #state.access_points }
	elseif action == "radio" then
		local desired = not state.wireless_enabled
		if type(args[1]) == "boolean" then
			desired = args[1]
		elseif args[1] == "on" then
			desired = true
		elseif args[1] == "off" then
			desired = false
		end
		state.wireless_enabled = desired
		pcall(shell.network.set_radio, desired)
		return { wireless_enabled = state.wireless_enabled }
	end
	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: NetworkState, new_config: JsonObject)
	state.config = new_config or {}
	state.show_ssid = state.config.show_ssid == true
end

function M.destroy(state: NetworkState)
	close_panel_state(state)
	cancel_copied_timer(state)
end

return M
