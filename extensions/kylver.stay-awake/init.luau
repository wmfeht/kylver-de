--!strict
-- SPDX-License-Identifier: MIT

-- The accent marker tracks the manual override; the glyph also shows app holds.
type State = {
	manual: boolean,
	apps: string,
}

type IdleStatus = {
	stay_awake: boolean,
	active_inhibitors: number?,
	app_inhibitors: { { app: string, reason: string } }?,
	wayland_inhibitors: { string }?,
}

local M = {}

-- Unicode White_Space after ASCII controls have been replaced with spaces.
local function is_space(cp: number): boolean
	return cp == 0x20
		or cp == 0x85
		or cp == 0xA0
		or cp == 0x1680
		or (cp >= 0x2000 and cp <= 0x200A)
		or cp == 0x2028
		or cp == 0x2029
		or cp == 0x202F
		or cp == 0x205F
		or cp == 0x3000
end

local function clean(value: unknown): string
	if type(value) ~= "string" then
		return ""
	end
	local single_line = string.gsub(value, "%c", " ")
	local first: number? = nil
	local trailing: number? = nil
	for pos, cp in utf8.codes(single_line) do
		if is_space(cp) then
			trailing = trailing or pos
		else
			first = first or pos
			trailing = nil
		end
	end
	if not first then
		return ""
	end
	return string.sub(single_line, first, if trailing then trailing - 1 else #single_line)
end

local function app_name(value: unknown): string
	local name = clean(value)
	return if name == "" then "Unknown app" else name
end

local function blockers(status: IdleStatus): string
	local labels: { string } = {}
	local named: { [string]: boolean } = {}
	local seen: { [string]: boolean } = {}
	for _, lease in ipairs(status.app_inhibitors or {}) do
		local app = app_name(lease.app)
		local reason = clean(lease.reason)
		local label = if reason == "" then app else app .. " (" .. reason .. ")"
		if not seen[label] then
			table.insert(labels, label)
			seen[label] = true
		end
		named[app] = true
	end
	for _, name in ipairs(status.wayland_inhibitors or {}) do
		local app = app_name(name)
		if not named[app] then
			table.insert(labels, app)
			named[app] = true
		end
	end
	-- Client-mode ScreenSaver counts can include our own manual cookie.
	if #labels == 0 and not status.stay_awake and (status.active_inhibitors or 0) > 0 then
		return "Unknown app"
	end
	return table.concat(labels, ", ")
end

local function update(state: State, status: any): boolean
	if type(status) ~= "table" or type(status.stay_awake) ~= "boolean" then
		return false
	end
	local apps = blockers(status)
	local changed = state.manual ~= status.stay_awake or state.apps ~= apps
	state.manual = status.stay_awake
	state.apps = apps
	return changed
end

local function run(state: State, action: string): JsonObject
	local cmd = string.lower(action)
	local ok, status: any
	if cmd == "toggle" then
		ok, status = pcall(shell.idle.toggle)
	elseif cmd == "on" or cmd == "enable" or cmd == "inhibit" then
		ok, status = pcall(shell.idle.set_inhibited, true)
	elseif cmd == "off" or cmd == "disable" or cmd == "uninhibit" then
		ok, status = pcall(shell.idle.set_inhibited, false)
	elseif cmd == "status" or cmd == "refresh" then
		ok, status = pcall(shell.idle.status)
	else
		return { ok = false, error = "unknown idle action: " .. action }
	end
	if not ok then
		return { ok = false, error = tostring(status) }
	end
	update(state, status)
	local active = state.manual or state.apps ~= ""
	return { ok = true, inhibited = active, active = active }
end

function M.on_ipc(state: State, action: string, _args: { JsonValue }): JsonValue
	return run(state, action)
end

function M.init(): State
	local state: State = { manual = false, apps = "" }
	shell.idle.on_change()
	shell.ipc.register("idle")
	run(state, "status")
	return state
end

function M.on_event(state: State, topic: string, payload: JsonValue): boolean
	return topic == "idle.changed" and update(state, payload)
end

function M.on_action(state: State, action: string)
	if action == "toggle" then
		run(state, "toggle")
	end
end

function M.render_bar(state: State, monitor_ctx: MonitorCtx): ViewNode
	local held = state.apps ~= ""
	local tip = if state.manual then "Stay Awake: On (Manual)" else "Stay Awake: Off (click to enable)"
	if held then
		tip = (if state.manual then tip .. " · " else "") .. "Idle inhibited by " .. state.apps
	end
	local button = {} :: BarIconButtonProps
	button.key = "kylver.stay-awake"
	button.glyph = ""
	button.slot = "status"
	-- Reserve the 2px active line and a 1px gap on both sides to keep the cup centered.
	button.font_size = math.max(1, monitor_ctx.bar_thickness - 6)
	button.active = state.manual
	button.color = if held then "warning" elseif state.manual then "accent" else "muted"
	button.tooltip = tip
	button.on_press = "toggle"
	return ui.bar_icon_button(button)
end

return M
