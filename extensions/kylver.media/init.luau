--!strict
-- SPDX-License-Identifier: MIT

local Panel = require("panel")

type MediaPlayer = Panel.MediaPlayer

type MediaState = {
	players: { MediaPlayer },
	active: MediaPlayer?,
	marquee_enabled: boolean,
	max_label_width: number,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	bar_hidden: boolean,
	hovered: boolean,
	scrub_seconds: number?,
	scrub_track_key: string?,
	timer_id: string?,
	timer_gen: number,
	destroyed: boolean,
}

local EXT_ID = "kylver.media"
local IPC_ALIAS = "media"
local TICK_TOPIC = "media.position_tick"
local MAX_SAFE_SEEK_SECONDS = 1000000000

local function is_finite_number(value: any): boolean
	return type(value) == "number" and value == value and value ~= math.huge and value ~= -math.huge
end

local function clamp_width(raw: any): number
	if not is_finite_number(raw) then
		return 180
	end
	local num = raw :: number
	if num < 80 then
		return 80
	end
	if num > 360 then
		return 360
	end
	return math.floor(num + 0.5)
end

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

local function read_width_config(cfg: { [string]: any }, fallback_val: number): number
	if cfg.max_label_width ~= nil then
		return clamp_width(cfg.max_label_width)
	end
	if cfg.maxLabelWidth ~= nil then
		return clamp_width(cfg.maxLabelWidth)
	end
	return fallback_val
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

local function normalize_player(raw: any): MediaPlayer?
	if type(raw) ~= "table" then
		return nil
	end
	local key = if type(raw.key) == "string" and raw.key ~= ""
		then raw.key
		elseif type(raw.bus_name) == "string" and raw.bus_name ~= "" then raw.bus_name
		else nil
	if key == nil then
		return nil
	end
	local status = if type(raw.playback_status) == "string"
		then raw.playback_status
		elseif type(raw.status) == "string" then raw.status
		else "stopped"
	return {
		key = key,
		bus_name = if type(raw.bus_name) == "string" then raw.bus_name else nil,
		identity = if type(raw.identity) == "string" then raw.identity else "",
		playback_status = status,
		title = if type(raw.title) == "string" then raw.title else "",
		artist = if type(raw.artist) == "string" then raw.artist else "",
		album = if type(raw.album) == "string" then raw.album else "",
		art_url = if type(raw.art_url) == "string" then raw.art_url else nil,
		track_id = if type(raw.track_id) == "string" then raw.track_id else nil,
		length_us = if is_finite_number(raw.length_us) and raw.length_us > 0 then raw.length_us else nil,
		position_us = if is_finite_number(raw.position_us) and raw.position_us >= 0 then raw.position_us else nil,
		position_updated_at_ms = if is_finite_number(raw.position_updated_at_ms)
			then raw.position_updated_at_ms
			else nil,
		can_play = if type(raw.can_play) == "boolean" then raw.can_play else nil,
		can_pause = if type(raw.can_pause) == "boolean" then raw.can_pause else nil,
		can_go_next = if type(raw.can_go_next) == "boolean" then raw.can_go_next else nil,
		can_go_previous = if type(raw.can_go_previous) == "boolean" then raw.can_go_previous else nil,
		can_seek = if type(raw.can_seek) == "boolean" then raw.can_seek else false,
		can_control = if type(raw.can_control) == "boolean" then raw.can_control else nil,
		is_proxy = if type(raw.is_proxy) == "boolean" then raw.is_proxy else nil,
		has_active_audio_stream = if type(raw.has_active_audio_stream) == "boolean"
			then raw.has_active_audio_stream
			else nil,
	}
end

local function normalize_players(raw: any): { MediaPlayer }
	local out: { MediaPlayer } = {}
	if type(raw) ~= "table" then
		return out
	end
	for _, item in ipairs(raw :: { any }) do
		local player = normalize_player(item)
		if player ~= nil then
			table.insert(out, player)
		end
	end
	return out
end

local function resolve_active(state: MediaState): MediaPlayer?
	if Panel.has_metadata(state.active) then
		return state.active
	end
	for _, player in ipairs(state.players) do
		if Panel.has_metadata(player) then
			return player
		end
	end
	return nil
end

local function track_signature(player: MediaPlayer?): string?
	if player == nil then
		return nil
	end
	return player.key .. "|" .. (player.track_id or "") .. "|" .. Panel.trim(player.title) .. "|" .. Panel.trim(player.artist)
end

local function clear_scrub_if_track_changed(state: MediaState)
	if state.scrub_seconds == nil then
		return
	end
	local current_sig = track_signature(resolve_active(state))
	if current_sig == nil or current_sig ~= state.scrub_track_key then
		state.scrub_seconds = nil
		state.scrub_track_key = nil
	end
end

local function format_bar_label(player: MediaPlayer): string
	local title = Panel.trim(player.title)
	local artist = Panel.trim(player.artist)
	if title ~= "" and artist ~= "" then
		return title .. " · " .. artist
	elseif title ~= "" then
		return title
	else
		return artist
	end
end

local function format_tooltip(player: MediaPlayer): string
	local title = Panel.trim(player.title)
	local artist = Panel.trim(player.artist)
	if title ~= "" and artist ~= "" then
		return title .. " — " .. artist
	elseif title ~= "" then
		return title
	else
		return artist
	end
end

local function has_any_open_monitor(map: { [string]: boolean }): boolean
	for _, is_open in pairs(map) do
		if is_open then
			return true
		end
	end
	return false
end

local function should_run_timer(state: MediaState): boolean
	if state.destroyed or not state.panel_open then
		return false
	end
	local active = resolve_active(state)
	if active == nil or not Panel.is_playing(active) then
		return false
	end
	return Panel.has_valid_length(active)
end

local function stop_timer(state: MediaState)
	if state.timer_id ~= nil then
		pcall(shell.timer.cancel, state.timer_id)
		state.timer_id = nil
	end
	state.timer_gen += 1
end

local function start_timer(state: MediaState)
	if state.timer_id ~= nil then
		return
	end
	state.timer_gen += 1
	local expected_gen = state.timer_gen
	local ok, tid: any = pcall(shell.timer.every_ms, 1000, TICK_TOPIC, nil)
	if ok and type(tid) == "string" and tid ~= "" then
		if state.destroyed or state.timer_gen ~= expected_gen or not should_run_timer(state) then
			pcall(shell.timer.cancel, tid)
			return
		end
		state.timer_id = tid
	end
end

local function sync_timer(state: MediaState)
	if should_run_timer(state) then
		start_timer(state)
	else
		stop_timer(state)
	end
end

local function apply_active_position(state: MediaState, pos_us: number)
	local now_ms = os.time() * 1000
	local active = state.active
	if active == nil then
		return
	end
	local clamped = math.max(0, math.floor(pos_us))
	local len_us = active.length_us
	if len_us ~= nil and is_finite_number(len_us) and len_us > 0 then
		clamped = math.min(clamped, math.floor(len_us))
	end
	active.position_us = clamped
	active.position_updated_at_ms = now_ms
	for _, player in ipairs(state.players) do
		if player.key == active.key then
			player.position_us = clamped
			player.position_updated_at_ms = now_ms
			break
		end
	end
end

local function apply_select_result(state: MediaState, res: any, fallback: MediaPlayer?)
	if type(res) == "table" then
		local tbl: { [string]: any } = res
		if type(tbl.players) == "table" then
			state.players = normalize_players(tbl.players)
		end
		if type(tbl.active) == "table" then
			local norm_active = normalize_player(tbl.active)
			if norm_active ~= nil then
				state.active = norm_active
				return
			end
		end
		local direct = normalize_player(res)
		if direct ~= nil then
			state.active = direct
			return
		end
	end
	if fallback ~= nil then
		state.active = fallback
	end
end

local function ensure_displayed_player_selected(state: MediaState): boolean
	local displayed = resolve_active(state)
	if displayed == nil then
		return true
	end
	if state.active ~= nil and state.active.key == displayed.key then
		return true
	end
	local ok, selected: any = pcall(shell.media.select, displayed.key)
	if not call_succeeded(ok, selected) then
		return false
	end
	apply_select_result(state, selected, displayed)
	return true
end

local function refresh_media(state: MediaState)
	local ok_players, players: any = pcall(shell.media.players)
	if ok_players and type(players) == "table" then
		state.players = normalize_players(players)
	else
		state.players = {}
	end

	local ok_active, active: any = pcall(shell.media.active)
	local normalized_active = if ok_active then normalize_player(active) else nil
	if normalized_active ~= nil then
		state.active = normalized_active
	elseif #state.players > 0 then
		state.active = state.players[1]
	else
		state.active = nil
	end

	clear_scrub_if_track_changed(state)
	sync_timer(state)
end

local function refresh_position(state: MediaState)
	local ok, res: any = pcall(shell.media.refresh_position)
	if
		ok
		and type(res) == "table"
		and res.ok ~= false
		and is_finite_number(res.position_us)
		and res.position_us >= 0
	then
		apply_active_position(state, res.position_us)
	end
end

local function handle_panel_opened(state: MediaState, monitor: string?)
	local was_open = state.panel_open
	state.panel_open = true
	if type(monitor) == "string" and monitor ~= "" then
		state.panel_open_by_monitor[monitor] = true
	end
	if not was_open then
		refresh_media(state)
		ensure_displayed_player_selected(state)
		refresh_position(state)
	end
	sync_timer(state)
end

local function handle_panel_closed(state: MediaState)
	state.panel_open = false
	state.panel_open_by_monitor = {}
	state.scrub_seconds = nil
	state.scrub_track_key = nil
	stop_timer(state)
end

local function toggle_panel_state(state: MediaState, monitor: string?): boolean
	local ok, res: any = pcall(shell.ui.toggle_panel, EXT_ID, monitor)
	if not ok then
		return false
	end
	local next_open: boolean
	if type(res) == "table" and type(res.visible) == "boolean" then
		next_open = res.visible
	else
		next_open = not state.panel_open
	end
	if next_open then
		state.panel_open_by_monitor = {}
		handle_panel_opened(state, monitor)
	else
		handle_panel_closed(state)
	end
	return true
end

local function apply_config(state: MediaState, new_config: JsonObject?)
	local raw_cfg: any = new_config
	if type(raw_cfg) ~= "table" then
		return
	end
	local cfg: { [string]: any } = raw_cfg
	state.marquee_enabled = read_bool_config(cfg, "marquee_enabled", "marqueeEnabled", state.marquee_enabled)
	state.max_label_width = read_width_config(cfg, state.max_label_width)
end

local function cycle_source(state: MediaState, step: number): MediaPlayer?
	local count = #state.players
	if count == 0 then
		return nil
	end
	if count == 1 then
		return state.players[1]
	end

	local current_idx = 1
	local displayed = resolve_active(state)
	local current_key = if displayed ~= nil
		then displayed.key
		elseif state.active ~= nil then state.active.key
		else nil
	if current_key ~= nil then
		for i, player in ipairs(state.players) do
			if player.key == current_key then
				current_idx = i
				break
			end
		end
	end

	local next_idx = ((current_idx - 1 + step) % count) + 1
	local target = state.players[next_idx]
	local ok, selected: any = pcall(shell.media.select, target.key)
	state.scrub_seconds = nil
	state.scrub_track_key = nil
	if call_succeeded(ok, selected) then
		apply_select_result(state, selected, target)
	end
	refresh_media(state)
	return state.active
end

local function extract_monitor(payload: any): string?
	if type(payload) == "string" and payload ~= "" then
		return payload
	end
	if type(payload) == "table" then
		local tbl: { [string]: any } = payload
		if type(tbl.monitor) == "string" and tbl.monitor ~= "" then
			return tbl.monitor
		end
		if type(tbl.monitor_name) == "string" and tbl.monitor_name ~= "" then
			return tbl.monitor_name
		end
	end
	return nil
end

local function extract_key(payload: any): string?
	if type(payload) == "string" and payload ~= "" then
		return payload
	end
	if type(payload) == "table" then
		local tbl: { [string]: any } = payload
		if type(tbl.key) == "string" and tbl.key ~= "" then
			return tbl.key
		end
		if type(tbl.text) == "string" and tbl.text ~= "" then
			return tbl.text
		end
	end
	return nil
end

local function extract_slider_seconds(payload: any): number?
	if is_finite_number(payload) then
		return payload :: number
	end
	if type(payload) == "table" then
		local tbl: { [string]: any } = payload
		if is_finite_number(tbl.value) then
			return tbl.value :: number
		end
	end
	return nil
end

local function parse_strict_int_seconds(raw: any): (number?, boolean)
	local is_signed_relative = false
	if type(raw) == "number" then
		if not is_finite_number(raw) or math.floor(raw) ~= raw then
			return nil, false
		end
		if math.abs(raw) > MAX_SAFE_SEEK_SECONDS then
			return nil, false
		end
		return raw, raw < 0
	elseif type(raw) == "string" then
		local trimmed = Panel.trim(raw)
		if trimmed == "" or string.match(trimmed, "^[+-]?%d+$") == nil then
			return nil, false
		end
		local first = string.sub(trimmed, 1, 1)
		is_signed_relative = (first == "+" or first == "-")
		local parsed = tonumber(trimmed)
		if parsed == nil or not is_finite_number(parsed) or math.floor(parsed) ~= parsed then
			return nil, false
		end
		if math.abs(parsed) > MAX_SAFE_SEEK_SECONDS then
			return nil, false
		end
		return parsed, is_signed_relative
	elseif type(raw) == "table" then
		local tbl: { [string]: any } = raw
		if tbl.offset ~= nil then
			local secs = parse_strict_int_seconds(tbl.offset)
			return secs, true
		end
		if tbl.seconds ~= nil then
			return parse_strict_int_seconds(tbl.seconds)
		end
		if tbl.position ~= nil then
			local secs = parse_strict_int_seconds(tbl.position)
			return secs, false
		end
	end
	return nil, false
end

local function build_status_payload(state: MediaState): JsonObject
	local active = resolve_active(state)
	local keys: { JsonValue } = {}
	for _, p in ipairs(state.players) do
		table.insert(keys, p.key)
	end
	local pos_us: number? = if active ~= nil then Panel.estimate_position_us(active, nil) else nil
	return {
		ok = true,
		available = active ~= nil,
		panel_open = state.panel_open,
		active_key = if active ~= nil then active.key else nil,
		identity = if active ~= nil then Panel.trim(active.identity) else "",
		title = if active ~= nil then Panel.trim(active.title) else "",
		artist = if active ~= nil then Panel.trim(active.artist) else "",
		album = if active ~= nil then Panel.trim(active.album) else "",
		playback_status = if active ~= nil then tostring(active.playback_status or "stopped") else "stopped",
		playing = Panel.is_playing(active),
		length_us = if active ~= nil then active.length_us else nil,
		position_us = pos_us,
		can_seek = if active ~= nil then (active.can_seek == true and active.can_control ~= false) else false,
		player_count = #state.players,
		players = keys,
	}
end

local M = {}

function M.init(ctx: InitCtx): MediaState
	local raw_ctx: any = ctx
	local cfg: { [string]: any } = if type(raw_ctx) == "table" and type(raw_ctx.config) == "table"
		then raw_ctx.config
		else {}

	local state: MediaState = {
		players = {},
		active = nil,
		marquee_enabled = read_bool_config(cfg, "marquee_enabled", "marqueeEnabled", true),
		max_label_width = read_width_config(cfg, 180),
		panel_open = false,
		panel_open_by_monitor = {},
		bar_hidden = false,
		hovered = false,
		scrub_seconds = nil,
		scrub_track_key = nil,
		timer_id = nil,
		timer_gen = 0,
		destroyed = false,
	}

	pcall(shell.media.on_change, nil)
	pcall(shell.on, "bar.visibility", nil)
	pcall(shell.ipc.register, EXT_ID, nil)
	pcall(shell.ipc.register, IPC_ALIAS, nil)
	refresh_media(state)
	return state
end

function M.on_event(state: MediaState, topic: string, payload: JsonValue): boolean
	if state.destroyed then
		return false
	end

	if topic == TICK_TOPIC then
		if state.timer_id == nil then
			return false
		end
		local raw_payload: any = payload
		if type(raw_payload) == "table" and type(raw_payload.timer_id) == "string" then
			if raw_payload.timer_id ~= state.timer_id then
				return false
			end
		end
		if not should_run_timer(state) then
			stop_timer(state)
			return false
		end
		return true
	end

	if topic == "media.changed" or string.sub(topic, 1, 6) == "media." then
		local raw_payload: any = payload
		if type(raw_payload) == "table" then
			local updated = false
			if type(raw_payload.players) == "table" then
				state.players = normalize_players(raw_payload.players)
				updated = true
			end
			if type(raw_payload.active) == "table" then
				state.active = normalize_player(raw_payload.active)
				updated = true
			elseif raw_payload.active == nil and type(raw_payload.players) == "table" then
				state.active = state.players[1]
				updated = true
			end
			if updated then
				clear_scrub_if_track_changed(state)
				if state.panel_open and resolve_active(state) == nil then
					handle_panel_closed(state)
					pcall(shell.ui.close_panel, EXT_ID)
				else
					sync_timer(state)
				end
				return true
			end
		end
		refresh_media(state)
		if state.panel_open and resolve_active(state) == nil then
			handle_panel_closed(state)
			pcall(shell.ui.close_panel, EXT_ID)
		end
		return true
	elseif topic == "bar.visibility" then
		local raw_payload: any = payload
		if type(raw_payload) == "table" then
			state.bar_hidden = raw_payload.hidden == true
			if state.bar_hidden then
				state.hovered = false
			end
			return true
		end
	end

	return false
end

function M.on_config_changed(state: MediaState, new_config: JsonObject)
	apply_config(state, new_config)
end

local function set_bar_props(props: BarIconButtonProps | ContainerProps, player: MediaPlayer, mon: string?)
	local toggle_payload: JsonObject = if mon ~= nil then { monitor = mon } else {}
	props.key = "media-bar"
	props.tooltip = format_tooltip(player)
	props.on_hover_change = ui.action("hover_change")
	props.on_press = ui.action("toggle_panel", toggle_payload)
	props.on_middle_press = ui.action("play_pause")
	props.on_wheel = ui.action("wheel")
end

function M.render_bar(state: MediaState, monitor_ctx: MonitorCtx): ViewNode?
	if state.destroyed then
		return nil
	end

	local raw_ctx: any = monitor_ctx
	local mon: string? = if type(raw_ctx) == "table"
			and type(raw_ctx.monitor_name) == "string"
			and raw_ctx.monitor_name ~= ""
		then raw_ctx.monitor_name
		else nil
	local mon_open = type(raw_ctx) == "table" and raw_ctx.panel_open == true

	local was_any_open = has_any_open_monitor(state.panel_open_by_monitor)
	if mon ~= nil then
		state.panel_open_by_monitor[mon] = mon_open
	end
	local any_open = has_any_open_monitor(state.panel_open_by_monitor)

	if any_open or mon_open then
		if not state.panel_open then
			handle_panel_opened(state, mon)
		else
			sync_timer(state)
		end
	elseif was_any_open or (mon == nil and state.panel_open) then
		handle_panel_closed(state)
	end

	local player = resolve_active(state)
	if player == nil then
		state.hovered = false
		return nil
	end

	local playing = Panel.is_playing(player)
	local is_vertical = type(raw_ctx) == "table" and raw_ctx.vertical == true
	local panel_open = mon_open or state.panel_open
	local under_fullscreen = type(raw_ctx) == "table" and raw_ctx.fullscreen == true
	local bar_hidden = state.bar_hidden or (type(raw_ctx) == "table" and raw_ctx.bar_hidden == true)
	local reduce_motion = type(raw_ctx) == "table" and raw_ctx.reduce_motion == true
	if bar_hidden or under_fullscreen then
		state.hovered = false
	end

	local glyph = if playing then "󰏤" else "󰐊"
	local font_scale = if type(raw_ctx) == "table"
			and type(raw_ctx.font_scale) == "number"
			and raw_ctx.font_scale > 0
		then raw_ctx.font_scale
		else 1.0
	local avail_span = if type(raw_ctx) == "table" then raw_ctx.available_bar_span else nil
	local icon_only = is_vertical
		or (type(avail_span) == "number" and avail_span < 48 * font_scale)
	if icon_only then
		local props: BarIconButtonProps = {
			glyph = glyph,
			active = mon_open,
			opacity = if playing then 1.0 else 0.55,
		}
		set_bar_props(props, player, mon)
		return ui.bar_icon_button(props)
	end

	local chrome_width = 30 * font_scale
	local effective_max_width = if type(avail_span) == "number"
		then math.min(state.max_label_width, math.max(0, avail_span - chrome_width))
		else state.max_label_width

	local running = state.marquee_enabled
		and playing
		and (not state.hovered)
		and (not panel_open)
		and (not bar_hidden)
		and (not under_fullscreen)
		and (not reduce_motion)

	local bar_thickness = if type(raw_ctx) == "table"
			and type(raw_ctx.bar_thickness) == "number"
			and raw_ctx.bar_thickness > 0
		then raw_ctx.bar_thickness
		else 30
	local fg_color = if mon_open then "text.accent" else "bar.fg"

	local bar_pos = if type(raw_ctx) == "table" and type(raw_ctx.bar_position) == "string"
		then raw_ctx.bar_position
		else "top"
	local indicator_y = if bar_pos == "bottom" then 2 else -2

	-- Put spacing on the children so even a collapsed anchor can shrink the hit region to zero.
	local props: ContainerProps = {
		flex = 1,
		min_width = 0,
		height = bar_thickness,
		align = "center",
		gap = 6,
		radius = 4,
		bg = if mon_open then "fill.highlight" elseif state.hovered then "hover" else nil,
		shadow = if mon_open
			then { x = 0, y = indicator_y, blur = 0, spread = 0, color = "border.accent", inset = true }
			else nil,
	}
	set_bar_props(props, player, mon)
	return ui.row(props, {
		ui.icon({
			key = "media-status-icon",
			margin = { left = 6 },
			glyph = glyph,
			size = 14,
			color = fg_color,
			opacity = if playing then 1.0 else 0.55,
		}),
		ui.marquee({
			key = "media-marquee",
			margin = { right = 6 },
			text = format_bar_label(player),
			max_width = effective_max_width,
			speed_px_per_sec = 28,
			paused = not running,
			gap = 28,
			color = fg_color,
			opacity = if playing then 1.0 else 0.75,
		}),
	})
end

function M.render_panel(state: MediaState, panel_ctx: PanelCtx): ViewNode?
	if state.destroyed then
		return nil
	end

	local raw_ctx: any = panel_ctx
	local mon: string? = if type(raw_ctx) == "table"
			and type(raw_ctx.monitor_name) == "string"
			and raw_ctx.monitor_name ~= ""
		then raw_ctx.monitor_name
		else nil

	if not state.panel_open then
		state.panel_open_by_monitor = {}
		handle_panel_opened(state, mon)
	else
		if mon ~= nil then
			state.panel_open_by_monitor[mon] = true
		end
		sync_timer(state)
	end

	local player = resolve_active(state)
	if player == nil then
		handle_panel_closed(state)
		return nil
	end
	clear_scrub_if_track_changed(state)
	return Panel.render(player, state.players, panel_ctx, {
		scrub_seconds = state.scrub_seconds,
	})
end

function M.on_key(state: MediaState, key_event: ModalKeyEvent): boolean?
	if state.destroyed then
		return false
	end
	local key = extract_key(key_event)
	if key == "Escape" or key == "Esc" then
		handle_panel_closed(state)
		pcall(shell.ui.close_panel, EXT_ID)
		return true
	end
	return false
end

function M.on_action(state: MediaState, action_id: string, payload: JsonValue)
	if state.destroyed then
		return
	end

	local raw: any = payload
	local p: { [string]: any } = if type(raw) == "table" then raw else {}

	if action_id == "play_pause" then
		if ensure_displayed_player_selected(state) then
			pcall(shell.media.play_pause)
		end
		refresh_media(state)
	elseif action_id == "play" then
		if ensure_displayed_player_selected(state) then
			pcall(shell.media.play)
		end
		refresh_media(state)
	elseif action_id == "pause" then
		if ensure_displayed_player_selected(state) then
			pcall(shell.media.pause)
		end
		refresh_media(state)
	elseif action_id == "next" then
		if ensure_displayed_player_selected(state) then
			pcall(shell.media.next)
		end
		state.scrub_seconds = nil
		state.scrub_track_key = nil
		refresh_media(state)
	elseif action_id == "previous" then
		if ensure_displayed_player_selected(state) then
			pcall(shell.media.previous)
		end
		state.scrub_seconds = nil
		state.scrub_track_key = nil
		refresh_media(state)
	elseif action_id == "hover_change" then
		if type(raw) == "boolean" then
			state.hovered = raw
		else
			state.hovered = p.hovered == true
		end
	elseif action_id == "toggle_panel" then
		toggle_panel_state(state, extract_monitor(raw))
	elseif action_id == "close_panel" then
		handle_panel_closed(state)
		pcall(shell.ui.close_panel, EXT_ID)
	elseif action_id == "select_source" then
		local key = if type(raw) == "string" and raw ~= ""
			then raw
			elseif type(p.key) == "string" and p.key ~= "" then p.key
			else nil
		if key ~= nil then
			local ok, selected: any = pcall(shell.media.select, key)
			state.scrub_seconds = nil
			state.scrub_track_key = nil
			if call_succeeded(ok, selected) then
				apply_select_result(state, selected, nil)
			end
			refresh_media(state)
		end
	elseif action_id == "seek_preview" then
		local active = resolve_active(state)
		if active == nil or active.can_seek ~= true or active.can_control == false then
			return
		end
		local length_us = active.length_us
		if length_us == nil or not is_finite_number(length_us) or length_us <= 0 then
			return
		end
		local secs = extract_slider_seconds(raw)
		if secs == nil then
			return
		end
		local length_s = math.max(1, math.floor(length_us / 1000000))
		state.scrub_seconds = math.clamp(math.floor(secs + 0.5), 0, length_s)
		state.scrub_track_key = track_signature(active)
	elseif action_id == "seek_commit" then
		local active = resolve_active(state)
		state.scrub_seconds = nil
		state.scrub_track_key = nil
		if active == nil or active.can_seek ~= true or active.can_control == false then
			return
		end
		local length_us = active.length_us
		if length_us == nil or not is_finite_number(length_us) or length_us <= 0 then
			return
		end
		local secs = extract_slider_seconds(raw)
		if secs == nil then
			return
		end
		if not ensure_displayed_player_selected(state) then
			return
		end
		local length_s = math.max(1, math.floor(length_us / 1000000))
		local clamped_s = math.clamp(math.floor(secs + 0.5), 0, length_s)
		local position_us = clamped_s * 1000000
		local ok = pcall(shell.media.set_position, position_us)
		if ok then
			apply_active_position(state, position_us)
		end
		refresh_media(state)
	elseif action_id == "wheel" then
		local direction = if type(p.direction) == "string" then string.lower(p.direction) else ""
		local step = 0
		if direction == "up" or direction == "left" then
			step = -1
		elseif direction == "down" or direction == "right" then
			step = 1
		else
			local delta = if is_finite_number(p.step_y)
				then (p.step_y :: number)
				elseif is_finite_number(p.steps_y) then (p.steps_y :: number)
				elseif is_finite_number(p.delta_y) then (p.delta_y :: number)
				elseif is_finite_number(p.steps) then (p.steps :: number)
				elseif is_finite_number(p.delta) then (p.delta :: number)
				else 0
			-- Align with luau_renderer.rs WheelAccumulator: positive step_y is scroll up (-1), negative is down (+1).
			if delta > 0 then
				step = -1
			elseif delta < 0 then
				step = 1
			end
		end
		if step ~= 0 then
			cycle_source(state, step)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = extract_key(raw)
		if key == "Escape" or key == "Esc" then
			handle_panel_closed(state)
			pcall(shell.ui.close_panel, EXT_ID)
		end
	end
end

function M.on_ipc(state: MediaState, action: string, args: { JsonValue }): JsonValue
	if state.destroyed then
		return { ok = false, error = "extension destroyed" }
	end

	local raw_args: any = args
	local arg1: any = if type(raw_args) == "table" then raw_args[1] else nil

	if action == "ping" then
		return { ok = true, pong = true, target = IPC_ALIAS }
	elseif action == "status" then
		return build_status_payload(state)
	elseif action == "open" or action == "show" then
		refresh_media(state)
		if resolve_active(state) == nil then
			return { ok = false, open = false, error = "no active media player" }
		end
		local mon = extract_monitor(arg1)
		local ok, res: any = pcall(shell.ui.open_panel, EXT_ID, mon)
		if not ok then
			return { ok = false, open = state.panel_open }
		end
		local visible = if type(res) == "table" and type(res.visible) == "boolean"
			then res.visible
			else true
		if visible then
			state.panel_open_by_monitor = {}
			handle_panel_opened(state, mon)
		else
			handle_panel_closed(state)
		end
		return { ok = true, open = state.panel_open }
	elseif action == "close" or action == "hide" then
		handle_panel_closed(state)
		pcall(shell.ui.close_panel, EXT_ID)
		return { ok = true, open = false }
	elseif action == "toggle" then
		if not state.panel_open then
			refresh_media(state)
			if resolve_active(state) == nil then
				return { ok = false, open = false, error = "no active media player" }
			end
		end
		local ok = toggle_panel_state(state, extract_monitor(arg1))
		return { ok = ok, open = state.panel_open }
	elseif action == "play-pause" or action == "play_pause" or action == "playPause" then
		if not ensure_displayed_player_selected(state) then
			return { ok = false, error = "failed to select active media player" }
		end
		local ok, res: any = pcall(shell.media.play_pause)
		refresh_media(state)
		return { ok = call_succeeded(ok, res), status = build_status_payload(state) }
	elseif action == "play" then
		if not ensure_displayed_player_selected(state) then
			return { ok = false, error = "failed to select active media player" }
		end
		local ok, res: any = pcall(shell.media.play)
		refresh_media(state)
		return { ok = call_succeeded(ok, res), status = build_status_payload(state) }
	elseif action == "pause" then
		if not ensure_displayed_player_selected(state) then
			return { ok = false, error = "failed to select active media player" }
		end
		local ok, res: any = pcall(shell.media.pause)
		refresh_media(state)
		return { ok = call_succeeded(ok, res), status = build_status_payload(state) }
	elseif action == "next" then
		if not ensure_displayed_player_selected(state) then
			return { ok = false, error = "failed to select active media player" }
		end
		local ok, res: any = pcall(shell.media.next)
		state.scrub_seconds = nil
		state.scrub_track_key = nil
		refresh_media(state)
		return { ok = call_succeeded(ok, res), status = build_status_payload(state) }
	elseif action == "previous" or action == "prev" then
		if not ensure_displayed_player_selected(state) then
			return { ok = false, error = "failed to select active media player" }
		end
		local ok, res: any = pcall(shell.media.previous)
		state.scrub_seconds = nil
		state.scrub_track_key = nil
		refresh_media(state)
		return { ok = call_succeeded(ok, res), status = build_status_payload(state) }
	elseif action == "select" then
		local key: string? = nil
		if type(arg1) == "string" then
			local trimmed = Panel.trim(arg1)
			if trimmed ~= "" then
				key = trimmed
			end
		elseif type(arg1) == "table" then
			local tbl: { [string]: any } = arg1
			local candidate = tbl.key or tbl.bus_name or tbl.id
			if type(candidate) == "string" then
				local trimmed = Panel.trim(candidate)
				if trimmed ~= "" then
					key = trimmed
				end
			end
		end
		if key == nil then
			return { ok = false, error = "select requires a non-empty player key" }
		end
		local ok, res: any = pcall(shell.media.select, key)
		state.scrub_seconds = nil
		state.scrub_track_key = nil
		if call_succeeded(ok, res) then
			apply_select_result(state, res, nil)
		end
		refresh_media(state)
		return { ok = call_succeeded(ok, res), key = key, status = build_status_payload(state) }
	elseif action == "seek" or action == "set_position" or action == "set-position" then
		local secs, is_relative = parse_strict_int_seconds(arg1)
		if secs == nil then
			return { ok = false, error = "seek requires a finite integer number of seconds" }
		end
		local active = resolve_active(state)
		if active == nil then
			return { ok = false, error = "no active media player" }
		end
		if active.can_seek ~= true or active.can_control == false then
			return { ok = false, error = "active media player does not support seeking" }
		end
		if not ensure_displayed_player_selected(state) then
			return { ok = false, error = "failed to select active media player" }
		end
		local force_absolute = (action == "set_position" or action == "set-position")
		if is_relative and not force_absolute then
			local offset_us = secs * 1000000
			local ok, res: any = pcall(shell.media.seek, offset_us)
			state.scrub_seconds = nil
			state.scrub_track_key = nil
			refresh_media(state)
			return {
				ok = call_succeeded(ok, res),
				mode = "relative",
				offset_us = offset_us,
				status = build_status_payload(state),
			}
		end
		if secs < 0 then
			return { ok = false, error = "position seconds must be non-negative" }
		end
		local position_us = secs * 1000000
		local ok, res: any = pcall(shell.media.set_position, position_us)
		state.scrub_seconds = nil
		state.scrub_track_key = nil
		if call_succeeded(ok, res) then
			apply_active_position(state, position_us)
		end
		refresh_media(state)
		return {
			ok = call_succeeded(ok, res),
			mode = "absolute",
			position_us = position_us,
			status = build_status_payload(state),
		}
	end

	return { ok = false, error = "unknown media IPC action: " .. tostring(action) }
end

function M.destroy(state: MediaState)
	stop_timer(state)
	state.destroyed = true
	state.panel_open = false
	state.panel_open_by_monitor = {}
	state.scrub_seconds = nil
	state.scrub_track_key = nil
	state.hovered = false
end

return M
