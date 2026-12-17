--!strict
-- SPDX-License-Identifier: MIT

-- kylver.indicators/screen_recording.luau
-- Transient Screen Recording indicator wired to native `shell.capture` and `shell.pipewire`.
-- Overlays a high-contrast recording glyph on a reactive mic-level pulsing `ui.dot`.

export type RenderCtx = {
	vertical: boolean,
	reduce_motion: boolean,
	font_scale: number,
	bar_thickness: number,
}

export type SubState = {
	active: boolean,
	mic_active: boolean,
	mic_level: number, -- normalized 0..1 over -45..-15 dBFS
	mic_dbfs: number,
}

local DBFS_MIN = -45.0
local DBFS_MAX = -15.0

local M = {
	id = "screen_recording",
	glyph = "record",
	urgent = true,
	reveal_when_inactive = false,
	clickable = true,
}

local function normalize_dbfs(dbfs: number): number
	return math.clamp((dbfs - DBFS_MIN) / (DBFS_MAX - DBFS_MIN), 0, 1)
end

local function extract_recording(val: any): boolean?
	if type(val) == "boolean" then
		return val
	end
	if type(val) == "table" then
		if type(val.status) == "table" and type(val.status.recording) == "boolean" then
			return val.status.recording
		end
		if type(val.recording) == "boolean" then
			return val.recording
		end
	end
	return nil
end

local function apply_peak_payload(sub: SubState, peak: any): (boolean, boolean)
	if type(peak) == "number" then
		local prev_level = sub.mic_level
		local prev_active = sub.mic_active
		sub.mic_dbfs = peak
		sub.mic_level = normalize_dbfs(peak)
		sub.mic_active = sub.mic_level > 0
		return true, (sub.mic_level ~= prev_level or sub.mic_active ~= prev_active)
	end
	if type(peak) == "table" then
		local src = if type(peak.mic_peak) == "table" then peak.mic_peak else peak
		local has_peak = type(src.normalized) == "number"
			or type(src.dbfs) == "number"
			or type(src.active) == "boolean"
		if not has_peak then
			return false, false
		end
		local prev_level = sub.mic_level
		local prev_active = sub.mic_active
		if type(src.dbfs) == "number" then
			sub.mic_dbfs = src.dbfs
			sub.mic_level = if type(src.normalized) == "number"
				then math.clamp(src.normalized, 0, 1)
				else normalize_dbfs(src.dbfs)
		elseif type(src.normalized) == "number" then
			sub.mic_level = math.clamp(src.normalized, 0, 1)
		end
		if type(src.active) == "boolean" then
			sub.mic_active = src.active
		else
			sub.mic_active = sub.mic_level > 0
		end
		return true, (sub.mic_level ~= prev_level or sub.mic_active ~= prev_active)
	end
	return false, false
end

local function reset_mic(sub: SubState)
	sub.mic_active = false
	sub.mic_level = 0
	sub.mic_dbfs = -90.0
end

local function open_video_overlay()
	local opts: { mode: string? } = { mode = "video" }
	pcall(shell.capture.open_overlay, opts)
end

local function poll_mic_peak(sub: SubState): boolean
	if not sub.active then
		local changed = sub.mic_active or sub.mic_level ~= 0
		reset_mic(sub)
		return changed
	end
	local ok, peak: any = pcall(shell.pipewire.peak_level, nil)
	if ok and peak ~= nil then
		local _had_peak, changed = apply_peak_payload(sub, peak)
		return changed
	end
	return false
end

function M.init(): SubState
	local sub: SubState = {
		active = false,
		mic_active = false,
		mic_level = 0,
		mic_dbfs = -90.0,
	}
	pcall(shell.capture.on_change, nil)
	pcall(shell.pipewire.on_change, nil)
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local ok, status: any = pcall(shell.capture.status)
	if ok then
		local rec = extract_recording(status)
		sub.active = rec == true
	else
		sub.active = false
	end
	poll_mic_peak(sub)
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number, render_ctx: RenderCtx): ViewNode
	local payload: JsonObject = { id = M.id }
	local btn = ui.bar_icon_button({
		key = "indicator.screen_recording.btn",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		color = if sub.active then "bar.fg" else nil,
		opacity = opacity,
		tooltip = if sub.active then "Recording screen (click to stop)" else "Screen recording",
		on_press = ui.action("indicator_click", payload),
		on_secondary_press = ui.action("indicator_secondary_click", payload),
	})

	if not sub.active then
		return btn
	end

	local level = math.clamp(sub.mic_level, 0, 1)
	local slot = 24 * render_ctx.font_scale
	local thickness = render_ctx.bar_thickness
	local pulse_diameter = math.min((8 + level * 10) * render_ctx.font_scale, thickness)
	local pulse_opacity = if sub.mic_active or level > 0 then (0.25 + level * 0.55) else 0.2
	local dot_motion: SpringSpec = if render_ctx.reduce_motion then "none" else "snap"
	local along = (slot - pulse_diameter) / 2
	local across = (thickness - pulse_diameter) / 2

	-- Only the button participates in layout; the absolute pulse follows its center.
	return ui.stack({
		key = "indicator.screen_recording",
		-- The pulse is translucent, but the glyph must never blend into wallpaper.
		bg = "surface.opaque",
		radius = 6 * render_ctx.font_scale,
	}, {
		ui.dot({
			key = "indicator.screen_recording.mic_pulse",
			diameter = pulse_diameter,
			fill = "urgent.bg",
			opacity = pulse_opacity,
			motion = dot_motion,
			x = if render_ctx.vertical then across else along,
			y = if render_ctx.vertical then along else across,
		}),
		btn,
	})
end

function M.on_click(sub: SubState)
	if sub.active then
		pcall(shell.capture.record_stop)
		sub.active = false
		reset_mic(sub)
	else
		open_video_overlay()
	end
end

function M.on_secondary_click(_sub: SubState)
	open_video_overlay()
end

function M.on_event(sub: SubState, topic: string, payload: any): boolean
	if topic == "capture.changed" then
		local prev_active = sub.active
		local rec = extract_recording(payload)
		if rec ~= nil then
			sub.active = rec
		else
			M.refresh(sub)
			return true
		end
		local mic_changed = poll_mic_peak(sub)
		return sub.active ~= prev_active or mic_changed
	elseif topic == "pipewire.changed" then
		if not sub.active then
			return false
		end
		if payload ~= nil then
			local had_peak, changed = apply_peak_payload(sub, payload)
			if had_peak then
				return changed
			end
		end
		return poll_mic_peak(sub)
	end
	return false
end

function M.on_ipc(sub: SubState, action: string, _args: { JsonValue }): JsonValue
	if action == "stop" or action == "off" or action == "disable" then
		if sub.active then
			pcall(shell.capture.record_stop)
			sub.active = false
			reset_mic(sub)
		end
	elseif action == "on" or action == "open" or action == "enable" then
		open_video_overlay()
	elseif action == "toggle" then
		M.on_click(sub)
	elseif action == "refresh" then
		M.refresh(sub)
	elseif action ~= "status" then
		local err: JsonObject = {
			ok = false,
			error = "unknown screen_recording action: " .. tostring(action),
		}
		return err
	end
	local out: JsonObject = {
		ok = true,
		recording = sub.active,
		active = sub.active,
		mic_active = sub.mic_active,
		mic_level = sub.mic_level,
	}
	return out
end

return M
