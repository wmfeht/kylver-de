--!strict
-- kylver.indicators/init.luau
-- Modular transient status pills container hosting Stay Awake, Do Not Disturb,
-- Night Light, Screen Recording, and Caps Lock.

local screen_recording = require("screen_recording")
local caps_lock = require("caps_lock")
local night_light = require("night_light")
local dnd = require("dnd")
local stay_awake = require("stay_awake")

type RenderCtx = {
	vertical: boolean,
	reduce_motion: boolean,
}

type IndicatorModule = {
	id: string,
	glyph: string,
	urgent: boolean,
	reveal_when_inactive: boolean,
	clickable: boolean,
	init: () -> any,
	refresh: (sub: any) -> (),
	is_active: (sub: any) -> boolean,
	is_available: ((sub: any) -> boolean)?,
	render: (sub: any, opacity: number, render_ctx: RenderCtx) -> ViewNode,
	on_click: ((sub: any) -> ())?,
	on_secondary_click: ((sub: any) -> ())?,
	on_event: ((sub: any, topic: string, payload: any) -> boolean)?,
	on_ipc: ((sub: any, action: string, args: { JsonValue }) -> JsonValue)?,
}

type IndicatorsConfig = {
	always_show: boolean,
	hover_reveal: boolean,
	items: { string },
}

type State = {
	config: IndicatorsConfig,
	subs: { [string]: any },
	hovered: boolean,
	revealed: boolean,
	collapse_timer_id: string?,
	collapse_timer_gen: number,
	collapse_timer_active_gen: number?,
}

local COLLAPSE_TOPIC = "indicators.collapse"
local COLLAPSE_DELAY_MS = 120
local INACTIVE_OPACITY = 0.45

local MODULES: { [string]: IndicatorModule } = {
	screen_recording = screen_recording :: any,
	caps_lock = caps_lock :: any,
	night_light = night_light :: any,
	dnd = dnd :: any,
	stay_awake = stay_awake :: any,
}

local DEFAULT_ITEMS: { string } = {
	"screen_recording",
	"caps_lock",
	"night_light",
	"dnd",
	"stay_awake",
}

local ALIAS_MAP: { [string]: string } = {
	screen_recording = "screen_recording",
	screenrecording = "screen_recording",
	recording = "screen_recording",
	caps_lock = "caps_lock",
	capslock = "caps_lock",
	caps = "caps_lock",
	night_light = "night_light",
	nightlight = "night_light",
	dnd = "dnd",
	do_not_disturb = "dnd",
	donotdisturb = "dnd",
	stay_awake = "stay_awake",
	stayawake = "stay_awake",
	idle = "stay_awake",
}

local M = {}

local function normalize_item_id(raw: string): string?
	local key = string.lower(string.gsub(raw, "[%-%s]", "_"))
	local direct = ALIAS_MAP[key]
	if direct ~= nil then
		return direct
	end
	local compact = string.gsub(key, "_", "")
	return ALIAS_MAP[compact]
end

local function normalize_config(raw: any): IndicatorsConfig
	local cfg = if type(raw) == "table" then raw else {}
	local always_show = cfg.always_show == true or cfg.alwaysShow == true
	local hover_reveal = cfg.hover_reveal == true or cfg.hoverReveal == true
	local items: { string } = {}
	local seen: { [string]: boolean } = {}

	if type(cfg.items) == "table" then
		for _, entry in ipairs(cfg.items :: { any }) do
			if type(entry) == "string" then
				local canon = normalize_item_id(entry)
				if canon ~= nil and MODULES[canon] ~= nil and not seen[canon] then
					seen[canon] = true
					table.insert(items, canon)
				end
			end
		end
	end

	if #items == 0 and cfg.items == nil then
		for _, id in ipairs(DEFAULT_ITEMS) do
			table.insert(items, id)
		end
	end

	return {
		always_show = always_show,
		hover_reveal = hover_reveal,
		items = items,
	}
end

local function cancel_collapse_timer(state: State)
	state.collapse_timer_gen += 1
	state.collapse_timer_active_gen = nil
	if state.collapse_timer_id ~= nil then
		pcall(shell.timer.cancel, state.collapse_timer_id)
		state.collapse_timer_id = nil
	end
end

local function schedule_collapse_timer(state: State)
	cancel_collapse_timer(state)
	local gen = state.collapse_timer_gen
	local ok, tid: any = pcall(shell.timer.after_ms, COLLAPSE_DELAY_MS, COLLAPSE_TOPIC)
	if ok and type(tid) == "string" then
		state.collapse_timer_id = tid
		state.collapse_timer_active_gen = gen
	else
		state.revealed = false
	end
end

local function refresh_all(state: State): JsonObject
	local summary: JsonObject = {}
	for _, id in ipairs(DEFAULT_ITEMS) do
		local mod = MODULES[id]
		local sub = state.subs[id]
		if mod ~= nil and sub ~= nil then
			mod.refresh(sub)
			summary[id] = mod.is_active(sub)
		end
	end
	return summary
end

local function status_summary(state: State): JsonObject
	local summary: JsonObject = {}
	for _, id in ipairs(DEFAULT_ITEMS) do
		local mod = MODULES[id]
		local sub = state.subs[id]
		if mod ~= nil and sub ~= nil then
			summary[id] = mod.is_active(sub)
		end
	end
	return summary
end

local function slice_args(args: { JsonValue }, start_idx: number): { JsonValue }
	local out: { JsonValue } = {}
	for i = start_idx, #args do
		table.insert(out, args[i])
	end
	return out
end

local function extract_hovered(payload: any): boolean?
	if type(payload) == "boolean" then
		return payload
	end
	if type(payload) == "table" then
		if type(payload.hovered) == "boolean" then
			return payload.hovered
		end
		if type(payload.active) == "boolean" then
			return payload.active
		end
	end
	return nil
end

local function dispatch_indicators_ipc(state: State, action: string, args: { JsonValue }): JsonValue
	local lower = string.lower(action)
	if lower == "status" or lower == "refresh" then
		local first = args[1]
		if type(first) == "string" then
			local target = normalize_item_id(first)
			if target ~= nil then
				local mod = MODULES[target]
				local sub = state.subs[target]
				if mod ~= nil and sub ~= nil and mod.on_ipc ~= nil then
					return mod.on_ipc(sub, lower, slice_args(args, 2))
				end
			end
		end
		if lower == "refresh" then
			local out: JsonObject = {
				ok = true,
				indicators = refresh_all(state),
			}
			return out
		end
		local items_json: { JsonValue } = {}
		for _, id in ipairs(state.config.items) do
			table.insert(items_json, id)
		end
		local out: JsonObject = {
			ok = true,
			indicators = status_summary(state),
			items = items_json,
			always_show = state.config.always_show,
			hover_reveal = state.config.hover_reveal,
		}
		return out
	end

	-- Ordering A: `toggle|on|off|enable|disable|stop <indicator_id> [extra...]`
	if
		lower == "toggle"
		or lower == "on"
		or lower == "off"
		or lower == "enable"
		or lower == "disable"
		or lower == "stop"
	then
		local first = args[1]
		if type(first) == "string" then
			local target = normalize_item_id(first)
			if target ~= nil then
				local mod = MODULES[target]
				local sub = state.subs[target]
				if mod ~= nil and sub ~= nil and mod.on_ipc ~= nil then
					return mod.on_ipc(sub, lower, slice_args(args, 2))
				end
			end
		end
		local err: JsonObject = {
			ok = false,
			error = "indicators " .. lower .. " requires a valid target indicator id",
		}
		return err
	end

	-- Ordering B: `<indicator_id> [status|refresh|toggle|on|off] [extra...]`
	local target = normalize_item_id(action)
	if target ~= nil then
		local mod = MODULES[target]
		local sub = state.subs[target]
		if mod ~= nil and sub ~= nil and mod.on_ipc ~= nil then
			local first = args[1]
			local sub_action = if type(first) == "string" then string.lower(first) else "status"
			return mod.on_ipc(sub, sub_action, slice_args(args, 2))
		end
	end

	local err: JsonObject = {
		ok = false,
		error = "unknown indicators action: " .. tostring(action),
	}
	return err
end

function M.init(ctx: InitCtx): State
	local cfg = normalize_config(if type(ctx) == "table" then ctx.config else nil)
	local subs: { [string]: any } = {}
	for _, id in ipairs(DEFAULT_ITEMS) do
		local mod = MODULES[id]
		subs[id] = mod.init()
	end

	local state: State = {
		config = cfg,
		subs = subs,
		hovered = false,
		revealed = false,
		collapse_timer_id = nil,
		collapse_timer_gen = 0,
		collapse_timer_active_gen = nil,
	}

	pcall(shell.ipc.register, "kylver.indicators", function(action: string, args: { JsonValue }, st: any): JsonValue
		return dispatch_indicators_ipc(st :: State, action, args)
	end)

	pcall(shell.ipc.register, "idle", function(action: string, args: { JsonValue }, st: any): JsonValue
		local s = st :: State
		local mod = MODULES.stay_awake
		if mod.on_ipc ~= nil then
			return mod.on_ipc(s.subs.stay_awake, string.lower(action), args)
		end
		local err: JsonObject = { ok = false, error = "stay_awake ipc unavailable" }
		return err
	end)

	pcall(shell.ipc.register, "nightlight", function(action: string, args: { JsonValue }, st: any): JsonValue
		local s = st :: State
		local mod = MODULES.night_light
		if mod.on_ipc ~= nil then
			return mod.on_ipc(s.subs.night_light, string.lower(action), args)
		end
		local err: JsonObject = { ok = false, error = "night_light ipc unavailable" }
		return err
	end)

	return state
end

function M.render_bar(state: State, monitor_ctx: MonitorCtx): ViewNode?
	local vertical = type(monitor_ctx) == "table" and monitor_ctx.vertical == true
	local reduce_motion = type(monitor_ctx) == "table" and monitor_ctx.reduce_motion == true
	local render_ctx: RenderCtx = {
		vertical = vertical,
		reduce_motion = reduce_motion,
	}
	local show_inactive = state.config.always_show or (state.config.hover_reveal and state.revealed)

	local active_nodes: { ViewNode } = {}
	local inactive_nodes: { ViewNode } = {}

	for _, id in ipairs(state.config.items) do
		local mod = MODULES[id]
		local sub = state.subs[id]
		if mod ~= nil and sub ~= nil then
			if mod.is_active(sub) then
				table.insert(active_nodes, mod.render(sub, 1.0, render_ctx))
			elseif mod.reveal_when_inactive and show_inactive then
				local available = if mod.is_available ~= nil then mod.is_available(sub) else true
				if available then
					table.insert(inactive_nodes, mod.render(sub, INACTIVE_OPACITY, render_ctx))
				end
			end
		end
	end

	-- Consume 0px on the bar when nothing is active and inactive toggles are hidden.
	if #active_nodes == 0 and #inactive_nodes == 0 then
		return nil
	end

	local blocks: { ViewNode } = {}
	local make_container = if vertical then ui.col else ui.row

	if #active_nodes > 0 then
		table.insert(
			blocks,
			make_container({
				key = "indicators.active_block",
				gap = 0,
				align = "center",
			}, active_nodes)
		)
	end

	if #inactive_nodes > 0 then
		table.insert(
			blocks,
			make_container({
				key = "indicators.inactive_block",
				gap = 0,
				align = "center",
			}, inactive_nodes)
		)
	end

	local hover_action: ActionRef? = if state.config.hover_reveal then "hover_change" else nil
	local root_props: ContainerProps = {
		key = "kylver.indicators.root",
		gap = 0,
		align = "center",
		on_hover_change = hover_action,
	}

	return make_container(root_props, blocks)
end

function M.on_action(state: State, action_id: string, payload: JsonValue)
	if action_id == "hover_change" then
		if not state.config.hover_reveal then
			return
		end
		local hovered = extract_hovered(payload)
		if hovered == nil then
			return
		end
		if hovered then
			state.hovered = true
			state.revealed = true
			cancel_collapse_timer(state)
		else
			state.hovered = false
			if not state.config.always_show and state.revealed then
				schedule_collapse_timer(state)
			else
				state.revealed = false
				cancel_collapse_timer(state)
			end
		end
	elseif action_id == "indicator_click" then
		local tbl: any = payload
		local id: string? = if type(tbl) == "table" and type(tbl.id) == "string" then tbl.id else nil
		if id ~= nil then
			local mod = MODULES[id]
			local sub = state.subs[id]
			if mod ~= nil and sub ~= nil and mod.clickable and mod.on_click ~= nil then
				mod.on_click(sub)
			end
		end
	elseif action_id == "indicator_secondary_click" then
		local tbl: any = payload
		local id: string? = if type(tbl) == "table" and type(tbl.id) == "string" then tbl.id else nil
		if id ~= nil then
			local mod = MODULES[id]
			local sub = state.subs[id]
			if mod ~= nil and sub ~= nil and mod.clickable and mod.on_secondary_click ~= nil then
				mod.on_secondary_click(sub)
			end
		end
	end
end

function M.on_event(state: State, topic: string, payload: JsonValue): boolean
	if topic == COLLAPSE_TOPIC then
		if
			state.collapse_timer_active_gen == nil
			or state.collapse_timer_active_gen ~= state.collapse_timer_gen
		then
			return false
		end
		local tbl: any = payload
		if
			type(tbl) == "table"
			and type(tbl.timer_id) == "string"
			and state.collapse_timer_id ~= nil
			and tbl.timer_id ~= state.collapse_timer_id
		then
			return false
		end
		state.collapse_timer_id = nil
		state.collapse_timer_active_gen = nil
		if not state.hovered then
			local was_revealed = state.revealed
			state.revealed = false
			return was_revealed
		end
		return false
	end

	local changed = false
	for _, id in ipairs(DEFAULT_ITEMS) do
		local mod = MODULES[id]
		local sub = state.subs[id]
		if mod ~= nil and sub ~= nil and mod.on_event ~= nil then
			if mod.on_event(sub, topic, payload) then
				changed = true
			end
		end
	end
	return changed
end

function M.on_config_changed(state: State, new_config: JsonObject)
	state.config = normalize_config(new_config)
	if not state.config.hover_reveal then
		state.hovered = false
		state.revealed = false
		cancel_collapse_timer(state)
	elseif state.config.always_show then
		cancel_collapse_timer(state)
	elseif not state.hovered then
		state.revealed = false
		cancel_collapse_timer(state)
	end
end

function M.destroy(state: State)
	cancel_collapse_timer(state)
	state.hovered = false
	state.revealed = false
end

return M
