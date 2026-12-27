--!strict
-- SPDX-License-Identifier: MIT

local Panel = require("panel")

type ClockMode = Panel.ClockMode
type WeekStartDay = Panel.WeekStartDay
type ClockConfig = Panel.ClockConfig
type ClockData = Panel.ClockData
type CivilDate = Panel.CivilDate
type ClockState = Panel.ClockState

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

local function parse_iso_date(date_iso: string, fallback_unix: number): CivilDate
	local y_str, m_str, d_str = string.match(date_iso, "^(%d%d%d%d)-(%d%d)-(%d%d)$")
	if y_str ~= nil and m_str ~= nil and d_str ~= nil then
		local y = tonumber(y_str)
		local m = tonumber(m_str)
		local d = tonumber(d_str)
		if y ~= nil and m ~= nil and d ~= nil and m >= 1 and m <= 12 then
			local max_d = Panel.days_in_month(y, m)
			if d >= 1 and d <= max_d then
				return { year = y, month = m, day = d }
			end
		end
	end
	local cy, cm, cd = Panel.civil_from_days(math.floor(fallback_unix / 86400))
	return { year = cy, month = cm, day = cd }
end

local function normalize_world_clocks(raw: any): { string }
	local out: { string } = {}
	if type(raw) ~= "table" then
		return out
	end
	for _, entry in ipairs(raw) do
		if type(entry) == "string" then
			local trimmed = string.match(entry, "^%s*(.-)%s*$") or ""
			if trimmed ~= "" then
				table.insert(out, trimmed)
			end
		end
	end
	return out
end

local function normalize_config(raw: any): ClockConfig
	local cfg: { [string]: any } = if type(raw) == "table" then raw :: any else {}
	local raw_week = cfg.week_start_day
	if type(raw_week) ~= "string" then
		raw_week = cfg.weekStartDay
	end
	local week_start_day: WeekStartDay = if raw_week == "sunday" then "sunday" else "monday"
	return {
		show_date = cfg.show_date ~= false,
		show_seconds = cfg.show_seconds == true,
		format = if type(cfg.format) == "string" then cfg.format else "",
		week_start_day = week_start_day,
		show_iso_weeks = cfg.show_iso_weeks ~= false,
		show_year_progress = cfg.show_year_progress ~= false,
		world_clocks = normalize_world_clocks(cfg.world_clocks),
	}
end

local function sync_today_from_snapshot(state: ClockState)
	local prev_year = state.today.year
	local prev_month = state.today.month
	local next_today = parse_iso_date(state.snapshot.date_iso, state.snapshot.unix_seconds)
	state.today = next_today
	if state.view_year == prev_year and state.view_month == prev_month then
		state.view_year = next_today.year
		state.view_month = next_today.month
	end
end

local function apply_clock_snapshot(state: ClockState, raw: any)
	if type(raw) ~= "table" then
		return
	end
	local tbl: { [string]: any } = raw :: any
	if type(tbl.time_short) == "string" and tbl.time_short ~= "" then
		state.snapshot.time_short = tbl.time_short
	end
	if type(tbl.time_seconds) == "string" and tbl.time_seconds ~= "" then
		state.snapshot.time_seconds = tbl.time_seconds
	end
	if type(tbl.date_short) == "string" and tbl.date_short ~= "" then
		state.snapshot.date_short = tbl.date_short
	end
	if type(tbl.date_iso) == "string" and tbl.date_iso ~= "" then
		state.snapshot.date_iso = tbl.date_iso
	end
	if type(tbl.unix_seconds) == "number" then
		state.snapshot.unix_seconds = math.floor(tbl.unix_seconds)
	end
	sync_today_from_snapshot(state)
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
	local ok, tid = pcall(shell.timer.wall_clock, step_ms, TICK_TOPIC, nil)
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
		return snap.date_short .. " " .. time_str
	end
	return time_str
end

local function display_fingerprint(state: ClockState): string
	local snap = state.snapshot
	local base = if state.custom_formatted ~= nil and state.custom_formatted ~= ""
		then state.custom_formatted
		else if state.config.show_seconds
			then snap.date_iso .. "\0" .. snap.date_short .. "\0" .. snap.time_seconds
			else snap.date_iso .. "\0" .. snap.date_short .. "\0" .. snap.time_short
	return base
		.. "\0"
		.. state.mode
		.. "\0"
		.. tostring(state.config.show_seconds)
		.. "\0"
		.. tostring(state.panel_open)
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

local function jump_today(state: ClockState)
	state.view_year = state.today.year
	state.view_month = state.today.month
end

local function step_month(state: ClockState, delta: number)
	local total = (state.view_year * 12 + (state.view_month - 1)) + delta
	state.view_year = math.floor(total / 12)
	state.view_month = (total % 12) + 1
end

local function toggle_week_start(state: ClockState): WeekStartDay
	local next_day: WeekStartDay = if state.config.week_start_day == "monday" then "sunday" else "monday"
	state.config.week_start_day = next_day
	local patch: JsonObject = { week_start_day = next_day }
	pcall(shell.config.update_self, patch)
	return next_day
end

local function open_panel(state: ClockState, monitor: string?)
	pcall(shell.ui.open_panel, EXT_ID, monitor)
	state.panel_open = true
	state.panel_open_by_monitor = {}
	if type(monitor) == "string" and monitor ~= "" then
		state.panel_open_by_monitor[monitor] = true
	end
	refresh_clock(state)
	jump_today(state)
end

local function close_panel(state: ClockState)
	pcall(shell.ui.close_panel, EXT_ID)
	state.panel_open = false
	state.panel_open_by_monitor = {}
end

local function sync_toggle_panel(state: ClockState, monitor: string?)
	local ok_t, res = pcall(shell.ui.toggle_panel, EXT_ID, monitor)
	local next_open = not state.panel_open
	if ok_t and type(res) == "table" then
		local res_tbl: { [string]: any } = res :: any
		if type(res_tbl.visible) == "boolean" then
			next_open = res_tbl.visible
		end
	end
	if next_open then
		state.panel_open = true
		state.panel_open_by_monitor = {}
		if type(monitor) == "string" and monitor ~= "" then
			state.panel_open_by_monitor[monitor] = true
		end
		refresh_clock(state)
		jump_today(state)
	else
		state.panel_open = false
		state.panel_open_by_monitor = {}
	end
end

local function extract_monitor(payload: any): string?
	if type(payload) == "string" and payload ~= "" then
		return payload
	end
	if type(payload) == "table" then
		local tbl: { [string]: any } = payload :: any
		if type(tbl.monitor) == "string" and tbl.monitor ~= "" then
			return tbl.monitor
		end
		if type(tbl.monitor_name) == "string" and tbl.monitor_name ~= "" then
			return tbl.monitor_name
		end
	end
	return nil
end

local function extract_wheel_delta(payload: any): number
	if type(payload) == "number" then
		return payload
	end
	if type(payload) == "table" then
		local tbl: { [string]: any } = payload :: any
		if type(tbl.delta_y) == "number" then
			return tbl.delta_y
		end
		if type(tbl.delta) == "number" then
			return tbl.delta
		end
		if type(tbl.y) == "number" then
			return tbl.y
		end
		if type(tbl.steps) == "number" then
			return tbl.steps
		end
	end
	return 0
end

local function extract_key(payload: any): string?
	if type(payload) == "string" then
		return payload
	end
	if type(payload) == "table" then
		local tbl: { [string]: any } = payload :: any
		if type(tbl.key) == "string" and tbl.key ~= "" then
			return tbl.key
		end
		if type(tbl.text) == "string" and tbl.text ~= "" then
			return tbl.text
		end
	end
	return nil
end

local function handle_panel_key(state: ClockState, key: string): boolean
	if key == "h" or key == "[" or key == "ArrowLeft" or key == "Left" then
		step_month(state, -1)
		return true
	elseif key == "l" or key == "]" or key == "ArrowRight" or key == "Right" then
		step_month(state, 1)
		return true
	elseif key == "k" or key == "{" or key == "ArrowUp" or key == "Up" then
		step_month(state, -12)
		return true
	elseif key == "j" or key == "}" or key == "ArrowDown" or key == "Down" then
		step_month(state, 12)
		return true
	elseif key == "t" or key == "Enter" or key == "Return" then
		jump_today(state)
		return true
	elseif key == "w" then
		toggle_week_start(state)
		return true
	elseif key == "Escape" or key == "Esc" then
		close_panel(state)
		return true
	end
	return false
end

function M.init(ctx: InitCtx): ClockState
	local cfg = normalize_config(ctx.config)
	local snap = fallback_snapshot()
	local today = parse_iso_date(snap.date_iso, snap.unix_seconds)
	local state: ClockState = {
		config = cfg,
		mode = if cfg.show_date then "date_time" else "time_only",
		snapshot = snap,
		today = today,
		view_year = today.year,
		view_month = today.month,
		custom_formatted = nil,
		timer_id = nil,
		timer_step_ms = 0,
		panel_open = false,
		panel_open_by_monitor = {},
		last_rendered_fingerprint = nil,
	}

	pcall(shell.clock.on_change, nil)
	pcall(shell.ipc.register, EXT_ID, nil)
	refresh_clock(state)
	jump_today(state)
	state.last_rendered_fingerprint = display_fingerprint(state)
	sync_timer(state, true)
	return state
end

function M.render_bar(state: ClockState, monitor_ctx: MonitorCtx): ViewNode
	local vertical = monitor_ctx.vertical == true
	local mon: string? = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else nil

	local was_any_open = false
	for _, is_open in pairs(state.panel_open_by_monitor) do
		if is_open then
			was_any_open = true
			break
		end
	end

	local mon_open = monitor_ctx.panel_open == true
	if mon ~= nil then
		state.panel_open_by_monitor[mon] = mon_open
	end

	local any_open = false
	for _, is_open in pairs(state.panel_open_by_monitor) do
		if is_open then
			any_open = true
			break
		end
	end

	if any_open and not state.panel_open then
		state.panel_open = true
		refresh_clock(state)
		jump_today(state)
	elseif was_any_open and not any_open then
		state.panel_open = false
	end

	state.last_rendered_fingerprint = display_fingerprint(state)
	local bar_thickness = if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
		then monitor_ctx.bar_thickness
		else 30
	local text_color: string = if mon_open then "text.accent" else "bar.fg"
	local label = format_display(state, vertical)
	-- A multiline text node centers the block, not the individual lines.
	local lines: { ViewNode } = {}
	for i, line in ipairs(if vertical then string.split(label, "\n") else { label }) do
		table.insert(lines, ui.text(line, {
			key = if i == 1 then EXT_ID .. ".text" else EXT_ID .. ".text-" .. tostring(i),
			align = "center",
			font_weight = if mon_open then "semibold" else "medium",
			color = text_color,
		}))
	end
	local tooltip = string.format(
		"%s · %s (click for calendar · right-click to cycle format)",
		state.snapshot.date_iso,
		state.snapshot.time_seconds
	)
	local toggle_payload: JsonObject = if mon ~= nil then { monitor = mon } else {}
	local bar_bg: string? = if mon_open then "accent.bg" else nil
	local bar_hover_bg: string = if mon_open then "accent.bg" else "hover"

	if vertical then
		local indicator_on_start = monitor_ctx.bar_position == "right"
		local edge_line = ui.box({
			width = 2,
			bg = if mon_open then "accent" else nil,
		})
		local balance_line = ui.box({ width = 2 })
		local text_box = ui.box({
			padding = { v = 0, h = 0 },
			align = "center",
			justify = "center",
		}, lines)
		local children: { ViewNode } = if indicator_on_start
			then { edge_line, text_box, balance_line }
			else { balance_line, text_box, edge_line }
		return ui.box({
			key = EXT_ID .. ".bar",
			width = bar_thickness,
			radius = 0,
			bg = bar_bg,
			hover_bg = bar_hover_bg,
			align = "center",
			justify = "center",
			tooltip = tooltip,
			on_press = ui.action("toggle_panel", toggle_payload),
			on_secondary_press = "cycle_mode",
			on_middle_press = "toggle_seconds",
		}, {
			ui.row({
				width = bar_thickness,
				align = "stretch",
				justify = "space-between",
			}, children),
		})
	end

	local indicator_on_top = monitor_ctx.bar_position == "bottom"
	local edge_line = ui.box({
		height = 2,
		bg = if mon_open then "accent" else nil,
	})
	local balance_line = ui.box({ height = 2 })
	local text_box = ui.box({
		padding = { v = 0, h = 10 },
		align = "center",
		justify = "center",
	}, lines)
	local children: { ViewNode } = if indicator_on_top
		then { edge_line, text_box, balance_line }
		else { balance_line, text_box, edge_line }

	return ui.box({
		key = EXT_ID .. ".bar",
		height = bar_thickness,
		radius = 0,
		bg = bar_bg,
		hover_bg = bar_hover_bg,
		align = "stretch",
		justify = "space-between",
		tooltip = tooltip,
		on_press = ui.action("toggle_panel", toggle_payload),
		on_secondary_press = "cycle_mode",
		on_middle_press = "toggle_seconds",
	}, children)
end

function M.render_panel(state: ClockState, panel_ctx: PanelCtx): ViewNode
	if not state.panel_open then
		state.panel_open = true
		state.panel_open_by_monitor = {}
		refresh_clock(state)
		jump_today(state)
	end
	if type(panel_ctx.monitor_name) == "string" and panel_ctx.monitor_name ~= "" then
		state.panel_open_by_monitor[panel_ctx.monitor_name] = true
	end
	return Panel.render(state, panel_ctx)
end

function M.on_key(state: ClockState, key_event: ModalKeyEvent): boolean?
	local key = extract_key(key_event)
	if key ~= nil then
		return handle_panel_key(state, key)
	end
	return false
end

function M.on_action(state: ClockState, action_id: string, payload: JsonValue)
	if action_id == "toggle_panel" then
		sync_toggle_panel(state, extract_monitor(payload))
	elseif action_id == "cycle_mode" then
		cycle_mode(state)
	elseif action_id == "toggle_seconds" then
		state.config.show_seconds = not state.config.show_seconds
		local patch: JsonObject = { show_seconds = state.config.show_seconds }
		pcall(shell.config.update_self, patch)
		sync_timer(state, false)
	elseif action_id == "toggle_date" then
		state.config.show_date = not state.config.show_date
		state.mode = if state.config.show_date then "date_time" else "time_only"
		local patch: JsonObject = { show_date = state.config.show_date }
		pcall(shell.config.update_self, patch)
	elseif action_id == "jump_today" then
		jump_today(state)
	elseif action_id == "prev_month" then
		step_month(state, -1)
	elseif action_id == "next_month" then
		step_month(state, 1)
	elseif action_id == "prev_year" then
		step_month(state, -12)
	elseif action_id == "next_year" then
		step_month(state, 12)
	elseif action_id == "toggle_week_start" then
		toggle_week_start(state)
	elseif action_id == "panel_wheel" then
		local delta = extract_wheel_delta(payload)
		if delta > 0 then
			step_month(state, 1)
		elseif delta < 0 then
			step_month(state, -1)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = extract_key(payload)
		if key ~= nil then
			handle_panel_key(state, key)
		end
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
	elseif topic == TICK_TOPIC or topic == "timer.wall_clock" then
		refresh_clock(state)
	else
		return false
	end

	local next_fp = display_fingerprint(state)
	if next_fp == state.last_rendered_fingerprint then
		return false
	end
	state.last_rendered_fingerprint = next_fp
	return true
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

function M.on_ipc(state: ClockState, action: string, args: { JsonValue }): JsonValue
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
			view_year = state.view_year,
			view_month = state.view_month,
			week_start_day = state.config.week_start_day,
			panel_open = state.panel_open,
		}
	elseif action == "jump_today" then
		jump_today(state)
		return {
			ok = true,
			view_year = state.view_year,
			view_month = state.view_month,
		}
	elseif action == "prev_month" then
		step_month(state, -1)
		return {
			ok = true,
			view_year = state.view_year,
			view_month = state.view_month,
		}
	elseif action == "next_month" then
		step_month(state, 1)
		return {
			ok = true,
			view_year = state.view_year,
			view_month = state.view_month,
		}
	elseif action == "open" then
		local mon = if type(args) == "table" then extract_monitor(args[1]) else nil
		open_panel(state, mon)
		return {
			ok = true,
			visible = true,
			view_year = state.view_year,
			view_month = state.view_month,
		}
	elseif action == "close" then
		close_panel(state)
		return {
			ok = true,
			visible = false,
		}
	elseif action == "toggle" then
		local mon = if type(args) == "table" then extract_monitor(args[1]) else nil
		sync_toggle_panel(state, mon)
		return {
			ok = true,
			visible = state.panel_open,
			view_year = state.view_year,
			view_month = state.view_month,
		}
	elseif action == "toggle_week_start" then
		local next_day = toggle_week_start(state)
		return {
			ok = true,
			week_start_day = next_day,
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
