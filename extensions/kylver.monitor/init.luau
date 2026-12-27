--!strict
-- SPDX-License-Identifier: MIT

local LayoutMap = require("layout_map")
local Panel = require("panel")

type MonitorInfo = LayoutMap.MonitorInfo
type MonitorMode = LayoutMap.MonitorMode
type MonitorState = Panel.MonitorState
type OutputBrightness = Panel.OutputBrightness
type ConnectorBrightness = Panel.ConnectorBrightness
type NightLightState = Panel.NightLightState

local EXT_ID = "kylver.monitor"
local NIGHT_LIGHT_MIN_K = Panel.NIGHT_LIGHT_MIN_K
local NIGHT_LIGHT_MAX_K = Panel.NIGHT_LIGHT_MAX_K
local NIGHT_LIGHT_STEP_K = Panel.NIGHT_LIGHT_STEP_K
local DEFAULT_WARM_KELVIN = Panel.NIGHT_LIGHT_DEFAULT_K
local DEFAULT_DAY_KELVIN = 6500

local M = {}

local function format_rate_str(rate: number): string
	local rounded = math.floor(rate * 100 + 0.5) / 100
	local s = string.format("%.2f", rounded)
	s = string.gsub(s, "0+$", "")
	s = string.gsub(s, "%.$", "")
	return s
end

local function clamp_percent(raw: number, min_pct: number?): number
	if raw ~= raw or raw == math.huge or raw == -math.huge then
		return 100
	end
	local floor_pct = if min_pct ~= nil then min_pct else 0
	return math.clamp(math.floor(raw + 0.5), floor_pct, 100)
end

local function clamp_kelvin(raw: number): number
	if raw ~= raw or raw == math.huge or raw == -math.huge then
		return DEFAULT_WARM_KELVIN
	end
	return math.clamp(math.floor(raw + 0.5), NIGHT_LIGHT_MIN_K, NIGHT_LIGHT_MAX_K)
end

local function clamp_kelvin_step(raw: number): number
	if raw ~= raw or raw == math.huge or raw == -math.huge then
		return DEFAULT_WARM_KELVIN
	end
	local stepped = math.floor((raw + NIGHT_LIGHT_STEP_K / 2) / NIGHT_LIGHT_STEP_K) * NIGHT_LIGHT_STEP_K
	return math.clamp(stepped, NIGHT_LIGHT_MIN_K, NIGHT_LIGHT_MAX_K)
end

local function extract_backend_kind(raw: any): string
	if type(raw) ~= "table" then
		return "unavailable"
	end
	if type(raw.backend) == "string" and raw.backend ~= "" then
		return raw.backend
	end
	if type(raw.backend) == "table" and type(raw.backend.kind) == "string" and raw.backend.kind ~= "" then
		return raw.backend.kind
	end
	if type(raw.device) == "string" and raw.device ~= "" then
		return "sysfs"
	end
	if raw.available == true then
		return "sysfs"
	end
	return "unavailable"
end

local function extract_device(raw: any): string?
	if type(raw) ~= "table" then
		return nil
	end
	if type(raw.device) == "string" and raw.device ~= "" then
		return raw.device
	end
	if type(raw.backend) == "table" then
		if type(raw.backend.device) == "string" and raw.backend.device ~= "" then
			return raw.backend.device
		end
		if type(raw.backend.bus) == "number" then
			return "i2c-" .. tostring(math.floor(raw.backend.bus))
		end
	end
	return nil
end

local function parse_output_brightness(raw: any): OutputBrightness?
	if type(raw) ~= "table" then
		return nil
	end
	if type(raw.available) ~= "boolean" and type(raw.percent) ~= "number" and raw.backend == nil then
		return nil
	end
	local available = raw.available == true
	local backend = extract_backend_kind(raw)
	local min_pct = if backend == "sysfs" then 1 else 0
	local pct = if type(raw.percent) == "number" then clamp_percent(raw.percent, min_pct) else 100
	if not available and backend == "sysfs" and raw.backend == nil and raw.device == nil then
		backend = "unavailable"
	end
	return {
		available = available,
		percent = pct,
		backend = backend,
		device = extract_device(raw),
	}
end

local function normalize_modes(raw_modes: { OutputModeSummary }?): { MonitorMode }
	local out: { MonitorMode } = {}
	if type(raw_modes) ~= "table" then
		return out
	end
	for _, mode in ipairs(raw_modes) do
		-- Older snapshots may provide refresh in Hz instead of millihertz.
		local m = mode :: OutputModeSummary & { refresh: number? }
		if type(m) == "table" and type(m.width) == "number" and type(m.height) == "number" then
			local mhz = if type(m.refresh_mhz) == "number" and m.refresh_mhz > 0
				then math.floor(m.refresh_mhz)
				elseif type(m.refresh) == "number" and m.refresh > 0 then math.floor(m.refresh * 1000 + 0.5)
				else 60000
			local hz = mhz / 1000.0
			table.insert(out, {
				width = math.floor(m.width),
				height = math.floor(m.height),
				refresh = hz,
				refresh_mhz = mhz,
				rate_str = format_rate_str(hz),
			})
		end
	end
	return out
end

local function normalize_outputs(
	raw_outputs: { OutputSummary },
	brightness_by_output: { [string]: OutputBrightness },
	fallback_available: boolean,
	fallback_pct: number
): { MonitorInfo }
	local out: { MonitorInfo } = {}
	if type(raw_outputs) ~= "table" then
		return out
	end
	for idx, o in ipairs(raw_outputs) do
		if type(o) == "table" and type(o.name) == "string" and o.name ~= "" then
			local scale_120 = if type(o.scale_120) == "number" and o.scale_120 > 0
				then math.floor(o.scale_120)
				else 120
			local refresh_mhz = if type(o.refresh_mhz) == "number" and o.refresh_mhz > 0
				then math.floor(o.refresh_mhz)
				else 60000
			local desc = if type(o.description) == "string" and o.description ~= ""
				then o.description
				else o.name
			local mirror_of = if type(o.mirror_of) == "string" and o.mirror_of ~= ""
				then o.mirror_of
				else nil
			local enabled = if type(o.enabled) == "boolean" then o.enabled else true
			local entry = brightness_by_output[o.name]
			local mon_bright_avail = if entry ~= nil then entry.available else fallback_available
			local mon_bright_pct = if entry ~= nil then entry.percent else fallback_pct
			local mon_bright_backend: string? = if entry ~= nil and entry.backend ~= "unavailable"
				then entry.backend
				else nil

			table.insert(out, {
				id = idx,
				name = o.name,
				description = desc,
				make = if type(o.make) == "string" and o.make ~= "" then o.make else nil,
				model = if type(o.model) == "string" and o.model ~= "" then o.model else nil,
				serial = if type(o.serial) == "string" and o.serial ~= "" then o.serial else nil,
				internal = o.internal == true,
				focused = o.focused == true,
				enabled = enabled,
				active_workspace = if type(o.active_workspace) == "number" then math.floor(o.active_workspace) else nil,
				gamma_controlled = o.gamma_controlled == true,
				width = if type(o.width) == "number" and o.width > 0 then math.floor(o.width) else 1920,
				height = if type(o.height) == "number" and o.height > 0 then math.floor(o.height) else 1080,
				refresh = refresh_mhz / 1000.0,
				refresh_mhz = refresh_mhz,
				scale = scale_120 / 120.0,
				scale_120 = scale_120,
				x = if type(o.x) == "number" then math.floor(o.x) else 0,
				y = if type(o.y) == "number" then math.floor(o.y) else 0,
				transform = if type(o.transform) == "number" then math.floor(o.transform) % 4 else 0,
				brightness = mon_bright_pct,
				brightness_available = mon_bright_avail,
				brightness_backend = mon_bright_backend,
				mirror_of = mirror_of,
				width_mm = if type(o.physical_width_mm) == "number" and o.physical_width_mm > 0
					then math.floor(o.physical_width_mm)
					else nil,
				height_mm = if type(o.physical_height_mm) == "number" and o.physical_height_mm > 0
					then math.floor(o.physical_height_mm)
					else nil,
				modes = normalize_modes(o.available_modes),
			})
		end
	end
	return out
end

local function selected_monitor(state: MonitorState): MonitorInfo?
	return state.monitors[state.selected_index] or state.monitors[1]
end

local function find_monitor_by_name(state: MonitorState, name: string?): MonitorInfo?
	if name == nil or name == "" then
		return nil
	end
	for _, mon in ipairs(state.monitors) do
		if mon.name == name then
			return mon
		end
	end
	return nil
end

local BRIGHTNESS_HOLD_SECS = 1.5

local function resolve_brightness_hold(state: MonitorState, output_name: string, incoming: OutputBrightness): OutputBrightness
	local hold = state.brightness_holds[output_name]
	if hold == nil then
		return incoming
	end
	if not incoming.available then
		state.brightness_holds[output_name] = nil
		return incoming
	end
	if hold.dragging then
		return {
			available = incoming.available,
			percent = hold.percent,
			backend = incoming.backend,
			device = incoming.device,
		}
	end
	local matched = incoming.percent == hold.percent
	local expired = os.clock() >= hold.until_sec
	local known_echo = (hold.stale_percent ~= nil and incoming.percent == hold.stale_percent)
		or hold.emitted_values[incoming.percent] == true
	local external_change = hold.stale_percent ~= nil and not known_echo
	if matched or expired or external_change then
		state.brightness_holds[output_name] = nil
		return incoming
	end
	return {
		available = incoming.available,
		percent = hold.percent,
		backend = incoming.backend,
		device = incoming.device,
	}
end

local function store_output_brightness(state: MonitorState, output_name: string, entry: OutputBrightness)
	state.brightness_by_output[output_name] = entry
	local backend_kind: string? = if entry.backend ~= "unavailable" then entry.backend else nil
	state.brightness_by_connector[output_name] = {
		available = entry.available,
		percent = entry.percent,
		backend_kind = backend_kind,
		device = entry.device,
	}
	for _, mon in ipairs(state.monitors) do
		if mon.name == output_name then
			mon.brightness_available = entry.available
			mon.brightness = entry.percent
			mon.brightness_backend = backend_kind
		end
	end
end

local function store_backend_brightness(state: MonitorState, output_name: string, entry: OutputBrightness)
	local effective = resolve_brightness_hold(state, output_name, entry)
	store_output_brightness(state, output_name, effective)
end

local function record_brightness_hold(
	state: MonitorState,
	output_name: string,
	percent: number,
	dragging: boolean,
	prev_percent: number?
)
	local existing = state.brightness_holds[output_name]
	local active = if existing ~= nil and (existing.dragging or os.clock() < existing.until_sec) then existing else nil
	local stale_percent = if active ~= nil then active.stale_percent else prev_percent
	local emitted_values: { [number]: boolean } = if active ~= nil then active.emitted_values else {}
	emitted_values[percent] = true
	state.brightness_holds[output_name] = {
		dragging = dragging,
		percent = percent,
		stale_percent = stale_percent,
		emitted_values = emitted_values,
		until_sec = os.clock() + BRIGHTNESS_HOLD_SECS,
	}
end

local function sync_selected_brightness(state: MonitorState)
	local mon = selected_monitor(state)
	if mon ~= nil then
		local entry = state.brightness_by_output[mon.name]
		if entry ~= nil then
			mon.brightness_available = entry.available
			mon.brightness = entry.percent
			mon.brightness_backend = if entry.backend ~= "unavailable" then entry.backend else nil
		end
		state.brightness_available = (mon.brightness_available == true)
		local min_pct = if mon.brightness_backend == "sysfs" then 1 else 0
		state.brightness_percent = clamp_percent(mon.brightness or 100, min_pct)
	end
end

type PriorBrightnessSnapshot = {
	entry: OutputBrightness?,
	selected_pct: number,
	mon_pct: number?,
	mon_avail: boolean?,
	mon_backend: string?,
}

type BrightnessUpdate = {
	target_name: string,
	target_mon: MonitorInfo?,
	raw_val: number,
	is_dragging: boolean,
	is_commit: boolean,
	use_table_arg: boolean,
}

local function restore_output_brightness(
	state: MonitorState,
	output_name: string,
	target_mon: MonitorInfo?,
	prior: PriorBrightnessSnapshot
)
	if prior.entry ~= nil then
		store_output_brightness(state, output_name, prior.entry)
		return
	end
	state.brightness_by_output[output_name] = nil
	state.brightness_by_connector[output_name] = nil
	if target_mon ~= nil then
		if prior.mon_pct ~= nil then
			target_mon.brightness = prior.mon_pct
		end
		if prior.mon_avail ~= nil then
			target_mon.brightness_available = prior.mon_avail
		end
		target_mon.brightness_backend = prior.mon_backend
	end
end

local function apply_output_brightness(state: MonitorState, update: BrightnessUpdate)
	local target_name = update.target_name
	local target_mon = update.target_mon
	local prev = state.brightness_by_output[target_name]
	local prior: PriorBrightnessSnapshot = {
		entry = prev,
		selected_pct = state.brightness_percent,
		mon_pct = if target_mon ~= nil then target_mon.brightness else nil,
		mon_avail = if target_mon ~= nil then target_mon.brightness_available else nil,
		mon_backend = if target_mon ~= nil then target_mon.brightness_backend else nil,
	}
	local is_avail = if prev ~= nil
		then prev.available
		elseif target_mon ~= nil then (target_mon.brightness_available == true)
		else state.brightness_available
	local backend = if prev ~= nil
		then prev.backend
		elseif target_mon ~= nil and type(target_mon.brightness_backend) == "string" then target_mon.brightness_backend
		elseif target_mon ~= nil and target_mon.internal then "sysfs"
		else "ddc-ci"
	local min_pct = if backend == "sysfs" then 1 else 0
	local pct = clamp_percent(update.raw_val, min_pct)
	local prev_pct: number? = if prev ~= nil then prev.percent else prior.mon_pct

	record_brightness_hold(state, target_name, pct, update.is_dragging, prev_pct)
	store_output_brightness(state, target_name, {
		available = is_avail,
		percent = pct,
		backend = backend,
		device = if prev ~= nil then prev.device else nil,
	})
	if not update.use_table_arg then
		state.brightness_percent = pct
	end
	sync_selected_brightness(state)
	if not (update.is_commit or is_avail) then
		return
	end

	local ok: boolean
	if update.use_table_arg then
		local req: { percent: number, connector: string?, monitor: string?, output: string? } = {
			output = target_name,
			percent = pct,
		}
		ok = pcall(shell.compositor.brightness_set, req, nil)
	else
		ok = pcall(shell.compositor.brightness_set, pct, target_name)
	end
	if not ok then
		state.brightness_holds[target_name] = nil
		restore_output_brightness(state, target_name, target_mon, prior)
		if not update.use_table_arg then
			state.brightness_percent = prior.selected_pct
		end
		sync_selected_brightness(state)
	end
end

type BrightnessEntry = DisplayBrightnessInfo & { name: string? }

local function apply_brightness_list(state: MonitorState, raw_list: { BrightnessEntry }): boolean
	if type(raw_list) ~= "table" then
		return false
	end
	local applied = false
	for _, item in ipairs(raw_list) do
		if type(item) == "table" then
			local out_name = if type(item.output_name) == "string" and item.output_name ~= ""
				then item.output_name
				elseif type(item.connector) == "string" and item.connector ~= "" then item.connector
				elseif type(item.name) == "string" and item.name ~= "" then item.name
				else nil
			if out_name ~= nil then
				local parsed = parse_output_brightness(item)
				if parsed ~= nil then
					store_backend_brightness(state, out_name, parsed)
					applied = true
				end
			end
		end
	end
	return applied
end

local function apply_brightness_map(state: MonitorState, raw_map: any): boolean
	if type(raw_map) ~= "table" then
		return false
	end
	local applied = false
	for conn, raw_info in pairs(raw_map) do
		if type(conn) == "string" and conn ~= "" then
			local parsed = parse_output_brightness(raw_info)
			if parsed ~= nil then
				store_backend_brightness(state, conn, parsed)
				applied = true
			end
		end
	end
	return applied
end

local function refresh_connector_brightness(state: MonitorState, connector: string)
	local ok, status: any = pcall(shell.compositor.brightness_get, connector)
	if ok then
		local parsed = parse_output_brightness(status)
		if parsed ~= nil then
			store_backend_brightness(state, connector, parsed)
			return
		end
	end
	store_output_brightness(state, connector, {
		available = false,
		percent = 100,
		backend = "unavailable",
		device = nil,
	})
end

local function refresh_brightness(state: MonitorState)
	local ok_list, list: any = pcall(shell.compositor.brightness_list)
	if ok_list and apply_brightness_list(state, list) then
		sync_selected_brightness(state)
		return
	end
	if #state.monitors > 0 then
		for _, mon in ipairs(state.monitors) do
			refresh_connector_brightness(state, mon.name)
		end
		sync_selected_brightness(state)
		return
	end
	local ok, status: any = pcall(shell.compositor.brightness_get, nil)
	if ok then
		local parsed = parse_output_brightness(status)
		if parsed ~= nil then
			state.brightness_available = parsed.available
			state.brightness_percent = parsed.percent
			if type(status) == "table" then
				local out_name = if type(status.output_name) == "string" and status.output_name ~= ""
					then status.output_name
					elseif type(status.connector) == "string" and status.connector ~= "" then status.connector
					else nil
				if out_name ~= nil then
					store_output_brightness(state, out_name, parsed)
				end
			end
			return
		end
	end
	state.brightness_available = false
end

local function apply_night_light(state: MonitorState, raw: any): boolean
	if type(raw) ~= "table" then
		return false
	end
	local has_nl_field = type(raw.available) == "boolean"
		or type(raw.enabled) == "boolean"
		or type(raw.active) == "boolean"
		or type(raw.mode) == "string"
		or type(raw.effective_kelvin) == "number"
		or type(raw.target_night_kelvin) == "number"
		or type(raw.temperature_k) == "number"
		or type(raw.kelvin) == "number"
	if not has_nl_field then
		return false
	end

	if type(raw.available) == "boolean" then
		state.night_light_available = raw.available
	else
		state.night_light_available = true
	end

	local nl = state.night_light
	if type(raw.enabled) == "boolean" then
		nl.enabled = raw.enabled
		state.night_light_enabled = raw.enabled
	end
	if type(raw.active) == "boolean" then
		nl.active = raw.active
	elseif type(raw.enabled) == "boolean" then
		nl.active = raw.enabled
	end
	if type(raw.mode) == "string" and raw.mode ~= "" then
		nl.mode = raw.mode
	end
	local raw_target_k: number? = if type(raw.target_night_kelvin) == "number" and raw.target_night_kelvin > 0
		then raw.target_night_kelvin
		elseif type(raw.temperature_k) == "number" and raw.temperature_k > 0 then raw.temperature_k
		elseif type(raw.kelvin) == "number" and raw.kelvin > 0 then raw.kelvin
		else nil
	if raw_target_k ~= nil then
		local clamped = clamp_kelvin(raw_target_k)
		nl.target_night_kelvin = clamped
		state.night_light_temp_k = clamped
	end
	if type(raw.effective_kelvin) == "number" and raw.effective_kelvin > 0 then
		nl.effective_kelvin = clamp_kelvin(raw.effective_kelvin)
	elseif nl.active and raw_target_k ~= nil then
		nl.effective_kelvin = state.night_light_temp_k
	elseif not nl.enabled then
		nl.effective_kelvin = DEFAULT_DAY_KELVIN
	end
	if type(raw.hardware_ctm_active) == "boolean" then
		nl.hardware_ctm_active = raw.hardware_ctm_active
	end
	if type(raw.yielded_outputs) == "table" then
		local yielded: { string } = {}
		for _, item in ipairs(raw.yielded_outputs) do
			if type(item) == "string" and item ~= "" then
				table.insert(yielded, item)
			end
		end
		nl.yielded_outputs = yielded
	end
	return true
end

local function refresh_night_light(state: MonitorState)
	local ok, nl: any = pcall(shell.compositor.night_light_status)
	if ok and type(nl) == "table" then
		apply_night_light(state, nl)
	elseif not ok then
		state.night_light_available = false
	end
end

local function refresh_text_size(state: MonitorState)
	local ok, px = pcall(shell.theme.text_size)
	if ok and type(px) == "number" and px > 0 then
		state.text_size_px = math.clamp(math.floor(px + 0.5), 8, 28)
	end
end

local function same_layout(previous: { MonitorInfo }, current: { MonitorInfo }): boolean
	if #previous ~= #current then
		return false
	end
	for i, mon in ipairs(previous) do
		local next_mon = current[i]
		if mon.name ~= next_mon.name or mon.make ~= next_mon.make or mon.model ~= next_mon.model
			or mon.serial ~= next_mon.serial or mon.description ~= next_mon.description
			or mon.enabled ~= next_mon.enabled or mon.mirror_of ~= next_mon.mirror_of
			or mon.x ~= next_mon.x or mon.y ~= next_mon.y
			or mon.width ~= next_mon.width or mon.height ~= next_mon.height
			or mon.scale_120 ~= next_mon.scale_120 or mon.transform ~= next_mon.transform
		then
			return false
		end
	end
	return true
end

local function apply_outputs(state: MonitorState, raw_outputs: { OutputSummary })
	local prev_name = if state.monitors[state.selected_index] then state.monitors[state.selected_index].name else nil
	local monitors = normalize_outputs(
		raw_outputs,
		state.brightness_by_output,
		state.brightness_available,
		state.brightness_percent
	)
	-- Compare against the committed layout, not the drag preview. A connector
	-- can be reused by a different screen without changing its name.
	local drag = state.drag_session
	if drag ~= nil then
		if same_layout(drag.snapshot, monitors) then
			local preview = state.monitors[drag.monitor_index]
			monitors[drag.monitor_index].x = preview.x
			monitors[drag.monitor_index].y = preview.y
		else
			state.drag_session = nil
		end
	end
	state.monitors = monitors

	local has_mirror = false
	local found_idx: number? = nil
	for i, mon in ipairs(monitors) do
		if mon.mirror_of ~= nil then
			has_mirror = true
		end
		if prev_name ~= nil and mon.name == prev_name then
			found_idx = i
		end
	end
	state.mirror = has_mirror

	if found_idx ~= nil then
		state.selected_index = found_idx
	else
		local focused_idx = 1
		for i, mon in ipairs(monitors) do
			if mon.focused then
				focused_idx = i
				break
			end
		end
		state.selected_index = math.clamp(focused_idx, 1, math.max(1, #monitors))
	end
	sync_selected_brightness(state)
end

local function apply_monitor_snapshot(state: MonitorState, raw: any)
	if type(raw) ~= "table" then
		return
	end
	if type(raw.brightness_list) == "table" then
		apply_brightness_list(state, raw.brightness_list)
	end
	if type(raw.brightness_by_output) == "table" then
		apply_brightness_map(state, raw.brightness_by_output)
	end
	if type(raw.brightness_by_connector) == "table" then
		apply_brightness_map(state, raw.brightness_by_connector)
	end
	if type(raw.display_backlight) == "table" then
		local bl = parse_output_brightness(raw.display_backlight)
		if bl ~= nil then
			if bl.available and bl.backend == "unavailable" then
				bl.backend = "sysfs"
			end
			local matched_internal = false
			for _, mon in ipairs(state.monitors) do
				local existing = state.brightness_by_output[mon.name]
				if mon.internal or (existing ~= nil and existing.backend == "sysfs") then
					-- Night Light updates can lack a primary backlight even when this
					-- connector is controllable. Keep the slider under the pointer.
					if not bl.available and existing ~= nil and existing.available then
						refresh_connector_brightness(state, mon.name)
					else
						store_backend_brightness(state, mon.name, bl)
					end
					matched_internal = true
				end
			end
			if not matched_internal and #state.monitors == 1 then
				local only = state.monitors[1]
				local existing = state.brightness_by_output[only.name]
				if existing == nil or existing.backend ~= "ddc-ci" then
					store_backend_brightness(state, only.name, {
						available = bl.available,
						percent = bl.percent,
						backend = if bl.available then "sysfs" else "unavailable",
						device = bl.device,
					})
				end
			end
		end
	end

	if type(raw.night_light) == "table" then
		apply_night_light(state, raw.night_light)
	else
		if type(raw.night_light_available) == "boolean" then
			state.night_light_available = raw.night_light_available
		end
		if type(raw.night_light_enabled) == "boolean" then
			if raw.night_light_available == nil and raw.night_light_enabled == true then
				state.night_light_available = true
			end
			local enabled = raw.night_light_enabled
			state.night_light_enabled = enabled
			state.night_light.enabled = enabled
			state.night_light.active = enabled
			if enabled and (state.night_light.mode == "off" or state.night_light.mode == "") then
				state.night_light.mode = "manual"
			elseif not enabled and state.night_light.mode == "manual" then
				state.night_light.mode = "off"
			end
			if not enabled then
				state.night_light.effective_kelvin = DEFAULT_DAY_KELVIN
			end
		end
		if type(raw.night_light_kelvin) == "number" and raw.night_light_kelvin > 0 then
			local k = clamp_kelvin(raw.night_light_kelvin)
			state.night_light_temp_k = k
			state.night_light.target_night_kelvin = k
			if state.night_light.active then
				state.night_light.effective_kelvin = k
			end
		end
	end

	sync_selected_brightness(state)
end

local function apply_compositor_snapshot(state: MonitorState, snap: any)
	if type(snap) ~= "table" then
		return
	end
	if type(snap.monitor) == "table" then
		apply_monitor_snapshot(state, snap.monitor)
	end
	if type(snap.brightness_list) == "table" then
		apply_brightness_list(state, snap.brightness_list)
	end
	if type(snap.brightness_by_output) == "table" then
		apply_brightness_map(state, snap.brightness_by_output)
	end
	if type(snap.brightness_by_connector) == "table" then
		apply_brightness_map(state, snap.brightness_by_connector)
	end
	if type(snap.night_light) == "table" then
		apply_night_light(state, snap.night_light)
	end
	if type(snap.outputs) == "table" then
		apply_outputs(state, snap.outputs)
	else
		-- Reactive brightness-only snapshot events update output entries on existing monitors.
		for _, mon in ipairs(state.monitors) do
			local entry = state.brightness_by_output[mon.name]
			if entry ~= nil then
				mon.brightness_available = entry.available
				mon.brightness = entry.percent
				mon.brightness_backend = if entry.backend ~= "unavailable" then entry.backend else nil
			end
		end
		sync_selected_brightness(state)
	end
end

local function apply_monitor_update(state: MonitorState, patch: MonitorSetPatch)
	local ok, res = pcall(shell.compositor.set_monitor, patch)
	if not ok then
		shell.log.warn("set_monitor failed: " .. tostring(res))
	end
	local ok_out, outputs = pcall(shell.compositor.outputs)
	if ok_out and type(outputs) == "table" then
		apply_outputs(state, outputs)
	end
end

local function apply_layout_positions(state: MonitorState)
	for _, mon in ipairs(state.monitors) do
		if mon.enabled ~= false then
			local patch: MonitorSetPatch = {
				name = mon.name,
				x = math.floor(mon.x or 0),
				y = math.floor(mon.y or 0),
			}
			pcall(shell.compositor.set_monitor, patch)
		end
	end
end

local function reset_panel_transient_state(state: MonitorState)
	state.panel_open = false
	state.panel_open_by_monitor = {}
	state.details_expanded = false
	state.rotate_menu_open = false
	state.drag_session = nil
end

local function sync_toggle_panel(state: MonitorState, monitor: string?): boolean
	local ok_t, res: any = pcall(shell.ui.toggle_panel, EXT_ID, monitor)
	local next_open = not state.panel_open
	if ok_t and type(res) == "table" and type(res.visible) == "boolean" then
		next_open = res.visible
	end
	if next_open then
		state.panel_open = true
		local ok_out, outputs = pcall(shell.compositor.outputs)
		if ok_out and type(outputs) == "table" then
			apply_outputs(state, outputs)
		end
		refresh_brightness(state)
		refresh_night_light(state)
		refresh_text_size(state)
	else
		reset_panel_transient_state(state)
	end
	return next_open
end

function M.init(): MonitorState
	local cfg = shell.config.get()
	local state: MonitorState = {
		config = if type(cfg) == "table" then cfg else {},
		monitors = {},
		selected_index = 1,
		text_size_px = 13,
		brightness_available = false,
		brightness_percent = 100,
		brightness_by_output = {},
		brightness_by_connector = {},
		brightness_holds = {},
		night_light_available = false,
		night_light_enabled = false,
		night_light_temp_k = DEFAULT_WARM_KELVIN,
		night_light = {
			enabled = false,
			active = false,
			mode = "off",
			effective_kelvin = DEFAULT_DAY_KELVIN,
			target_night_kelvin = DEFAULT_WARM_KELVIN,
			hardware_ctm_active = false,
			yielded_outputs = {},
		},
		mirror = false,
		details_expanded = false,
		rotate_menu_open = false,
		panel_open = false,
		panel_open_by_monitor = {},
		canvas_width = 336,
		canvas_height = 136,
		drag_session = nil,
	}

	local ok, snap = pcall(shell.compositor.snapshot)
	if ok then
		apply_compositor_snapshot(state, snap)
	end

	refresh_brightness(state)
	refresh_night_light(state)
	refresh_text_size(state)

	shell.compositor.on_change(function(payload: any)
		apply_compositor_snapshot(state, payload)
	end)

	pcall(shell.on, "compositor.brightness", function(payload: any)
		apply_compositor_snapshot(state, payload)
	end)

	pcall(shell.on, "monitor.changed", function(payload: any)
		apply_monitor_snapshot(state, payload)
	end)

	shell.theme.on_change(function(_payload: any)
		refresh_text_size(state)
	end)

	shell.ipc.register("toggle", function()
		local visible = sync_toggle_panel(state, nil)
		return { ok = true, open = visible, visible = visible }
	end)

	return state
end

function M.on_ipc(state: MonitorState, action: string, args: any): any
	if action == "toggle" then
		local monitor: string? = nil
		if type(args) == "table" then
			local first = args[1]
			if type(first) == "string" and first ~= "" then
				monitor = first
			elseif type(first) == "table" then
				local f: any = first
				if type(f.monitor) == "string" and f.monitor ~= "" then
					monitor = f.monitor
				elseif type(f.output) == "string" and f.output ~= "" then
					monitor = f.output
				end
			end
		end
		local visible = sync_toggle_panel(state, monitor)
		return { ok = true, open = visible, visible = visible }
	end
	return { ok = false, error = "unknown ipc action" }
end

function M.on_config_change(state: MonitorState, cfg: any)
	if type(cfg) == "table" then
		state.config = cfg
	end
end

function M.on_event(state: MonitorState, topic: string, payload: any)
	if topic == "compositor.changed" or string.sub(topic, 1, 11) == "compositor." then
		apply_compositor_snapshot(state, payload)
	elseif topic == "monitor.changed" then
		apply_monitor_snapshot(state, payload)
	elseif topic == "theme.changed" then
		refresh_text_size(state)
	end
end

function M.render_bar(state: MonitorState, ctx: any): any
	local bar_monitor: string? = if type(ctx) == "table"
			and type(ctx.monitor_name) == "string"
			and ctx.monitor_name ~= ""
		then ctx.monitor_name
		else nil
	if type(ctx) == "table" and type(ctx.panel_open) == "boolean" then
		local mon_key = bar_monitor or "primary"
		local was_any_open = false
		for _, open in pairs(state.panel_open_by_monitor) do
			if open then
				was_any_open = true
				break
			end
		end
		state.panel_open_by_monitor[mon_key] = ctx.panel_open
		local any_open = false
		for _, open in pairs(state.panel_open_by_monitor) do
			if open then
				any_open = true
				break
			end
		end
		if any_open then
			state.panel_open = true
		elseif was_any_open then
			reset_panel_transient_state(state)
		end
	end
	local mon = find_monitor_by_name(state, bar_monitor) or selected_monitor(state)
	local glyph = if mon and mon.internal then "󰌢" else "󰍹"
	local tooltip = if mon
		then string.format(
			"%s · %d×%d @ %d Hz · %.2g×",
			mon.description,
			mon.width,
			mon.height,
			math.floor((mon.refresh or 60) + 0.5),
			mon.scale or 1
		)
		else "Display & Monitor settings"
	if mon ~= nil then
		local entry = state.brightness_by_output[mon.name]
		if entry ~= nil and entry.available then
			tooltip = tooltip .. string.format(" · %d%%", clamp_percent(entry.percent))
		elseif mon.brightness_available == true then
			tooltip = tooltip .. string.format(" · %d%%", clamp_percent(mon.brightness or 100))
		end
	elseif state.brightness_available then
		tooltip = tooltip .. string.format(" · %d%%", state.brightness_percent)
	end
	if state.night_light_available and state.night_light_enabled and state.night_light.active then
		tooltip = tooltip .. string.format(" · Night Light %dK", state.night_light.effective_kelvin)
	end

	local on_press: ActionRef = if bar_monitor ~= nil
		then ui.action("toggle_panel", { monitor = bar_monitor })
		else "toggle_panel"
	local on_wheel: ActionRef = if bar_monitor ~= nil
		then ui.action("bar_wheel", { output = bar_monitor })
		else "bar_wheel"

	return ui.bar_icon_button({
		key = "kylver_monitor_bar_btn",
		glyph = glyph,
		slot = "icon",
		active = if ctx and ctx.panel_open then true else false,
		tooltip = tooltip,
		on_press = on_press,
		on_wheel = on_wheel,
	})
end

function M.render_panel(state: MonitorState, panel_ctx: any): any
	state.panel_open = true
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: MonitorState, action_id: string, payload: any): boolean?
	if action_id == "toggle_panel" then
		local monitor: string? = nil
		if type(payload) == "table" then
			if type(payload.monitor) == "string" and payload.monitor ~= "" then
				monitor = payload.monitor
			elseif type(payload.output) == "string" and payload.output ~= "" then
				monitor = payload.output
			end
		end
		sync_toggle_panel(state, monitor)
		return nil
	end

	if action_id == "bar_wheel" then
		local payload_output: string? = nil
		if type(payload) == "table" then
			if type(payload.output) == "string" and payload.output ~= "" then
				payload_output = payload.output
			elseif type(payload.monitor) == "string" and payload.monitor ~= "" then
				payload_output = payload.monitor
			elseif type(payload.connector) == "string" and payload.connector ~= "" then
				payload_output = payload.connector
			end
		end
		local mon = find_monitor_by_name(state, payload_output) or selected_monitor(state)
		local target_output: string? = payload_output or (if mon ~= nil then mon.name else nil)

		local target_entry: OutputBrightness? = if target_output ~= nil
			then state.brightness_by_output[target_output]
			else nil
		local avail = if target_entry ~= nil
			then target_entry.available
			elseif mon ~= nil then (mon.brightness_available == true)
			else state.brightness_available
		if not avail then
			return nil
		end

		local step = if type(state.config.brightness_step) == "number"
			then math.clamp(math.floor(state.config.brightness_step + 0.5), 1, 25)
			else 5
		local steps = 0
		if type(payload) == "number" then
			steps = if payload > 0 then 1 elseif payload < 0 then -1 else 0
		elseif type(payload) == "table" then
			local dir = payload.direction
			if dir == "up" or dir == "right" then
				local mag = math.abs(
					tonumber(payload.steps_y) or tonumber(payload.step_y) or tonumber(payload.steps) or 1
				)
				steps = math.max(1, math.floor(mag + 0.5))
			elseif dir == "down" or dir == "left" then
				local mag = math.abs(
					tonumber(payload.steps_y) or tonumber(payload.step_y) or tonumber(payload.steps) or 1
				)
				steps = -math.max(1, math.floor(mag + 0.5))
			else
				local sy = tonumber(payload.steps_y) or tonumber(payload.step_y) or tonumber(payload.steps)
				if sy ~= nil and sy ~= 0 then
					local mag = math.max(1, math.floor(math.abs(sy) + 0.5))
					steps = if sy > 0 then mag else -mag
				else
					local dy = tonumber(payload.dy) or tonumber(payload.delta_y) or tonumber(payload.delta) or 0
					steps = if dy > 0 then 1 elseif dy < 0 then -1 else 0
				end
			end
		end
		local delta = math.clamp(math.floor(steps * step), -100, 100)
		if delta ~= 0 then
			local req: { delta: number, connector: string?, monitor: string?, output: string? } = {
				delta = delta,
				output = if target_output ~= nil and target_output ~= "" then target_output else nil,
			}
			local ok, status: any = pcall(shell.compositor.brightness_adjust, req, nil)
			if ok and type(status) == "table" and type(status.percent) == "number" then
				local pct = clamp_percent(status.percent)
				if target_output ~= nil and target_output ~= "" then
					local prev = state.brightness_by_output[target_output]
					local parsed_backend = extract_backend_kind(status)
					local backend = if parsed_backend ~= "unavailable"
						then parsed_backend
						elseif prev ~= nil then prev.backend
						else "sysfs"
					local device = extract_device(status) or (if prev ~= nil then prev.device else nil)
					local prev_pct: number? = if prev ~= nil then prev.percent else nil
					record_brightness_hold(state, target_output, pct, false, prev_pct)
					store_output_brightness(state, target_output, {
						available = true,
						percent = pct,
						backend = backend,
						device = device,
					})
				end
				sync_selected_brightness(state)
			end
		end
		return nil
	end

	if action_id == "open_settings" then
		pcall(shell.ui.open_settings, "displays")
		return nil
	end

	if action_id == "toggle_details" then
		state.details_expanded = not state.details_expanded
		if not state.details_expanded then
			state.rotate_menu_open = false
		end
		return nil
	end

	if action_id == "select_monitor" and type(payload) == "table" and type(payload.index) == "number" then
		local index = math.clamp(math.floor(payload.index), 1, math.max(1, #state.monitors))
		state.rotate_menu_open = payload.rotate == true and (index ~= state.selected_index or not state.rotate_menu_open)
		if state.rotate_menu_open then
			state.details_expanded = true
		end
		state.selected_index = index
		local mon = selected_monitor(state)
		if mon ~= nil then
			local ok_list, list: any = pcall(shell.compositor.brightness_list)
			if not (ok_list and apply_brightness_list(state, list)) then
				refresh_connector_brightness(state, mon.name)
			end
			sync_selected_brightness(state)
		end
		return nil
	end

	if action_id == "toggle_rotate_menu" then
		state.rotate_menu_open = not state.rotate_menu_open
		return nil
	end

	if action_id == "set_rotation" and type(payload) == "table" then
		local mon = selected_monitor(state)
		if mon ~= nil and type(payload.transform) == "number" then
			local t = math.floor(payload.transform) % 4
			mon.transform = t
			state.rotate_menu_open = false
			apply_monitor_update(state, {
				name = mon.name,
				transform = t,
			})
		end
		return nil
	end

	if action_id == "set_scale" and type(payload) == "table" then
		local mon = selected_monitor(state)
		if mon ~= nil and type(payload.scale_120) == "number" then
			local s120 = math.floor(payload.scale_120)
			mon.scale_120 = s120
			mon.scale = s120 / 120.0
			apply_monitor_update(state, {
				name = mon.name,
				scale_120 = s120,
			})
		end
		return nil
	end

	if action_id == "set_resolution" and type(payload) == "table" then
		local mon = selected_monitor(state)
		if mon ~= nil and type(payload.width) == "number" and type(payload.height) == "number" then
			local w = math.floor(payload.width)
			local h = math.floor(payload.height)
			mon.width = w
			mon.height = h
			apply_monitor_update(state, {
				name = mon.name,
				width = w,
				height = h,
			})
		end
		return nil
	end

	if action_id == "set_refresh" and type(payload) == "table" then
		local mon = selected_monitor(state)
		if mon ~= nil then
			local mhz = if type(payload.refresh_mhz) == "number"
				then math.floor(payload.refresh_mhz)
				elseif type(payload.refresh) == "number" then math.floor(payload.refresh * 1000 + 0.5)
				else mon.refresh_mhz
			mon.refresh_mhz = mhz
			mon.refresh = mhz / 1000.0
			apply_monitor_update(state, {
				name = mon.name,
				width = mon.width,
				height = mon.height,
				refresh_mhz = mhz,
			})
		end
		return nil
	end

	if
		action_id == "brightness_change"
		or action_id == "brightness_commit"
		or action_id == "output_brightness_change"
		or action_id == "output_brightness_commit"
	then
		local val: number? = if type(payload) == "table" and type(payload.value) == "number"
			then payload.value
			elseif type(payload) == "number" then payload
			else nil
		if val ~= nil then
			local explicit_output: string? = nil
			if type(payload) == "table" then
				if type(payload.output) == "string" and payload.output ~= "" then
					explicit_output = payload.output
				elseif type(payload.connector) == "string" and payload.connector ~= "" then
					explicit_output = payload.connector
				elseif type(payload.monitor) == "string" and payload.monitor ~= "" then
					explicit_output = payload.monitor
				elseif type(payload.name) == "string" and payload.name ~= "" then
					explicit_output = payload.name
				end
			end

			local is_commit = (action_id == "brightness_commit" or action_id == "output_brightness_commit")
			local phase: string? = if type(payload) == "table" and type(payload.phase) == "string"
				then payload.phase
				else nil
			local is_dragging = not is_commit and (phase == "down" or phase == "move")
			local is_output_action = (action_id == "output_brightness_change" or action_id == "output_brightness_commit")
			if is_output_action or explicit_output ~= nil then
				local sel_mon = selected_monitor(state)
				local target_name = explicit_output or (if sel_mon ~= nil then sel_mon.name else nil)
				if target_name ~= nil and target_name ~= "" then
					local target_mon = find_monitor_by_name(state, target_name)
					apply_output_brightness(state, {
						target_name = target_name,
						target_mon = target_mon,
						raw_val = val,
						is_dragging = is_dragging,
						is_commit = is_commit,
						use_table_arg = true,
					})
				end
			else
				local mon = selected_monitor(state)
				if mon ~= nil then
					apply_output_brightness(state, {
						target_name = mon.name,
						target_mon = mon,
						raw_val = val,
						is_dragging = is_dragging,
						is_commit = is_commit,
						use_table_arg = false,
					})
				elseif is_commit or state.brightness_available then
					local prev_pct = state.brightness_percent
					local pct = clamp_percent(val, 1)
					state.brightness_percent = pct
					local ok = pcall(shell.compositor.brightness_set, pct, nil)
					if not ok then
						state.brightness_percent = prev_pct
					end
				end
			end
		end
		return nil
	end

	if action_id == "toggle_night_light" or action_id == "night_light_toggle" then
		local nl = state.night_light
		local has_explicit = (type(payload) == "table" and type(payload.checked) == "boolean")
			or type(payload) == "boolean"
		local next_enabled = if type(payload) == "table" and type(payload.checked) == "boolean"
			then payload.checked
			elseif type(payload) == "boolean" then payload
			else not state.night_light_enabled
		local target_k = clamp_kelvin_step(state.night_light_temp_k or nl.target_night_kelvin or DEFAULT_WARM_KELVIN)

		if not has_explicit or next_enabled ~= state.night_light_enabled then
			local ok, res: any = pcall(shell.compositor.toggle_night_light)
			if not ok then
				shell.log.warn("toggle_night_light failed: " .. tostring(res))
			end
			if ok and type(res) == "table" and type(res.enabled) == "boolean" then
				apply_night_light(state, res)
				if type(res.active) ~= "boolean" then
					nl.active = res.enabled
				end
			else
				state.night_light_enabled = next_enabled
				nl.enabled = next_enabled
				if next_enabled and (nl.mode == "off" or nl.mode == "") then
					nl.mode = "manual"
				elseif not next_enabled and nl.mode == "manual" then
					nl.mode = "off"
				end
				nl.active = next_enabled and (nl.mode == "manual" or nl.active)
				if nl.active then
					nl.effective_kelvin = target_k
				elseif not next_enabled then
					nl.effective_kelvin = DEFAULT_DAY_KELVIN
				end
			end
		else
			local patch: NightLightPatch = {
				enabled = next_enabled,
				temperature_k = target_k,
			}
			if next_enabled and (nl.mode == "off" or nl.mode == "") then
				patch.mode = "manual"
				nl.mode = "manual"
			end
			state.night_light_enabled = next_enabled
			nl.enabled = next_enabled
			nl.active = next_enabled and (nl.mode == "manual" or nl.active)
			if nl.active then
				nl.effective_kelvin = target_k
			elseif not next_enabled then
				nl.effective_kelvin = DEFAULT_DAY_KELVIN
			end
			local ok, err = pcall(shell.compositor.set_night_light, patch, nil)
			if not ok then
				shell.log.warn("set_night_light failed: " .. tostring(err))
			end
		end
		return nil
	end

	if action_id == "night_light_temp_change" or action_id == "night_light_temp_commit" then
		local val: number? = if type(payload) == "table" and type(payload.value) == "number"
			then payload.value
			elseif type(payload) == "number" then payload
			else nil
		if val ~= nil then
			local temp = clamp_kelvin_step(val)
			local nl = state.night_light
			state.night_light_temp_k = temp
			nl.target_night_kelvin = temp
			if nl.active then
				nl.effective_kelvin = temp
			end
			if action_id == "night_light_temp_commit" or state.night_light_enabled then
				local patch: NightLightPatch = {
					enabled = state.night_light_enabled,
					temperature_k = temp,
				}
				local ok, err = pcall(shell.compositor.set_night_light, patch, nil)
				if not ok then
					shell.log.warn("set_night_light failed: " .. tostring(err))
				end
			end
		end
		return nil
	end

	if action_id == "set_night_light_preset" then
		local raw_k: number? = if type(payload) == "table" and type(payload.temperature_k) == "number"
			then payload.temperature_k
			elseif type(payload) == "table" and type(payload.kelvin) == "number" then payload.kelvin
			elseif type(payload) == "table" and type(payload.value) == "number" then payload.value
			elseif type(payload) == "number" then payload
			else nil
		if raw_k ~= nil then
			local temp = clamp_kelvin_step(raw_k)
			local nl = state.night_light
			state.night_light_enabled = true
			state.night_light_temp_k = temp
			nl.enabled = true
			nl.active = true
			if nl.mode == "off" or nl.mode == "" then
				nl.mode = "manual"
			end
			nl.target_night_kelvin = temp
			nl.effective_kelvin = temp
			local patch: NightLightPatch = {
				enabled = true,
				temperature_k = temp,
			}
			local ok, err = pcall(shell.compositor.set_night_light, patch, nil)
			if not ok then
				shell.log.warn("set_night_light failed: " .. tostring(err))
			end
		end
		return nil
	end

	if action_id == "text_size_change" or action_id == "text_size_commit" then
		local idx = if type(payload) == "table" and type(payload.value) == "number"
			then math.clamp(math.floor(payload.value + 0.5), 1, #Panel.TEXT_SIZE_STOPS)
			elseif type(payload) == "number" then math.clamp(math.floor(payload + 0.5), 1, #Panel.TEXT_SIZE_STOPS)
			else nil
		if idx ~= nil then
			local px = Panel.TEXT_SIZE_STOPS[idx]
			state.text_size_px = px
			if action_id == "text_size_commit" then
				pcall(shell.theme.set_text_size, { size = px })
			end
		end
		return nil
	end

	if action_id == "set_monitor_enabled" then
		local mon = selected_monitor(state)
		if mon == nil then
			return nil
		end
		local next_enabled = if type(payload) == "table" and type(payload.checked) == "boolean"
			then payload.checked
			elseif type(payload) == "boolean" then payload
			else not (mon.enabled ~= false)
		if not next_enabled then
			local enabled_independent = 0
			for _, m in ipairs(state.monitors) do
				if m.enabled ~= false and (m.mirror_of == nil or m.mirror_of == "") then
					enabled_independent += 1
				end
			end
			if mon.enabled ~= false and (mon.mirror_of == nil or mon.mirror_of == "") and enabled_independent <= 1 then
				return nil
			end
		end
		mon.enabled = next_enabled
		apply_monitor_update(state, {
			name = mon.name,
			enabled = next_enabled,
		})
		return nil
	end

	if action_id == "set_mirror_mode" then
		local mode = if type(payload) == "table" and type(payload.value) == "string"
			then payload.value
			elseif type(payload) == "string" then payload
			else "extend"
		local mirror = (mode == "mirror")
		state.mirror = mirror
		if #state.monitors >= 2 then
			local primary: MonitorInfo? = nil
			for _, m in ipairs(state.monitors) do
				if m.enabled ~= false and (m.mirror_of == nil or m.mirror_of == "") then
					primary = m
					break
				end
			end
			if primary == nil then
				primary = state.monitors[1]
			end
			if primary ~= nil then
				for _, m in ipairs(state.monitors) do
					if m.name ~= primary.name and m.enabled ~= false then
						local target = if mirror then primary.name else ""
						m.mirror_of = if mirror then primary.name else nil
						local patch: MonitorSetPatch = {
							name = m.name,
							mirror_of = target,
						}
						pcall(shell.compositor.set_monitor, patch)
					end
				end
			end
			local ok_out, outputs = pcall(shell.compositor.outputs)
			if ok_out and type(outputs) == "table" then
				apply_outputs(state, outputs)
			end
		end
		return nil
	end

	if action_id == "layout_drag" and type(payload) == "table" then
		local phase = if type(payload.phase) == "string" then payload.phase else "move"
		local session = state.drag_session
		if phase == "down" or phase == "start" then
			local started = LayoutMap.begin_drag(
				state.monitors,
				state.canvas_width,
				state.canvas_height,
				payload.x,
				payload.y
			)
			state.drag_session = started
			if started ~= nil then
				state.selected_index = started.monitor_index
				sync_selected_brightness(state)
			end
		elseif session == nil then
			return nil
		elseif payload.cancelled == true or phase == "cancel" then
			LayoutMap.cancel_drag(state.monitors, session)
			state.drag_session = nil
		else
			local dx = if type(payload.dx) == "number" then payload.dx else 0
			local dy = if type(payload.dy) == "number" then payload.dy else 0
			local finalize = phase == "up" or phase == "end"
			local applied = LayoutMap.apply_drag_session(state.monitors, session, dx, dy, finalize)
			if finalize then
				state.drag_session = nil
				if applied then
					apply_layout_positions(state)
				end
			end
		end
		return nil
	end

	if (action_id == "panel_key" or action_id == "key") and type(payload) == "table" then
		local key = if type(payload.key) == "string" then string.lower(payload.key) else ""
		local ctrl = payload.ctrl == true
		if key == "escape" then
			if state.rotate_menu_open then
				state.rotate_menu_open = false
				return true
			else
				reset_panel_transient_state(state)
				pcall(shell.ui.close_panel, EXT_ID)
				return true
			end
		elseif key == "r" then
			if not state.details_expanded then
				state.details_expanded = true
				state.rotate_menu_open = true
			else
				state.rotate_menu_open = not state.rotate_menu_open
			end
			return true
		elseif ctrl and (key == "h" or key == "left") then
			if LayoutMap.snap_direction(state.monitors, state.selected_index, "left") then
				apply_layout_positions(state)
			end
			return true
		elseif ctrl and (key == "l" or key == "right") then
			if LayoutMap.snap_direction(state.monitors, state.selected_index, "right") then
				apply_layout_positions(state)
			end
			return true
		elseif ctrl and (key == "k" or key == "up") then
			if LayoutMap.snap_direction(state.monitors, state.selected_index, "up") then
				apply_layout_positions(state)
			end
			return true
		elseif ctrl and (key == "j" or key == "down") then
			if LayoutMap.snap_direction(state.monitors, state.selected_index, "down") then
				apply_layout_positions(state)
			end
			return true
		end
	end
	return nil
end

return M
