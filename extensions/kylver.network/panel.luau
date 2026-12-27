--!strict
-- SPDX-License-Identifier: MIT

export type AccessPoint = {
	ssid: string,
	bssid: string,
	strength: number,
	frequency_mhz: number,
	band: string,
	secured: boolean,
	active: boolean,
	known: boolean?,
	eap: boolean?,
}

export type NetStats = {
	iface: string,
	rx_bytes: number,
	tx_bytes: number,
	rx_bytes_per_sec: number,
	tx_bytes_per_sec: number,
	packet_loss_pct: number?,
}

export type ActiveConnection = {
	iface: string,
	kind: string,
	title: string,
	is_default: boolean,
	speed_mbps: number?,
	signal_strength: number?,
	band: string?,
	ipv4_address: string?,
	gateway: string?,
	stats: NetStats?,
}

export type VpnConnection = {
	uuid: string,
	name: string,
	vpn_type: string,
	active: boolean,
	state: number,
	settings_path: string?,
	active_path: string?,
}

export type NetworkState = {
	config: { [string]: any },
	show_ssid: boolean,
	available: boolean,
	wireless_enabled: boolean,
	connectivity: string,
	active_kind: string,
	active_iface: string?,
	active_ssid: string?,
	default_iface: string?,
	signal_strength: number,
	ethernet_speed_mbps: number?,
	ipv4_address: string?,
	gateway: string?,
	devices: { any },
	access_points: { AccessPoint },
	known_ssids: { [string]: boolean },
	vpns: { VpnConnection },
	active_vpn: string?,
	stats: NetStats?,
	stats_by_iface: { [string]: NetStats },
	expanded_connections: { [string]: boolean },
	vpn_expanded: boolean,
	network_tab: string,
	selected_band: string,
	meta_index: number,
	copied_field: string?,
	scanning: boolean,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	focused_ap_index: number,
	keyboard_nav: boolean,
	prompt_generation: number,
	prompt_ssid: string?,
	prompt_bssid: string?,
	prompt_eap: boolean,
	prompt_identity: string,
	prompt_password: string,
	show_password: boolean,
	status_message: string?,
	stats_timer_id: string?,
	copied_timer_id: string?,
	fingerprint: string,
}

local Panel = {}

local EM_DASH = "—"
local ROW_PAD_H = 10
local LEADING_ICON_SLOT = 18
local LEADING_ICON_GAP = 10

local function leading_icon_slot(name: string, size: number, color: string): ViewNode
	return ui.box({
		width = LEADING_ICON_SLOT,
		height = LEADING_ICON_SLOT,
		align = "center",
		justify = "center",
	}, {
		ui.icon({ name = name, size = size, color = color }),
	})
end

local BAND_OPTIONS: { ChoiceOption } = {
	{ value = "auto", label = "Auto" },
	{ value = "2.4ghz", label = "2.4 GHz" },
	{ value = "5ghz", label = "5 GHz" },
	{ value = "6ghz", label = "6 GHz" },
}

local TAB_OPTIONS: { ChoiceOption } = {
	{ value = "available", label = "Available" },
	{ value = "known", label = "Known" },
}

local function is_valid_non_neg(n: number?): boolean
	if n == nil then
		return false
	end
	return n == n and n ~= math.huge and n ~= -math.huge and n >= 0
end

local function format_bytes(bytes: number?): string
	if not is_valid_non_neg(bytes) then
		return EM_DASH
	end
	local b = bytes :: number
	if b >= 1073741824 then
		return string.format("%.1f GB", b / 1073741824)
	elseif b >= 1048576 then
		return string.format("%.1f MB", b / 1048576)
	elseif b >= 1024 then
		return string.format("%.1f KB", b / 1024)
	end
	return string.format("%d B", math.floor(b))
end

local function format_rate(bps: number?): string
	if not is_valid_non_neg(bps) then
		return EM_DASH
	end
	return format_bytes(bps) .. "/s"
end

local function format_packet_loss(pct: number?): string
	if not is_valid_non_neg(pct) then
		return EM_DASH
	end
	local p = pct :: number
	if p == math.floor(p) then
		return string.format("%d%%", math.floor(p))
	end
	return string.format("%.1f%%", p)
end

local function format_link_speed(mbps: number?): string?
	if not is_valid_non_neg(mbps) or (mbps :: number) <= 0 then
		return nil
	end
	local m = mbps :: number
	if m >= 1000 then
		if m % 1000 == 0 then
			return string.format("%d Gbps", math.floor(m / 1000))
		end
		return string.format("%.1f Gbps", m / 1000)
	end
	return string.format("%d Mbps", math.floor(m))
end

local function format_band_label(band: string?): string?
	if band == nil or band == "" then
		return nil
	end
	local b = string.lower(band)
	if b == "2.4ghz" then
		return "2.4 GHz"
	elseif b == "5ghz" then
		return "5 GHz"
	elseif b == "6ghz" then
		return "6 GHz"
	elseif b == "unknown" then
		return nil
	end
	return band
end

function Panel.wifi_glyph(strength: number, restricted: boolean): string
	if restricted then
		return "󰤩"
	end
	if strength <= 20 then
		return "󰤯"
	elseif strength <= 40 then
		return "󰤟"
	elseif strength <= 60 then
		return "󰤢"
	elseif strength <= 80 then
		return "󰤥"
	end
	return "󰤨"
end

function Panel.is_restricted(connectivity: string): boolean
	return connectivity == "portal" or connectivity == "limited"
end

function Panel.status_glyph(state: NetworkState): (string, string?, number?)
	local restricted = Panel.is_restricted(state.connectivity)
	if state.active_kind == "ethernet" then
		if restricted then
			return "󰈂", "urgent", 1.0
		end
		return "󰈀", nil, 1.0
	elseif state.active_kind == "wifi" then
		local glyph = Panel.wifi_glyph(state.signal_strength, restricted)
		if restricted then
			return glyph, "urgent", 1.0
		end
		return glyph, nil, 1.0
	end
	return "󰤮", nil, 0.6
end

function Panel.has_active_vpn(state: NetworkState): boolean
	return state.active_vpn ~= nil and state.active_vpn ~= ""
end

function Panel.vpn_protocol_label(vpn_type: string): string
	if string.lower(vpn_type) == "wireguard" then
		return "WireGuard"
	end
	return "VPN"
end

function Panel.vpn_state_label(vpn: VpnConnection): string
	if vpn.active or vpn.state == 2 then
		return "Connected"
	elseif vpn.state == 1 then
		return "Connecting…"
	elseif vpn.state == 3 then
		return "Disconnecting…"
	end
	return "Disconnected"
end

function Panel.bar_tooltip(state: NetworkState): string
	local base: string
	if state.connectivity == "portal" then
		base = "Sign in to network"
	elseif state.connectivity == "limited" then
		base = "Limited access"
	elseif state.active_kind == "ethernet" then
		if state.ethernet_speed_mbps and state.ethernet_speed_mbps > 0 then
			base = string.format("Ethernet · %d Mbps", state.ethernet_speed_mbps)
		else
			base = "Ethernet"
		end
	elseif state.active_kind == "wifi" then
		local ssid = state.active_ssid or "Wi-Fi"
		base = string.format("%s · %d%%", ssid, math.floor(state.signal_strength))
	else
		base = "Disconnected"
	end
	if state.active_vpn ~= nil and state.active_vpn ~= "" then
		return base .. " · VPN: " .. state.active_vpn
	end
	return base
end

function Panel.hero_title(state: NetworkState): string
	if state.active_kind == "ethernet" then
		local speed = format_link_speed(state.ethernet_speed_mbps)
		if speed ~= nil then
			return "Ethernet · " .. speed
		end
		return "Ethernet"
	elseif state.active_kind == "wifi" then
		return state.active_ssid or "Wi-Fi"
	end
	return "Disconnected"
end

function Panel.cycling_subtitle(state: NetworkState): string
	if state.status_message and state.status_message ~= "" then
		return state.status_message
	end
	local phrases: { string } = {}
	if state.connectivity == "portal" then
		table.insert(phrases, "Sign in to network")
	elseif state.connectivity == "limited" then
		table.insert(phrases, "Limited access")
	elseif state.active_kind == "wifi" then
		table.insert(phrases, string.format("Signal %d%%", math.floor(state.signal_strength)))
	elseif state.active_kind == "ethernet" then
		table.insert(phrases, "Wired connection")
	else
		table.insert(phrases, if state.wireless_enabled then "Not connected" else "Wi-Fi off")
	end

	if state.ipv4_address and state.ipv4_address ~= "" then
		table.insert(phrases, state.ipv4_address)
	end
	if state.active_iface and state.active_iface ~= "" then
		table.insert(phrases, "Interface " .. state.active_iface)
	end

	local count = #phrases
	if count == 0 then
		return "Network"
	end
	local idx = (state.meta_index % count) + 1
	return phrases[idx]
end

local function is_ap_known(state: NetworkState, ap: AccessPoint): boolean
	if ap.active or ap.known then
		return true
	end
	return state.known_ssids[ap.ssid] == true
end

function Panel.ordered_access_points(state: NetworkState): ({ AccessPoint }, { AccessPoint })
	local known: { AccessPoint } = {}
	local other: { AccessPoint } = {}
	for _, ap in ipairs(state.access_points) do
		if is_ap_known(state, ap) then
			table.insert(known, ap)
		else
			table.insert(other, ap)
		end
	end
	return known, other
end

function Panel.visible_access_points(state: NetworkState): { { ap: AccessPoint, known: boolean } }
	local known, other = Panel.ordered_access_points(state)
	local out: { { ap: AccessPoint, known: boolean } } = {}
	if state.network_tab == "known" then
		for _, ap in ipairs(known) do
			table.insert(out, { ap = ap, known = true })
		end
	else
		for _, ap in ipairs(other) do
			table.insert(out, { ap = ap, known = false })
		end
	end
	return out
end

local function find_active_ap(state: NetworkState): AccessPoint?
	for _, ap in ipairs(state.access_points) do
		if ap.active then
			return ap
		end
	end
	if state.active_ssid ~= nil and state.active_ssid ~= "" then
		for _, ap in ipairs(state.access_points) do
			if ap.ssid == state.active_ssid then
				return ap
			end
		end
	end
	return nil
end

local function stats_for_iface(state: NetworkState, iface: string): NetStats?
	local cached = state.stats_by_iface[iface]
	if cached ~= nil then
		return cached
	end
	if state.stats ~= nil and state.stats.iface == iface then
		return state.stats
	end
	return nil
end

function Panel.active_connections(state: NetworkState): { ActiveConnection }
	local conns: { ActiveConnection } = {}
	local explicit_default_idx: number? = nil
	local active_ap = find_active_ap(state)
	local has_eth = false
	local has_wifi = false

	for _, dev in ipairs(state.devices) do
		if type(dev) == "table" and dev.connected == true then
			local kind = if type(dev.kind) == "string" then string.lower(dev.kind) else ""
			if kind == "ethernet" or kind == "wifi" then
				local iface = if type(dev.iface) == "string" and dev.iface ~= "" then dev.iface else kind
				local is_eth = kind == "ethernet"
				if is_eth then
					has_eth = true
				else
					has_wifi = true
				end
				local ssid: string? = if type(dev.ssid) == "string" and dev.ssid ~= ""
					then dev.ssid
					else state.active_ssid
				local title = if is_eth then "Ethernet" else (ssid or "Wi-Fi")
				local signal: number? = if is_eth
					then nil
					elseif type(dev.signal_strength) == "number" then dev.signal_strength
					elseif active_ap ~= nil then active_ap.strength
					else state.signal_strength
				local band: string? = if is_eth
					then nil
					elseif type(dev.band) == "string" then format_band_label(dev.band)
					elseif active_ap ~= nil then format_band_label(active_ap.band)
					else nil
				local speed_mbps: number? = if is_eth
					then (if type(dev.speed_mbps) == "number" then dev.speed_mbps else state.ethernet_speed_mbps)
					else nil
				local ipv4: string? = if type(dev.ipv4_address) == "string" and dev.ipv4_address ~= ""
					then dev.ipv4_address
					elseif iface == state.active_iface then state.ipv4_address
					else nil
				local gw: string? = if type(dev.gateway) == "string" and dev.gateway ~= ""
					then dev.gateway
					elseif iface == state.active_iface then state.gateway
					else nil

				table.insert(conns, {
					iface = iface,
					kind = kind,
					title = title,
					is_default = false,
					speed_mbps = speed_mbps,
					signal_strength = signal,
					band = band,
					ipv4_address = ipv4,
					gateway = gw,
					stats = stats_for_iface(state, iface),
				})
				if dev.default_route == true and explicit_default_idx == nil then
					explicit_default_idx = #conns
				end
			end
		end
	end

	if not has_eth and not has_wifi and state.active_kind ~= "disconnected" then
		local kind = string.lower(state.active_kind)
		if kind == "ethernet" or kind == "wifi" then
			local is_eth = kind == "ethernet"
			local iface = if state.active_iface ~= nil and state.active_iface ~= ""
				then state.active_iface
				else kind
			local title = if is_eth then "Ethernet" else (state.active_ssid or "Wi-Fi")
			local band = if is_eth or active_ap == nil then nil else format_band_label(active_ap.band)
			table.insert(conns, {
				iface = iface,
				kind = kind,
				title = title,
				is_default = false,
				speed_mbps = if is_eth then state.ethernet_speed_mbps else nil,
				signal_strength = if is_eth then nil else state.signal_strength,
				band = band,
				ipv4_address = state.ipv4_address,
				gateway = state.gateway,
				stats = stats_for_iface(state, iface),
			})
		end
	end

	if #conns > 1 then
		local default_iface: string? = nil
		if explicit_default_idx ~= nil then
			default_iface = conns[explicit_default_idx].iface
		elseif state.default_iface ~= nil and state.default_iface ~= "" then
			default_iface = state.default_iface
		elseif state.active_iface ~= nil and state.active_iface ~= "" then
			default_iface = state.active_iface
		end

		local assigned = false
		if default_iface ~= nil then
			for _, c in ipairs(conns) do
				if c.iface == default_iface then
					c.is_default = true
					assigned = true
					break
				end
			end
		end
		if not assigned then
			for _, c in ipairs(conns) do
				if c.kind == state.active_kind then
					c.is_default = true
					assigned = true
					break
				end
			end
		end
		if not assigned then
			conns[1].is_default = true
		end
	end

	table.sort(conns, function(a: ActiveConnection, b: ActiveConnection): boolean
		if a.is_default ~= b.is_default then
			return a.is_default
		end
		if a.kind ~= b.kind then
			return a.kind == "ethernet"
		end
		return a.iface < b.iface
	end)

	return conns
end

local function metric_cell(key_suffix: string, label: string, value: string): ViewNode
	return ui.col({
		key = "metric:" .. key_suffix,
		flex = 1,
		min_width = 0,
		clip = true,
		align = "center",
		gap = 2,
		padding = { h = 4 },
	}, {
		ui.text(label, {
			font_size = 10,
			color = "text.muted",
			ellipsize = true,
			align = "center",
		}),
		ui.text(value, {
			key = "metric_value:" .. key_suffix,
			font_size = 12,
			font_weight = "semibold",
			color = "text.strong",
			ellipsize = true,
			align = "center",
		}),
	})
end

local function build_connection_details(state: NetworkState, conn: ActiveConnection, card_w: number): ViewNode
	local content_w = math.max(0, card_w - 20)
	local rx_total = if conn.stats then format_bytes(conn.stats.rx_bytes) else EM_DASH
	local tx_total = if conn.stats then format_bytes(conn.stats.tx_bytes) else EM_DASH
	local children: { ViewNode } = {
		ui.row({ width = content_w, gap = 8 }, {
			ui.col({ flex = 1, min_width = 0, gap = 1 }, {
				ui.text("Downloaded", { font_size = 10, color = "text.base", ellipsize = true }),
				ui.text(rx_total, {
					key = "conn_rx_total:" .. conn.iface,
					font_size = 12,
					font_weight = "semibold",
					color = "text.strong",
					ellipsize = true,
				}),
			}),
			ui.col({ flex = 1, min_width = 0, gap = 1 }, {
				ui.text("Uploaded", { font_size = 10, color = "text.base", ellipsize = true }),
				ui.text(tx_total, {
					key = "conn_tx_total:" .. conn.iface,
					font_size = 12,
					font_weight = "semibold",
					color = "text.strong",
					ellipsize = true,
				}),
			}),
		}),
	}

	local addr_entries: { { key: string, label: string, a11y: string, field: string, text: string } } = {}
	local ip_field = "ip:" .. conn.iface
	if conn.ipv4_address and conn.ipv4_address ~= "" then
		table.insert(addr_entries, {
			key = "copy_ip_btn:" .. conn.iface,
			label = if state.copied_field == ip_field then "IP Copied!" else ("IP " .. conn.ipv4_address),
			a11y = "Copy IP address for " .. conn.title,
			field = ip_field,
			text = conn.ipv4_address,
		})
	end
	local gw_field = "gateway:" .. conn.iface
	if conn.gateway and conn.gateway ~= "" then
		table.insert(addr_entries, {
			key = "copy_gateway_btn:" .. conn.iface,
			label = if state.copied_field == gw_field then "Gateway Copied!" else ("GW " .. conn.gateway),
			a11y = "Copy gateway address for " .. conn.title,
			field = gw_field,
			text = conn.gateway,
		})
	end
	if #addr_entries > 0 then
		local addr_gap = 6
		local addr_w = (content_w - addr_gap * (#addr_entries - 1)) / #addr_entries
		local addr_items: { ViewNode } = {}
		for _, entry in ipairs(addr_entries) do
			table.insert(
				addr_items,
				ui.button({
					key = entry.key,
					label = entry.label,
					a11y_label = entry.a11y,
					variant = "pill",
					width = addr_w,
					font_size = 11,
					ellipsize = true,
					padding = { h = 8 },
					tooltip = entry.a11y,
					on_press = ui.action("copy_text", { field = entry.field, text = entry.text }),
				})
			)
		end
		table.insert(children, ui.row({ key = "network_addr_row:" .. conn.iface, width = content_w, gap = addr_gap }, addr_items))
	end

	if conn.kind == "wifi" then
		table.insert(
			children,
			ui.col({ width = content_w, gap = 4 }, {
				ui.text("Band preference", { font_size = 10, color = "text.base" }),
				ui.segmented({
					key = "wifi_band_pills",
					width = content_w,
					selected = state.selected_band,
					options = BAND_OPTIONS,
					on_change = "set_band",
				}),
			})
		)
	end

	local target_label = if conn.kind == "ethernet" then conn.iface else conn.title
	local action_row: { ViewNode } = {
		ui.button({
			key = "disconnect:" .. conn.iface,
			label = "Disconnect " .. target_label,
			a11y_label = "Disconnect " .. target_label,
			variant = "default",
			flex = 1,
			min_width = 0,
			justify = "center",
			on_press = ui.action("disconnect", { iface = conn.iface }),
		}),
	}
	if conn.kind == "wifi" and state.active_ssid ~= nil and state.active_ssid ~= "" then
		local ssid = state.active_ssid
		table.insert(
			action_row,
			ui.button({
				key = "forget:" .. ssid,
				label = "",
				icon = "trash",
				variant = "default",
				width = 32,
				height = 32,
				align = "center",
				justify = "center",
				padding = 0,
				gap = 0,
				a11y_label = "Forget " .. ssid,
				tooltip = "Forget " .. ssid,
				on_press = ui.action("forget_wifi", { ssid = ssid }),
			})
		)
	end
	table.insert(children, ui.row({ width = content_w, gap = 6, align = "center" }, action_row))

	return ui.col({
		key = "conn_details:" .. conn.iface,
		width = card_w,
		padding = 10,
		gap = 8,
		bg = "surface.raised",
	}, children)
end

local function build_connection_card(
	state: NetworkState,
	conn: ActiveConnection,
	is_primary: boolean,
	total_active: number,
	inner_w: number
): ViewNode
	local expanded = state.expanded_connections[conn.iface] == true
	local restricted = is_primary and Panel.is_restricted(state.connectivity)
	local icon_name: string
	local icon_color: string
	if conn.kind == "ethernet" then
		icon_name = "ethernet"
		icon_color = if restricted then "warning" else "accent.fg"
	elseif total_active == 1 then
		icon_name = "success"
		icon_color = if restricted then "warning" else "success"
	else
		icon_name = "wifi"
		icon_color = if restricted then "warning" else "accent.fg"
	end

	local status_word = if conn.is_default then "Default route" else "Connected"
	local meta_parts: { string } = {}
	if conn.kind == "ethernet" then
		table.insert(meta_parts, conn.iface)
		local speed = format_link_speed(conn.speed_mbps)
		if speed ~= nil then
			table.insert(meta_parts, speed)
		end
	else
		if conn.signal_strength ~= nil then
			table.insert(meta_parts, string.format("%d%%", math.floor(conn.signal_strength)))
		end
		if conn.band ~= nil and conn.band ~= "" then
			table.insert(meta_parts, conn.band)
		end
	end
	local suffix = if #meta_parts > 0 then (" · " .. table.concat(meta_parts, " · ")) else ""

	local subtitle_node: ViewNode
	if is_primary and state.status_message ~= nil and state.status_message ~= "" then
		subtitle_node = ui.text(state.status_message, {
			key = "network_hero_subtitle",
			font_size = 11,
			color = "text.base",
			ellipsize = true,
		})
	else
		local sub_children: { ViewNode } = {
			ui.text(status_word, {
				key = "conn_status:" .. conn.iface,
				font_size = 11,
				font_weight = "medium",
				color = "text.strong",
			}),
		}
		if suffix ~= "" then
			table.insert(
				sub_children,
				ui.text(suffix, {
					flex = 1,
					min_width = 0,
					font_size = 11,
					color = "text.base",
					ellipsize = true,
				})
			)
		end
		subtitle_node = ui.row({
			key = if is_primary then "network_hero_subtitle" else ("conn_subtitle:" .. conn.iface),
			gap = 0,
			align = "center",
			clip = true,
		}, sub_children)
	end

	local rx_rate = if conn.stats then format_rate(conn.stats.rx_bytes_per_sec) else EM_DASH
	local tx_rate = if conn.stats then format_rate(conn.stats.tx_bytes_per_sec) else EM_DASH
	local loss = if conn.stats then format_packet_loss(conn.stats.packet_loss_pct) else EM_DASH

	local card_inner_w = math.max(0, inner_w - 2)
	local card_children: { ViewNode } = {
		ui.row({
			key = "conn_toggle:" .. conn.iface,
			a11y_label = (if expanded then "Hide details for " else "Show details for ") .. conn.title,
			width = card_inner_w,
			height = 54,
			align = "center",
			gap = LEADING_ICON_GAP,
			padding = { h = ROW_PAD_H },
			hover_bg = "hover",
			on_press = ui.action("toggle_connection_details", { iface = conn.iface }),
		}, {
			leading_icon_slot(icon_name, 18, icon_color),
			ui.col({ flex = 1, min_width = 0, clip = true, gap = 2 }, {
				ui.text(conn.title, {
					key = "conn_title:" .. conn.iface,
					font_size = 13,
					font_weight = "semibold",
					color = "text.strong",
					ellipsize = true,
				}),
				subtitle_node,
			}),
			ui.icon({
				name = if expanded then "chevron-down" else "chevron-right",
				size = 14,
				color = "text.base",
			}),
		}),
		ui.separator({ width = card_inner_w }),
		ui.row({
			key = "conn_metrics:" .. conn.iface,
			width = card_inner_w,
			height = 48,
			align = "center",
			padding = { h = 6 },
			bg = "surface.base",
		}, {
			metric_cell(conn.iface .. ":rx", "Download", rx_rate),
			ui.separator({ vertical = true, height = 28 }),
			metric_cell(conn.iface .. ":tx", "Upload", tx_rate),
			ui.separator({ vertical = true, height = 28 }),
			metric_cell(conn.iface .. ":loss", "Packet loss", loss),
		}),
	}

	if expanded then
		table.insert(card_children, ui.separator({ width = card_inner_w }))
		table.insert(card_children, build_connection_details(state, conn, card_inner_w))
	end

	return ui.col({
		key = "conn_card:" .. conn.iface,
		width = inner_w,
		padding = 1,
		clip = true,
		gap = 0,
		bg = "surface.raised",
		border_color = if restricted then "warning" else "border.muted",
		border_width = 1,
		radius = 6,
	}, card_children)
end

local function build_disconnected_card(state: NetworkState, inner_w: number): ViewNode
	local subtitle = if state.status_message and state.status_message ~= ""
		then state.status_message
		elseif state.wireless_enabled then "Not connected"
		else "Wi-Fi off"
	return ui.row({
		key = "conn_card:disconnected",
		width = inner_w,
		align = "center",
		gap = LEADING_ICON_GAP,
		padding = { v = 10, h = ROW_PAD_H + 1 },
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
	}, {
		leading_icon_slot("wifi-off", 18, "text.base"),
		ui.col({ flex = 1, min_width = 0, gap = 2 }, {
			ui.text("Disconnected", {
				key = "network_hero_title",
				font_size = 13,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
			ui.text(subtitle, {
				key = "network_hero_subtitle",
				font_size = 11,
				color = "text.base",
				ellipsize = true,
			}),
		}),
	})
end

local function build_vpn_row(vpn: VpnConnection, row_w: number): ViewNode
	local is_connected = vpn.active or vpn.state == 2
	local is_connecting = (not is_connected) and vpn.state == 1
	local is_disconnecting = (not is_connected) and vpn.state == 3
	local protocol = Panel.vpn_protocol_label(vpn.vpn_type)
	local state_label = Panel.vpn_state_label(vpn)

	local btn_key: string
	local btn_label: string
	local btn_action: string
	local btn_a11y: string
	if is_connected then
		btn_key = "vpn_disconnect:" .. vpn.uuid
		btn_label = "Disconnect"
		btn_action = "vpn_disconnect"
		btn_a11y = "Disconnect " .. vpn.name
	elseif is_connecting then
		btn_key = "vpn_disconnect:" .. vpn.uuid
		btn_label = "Cancel"
		btn_action = "vpn_disconnect"
		btn_a11y = "Cancel " .. vpn.name
	elseif is_disconnecting then
		btn_key = "vpn_disconnect:" .. vpn.uuid
		btn_label = "Disconnect"
		btn_action = "vpn_disconnect"
		btn_a11y = "Disconnecting " .. vpn.name
	else
		btn_key = "vpn_connect:" .. vpn.uuid
		btn_label = "Connect"
		btn_action = "vpn_connect"
		btn_a11y = "Connect to " .. vpn.name
	end

	return ui.row({
		key = "vpn:" .. vpn.uuid,
		width = row_w,
		clip = true,
		align = "center",
		gap = LEADING_ICON_GAP,
		padding = { v = 8, h = ROW_PAD_H },
		bg = if is_connected then "accent.bg" else "surface.raised",
	}, {
		leading_icon_slot("shield", 14, if is_connected then "accent.fg" else "text.base"),
		ui.col({ flex = 1, min_width = 0, clip = true, gap = 2 }, {
			ui.text(vpn.name, {
				key = "vpn_name:" .. vpn.uuid,
				font_size = 12,
				font_weight = if is_connected then "semibold" else "normal",
				color = "text.strong",
				ellipsize = true,
			}),
			ui.row({ align = "center", gap = 6 }, {
				ui.box({
					key = "vpn_proto:" .. vpn.uuid,
					padding = { v = 1, h = 5 },
					radius = 4,
					bg = "surface.opaque",
					border_color = if is_connected then "accent" else "border.muted",
					border_width = 1,
				}, {
					ui.text(protocol, {
						font_size = 10,
						font_weight = "semibold",
						color = "text.strong",
					}),
				}),
				ui.text(state_label, {
					key = "vpn_state:" .. vpn.uuid,
					font_size = 10,
					color = if is_connected then "text.strong" else "text.base",
					ellipsize = true,
				}),
			}),
		}),
		ui.button({
			key = btn_key,
			label = btn_label,
			a11y_label = btn_a11y,
			variant = "ghost",
			padding = { h = 8 },
			disabled = is_disconnecting,
			tooltip = btn_a11y,
			on_press = ui.action(btn_action, { uuid = vpn.uuid }),
		}),
	})
end

local function build_vpn_section(state: NetworkState, inner_w: number): ViewNode
	local active_count = 0
	local connecting_count = 0
	for _, vpn in ipairs(state.vpns) do
		if vpn.active or vpn.state == 2 then
			active_count += 1
		elseif vpn.state == 1 then
			connecting_count += 1
		end
	end

	local status_text: string
	local status_active = false
	if active_count == 1 then
		status_text = "Connected"
		status_active = true
	elseif active_count > 1 then
		status_text = string.format("%d active", active_count)
		status_active = true
	elseif connecting_count > 0 then
		status_text = "Connecting…"
	else
		status_text = "Off"
	end

	local card_inner_w = math.max(0, inner_w - 2)
	local card_children: { ViewNode } = {
		ui.row({
			key = "vpn_toggle",
			a11y_label = (if state.vpn_expanded then "Collapse VPN (" else "Expand VPN (") .. status_text .. ")",
			width = card_inner_w,
			height = 36,
			align = "center",
			gap = LEADING_ICON_GAP,
			padding = { h = ROW_PAD_H },
			hover_bg = "hover",
			on_press = "toggle_vpn_section",
		}, {
			leading_icon_slot("shield", 15, if status_active then "success" else "text.base"),
			ui.text("VPN", {
				font_size = 13,
				font_weight = "semibold",
				color = "text.strong",
			}),
			ui.spacer(1),
			ui.text(status_text, {
				key = "vpn_status_pill_text",
				font_size = 12,
				font_weight = if status_active then "semibold" else "normal",
				color = "text.strong",
			}),
			ui.icon({
				name = if state.vpn_expanded then "chevron-down" else "chevron-right",
				size = 14,
				color = "text.base",
			}),
		}),
	}

	if state.vpn_expanded then
		table.insert(card_children, ui.separator({ width = card_inner_w }))
		local rows: { ViewNode } = {}
		for i, vpn in ipairs(state.vpns) do
			if i > 1 then
				table.insert(rows, ui.separator({ width = card_inner_w }))
			end
			table.insert(rows, build_vpn_row(vpn, card_inner_w))
		end
		table.insert(
			card_children,
			ui.col({
				key = "vpn_list",
				width = card_inner_w,
				gap = 0,
			}, rows)
		)
	end

	return ui.col({
		key = "vpn_section_header",
		width = inner_w,
		padding = 1,
		clip = true,
		gap = 0,
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
	}, card_children)
end

local function build_passphrase_prompt(state: NetworkState, inner_w: number): ViewNode
	local ssid = state.prompt_ssid or ""
	local prompt_inner_w = math.max(0, inner_w - 20)
	local children: { ViewNode } = {
		ui.row({ width = prompt_inner_w, align = "center", justify = "space-between", gap = 6 }, {
			ui.row({ flex = 1, min_width = 0, clip = true, gap = 0, align = "center" }, {
				ui.text("Password for ", { font_size = 12, color = "text.base" }),
				ui.text(ssid, {
					flex = 1,
					min_width = 0,
					font_size = 12,
					font_weight = "semibold",
					color = "text.strong",
					ellipsize = true,
				}),
			}),
			ui.button({
				key = "prompt_eap_toggle",
				label = if state.prompt_eap then "WPA" else "EAP",
				a11y_label = if state.prompt_eap then "Use WPA password for " .. ssid else "Use EAP login for " .. ssid,
				variant = "ghost",
				padding = { h = 6 },
				on_press = "toggle_prompt_eap",
			}),
		}),
	}

	if state.prompt_eap then
		table.insert(
			children,
			ui.text_field({
				key = "wifi_eap_identity",
				a11y_label = "Identity for " .. ssid,
				width = prompt_inner_w,
				value = state.prompt_identity,
				placeholder = "Username / Identity",
				on_change = "identity_change",
			})
		)
	end

	-- Each selection starts a fresh prompt, even for the same network.
	local row_key = (if state.prompt_eap then "eap:" else "wpa:") .. tostring(state.prompt_generation)
	table.insert(
		children,
		ui.row({ key = row_key, width = prompt_inner_w, align = "center", gap = 6 }, {
			ui.text_field({
				key = "wifi_passphrase",
				a11y_label = "Password for " .. ssid,
				flex = 1,
				min_width = 0,
				value = state.prompt_password,
				placeholder = "Passphrase",
				secret = not state.show_password,
				autofocus = true,
				on_change = "password_change",
				on_submit = "password_submit",
			}),
			ui.button({
				key = "toggle_password_eye",
				label = if state.show_password then "Hide" else "Show",
				variant = "ghost",
				height = 30,
				min_width = 48,
				align = "center",
				justify = "center",
				padding = { h = 8 },
				a11y_label = if state.show_password then "Hide password for " .. ssid else "Show password for " .. ssid,
				tooltip = if state.show_password then "Hide password for " .. ssid else "Show password for " .. ssid,
				on_press = "toggle_password_visibility",
			}),
		})
	)

	table.insert(
		children,
		ui.row({ width = prompt_inner_w, align = "center", justify = "end", gap = 8 }, {
			ui.button({
				key = "prompt_cancel",
				label = "Cancel",
				a11y_label = "Cancel joining " .. ssid,
				tooltip = "Cancel joining " .. ssid,
				variant = "default",
				on_press = "password_cancel",
			}),
			ui.button({
				key = "prompt_connect",
				label = "Connect",
				a11y_label = "Join " .. ssid,
				tooltip = "Join " .. ssid,
				variant = "primary",
				on_press = "password_submit",
			}),
		})
	)

	return ui.col({
		key = "passphrase_prompt",
		width = inner_w,
		clip = true,
		padding = 10,
		gap = 8,
		bg = "surface.base",
	}, children)
end

local function build_ap_row(
	state: NetworkState,
	ap: AccessPoint,
	flat_idx: number,
	known: boolean,
	row_w: number
): ViewNode
	local focused = state.keyboard_nav and (state.focused_ap_index == flat_idx)
	local prompt_open = (state.prompt_ssid == ap.ssid)
	local icon_color = if prompt_open or ap.active then "accent.fg" else "text.base"
	local pct_text = string.format("%d%%", math.floor(ap.strength))

	local action_label: string
	if ap.active then
		action_label = "Disconnect " .. ap.ssid
	elseif ap.secured and not known then
		action_label = "Enter password for " .. ap.ssid
	else
		action_label = "Connect to " .. ap.ssid
	end

	local leading_icon = leading_icon_slot(if ap.secured then "lock" else "wifi", 15, icon_color)

	local row_children: { ViewNode } = {
		leading_icon,
		ui.text(ap.ssid, {
			flex = 1,
			min_width = 0,
			font_size = 12,
			font_weight = if prompt_open or ap.active then "semibold" else "normal",
			color = "text.strong",
			ellipsize = true,
		}),
		ui.text(pct_text, {
			font_size = 12,
			color = if prompt_open or ap.active then "text.strong" else "text.base",
		}),
	}

	if known and state.network_tab == "known" then
		table.insert(
			row_children,
			ui.button({
				key = "forget:" .. ap.ssid,
				label = "",
				icon = "trash",
				variant = "ghost",
				width = 26,
				height = 26,
				align = "center",
				justify = "center",
				padding = 0,
				gap = 0,
				a11y_label = "Forget " .. ap.ssid,
				tooltip = "Forget " .. ap.ssid,
				on_press = ui.action("forget_wifi", { ssid = ap.ssid }),
			})
		)
	end

	table.insert(
		row_children,
		ui.icon({
			name = if prompt_open then "chevron-up" else "chevron-right",
			size = 14,
			color = if prompt_open then "accent.fg" else "text.base",
		})
	)

	return ui.row({
		key = "ap:" .. ap.ssid,
		a11y_label = action_label,
		width = row_w,
		height = 36,
		clip = true,
		align = "center",
		gap = LEADING_ICON_GAP,
		padding = { h = ROW_PAD_H },
		bg = if prompt_open or ap.active then "accent.bg" else "surface.raised",
		border_color = if focused then "accent" else nil,
		border_width = if focused then 1 else nil,
		hover_bg = if prompt_open or ap.active then "accent.bg" else "hover",
		on_press = ui.action("select_ap", {
			ssid = ap.ssid,
			bssid = ap.bssid,
			secured = ap.secured,
			known = known,
			eap = ap.eap == true,
		}),
	}, row_children)
end

local function build_header(
	state: NetworkState,
	conns: { ActiveConnection },
	inner_w: number
): ViewNode
	local has_ethernet = false
	for _, c in ipairs(conns) do
		if c.kind == "ethernet" then
			has_ethernet = true
			break
		end
	end
	local show_network_title = has_ethernet or #conns > 1
	local restricted = Panel.is_restricted(state.connectivity)
	local header_icon = if show_network_title then "network" elseif state.wireless_enabled then "wifi" else "wifi-off"
	local header_title = if show_network_title then "Network" else "Wi-Fi"
	local icon_color = if restricted then "warning" elseif show_network_title or state.wireless_enabled then "accent.fg" else "text.base"

	return ui.row({
		key = "network_header",
		width = inner_w,
		height = 32,
		align = "center",
		gap = 8,
	}, {
		ui.icon({ name = header_icon, size = 18, color = icon_color }),
		ui.text(header_title, {
			key = "network_header_title",
			flex = 1,
			min_width = 0,
			font_size = 14,
			font_weight = "semibold",
			color = "text.strong",
			ellipsize = true,
		}),
		ui.toggle({
			key = "wifi_radio_toggle",
			label = if show_network_title then "Wi-Fi" else "",
			a11y_label = "Wi-Fi",
			width = if show_network_title then 104 else 68,
			checked = state.wireless_enabled,
			on_change = "toggle_radio",
		}),
	})
end

function Panel.render(state: NetworkState, panel_ctx: PanelCtx): ViewNode
	local inner_width = if type(panel_ctx.width) == "number" and panel_ctx.width > 0 then panel_ctx.width else 320
	local conns = Panel.active_connections(state)

	local root_children: { ViewNode } = {
		build_header(state, conns, inner_width),
		ui.separator({ width = inner_width }),
	}

	if state.connectivity == "portal" then
		table.insert(
			root_children,
			ui.row({
				key = "captive_portal_banner",
				width = inner_width,
				clip = true,
				align = "center",
				justify = "space-between",
				gap = 8,
				padding = { v = 8, h = 10 },
				bg = "warning.bg",
				border_color = "warning",
				border_width = 1,
				radius = 6,
			}, {
				ui.col({ flex = 1, min_width = 0, clip = true }, {
					ui.text("Captive portal — sign in required", {
						font_size = 11,
						font_weight = "semibold",
						color = "text.strong",
						ellipsize = true,
					}),
				}),
				ui.button({
					key = "open_captive_portal_btn",
					label = "Sign in",
					a11y_label = "Sign in to captive portal",
					variant = "primary",
					padding = { h = 10 },
					on_press = "open_captive_portal",
				}),
			})
		)
	end

	if #conns > 0 then
		for i, conn in ipairs(conns) do
			table.insert(root_children, build_connection_card(state, conn, i == 1, #conns, inner_width))
		end
	else
		table.insert(root_children, build_disconnected_card(state, inner_width))
	end

	if #state.vpns > 0 then
		table.insert(root_children, build_vpn_section(state, inner_width))
	end

	local has_ethernet = false
	for _, c in ipairs(conns) do
		if c.kind == "ethernet" then
			has_ethernet = true
			break
		end
	end

	if state.wireless_enabled then
		table.insert(
			root_children,
			ui.row({
				key = "wifi_toolbar",
				width = inner_width,
				align = "center",
				gap = 8,
			}, {
				ui.segmented({
					key = "wifi_tab_switch",
					flex = 1,
					min_width = 0,
					selected = state.network_tab,
					options = TAB_OPTIONS,
					on_change = "set_network_tab",
				}),
				ui.button({
					key = "wifi_scan_btn",
					label = if state.scanning then "Scanning..." else "Scan",
					a11y_label = "Scan for Wi-Fi networks",
					icon = "refresh",
					variant = "default",
					on_press = "scan_wifi",
				}),
			})
		)

		local visible_aps = Panel.visible_access_points(state)

		local list_inner_w = math.max(0, inner_width - 2)
		local list_children: { ViewNode } = {}
		local prompt_rendered = false
		for idx, entry in ipairs(visible_aps) do
			if idx > 1 then
				table.insert(list_children, ui.separator({ width = list_inner_w }))
			end
			table.insert(list_children, build_ap_row(state, entry.ap, idx, entry.known, list_inner_w))
			if state.prompt_ssid == entry.ap.ssid then
				table.insert(list_children, ui.separator({ width = list_inner_w }))
				table.insert(list_children, build_passphrase_prompt(state, list_inner_w))
				prompt_rendered = true
			end
		end

		if state.prompt_ssid ~= nil and not prompt_rendered then
			if #list_children > 0 then
				table.insert(list_children, ui.separator({ width = list_inner_w }))
			end
			table.insert(list_children, build_passphrase_prompt(state, list_inner_w))
		end

		if #list_children == 0 then
			local empty_msg = if state.network_tab == "known"
				then "No known Wi-Fi networks"
				else "No other Wi-Fi networks found"
			table.insert(
				list_children,
				ui.col({
					key = "wifi_empty_state",
					width = list_inner_w,
					align = "center",
					justify = "center",
					padding = { v = 16, h = 12 },
					gap = 6,
				}, {
					ui.icon({ name = "wifi-off", size = 18, color = "text.base" }),
					ui.text(empty_msg, { font_size = 12, color = "text.base", align = "center" }),
				})
			)
		end

		table.insert(
			root_children,
			ui.col({
				key = "wifi_list_scroll",
				width = inner_width,
				padding = 1,
				clip = true,
				gap = 0,
				bg = "surface.raised",
				border_color = "border.muted",
				border_width = 1,
				radius = 6,
			}, list_children)
		)
	elseif not has_ethernet then
		table.insert(
			root_children,
			ui.col({
				key = "wifi_empty_state",
				width = inner_width,
				align = "center",
				justify = "center",
				padding = { v = 16, h = 12 },
				gap = 6,
				bg = "surface.raised",
				border_color = "border.muted",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({ name = "wifi-off", size = 18, color = "text.base" }),
				ui.text("Wi-Fi radio is turned off", { font_size = 12, color = "text.base", align = "center" }),
			})
		)
	end

	return ui.col({
		key = "network_panel_root",
		width = inner_width,
		gap = 10,
		on_key = "panel_key",
	}, root_children)
end

return Panel
