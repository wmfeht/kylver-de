--!strict
-- SPDX-License-Identifier: MIT

-- kylver.indicators/night_light.luau
-- Revealable Night Light indicator wired to native `shell.compositor` C03 Night Light API & `nightlight` IPC.

export type RenderCtx = {
	vertical: boolean,
	reduce_motion: boolean,
}

export type SubState = {
	available: boolean,
	enabled: boolean,
	active: boolean,
	mode: string,
	effective_kelvin: number,
	target_night_kelvin: number,
}

local MIN_KELVIN = 1700
local MAX_KELVIN = 6500
local DEFAULT_WARM_KELVIN = 4000
local DEFAULT_DAY_KELVIN = 6500

local M = {
	id = "night_light",
	glyph = "󰔎",
	urgent = false,
	reveal_when_inactive = true,
	clickable = true,
}

local function clamp_kelvin(raw: number): number
	return math.clamp(math.floor(raw + 0.5), MIN_KELVIN, MAX_KELVIN)
end

local function parse_kelvin_arg(raw: any): number?
	if type(raw) == "number" and raw > 0 then
		return clamp_kelvin(raw)
	end
	if type(raw) == "string" then
		local num = tonumber(raw)
		if num ~= nil and num > 0 then
			return clamp_kelvin(num)
		end
	end
	return nil
end

local function display_kelvin(sub: SubState): number
	if sub.active then
		if sub.effective_kelvin > 0 then
			return clamp_kelvin(sub.effective_kelvin)
		end
		return clamp_kelvin(sub.target_night_kelvin)
	end
	if sub.effective_kelvin > 0 then
		return clamp_kelvin(sub.effective_kelvin)
	end
	return DEFAULT_DAY_KELVIN
end

local function apply_night_light_table(sub: SubState, raw: any): boolean
	if type(raw) ~= "table" then
		return false
	end

	local prev_avail = sub.available
	local prev_enabled = sub.enabled
	local prev_active = sub.active
	local prev_mode = sub.mode
	local prev_eff = sub.effective_kelvin
	local prev_target = sub.target_night_kelvin

	if type(raw.available) == "boolean" then
		sub.available = raw.available
	else
		sub.available = true
	end

	if type(raw.enabled) == "boolean" then
		sub.enabled = raw.enabled
	end
	if type(raw.active) == "boolean" then
		sub.active = raw.active
	elseif type(raw.enabled) == "boolean" then
		sub.active = raw.enabled
	end

	if type(raw.mode) == "string" and raw.mode ~= "" then
		sub.mode = raw.mode
	elseif sub.active and (sub.mode == "" or sub.mode == "off") then
		sub.mode = "manual"
	elseif not sub.enabled then
		sub.mode = "off"
	end

	local raw_target: number? = if type(raw.target_night_kelvin) == "number" and raw.target_night_kelvin > 0
		then raw.target_night_kelvin
		elseif type(raw.temperature_k) == "number" and raw.temperature_k > 0 then raw.temperature_k
		elseif type(raw.temperature) == "number" and raw.temperature > 0 then raw.temperature
		elseif type(raw.kelvin) == "number" and raw.kelvin > 0 then raw.kelvin
		else nil

	if raw_target ~= nil then
		sub.target_night_kelvin = clamp_kelvin(raw_target)
	end

	if type(raw.effective_kelvin) == "number" and raw.effective_kelvin > 0 then
		sub.effective_kelvin = clamp_kelvin(raw.effective_kelvin)
	elseif sub.active then
		sub.effective_kelvin = sub.target_night_kelvin
	elseif not sub.enabled then
		sub.effective_kelvin = DEFAULT_DAY_KELVIN
	end

	return sub.available ~= prev_avail
		or sub.enabled ~= prev_enabled
		or sub.active ~= prev_active
		or sub.mode ~= prev_mode
		or sub.effective_kelvin ~= prev_eff
		or sub.target_night_kelvin ~= prev_target
end

local function apply_monitor_snapshot(sub: SubState, raw: any): boolean
	if type(raw) ~= "table" then
		return false
	end
	if type(raw.night_light) == "table" then
		return apply_night_light_table(sub, raw.night_light)
	end

	local prev_avail = sub.available
	local prev_enabled = sub.enabled
	local prev_active = sub.active
	local prev_mode = sub.mode
	local prev_eff = sub.effective_kelvin
	local prev_target = sub.target_night_kelvin

	if type(raw.night_light_available) == "boolean" then
		sub.available = raw.night_light_available
	end

	if type(raw.night_light_enabled) == "boolean" then
		-- Avoid falsely marking Night Light available when MonitorSnapshot merely carries
		-- default `night_light_enabled = false`.
		if raw.night_light_available == nil and raw.night_light_enabled == true then
			sub.available = true
		end
		local enabled = raw.night_light_enabled
		sub.enabled = enabled
		sub.active = enabled
		if enabled and (sub.mode == "off" or sub.mode == "") then
			sub.mode = "manual"
		elseif not enabled and sub.mode == "manual" then
			sub.mode = "off"
		end
		if not enabled then
			sub.effective_kelvin = DEFAULT_DAY_KELVIN
		end
	end

	if type(raw.night_light_kelvin) == "number" and raw.night_light_kelvin > 0 then
		local k = clamp_kelvin(raw.night_light_kelvin)
		sub.target_night_kelvin = k
		if sub.active then
			sub.effective_kelvin = k
		end
	end

	return sub.available ~= prev_avail
		or sub.enabled ~= prev_enabled
		or sub.active ~= prev_active
		or sub.mode ~= prev_mode
		or sub.effective_kelvin ~= prev_eff
		or sub.target_night_kelvin ~= prev_target
end

function M.init(): SubState
	local sub: SubState = {
		available = false,
		enabled = false,
		active = false,
		mode = "off",
		effective_kelvin = DEFAULT_DAY_KELVIN,
		target_night_kelvin = DEFAULT_WARM_KELVIN,
	}
	pcall(shell.compositor.on_change, nil)
	pcall(shell.on, "monitor.changed", nil)
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local ok, res: any = pcall(shell.compositor.night_light_status)
	if ok and type(res) == "table" then
		apply_night_light_table(sub, res)
	elseif not ok then
		sub.available = false
	end
end

function M.is_available(sub: SubState): boolean
	return sub.available
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number, _render_ctx: RenderCtx): ViewNode
	local tooltip = if sub.active
		then string.format("Night Light (%dK)", display_kelvin(sub))
		else "Night Light: Off"
	local payload: JsonObject = { id = M.id }
	return ui.bar_icon_button({
		key = "indicator.night_light",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		opacity = opacity,
		tooltip = tooltip,
		on_press = ui.action("indicator_click", payload),
	})
end

function M.on_click(sub: SubState)
	local ok, res: any = pcall(shell.compositor.toggle_night_light)
	if ok and type(res) == "table" and (type(res.enabled) == "boolean" or type(res.active) == "boolean") then
		apply_night_light_table(sub, res)
	elseif ok then
		M.refresh(sub)
	end
end

function M.on_event(sub: SubState, topic: string, payload: any): boolean
	if topic == "compositor.changed" then
		if type(payload) ~= "table" then
			return false
		end
		local changed = false
		if type(payload.monitor) == "table" then
			if apply_monitor_snapshot(sub, payload.monitor) then
				changed = true
			end
		end
		if type(payload.night_light) == "table" then
			if apply_night_light_table(sub, payload.night_light) then
				changed = true
			end
		end
		return changed
	elseif topic == "monitor.changed" then
		return apply_monitor_snapshot(sub, payload)
	end
	return false
end

function M.on_ipc(sub: SubState, action: string, args: { JsonValue }): JsonValue
	if action == "toggle" then
		M.on_click(sub)
	elseif action == "on" or action == "enable" then
		local kelvin = parse_kelvin_arg(args[1])
		local ok: boolean
		local res: any
		if kelvin ~= nil then
			local patch: NightLightPatch = {
				enabled = true,
				temperature_k = kelvin,
			}
			ok, res = pcall(shell.compositor.set_night_light, patch, nil)
		else
			ok, res = pcall(shell.compositor.set_night_light, true, nil)
		end
		if ok and type(res) == "table" and (type(res.enabled) == "boolean" or type(res.active) == "boolean") then
			apply_night_light_table(sub, res)
		elseif ok then
			sub.available = true
			sub.enabled = true
			sub.active = true
			if kelvin ~= nil then
				sub.target_night_kelvin = kelvin
			end
			sub.effective_kelvin = sub.target_night_kelvin
			if sub.mode == "" or sub.mode == "off" then
				sub.mode = "manual"
			end
		end
	elseif action == "off" or action == "disable" then
		local ok, res: any = pcall(shell.compositor.set_night_light, false, nil)
		if ok and type(res) == "table" and (type(res.enabled) == "boolean" or type(res.active) == "boolean") then
			apply_night_light_table(sub, res)
		elseif ok then
			sub.enabled = false
			sub.active = false
			sub.mode = "off"
			sub.effective_kelvin = DEFAULT_DAY_KELVIN
		end
	elseif action == "refresh" then
		M.refresh(sub)
	elseif action ~= "status" then
		local err: JsonObject = {
			ok = false,
			error = "unknown nightlight action: " .. tostring(action),
		}
		return err
	end
	local out: JsonObject = {
		ok = true,
		available = sub.available,
		enabled = sub.enabled,
		active = sub.active,
		mode = sub.mode,
		temperature = display_kelvin(sub),
		effective_kelvin = sub.effective_kelvin,
		target_night_kelvin = sub.target_night_kelvin,
	}
	return out
end

return M
