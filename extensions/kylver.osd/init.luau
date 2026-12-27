--!strict
-- SPDX-License-Identifier: MIT

local TOPIC_SHOW = "osd.show"
local TOPIC_VOLUME = "osd.volume"
local TOPIC_BRIGHTNESS = "osd.brightness"
local TOPIC_CLOSE = "osd.close"
local TOPIC_HIDE = "osd.hide"

-- Match kylver_core::night_light::clamp_kelvin.
local NIGHT_LIGHT_MIN_K = 1700
local NIGHT_LIGHT_MAX_K = 6500
local SCREEN_MARGIN = 16
local PILL_PADDING = 18
local PILL_GAP = 12
local TRACK_MIN = 28
local TRACK_WIDTH = 148
local MUTED_CARD_WIDTH = 354
local MUTED_ICON_SIZE = 22

type OsdConfig = {
	timeout_ms: number,
	bottom_margin: number,
	show_volume: boolean,
	show_mic: boolean,
	show_brightness: boolean,
	show_kbd_brightness: boolean,
	show_kbd_layout: boolean,
	show_lock_keys: boolean,
	show_power_profile: boolean,
	show_night_light: boolean,
}

type DomainTracker = {
	hydrated: boolean,
	last_fingerprint: string?,
	was_available: boolean,
}

type DomainTrackers = {
	volume: DomainTracker,
	mic: DomainTracker,
	brightness: DomainTracker,
	kbd_brightness: DomainTracker,
	kbd_layout: DomainTracker,
	caps_lock: DomainTracker,
	num_lock: DomainTracker,
	power_profile: DomainTracker,
	night_light: DomainTracker,
}

type OsdState = {
	config: OsdConfig,
	visible: boolean,
	icon_key: string,
	glyph: string,
	explicit_glyph: boolean,
	label: string,
	has_progress: boolean,
	percent: number,
	progress_text: string,
	muted: boolean,
	timeout_ms: number,
	timer_id: string?,
	trackers: DomainTrackers,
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
	["caps-lock"] = "󰪛",
	["num-lock"] = "󰎠",
	["power-saver"] = "󰌪",
	["power-balanced"] = "󰾅",
	["power-performance"] = "󰓅",
	["power-profile"] = "󰾅",
	["night-light"] = "󰖔",
	["night_light"] = "󰖔",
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

local function new_tracker(): DomainTracker
	return {
		hydrated = false,
		last_fingerprint = nil,
		was_available = false,
	}
end

local function update_domain(tracker: DomainTracker, available: boolean, fingerprint: string): boolean
	if not available then
		tracker.was_available = false
		return false
	end
	if not tracker.hydrated or not tracker.was_available then
		tracker.hydrated = true
		tracker.was_available = true
		tracker.last_fingerprint = fingerprint
		return false
	end
	if tracker.last_fingerprint == fingerprint then
		return false
	end
	tracker.last_fingerprint = fingerprint
	return true
end

local function is_volume_icon_key(key: string): boolean
	return key == "volume"
		or key == "volume-low"
		or key == "volume-medium"
		or key == "volume-high"
		or key == "volume-muted"
		or key == "volume-mute"
		or key == "muted"
		or key == "mute"
end

local function is_mic_icon_key(key: string): boolean
	return key == "mic" or key == "microphone" or key == "mic-muted" or key == "mic-off"
end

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
		if muted then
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
	if lower == "brightness" then
		if has_progress and percent <= 33 then
			return "󰃞"
		elseif has_progress and percent <= 66 then
			return "󰃟"
		end
		return "󰃠"
	end
	local mapped = ICON_MAP[lower]
	if mapped ~= nil then
		return mapped
	end
	if icon_name ~= "" then
		return icon_name
	end
	if muted then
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

local function parse_bool(v: any, default_val: boolean): boolean
	if type(v) == "boolean" then
		return v
	end
	return default_val
end

local function normalize_config(raw: any, base: OsdConfig?): OsdConfig
	local cfg: { [string]: any } = if type(raw) == "table" then (raw :: { [string]: any }) else {}
	local b: OsdConfig = base
		or {
			timeout_ms = 1500,
			bottom_margin = 67,
			show_volume = true,
			show_mic = true,
			show_brightness = true,
			show_kbd_brightness = true,
			show_kbd_layout = true,
			show_lock_keys = true,
			show_power_profile = true,
			show_night_light = true,
		}
	local timeout_ms = parse_number(cfg.timeout_ms)
	local bottom_margin = parse_number(cfg.bottom_margin)
	return {
		timeout_ms = if timeout_ms ~= nil then math.clamp(math.floor(timeout_ms + 0.5), 0, 30000) else b.timeout_ms,
		bottom_margin = if bottom_margin ~= nil
			then math.clamp(math.floor(bottom_margin + 0.5), 0, 400)
			else b.bottom_margin,
		show_volume = parse_bool(cfg.show_volume, b.show_volume),
		show_mic = parse_bool(cfg.show_mic, b.show_mic),
		show_brightness = parse_bool(cfg.show_brightness, b.show_brightness),
		show_kbd_brightness = parse_bool(cfg.show_kbd_brightness, b.show_kbd_brightness),
		show_kbd_layout = parse_bool(cfg.show_kbd_layout, b.show_kbd_layout),
		show_lock_keys = parse_bool(cfg.show_lock_keys, b.show_lock_keys),
		show_power_profile = parse_bool(cfg.show_power_profile, b.show_power_profile),
		show_night_light = parse_bool(cfg.show_night_light, b.show_night_light),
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
		pcall(shell.ui.set_overlay, false, nil)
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
	if muted then
		local lower_label = string.lower(label)
		if is_volume_icon_key(icon_key) and (lower_label == "" or lower_label == "volume") then
			label = "Muted"
		elseif is_mic_icon_key(icon_key) and (lower_label == "" or lower_label == "microphone") then
			label = "Mic Muted"
		end
	end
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
	state.explicit_glyph = explicit_glyph ~= ""
	state.label = label
	state.has_progress = has_progress
	state.percent = percent
	state.progress_text = progress_text
	state.muted = muted
	state.timeout_ms = timeout_ms
	state.visible = true

	if not was_visible then
		pcall(shell.ui.set_input_mode, "none")
		pcall(shell.ui.set_overlay, true, nil)
	end

	if timeout_ms > 0 then
		local ok, tid = pcall(shell.timer.after_ms, timeout_ms, TOPIC_HIDE, nil)
		if ok and type(tid) == "string" and tid ~= "" then
			state.timer_id = tid
		end
	end
end

local function extract_audio_device_reading(list: any, default_id_raw: any): (number?, boolean?)
	if type(list) ~= "table" then
		return nil, nil
	end
	local target_id = if type(default_id_raw) == "number" then math.floor(default_id_raw) else nil
	local chosen: any = nil
	for _, dev in ipairs(list :: { any }) do
		if type(dev) == "table" then
			if target_id ~= nil and dev.id == target_id then
				chosen = dev
				break
			elseif dev.is_default == true and chosen == nil then
				chosen = dev
			end
		end
	end
	if chosen == nil then
		chosen = (list :: { any })[1]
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

local function extract_default_sink_reading(snap: any): (number?, boolean?)
	if type(snap) ~= "table" then
		return nil, nil
	end
	return extract_audio_device_reading((snap :: any).sinks, (snap :: any).default_sink_id)
end

local function extract_default_source_reading(snap: any): (number?, boolean?)
	if type(snap) ~= "table" then
		return nil, nil
	end
	return extract_audio_device_reading((snap :: any).sources, (snap :: any).default_source_id)
end

local function handle_pipewire_snapshot(state: OsdState, raw_snap: any, emit: boolean): boolean
	if type(raw_snap) ~= "table" then
		return false
	end
	local snap = raw_snap :: { [string]: any }
	if snap.available == false then
		update_domain(state.trackers.volume, false, "")
		update_domain(state.trackers.mic, false, "")
		return false
	end

	local showed = false
	if type(snap.sinks) == "table" then
		local sink_pct, sink_muted = extract_default_sink_reading(snap)
		if sink_pct ~= nil then
			local muted_bool = sink_muted == true
			local fp = string.format("%d:%d", sink_pct, if muted_bool then 1 else 0)
			if update_domain(state.trackers.volume, true, fp) and emit and state.config.show_volume then
				show_osd(state, {
					icon = "volume",
					label = if muted_bool then "Muted" else "Volume",
					percent = sink_pct,
					muted = muted_bool,
				}, "volume")
				showed = true
			end
		else
			update_domain(state.trackers.volume, false, "")
		end
	end

	if type(snap.sources) == "table" then
		local src_pct, src_muted = extract_default_source_reading(snap)
		if src_pct ~= nil then
			local muted_bool = src_muted == true
			local fp = string.format("%d:%d", src_pct, if muted_bool then 1 else 0)
			if update_domain(state.trackers.mic, true, fp) and emit and state.config.show_mic then
				show_osd(state, {
					icon = "mic",
					label = if muted_bool then "Mic Muted" else "Microphone",
					percent = src_pct,
					muted = muted_bool,
				}, "mic")
				showed = true
			end
		else
			update_domain(state.trackers.mic, false, "")
		end
	end

	return showed
end

local function handle_night_light_reading(
	state: OsdState,
	available: boolean,
	enabled: boolean,
	kelvin_raw: any,
	emit: boolean
): boolean
	if not available then
		update_domain(state.trackers.night_light, false, "")
		return false
	end
	local kelvin_num = parse_number(kelvin_raw)
	local kelvin = if kelvin_num ~= nil
		then math.clamp(math.floor(kelvin_num + 0.5), NIGHT_LIGHT_MIN_K, NIGHT_LIGHT_MAX_K)
		else 4000
	local fp = if enabled then string.format("on:%d", kelvin) else "off"
	if update_domain(state.trackers.night_light, true, fp) and emit and state.config.show_night_light then
		if enabled then
			local fraction = (kelvin - NIGHT_LIGHT_MIN_K) / (NIGHT_LIGHT_MAX_K - NIGHT_LIGHT_MIN_K)
			show_osd(state, {
				icon = "night-light",
				label = "Night Light",
				percent = fraction * 100,
				progress_text = string.format("%dK", kelvin),
				muted = false,
			}, "night-light")
		else
			show_osd(state, {
				icon = "night-light",
				label = "Night Light Off",
				muted = true,
			}, "night-light")
		end
		return true
	end
	return false
end

local function handle_monitor_snapshot(state: OsdState, raw_snap: any, emit: boolean): boolean
	if type(raw_snap) ~= "table" then
		return false
	end
	local snap = raw_snap :: { [string]: any }
	if snap.available == false then
		update_domain(state.trackers.brightness, false, "")
		update_domain(state.trackers.kbd_brightness, false, "")
		update_domain(state.trackers.night_light, false, "")
		return false
	end

	local showed = false
	if type(snap.display_backlight) == "table" then
		local db = snap.display_backlight :: { [string]: any }
		local pct_num = parse_number(db.percent)
		if db.available == true and pct_num ~= nil then
			local pct = math.clamp(math.floor(pct_num + 0.5), 1, 100)
			if update_domain(state.trackers.brightness, true, tostring(pct)) and emit and state.config.show_brightness then
				show_osd(state, {
					icon = "brightness",
					label = "Brightness",
					percent = pct,
					muted = false,
				}, "brightness")
				showed = true
			end
		else
			update_domain(state.trackers.brightness, false, "")
		end
	end

	if type(snap.kbd_backlight) == "table" then
		local kb = snap.kbd_backlight :: { [string]: any }
		local pct_num = parse_number(kb.percent)
		if kb.available == true and pct_num ~= nil then
			local pct = math.clamp(math.floor(pct_num + 0.5), 0, 100)
			if
				update_domain(state.trackers.kbd_brightness, true, tostring(pct))
				and emit
				and state.config.show_kbd_brightness
			then
				show_osd(state, {
					icon = "keyboard-brightness",
					label = "Keyboard",
					percent = pct,
					muted = false,
				}, "keyboard-brightness")
				showed = true
			end
		else
			update_domain(state.trackers.kbd_brightness, false, "")
		end
	end

	if snap.night_light_available == false then
		update_domain(state.trackers.night_light, false, "")
	elseif type(snap.night_light_enabled) == "boolean" then
		if handle_night_light_reading(state, true, snap.night_light_enabled, snap.night_light_kelvin, emit) then
			showed = true
		end
	end

	return showed
end

local function handle_kbd_layout(state: OsdState, raw_kb: any, available: boolean, emit: boolean): boolean
	if not available then
		update_domain(state.trackers.kbd_layout, false, "")
		return false
	end
	if type(raw_kb) ~= "table" then
		return false
	end
	local kb = raw_kb :: { [string]: any }
	if kb.available == false then
		update_domain(state.trackers.kbd_layout, false, "")
		return false
	end

	local short = if type(kb.active_short_code) == "string"
		then kb.active_short_code
		elseif type(kb.short) == "string" then kb.short
		else ""
	local name = if type(kb.active_name) == "string"
		then kb.active_name
		elseif type(kb.name) == "string" then kb.name
		else ""
	local idx = parse_number(kb.active_index)
	if idx == nil then
		idx = parse_number(kb.index)
	end

	if short == "" and name == "" and idx ~= nil and type(kb.layouts) == "table" then
		local target = math.floor(idx)
		local layouts = kb.layouts :: { any }
		local entry: any = layouts[target + 1]
		if type(entry) ~= "table" then
			for _, item in ipairs(layouts) do
				if type(item) == "table" and item.index == target then
					entry = item
					break
				end
			end
		end
		if type(entry) == "table" then
			if type(entry.short_code) == "string" then
				short = entry.short_code
			elseif type(entry.short) == "string" then
				short = entry.short
			end
			if type(entry.name) == "string" then
				name = entry.name
			end
		end
	end

	if short == "" and name == "" then
		update_domain(state.trackers.kbd_layout, false, "")
		return false
	end

	local fp = string.format("%s|%s|%s", if idx ~= nil then tostring(math.floor(idx)) else "", short, name)
	if update_domain(state.trackers.kbd_layout, true, fp) and emit and state.config.show_kbd_layout then
		local label: string
		if short ~= "" and name ~= "" and string.lower(short) ~= string.lower(name) then
			label = short .. " · " .. name
		elseif name ~= "" then
			label = name
		else
			label = short
		end
		show_osd(state, {
			icon = "keyboard",
			label = label,
			muted = false,
		}, "keyboard")
		return true
	end
	return false
end

local function handle_compositor_snapshot(state: OsdState, raw_snap: any, emit: boolean): boolean
	if type(raw_snap) ~= "table" then
		return false
	end
	local snap = raw_snap :: { [string]: any }
	if snap.connected == false or snap.shell_connected == false then
		update_domain(state.trackers.kbd_layout, false, "")
		update_domain(state.trackers.caps_lock, false, "")
		update_domain(state.trackers.num_lock, false, "")
		update_domain(state.trackers.night_light, false, "")
		return false
	end

	local showed = false
	local kb: any = nil
	if type(snap.input) == "table" and type((snap.input :: any).keyboard) == "table" then
		kb = (snap.input :: any).keyboard
	elseif type(snap.xkb_layout) == "table" then
		kb = snap.xkb_layout
	end
	if kb ~= nil then
		if handle_kbd_layout(state, kb, true, emit) then
			showed = true
		end
	end

	if type(snap.keyboard_locks) == "table" then
		local locks = snap.keyboard_locks :: { [string]: any }
		if type(locks.caps_lock) == "boolean" then
			local caps_on: boolean = locks.caps_lock
			if
				update_domain(state.trackers.caps_lock, true, if caps_on then "1" else "0")
				and emit
				and state.config.show_lock_keys
			then
				show_osd(state, {
					icon = "caps-lock",
					label = if caps_on then "Caps Lock On" else "Caps Lock Off",
					muted = not caps_on,
				}, "caps-lock")
				showed = true
			end
		end
		if type(locks.num_lock) == "boolean" then
			local num_on: boolean = locks.num_lock
			if
				update_domain(state.trackers.num_lock, true, if num_on then "1" else "0")
				and emit
				and state.config.show_lock_keys
			then
				show_osd(state, {
					icon = "num-lock",
					label = if num_on then "Num Lock On" else "Num Lock Off",
					muted = not num_on,
				}, "num-lock")
				showed = true
			end
		end
	end

	if type(snap.night_light) == "table" then
		local nl = snap.night_light :: { [string]: any }
		if nl.available == false then
			update_domain(state.trackers.night_light, false, "")
		elseif type(nl.enabled) == "boolean" then
			local nl_kelvin: any = if nl.enabled
				then (nl.effective_kelvin or nl.target_night_kelvin or nl.kelvin)
				else (nl.target_night_kelvin or nl.effective_kelvin or nl.kelvin)
			if handle_night_light_reading(state, true, nl.enabled, nl_kelvin, emit) then
				showed = true
			end
		end
	elseif type(snap.monitor) == "table" then
		local mon = snap.monitor :: { [string]: any }
		if type(mon.night_light_enabled) == "boolean" then
			if handle_night_light_reading(state, true, mon.night_light_enabled, mon.night_light_kelvin, emit) then
				showed = true
			end
		end
	end

	return showed
end

local function resolve_power_profile_display(profile: string): (string, string, string)
	local lower = string.lower(profile)
	if lower == "power-saver" then
		return "power-saver", "󰌪", "Power Saver"
	elseif lower == "balanced" then
		return "power-balanced", "󰾅", "Balanced"
	elseif lower == "performance" then
		return "power-performance", "󰓅", "Performance"
	end
	return "power-profile", "󰾅", profile
end

local function handle_power_snapshot(state: OsdState, raw_snap: any, emit: boolean): boolean
	if type(raw_snap) ~= "table" then
		return false
	end
	local snap = raw_snap :: { [string]: any }
	if snap.available == false then
		update_domain(state.trackers.power_profile, false, "")
		return false
	end

	local active: string? = nil
	local prof_available = true
	if type(snap.power_profiles) == "table" then
		local pp = snap.power_profiles :: { [string]: any }
		if pp.available == false then
			prof_available = false
		elseif type(pp.active_profile) == "string" and pp.active_profile ~= "" then
			active = pp.active_profile
		else
			prof_available = false
		end
	elseif type(snap.active_profile) == "string" and snap.active_profile ~= "" then
		active = snap.active_profile
	else
		return false
	end

	if not prof_available or active == nil then
		update_domain(state.trackers.power_profile, false, "")
		return false
	end

	local fp = string.lower(active)
	if update_domain(state.trackers.power_profile, true, fp) and emit and state.config.show_power_profile then
		local icon, glyph, label = resolve_power_profile_display(active)
		show_osd(state, {
			icon = icon,
			glyph = glyph,
			label = label,
			muted = false,
		}, icon)
		return true
	end
	return false
end

local function seed_display_brightness(state: OsdState, raw_info: any)
	if state.trackers.brightness.hydrated or type(raw_info) ~= "table" then
		return
	end
	local info = raw_info :: { [string]: any }
	local pct_num = parse_number(info.percent)
	if info.available == true and pct_num ~= nil then
		local pct = math.clamp(math.floor(pct_num + 0.5), 1, 100)
		update_domain(state.trackers.brightness, true, tostring(pct))
	end
end

local function seed_kbd_brightness(state: OsdState, raw_info: any)
	if state.trackers.kbd_brightness.hydrated or type(raw_info) ~= "table" then
		return
	end
	local info = raw_info :: { [string]: any }
	local pct_num = parse_number(info.percent)
	if info.available == true and pct_num ~= nil then
		local pct = math.clamp(math.floor(pct_num + 0.5), 0, 100)
		update_domain(state.trackers.kbd_brightness, true, tostring(pct))
	end
end

local function seed_night_light_info(state: OsdState, raw_info: any)
	if state.trackers.night_light.hydrated or type(raw_info) ~= "table" then
		return
	end
	local info = raw_info :: { [string]: any }
	if type(info.enabled) == "boolean" and info.available ~= false then
		local nl_kelvin: any = if info.enabled
			then (info.effective_kelvin or info.target_night_kelvin or info.kelvin)
			else (info.target_night_kelvin or info.effective_kelvin or info.kelvin)
		handle_night_light_reading(state, true, info.enabled, nl_kelvin, false)
	end
end

local function seed_compositor_and_monitor(state: OsdState, raw_comp: any): boolean
	if type(raw_comp) ~= "table" then
		return false
	end
	local cs = raw_comp :: { [string]: any }
	if cs.connected == false or cs.shell_connected == false then
		return false
	end
	if type(cs.monitor) == "table" then
		handle_monitor_snapshot(state, cs.monitor, false)
	end
	handle_compositor_snapshot(state, cs, false)
	return true
end

function M.init(ctx: InitCtx): OsdState
	pcall(shell.on, "osd.*", nil)
	pcall(shell.pipewire.on_change, nil)
	pcall(shell.on, "monitor.changed", nil)
	pcall(shell.compositor.on_change, nil)
	pcall(shell.on, "compositor.keyboard_layout_changed", nil)
	pcall(shell.power.on_change, nil)
	pcall(shell.ipc.register, "osd", nil)
	pcall(shell.ui.set_input_mode, "none")

	local cfg = normalize_config(ctx.config, nil)
	local state: OsdState = {
		config = cfg,
		visible = false,
		icon_key = "",
		glyph = "󰕾",
		explicit_glyph = false,
		label = "",
		has_progress = false,
		percent = 0,
		progress_text = "",
		muted = false,
		timeout_ms = cfg.timeout_ms,
		timer_id = nil,
		trackers = {
			volume = new_tracker(),
			mic = new_tracker(),
			brightness = new_tracker(),
			kbd_brightness = new_tracker(),
			kbd_layout = new_tracker(),
			caps_lock = new_tracker(),
			num_lock = new_tracker(),
			power_profile = new_tracker(),
			night_light = new_tracker(),
		},
	}

	-- Seed initial baselines synchronously without emitting startup OSD pills.
	local ok_pw, pw_snap = pcall(shell.pipewire.audio_status)
	if ok_pw then
		handle_pipewire_snapshot(state, pw_snap, false)
	end

	local ok_comp, comp_snap = pcall(shell.compositor.snapshot)
	local comp_connected = if ok_comp then seed_compositor_and_monitor(state, comp_snap) else false

	if
		comp_connected
		and (
			not state.trackers.brightness.hydrated
			or not state.trackers.kbd_brightness.hydrated
			or not state.trackers.night_light.hydrated
		)
	then
		local ok_mon, mon_snap = pcall(shell.monitor.snapshot)
		if ok_mon then
			handle_monitor_snapshot(state, mon_snap, false)
		end
	end

	if not state.trackers.brightness.hydrated then
		local ok_bri, bri_info = pcall(shell.compositor.brightness_get, nil)
		if ok_bri then
			seed_display_brightness(state, bri_info)
		end
	end

	if not state.trackers.kbd_brightness.hydrated then
		local ok_kbd, kbd_info = pcall(shell.compositor.kbd_brightness_get)
		if ok_kbd then
			seed_kbd_brightness(state, kbd_info)
		end
	end

	if comp_connected and not state.trackers.night_light.hydrated then
		local ok_nl, nl_info = pcall(shell.compositor.night_light_get)
		if ok_nl then
			seed_night_light_info(state, nl_info)
		end
	end

	local ok_pow, pow_snap = pcall(shell.power.state)
	if ok_pow then
		handle_power_snapshot(state, pow_snap, false)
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
		return handle_pipewire_snapshot(state, payload, true)
	elseif topic == "monitor.changed" then
		return handle_monitor_snapshot(state, payload, true)
	elseif topic == "compositor.changed" then
		return handle_compositor_snapshot(state, payload, true)
	elseif topic == "compositor.keyboard_layout_changed" then
		return handle_kbd_layout(state, payload, true, true)
	elseif topic == "power.changed" then
		return handle_power_snapshot(state, payload, true)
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

local function build_muted_icon(state: OsdState, icon_size: number, font_scale: number): ViewNode
	if not state.explicit_glyph then
		if is_volume_icon_key(state.icon_key) or state.icon_key == "" then
			return ui.icon({
				key = "osd-icon",
				name = "volume-x",
				size = icon_size,
				color = "text.strong",
			})
		elseif is_mic_icon_key(state.icon_key) then
			return ui.icon({
				key = "osd-icon",
				name = "mic-off",
				size = icon_size,
				color = "text.strong",
			})
		end
	end
	return ui.text(state.glyph, {
		key = "osd-icon",
		color = "text.strong",
		font_size = 18,
		width = math.min(20 * font_scale, icon_size),
		align = "center",
		ellipsize = true,
	})
end

local function render_muted_osd(
	state: OsdState,
	available: number,
	font_scale: number,
	reduce_motion: boolean
): ViewNode
	local card_width = math.min(available, MUTED_CARD_WIDTH * font_scale)
	local inner = math.max(0, card_width - 2 * PILL_PADDING)
	local saved_text = if state.progress_text ~= ""
		then state.progress_text
		else string.format("Saved: %d%%", state.percent)
	local icon_size = math.min(MUTED_ICON_SIZE * font_scale, inner)
	local header_gap = math.min(6 * font_scale, inner)
	local label_text = if state.label ~= "" then state.label else "Muted"
	local max_text_space = math.max(0, inner - icon_size - header_gap - PILL_GAP)

	local header_row = ui.row({
		width = inner,
		gap = PILL_GAP,
		align = "center",
	}, {
		ui.row({
			flex = 1,
			min_width = 0,
			gap = header_gap,
			align = "center",
		}, {
			build_muted_icon(state, icon_size, font_scale),
			ui.text(label_text, {
				key = "osd-label",
				color = "text.strong",
				font_size = 15,
				font_weight = "semibold",
				flex = 1,
				min_width = 0,
				max_width = max_text_space,
				ellipsize = true,
			}),
		}),
		ui.text(saved_text, {
			key = "osd-percent",
			color = "text.base",
			font_size = 13,
			font_weight = "normal",
			max_width = max_text_space,
			align = "right",
			ellipsize = true,
		}),
	})

	local track_row = ui.row({
		width = inner,
		align = "center",
	}, {
		ui.progress({
			key = "osd-progress",
			fraction = math.clamp(state.percent / 100, 0, 1),
			striped = true,
			flex = 1,
			min_width = 0,
			height = 6,
			color = "text.base",
			track_color = "border.base",
			radius = 3,
		}),
	})

	return ui.col({
		key = "osd-pill",
		width = card_width,
		max_width = available,
		bg = "popup.bg",
		border_color = "text.muted",
		border_width = 1,
		radius = 14,
		padding = { v = 15, h = PILL_PADDING },
		gap = 10,
		align = "stretch",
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
	}, {
		header_row,
		track_row,
	})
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
	local font_scale = math.clamp(overlay_ctx.font_scale, 0.5, 2.5)
	local available = math.max(0, screen_w - 2 * SCREEN_MARGIN)

	if state.has_progress and state.muted then
		return ui.col({
			key = "osd-overlay-root",
			width = screen_w,
			height = screen_h,
			align = "center",
			justify = "end",
			padding = {
				bottom = state.config.bottom_margin,
				left = SCREEN_MARGIN,
				right = SCREEN_MARGIN,
			},
		}, {
			ui.spacer(),
			render_muted_osd(state, available, font_scale, reduce_motion),
		})
	end

	local inner = math.max(0, available - 2 * PILL_PADDING)
	local icon_width = math.min(24 * font_scale, inner)
	local readout_width = math.min(
		(if state.progress_text == "" then 40 else 48) * font_scale,
		math.max(0, inner - PILL_GAP - TRACK_MIN)
	)
	local label_space = inner - icon_width - PILL_GAP
	local meter_width: number? = nil
	local compact = false
	if state.has_progress then
		-- Size for an 80 px label at normal scale, then let the track flex to
		-- the actual label. Only ellipsize once the track reaches its minimum.
		local fixed = 2 * PILL_PADDING + 3 * PILL_GAP + icon_width + readout_width
		meter_width = math.min(available, fixed + 80 * font_scale + TRACK_WIDTH)
		local inline_space = meter_width - fixed - TRACK_MIN
		-- Keep large type legible by moving the meter below the title when
		-- there isn't room for even an ellipsis beside the minimum track.
		compact = inline_space < 14 * font_scale
		if not compact then
			label_space = inline_space
		end
	end

	local is_overamp = state.has_progress and state.percent > 100 and not state.muted
	local bar_color = if state.muted then "muted" elseif is_overamp then "warning" else "accent"
	local pill_border = if state.muted then "popup.border" elseif is_overamp then "warning" else "accent"

	local pill_children: { ViewNode } = {
		ui.text(state.glyph, {
			key = "osd-icon",
			color = if state.muted then "muted" else "popup.fg",
			font_size = 20,
			width = icon_width,
			align = "center",
			ellipsize = true,
		}),
	}

	if state.label ~= "" and label_space > 0 then
		table.insert(
			pill_children,
			ui.text(state.label, {
				key = "osd-label",
				color = if state.muted then "muted" else "popup.fg",
				font_size = 14,
				font_weight = "semibold",
				max_width = math.clamp(label_space, 0, 240),
				ellipsize = true,
			})
		)
	end

	local meter_children: { ViewNode } = if compact then {} else pill_children
	if state.has_progress then
		table.insert(
			meter_children,
			ui.progress({
				key = "osd-progress",
				fraction = math.clamp(state.percent / 100, 0, 1),
				flex = 1,
				min_width = 0,
				height = 6,
				color = bar_color,
				track_color = "border",
				radius = 3,
			})
		)
		local readout = if state.progress_text ~= ""
			then state.progress_text
			else string.format("%d%%", state.percent)
		table.insert(
			meter_children,
			ui.text(readout, {
				key = "osd-percent",
				color = if state.muted then "muted" else "popup.fg",
				font_size = 13,
				font_weight = "semibold",
				width = readout_width,
				align = "right",
				ellipsize = true,
			})
		)
	end

	local pill_props: ContainerProps = {
		key = "osd-pill",
		width = meter_width,
		max_width = available,
		bg = "popup.bg",
		border_color = pill_border,
		border_width = 2,
		radius = 16,
		padding = { v = 12, h = PILL_PADDING },
		gap = PILL_GAP,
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

	local pill: ViewNode
	if compact then
		local line: ContainerProps = { width = inner, gap = PILL_GAP, align = "center" }
		pill = ui.col(pill_props, {
			ui.row(line, pill_children),
			ui.row(line, meter_children),
		})
	else
		pill = ui.row(pill_props, pill_children)
	end

	return ui.col({
		key = "osd-overlay-root",
		width = screen_w,
		height = screen_h,
		align = "center",
		justify = "end",
		padding = {
			bottom = state.config.bottom_margin,
			left = SCREEN_MARGIN,
			right = SCREEN_MARGIN,
		},
	}, {
		ui.spacer(),
		pill,
	})
end

return M
