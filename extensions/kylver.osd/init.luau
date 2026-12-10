--!strict
-- kylver.osd
-- Transient bottom-center floating HUD pill for volume, brightness, and OSD events.
-- Returns `nil` from `render_hud` while inactive for zero idle HUD overhead.

local TOPIC_SHOW = "osd.show"
local TOPIC_VOLUME = "osd.volume"
local TOPIC_BRIGHTNESS = "osd.brightness"
local TOPIC_CLOSE = "osd.close"
local TOPIC_HIDE = "osd.hide"

type OsdConfig = {
	timeout_ms: number,
	bottom_margin: number,
}

type OsdState = {
	config: OsdConfig,
	visible: boolean,
	icon_key: string,
	glyph: string,
	label: string,
	has_progress: boolean,
	percent: number,
	progress_text: string,
	muted: boolean,
	timeout_ms: number,
	timer_id: string?,
	audio_initialized: boolean,
	last_sink_pct: number?,
	last_sink_muted: boolean?,
}

local M = {}

local ICON_MAP: { [string]: string } = {
	["volume-muted"] = "󰖁",
	["volume-mute"] = "󰖁",
	["muted"] = "󰖁",
	["mute"] = "󰖁",
	["volume-low"] = "󰕿",
	["volume-medium"] = "󰖀",
	["volume-high"] = "󰕾",
	["volume"] = "󰕾",
	["mic"] = "󰍬",
	["microphone"] = "󰍬",
	["mic-muted"] = "󰍭",
	["mic-off"] = "󰍭",
	["brightness"] = "󰃠",
	["display"] = "󰍹",
	["keyboard-brightness"] = "󰌌",
	["keyboard"] = "󰌌",
	["touchpad"] = "󰟸",
	["audio-output"] = "󰓃",
	["headphones"] = "󰋋",
	["speaker"] = "󰓃",
	["media"] = "󰝚",
	["media-play"] = "󰐊",
	["media-pause"] = "󰏤",
	["media-next"] = "󰒭",
	["media-previous"] = "󰒮",
	["power"] = "󰐥",
}

local function is_muted_icon_key(key: string): boolean
	return key == "volume-muted"
		or key == "volume-mute"
		or key == "muted"
		or key == "mute"
		or key == "mic-muted"
		or key == "mic-off"
end

local function resolve_glyph(
	icon_name: string,
	explicit_glyph: string,
	has_progress: boolean,
	percent: number,
	muted: boolean
): string
	if explicit_glyph ~= "" then
		return explicit_glyph
	end
	local lower = string.lower(icon_name)
	if lower == "volume" then
		if muted or (has_progress and percent <= 0) then
			return "󰖁"
		elseif has_progress and percent <= 33 then
			return "󰕿"
		elseif has_progress and percent <= 66 then
			return "󰖀"
		end
		return "󰕾"
	end
	if lower == "mic" or lower == "microphone" then
		return if muted then "󰍭" else "󰍬"
	end
	local mapped = ICON_MAP[lower]
	if mapped ~= nil then
		return mapped
	end
	if icon_name ~= "" then
		return icon_name
	end
	if muted or (has_progress and percent <= 0) then
		return "󰖁"
	elseif has_progress and percent <= 33 then
		return "󰕿"
	elseif has_progress and percent <= 66 then
		return "󰖀"
	end
	return "󰕾"
end

local function parse_number(v: any): number?
	if type(v) == "number" then
		if v ~= v or v == math.huge or v == -math.huge then
			return nil
		end
		return v
	elseif type(v) == "string" and v ~= "" then
		local n = tonumber(v)
		if n ~= nil and n == n and n ~= math.huge and n ~= -math.huge then
			return n
		end
	end
	return nil
end

local function normalize_config(raw: any, base: OsdConfig?): OsdConfig
	local cfg = if type(raw) == "table" then raw else {}
	local b: OsdConfig = base or {
		timeout_ms = 1500,
		bottom_margin = 67,
	}
	local timeout_ms = parse_number(cfg.timeout_ms)
	local bottom_margin = parse_number(cfg.bottom_margin)
	return {
		timeout_ms = if timeout_ms ~= nil then math.clamp(math.floor(timeout_ms + 0.5), 0, 30000) else b.timeout_ms,
		bottom_margin = if bottom_margin ~= nil
			then math.clamp(math.floor(bottom_margin + 0.5), 0, 400)
			else b.bottom_margin,
	}
end

local function cancel_dismiss_timer(state: OsdState)
	if state.timer_id ~= nil then
		pcall(shell.timer.cancel, state.timer_id)
		state.timer_id = nil
	end
end

local function hide_osd(state: OsdState)
	cancel_dismiss_timer(state)
	local was_visible = state.visible
	state.visible = false
	if was_visible then
		pcall(shell.ui.set_overlay, false)
	end
end

local function show_osd(state: OsdState, raw_payload: any, default_icon: string?)
	local payload: { [string]: any } = {}
	if type(raw_payload) == "table" then
		payload = raw_payload :: { [string]: any }
	elseif type(raw_payload) == "string" and raw_payload ~= "" then
		payload = { label = raw_payload }
	elseif type(raw_payload) == "number" then
		payload = { percent = raw_payload }
	end

	local icon_name = if type(payload.icon) == "string" and payload.icon ~= ""
		then payload.icon
		else (default_icon or "")
	local explicit_glyph = if type(payload.glyph) == "string" then payload.glyph else ""
	local label_raw = payload.title or payload.label or payload.message
	local label = if type(label_raw) == "string" then label_raw else ""
	local progress_text_raw = payload.progress_text or payload.progressText
	local progress_text = if type(progress_text_raw) == "string" then progress_text_raw else ""

	local pct_num = parse_number(payload.percent)
	local has_progress = false
	local percent = 0

	if pct_num ~= nil then
		has_progress = true
		percent = math.clamp(math.floor(pct_num + 0.5), 0, 150)
	else
		local vol_num = parse_number(payload.volume)
		if vol_num ~= nil then
			has_progress = true
			local scaled = if vol_num <= 1.5 then vol_num * 100 else vol_num
			percent = math.clamp(math.floor(scaled + 0.5), 0, 150)
		else
			local val_num = parse_number(payload.value)
			if val_num ~= nil then
				local max_num = parse_number(payload.max) or 100
				if max_num <= 0 then
					max_num = 100
				end
				has_progress = true
				percent = math.clamp(math.floor((val_num * 100 / max_num) + 0.5), 0, 150)
			end
		end
	end

	local icon_key = string.lower(icon_name)
	local muted = if type(payload.muted) == "boolean" then payload.muted else is_muted_icon_key(icon_key)
	local glyph = resolve_glyph(icon_name, explicit_glyph, has_progress, percent, muted)

	local timeout_raw = parse_number(payload.timeout_ms)
	if timeout_raw == nil then
		timeout_raw = parse_number(payload.duration)
	end
	local timeout_ms = if timeout_raw ~= nil
		then math.max(0, math.floor(timeout_raw + 0.5))
		else state.config.timeout_ms

	cancel_dismiss_timer(state)

	local was_visible = state.visible
	state.icon_key = icon_key
	state.glyph = glyph
	state.label = label
	state.has_progress = has_progress
	state.percent = percent
	state.progress_text = progress_text
	state.muted = muted
	state.timeout_ms = timeout_ms
	state.visible = true

	if not was_visible then
		pcall(shell.ui.set_input_mode, "none")
		pcall(shell.ui.set_overlay, true)
	end

	if timeout_ms > 0 then
		local ok, tid = pcall(shell.timer.after_ms, timeout_ms, TOPIC_HIDE)
		if ok and type(tid) == "string" and tid ~= "" then
			state.timer_id = tid
		end
	end
end

local function extract_default_sink_reading(snap: any): (number?, boolean?)
	if type(snap) ~= "table" or type(snap.sinks) ~= "table" then
		return nil, nil
	end
	local target_id = if type(snap.default_sink_id) == "number" then math.floor(snap.default_sink_id) else nil
	local chosen: any = nil
	for _, s in ipairs(snap.sinks) do
		if type(s) == "table" then
			if target_id ~= nil and s.id == target_id then
				chosen = s
				break
			elseif s.is_default == true and chosen == nil then
				chosen = s
			end
		end
	end
	if chosen == nil then
		chosen = snap.sinks[1]
	end
	if type(chosen) ~= "table" then
		return nil, nil
	end
	local pct: number? = nil
	if type(chosen.volume_pct) == "number" then
		pct = math.clamp(math.floor(chosen.volume_pct + 0.5), 0, 150)
	elseif type(chosen.volume) == "number" then
		pct = math.clamp(math.floor(chosen.volume * 100 + 0.5), 0, 150)
	end
	return pct, chosen.muted == true
end

function M.init(ctx: InitCtx): OsdState
	pcall(shell.on, "osd.*")
	pcall(shell.pipewire.on_change)
	pcall(shell.ipc.register, "osd")
	pcall(shell.ui.set_input_mode, "none")

	local cfg = normalize_config(ctx.config, nil)
	local state: OsdState = {
		config = cfg,
		visible = false,
		icon_key = "",
		glyph = "󰕾",
		label = "",
		has_progress = false,
		percent = 0,
		progress_text = "",
		muted = false,
		timeout_ms = cfg.timeout_ms,
		timer_id = nil,
		audio_initialized = false,
		last_sink_pct = nil,
		last_sink_muted = nil,
	}

	local ok_pw, snap = pcall(shell.pipewire.audio_status)
	if ok_pw and type(snap) == "table" then
		local pct, muted = extract_default_sink_reading(snap)
		if pct ~= nil then
			state.last_sink_pct = pct
			state.last_sink_muted = muted
			state.audio_initialized = true
		end
	end

	return state
end

function M.on_config_changed(state: OsdState, new_config: JsonObject)
	state.config = normalize_config(new_config, state.config)
end

function M.on_action(state: OsdState, action_id: string, payload: JsonValue)
	if action_id == "dismiss" or action_id == "hide" then
		hide_osd(state)
	elseif action_id == "show" then
		show_osd(state, payload, nil)
	end
end

function M.on_event(state: OsdState, topic: string, payload: JsonValue): boolean?
	if topic == TOPIC_SHOW then
		show_osd(state, payload, nil)
		return true
	elseif topic == TOPIC_VOLUME then
		show_osd(state, payload, "volume")
		return true
	elseif topic == TOPIC_BRIGHTNESS then
		show_osd(state, payload, "brightness")
		return true
	elseif topic == TOPIC_CLOSE then
		hide_osd(state)
		return true
	elseif topic == TOPIC_HIDE then
		if type(payload) == "table" and type((payload :: any).timer_id) == "string" then
			if (payload :: any).timer_id ~= state.timer_id then
				return false
			end
			state.timer_id = nil
		end
		hide_osd(state)
		return true
	elseif topic == "pipewire.changed" then
		local pct, muted = extract_default_sink_reading(payload)
		if pct == nil then
			return false
		end
		if not state.audio_initialized then
			state.audio_initialized = true
			state.last_sink_pct = pct
			state.last_sink_muted = muted
			return false
		end
		if pct ~= state.last_sink_pct or muted ~= state.last_sink_muted then
			state.last_sink_pct = pct
			state.last_sink_muted = muted
			show_osd(state, {
				icon = "volume",
				label = if muted then "Muted" else "Volume",
				percent = pct,
				muted = muted == true,
			}, "volume")
			return true
		end
		return false
	end
	return false
end

function M.on_ipc(state: OsdState, action: string, args: { JsonValue }): JsonValue
	if action == "ping" then
		return { ok = true, pong = true }
	elseif action == "show" then
		show_osd(state, args[1], nil)
		return { ok = true, visible = state.visible }
	elseif action == "volume" then
		show_osd(state, args[1], "volume")
		return { ok = true, visible = state.visible }
	elseif action == "brightness" then
		show_osd(state, args[1], "brightness")
		return { ok = true, visible = state.visible }
	elseif action == "close" or action == "hide" then
		hide_osd(state)
		return { ok = true, visible = false }
	elseif action == "state" then
		return {
			visible = state.visible,
			icon = state.icon_key,
			glyph = state.glyph,
			label = state.label,
			has_progress = state.has_progress,
			percent = state.percent,
			progress_text = state.progress_text,
			muted = state.muted,
			timeout_ms = state.timeout_ms,
		}
	end
	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.destroy(state: OsdState)
	cancel_dismiss_timer(state)
end

function M.render_hud(state: OsdState, overlay_ctx: OverlayCtx): ViewNode?
	if not state.visible then
		return nil
	end

	local screen_w: number = if type(overlay_ctx.width) == "number" and overlay_ctx.width > 0
		then overlay_ctx.width
		else 1920
	local screen_h: number = if type(overlay_ctx.height) == "number" and overlay_ctx.height > 0
		then overlay_ctx.height
		else 1080
	local reduce_motion: boolean = overlay_ctx.reduce_motion == true

	local accent_or_muted = if state.muted then "muted" else "accent"
	local pill_children: { ViewNode } = {
		ui.text(state.glyph, {
			key = "osd-icon",
			color = if state.muted then "muted" else "popup.fg",
			font_size = 20,
		}),
	}

	if state.label ~= "" then
		table.insert(
			pill_children,
			ui.text(state.label, {
				key = "osd-label",
				color = if state.muted then "muted" else "popup.fg",
				font_size = 14,
				font_weight = "semibold",
				max_width = 240,
				ellipsize = true,
			})
		)
	end

	if state.has_progress then
		table.insert(
			pill_children,
			ui.progress({
				key = "osd-progress",
				fraction = math.clamp(state.percent / 100, 0, 1),
				width = 148,
				height = 6,
				color = accent_or_muted,
				track_color = "border",
				radius = 3,
			})
		)
		local readout = if state.progress_text ~= ""
			then state.progress_text
			else string.format("%d%%", state.percent)
		table.insert(
			pill_children,
			ui.text(readout, {
				key = "osd-percent",
				color = if state.muted then "muted" else "popup.fg",
				font_size = 13,
				font_weight = "semibold",
				min_width = 40,
				align = "right",
			})
		)
	end

	local pill_props: ContainerProps = {
		key = "osd-pill",
		bg = "popup.bg",
		border_color = if state.muted then "popup.border" else "accent",
		border_width = 2,
		radius = 16,
		padding = { v = 12, h = 18 },
		gap = 12,
		align = "center",
		surface_effects = "panel",
		motion = if reduce_motion then "none" else "snap",
		transition = if not reduce_motion
			then {
				opacity = 0.0,
				offset_y = 12,
				enter_spring = "snap",
				exit_spring = "snap",
			}
			else nil,
	}

	return ui.col({
		key = "osd-overlay-root",
		width = screen_w,
		height = screen_h,
		align = "center",
		justify = "end",
		padding = {
			bottom = state.config.bottom_margin,
			left = 16,
			right = 16,
		},
	}, {
		ui.spacer(),
		ui.row(pill_props, pill_children),
	})
end

return M
