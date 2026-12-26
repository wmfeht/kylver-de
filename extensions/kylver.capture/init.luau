--!strict
-- SPDX-License-Identifier: MIT

-- kylver.capture
-- Native Kylver screen & video capture bar widget + quick-controls popup panel.
--
-- Features:
-- - Idle status bar camera icon opening the capture quick-actions & recent captures popup.
-- - Active recording pill with urgent red tint, live PipeWire microphone peak circle
--   (adapted from Omarchy/RuneShell's screen_recording indicator), monospace `REC MM:SS`
--   elapsed timer (1s timer active ONLY while recording), and 1-click Stop Recording.
-- - Popup panel with live status hero, quick actions (Open Capture Overlay, Full Screen
--   Screenshot, Start/Stop Recording, Audio/FPS toggles), and Recent Captures list.

local EXT_ID = "kylver.capture"
local REC_GLYPH = "󰻂"
local CAMERA_GLYPH = "󰄀"
local TICK_TOPIC = "capture.elapsed_tick"

type RecentEntry = {
	kind: string,
	path: string,
	filename: string,
	width: number,
	height: number,
	duration_ms: number?,
}

type CaptureState = {
	config: { [string]: any },
	recording: boolean,
	encoder: string,
	audio: string,
	fps: number,
	include_cursor: boolean,
	region: { number }?,
	output_path: string?,
	elapsed_ms: number,
	frames_written: number,
	mic_level: number,
	recent: { RecentEntry },
	quick_audio: string,
	quick_fps: number,
	tick_timer_id: string?,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	destroyed: boolean,
}

local M = {}

local function mic_level(peak: any): number
	if type(peak) ~= "table" or peak.active == false then
		return 0
	end
	if type(peak.normalized) == "number" then
		return math.clamp(peak.normalized, 0, 1)
	end
	if type(peak.dbfs) == "number" then
		-- Match the service's -45..-15 dBFS curve for dBFS-only updates.
		return math.clamp((peak.dbfs + 45) / 30, 0, 1)
	end
	return 0
end

local function recording_mic(state: CaptureState): boolean
	return state.recording and (state.audio == "mic" or state.audio == "both")
end

local function normalize_audio(raw: any): string
	if type(raw) ~= "string" then
		return "none"
	end
	local lower = string.lower(raw)
	if lower == "system" or lower == "mic" or lower == "both" then
		return lower
	end
	return "none"
end

local function audio_label(mode: string): string
	if mode == "system" then
		return "System audio"
	elseif mode == "mic" then
		return "Microphone"
	elseif mode == "both" then
		return "System + Microphone"
	end
	return "No audio"
end

local function next_audio_mode(mode: string): string
	if mode == "none" then
		return "system"
	elseif mode == "system" then
		return "mic"
	elseif mode == "mic" then
		return "both"
	end
	return "none"
end

local function format_mmss(ms: number): string
	local total_sec = math.max(0, math.floor(ms / 1000))
	local mins = math.floor(total_sec / 60)
	local secs = total_sec % 60
	return string.format("%02d:%02d", mins, secs)
end

local function normalize_recent(raw_list: any): { RecentEntry }
	local out: { RecentEntry } = {}
	if type(raw_list) ~= "table" then
		return out
	end
	for _, item in ipairs(raw_list :: { any }) do
		if type(item) == "table" and type(item.path) == "string" then
			table.insert(out, {
				kind = if type(item.kind) == "string" then item.kind else "screenshot",
				path = item.path,
				filename = if type(item.filename) == "string" and item.filename ~= ""
					then item.filename
					else item.path,
				width = if type(item.width) == "number" then math.floor(item.width) else 0,
				height = if type(item.height) == "number" then math.floor(item.height) else 0,
				duration_ms = if type(item.duration_ms) == "number" then item.duration_ms else nil,
			})
		end
	end
	return out
end

local function sync_recording_timer(state: CaptureState)
	if state.recording then
		if state.tick_timer_id == nil then
			local ok, tid = pcall(shell.timer.every_ms, 1000, TICK_TOPIC, nil)
			if ok and type(tid) == "string" then
				state.tick_timer_id = tid
			end
		end
	else
		if state.tick_timer_id ~= nil then
			pcall(shell.timer.cancel, state.tick_timer_id)
			state.tick_timer_id = nil
		end
	end
end

local function apply_capture_payload(state: CaptureState, payload: any): boolean
	if type(payload) ~= "table" then
		return false
	end
	local status = if type(payload.status) == "table" then payload.status else payload
	local was_recording = state.recording
	local had_mic = recording_mic(state)
	state.recording = status.recording == true
	state.encoder = if type(status.encoder) == "string" then status.encoder else ""
	state.audio = normalize_audio(status.audio)
	state.fps = if type(status.fps) == "number" and status.fps > 0 then math.floor(status.fps) else 60
	state.include_cursor = status.include_cursor ~= false
	state.output_path = if type(status.output_path) == "string" and status.output_path ~= ""
		then status.output_path
		else nil
	state.elapsed_ms = if type(status.elapsed_ms) == "number" then status.elapsed_ms else 0
	state.frames_written = if type(status.frames_written) == "number" then status.frames_written else 0
	if type(status.region) == "table" and #status.region == 4 then
		state.region = status.region
	else
		state.region = nil
	end
	if type(payload.recent) == "table" then
		state.recent = normalize_recent(payload.recent)
	end

	if state.recording ~= was_recording then
		sync_recording_timer(state)
	end
	if not recording_mic(state) then
		state.mic_level = 0
	elseif not had_mic then
		local ok, peak = pcall(shell.pipewire.peak_level, nil)
		state.mic_level = if ok then mic_level(peak) else 0
	end
	return true
end

local function refresh_capture_status(state: CaptureState): boolean
	local ok, data = pcall(shell.capture.status)
	if ok and type(data) == "table" then
		return apply_capture_payload(state, data)
	end
	return false
end

function M.init(ctx: InitCtx): CaptureState
	local cfg = ctx.config or {}
	local state: CaptureState = {
		config = cfg,
		recording = false,
		encoder = "",
		audio = "none",
		fps = 60,
		include_cursor = cfg.include_cursor ~= false,
		region = nil,
		output_path = nil,
		elapsed_ms = 0,
		frames_written = 0,
		mic_level = 0.0,
		recent = {},
		quick_audio = normalize_audio(cfg.default_audio),
		quick_fps = if type(cfg.default_fps) == "number" and cfg.default_fps >= 15
			then math.floor(cfg.default_fps)
			else 60,
		tick_timer_id = nil,
		panel_open = false,
		panel_open_by_monitor = {},
		destroyed = false,
	}

	pcall(shell.capture.on_change, nil)
	pcall(shell.capture.on_event, nil)
	pcall(shell.pipewire.on_change, nil)
	pcall(shell.ipc.register, EXT_ID, nil)
	refresh_capture_status(state)
	return state
end

function M.render_bar(state: CaptureState, monitor_ctx: MonitorCtx): ViewNode?
	if state.destroyed then
		return nil
	end

	local mon = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else "primary"
	state.panel_open_by_monitor[mon] = monitor_ctx.panel_open == true
	local active_on_monitor = monitor_ctx.panel_open == true

	local is_vertical = monitor_ctx.vertical == true
	local thickness = if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
		then monitor_ctx.bar_thickness
		else 30
	local font_scale = if type(monitor_ctx.font_scale) == "number" and monitor_ctx.font_scale > 0
		then monitor_ctx.font_scale
		else 1.0
	local avail_span = (monitor_ctx :: any).available_bar_span
	local compact_recording = (not is_vertical)
		and type(avail_span) == "number"
		and avail_span < 128 * font_scale

	local shot_btn = ui.bar_icon_button({
		key = "capture_shot_btn",
		glyph = CAMERA_GLYPH,
		slot = "icon",
		active = active_on_monitor,
		tooltip = "Screenshot Overlay (Print / Mod+Shift+S)\nLeft-click: select area · Right-click: Capture panel",
		on_press = "open_overlay_screenshot",
		on_secondary_press = ui.action("toggle_panel", { monitor = mon }),
	})

	if state.recording then
		local total_sec = math.max(0, math.floor(state.elapsed_ms / 1000))
		local mins = math.floor(total_sec / 60)
		local secs = total_sec % 60
		local elapsed = format_mmss(state.elapsed_ms)
		local stop_label = "Stop Recording, " .. elapsed .. " elapsed"
		local mic_opacity = if recording_mic(state) then 0.28 + state.mic_level * 0.55 else 0.35
		local rec_tooltip = string.format(
			"Recording (%s · %d FPS)\nLeft-click to stop · Right-click for Capture panel",
			if state.encoder ~= "" then state.encoder else "H.264",
			state.fps
		)

		if is_vertical then
			local meter_size = 14.0
			local mic_diameter = 8.0 + state.mic_level * 6.0
			local halo_offset = (meter_size - mic_diameter) / 2.0

			local v_indicator = ui.stack({
				key = "capture_rec_meter",
				width = meter_size,
				height = meter_size,
				align = "center",
				justify = "center",
			}, {
				ui.dot({
					key = "capture_rec_halo",
					diameter = mic_diameter,
					fill = "status.danger",
					opacity = mic_opacity,
					x = halo_offset,
					y = halo_offset,
				}),
				ui.text(REC_GLYPH, {
					key = "capture_rec_glyph",
					font_size = 10,
					color = "status.danger",
				}),
			})

			local v_pill_w = math.max(24, thickness - 4)
			local v_rec_pill = ui.box({
				key = "capture_rec_pill",
				a11y_label = stop_label,
				width = v_pill_w,
				padding = { v = 4, h = 2 },
				align = "center",
				justify = "center",
				radius = 8,
				bg = "status.danger.bg",
				border_width = 1,
				border_color = "status.danger",
				tooltip = rec_tooltip,
				on_press = "stop_recording",
				on_secondary_press = ui.action("toggle_panel", { monitor = mon }),
			}, {
				ui.col({
					key = "capture_rec_col",
					align = "center",
					gap = 1,
				}, {
					v_indicator,
					ui.text(string.format("%02d", mins), {
						key = "capture_rec_timer_min",
						font_size = 9,
						font_weight = "semibold",
						font_family = "mono",
						color = "text.strong",
					}),
					ui.text(string.format("%02d", secs), {
						key = "capture_rec_timer_sec",
						font_size = 9,
						font_weight = "semibold",
						font_family = "mono",
						color = "text.strong",
					}),
				}),
			})

			return ui.col({
				key = "capture_bar_group",
				align = "center",
				gap = 4,
			}, {
				shot_btn,
				v_rec_pill,
			})
		end

		local meter_size = 16.0
		local mic_diameter = 8.0 + state.mic_level * 8.0
		local halo_offset = (meter_size - mic_diameter) / 2.0

		local indicator_dot = ui.stack({
			key = "capture_rec_meter",
			width = meter_size,
			height = meter_size,
			align = "center",
			justify = "center",
		}, {
			ui.dot({
				key = "capture_rec_halo",
				diameter = mic_diameter,
				fill = "status.danger",
				opacity = mic_opacity,
				x = halo_offset,
				y = halo_offset,
			}),
			ui.text(REC_GLYPH, {
				key = "capture_rec_glyph",
				font_size = 11,
				color = "status.danger",
			}),
		})

		local rec_pill = ui.box({
			key = "capture_rec_pill",
			a11y_label = stop_label,
			height = 24,
			padding = { v = 0, h = if compact_recording then 6 else 8 },
			align = "center",
			justify = "center",
			radius = 999,
			bg = "status.danger.bg",
			border_width = 1,
			border_color = "status.danger",
			tooltip = rec_tooltip,
			on_press = "stop_recording",
			on_secondary_press = ui.action("toggle_panel", { monitor = mon }),
		}, {
			ui.row({
				key = "capture_rec_row",
				align = "center",
				gap = 4,
			}, {
				indicator_dot,
				ui.text(if compact_recording then elapsed else "REC " .. elapsed, {
					key = "capture_rec_timer",
					font_size = 11,
					font_weight = "semibold",
					font_family = "mono",
					color = "text.strong",
				}),
			}),
		})

		if compact_recording then
			return ui.row({
				key = "capture_bar_group",
				align = "center",
			}, {
				rec_pill,
			})
		end

		return ui.row({
			key = "capture_bar_group",
			align = "center",
			gap = 4,
		}, {
			shot_btn,
			rec_pill,
		})
	end

	local rec_btn = ui.bar_icon_button({
		key = "capture_rec_btn",
		glyph = REC_GLYPH,
		slot = "icon",
		active = false,
		tooltip = "Record Video (Mod+Shift+R)\nLeft-click: open Video overlay · Middle-click: quick record screen · Right-click: Capture panel",
		on_press = "open_overlay_video",
		on_middle_press = "toggle_record_screen",
		on_secondary_press = ui.action("toggle_panel", { monitor = mon }),
	})

	if is_vertical then
		return ui.col({
			key = "capture_bar_group",
			align = "center",
			gap = 2,
		}, {
			shot_btn,
			rec_btn,
		})
	end

	return ui.row({
		key = "capture_bar_group",
		align = "center",
		gap = 2,
	}, {
		shot_btn,
		rec_btn,
	})
end

function M.render_panel(state: CaptureState, panel_ctx: PanelCtx): ViewNode?
	if state.destroyed then
		return nil
	end

	local panel_w = if type(panel_ctx.width) == "number" and panel_ctx.width > 0
		then panel_ctx.width
		else 330
	local row_w = panel_w

	local children: { ViewNode } = {}

	-- Header
	table.insert(
		children,
		ui.row({
			key = "capture_panel_header",
			width = row_w,
			align = "center",
			gap = 8,
		}, {
			ui.text("Screen & Video Capture", {
				font_size = 13,
				font_weight = "semibold",
				color = "text.strong",
			}),
			ui.spacer(),
			ui.button({
				key = "capture_open_folder_btn",
				label = "Folder",
				variant = "ghost",
				height = 24,
				tooltip = "Open captures folder",
				on_press = "open_folder",
			}),
		})
	)

	-- Active recording hero card (when recording)
	if state.recording then
		local dim_str = if state.region ~= nil
			then string.format("%d×%d", state.region[3], state.region[4])
			else "Full Screen"
		local meta = string.format(
			"%s · %d FPS · %s",
			dim_str,
			state.fps,
			if state.encoder ~= "" then state.encoder else "H.264"
		)
		local hero_inner_w = row_w - 24

		table.insert(
			children,
			ui.box({
				key = "capture_active_hero",
				width = row_w,
				padding = 12,
				radius = 10,
				bg = "status.danger.bg",
				border_width = 1,
				border_color = "status.danger",
			}, {
				ui.col({ width = hero_inner_w, gap = 8 }, {
					ui.row({ width = hero_inner_w, align = "center", gap = 8 }, {
						ui.dot({ diameter = 8, fill = "status.danger" }),
						ui.text("Recording  " .. format_mmss(state.elapsed_ms), {
							font_size = 13,
							font_weight = "semibold",
							font_family = "mono",
							color = "text.strong",
						}),
						ui.spacer(),
						ui.text(audio_label(state.audio), {
							key = "capture_active_audio",
							font_size = 11,
							font_weight = "medium",
							color = "text.strong",
						}),
					}),
					ui.text(meta, {
						font_size = 11,
						color = "text.base",
						ellipsize = true,
					}),
					ui.button({
						key = "capture_stop_btn",
						label = "Stop Recording",
						variant = "danger",
						width = hero_inner_w,
						height = 32,
						justify = "center",
						on_press = "stop_recording",
					}),
				}),
			})
		)
	end

	-- Quick Actions
	local half_w = math.floor((row_w - 8) / 2)
	local half_w_right = row_w - 8 - half_w
	table.insert(children, ui.separator({ width = row_w }))
	table.insert(
		children,
		ui.section_header({
			width = row_w,
			title = "Quick Capture",
		})
	)
	table.insert(
		children,
		ui.row({
			key = "capture_quick_row_1",
			width = row_w,
			gap = 8,
		}, {
			ui.button({
				key = "capture_btn_overlay",
				label = "Select Area",
				variant = "default",
				bg = "accent.bg",
				border_color = "border.accent",
				width = half_w,
				height = 32,
				justify = "center",
				tooltip = "Open interactive region/window capture overlay (Print)",
				on_press = "open_overlay_screenshot",
			}),
			ui.button({
				key = "capture_btn_fullscreen",
				label = "Full Screenshot",
				variant = "default",
				width = half_w_right,
				height = 32,
				justify = "center",
				tooltip = "Capture the entire screen immediately and copy PNG to clipboard",
				on_press = "screenshot_fullscreen",
			}),
		})
	)

	table.insert(
		children,
		ui.row({
			key = "capture_quick_row_2",
			width = row_w,
			gap = 8,
		}, {
			ui.button({
				key = "capture_btn_record_overlay",
				label = "Record Area",
				variant = "default",
				width = half_w,
				height = 30,
				justify = "center",
				disabled = state.recording,
				tooltip = if state.recording
					then "Stop recording to select another area"
					else "Open video capture overlay",
				on_press = if state.recording then nil else "open_overlay_video",
			}),
			ui.button({
				key = "capture_btn_record_screen",
				label = "Record Screen",
				variant = "default",
				width = half_w_right,
				height = 30,
				justify = "center",
				disabled = state.recording,
				tooltip = if state.recording
					then "Stop recording to start a new screen recording"
					else "Start full-screen recording (Mod+Shift+R)",
				on_press = if state.recording then nil else "toggle_record_screen",
			}),
		})
	)

	table.insert(children, ui.separator({ width = row_w }))
	table.insert(
		children,
		ui.col({
			key = "capture_next_recording_group",
			width = row_w,
			gap = 8,
		}, {
			ui.section_header({
				key = "capture_next_recording_header",
				width = row_w,
				title = "Next recording",
			}),
			ui.row({
				key = "capture_opts_row",
				width = row_w,
				gap = 8,
			}, {
				ui.button({
					key = "capture_opt_audio",
					label = "Audio: " .. audio_label(state.quick_audio),
					variant = "pill",
					flex = 1,
					min_width = 0,
					height = 26,
					tooltip = "Cycle audio source for the next recording (No audio / System audio / Microphone / System + Microphone)",
					on_press = "cycle_quick_audio",
				}),
				ui.button({
					key = "capture_opt_fps",
					label = string.format("%d FPS", state.quick_fps),
					variant = "pill",
					height = 26,
					tooltip = "Toggle frame rate for the next recording between 60 FPS and 30 FPS",
					on_press = "toggle_quick_fps",
				}),
			}),
		})
	)

	-- Recent captures
	table.insert(children, ui.separator({ width = row_w }))
	table.insert(
		children,
		ui.section_header({
			width = row_w,
			title = "Recent Captures",
			trailing = ui.text(tostring(#state.recent), {
				font_size = 11,
				color = "text.muted",
			}),
		})
	)

	if #state.recent == 0 then
		table.insert(
			children,
			ui.box({
				key = "capture_recent_empty_box",
				width = row_w,
				padding = { v = 10, h = 8 },
				align = "center",
				justify = "center",
			}, {
				ui.text("No screenshots or recordings saved in this session yet.", {
					key = "capture_recent_empty",
					font_size = 11,
					color = "text.muted",
				}),
			})
		)
	else
		local max_show = math.min(#state.recent, 6)
		local recent_rows: { ViewNode } = {}
		for i = 1, max_show do
			local item = state.recent[i]
			local is_video = item.kind == "recording"
			local badge = if is_video then "MP4" else "PNG"
			local sub = if item.duration_ms ~= nil
				then string.format("%d×%d · %s", item.width, item.height, format_mmss(item.duration_ms))
				else string.format("%d×%d", item.width, item.height)
			table.insert(
				recent_rows,
				ui.row({
					key = "capture_recent_" .. tostring(i),
					width = row_w,
					align = "center",
					gap = 8,
					padding = { v = 6, h = 8 },
					radius = 6,
					bg = "surface.raised",
					hover_bg = "bg.hover",
					border_width = 1,
					border_color = "border.subtle",
					tooltip = item.path,
					on_press = ui.action("open_recent", { path = item.path }),
				}, {
					ui.box({
						padding = { v = 1, h = 5 },
						radius = 4,
						bg = if is_video then "accent.bg" else "fill.muted",
						align = "center",
						justify = "center",
					}, {
						ui.text(badge, {
							font_size = 9,
							font_weight = "semibold",
							font_family = "mono",
							color = "text.strong",
						}),
					}),
					ui.text(item.filename, {
						flex = 1,
						min_width = 0,
						font_size = 11,
						color = "text.base",
						ellipsize = true,
					}),
					ui.text(sub, {
						font_size = 10,
						font_family = "mono",
						color = "text.base",
					}),
				})
			)
		end
		table.insert(
			children,
			ui.col({
				key = "capture_recent_list",
				width = row_w,
				gap = 6,
			}, recent_rows)
		)
	end

	return ui.col({
		key = "capture_panel_root",
		width = panel_w,
		gap = 10,
	}, children)
end

local function open_overlay(mode: string)
	local opts: { mode: string? } = { mode = mode }
	pcall(shell.capture.open_overlay, opts)
end

function M.on_action(state: CaptureState, action_id: string, payload: JsonValue)
	if state.destroyed then
		return
	end
	local p: { [string]: any } = if type(payload) == "table" then payload :: { [string]: any } else {}

	if action_id == "toggle_panel" then
		state.panel_open = not state.panel_open
		refresh_capture_status(state)
		pcall(shell.ui.toggle_panel, EXT_ID, p.monitor)
	elseif action_id == "open_overlay_screenshot" then
		state.panel_open = false
		pcall(shell.ui.close_panel, EXT_ID)
		open_overlay("screenshot")
	elseif action_id == "open_overlay_video" and not state.recording then
		state.panel_open = false
		pcall(shell.ui.close_panel, EXT_ID)
		open_overlay("video")
	elseif action_id == "screenshot_fullscreen" then
		state.panel_open = false
		pcall(shell.ui.close_panel, EXT_ID)
		local opts: ScreenshotOptions = {
			target = { kind = "full-screen" },
			include_cursor = false,
			copy_to_clipboard = true,
		}
		pcall(shell.capture.screenshot, opts)
	elseif action_id == "stop_recording" then
		pcall(shell.capture.record_stop)
	elseif action_id == "toggle_record_screen" then
		state.panel_open = false
		pcall(shell.ui.close_panel, EXT_ID)
		if state.recording then
			pcall(shell.capture.record_stop)
		else
			local opts: RecordingStartOptions = {
				target = { kind = "full-screen" },
				include_cursor = state.include_cursor,
				audio = state.quick_audio,
				fps = state.quick_fps,
			}
			pcall(shell.capture.record_start, opts)
		end
	elseif action_id == "cycle_quick_audio" then
		state.quick_audio = next_audio_mode(state.quick_audio)
	elseif action_id == "toggle_quick_fps" then
		state.quick_fps = if state.quick_fps >= 60 then 30 else 60
	elseif action_id == "open_recent" then
		if type(p.path) == "string" and p.path ~= "" then
			local opts: { path: string } = { path = p.path }
			pcall(shell.capture.open_path, opts)
		end
	elseif action_id == "open_folder" then
		local first = state.recent[1]
		if first ~= nil then
			local opts: { path: string? } = { path = first.path }
			pcall(shell.capture.open_folder, opts)
		else
			pcall(shell.capture.open_folder, nil)
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then tostring(p.key or "") else tostring(payload or "")
		if key == "Escape" then
			state.panel_open = false
			pcall(shell.ui.close_panel, EXT_ID)
		end
	end
end

local function json_field(value: JsonValue, key: string): JsonValue
	return if type(value) == "table" then value[key] else nil
end

function M.on_event(state: CaptureState, topic: string, payload: JsonValue): boolean
	if state.destroyed then
		return false
	end
	if topic == "capture.changed" or topic == "capture.event" then
		if json_field(payload, "status") ~= nil or json_field(payload, "recording") ~= nil then
			return apply_capture_payload(state, payload)
		end
		return refresh_capture_status(state)
	elseif topic == TICK_TOPIC then
		if state.recording then
			state.elapsed_ms = state.elapsed_ms + 1000
			return true
		end
		sync_recording_timer(state)
		return false
	elseif topic == "pipewire.changed" and recording_mic(state) then
		local level = mic_level(json_field(payload, "mic_peak"))
		if level ~= state.mic_level and (level == 0 or math.abs(level - state.mic_level) >= 0.03) then
			state.mic_level = level
			return true
		end
	end
	return false
end

function M.on_ipc(state: CaptureState, action: string, _args: { JsonValue }): JsonValue
	if state.destroyed then
		return { ok = false, error = "extension destroyed" }
	end
	if action == "toggle" then
		state.panel_open = not state.panel_open
		refresh_capture_status(state)
		pcall(shell.ui.toggle_panel, EXT_ID, nil)
		return { ok = true, open = state.panel_open }
	elseif action == "overlay" then
		open_overlay("screenshot")
		return { ok = true }
	elseif action == "status" then
		return {
			recording = state.recording,
			elapsed_ms = state.elapsed_ms,
			fps = state.fps,
			audio = state.audio,
			encoder = state.encoder,
			recent_count = #state.recent,
		}
	end
	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: CaptureState, new_config: JsonObject)
	state.config = new_config or {}
	state.quick_audio = normalize_audio(state.config.default_audio)
	state.include_cursor = state.config.include_cursor ~= false
	if type(state.config.default_fps) == "number" and state.config.default_fps >= 15 then
		state.quick_fps = math.floor(state.config.default_fps)
	end
end

function M.destroy(state: CaptureState)
	state.destroyed = true
	if state.tick_timer_id ~= nil then
		pcall(shell.timer.cancel, state.tick_timer_id)
		state.tick_timer_id = nil
	end
end

return M
