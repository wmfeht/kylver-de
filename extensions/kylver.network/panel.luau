--!strict
-- kylver.network/panel.luau
-- NetworkManager connectivity indicator and Wi-Fi panel ViewNode builders.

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
	selected_band: string,
	meta_index: number,
	copied_field: string?,
	scanning: boolean,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	focused_ap_index: number,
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

local BAND_OPTIONS: { { value: string, label: string } } = {
	{ value = "auto", label = "Auto" },
	{ value = "2.4ghz", label = "2.4 GHz" },
	{ value = "5ghz", label = "5 GHz" },
	{ value = "6ghz", label = "6 GHz" },
}

local function format_bytes(bytes: number?): string
	local b = bytes or 0
	if b < 0 then
		b = 0
	end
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
	return format_bytes(bps) .. "/s"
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
		if state.ethernet_speed_mbps and state.ethernet_speed_mbps > 0 then
			return string.format("Ethernet · %d Mbps", state.ethernet_speed_mbps)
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

local function format_band_label(band: string): string
	local b = string.lower(band)
	if b == "2.4ghz" then
		return "2.4 GHz"
	elseif b == "5ghz" then
		return "5 GHz"
	elseif b == "6ghz" then
		return "6 GHz"
	elseif b ~= "" then
		return band
	end
	return "Wi-Fi"
end

local function stat_card(
	key_suffix: string,
	title: string,
	primary: string,
	secondary: string?,
	card_w: number
): ViewNode
	local children: { ViewNode } = {
		ui.text(title, { font_size = 10, color = "text.muted", ellipsize = true }),
		ui.text(primary, {
			key = "stat_value:" .. key_suffix,
			font_size = 12,
			font_weight = "semibold",
			color = "text.strong",
			ellipsize = true,
		}),
	}
	if secondary and secondary ~= "" then
		table.insert(children, ui.text(secondary, { font_size = 10, color = "text.muted", ellipsize = true }))
	end
	return ui.col({
		key = "stat:" .. key_suffix,
		width = card_w,
		min_height = 54,
		clip = true,
		padding = { v = 8, h = 10 },
		gap = 2,
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
	}, children)
end

local function build_ap_row(
	state: NetworkState,
	ap: AccessPoint,
	flat_idx: number,
	known: boolean,
	row_w: number
): ViewNode
	local focused = (state.focused_ap_index == flat_idx)
	local glyph = Panel.wifi_glyph(ap.strength, false)
	local lock_suffix = if ap.secured then " 󰌾" else ""
	local band_label = format_band_label(ap.band)
	local meta = string.format("%d%% · %s%s", math.floor(ap.strength), band_label, lock_suffix)

	local row_children: { ViewNode } = {
		ui.icon({ glyph = glyph, size = 14, color = if ap.active then "accent.fg" else nil }),
		ui.col({ flex = 1, min_width = 0, clip = true, gap = 1 }, {
			ui.text(ap.ssid, {
				font_size = 12,
				font_weight = if ap.active then "semibold" else "normal",
				color = if ap.active then "accent.fg" else nil,
				ellipsize = true,
			}),
			ui.text(meta, { font_size = 10, color = "text.muted", ellipsize = true }),
		}),
	}

	if ap.active then
		table.insert(
			row_children,
			ui.button({
				key = "disconnect:" .. ap.ssid,
				label = "Disconnect",
				variant = "ghost",
				padding = { h = 8 },
				on_press = ui.action("disconnect", { iface = state.active_iface }),
			})
		)
	else
		table.insert(
			row_children,
			ui.button({
				key = "connect:" .. ap.ssid,
				label = "Connect",
				variant = "ghost",
				padding = { h = 8 },
				on_press = ui.action("select_ap", {
					ssid = ap.ssid,
					bssid = ap.bssid,
					secured = ap.secured,
					known = known,
					eap = ap.eap == true,
				}),
			})
		)
	end

	if known then
		table.insert(
			row_children,
			ui.button({
				key = "forget:" .. ap.ssid,
				label = "",
				icon = "󰅙",
				variant = "ghost",
				width = 28,
				height = 28,
				align = "center",
				justify = "center",
				padding = 0,
				gap = 0,
				tooltip = "Forget " .. ap.ssid,
				on_press = ui.action("forget_wifi", { ssid = ap.ssid }),
			})
		)
	end

	return ui.row({
		key = "ap:" .. ap.ssid,
		width = row_w,
		clip = true,
		align = "center",
		gap = 8,
		padding = { v = 7, h = 10 },
		bg = if ap.active then "accent.bg" else "surface.raised",
		border_color = if ap.active or focused then "accent" else "border.muted",
		border_width = 1,
		radius = 6,
		on_press = ui.action("select_ap", {
			ssid = ap.ssid,
			bssid = ap.bssid,
			secured = ap.secured,
			known = known,
			eap = ap.eap == true,
		}),
	}, row_children)
end

local function build_passphrase_prompt(state: NetworkState, inner_w: number): ViewNode
	local ssid = state.prompt_ssid or ""
	local prompt_inner_w = math.max(120, inner_w - 22)
	local children: { ViewNode } = {
		ui.row({ width = prompt_inner_w, align = "center", justify = "space-between", gap = 6 }, {
			ui.col({ flex = 1, min_width = 0, clip = true }, {
				ui.text("Connect to " .. ssid, { font_size = 12, font_weight = "semibold", ellipsize = true }),
			}),
			ui.button({
				key = "prompt_eap_toggle",
				label = if state.prompt_eap then "WPA" else "EAP",
				variant = "ghost",
				padding = { h = 8 },
				on_press = "toggle_prompt_eap",
			}),
		}),
	}

	if state.prompt_eap then
		table.insert(
			children,
			ui.text_field({
				key = "wifi_eap_identity",
				width = prompt_inner_w,
				value = state.prompt_identity,
				placeholder = "Username / Identity",
				on_change = "identity_change",
			})
		)
	end

	table.insert(
		children,
		ui.row({ width = prompt_inner_w, align = "center", gap = 6 }, {
			ui.text_field({
				key = "wifi_passphrase",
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
				label = "",
				icon = if state.show_password then "󰈉" else "󰈈",
				variant = "ghost",
				width = 28,
				height = 28,
				align = "center",
				justify = "center",
				padding = 0,
				gap = 0,
				tooltip = if state.show_password then "Hide passphrase" else "Show passphrase",
				on_press = "toggle_password_visibility",
			}),
		})
	)

	table.insert(
		children,
		ui.row({ width = prompt_inner_w, justify = "end", gap = 6 }, {
			ui.button({
				key = "prompt_cancel",
				label = "Cancel",
				variant = "ghost",
				on_press = "password_cancel",
			}),
			ui.button({
				key = "prompt_connect",
				label = "Connect",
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
		bg = "surface.raised",
		border_color = "accent",
		border_width = 1,
		radius = 6,
	}, children)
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
	local btn_tooltip: string?
	if is_connected then
		btn_key = "vpn_disconnect:" .. vpn.uuid
		btn_label = "Disconnect"
		btn_action = "vpn_disconnect"
		btn_tooltip = "Disconnect " .. vpn.name
	elseif is_connecting then
		btn_key = "vpn_disconnect:" .. vpn.uuid
		btn_label = "Cancel"
		btn_action = "vpn_disconnect"
		btn_tooltip = "Cancel connecting to " .. vpn.name
	elseif is_disconnecting then
		btn_key = "vpn_disconnect:" .. vpn.uuid
		btn_label = "Disconnect"
		btn_action = "vpn_disconnect"
		btn_tooltip = "Disconnecting " .. vpn.name
	else
		btn_key = "vpn_connect:" .. vpn.uuid
		btn_label = "Connect"
		btn_action = "vpn_connect"
		btn_tooltip = "Connect " .. vpn.name
	end

	return ui.row({
		key = "vpn:" .. vpn.uuid,
		width = row_w,
		clip = true,
		align = "center",
		gap = 8,
		padding = { v = 7, h = 10 },
		bg = if is_connected then "accent.bg" else "surface.raised",
		border_color = if is_connected then "accent" else "border.muted",
		border_width = 1,
		radius = 6,
	}, {
		ui.icon({
			glyph = "󰦝",
			size = 14,
			color = if is_connected then "accent.fg" else "text.muted",
		}),
		ui.col({ flex = 1, min_width = 0, clip = true, gap = 2 }, {
			ui.text(vpn.name, {
				key = "vpn_name:" .. vpn.uuid,
				font_size = 12,
				font_weight = if is_connected then "semibold" else "normal",
				color = if is_connected then "accent.fg" else nil,
				ellipsize = true,
			}),
			ui.row({ align = "center", gap = 6 }, {
				ui.box({
					key = "vpn_proto:" .. vpn.uuid,
					padding = { v = 1, h = 5 },
					radius = 4,
					bg = "surface",
					border_color = if is_connected then "accent" else "border.muted",
					border_width = 1,
				}, {
					ui.text(protocol, {
						font_size = 9.5,
						font_weight = "semibold",
						color = if is_connected then "accent.fg" else "text.muted",
					}),
				}),
				ui.text(state_label, {
					key = "vpn_state:" .. vpn.uuid,
					font_size = 10,
					color = if is_connected then "accent.fg" else "text.muted",
					ellipsize = true,
				}),
			}),
		}),
		ui.button({
			key = btn_key,
			label = btn_label,
			variant = "ghost",
			padding = { h = 8 },
			disabled = is_disconnecting,
			tooltip = btn_tooltip,
			on_press = ui.action(btn_action, { uuid = vpn.uuid }),
		}),
	})
end

local function build_vpn_section(state: NetworkState, inner_w: number): (ViewNode, ViewNode)
	local active_count = 0
	local connecting_count = 0
	for _, vpn in ipairs(state.vpns) do
		if vpn.active or vpn.state == 2 then
			active_count += 1
		elseif vpn.state == 1 then
			connecting_count += 1
		end
	end

	local pill_text: string
	local pill_active = false
	if active_count == 1 then
		pill_text = "Connected"
		pill_active = true
	elseif active_count > 1 then
		pill_text = string.format("%d active", active_count)
		pill_active = true
	elseif connecting_count > 0 then
		pill_text = "Connecting…"
	else
		pill_text = "Off"
	end

	local header = ui.section_header({
		key = "vpn_section_header",
		width = inner_w,
		title = "VPN",
		trailing = ui.box({
			key = "vpn_status_pill",
			padding = { v = 2, h = 8 },
			radius = 999,
			bg = if pill_active then "accent.bg" else "surface.raised",
			border_color = if pill_active then "accent" else "border.muted",
			border_width = 1,
		}, {
			ui.text(pill_text, {
				key = "vpn_status_pill_text",
				font_size = 10,
				font_weight = "semibold",
				color = if pill_active then "accent.fg" else "text.muted",
			}),
		}),
	})

	local rows: { ViewNode } = {}
	for _, vpn in ipairs(state.vpns) do
		table.insert(rows, build_vpn_row(vpn, inner_w))
	end

	local list = ui.col({
		key = "vpn_list",
		width = inner_w,
		gap = 6,
	}, rows)

	return header, list
end

function Panel.render(state: NetworkState, panel_ctx: PanelCtx): ViewNode
	local raw_width = if type(panel_ctx.width) == "number" and panel_ctx.width > 0 then panel_ctx.width else 356
	local inner_width = math.max(220, raw_width)
	local raw_max_h = if type(panel_ctx.max_height) == "number" and panel_ctx.max_height > 0
		then panel_ctx.max_height
		else 560
	local glyph, glyph_color = Panel.status_glyph(state)

	local root_children: { ViewNode } = {
		ui.row({
			key = "network_hero",
			width = inner_width,
			align = "center",
			gap = 8,
			on_press = "cycle_meta",
		}, {
			ui.box({
				key = "network_hero_badge",
				width = 38,
				height = 38,
				align = "center",
				justify = "center",
				radius = 6,
				bg = if glyph_color == "urgent" then "urgent.bg" else "accent.bg",
				border_color = glyph_color or "accent",
				border_width = 1,
			}, {
				ui.icon({
					glyph = glyph,
					size = 18,
					color = glyph_color or "accent.fg",
				}),
			}),
			ui.col({ flex = 1, min_width = 0, clip = true, gap = 2 }, {
				ui.text(Panel.hero_title(state), {
					key = "network_hero_title",
					font_size = 14,
					font_weight = "semibold",
					color = "text.strong",
					ellipsize = true,
				}),
				ui.text(Panel.cycling_subtitle(state), {
					key = "network_hero_subtitle",
					font_size = 11,
					color = "text.muted",
					ellipsize = true,
				}),
			}),
			ui.toggle({
				key = "wifi_radio_toggle",
				label = "Wi-Fi",
				width = 96,
				padding = { h = 6 },
				gap = 4,
				checked = state.wireless_enabled,
				on_change = "toggle_radio",
			}),
		}),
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
				bg = "urgent.bg",
				border_color = "urgent",
				border_width = 1,
				radius = 6,
			}, {
				ui.col({ flex = 1, min_width = 0, clip = true }, {
					ui.text("Captive portal — sign in required", {
						font_size = 11,
						font_weight = "semibold",
						ellipsize = true,
					}),
				}),
				ui.button({
					key = "open_captive_portal_btn",
					label = "Sign in",
					variant = "primary",
					padding = { h = 10 },
					on_press = "open_captive_portal",
				}),
			})
		)
	end

	-- 2-column RX / TX live throughput cards
	local rx_rate = if state.stats then format_rate(state.stats.rx_bytes_per_sec) else "--"
	local rx_total = if state.stats then format_bytes(state.stats.rx_bytes) else nil
	local tx_rate = if state.stats then format_rate(state.stats.tx_bytes_per_sec) else "--"
	local tx_total = if state.stats then format_bytes(state.stats.tx_bytes) else nil

	local stat_gap = 6
	local stat_w = (inner_width - stat_gap) / 2
	table.insert(
		root_children,
		ui.grid({
			key = "network_stats_grid",
			width = inner_width,
			columns = 2,
			col_gap = stat_gap,
			row_gap = stat_gap,
		}, {
			stat_card("rx", "Download (RX)", rx_rate, rx_total, stat_w),
			stat_card("tx", "Upload (TX)", tx_rate, tx_total, stat_w),
		})
	)

	-- Click-to-copy IP & Gateway row
	local addr_entries: { { key: string, label: string, tooltip: string, field: string, text: string } } = {}
	if state.ipv4_address and state.ipv4_address ~= "" then
		table.insert(addr_entries, {
			key = "copy_ip_btn",
			label = if state.copied_field == "ip" then "IP Copied!" else ("IP " .. state.ipv4_address),
			tooltip = "Copy IP address",
			field = "ip",
			text = state.ipv4_address,
		})
	end
	if state.gateway and state.gateway ~= "" then
		table.insert(addr_entries, {
			key = "copy_gateway_btn",
			label = if state.copied_field == "gateway" then "Gateway Copied!" else ("GW " .. state.gateway),
			tooltip = "Copy gateway address",
			field = "gateway",
			text = state.gateway,
		})
	end
	if #addr_entries > 0 then
		local addr_gap = 6
		local addr_w = (inner_width - addr_gap * (#addr_entries - 1)) / #addr_entries
		local addr_items: { ViewNode } = {}
		for _, entry in ipairs(addr_entries) do
			table.insert(
				addr_items,
				ui.button({
					key = entry.key,
					label = entry.label,
					variant = "pill",
					width = addr_w,
					font_size = 11,
					ellipsize = true,
					padding = { h = 8 },
					tooltip = entry.tooltip,
					on_press = ui.action("copy_text", { field = entry.field, text = entry.text }),
				})
			)
		end
		table.insert(root_children, ui.row({ key = "network_addr_row", width = inner_width, gap = addr_gap }, addr_items))
	end

	-- VPN Connections section (rendered whenever at least one saved/active VPN profile exists)
	if #state.vpns > 0 then
		local vpn_header, vpn_list = build_vpn_section(state, inner_width)
		table.insert(root_children, vpn_header)
		table.insert(root_children, vpn_list)
	end

	-- Wi-Fi Band preference pills
	local band_gap = 6
	local band_w = (inner_width - band_gap * (#BAND_OPTIONS - 1)) / #BAND_OPTIONS
	local band_buttons: { ViewNode } = {}
	for _, opt in ipairs(BAND_OPTIONS) do
		table.insert(
			band_buttons,
			ui.button({
				key = "band:" .. opt.value,
				label = opt.label,
				variant = "pill",
				width = band_w,
				font_size = 11,
				padding = { h = 6 },
				active = (state.selected_band == opt.value),
				on_press = ui.action("set_band", { band = opt.value }),
			})
		)
	end
	table.insert(root_children, ui.section_header({ width = inner_width, title = "Wi-Fi Band" }))
	table.insert(root_children, ui.row({ key = "wifi_band_pills", width = inner_width, gap = band_gap }, band_buttons))

	if state.prompt_ssid ~= nil then
		table.insert(root_children, build_passphrase_prompt(state, inner_width))
	end

	table.insert(
		root_children,
		ui.section_header({
			width = inner_width,
			title = "Wi-Fi Networks",
			trailing = ui.button({
				key = "wifi_scan_btn",
				label = if state.scanning then "Scanning..." else "Scan",
				variant = "ghost",
				padding = { h = 8 },
				on_press = "scan_wifi",
			}),
		})
	)

	local known, other = Panel.ordered_access_points(state)
	local list_children: { ViewNode } = {}
	local flat_idx = 0
	local ap_row_width = inner_width

	if #known > 0 then
		table.insert(list_children, ui.text("KNOWN", { font_size = 10, font_weight = "semibold", color = "text.muted" }))
		for _, ap in ipairs(known) do
			flat_idx += 1
			table.insert(list_children, build_ap_row(state, ap, flat_idx, true, ap_row_width))
		end
	end

	if #other > 0 then
		table.insert(
			list_children,
			ui.text("AVAILABLE", {
				font_size = 10,
				font_weight = "semibold",
				color = "text.muted",
				margin = if #known > 0 then { top = 6 } else nil,
			})
		)
		for _, ap in ipairs(other) do
			flat_idx += 1
			table.insert(list_children, build_ap_row(state, ap, flat_idx, false, ap_row_width))
		end
	end

	if #list_children == 0 then
		local empty_msg = if state.wireless_enabled then "No Wi-Fi networks found" else "Wi-Fi radio is turned off"
		table.insert(
			list_children,
			ui.col({
				key = "wifi_empty_state",
				width = ap_row_width,
				align = "center",
				justify = "center",
				padding = { v = 16, h = 12 },
				gap = 6,
				bg = "surface.raised",
				border_color = "border.muted",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({
					glyph = if state.wireless_enabled then "󰤮" else "󰤭",
					size = 18,
					color = "text.muted",
				}),
				ui.text(empty_msg, { font_size = 11, color = "text.muted", align = "center" }),
			})
		)
	end

	local chrome_h = 240
	if #addr_entries > 0 then
		chrome_h += 36
	end
	if #state.vpns > 0 then
		chrome_h += 32 + math.min(#state.vpns, 3) * 54
	end
	if state.connectivity == "portal" then
		chrome_h += 56
	end
	if state.prompt_ssid ~= nil then
		chrome_h += if state.prompt_eap then 180 else 140
	end
	local scroll_max_h = math.min(360, math.max(120, raw_max_h - chrome_h))

	table.insert(
		root_children,
		ui.scroll({
			key = "wifi_list_scroll",
			width = inner_width,
			axis = "vertical",
			max_height = scroll_max_h,
			clip = true,
			padding = { bottom = 4 },
			gap = 4,
		}, list_children)
	)

	return ui.col({
		key = "network_panel_root",
		width = inner_width,
		gap = 10,
		on_key = "panel_key",
	}, root_children)
end

return Panel
