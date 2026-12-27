--!strict
-- SPDX-License-Identifier: MIT

local Panel = require("panel")

type BluetoothAdapter = Panel.BluetoothAdapter
type BluetoothDevice = Panel.BluetoothDevice
type BluetoothState = Panel.BluetoothState

local EXT_ID = "kylver.bluetooth"
local IPC_ALIAS = "bluetooth"

local M = {}

local function read_bool_config(cfg: { [string]: any }, primary: string, fallback: string, default_val: boolean): boolean
	local v = cfg[primary]
	if type(v) == "boolean" then
		return v
	end
	local fb = cfg[fallback]
	if type(fb) == "boolean" then
		return fb
	end
	return default_val
end

local function call_succeeded(ok: boolean, res: any): boolean
	if not ok or res == false then
		return false
	end
	if type(res) == "table" and res.ok == false then
		return false
	end
	return true
end

local function normalize_adapter(raw: any): BluetoothAdapter?
	if type(raw) ~= "table" then
		return nil
	end
	local path = if type(raw.path) == "string" then raw.path else ""
	return {
		path = path,
		alias = if type(raw.alias) == "string" then raw.alias else "",
		powered = raw.powered == true,
		discovering = raw.discovering == true,
		discoverable = raw.discoverable == true,
	}
end

local function normalize_device(raw: any): BluetoothDevice?
	if type(raw) ~= "table" or type(raw.address) ~= "string" or raw.address == "" then
		return nil
	end
	return {
		path = if type(raw.path) == "string" then raw.path else "",
		address = raw.address,
		name = if type(raw.name) == "string" then raw.name else "",
		alias = if type(raw.alias) == "string" then raw.alias else "",
		icon = if type(raw.icon) == "string" and raw.icon ~= "" then raw.icon else nil,
		paired = raw.paired == true,
		trusted = raw.trusted == true,
		connected = raw.connected == true,
		blocked = raw.blocked == true,
		rssi = if type(raw.rssi) == "number" then raw.rssi else nil,
		battery_pct = if type(raw.battery_pct) == "number" then raw.battery_pct else nil,
	}
end

local function append_device_fingerprints(parts: { string }, prefix: string, devices: { BluetoothDevice })
	table.insert(parts, prefix .. ":" .. tostring(#devices))
	for _, d in ipairs(devices) do
		local batt = if type(d.battery_pct) == "number" then tostring(math.floor(d.battery_pct + 0.5)) else ""
		table.insert(
			parts,
			string.format(
				"%s|%s|%s|%s|%s",
				d.address,
				Panel.device_display_name(d),
				d.icon or "",
				if d.trusted then "1" else "0",
				batt
			)
		)
	end
end

local function compute_fingerprint(state: BluetoothState): string
	local adapter = Panel.default_adapter(state)
	local connected, paired, available = Panel.categorize_devices(state)
	local parts: { string } = {
		if state.available then "1" else "0",
		if state.panel_open then "P1" else "P0",
		if state.show_badge then "B1" else "B0",
	}

	if adapter ~= nil then
		table.insert(
			parts,
			string.format(
				"A:%s|%s|%s|%s",
				adapter.path,
				adapter.alias,
				if adapter.powered then "1" else "0",
				if adapter.discovering then "1" else "0"
			)
		)
	else
		table.insert(parts, "A:none")
	end

	append_device_fingerprints(parts, "C", connected)
	append_device_fingerprints(parts, "P", paired)

	if not state.panel_open then
		return table.concat(parts, ";")
	end

	table.insert(parts, "M:" .. (state.status_message or ""))
	table.insert(parts, "E:" .. (state.expanded_address or ""))
	table.insert(parts, "F:" .. (state.confirm_forget_address or ""))
	table.insert(parts, "PE:" .. (if state.paired_expanded then "1" else "0"))
	table.insert(parts, "AE:" .. (if state.available_expanded then "1" else "0"))

	table.insert(parts, "V:" .. tostring(#available))
	for _, d in ipairs(available) do
		local rssi_text = if type(d.rssi) == "number" then tostring(math.floor(d.rssi + 0.5)) else ""
		table.insert(
			parts,
			string.format("%s|%s|%s|%s", d.address, Panel.device_display_name(d), d.icon or "", rssi_text)
		)
	end

	return table.concat(parts, ";")
end

local function is_bluetooth_snapshot(snap: any): boolean
	if type(snap) ~= "table" then
		return false
	end
	return snap.available ~= nil or type(snap.adapters) == "table" or type(snap.devices) == "table"
end

local function device_exists(state: BluetoothState, address: string?): boolean
	if address == nil or address == "" then
		return false
	end
	for _, dev in ipairs(state.devices) do
		if dev.address == address then
			return true
		end
	end
	return false
end

local function apply_snapshot(state: BluetoothState, snap: any): boolean
	if not is_bluetooth_snapshot(snap) then
		return false
	end

	local was_unavailable = not state.available or #state.adapters == 0

	if snap.available ~= nil then
		state.available = snap.available == true
	end

	if type(snap.adapters) == "table" then
		local adapters: { BluetoothAdapter } = {}
		for _, item in ipairs(snap.adapters) do
			local a = normalize_adapter(item)
			if a ~= nil then
				table.insert(adapters, a)
			end
		end
		state.adapters = adapters
	end

	if type(snap.devices) == "table" then
		local devices: { BluetoothDevice } = {}
		for _, item in ipairs(snap.devices) do
			local d = normalize_device(item)
			if d ~= nil then
				table.insert(devices, d)
			end
		end
		state.devices = devices
	end

	if not device_exists(state, state.expanded_address) then
		state.expanded_address = nil
	end
	if not device_exists(state, state.confirm_forget_address) then
		state.confirm_forget_address = nil
	end

	local adapter = Panel.default_adapter(state)
	if not state.available or adapter == nil or not adapter.powered then
		state.owns_discovery = false
		state.discovery_confirmed = false
		if not state.available or adapter == nil then
			state.expanded_address = nil
			state.confirm_forget_address = nil
		end
	elseif adapter.discovering then
		state.discovery_confirmed = true
	else
		-- Clear owns_discovery only once BlueZ transitions discovering from true back to false.
		if state.discovery_confirmed then
			state.owns_discovery = false
		end
		state.discovery_confirmed = false
	end

	local async_error = if type(snap.error) == "string" and snap.error ~= "" then snap.error else nil
	if async_error ~= nil then
		state.status_message = async_error
	elseif was_unavailable and state.available and adapter ~= nil then
		state.status_message = nil
	end

	local next_fp = compute_fingerprint(state)
	local changed = next_fp ~= state.fingerprint
	state.fingerprint = next_fp
	return changed
end

local function find_device(state: BluetoothState, address: string): BluetoothDevice?
	for _, dev in ipairs(state.devices) do
		if dev.address == address then
			return dev
		end
	end
	return nil
end

local function device_name_for(state: BluetoothState, address: string): string
	local dev = find_device(state, address)
	if dev ~= nil then
		return Panel.device_display_name(dev)
	end
	return address
end

local function refresh_status(state: BluetoothState): boolean
	local ok, snap: any = pcall(shell.bluetooth.status)
	if ok and is_bluetooth_snapshot(snap) then
		return apply_snapshot(state, snap)
	end
	return false
end

local function set_discovery(state: BluetoothState, enable: boolean, owned: boolean): boolean
	local adapter = Panel.default_adapter(state)
	if not state.available or adapter == nil or not adapter.powered then
		state.owns_discovery = false
		state.discovery_confirmed = false
		return false
	end
	local ok, res: any = pcall(shell.bluetooth.set_discovery, enable)
	if call_succeeded(ok, res) then
		-- Keep optimistic state; BlueZ updates Discovering asynchronously via bluetooth.changed.
		adapter.discovering = enable
		state.owns_discovery = enable and owned
		state.discovery_confirmed = false
		state.status_message = nil
		state.fingerprint = compute_fingerprint(state)
		return true
	end
	state.status_message = if enable then "Failed to start Bluetooth scan" else "Failed to stop Bluetooth scan"
	return false
end

local function stop_owned_discovery(state: BluetoothState)
	if not state.owns_discovery then
		return
	end
	state.owns_discovery = false
	state.discovery_confirmed = false
	local adapter = Panel.default_adapter(state)
	if state.available and adapter ~= nil and adapter.powered then
		pcall(shell.bluetooth.set_discovery, false)
		adapter.discovering = false
		state.fingerprint = compute_fingerprint(state)
	end
end

local function handle_panel_opened(state: BluetoothState)
	state.panel_open = true
	state.status_message = nil
	refresh_status(state)
	local adapter = Panel.default_adapter(state)
	if state.auto_scan_on_open and state.available and adapter ~= nil and adapter.powered and not adapter.discovering then
		set_discovery(state, true, true)
	end
	state.fingerprint = compute_fingerprint(state)
end

local function handle_panel_closed(state: BluetoothState)
	state.panel_open = false
	state.panel_open_by_monitor = {}
	state.paired_expanded = false
	state.available_expanded = false
	state.expanded_address = nil
	state.confirm_forget_address = nil
	state.status_message = nil
	stop_owned_discovery(state)
	state.fingerprint = compute_fingerprint(state)
end

local function toggle_panel_state(state: BluetoothState, monitor: string?): boolean
	local ok, res: any = pcall(shell.ui.toggle_panel, EXT_ID, monitor)
	local next_open: boolean
	if ok and type(res) == "table" and type(res.visible) == "boolean" then
		next_open = res.visible
	else
		next_open = not state.panel_open
	end
	if next_open then
		handle_panel_opened(state)
	else
		handle_panel_closed(state)
	end
	return ok
end

local function set_powered(state: BluetoothState, desired: boolean): boolean
	local adapter = Panel.default_adapter(state)
	if not state.available or adapter == nil then
		return false
	end
	if not desired then
		stop_owned_discovery(state)
	end
	local ok, res: any = pcall(shell.bluetooth.set_powered, desired)
	if call_succeeded(ok, res) then
		-- Keep optimistic state; BlueZ updates Powered asynchronously via bluetooth.changed.
		adapter.powered = desired
		if not desired then
			adapter.discovering = false
			state.owns_discovery = false
			state.discovery_confirmed = false
			state.expanded_address = nil
			state.confirm_forget_address = nil
		end
		state.status_message = nil
		state.fingerprint = compute_fingerprint(state)
		return true
	end
	state.status_message = if desired then "Failed to turn on Bluetooth" else "Failed to turn off Bluetooth"
	return false
end

local function extract_address(raw: any): string?
	if type(raw) == "string" and raw ~= "" then
		return raw
	elseif type(raw) == "table" then
		if type(raw.address) == "string" and raw.address ~= "" then
			return raw.address
		elseif type(raw.mac) == "string" and raw.mac ~= "" then
			return raw.mac
		end
	end
	return nil
end

local function parse_bool_arg(val: any): boolean?
	if type(val) == "boolean" then
		return val
	elseif type(val) == "string" then
		local lower = string.lower(val)
		if lower == "on" or lower == "true" or lower == "start" or lower == "1" then
			return true
		elseif lower == "off" or lower == "false" or lower == "stop" or lower == "0" then
			return false
		end
	end
	return nil
end

local function is_toggle_arg(val: any): boolean
	return val == nil or (type(val) == "string" and string.lower(val) == "toggle")
end

function M.init(ctx: InitCtx): BluetoothState
	local raw_ctx: any = ctx
	local cfg: { [string]: any } = if type(raw_ctx) == "table" and type(raw_ctx.config) == "table"
		then raw_ctx.config
		else {}
	local state: BluetoothState = {
		config = cfg,
		auto_scan_on_open = read_bool_config(cfg, "auto_scan_on_open", "autoScanOnOpen", true),
		show_badge = read_bool_config(cfg, "show_badge", "showBadge", true),
		available = false,
		adapters = {},
		devices = {},
		panel_open = false,
		panel_open_by_monitor = {},
		owns_discovery = false,
		discovery_confirmed = false,
		paired_expanded = false,
		available_expanded = false,
		expanded_address = nil,
		confirm_forget_address = nil,
		status_message = nil,
		fingerprint = "",
		destroyed = false,
	}

	shell.bluetooth.on_change()
	shell.bluetooth.on_error()
	pcall(shell.ipc.register, EXT_ID, nil)
	pcall(shell.ipc.register, IPC_ALIAS, nil)
	refresh_status(state)
	return state
end

function M.render_bar(state: BluetoothState, monitor_ctx: MonitorCtx): ViewNode?
	if state.destroyed then
		return nil
	end
	local raw_ctx: any = monitor_ctx
	if type(raw_ctx) == "table" then
		local mon = if type(raw_ctx.monitor_name) == "string" and raw_ctx.monitor_name ~= ""
			then raw_ctx.monitor_name
			else "primary"
		-- Compute previous open state strictly from observed monitor_ctx.panel_open values
		-- so a render_bar call before the host opens the popout never prematurely stops discovery.
		local was_any_open = false
		for _, open in pairs(state.panel_open_by_monitor) do
			if open then
				was_any_open = true
				break
			end
		end
		state.panel_open_by_monitor[mon] = raw_ctx.panel_open == true
		local any_open = false
		for _, open in pairs(state.panel_open_by_monitor) do
			if open then
				any_open = true
				break
			end
		end
		if any_open then
			if not state.panel_open then
				handle_panel_opened(state)
			end
		elseif was_any_open then
			handle_panel_closed(state)
		end
	end
	return Panel.render_bar(state, monitor_ctx)
end

function M.render_panel(state: BluetoothState, panel_ctx: PanelCtx): ViewNode?
	if state.destroyed then
		return nil
	end
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: BluetoothState, action_id: string, payload: JsonValue)
	if state.destroyed then
		return
	end

	local raw: any = payload

	if action_id == "toggle_panel" then
		local monitor: string? = if type(raw) == "table" and type(raw.monitor) == "string" then raw.monitor else nil
		toggle_panel_state(state, monitor)
	elseif action_id == "toggle_power" or action_id == "power" then
		local adapter = Panel.default_adapter(state)
		if adapter == nil then
			return
		end
		local desired = not adapter.powered
		if type(raw) == "boolean" then
			desired = raw
		elseif type(raw) == "table" and type(raw.checked) == "boolean" then
			desired = raw.checked
		elseif type(raw) == "table" and type(raw.powered) == "boolean" then
			desired = raw.powered
		end
		set_powered(state, desired)
	elseif action_id == "toggle_scan" or action_id == "scan" then
		local adapter = Panel.default_adapter(state)
		if adapter == nil or not adapter.powered then
			return
		end
		local desired = not adapter.discovering
		if type(raw) == "boolean" then
			desired = raw
		elseif type(raw) == "table" and type(raw.discovering) == "boolean" then
			desired = raw.discovering
		end
		set_discovery(state, desired, true)
	elseif action_id == "connect_device" or action_id == "connect" then
		local address = extract_address(raw)
		if address ~= nil then
			local ok, res: any = pcall(shell.bluetooth.connect, address)
			if not call_succeeded(ok, res) then
				state.status_message = "Failed to connect to " .. device_name_for(state, address)
			else
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "disconnect_device" or action_id == "disconnect" then
		local address = extract_address(raw)
		if address ~= nil then
			local ok, res: any = pcall(shell.bluetooth.disconnect, address)
			if not call_succeeded(ok, res) then
				state.status_message = "Failed to disconnect " .. device_name_for(state, address)
			else
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "pair_device" or action_id == "pair" then
		local address = extract_address(raw)
		if address ~= nil then
			local name = device_name_for(state, address)
			local ok_pair, pair_res: any = pcall(shell.bluetooth.pair, address)
			if not call_succeeded(ok_pair, pair_res) then
				state.status_message = "Failed to pair with " .. name
				refresh_status(state)
				return
			end
			local ok_trust, trust_res: any = pcall(shell.bluetooth.set_trusted, address, true)
			if not call_succeeded(ok_trust, trust_res) then
				state.status_message = "Paired " .. name .. ", but failed to trust device"
				refresh_status(state)
				return
			end
			local ok_conn, conn_res: any = pcall(shell.bluetooth.connect, address)
			if not call_succeeded(ok_conn, conn_res) then
				state.status_message = "Paired " .. name .. ", but failed to connect"
			else
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "toggle_paired_section" then
		state.paired_expanded = not state.paired_expanded
		if not state.paired_expanded and state.expanded_address ~= nil then
			local dev = find_device(state, state.expanded_address)
			if dev ~= nil and not dev.connected then
				state.expanded_address = nil
				if state.confirm_forget_address == dev.address then
					state.confirm_forget_address = nil
				end
			end
		end
		state.fingerprint = compute_fingerprint(state)
	elseif action_id == "toggle_available_section" then
		state.available_expanded = not state.available_expanded
		state.fingerprint = compute_fingerprint(state)
	elseif action_id == "open_settings" then
		pcall(shell.ui.open_settings, "bluetooth")
	elseif action_id == "toggle_device_expand" then
		local address = extract_address(raw)
		if address ~= nil then
			if state.expanded_address == address then
				state.expanded_address = nil
				if state.confirm_forget_address == address then
					state.confirm_forget_address = nil
				end
			else
				state.expanded_address = address
				if state.confirm_forget_address ~= address then
					state.confirm_forget_address = nil
				end
			end
		end
	elseif action_id == "toggle_trust" or action_id == "trust" then
		local address = extract_address(raw)
		if address ~= nil then
			local dev = find_device(state, address)
			local desired = if type(raw) == "table" and type(raw.trusted) == "boolean"
				then raw.trusted
				elseif dev ~= nil then not dev.trusted
				else true
			local ok, res: any = pcall(shell.bluetooth.set_trusted, address, desired)
			if not call_succeeded(ok, res) then
				state.status_message = (if desired then "Failed to trust " else "Failed to untrust ")
					.. device_name_for(state, address)
			else
				if dev ~= nil then
					dev.trusted = desired
					state.fingerprint = compute_fingerprint(state)
				end
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "forget_device" or action_id == "forget" then
		local address = extract_address(raw)
		if address ~= nil then
			if state.confirm_forget_address ~= address then
				-- First click arms inline 2-step confirmation; never unpairs on a single click.
				state.confirm_forget_address = address
				state.expanded_address = address
				return
			end
			state.confirm_forget_address = nil
			state.expanded_address = nil
			local name = device_name_for(state, address)
			local ok, res: any = pcall(shell.bluetooth.remove, address)
			if not call_succeeded(ok, res) then
				state.status_message = "Failed to forget " .. name
			else
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "cancel_forget" then
		state.confirm_forget_address = nil
	elseif action_id == "remove_device" then
		local address = extract_address(raw)
		if address ~= nil then
			state.confirm_forget_address = nil
			state.expanded_address = nil
			local name = device_name_for(state, address)
			local ok, res: any = pcall(shell.bluetooth.remove, address)
			if not call_succeeded(ok, res) then
				state.status_message = "Failed to forget " .. name
			else
				state.status_message = nil
			end
			refresh_status(state)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(raw) == "table" and type(raw.key) == "string" then raw.key else tostring(raw or "")
		if key == "Escape" then
			if state.confirm_forget_address ~= nil then
				state.confirm_forget_address = nil
			else
				handle_panel_closed(state)
				pcall(shell.ui.close_panel, EXT_ID)
			end
		elseif key == "b" or key == "B" then
			local adapter = Panel.default_adapter(state)
			if adapter ~= nil then
				set_powered(state, not adapter.powered)
			end
		elseif key == "s" or key == "S" or key == "r" or key == "R" then
			local adapter = Panel.default_adapter(state)
			if adapter ~= nil and adapter.powered then
				set_discovery(state, not adapter.discovering, true)
			end
		end
	end
end

local function apply_async_error(state: BluetoothState, payload: any): boolean
	local msg = if type(payload) == "table" and type(payload.error) == "string" and payload.error ~= ""
		then payload.error
		elseif type(payload) == "string" and payload ~= "" then payload
		else nil
	if msg == nil then
		return false
	end
	local prev_fp = state.fingerprint
	local refreshed = refresh_status(state)
	if type(payload) == "table" and payload.operation == "bluetooth.set_discovery" then
		local adapter = Panel.default_adapter(state)
		if adapter == nil or not adapter.discovering then
			state.owns_discovery = false
			state.discovery_confirmed = false
		end
	end
	-- Assign after refresh_status so apply_snapshot's recovery clear cannot drop the new error.
	state.status_message = msg
	local next_fp = compute_fingerprint(state)
	state.fingerprint = next_fp
	return refreshed or next_fp ~= prev_fp
end

-- Returns `true` ONLY when Bluetooth state visually changed; returns `false` on no-ops
-- so ExtensionManager suppresses redundant bar cache invalidation and redraws.
function M.on_event(state: BluetoothState, topic: string, payload: JsonValue): boolean
	if state.destroyed then
		return false
	end
	if topic == "bluetooth.changed" then
		if is_bluetooth_snapshot(payload) then
			return apply_snapshot(state, payload)
		end
		return refresh_status(state)
	end
	if topic == "bluetooth.error" then
		return apply_async_error(state, payload)
	end
	return false
end

function M.on_ipc(state: BluetoothState, action: string, args: { JsonValue }): JsonValue
	if state.destroyed then
		return { ok = false, error = "extension destroyed" }
	end

	local arg1: any = if type(args) == "table" then args[1] else nil
	local arg2: any = if type(args) == "table" then args[2] else nil

	if action == "open" or action == "show" then
		local ok, res: any = pcall(shell.ui.open_panel, EXT_ID, nil)
		local visible = if ok and type(res) == "table" and type(res.visible) == "boolean"
			then res.visible
			else true
		if visible then
			handle_panel_opened(state)
		else
			handle_panel_closed(state)
		end
		return { ok = ok, open = state.panel_open }
	elseif action == "close" or action == "hide" then
		handle_panel_closed(state)
		pcall(shell.ui.close_panel, EXT_ID)
		return { ok = true, open = false }
	elseif action == "toggle" then
		local ok = toggle_panel_state(state, nil)
		return { ok = ok, open = state.panel_open }
	elseif action == "power" then
		local adapter = Panel.default_adapter(state)
		if not state.available or adapter == nil then
			return { ok = false, error = "bluetooth unavailable" }
		end
		local desired: boolean
		if is_toggle_arg(arg1) then
			desired = not adapter.powered
		else
			local explicit = parse_bool_arg(arg1)
			if explicit == nil then
				return { ok = false, error = "invalid power argument; expected on, off, or toggle" }
			end
			desired = explicit
		end
		local ok = set_powered(state, desired)
		local updated = Panel.default_adapter(state)
		return {
			ok = ok,
			powered = if updated ~= nil then updated.powered else desired,
		}
	elseif action == "scan" then
		local adapter = Panel.default_adapter(state)
		if not state.available or adapter == nil then
			return { ok = false, error = "bluetooth unavailable" }
		end
		if not adapter.powered then
			return { ok = false, error = "bluetooth is off" }
		end
		local desired: boolean
		if is_toggle_arg(arg1) then
			desired = not adapter.discovering
		else
			local explicit = parse_bool_arg(arg1)
			if explicit == nil then
				return { ok = false, error = "invalid scan argument; expected on, off, or toggle" }
			end
			desired = explicit
		end
		local ok = set_discovery(state, desired, false)
		local updated = Panel.default_adapter(state)
		return {
			ok = ok,
			discovering = if updated ~= nil then updated.discovering else desired,
		}
	elseif action == "connect" then
		local address = extract_address(arg1)
		if address == nil then
			return { ok = false, error = "connect requires a device MAC address" }
		end
		local ok, res: any = pcall(shell.bluetooth.connect, address)
		local succeeded = call_succeeded(ok, res)
		refresh_status(state)
		return { ok = succeeded, address = address }
	elseif action == "disconnect" then
		local address = extract_address(arg1)
		if address == nil then
			return { ok = false, error = "disconnect requires a device MAC address" }
		end
		local ok, res: any = pcall(shell.bluetooth.disconnect, address)
		local succeeded = call_succeeded(ok, res)
		refresh_status(state)
		return { ok = succeeded, address = address }
	elseif action == "pair" then
		local address = extract_address(arg1)
		if address == nil then
			return { ok = false, error = "pair requires a device MAC address" }
		end
		local ok, res: any = pcall(shell.bluetooth.pair, address)
		local succeeded = call_succeeded(ok, res)
		refresh_status(state)
		return { ok = succeeded, address = address }
	elseif action == "remove" then
		local address = extract_address(arg1)
		if address == nil then
			return { ok = false, error = "remove requires a device MAC address" }
		end
		local ok, res: any = pcall(shell.bluetooth.remove, address)
		local succeeded = call_succeeded(ok, res)
		refresh_status(state)
		return { ok = succeeded, address = address }
	elseif action == "trust" then
		local address = extract_address(arg1)
		if address == nil then
			return { ok = false, error = "trust requires a device MAC address" }
		end
		local explicit = parse_bool_arg(arg2)
		local desired = if explicit ~= nil then explicit else true
		local ok, res: any = pcall(shell.bluetooth.set_trusted, address, desired)
		local succeeded = call_succeeded(ok, res)
		refresh_status(state)
		return { ok = succeeded, address = address, trusted = desired }
	elseif action == "refresh" then
		refresh_status(state)
		local adapter = Panel.default_adapter(state)
		return {
			ok = true,
			available = state.available,
			powered = adapter ~= nil and adapter.powered,
			discovering = adapter ~= nil and adapter.discovering,
			devices = #state.devices,
		}
	elseif action == "status" then
		local adapter = Panel.default_adapter(state)
		local connected, paired, available = Panel.categorize_devices(state)
		return {
			ok = true,
			available = state.available,
			powered = adapter ~= nil and adapter.powered,
			discovering = adapter ~= nil and adapter.discovering,
			adapter = if adapter ~= nil then adapter.alias else nil,
			connected_count = #connected,
			paired_count = #paired,
			available_count = #available,
		}
	end

	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: BluetoothState, new_config: JsonObject)
	local raw_cfg: any = new_config
	local cfg: { [string]: any } = if type(raw_cfg) == "table" then raw_cfg else {}
	state.config = cfg
	state.auto_scan_on_open = read_bool_config(cfg, "auto_scan_on_open", "autoScanOnOpen", true)
	state.show_badge = read_bool_config(cfg, "show_badge", "showBadge", true)
	state.fingerprint = compute_fingerprint(state)
end

function M.destroy(state: BluetoothState)
	stop_owned_discovery(state)
	state.destroyed = true
	state.panel_open = false
	state.paired_expanded = false
	state.available_expanded = false
	state.expanded_address = nil
	state.confirm_forget_address = nil
end

return M
