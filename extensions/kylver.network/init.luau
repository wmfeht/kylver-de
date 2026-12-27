--!strict
-- SPDX-License-Identifier: MIT

local Panel = require("panel")

type NetworkState = Panel.NetworkState
type NetStats = Panel.NetStats
type AccessPoint = Panel.AccessPoint
type VpnConnection = Panel.VpnConnection

local EXT_ID = "kylver.network"
local BAND_RING = { "auto", "2.4ghz", "5ghz", "6ghz" }

local M = {}

local function trim(s: string): string
	return (string.match(s, "^%s*(.-)%s*$") or "")
end

local function compute_fingerprint(state: NetworkState): string
	local parts: { string } = {
		if state.available then "1" else "0",
		if state.wireless_enabled then "1" else "0",
		state.connectivity,
		state.active_kind,
		state.active_iface or "",
		state.default_iface or "",
		state.active_ssid or "",
		tostring(math.floor(state.signal_strength)),
		if state.ethernet_speed_mbps ~= nil then tostring(state.ethernet_speed_mbps) else "",
		state.ipv4_address or "",
		state.gateway or "",
		state.active_vpn or "",
	}

	table.insert(parts, "D:" .. tostring(#state.devices))
	for _, dev in ipairs(state.devices) do
		if type(dev) == "table" then
			table.insert(
				parts,
				string.format(
					"%s|%s|%s|%s|%s|%s",
					tostring(dev.iface or ""),
					tostring(dev.kind or ""),
					if dev.connected == true then "1" else "0",
					if dev.default_route == true then "1" else "0",
					tostring(dev.speed_mbps or ""),
					tostring(dev.ipv4_address or "")
				)
			)
		end
	end

	table.insert(parts, "V:" .. tostring(#state.vpns))
	for _, vpn in ipairs(state.vpns) do
		table.insert(
			parts,
			string.format(
				"%s|%s|%s|%s|%d|%s",
				vpn.uuid,
				vpn.name,
				vpn.vpn_type,
				if vpn.active then "1" else "0",
				vpn.state,
				vpn.active_path or ""
			)
		)
	end

	table.insert(parts, "A:" .. tostring(#state.access_points))
	for _, ap in ipairs(state.access_points) do
		table.insert(
			parts,
			string.format(
				"%s|%s|%d|%s|%s|%s|%s|%s",
				ap.ssid,
				ap.bssid,
				math.floor(ap.strength),
				ap.band,
				if ap.secured then "1" else "0",
				if ap.active then "1" else "0",
				if ap.known then "1" else "0",
				if ap.eap then "1" else "0"
			)
		)
	end

	local stat_ifaces: { string } = {}
	for iface, _ in pairs(state.stats_by_iface) do
		table.insert(stat_ifaces, iface)
	end
	table.sort(stat_ifaces)
	for _, iface in ipairs(stat_ifaces) do
		local st = state.stats_by_iface[iface]
		table.insert(
			parts,
			string.format(
				"SI:%s|%d|%d|%.1f|%.1f|%s",
				st.iface,
				math.floor(st.rx_bytes),
				math.floor(st.tx_bytes),
				st.rx_bytes_per_sec,
				st.tx_bytes_per_sec,
				if st.packet_loss_pct ~= nil then string.format("%.2f", st.packet_loss_pct) else "none"
			)
		)
	end

	if state.stats ~= nil then
		table.insert(
			parts,
			string.format(
				"S:%s|%d|%d|%.1f|%.1f|%s",
				state.stats.iface,
				math.floor(state.stats.rx_bytes),
				math.floor(state.stats.tx_bytes),
				state.stats.rx_bytes_per_sec,
				state.stats.tx_bytes_per_sec,
				if state.stats.packet_loss_pct ~= nil then string.format("%.2f", state.stats.packet_loss_pct) else "none"
			)
		)
	else
		table.insert(parts, "S:")
	end

	return table.concat(parts, ";")
end

local function update_fingerprint(state: NetworkState): boolean
	local next_fp = compute_fingerprint(state)
	local changed = next_fp ~= state.fingerprint
	state.fingerprint = next_fp
	return changed
end

local function apply_access_points(state: NetworkState, raw_list: { WifiAccessPoint })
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

local function derive_active_vpn(vpns: { VpnConnection }): string?
	for _, vpn in ipairs(vpns) do
		if vpn.active or vpn.state == 2 then
			return vpn.name
		end
	end
	return nil
end

local function apply_vpns(state: NetworkState, raw_list: { VpnConnection })
	if type(raw_list) ~= "table" then
		return
	end
	local list: { VpnConnection } = {}
	for _, raw in ipairs(raw_list) do
		if type(raw) == "table" and type(raw.uuid) == "string" and raw.uuid ~= "" then
			local name = if type(raw.name) == "string" and raw.name ~= "" then raw.name else raw.uuid
			local vpn_type = if type(raw.vpn_type) == "string" and raw.vpn_type ~= ""
				then string.lower(raw.vpn_type)
				else "vpn"
			local vpn_state = if type(raw.state) == "number"
				then math.floor(raw.state)
				elseif raw.active == true then 2
				else 0
			local active = (raw.active == true) or (vpn_state == 2)
			local settings_path: string? = if type(raw.settings_path) == "string" and raw.settings_path ~= ""
				then raw.settings_path
				else nil
			local active_path: string? = if type(raw.active_path) == "string" and raw.active_path ~= ""
				then raw.active_path
				else nil
			table.insert(list, {
				uuid = raw.uuid,
				name = name,
				vpn_type = vpn_type,
				active = active,
				state = vpn_state,
				settings_path = settings_path,
				active_path = active_path,
			})
		end
	end
	state.vpns = list
end

local function is_network_snapshot(snap: any): boolean
	if type(snap) ~= "table" then
		return false
	end
	return snap.available ~= nil
		or snap.wireless_enabled ~= nil
		or type(snap.connectivity) == "string"
		or type(snap.active_kind) == "string"
		or type(snap.devices) == "table"
		or type(snap.access_points) == "table"
		or type(snap.vpns) == "table"
		or snap.active_vpn ~= nil
		or type(snap.stats) == "table"
end

local function record_stats(state: NetworkState, raw: any, fallback_iface: string?)
	if type(raw) ~= "table" then
		return
	end
	local iface: string? = if type(raw.iface) == "string" and raw.iface ~= "" then raw.iface else fallback_iface
	if iface == nil or iface == "" then
		return
	end
	local loss: number? = if type(raw.packet_loss_pct) == "number" then raw.packet_loss_pct else nil
	local entry: NetStats = {
		iface = iface,
		rx_bytes = if type(raw.rx_bytes) == "number" then raw.rx_bytes else 0,
		tx_bytes = if type(raw.tx_bytes) == "number" then raw.tx_bytes else 0,
		rx_bytes_per_sec = if type(raw.rx_bytes_per_sec) == "number" then raw.rx_bytes_per_sec else 0,
		tx_bytes_per_sec = if type(raw.tx_bytes_per_sec) == "number" then raw.tx_bytes_per_sec else 0,
		packet_loss_pct = loss,
	}
	state.stats_by_iface[iface] = entry
	if state.active_iface == nil or iface == state.active_iface then
		state.stats = entry
	end
end

local function prune_disconnected_state(state: NetworkState)
	local connected: { [string]: boolean } = {}
	for _, dev in ipairs(state.devices) do
		if type(dev) == "table" and dev.connected == true and type(dev.iface) == "string" and dev.iface ~= "" then
			connected[dev.iface] = true
		end
	end
	if next(connected) == nil then
		if state.active_kind ~= "disconnected" and state.active_iface ~= nil and state.active_iface ~= "" then
			connected[state.active_iface] = true
		end
	end
	for iface, _ in pairs(state.stats_by_iface) do
		if not connected[iface] then
			state.stats_by_iface[iface] = nil
		end
	end
	for iface, _ in pairs(state.expanded_connections) do
		if not connected[iface] then
			state.expanded_connections[iface] = nil
		end
	end
	if state.stats ~= nil and not connected[state.stats.iface] then
		state.stats = nil
	end
end

local function apply_network_snapshot(state: NetworkState, snap: any): boolean
	if not is_network_snapshot(snap) then
		return false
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

	local explicit_default_dev: any = nil
	local snap_iface_dev: any = nil
	local snap_kind_dev: any = nil
	local eth_dev: any = nil
	local wifi_dev: any = nil
	for _, dev in ipairs(state.devices) do
		if type(dev) == "table" and dev.connected == true then
			if dev.default_route == true and explicit_default_dev == nil then
				explicit_default_dev = dev
			end
			if type(snap.active_iface) == "string" and dev.iface == snap.active_iface then
				snap_iface_dev = dev
			end
			if type(snap.active_kind) == "string" and dev.kind == string.lower(snap.active_kind) and snap_kind_dev == nil then
				snap_kind_dev = dev
			end
			if dev.kind == "ethernet" and eth_dev == nil then
				eth_dev = dev
			elseif dev.kind == "wifi" and wifi_dev == nil then
				wifi_dev = dev
			end
		end
	end

	local primary_dev = explicit_default_dev or snap_iface_dev or snap_kind_dev or eth_dev or wifi_dev
	if primary_dev ~= nil then
		state.active_kind = string.lower(primary_dev.kind)
		state.active_iface = primary_dev.iface or snap.active_iface
		state.default_iface = state.active_iface
		state.ethernet_speed_mbps = if state.active_kind == "ethernet"
			then (primary_dev.speed_mbps or snap.ethernet_speed_mbps)
			else (if eth_dev ~= nil then eth_dev.speed_mbps else nil)
		state.ipv4_address = primary_dev.ipv4_address or snap.ipv4_address
		state.gateway = primary_dev.gateway or snap.gateway
	elseif type(snap.active_kind) == "string" then
		state.active_kind = string.lower(snap.active_kind)
		state.active_iface = snap.active_iface
		state.default_iface = snap.active_iface
		state.ethernet_speed_mbps = snap.ethernet_speed_mbps
		state.ipv4_address = snap.ipv4_address
		state.gateway = snap.gateway
	end

	if snap.active_ssid ~= nil then
		state.active_ssid = snap.active_ssid
	elseif state.active_kind ~= "wifi" and wifi_dev == nil then
		state.active_ssid = nil
	end
	if state.active_kind == "disconnected" then
		state.stats = nil
		state.default_iface = nil
	end
	if type(snap.signal_strength) == "number" then
		state.signal_strength = snap.signal_strength
	end
	prune_disconnected_state(state)
	if type(snap.stats_by_iface) == "table" then
		for iface, dev_stats in pairs(snap.stats_by_iface) do
			if type(iface) == "string" then
				record_stats(state, dev_stats, iface)
			end
		end
	end
	for _, dev in ipairs(state.devices) do
		if type(dev) == "table" and dev.connected == true and type(dev.stats) == "table" then
			record_stats(state, dev.stats, dev.iface)
		end
	end
	if state.active_kind ~= "disconnected" and type(snap.stats) == "table" then
		record_stats(state, snap.stats, state.active_iface)
	end
	if type(snap.access_points) == "table" then
		apply_access_points(state, snap.access_points)
	end
	if type(snap.vpns) == "table" then
		apply_vpns(state, snap.vpns)
	end
	if type(snap.active_vpn) == "string" then
		state.active_vpn = if snap.active_vpn ~= "" then snap.active_vpn else nil
	elseif type(snap.vpns) == "table" then
		state.active_vpn = derive_active_vpn(state.vpns)
	elseif snap.available ~= nil or type(snap.active_kind) == "string" then
		state.active_vpn = nil
	end
	return update_fingerprint(state)
end

local function refresh_status(state: NetworkState): boolean
	local prev_fp = state.fingerprint
	local had_vpns_in_snap = false
	local had_active_vpn_in_snap = false
	local ok, snap: any = pcall(shell.network.status)
	if ok and type(snap) == "table" then
		had_vpns_in_snap = type(snap.vpns) == "table"
		had_active_vpn_in_snap = type(snap.active_vpn) == "string" and snap.active_vpn ~= ""
		apply_network_snapshot(state, snap)
	end
	if #state.access_points == 0 then
		local ok_wifi, aps = pcall(shell.network.wifi_list)
		if ok_wifi and type(aps) == "table" then
			apply_access_points(state, aps)
		end
	end
	if not had_vpns_in_snap then
		local ok_vpn, vpns: any = pcall(shell.network.vpn_list)
		if ok_vpn and type(vpns) == "table" and (#vpns > 0 or vpns.ok == nil) then
			apply_vpns(state, vpns)
			if not had_active_vpn_in_snap then
				state.active_vpn = derive_active_vpn(state.vpns)
			end
		end
	end
	local next_fp = compute_fingerprint(state)
	state.fingerprint = next_fp
	return next_fp ~= prev_fp
end

local function refresh_stats(state: NetworkState)
	local conns = Panel.active_connections(state)
	local updated = false
	for _, conn in ipairs(conns) do
		local ok, stats = pcall(shell.network.stats, conn.iface)
		if ok and type(stats) == "table" then
			local target_iface = if type(stats.iface) == "string" and stats.iface ~= ""
				then stats.iface
				else conn.iface
			record_stats(state, stats, target_iface)
			updated = true
		end
	end
	if updated then
		state.fingerprint = compute_fingerprint(state)
	end
end

local function start_stats_timer(state: NetworkState)
	if state.stats_timer_id ~= nil then
		return
	end
	local ok, tid = pcall(shell.timer.every_ms, 1500, "network.stats_tick", nil)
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
	state.keyboard_nav = false
	state.status_message = nil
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

local function toggle_panel_state(state: NetworkState, monitor: string?)
	local ok, res: any = pcall(shell.ui.toggle_panel, EXT_ID, monitor)
	local next_open: boolean
	if ok and type(res) == "table" and type(res.visible) == "boolean" then
		next_open = res.visible
	else
		next_open = not state.panel_open
	end
	if next_open then
		state.panel_open = true
		state.panel_open_by_monitor[monitor or "primary"] = true
		trigger_scan(state)
		refresh_stats(state)
		start_stats_timer(state)
	else
		close_panel_state(state)
	end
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

local function call_succeeded(ok: boolean, res: any): boolean
	if not ok then
		return false
	end
	if type(res) == "table" and res.ok == false then
		return false
	end
	return true
end

local function extract_vpn_target(raw: any): string?
	if type(raw) == "string" then
		local trimmed = trim(raw)
		return if trimmed ~= "" then trimmed else nil
	end
	if type(raw) == "table" then
		local field = raw.uuid or raw.name or raw.id or raw.vpn
		if type(field) == "string" then
			local trimmed = trim(field)
			return if trimmed ~= "" then trimmed else nil
		end
	end
	return nil
end

local function find_vpn(state: NetworkState, target: string): VpnConnection?
	for _, vpn in ipairs(state.vpns) do
		if vpn.uuid == target then
			return vpn
		end
	end

	local exact: { VpnConnection } = {}
	for _, vpn in ipairs(state.vpns) do
		if vpn.name == target then
			table.insert(exact, vpn)
		end
	end
	if #exact == 1 then
		return exact[1]
	elseif #exact > 1 then
		return nil
	end

	local lower = string.lower(target)
	local ci: { VpnConnection } = {}
	for _, vpn in ipairs(state.vpns) do
		if string.lower(vpn.name) == lower then
			table.insert(ci, vpn)
		end
	end
	if #ci == 1 then
		return ci[1]
	end
	return nil
end

local function vpn_connect(state: NetworkState, target: string): (boolean, any)
	local matched = find_vpn(state, target)
	local call_target = if matched ~= nil then matched.uuid else target
	local display_name = if matched ~= nil then matched.name else target
	local ok, res: any = pcall(shell.network.vpn_connect, call_target)
	local succeeded = call_succeeded(ok, res)
	if succeeded then
		state.status_message = "Connecting to " .. display_name
	else
		state.status_message = "Failed to connect to " .. display_name
	end
	refresh_status(state)
	return succeeded, res
end

local function vpn_disconnect(state: NetworkState, target: string): (boolean, any)
	local matched = find_vpn(state, target)
	local call_target = if matched ~= nil then matched.uuid else target
	local display_name = if matched ~= nil then matched.name else target
	local ok, res: any = pcall(shell.network.vpn_disconnect, call_target)
	local succeeded = call_succeeded(ok, res)
	if succeeded then
		state.status_message = "Disconnecting " .. display_name
	else
		state.status_message = "Failed to disconnect " .. display_name
	end
	refresh_status(state)
	return succeeded, res
end

local function serialize_vpns_for_ipc(vpns: { VpnConnection }): { JsonValue }
	local out: { JsonValue } = {}
	for _, vpn in ipairs(vpns) do
		local entry: JsonObject = {
			uuid = vpn.uuid,
			name = vpn.name,
			vpn_type = vpn.vpn_type,
			active = vpn.active,
			state = vpn.state,
			settings_path = vpn.settings_path,
			active_path = vpn.active_path,
		}
		table.insert(out, entry)
	end
	return out
end

local function connect_wifi(state: NetworkState, ssid: string, password: string?, bssid: string?)
	local params: JsonObject = {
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
	local raw_cfg: any = ctx.config
	local cfg: { [string]: any } = if type(raw_cfg) == "table" then raw_cfg else {}
	local state: NetworkState = {
		config = cfg,
		show_ssid = cfg.show_ssid == true,
		available = false,
		wireless_enabled = true,
		connectivity = "unknown",
		active_kind = "disconnected",
		active_iface = nil,
		active_ssid = nil,
		default_iface = nil,
		signal_strength = 0,
		ethernet_speed_mbps = nil,
		ipv4_address = nil,
		gateway = nil,
		devices = {},
		access_points = {},
		known_ssids = {},
		vpns = {},
		active_vpn = nil,
		stats = nil,
		stats_by_iface = {},
		expanded_connections = {},
		vpn_expanded = false,
		network_tab = "available",
		selected_band = "auto",
		meta_index = 0,
		copied_field = nil,
		scanning = false,
		panel_open = false,
		panel_open_by_monitor = {},
		focused_ap_index = 1,
		keyboard_nav = false,
		prompt_generation = 0,
		prompt_ssid = nil,
		prompt_bssid = nil,
		prompt_eap = false,
		prompt_identity = "",
		prompt_password = "",
		show_password = false,
		status_message = nil,
		stats_timer_id = nil,
		copied_timer_id = nil,
		fingerprint = "",
	}

	pcall(shell.network.on_change, nil)
	pcall(shell.network.on_connectivity, nil)
	pcall(shell.ipc.register, EXT_ID, nil)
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

	local vertical = monitor_ctx.vertical == true
	local glyph, color, opacity = Panel.status_glyph(state)
	local tooltip = Panel.bar_tooltip(state)
	local label: string? = nil
	if
		not vertical
		and state.show_ssid
		and state.active_kind == "wifi"
		and state.active_ssid ~= nil
		and state.active_ssid ~= ""
	then
		label = state.active_ssid
	end

	if Panel.has_active_vpn(state) then
		local bar_thickness = if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
			then monitor_ctx.bar_thickness
			else 32
		local fg_color: string = color or (if mon_open then "accent" else "bar.fg")
		local bg_color: string? = if mon_open then "accent.bg" else nil
		local vpn_badge = ui.box({
			key = "network_vpn_badge",
			align = "center",
			justify = "center",
			padding = if vertical then { v = 1, h = 2 } else { v = 1, h = 3 },
			radius = 999,
			bg = "accent.bg",
			border_color = "accent",
			border_width = 1,
		}, {
			ui.icon({
				key = "network_vpn_badge_icon",
				glyph = "󰦝",
				size = if vertical then 10 else 11,
				color = "accent",
			}),
		})

		if vertical then
			return ui.col({
				key = "network_bar_btn",
				width = bar_thickness,
				align = "center",
				justify = "center",
				gap = 2,
				padding = { v = 4, h = 2 },
				radius = 6,
				bg = bg_color,
				opacity = opacity,
				hover_bg = "hover",
				tooltip = tooltip,
				on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
				on_secondary_press = "scan_wifi",
			}, {
				ui.icon({
					key = "network_bar_primary_icon",
					glyph = glyph,
					size = 13,
					color = fg_color,
				}),
				vpn_badge,
			})
		end

		local row_children: { ViewNode } = {
			ui.icon({
				key = "network_bar_primary_icon",
				glyph = glyph,
				size = 14,
				color = fg_color,
			}),
		}
		if label ~= nil then
			table.insert(
				row_children,
				ui.text(label, {
					key = "network_bar_ssid",
					font_size = 11,
					font_weight = "medium",
					color = fg_color,
				})
			)
		end
		table.insert(row_children, vpn_badge)

		return ui.row({
			key = "network_bar_btn",
			height = bar_thickness,
			align = "center",
			justify = "center",
			gap = 4,
			padding = { v = 2, h = 6 },
			radius = 6,
			bg = bg_color,
			opacity = opacity,
			hover_bg = "hover",
			tooltip = tooltip,
			on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
			on_secondary_press = "scan_wifi",
		}, row_children)
	end

	return ui.bar_icon_button({
		key = "network_bar_btn",
		glyph = glyph,
		label = label,
		slot = "icon",
		active = mon_open,
		color = color,
		opacity = opacity,
		tooltip = tooltip,
		on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
		on_secondary_press = "scan_wifi",
	})
end

function M.render_panel(state: NetworkState, panel_ctx: PanelCtx): ViewNode
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: NetworkState, action_id: string, payload: JsonValue)
	local raw_payload: any = payload
	local p: { [string]: any } = if type(raw_payload) == "table" then raw_payload else {}

	if action_id == "toggle_panel" then
		local monitor: string? = if type(p.monitor) == "string" and p.monitor ~= "" then p.monitor else nil
		toggle_panel_state(state, monitor)
	elseif action_id == "scan_wifi" then
		trigger_scan(state)
	elseif action_id == "cycle_meta" then
		state.meta_index += 1
		state.status_message = nil
	elseif action_id == "toggle_connection_details" then
		local iface = if type(payload) == "table" then p.iface else payload
		if type(iface) == "string" and iface ~= "" then
			state.expanded_connections[iface] = not (state.expanded_connections[iface] == true)
		end
	elseif action_id == "toggle_vpn_section" then
		state.vpn_expanded = not state.vpn_expanded
	elseif action_id == "set_network_tab" then
		local tab = if type(payload) == "table" then p.value else payload
		if tab == "available" or tab == "known" then
			state.network_tab = tab
			state.focused_ap_index = 1
			state.keyboard_nav = false
		end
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
		pcall(shell.network.call, "open_captive_portal", nil)
	elseif action_id == "copy_text" then
		if type(p.text) == "string" and p.text ~= "" then
			pcall(shell.clipboard.copy, p.text)
			state.copied_field = if type(p.field) == "string" then p.field else nil
			cancel_copied_timer(state)
			local ok, tid = pcall(shell.timer.after_ms, 1500, "network.clear_copied", nil)
			if ok and type(tid) == "string" then
				state.copied_timer_id = tid
			end
		end
	elseif action_id == "set_band" then
		local band = if type(payload) == "table" then p.band else payload
		if type(band) == "string" and band ~= "" then
			state.selected_band = band
		end
	elseif action_id == "vpn_connect" then
		local target = extract_vpn_target(raw_payload)
		if target ~= nil then
			vpn_connect(state, target)
		end
	elseif action_id == "vpn_disconnect" then
		local target = extract_vpn_target(raw_payload)
		if target ~= nil then
			vpn_disconnect(state, target)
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
				state.prompt_generation += 1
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
				state.keyboard_nav = true
				state.focused_ap_index = math.min(#aps, state.focused_ap_index + 1)
			end
		elseif key == "k" or key == "Up" then
			if #aps > 0 then
				state.keyboard_nav = true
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
		local changed: boolean
		if type(payload) == "string" then
			state.connectivity = string.lower(payload)
			changed = update_fingerprint(state)
		elseif type(payload) == "table" and type((payload :: any).connectivity) == "string" then
			state.connectivity = string.lower((payload :: any).connectivity)
			changed = update_fingerprint(state)
		else
			changed = refresh_status(state)
		end
		if changed then
			state.status_message = nil
		end
		return changed
	elseif string.sub(topic, 1, 7) == "network" then
		local changed: boolean
		if is_network_snapshot(payload) then
			changed = apply_network_snapshot(state, payload)
		else
			changed = refresh_status(state)
		end
		if changed then
			state.status_message = nil
		end
		return changed
	end
	return false
end

function M.on_ipc(state: NetworkState, action: string, args: { JsonValue }): JsonValue
	local arg1: any = if type(args) == "table" then args[1] else nil

	if action == "status" then
		local out: JsonObject = {
			active_kind = state.active_kind,
			active_ssid = state.active_ssid,
			active_iface = state.active_iface,
			connectivity = state.connectivity,
			signal_strength = state.signal_strength,
			wireless_enabled = state.wireless_enabled,
			ipv4_address = state.ipv4_address,
			gateway = state.gateway,
			active_vpn = state.active_vpn,
			vpns = serialize_vpns_for_ipc(state.vpns),
		}
		return out
	elseif action == "toggle" then
		toggle_panel_state(state, nil)
		local out: JsonObject = { open = state.panel_open }
		return out
	elseif action == "scan" then
		trigger_scan(state)
		local out: JsonObject = { ok = true, count = #state.access_points }
		return out
	elseif action == "radio" then
		local desired = not state.wireless_enabled
		if type(arg1) == "boolean" then
			desired = arg1
		elseif arg1 == "on" then
			desired = true
		elseif arg1 == "off" then
			desired = false
		end
		state.wireless_enabled = desired
		pcall(shell.network.set_radio, desired)
		local out: JsonObject = { wireless_enabled = state.wireless_enabled }
		return out
	elseif action == "vpn_connect" then
		local target = extract_vpn_target(arg1)
		if target == nil then
			local err_out: JsonObject = { ok = false, error = "vpn_connect requires a VPN uuid or name" }
			return err_out
		end
		local ok, res = vpn_connect(state, target)
		if not ok then
			local err_msg = if type(res) == "table" and type(res.error) == "string"
				then res.error
				elseif type(res) == "string" then res
				else "vpn_connect failed"
			local err_out: JsonObject = { ok = false, target = target, error = err_msg }
			return err_out
		end
		local out: JsonObject = {
			ok = true,
			target = target,
			active_vpn = state.active_vpn,
		}
		return out
	elseif action == "vpn_disconnect" then
		local target = extract_vpn_target(arg1)
		if target == nil then
			local err_out: JsonObject = { ok = false, error = "vpn_disconnect requires a VPN uuid or name" }
			return err_out
		end
		local ok, res = vpn_disconnect(state, target)
		if not ok then
			local err_msg = if type(res) == "table" and type(res.error) == "string"
				then res.error
				elseif type(res) == "string" then res
				else "vpn_disconnect failed"
			local err_out: JsonObject = { ok = false, target = target, error = err_msg }
			return err_out
		end
		local out: JsonObject = {
			ok = true,
			target = target,
			active_vpn = state.active_vpn,
		}
		return out
	end
	local err_out: JsonObject = { ok = false, error = "unknown action: " .. tostring(action) }
	return err_out
end

function M.on_config_changed(state: NetworkState, new_config: JsonObject)
	local raw_cfg: any = new_config
	local cfg: { [string]: any } = if type(raw_cfg) == "table" then raw_cfg else {}
	state.config = cfg
	state.show_ssid = state.config.show_ssid == true
end

function M.destroy(state: NetworkState)
	close_panel_state(state)
	cancel_copied_timer(state)
end

return M
