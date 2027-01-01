--!strict
-- SPDX-License-Identifier: MIT

local Panel = require("panel")

type AudioDeviceEntry = Panel.AudioDeviceEntry
type AudioStreamEntry = Panel.AudioStreamEntry
type AudioState = Panel.AudioState

local M = {}

local EXT_ID = "kylver.audio"
local OUTPUT_VOLUME_MAX = 1.5
local INPUT_VOLUME_MAX = 1.0
local WHEEL_STEP = 0.05

local function round_vol(vol: number, max_vol: number): number
	local clamped = math.clamp(vol, 0.0, max_vol)
	return math.floor(clamped * 100 + 0.5) / 100
end

local function normalize_device(raw: any): AudioDeviceEntry?
	if type(raw) ~= "table" or type(raw.id) ~= "number" then
		return nil
	end
	local vol = if type(raw.volume) == "number"
		then math.clamp(raw.volume, 0.0, OUTPUT_VOLUME_MAX)
		elseif type(raw.volume_pct) == "number" then math.clamp(raw.volume_pct / 100, 0.0, OUTPUT_VOLUME_MAX)
		else 0.0
	local pct = if type(raw.volume_pct) == "number"
		then math.clamp(math.floor(raw.volume_pct + 0.5), 0, 150)
		else math.clamp(math.floor(vol * 100 + 0.5), 0, 150)
	return {
		id = math.floor(raw.id),
		name = if type(raw.name) == "string" then raw.name else "",
		description = if type(raw.description) == "string" then raw.description else "",
		volume = vol,
		volume_pct = pct,
		muted = raw.muted == true,
		is_default = raw.is_default == true,
		active_port = if type(raw.active_port) == "string" and raw.active_port ~= "" then raw.active_port else nil,
		profile = if type(raw.profile) == "string" and raw.profile ~= "" then raw.profile else nil,
		state = if type(raw.state) == "string" then raw.state else "unknown",
	}
end

local function optional_non_empty(raw: any): string?
	if type(raw) == "string" and raw ~= "" then
		return raw
	end
	return nil
end

local function lookup_stream_meta(snap: any, id: number): any
	if type(snap) ~= "table" or type(snap.routing) ~= "table" or type(snap.routing.stream_meta) ~= "table" then
		return nil
	end
	local meta_map = snap.routing.stream_meta
	return meta_map[tostring(id)] or meta_map[id]
end

local function normalize_stream(raw: any, stream_meta: any): AudioStreamEntry?
	if type(raw) ~= "table" or type(raw.id) ~= "number" then
		return nil
	end
	local vol = if type(raw.volume) == "number"
		then math.clamp(raw.volume, 0.0, OUTPUT_VOLUME_MAX)
		elseif type(raw.volume_pct) == "number" then math.clamp(raw.volume_pct / 100, 0.0, OUTPUT_VOLUME_MAX)
		else 0.0
	local pct = if type(raw.volume_pct) == "number"
		then math.clamp(math.floor(raw.volume_pct + 0.5), 0, 150)
		else math.clamp(math.floor(vol * 100 + 0.5), 0, 150)
	local dir = if type(raw.direction) == "string" then string.lower(raw.direction) else "playback"
	local meta = if type(stream_meta) == "table" then stream_meta else nil
	local app_id = optional_non_empty(raw.app_id) or (if meta ~= nil then optional_non_empty(meta.app_id) else nil)
	local media_role = optional_non_empty(raw.media_role)
		or (if meta ~= nil then optional_non_empty(meta.media_role) else nil)
	return {
		id = math.floor(raw.id),
		name = if type(raw.name) == "string" then raw.name else "",
		description = if type(raw.description) == "string" then raw.description else "",
		app_name = optional_non_empty(raw.app_name),
		app_id = app_id,
		media_role = media_role,
		direction = dir,
		volume = vol,
		volume_pct = pct,
		muted = raw.muted == true,
		state = if type(raw.state) == "string" then raw.state else "unknown",
	}
end

local function compute_fingerprint(state: AudioState): string
	local parts: { string } = {
		if state.available then "1" else "0",
		tostring(state.default_sink_id or -1),
		tostring(state.default_source_id or -1),
	}

	table.insert(parts, "S:" .. tostring(#state.sinks))
	for _, s in ipairs(state.sinks) do
		table.insert(
			parts,
			string.format(
				"%d|%s|%s|%s|%s|%s|%d|%s|%s",
				s.id,
				s.name,
				s.description,
				s.active_port or "",
				s.profile or "",
				s.state,
				s.volume_pct,
				if s.muted then "1" else "0",
				if s.is_default then "1" else "0"
			)
		)
	end

	table.insert(parts, "I:" .. tostring(#state.sources))
	for _, src in ipairs(state.sources) do
		table.insert(
			parts,
			string.format(
				"%d|%s|%s|%s|%s|%s|%d|%s|%s",
				src.id,
				src.name,
				src.description,
				src.active_port or "",
				src.profile or "",
				src.state,
				src.volume_pct,
				if src.muted then "1" else "0",
				if src.is_default then "1" else "0"
			)
		)
	end

	table.insert(parts, "A:" .. tostring(#state.streams))
	for _, st in ipairs(state.streams) do
		table.insert(
			parts,
			string.format(
				"%d|%s|%s|%s|%s|%s|%s|%s|%d|%s",
				st.id,
				st.name,
				st.description,
				st.app_name or "",
				st.app_id or "",
				st.media_role or "",
				st.direction,
				st.state,
				st.volume_pct,
				if st.muted then "1" else "0"
			)
		)
	end

	return table.concat(parts, ";")
end

local function is_audio_snapshot(snap: any): boolean
	if type(snap) ~= "table" then
		return false
	end
	return snap.available ~= nil
		or type(snap.sinks) == "table"
		or type(snap.sources) == "table"
		or type(snap.streams) == "table"
		or snap.default_sink_id ~= nil
		or snap.default_source_id ~= nil
end

local function same_device_structure(a: AudioDeviceEntry, b: AudioDeviceEntry): boolean
	return a.name == b.name
		and a.description == b.description
		and a.active_port == b.active_port
		and a.profile == b.profile
		and a.is_default == b.is_default
		and a.state == b.state
end

local function same_stream_structure(a: AudioStreamEntry, b: AudioStreamEntry): boolean
	return a.name == b.name
		and a.description == b.description
		and a.app_name == b.app_name
		and a.app_id == b.app_id
		and a.media_role == b.media_role
		and a.direction == b.direction
		and a.state == b.state
end

local function try_patch_devices_in_place(cur: { AudioDeviceEntry }, raw_list: { any }): boolean
	if #cur ~= #raw_list then
		return false
	end
	local by_id: { [number]: AudioDeviceEntry } = {}
	for _, dev in ipairs(cur) do
		by_id[dev.id] = dev
	end
	local seen: { [number]: boolean } = {}
	local updates: { { entry: AudioDeviceEntry, volume: number, volume_pct: number, muted: boolean } } = {}
	for _, item in ipairs(raw_list) do
		local next_dev = normalize_device(item)
		if next_dev == nil or seen[next_dev.id] then
			return false
		end
		local existing = by_id[next_dev.id]
		if existing == nil or not same_device_structure(existing, next_dev) then
			return false
		end
		seen[next_dev.id] = true
		table.insert(updates, {
			entry = existing,
			volume = next_dev.volume,
			volume_pct = next_dev.volume_pct,
			muted = next_dev.muted,
		})
	end
	for _, u in ipairs(updates) do
		u.entry.volume = u.volume
		u.entry.volume_pct = u.volume_pct
		u.entry.muted = u.muted
	end
	return true
end

local function try_patch_streams_in_place(cur: { AudioStreamEntry }, raw_list: { any }, snap: any): boolean
	if #cur ~= #raw_list then
		return false
	end
	local by_id: { [number]: AudioStreamEntry } = {}
	for _, st in ipairs(cur) do
		by_id[st.id] = st
	end
	local seen: { [number]: boolean } = {}
	local updates: { { entry: AudioStreamEntry, volume: number, volume_pct: number, muted: boolean } } = {}
	for _, item in ipairs(raw_list) do
		local meta = if type(item) == "table" and type(item.id) == "number"
			then lookup_stream_meta(snap, math.floor(item.id))
			else nil
		local next_st = normalize_stream(item, meta)
		if next_st == nil or seen[next_st.id] then
			return false
		end
		local existing = by_id[next_st.id]
		if existing == nil or not same_stream_structure(existing, next_st) then
			return false
		end
		seen[next_st.id] = true
		table.insert(updates, {
			entry = existing,
			volume = next_st.volume,
			volume_pct = next_st.volume_pct,
			muted = next_st.muted,
		})
	end
	for _, u in ipairs(updates) do
		u.entry.volume = u.volume
		u.entry.volume_pct = u.volume_pct
		u.entry.muted = u.muted
	end
	return true
end

local function apply_snapshot(state: AudioState, snap: any): boolean
	if not is_audio_snapshot(snap) then
		return false
	end

	if snap.available ~= nil then
		state.available = snap.available == true
	end

	if type(snap.sinks) == "table" and not try_patch_devices_in_place(state.sinks, snap.sinks) then
		local sinks: { AudioDeviceEntry } = {}
		for _, item in ipairs(snap.sinks) do
			local dev = normalize_device(item)
			if dev ~= nil then
				table.insert(sinks, dev)
			end
		end
		local ordered_sinks, next_sink_order = Panel.stabilize_devices(state.sink_order, sinks)
		state.sinks = ordered_sinks
		state.sink_order = next_sink_order
	end

	if type(snap.sources) == "table" and not try_patch_devices_in_place(state.sources, snap.sources) then
		local sources: { AudioDeviceEntry } = {}
		for _, item in ipairs(snap.sources) do
			local dev = normalize_device(item)
			if dev ~= nil then
				table.insert(sources, dev)
			end
		end
		local ordered_sources, next_source_order = Panel.stabilize_devices(state.source_order, sources)
		state.sources = ordered_sources
		state.source_order = next_source_order
	end

	if type(snap.streams) == "table" and not try_patch_streams_in_place(state.streams, snap.streams, snap) then
		local streams: { AudioStreamEntry } = {}
		for _, item in ipairs(snap.streams) do
			local meta = if type(item) == "table" and type(item.id) == "number"
				then lookup_stream_meta(snap, math.floor(item.id))
				else nil
			local st = normalize_stream(item, meta)
			if st ~= nil then
				table.insert(streams, st)
			end
		end
		local ordered_streams, next_stream_order = Panel.stabilize_streams(state.stream_order, streams)
		state.streams = ordered_streams
		state.stream_order = next_stream_order
	end

	if type(snap.default_sink_id) == "number" then
		state.default_sink_id = math.floor(snap.default_sink_id)
	elseif snap.sinks ~= nil then
		local found: number? = nil
		for _, s in ipairs(state.sinks) do
			if s.is_default then
				found = s.id
				break
			end
		end
		state.default_sink_id = found
	end

	if type(snap.default_source_id) == "number" then
		state.default_source_id = math.floor(snap.default_source_id)
	elseif snap.sources ~= nil then
		local found: number? = nil
		for _, src in ipairs(state.sources) do
			if src.is_default then
				found = src.id
				break
			end
		end
		state.default_source_id = found
	end

	local next_fp = compute_fingerprint(state)
	local changed = next_fp ~= state.fingerprint
	state.fingerprint = next_fp
	return changed
end

local function refresh_status(state: AudioState): boolean
	local ok, snap = pcall(shell.pipewire.audio_status)
	if ok and is_audio_snapshot(snap) then
		return apply_snapshot(state, snap)
	end
	local ok_snap, snap2 = pcall(shell.pipewire.snapshot)
	if ok_snap and is_audio_snapshot(snap2) then
		return apply_snapshot(state, snap2)
	end
	return false
end

local function find_stream(state: AudioState, id: number): AudioStreamEntry?
	for _, st in ipairs(state.streams) do
		if st.id == id then
			return st
		end
	end
	return nil
end

local function parse_bool_arg(val: any): boolean?
	if type(val) == "boolean" then
		return val
	elseif type(val) == "string" then
		local lower = string.lower(val)
		if lower == "true" or lower == "on" or lower == "1" or lower == "yes" then
			return true
		elseif lower == "false" or lower == "off" or lower == "0" or lower == "no" then
			return false
		end
	end
	return nil
end

local function apply_mutation_result(state: AudioState, ok: boolean, res: any, on_fallback: (() -> ())?): boolean
	if not ok then
		refresh_status(state)
		return false
	end
	if is_audio_snapshot(res) then
		apply_snapshot(state, res)
	else
		if on_fallback ~= nil then
			on_fallback()
		end
		state.fingerprint = compute_fingerprint(state)
	end
	return true
end

local function set_output_volume(state: AudioState, linear: number): boolean
	local sink = Panel.default_sink(state)
	if sink == nil then
		return false
	end
	local vol = round_vol(linear, OUTPUT_VOLUME_MAX)
	local cur = round_vol(sink.volume, OUTPUT_VOLUME_MAX)
	if math.abs(vol - cur) < 1e-6 then
		return true
	end
	local ok, res = pcall(shell.pipewire.set_volume, sink.id, vol)
	return apply_mutation_result(state, ok, res, function()
		sink.volume = vol
		sink.volume_pct = math.floor(vol * 100 + 0.5)
	end)
end

local function set_input_volume(state: AudioState, linear: number): boolean
	local src = Panel.default_source(state)
	if src == nil then
		return false
	end
	local vol = round_vol(linear, INPUT_VOLUME_MAX)
	local cur = round_vol(src.volume, INPUT_VOLUME_MAX)
	if math.abs(vol - cur) < 1e-6 then
		return true
	end
	local ok, res = pcall(shell.pipewire.set_volume, src.id, vol)
	return apply_mutation_result(state, ok, res, function()
		src.volume = vol
		src.volume_pct = math.floor(vol * 100 + 0.5)
	end)
end

local function toggle_output_mute(state: AudioState): boolean
	local sink = Panel.default_sink(state)
	if sink == nil then
		return false
	end
	local next_muted = not sink.muted
	local ok, res = pcall(shell.pipewire.toggle_mute, sink.id)
	return apply_mutation_result(state, ok, res, function()
		sink.muted = next_muted
	end)
end

local function toggle_input_mute(state: AudioState): boolean
	local src = Panel.default_source(state)
	if src == nil then
		return false
	end
	local next_muted = not src.muted
	local ok, res = pcall(shell.pipewire.toggle_mute, src.id)
	return apply_mutation_result(state, ok, res, function()
		src.muted = next_muted
	end)
end

local function parse_wheel_steps(payload: any): number
	if type(payload) == "number" then
		if payload > 0 then
			return 1
		elseif payload < 0 then
			return -1
		end
		return 0
	end
	if type(payload) ~= "table" then
		return 0
	end

	local dir = payload.direction
	if dir == "up" or dir == "right" then
		local mag = math.abs(
			tonumber(payload.steps_y) or tonumber(payload.step_y) or tonumber(payload.steps) or 1
		)
		return math.max(1, math.floor(mag + 0.5))
	elseif dir == "down" or dir == "left" then
		local mag = math.abs(
			tonumber(payload.steps_y) or tonumber(payload.step_y) or tonumber(payload.steps) or 1
		)
		return -math.max(1, math.floor(mag + 0.5))
	end

	local step_y = tonumber(payload.steps_y) or tonumber(payload.step_y) or tonumber(payload.steps)
	if step_y ~= nil and step_y ~= 0 then
		local mag = math.max(1, math.floor(math.abs(step_y) + 0.5))
		return if step_y > 0 then mag else -mag
	end

	local delta = tonumber(payload.dy) or tonumber(payload.delta_y) or tonumber(payload.delta) or tonumber(payload.y)
	if delta ~= nil then
		if delta > 0 then
			return 1
		elseif delta < 0 then
			return -1
		end
		return 0
	end

	return 0
end

local function parse_slider_pct(payload: any): number?
	if type(payload) == "number" then
		return payload
	end
	if type(payload) == "table" then
		local v = tonumber(payload.value)
		if v ~= nil then
			return v
		end
	end
	return nil
end

function M.init(ctx: InitCtx): AudioState
	local cfg = ctx.config or {}
	local state: AudioState = {
		config = cfg,
		show_percentage = cfg.show_percentage == true,
		available = false,
		sinks = {},
		sources = {},
		streams = {},
		sink_order = {},
		source_order = {},
		stream_order = {},
		default_sink_id = nil,
		default_source_id = nil,
		panel_open = false,
		panel_open_by_monitor = {},
		fingerprint = "",
		destroyed = false,
	}

	pcall(shell.pipewire.on_change, nil)
	pcall(shell.ipc.register, EXT_ID, nil)
	refresh_status(state)
	return state
end

function M.render_bar(state: AudioState, monitor_ctx: MonitorCtx): ViewNode?
	if state.destroyed then
		return nil
	end
	local mon = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else "primary"
	state.panel_open_by_monitor[mon] = monitor_ctx.panel_open == true
	local any_open = false
	for _, open in pairs(state.panel_open_by_monitor) do
		if open then
			any_open = true
			break
		end
	end
	state.panel_open = any_open
	return Panel.render_bar(state, monitor_ctx)
end

function M.render_panel(state: AudioState, panel_ctx: PanelCtx): ViewNode?
	if state.destroyed then
		return nil
	end
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: AudioState, action_id: string, payload: JsonValue)
	if state.destroyed then
		return
	end
	local p: { [string]: any } = if type(payload) == "table" then payload :: { [string]: any } else {}

	if action_id == "toggle_panel" then
		local monitor: string? = if type(p.monitor) == "string" then p.monitor else nil
		state.panel_open = not state.panel_open
		pcall(shell.ui.toggle_panel, EXT_ID, monitor)
		if state.panel_open then
			refresh_status(state)
		end
	elseif action_id == "toggle_output_mute" then
		toggle_output_mute(state)
	elseif action_id == "toggle_input_mute" then
		toggle_input_mute(state)
	elseif action_id == "open_settings" then
		pcall(shell.ui.open_settings, "audio")
	elseif action_id == "wheel_volume" then
		local steps = parse_wheel_steps(payload)
		if steps ~= 0 then
			local sink = Panel.default_sink(state)
			if sink ~= nil then
				set_output_volume(state, sink.volume + steps * WHEEL_STEP)
			end
		end
	elseif action_id == "output_volume_change" or action_id == "output_volume_commit" then
		local pct = parse_slider_pct(payload)
		if pct ~= nil then
			set_output_volume(state, pct / 100)
		end
	elseif action_id == "input_volume_change" or action_id == "input_volume_commit" then
		local pct = parse_slider_pct(payload)
		if pct ~= nil then
			set_input_volume(state, pct / 100)
		end
	elseif action_id == "set_default_sink" then
		local id = if type(payload) == "table" then tonumber(p.id) else tonumber(payload)
		if id ~= nil then
			local sink_id = math.floor(id)
			local ok, res = pcall(shell.pipewire.set_default_sink, sink_id)
			apply_mutation_result(state, ok, res, function()
				state.default_sink_id = sink_id
				for _, s in ipairs(state.sinks) do
					s.is_default = (s.id == sink_id)
				end
			end)
		end
	elseif action_id == "set_default_source" then
		local id = if type(payload) == "table" then tonumber(p.id) else tonumber(payload)
		if id ~= nil then
			local source_id = math.floor(id)
			local ok, res = pcall(shell.pipewire.set_default_source, source_id)
			apply_mutation_result(state, ok, res, function()
				state.default_source_id = source_id
				for _, src in ipairs(state.sources) do
					src.is_default = (src.id == source_id)
				end
			end)
		end
	elseif action_id == "stream_volume_change" or action_id == "stream_volume_commit" then
		local id = tonumber(p.id)
		local pct = tonumber(p.value)
		if id ~= nil and pct ~= nil then
			local stream_id = math.floor(id)
			local vol = round_vol(pct / 100, OUTPUT_VOLUME_MAX)
			local st = find_stream(state, stream_id)
			if st ~= nil and math.abs(vol - round_vol(st.volume, OUTPUT_VOLUME_MAX)) < 1e-6 then
				return
			end
			local ok, res = pcall(shell.pipewire.set_stream_volume, stream_id, vol)
			apply_mutation_result(state, ok, res, function()
				if st ~= nil then
					st.volume = vol
					st.volume_pct = math.floor(vol * 100 + 0.5)
				end
			end)
		end
	elseif action_id == "toggle_stream_mute" then
		local id = if type(payload) == "table" then tonumber(p.id) else tonumber(payload)
		if id ~= nil then
			local stream_id = math.floor(id)
			local st = find_stream(state, stream_id)
			local next_muted = if st ~= nil then not st.muted else true
			local ok, res = pcall(shell.pipewire.set_stream_muted, stream_id, next_muted)
			apply_mutation_result(state, ok, res, function()
				if st ~= nil then
					st.muted = next_muted
				end
			end)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then tostring(p.key or "") else tostring(payload or "")
		if key == "Escape" then
			state.panel_open = false
			pcall(shell.ui.close_panel, EXT_ID)
		elseif key == "m" or key == "M" then
			toggle_output_mute(state)
		elseif key == "r" or key == "R" then
			refresh_status(state)
		end
	end
end

function M.on_event(state: AudioState, topic: string, payload: JsonValue): boolean
	if state.destroyed then
		return false
	end
	if topic == "pipewire.changed" then
		if is_audio_snapshot(payload) then
			return apply_snapshot(state, payload)
		end
		return refresh_status(state)
	end
	return false
end

function M.on_ipc(state: AudioState, action: string, args: { JsonValue }): JsonValue
	if state.destroyed then
		return { ok = false, error = "extension destroyed" }
	end

	if action == "open" or action == "show" then
		state.panel_open = true
		refresh_status(state)
		pcall(shell.ui.open_panel, EXT_ID, nil)
		return { ok = true, open = true }
	elseif action == "close" or action == "hide" then
		state.panel_open = false
		pcall(shell.ui.close_panel, EXT_ID)
		return { ok = true, open = false }
	elseif action == "toggle" then
		state.panel_open = not state.panel_open
		if state.panel_open then
			refresh_status(state)
		end
		pcall(shell.ui.toggle_panel, EXT_ID, nil)
		return { ok = true, open = state.panel_open }
	elseif action == "mute" then
		local sink = Panel.default_sink(state)
		if sink == nil then
			return { ok = false, error = "no default output sink" }
		end
		local explicit = parse_bool_arg(args[1])
		local mutated_ok: boolean
		if explicit ~= nil then
			local ok, res = pcall(shell.pipewire.set_muted, sink.id, explicit)
			mutated_ok = apply_mutation_result(state, ok, res, function()
				sink.muted = explicit
			end)
		else
			mutated_ok = toggle_output_mute(state)
		end
		local updated = Panel.default_sink(state)
		return {
			ok = mutated_ok,
			sink_id = if updated then updated.id else sink.id,
			muted = if updated then updated.muted else sink.muted,
		}
	elseif action == "volume_up" or action == "volume_down" then
		local sink = Panel.default_sink(state)
		if sink == nil then
			return { ok = false, error = "no default output sink" }
		end
		local step = WHEEL_STEP
		local parsed_step = tonumber(args[1])
		if parsed_step ~= nil and parsed_step > 0 then
			step = if parsed_step > 1.5 then parsed_step / 100 else parsed_step
		end
		local delta = if action == "volume_up" then step else -step
		local mutated_ok = set_output_volume(state, sink.volume + delta)
		local updated = Panel.default_sink(state)
		return {
			ok = mutated_ok,
			volume = if updated then updated.volume else sink.volume,
			volume_pct = Panel.volume_pct(updated or sink),
		}
	elseif action == "status" then
		local sink = Panel.default_sink(state)
		local src = Panel.default_source(state)
		return {
			available = state.available,
			default_sink_id = if sink then sink.id else nil,
			default_source_id = if src then src.id else nil,
			output_volume = if sink then sink.volume else 0,
			output_volume_pct = Panel.volume_pct(sink),
			output_muted = if sink then sink.muted else true,
			input_volume = if src then src.volume else 0,
			input_volume_pct = math.clamp(Panel.volume_pct(src), 0, 100),
			input_muted = if src then src.muted else true,
			sinks_count = #state.sinks,
			sources_count = #state.sources,
			streams_count = #state.streams,
		}
	end

	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: AudioState, new_config: JsonObject)
	state.config = new_config or {}
	state.show_percentage = state.config.show_percentage == true
end

function M.destroy(state: AudioState)
	state.destroyed = true
	state.panel_open = false
end

return M
