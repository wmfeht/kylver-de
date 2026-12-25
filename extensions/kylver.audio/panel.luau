--!strict
-- SPDX-License-Identifier: MIT

-- kylver.audio/panel.luau
-- PipeWire volume bar indicator and mixer panel ViewNode builders.

export type AudioDeviceEntry = {
	id: number,
	name: string,
	description: string,
	volume: number,
	volume_pct: number,
	muted: boolean,
	is_default: boolean,
	active_port: string?,
	profile: string?,
	state: string,
}

export type AudioStreamEntry = {
	id: number,
	name: string,
	description: string,
	app_name: string?,
	direction: string,
	volume: number,
	volume_pct: number,
	muted: boolean,
	state: string,
}

export type AudioState = {
	config: { [string]: any },
	show_percentage: boolean,
	available: boolean,
	sinks: { AudioDeviceEntry },
	sources: { AudioDeviceEntry },
	streams: { AudioStreamEntry },
	default_sink_id: number?,
	default_source_id: number?,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	fingerprint: string,
	destroyed: boolean,
}

local Panel = {}

function Panel.default_sink(state: AudioState): AudioDeviceEntry?
	if state.default_sink_id ~= nil then
		for _, sink in ipairs(state.sinks) do
			if sink.id == state.default_sink_id then
				return sink
			end
		end
	end
	for _, sink in ipairs(state.sinks) do
		if sink.is_default then
			return sink
		end
	end
	return state.sinks[1]
end

function Panel.default_source(state: AudioState): AudioDeviceEntry?
	if state.default_source_id ~= nil then
		for _, src in ipairs(state.sources) do
			if src.id == state.default_source_id then
				return src
			end
		end
	end
	for _, src in ipairs(state.sources) do
		if src.is_default then
			return src
		end
	end
	return state.sources[1]
end

function Panel.device_label(dev: AudioDeviceEntry?): string
	if dev == nil then
		return "No device"
	end
	if type(dev.description) == "string" and dev.description ~= "" then
		return dev.description
	end
	if type(dev.name) == "string" and dev.name ~= "" then
		return dev.name
	end
	return "Audio Device " .. tostring(dev.id)
end

function Panel.stream_label(st: AudioStreamEntry): string
	if type(st.app_name) == "string" and st.app_name ~= "" then
		return st.app_name
	end
	if type(st.description) == "string" and st.description ~= "" then
		return st.description
	end
	if type(st.name) == "string" and st.name ~= "" then
		return st.name
	end
	return "Audio Stream " .. tostring(st.id)
end

function Panel.volume_pct(dev: (AudioDeviceEntry | AudioStreamEntry)?): number
	if dev == nil then
		return 0
	end
	if type(dev.volume_pct) == "number" then
		return math.clamp(math.floor(dev.volume_pct + 0.5), 0, 150)
	end
	if type(dev.volume) == "number" then
		return math.clamp(math.floor(dev.volume * 100 + 0.5), 0, 150)
	end
	return 0
end

function Panel.volume_glyph(pct: number, muted: boolean): string
	if muted then
		return "󰖁"
	end
	if pct < 33 then
		return "󰕿"
	elseif pct < 66 then
		return "󰖀"
	end
	return "󰕾"
end

local function connector_icon(info: string?): string?
	local haystack = string.lower(info or "")
	if
		string.find(haystack, "headphone", 1, true) ~= nil
		or string.find(haystack, "headset", 1, true) ~= nil
		or string.find(haystack, "earbud", 1, true) ~= nil
	then
		return "󰋋"
	elseif string.find(haystack, "bluez", 1, true) ~= nil or string.find(haystack, "bluetooth", 1, true) ~= nil then
		return "󰂯"
	elseif
		string.find(haystack, "hdmi", 1, true) ~= nil
		or string.find(haystack, "displayport", 1, true) ~= nil
	then
		return "󰡁"
	elseif
		string.find(haystack, "analog", 1, true) ~= nil
		or string.find(haystack, "line[%s%-_]*out") ~= nil
		or string.find(haystack, "speaker", 1, true) ~= nil
	then
		return "󰓃"
	end
	return nil
end

function Panel.sink_icon(sink: AudioDeviceEntry): string
	-- A studio monitor is a speaker, not necessarily a display connector.
	return connector_icon(sink.active_port)
		or connector_icon(sink.profile)
		or connector_icon(sink.name)
		or connector_icon(sink.description)
		or "󰓃"
end

function Panel.source_icon(src: AudioDeviceEntry): string
	local haystack = string.lower(
		(src.name or "") .. " " .. (src.description or "") .. " " .. (src.active_port or "")
	)
	if string.find(haystack, "headset", 1, true) ~= nil or string.find(haystack, "headphone", 1, true) ~= nil then
		return "󰋎"
	elseif string.find(haystack, "bluez", 1, true) ~= nil or string.find(haystack, "bluetooth", 1, true) ~= nil then
		return "󰂯"
	end
	return "󰍬"
end

function Panel.bar_tooltip(state: AudioState): string
	if not state.available and #state.sinks == 0 and #state.sources == 0 then
		return "Audio · PipeWire unavailable"
	end

	local sink = Panel.default_sink(state)
	local src = Panel.default_source(state)
	local lines: { string } = {}

	if sink ~= nil then
		local out_pct = Panel.volume_pct(sink)
		local out_status = if sink.muted
			then string.format("Muted (%d%%)", out_pct)
			else string.format("%d%%", out_pct)
		table.insert(lines, string.format("%s · %s", Panel.device_label(sink), out_status))
	else
		table.insert(lines, "Audio · No output device")
	end

	if src ~= nil then
		local in_pct = math.clamp(Panel.volume_pct(src), 0, 100)
		local in_status = if src.muted then "Muted" else string.format("%d%%", in_pct)
		table.insert(lines, string.format("Mic: %s · %s", Panel.device_label(src), in_status))
	end

	return table.concat(lines, "\n")
end

function Panel.render_bar(state: AudioState, monitor_ctx: MonitorCtx): ViewNode
	local sink = Panel.default_sink(state)
	local available = state.available or sink ~= nil
	local muted = (not available) or sink == nil or sink.muted
	local pct = Panel.volume_pct(sink)
	local glyph = Panel.volume_glyph(pct, muted)
	local label: string? = if state.show_percentage and sink ~= nil then string.format("%d%%", pct) else nil
	local monitor_name = monitor_ctx.monitor_name
	local active_on_monitor = monitor_ctx.panel_open == true

	if monitor_ctx.vertical == true and label ~= nil then
		local fg_color: string? = if (not muted) and pct > 100
			then "accent"
			elseif active_on_monitor then "accent"
			else nil
		local bar_w = if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
			then monitor_ctx.bar_thickness
			else 32
		return ui.col({
			key = "audio_bar_btn",
			width = bar_w,
			align = "center",
			justify = "center",
			gap = 1,
			padding = { v = 4, h = 2 },
			radius = 6,
			bg = if active_on_monitor then "accent.bg" else nil,
			opacity = if muted then 0.6 else 1.0,
			hover_bg = "hover",
			tooltip = Panel.bar_tooltip(state),
			on_press = ui.action("toggle_panel", { monitor = monitor_name }),
			on_middle_press = "toggle_output_mute",
			on_wheel = "wheel_volume",
		}, {
			ui.icon({
				glyph = glyph,
				size = 13,
				color = fg_color,
			}),
			ui.text(label, {
				font_size = 9.5,
				font_weight = "medium",
				color = fg_color or "bar.fg",
			}),
		})
	end

	return ui.bar_icon_button({
		key = "audio_bar_btn",
		glyph = glyph,
		label = label,
		slot = "icon",
		active = active_on_monitor,
		opacity = if muted then 0.6 else 1.0,
		color = if (not muted) and pct > 100 then "accent" else nil,
		tooltip = Panel.bar_tooltip(state),
		on_press = ui.action("toggle_panel", { monitor = monitor_name }),
		on_middle_press = "toggle_output_mute",
		on_wheel = "wheel_volume",
	})
end

local function build_device_row(
	dev: AudioDeviceEntry,
	is_active: boolean,
	icon: string,
	key_prefix: string,
	action_name: string,
	row_w: number
): ViewNode
	local subtitle: string? = nil
	if type(dev.active_port) == "string" and dev.active_port ~= "" then
		subtitle = dev.active_port
	elseif is_active then
		subtitle = "Active"
	end

	local text_col: { ViewNode } = {
		ui.text(Panel.device_label(dev), {
			font_size = 12,
			font_weight = if is_active then "semibold" else "normal",
			color = if is_active then "accent.fg" else nil,
			ellipsize = true,
		}),
	}
	if subtitle ~= nil then
		table.insert(
			text_col,
			ui.text(subtitle, {
				font_size = 10,
				color = "text.muted",
				ellipsize = true,
			})
		)
	end

	local badge: ViewNode
	if is_active then
		badge = ui.box({
			key = key_prefix .. "_active_pill:" .. tostring(dev.id),
			padding = { h = 6, v = 2 },
			radius = 999,
			bg = "accent",
		}, {
			ui.text("Active", {
				font_size = 9.5,
				font_weight = "semibold",
				color = "text.inverse",
			}),
		})
	else
		badge = ui.icon({
			glyph = "󰝦",
			size = 13,
			color = "text.muted",
		})
	end

	return ui.row({
		key = key_prefix .. ":" .. tostring(dev.id),
		a11y_label = Panel.device_label(dev),
		width = row_w,
		align = "center",
		gap = 8,
		padding = { v = 7, h = 10 },
		bg = if is_active then "accent.bg" else "surface.raised",
		border_color = if is_active then "accent" else "border.muted",
		border_width = 1,
		radius = 6,
		hover_bg = "hover",
		on_press = ui.action(action_name, { id = dev.id }),
	}, {
		ui.box({
			width = 18,
			height = 18,
			align = "center",
			justify = "center",
		}, {
			ui.icon({
				glyph = icon,
				size = 15,
				color = if is_active then "accent.fg" else nil,
			}),
		}),
		ui.col({ flex = 1, min_width = 0, gap = 1 }, text_col),
		badge,
	})
end

local function build_stream_row(st: AudioStreamEntry, row_w: number): ViewNode
	local pct = Panel.volume_pct(st)
	local is_record = st.direction == "record"
	local icon = if st.muted then "󰖁" elseif is_record then "󰍬" else Panel.volume_glyph(pct, false)
	local slider_w = math.max(100, row_w - 20)

	local header_children: { ViewNode } = {
		ui.button({
			key = "stream_mute:" .. tostring(st.id),
			a11y_label = (if st.muted then "Unmute " else "Mute ") .. Panel.stream_label(st),
			label = "",
			icon = icon,
			variant = if st.muted then "danger" else "ghost",
			width = 26,
			height = 26,
			padding = 0,
			justify = "center",
			tooltip = if st.muted then "Unmute stream" else "Mute stream",
			on_press = ui.action("toggle_stream_mute", { id = st.id }),
		}),
		ui.text(Panel.stream_label(st), {
			flex = 1,
			min_width = 0,
			font_size = 12,
			font_weight = "medium",
			opacity = if st.muted then 0.55 else 1.0,
			ellipsize = true,
		}),
	}
	if is_record then
		table.insert(
			header_children,
			ui.box({
				padding = { h = 5, v = 1 },
				radius = 4,
				bg = "urgent.bg",
				border_color = "urgent",
				border_width = 1,
			}, {
				ui.text("REC", {
					font_size = 9,
					font_weight = "semibold",
					color = "urgent",
				}),
			})
		)
	end
	table.insert(
		header_children,
		ui.text(string.format("%d%%", pct), {
			key = "stream_pct:" .. tostring(st.id),
			font_size = 11,
			font_weight = "semibold",
			color = if pct > 100 and not st.muted then "accent" else "text.muted",
			opacity = if st.muted then 0.55 else 1.0,
		})
	)

	return ui.col({
		key = "stream:" .. tostring(st.id),
		width = row_w,
		padding = { v = 8, h = 10 },
		gap = 4,
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
	}, {
		ui.row({ width = slider_w, align = "center", gap = 6 }, header_children),
		ui.slider({
			key = "stream_volume:" .. tostring(st.id),
			width = slider_w,
			tooltip = Panel.stream_label(st) .. " volume (%)",
			min = 0,
			max = 150,
			step = 1,
			value = pct,
			ticks = { { value = 100, label = "100%" } },
			opacity = if st.muted then 0.55 else 1.0,
			on_change = ui.action("stream_volume_change", { id = st.id }),
			on_commit = ui.action("stream_volume_commit", { id = st.id }),
		}),
	})
end

function Panel.render(state: AudioState, panel_ctx: PanelCtx): ViewNode
	local raw_width = if type(panel_ctx.width) == "number" and panel_ctx.width > 0 then panel_ctx.width else 330
	local inner_width = math.max(220, raw_width)
	local raw_max_h = if type(panel_ctx.max_height) == "number" and panel_ctx.max_height > 0
		then panel_ctx.max_height
		else 520
	local scroll_max_h = math.max(200, raw_max_h - 92)
	local row_width = inner_width

	local sink = Panel.default_sink(state)
	local src = Panel.default_source(state)
	local out_pct = Panel.volume_pct(sink)
	local out_muted = sink == nil or sink.muted
	local hero_glyph = Panel.volume_glyph(out_pct, out_muted or not state.available)

	local hero_subtitle = if not state.available and #state.sinks == 0 and #state.sources == 0
		then "PipeWire unavailable"
		elseif sink ~= nil then Panel.device_label(sink)
		else "No output device"

	local hero_row = ui.row({
		key = "audio_hero",
		width = inner_width,
		align = "center",
		gap = 8,
	}, {
		ui.box({
			key = "audio_hero_badge",
			width = 38,
			height = 38,
			align = "center",
			justify = "center",
			radius = 6,
			bg = if out_muted or not state.available then "surface.raised" else "accent.bg",
			border_color = if out_muted or not state.available then "border.muted" else "accent",
			border_width = 1,
		}, {
			ui.icon({
				glyph = hero_glyph,
				size = 18,
				color = if out_muted or not state.available then "text.muted" else "accent.fg",
			}),
		}),
		ui.col({ flex = 1, min_width = 0, gap = 2 }, {
			ui.text("Audio", {
				key = "audio_hero_title",
				font_size = 14,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
			ui.text(hero_subtitle, {
				key = "audio_hero_subtitle",
				font_size = 11,
				color = "text.muted",
				ellipsize = true,
			}),
		}),
		ui.row({
			key = "audio_hero_mute_btn",
			height = 30,
			align = "center",
			justify = "center",
			gap = 6,
			padding = { h = 10 },
			radius = 6,
			bg = if out_muted then "danger.bg" else nil,
			border_color = if out_muted then "border.danger" else nil,
			border_width = if out_muted then 1 else nil,
			hover_bg = "hover",
			opacity = if sink == nil then 0.5 else 1.0,
			a11y_label = if out_muted then "Unmute default output" else "Mute default output",
			tooltip = if out_muted then "Unmute default output" else "Mute default output",
			on_press = if sink ~= nil then "toggle_output_mute" else nil,
		}, {
			ui.icon({
				glyph = if out_muted then "󰖁" else "󰕾",
				size = 14,
				color = if out_muted then "danger" else nil,
			}),
			ui.text(if out_muted then "Unmute" else "Mute", {
				font_size = 12,
				font_weight = "medium",
				color = if out_muted then "danger" else nil,
			}),
		}),
	})

	local root_children: { ViewNode } = {
		hero_row,
		ui.separator({ width = inner_width }),
	}

	if not state.available and #state.sinks == 0 and #state.sources == 0 then
		table.insert(
			root_children,
			ui.col({
				key = "audio_unavailable_state",
				width = inner_width,
				align = "center",
				justify = "center",
				padding = { v = 24, h = 16 },
				gap = 6,
				bg = "surface.raised",
				border_color = "border.muted",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({ glyph = "󰖁", size = 24, color = "text.muted" }),
				ui.text("PipeWire unavailable", {
					font_size = 13,
					font_weight = "semibold",
					color = "text.strong",
				}),
				ui.text("Audio controls will appear when PipeWire is running.", {
					font_size = 11,
					color = "text.muted",
					wrap = true,
					align = "center",
				}),
			})
		)
		return ui.col({
			key = "audio_panel_root",
			width = inner_width,
			gap = 10,
			on_key = "panel_key",
		}, root_children)
	end

	local body_children: { ViewNode } = {}

	local out_trailing_text = if sink == nil
		then "--"
		elseif out_muted then string.format("Muted · %d%%", out_pct)
		elseif out_pct > 100 then string.format("%d%% · Boost", out_pct)
		else string.format("%d%%", out_pct)

	local out_slider_w = math.max(120, row_width - 36)
	local output_section_children: { ViewNode } = {
		ui.section_header({
			width = row_width,
			title = "Output",
			trailing = ui.text(out_trailing_text, {
				key = "output_volume_label",
				font_size = 11,
				font_weight = "semibold",
				color = if out_pct > 100 and not out_muted then "accent" else "text.muted",
				opacity = if out_muted then 0.6 else 1.0,
			}),
		}),
		ui.row({
			key = "output_slider_row",
			width = row_width,
			align = "center",
			gap = 8,
		}, {
			ui.button({
				key = "output_mute_btn",
				label = "",
				icon = hero_glyph,
				variant = if out_muted then "danger" else "ghost",
				width = 28,
				height = 28,
				padding = 0,
				justify = "center",
				disabled = sink == nil,
				a11y_label = if out_muted then "Unmute output" else "Mute output",
				tooltip = if out_muted then "Unmute output" else "Mute output",
				on_press = "toggle_output_mute",
			}),
			ui.slider({
				key = "output_volume_slider",
				width = out_slider_w,
				tooltip = "Output volume (%)",
				min = 0,
				max = 150,
				step = 1,
				value = out_pct,
				ticks = { { value = 100, label = "100%" } },
				disabled = sink == nil,
				opacity = if out_muted then 0.55 else 1.0,
				on_change = "output_volume_change",
				on_commit = "output_volume_commit",
			}),
		}),
	}

	if #state.sinks > 0 then
		for _, s in ipairs(state.sinks) do
			local is_active = sink ~= nil and s.id == sink.id
			table.insert(
				output_section_children,
				build_device_row(s, is_active, Panel.sink_icon(s), "sink", "set_default_sink", row_width)
			)
		end
	else
		table.insert(
			output_section_children,
			ui.text("No output devices detected", { font_size = 11, color = "text.muted" })
		)
	end

	table.insert(
		body_children,
		ui.col({ key = "audio_output_section", width = row_width, gap = 6 }, output_section_children)
	)

	local in_pct = math.clamp(Panel.volume_pct(src), 0, 100)
	local in_muted = src == nil or src.muted
	local in_icon = if in_muted then "󰍭" else "󰍬"
	local in_trailing_text = if src == nil
		then "--"
		elseif in_muted then string.format("Muted · %d%%", in_pct)
		else string.format("%d%%", in_pct)

	local input_section_children: { ViewNode } = {
		ui.separator({ width = row_width }),
		ui.section_header({
			width = row_width,
			title = "Input",
			trailing = ui.text(in_trailing_text, {
				key = "input_volume_label",
				font_size = 11,
				font_weight = "semibold",
				color = "text.muted",
				opacity = if in_muted then 0.6 else 1.0,
			}),
		}),
		ui.row({
			key = "input_slider_row",
			width = row_width,
			align = "center",
			gap = 8,
		}, {
			ui.button({
				key = "input_mute_btn",
				label = "",
				icon = in_icon,
				variant = if in_muted then "danger" else "ghost",
				width = 28,
				height = 28,
				padding = 0,
				justify = "center",
				disabled = src == nil,
				a11y_label = if in_muted then "Unmute microphone" else "Mute microphone",
				tooltip = if in_muted then "Unmute microphone" else "Mute microphone",
				on_press = "toggle_input_mute",
			}),
			ui.slider({
				key = "input_volume_slider",
				width = out_slider_w,
				tooltip = "Input volume (%)",
				min = 0,
				max = 100,
				step = 1,
				value = in_pct,
				disabled = src == nil,
				opacity = if in_muted then 0.55 else 1.0,
				on_change = "input_volume_change",
				on_commit = "input_volume_commit",
			}),
		}),
	}

	if #state.sources > 0 then
		for _, source_dev in ipairs(state.sources) do
			local is_active = src ~= nil and source_dev.id == src.id
			table.insert(
				input_section_children,
				build_device_row(
					source_dev,
					is_active,
					Panel.source_icon(source_dev),
					"source",
					"set_default_source",
					row_width
				)
			)
		end
	else
		table.insert(
			input_section_children,
			ui.text("No input devices detected", { font_size = 11, color = "text.muted" })
		)
	end

	table.insert(
		body_children,
		ui.col({ key = "audio_input_section", width = row_width, gap = 6 }, input_section_children)
	)

	if #state.streams > 0 then
		local streams_children: { ViewNode } = {
			ui.separator({ width = row_width }),
			ui.section_header({
				width = row_width,
				title = "App Streams",
				trailing = ui.text(tostring(#state.streams), {
					font_size = 11,
					color = "text.muted",
				}),
			}),
		}
		for _, st in ipairs(state.streams) do
			table.insert(streams_children, build_stream_row(st, row_width))
		end
		table.insert(
			body_children,
			ui.col({ key = "audio_streams_section", width = row_width, gap = 6 }, streams_children)
		)
	end

	table.insert(
		root_children,
		ui.scroll({
			key = "audio_panel_scroll",
			width = inner_width,
			axis = "vertical",
			max_height = scroll_max_h,
			clip = true,
			padding = { bottom = 4 },
			gap = 10,
		}, body_children)
	)

	return ui.col({
		key = "audio_panel_root",
		width = inner_width,
		gap = 10,
		on_key = "panel_key",
	}, root_children)
end

return Panel
