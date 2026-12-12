--!strict
-- kylver.monitor
-- Display resolution, refresh rate, fractional scale, per-monitor brightness (sysfs + DDC/CI),
-- native Night Light, text size, rotation, head enable/mirror, and arrangement panel.

local LayoutMap = require("layout_map")
local Panel = require("panel")

type MonitorInfo = LayoutMap.MonitorInfo
type MonitorMode = LayoutMap.MonitorMode
type MonitorState = Panel.MonitorState
type ConnectorBrightness = Panel.ConnectorBrightness
type NightLightState = Panel.NightLightState

local EXT_ID = "kylver.monitor"
local DEFAULT_WARM_KELVIN = 4000
local DEFAULT_DAY_KELVIN = 6500

local M = {}

local function format_rate_str(rate: number): string
	local rounded = math.floor(rate * 100 + 0.5) / 100
	local s = string.format("%.2f", rounded)
	s = string.gsub(s, "0+$", "")
	s = string.gsub(s, "%.$", "")
	return s
end

local function extract_backend_kind(raw: any): string?
	if type(raw) ~= "table" then
		return nil
	end
	if type(raw.backend) == "table" and type(raw.backend.kind) == "string" and raw.backend.kind ~= "" then
		return raw.backend.kind
	end
	if type(raw.device) == "string" and raw.device ~= "" then
		return "sysfs"
	end
	return nil
end

local function parse_connector_brightness(raw: any): ConnectorBrightness?
	if type(raw) ~= "table" then
		return nil
	end
	local available = raw.available == true
	local pct = if type(raw.percent) == "number"
		then math.clamp(math.floor(raw.percent + 0.5), 1, 100)
		else 100
	return {
		available = available,
		percent = pct,
		backend_kind = extract_backend_kind(raw),
	}
end

local function normalize_modes(raw_modes: any): { MonitorMode }
	local out: { MonitorMode } = {}
	if type(raw_modes) ~= "table" then
		return out
	end
	for _, m in ipairs(raw_modes) do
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
	raw_outputs: any,
	brightness_by_connector: { [string]: ConnectorBrightness },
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
			local conn_bright = brightness_by_connector[o.name]
			local mon_bright_avail = if conn_bright ~= nil then conn_bright.available else fallback_available
			local mon_bright_pct = if conn_bright ~= nil then conn_bright.percent else fallback_pct
			local mon_bright_backend = if conn_bright ~= nil then conn_bright.backend_kind else nil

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

local function sync_selected_brightness(state: MonitorState)
	local mon = selected_monitor(state)
	if mon ~= nil then
		local entry = state.brightness_by_connector[mon.name]
		if entry ~= nil then
			mon.brightness_available = entry.available
			mon.brightness = entry.percent
			mon.brightness_backend = entry.backend_kind
		end
		state.brightness_available = (mon.brightness_available == true)
		state.brightness_percent = math.clamp(math.floor((mon.brightness or 100) + 0.5), 1, 100)
	end
end

local function refresh_connector_brightness(state: MonitorState, connector: string)
	local ok, status = pcall(shell.compositor.brightness_get, connector)
	if ok then
		local parsed = parse_connector_brightness(status)
		if parsed ~= nil then
			state.brightness_by_connector[connector] = parsed
			for _, mon in ipairs(state.monitors) do
				if mon.name == connector then
					mon.brightness_available = parsed.available
					mon.brightness = parsed.percent
					mon.brightness_backend = parsed.backend_kind
				end
			end
			return
		end
	end
	state.brightness_by_connector[connector] = {
		available = false,
		percent = 100,
		backend_kind = nil,
	}
end

local function refresh_brightness(state: MonitorState)
	if #state.monitors > 0 then
		for _, mon in ipairs(state.monitors) do
			refresh_connector_brightness(state, mon.name)
		end
		sync_selected_brightness(state)
		return
	end
	local ok, status = pcall(shell.compositor.brightness_get)
	if ok then
		local parsed = parse_connector_brightness(status)
		if parsed ~= nil then
			state.brightness_available = parsed.available
			state.brightness_percent = parsed.percent
			if type(status) == "table" and type(status.connector) == "string" and status.connector ~= "" then
				state.brightness_by_connector[status.connector] = parsed
			end
			return
		end
	end
	state.brightness_available = false
end

local function apply_night_light(state: MonitorState, raw: any)
	if type(raw) ~= "table" then
		return
	end
	local nl = state.night_light
	if type(raw.enabled) == "boolean" then
		nl.enabled = raw.enabled
	end
	if type(raw.active) == "boolean" then
		nl.active = raw.active
	end
	if type(raw.mode) == "string" and raw.mode ~= "" then
		nl.mode = raw.mode
	end
	if type(raw.effective_kelvin) == "number" and raw.effective_kelvin > 0 then
		nl.effective_kelvin = math.clamp(math.floor(raw.effective_kelvin + 0.5), 1700, 6500)
	end
	if type(raw.target_night_kelvin) == "number" and raw.target_night_kelvin > 0 then
		nl.target_night_kelvin = math.clamp(math.floor(raw.target_night_kelvin + 0.5), 1700, 6500)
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
end

local function refresh_night_light(state: MonitorState)
	local ok, nl = pcall(shell.compositor.night_light_get)
	if ok and type(nl) == "table" then
		apply_night_light(state, nl)
	end
end

local function refresh_text_size(state: MonitorState)
	local ok, px = pcall(shell.theme.text_size)
	if ok and type(px) == "number" and px > 0 then
		state.text_size_px = math.clamp(math.floor(px + 0.5), 8, 28)
	end
end

local function apply_outputs(state: MonitorState, raw_outputs: any)
	local prev_name = if state.monitors[state.selected_index] then state.monitors[state.selected_index].name else nil
	local monitors = normalize_outputs(
		raw_outputs,
		state.brightness_by_connector,
		state.brightness_available,
		state.brightness_percent
	)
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

local function apply_compositor_snapshot(state: MonitorState, snap: any)
	if type(snap) ~= "table" then
		return
	end
	if type(snap.brightness_by_connector) == "table" then
		for conn, raw_info in pairs(snap.brightness_by_connector) do
			if type(conn) == "string" and conn ~= "" then
				local parsed = parse_connector_brightness(raw_info)
				if parsed ~= nil then
					state.brightness_by_connector[conn] = parsed
				end
			end
		end
	end
	if type(snap.night_light) == "table" then
		apply_night_light(state, snap.night_light)
	end
	if type(snap.outputs) == "table" then
		apply_outputs(state, snap.outputs)
	else
		-- Reactive brightness-only snapshot events update connector entries on existing monitors.
		for _, mon in ipairs(state.monitors) do
			local entry = state.brightness_by_connector[mon.name]
			if entry ~= nil then
				mon.brightness_available = entry.available
				mon.brightness = entry.percent
				mon.brightness_backend = entry.backend_kind
			end
		end
		sync_selected_brightness(state)
	end
end

local function apply_monitor_update(state: MonitorState, patch: { [string]: any })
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
			pcall(shell.compositor.set_monitor, {
				name = mon.name,
				x = math.floor(mon.x or 0),
				y = math.floor(mon.y or 0),
			})
		end
	end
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
		brightness_by_connector = {},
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
		rotate_menu_open = false,
		panel_open = false,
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

	shell.theme.on_change(function(_payload: any)
		refresh_text_size(state)
	end)

	shell.ipc.register("toggle", function()
		shell.ui.toggle_panel(EXT_ID)
		return { ok = true }
	end)

	return state
end

function M.on_config_change(state: MonitorState, cfg: any)
	if type(cfg) == "table" then
		state.config = cfg
	end
end

function M.on_event(state: MonitorState, topic: string, payload: any)
	if topic == "compositor.changed" or string.sub(topic, 1, 11) == "compositor." then
		apply_compositor_snapshot(state, payload)
	elseif topic == "theme.changed" then
		refresh_text_size(state)
	end
end

function M.render_bar(state: MonitorState, ctx: any): any
	local mon = selected_monitor(state)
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
	if mon ~= nil and mon.brightness_available == true then
		tooltip = tooltip .. string.format(" · %d%%", math.clamp(math.floor((mon.brightness or 100) + 0.5), 1, 100))
	elseif state.brightness_available then
		tooltip = tooltip .. string.format(" · %d%%", state.brightness_percent)
	end
	if state.night_light.active then
		tooltip = tooltip .. string.format(" · Night Light %dK", state.night_light.effective_kelvin)
	end

	return ui.bar_icon_button({
		key = "kylver_monitor_bar_btn",
		glyph = glyph,
		slot = "icon",
		active = if ctx and ctx.panel_open then true else false,
		tooltip = tooltip,
		on_press = "toggle_panel",
		on_wheel = "bar_wheel",
	})
end

function M.render_panel(state: MonitorState, panel_ctx: any): any
	state.panel_open = true
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: MonitorState, action_id: string, payload: any)
	if action_id == "toggle_panel" then
		local ok, outputs = pcall(shell.compositor.outputs)
		if ok then
			apply_outputs(state, outputs)
		end
		refresh_brightness(state)
		refresh_night_light(state)
		refresh_text_size(state)
		shell.ui.toggle_panel(EXT_ID)
		return
	end

	if action_id == "bar_wheel" then
		local mon = selected_monitor(state)
		local avail = if mon ~= nil then (mon.brightness_available == true) else state.brightness_available
		if not avail then
			return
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
		local delta = steps * step
		if delta ~= 0 then
			local req: { [string]: any } = { delta = delta }
			if mon ~= nil then
				req.connector = mon.name
			end
			local ok, status = pcall(shell.compositor.brightness_adjust, req)
			if ok and type(status) == "table" and type(status.percent) == "number" then
				local pct = math.clamp(math.floor(status.percent + 0.5), 1, 100)
				state.brightness_percent = pct
				if mon ~= nil then
					mon.brightness = pct
					local prev = state.brightness_by_connector[mon.name]
					state.brightness_by_connector[mon.name] = {
						available = true,
						percent = pct,
						backend_kind = extract_backend_kind(status) or (if prev then prev.backend_kind else nil),
					}
				end
			end
		end
		return
	end

	if action_id == "select_monitor" and type(payload) == "table" and type(payload.index) == "number" then
		state.selected_index = math.clamp(math.floor(payload.index), 1, math.max(1, #state.monitors))
		state.rotate_menu_open = false
		local mon = selected_monitor(state)
		if mon ~= nil then
			refresh_connector_brightness(state, mon.name)
			sync_selected_brightness(state)
		end
		return
	end

	if action_id == "toggle_rotate_menu" then
		state.rotate_menu_open = not state.rotate_menu_open
		return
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
		return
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
		return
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
		return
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
		return
	end

	if action_id == "brightness_change" or action_id == "brightness_commit" then
		local val = if type(payload) == "table" and type(payload.value) == "number"
			then payload.value
			elseif type(payload) == "number" then payload
			else nil
		if val ~= nil then
			local pct = math.clamp(math.floor(val + 0.5), 1, 100)
			local mon = selected_monitor(state)
			state.brightness_percent = pct
			if mon ~= nil then
				mon.brightness = pct
				local prev = state.brightness_by_connector[mon.name]
				state.brightness_by_connector[mon.name] = {
					available = if prev ~= nil then prev.available else (mon.brightness_available == true),
					percent = pct,
					backend_kind = if prev ~= nil then prev.backend_kind else mon.brightness_backend,
				}
				if action_id == "brightness_commit" or mon.brightness_available == true then
					pcall(shell.compositor.brightness_set, pct, mon.name)
				end
			elseif action_id == "brightness_commit" or state.brightness_available then
				pcall(shell.compositor.brightness_set, pct)
			end
		end
		return
	end

	if action_id == "night_light_toggle" then
		local nl = state.night_light
		local next_enabled = if type(payload) == "table" and type(payload.checked) == "boolean"
			then payload.checked
			elseif type(payload) == "boolean" then payload
			else not nl.enabled
		local target_k = math.clamp(math.floor((nl.target_night_kelvin or DEFAULT_WARM_KELVIN) + 0.5), 1700, 6500)
		local patch: { [string]: any } = {
			enabled = next_enabled,
			temperature_k = target_k,
		}
		if next_enabled and (nl.mode == "off" or nl.mode == "") then
			patch.mode = "manual"
			nl.mode = "manual"
		end
		nl.enabled = next_enabled
		nl.active = next_enabled and (nl.mode == "manual" or nl.active)
		if nl.active then
			nl.effective_kelvin = target_k
		elseif not next_enabled then
			nl.effective_kelvin = DEFAULT_DAY_KELVIN
		end
		local ok, err = pcall(shell.compositor.night_light_set, patch)
		if not ok then
			shell.log.warn("night_light_set failed: " .. tostring(err))
		end
		return
	end

	if action_id == "night_light_temp_change" or action_id == "night_light_temp_commit" then
		local val = if type(payload) == "table" and type(payload.value) == "number"
			then payload.value
			elseif type(payload) == "number" then payload
			else nil
		if val ~= nil then
			local temp = math.clamp(math.floor((val + 50) / 100) * 100, 1700, 6500)
			local nl = state.night_light
			nl.target_night_kelvin = temp
			if nl.active then
				nl.effective_kelvin = temp
			end
			if action_id == "night_light_temp_commit" or nl.enabled then
				local ok, err = pcall(shell.compositor.night_light_set, {
					enabled = nl.enabled,
					temperature_k = temp,
				})
				if not ok then
					shell.log.warn("night_light_set failed: " .. tostring(err))
				end
			end
		end
		return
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
		return
	end

	if action_id == "set_monitor_enabled" then
		local mon = selected_monitor(state)
		if mon == nil then
			return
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
				return
			end
		end
		mon.enabled = next_enabled
		apply_monitor_update(state, {
			name = mon.name,
			enabled = next_enabled,
		})
		return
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
						pcall(shell.compositor.set_monitor, {
							name = m.name,
							mirror_of = target,
						})
					end
				end
			end
			local ok_out, outputs = pcall(shell.compositor.outputs)
			if ok_out and type(outputs) == "table" then
				apply_outputs(state, outputs)
			end
		end
		return
	end

	if action_id == "layout_press" and type(payload) == "table" then
		if type(payload.x) == "number" and type(payload.y) == "number" then
			local hit = LayoutMap.hit_test(state.monitors, state.canvas_width, state.canvas_height, payload.x, payload.y)
			if hit ~= nil then
				state.selected_index = hit
				local mon = selected_monitor(state)
				if mon ~= nil then
					refresh_connector_brightness(state, mon.name)
					sync_selected_brightness(state)
				end
			end
		end
		return
	end

	if action_id == "layout_drag" and type(payload) == "table" then
		local phase = if type(payload.phase) == "string" then payload.phase else "move"
		if phase == "start" then
			local session, next_idx = LayoutMap.begin_drag(
				state.monitors,
				state.selected_index,
				state.canvas_width,
				state.canvas_height,
				payload.x,
				payload.y
			)
			state.drag_session = session
			state.selected_index = next_idx
		elseif phase == "cancel" then
			LayoutMap.cancel_drag(state.monitors, state.drag_session)
			state.drag_session = nil
		else
			local dx = if type(payload.dx) == "number" then payload.dx else 0
			local dy = if type(payload.dy) == "number" then payload.dy else 0
			local finalize = (phase == "end")
			LayoutMap.apply_drag_session(
				state.monitors,
				state.drag_session,
				state.selected_index,
				state.canvas_width,
				state.canvas_height,
				dx,
				dy,
				finalize
			)
			if finalize then
				state.drag_session = nil
				apply_layout_positions(state)
			end
		end
		return
	end

	if action_id == "panel_key" and type(payload) == "table" then
		local key = if type(payload.key) == "string" then string.lower(payload.key) else ""
		local ctrl = payload.ctrl == true
		if key == "escape" then
			if state.rotate_menu_open then
				state.rotate_menu_open = false
			else
				shell.ui.close_panel(EXT_ID)
			end
		elseif key == "r" then
			state.rotate_menu_open = not state.rotate_menu_open
		elseif ctrl and (key == "h" or key == "left") then
			if LayoutMap.snap_direction(state.monitors, state.selected_index, "left") then
				apply_layout_positions(state)
			end
		elseif ctrl and (key == "l" or key == "right") then
			if LayoutMap.snap_direction(state.monitors, state.selected_index, "right") then
				apply_layout_positions(state)
			end
		elseif ctrl and (key == "k" or key == "up") then
			if LayoutMap.snap_direction(state.monitors, state.selected_index, "up") then
				apply_layout_positions(state)
			end
		elseif ctrl and (key == "j" or key == "down") then
			if LayoutMap.snap_direction(state.monitors, state.selected_index, "down") then
				apply_layout_positions(state)
			end
		end
	end
end

return M
