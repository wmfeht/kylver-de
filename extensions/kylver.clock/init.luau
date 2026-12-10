--!strict
-- kylver.clock
-- Native Kylver formatted bar clock driven by `shell.clock` snapshots.

type ClockConfig = {
	show_date: boolean,
	show_seconds: boolean,
	format: string,
}

type ClockData = {
	time_short: string,
	time_seconds: string,
	date_short: string,
	date_iso: string,
	unix_seconds: number,
}

type ClockMode = "date_time" | "time_only" | "iso_date_time"

type ClockState = {
	config: ClockConfig,
	mode: ClockMode,
	snapshot: ClockData,
	custom_formatted: string?,
	timer_id: string?,
	timer_step_ms: number,
}

local EXT_ID = "kylver.clock"
local TICK_TOPIC = "clock.tick"

local MODE_RING: { ClockMode } = { "date_time", "time_only", "iso_date_time" }

local M = {}

local function fallback_snapshot(): ClockData
	local ts = os.time()
	local dt = os.date("*t", ts) :: any
	local time_short = string.format("%02d:%02d", dt.hour or 0, dt.min or 0)
	local time_seconds = string.format("%02d:%02d:%02d", dt.hour or 0, dt.min or 0, dt.sec or 0)
	local date_iso = string.format("%04d-%02d-%02d", dt.year or 1970, dt.month or 1, dt.day or 1)
	return {
		time_short = time_short,
		time_seconds = time_seconds,
		date_short = date_iso,
		date_iso = date_iso,
		unix_seconds = ts,
	}
end

local function normalize_config(raw: any): ClockConfig
	local cfg = if type(raw) == "table" then raw else {}
	return {
		show_date = cfg.show_date ~= false,
		show_seconds = cfg.show_seconds == true,
		format = if type(cfg.format) == "string" then cfg.format else "",
	}
end

local function apply_clock_snapshot(state: ClockState, raw: any)
	if type(raw) ~= "table" then
		return
	end
	if type(raw.time_short) == "string" and raw.time_short ~= "" then
		state.snapshot.time_short = raw.time_short
	end
	if type(raw.time_seconds) == "string" and raw.time_seconds ~= "" then
		state.snapshot.time_seconds = raw.time_seconds
	end
	if type(raw.date_short) == "string" and raw.date_short ~= "" then
		state.snapshot.date_short = raw.date_short
	end
	if type(raw.date_iso) == "string" and raw.date_iso ~= "" then
		state.snapshot.date_iso = raw.date_iso
	end
	if type(raw.unix_seconds) == "number" then
		state.snapshot.unix_seconds = math.floor(raw.unix_seconds)
	end
end

local function refresh_clock(state: ClockState)
	local ok_now, snap = pcall(shell.clock.now)
	if ok_now and type(snap) == "table" then
		apply_clock_snapshot(state, snap)
	end

	if state.config.format ~= "" then
		local ok_fmt, formatted = pcall(shell.clock.format, state.config.format)
		if ok_fmt and type(formatted) == "string" and formatted ~= "" then
			state.custom_formatted = formatted
		else
			state.custom_formatted = nil
		end
	else
		state.custom_formatted = nil
	end
end

local function required_step_ms(state: ClockState): number
	if state.config.show_seconds then
		return 1000
	end
	if state.config.format ~= "" and string.find(state.config.format, "%S", 1, true) ~= nil then
		return 1000
	end
	return 60000
end

local function sync_timer(state: ClockState, force: boolean)
	local step_ms = required_step_ms(state)
	if not force and state.timer_id ~= nil and state.timer_step_ms == step_ms then
		return
	end
	if state.timer_id ~= nil then
		pcall(shell.timer.cancel, state.timer_id)
		state.timer_id = nil
	end
	local ok, tid = pcall(shell.timer.wall_clock, step_ms, TICK_TOPIC)
	if ok and type(tid) == "string" and tid ~= "" then
		state.timer_id = tid
		state.timer_step_ms = step_ms
	end
end

local function format_display(state: ClockState, vertical: boolean): string
	if state.custom_formatted ~= nil and state.custom_formatted ~= "" then
		return state.custom_formatted
	end

	local snap = state.snapshot
	local time_str = if state.config.show_seconds then snap.time_seconds else snap.time_short

	if vertical then
		local hh, mm = string.match(time_str, "^(%d%d):(%d%d)")
		if hh ~= nil and mm ~= nil then
			return hh .. "\n" .. mm
		end
		return time_str
	end

	if state.mode == "time_only" then
		return time_str
	elseif state.mode == "iso_date_time" then
		return snap.date_iso .. " " .. time_str
	end

	if snap.date_short ~= "" then
		return snap.date_short .. "  " .. time_str
	end
	return time_str
end

local function cycle_mode(state: ClockState): ClockMode
	local current_idx = 1
	for idx, mode in ipairs(MODE_RING) do
		if mode == state.mode then
			current_idx = idx
			break
		end
	end
	local next_mode = MODE_RING[(current_idx % #MODE_RING) + 1]
	state.mode = next_mode
	state.config.show_date = (next_mode ~= "time_only")
	return next_mode
end

function M.init(ctx: InitCtx): ClockState
	local cfg = normalize_config(ctx.config)
	local state: ClockState = {
		config = cfg,
		mode = if cfg.show_date then "date_time" else "time_only",
		snapshot = fallback_snapshot(),
		custom_formatted = nil,
		timer_id = nil,
		timer_step_ms = 0,
	}

	pcall(shell.clock.on_change)
	pcall(shell.ipc.register, EXT_ID)
	refresh_clock(state)
	sync_timer(state, true)
	return state
end

function M.render_bar(state: ClockState, monitor_ctx: MonitorCtx): ViewNode
	local vertical = monitor_ctx.vertical == true
	local label = format_display(state, vertical)
	local tooltip = string.format("%s · %s (click to cycle format)", state.snapshot.date_iso, state.snapshot.time_seconds)

	return ui.box({
		key = EXT_ID .. ".bar",
		padding = { v = 0, h = 8 },
		align = "center",
		justify = "center",
		tooltip = tooltip,
		on_press = "cycle_mode",
		on_secondary_press = "toggle_seconds",
	}, {
		ui.text(label, {
			key = EXT_ID .. ".text",
			align = "center",
			font_weight = "medium",
		}),
	})
end

function M.on_action(state: ClockState, action_id: string, _payload: JsonValue)
	if action_id == "cycle_mode" then
		cycle_mode(state)
	elseif action_id == "toggle_seconds" then
		state.config.show_seconds = not state.config.show_seconds
		pcall(shell.config.update_self, { show_seconds = state.config.show_seconds })
		sync_timer(state, false)
	elseif action_id == "toggle_date" then
		state.config.show_date = not state.config.show_date
		state.mode = if state.config.show_date then "date_time" else "time_only"
		pcall(shell.config.update_self, { show_date = state.config.show_date })
	end
end

function M.on_event(state: ClockState, topic: string, payload: JsonValue): boolean?
	if topic == "clock.changed" then
		if type(payload) == "table" then
			apply_clock_snapshot(state, payload)
			if state.config.format ~= "" then
				refresh_clock(state)
			end
		else
			refresh_clock(state)
		end
		return true
	elseif topic == TICK_TOPIC or topic == "timer.wall_clock" then
		refresh_clock(state)
		return true
	end
	return false
end

function M.on_config_changed(state: ClockState, new_config: JsonObject)
	state.config = normalize_config(new_config)
	if not state.config.show_date then
		state.mode = "time_only"
	elseif state.mode == "time_only" then
		state.mode = "date_time"
	end
	refresh_clock(state)
	sync_timer(state, false)
end

function M.on_ipc(state: ClockState, action: string, _args: { JsonValue }): JsonValue
	if action == "refresh" then
		refresh_clock(state)
		return {
			ok = true,
			text = format_display(state, false),
		}
	elseif action == "cycle_mode" then
		local next_mode = cycle_mode(state)
		return {
			ok = true,
			mode = next_mode,
			text = format_display(state, false),
		}
	elseif action == "status" then
		return {
			mode = state.mode,
			show_seconds = state.config.show_seconds,
			text = format_display(state, false),
			date_iso = state.snapshot.date_iso,
		}
	end
	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.destroy(state: ClockState)
	if state.timer_id ~= nil then
		pcall(shell.timer.cancel, state.timer_id)
		state.timer_id = nil
	end
end

return M
