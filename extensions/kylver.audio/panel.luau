--!strict
-- SPDX-License-Identifier: MIT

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
	app_id: string?,
	media_role: string?,
	direction: string,
	volume: number,
	volume_pct: number,
	muted: boolean,
	state: string,
}

export type DeviceOrderSlot = {
	id: number,
	name: string,
}

export type StreamOrderSlot = {
	id: number,
	app_key: string,
	direction: string,
	label_key: string,
	media_role: string?,
}

export type AudioState = {
	config: { [string]: any },
	show_percentage: boolean,
	available: boolean,
	sinks: { AudioDeviceEntry },
	sources: { AudioDeviceEntry },
	streams: { AudioStreamEntry },
	sink_order: { DeviceOrderSlot },
	source_order: { DeviceOrderSlot },
	stream_order: { StreamOrderSlot },
	default_sink_id: number?,
	default_source_id: number?,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	fingerprint: string,
	destroyed: boolean,
}

local Panel = {}

local ROW_PAD_V = 8
local ROW_PAD_H = 12
local ROW_INNER_GAP = 4
local SECTION_HEADER_GAP = 6
local SECTION_GAP = 12
local MAX_ORDER_SLOTS = 128

local function trim(value: string?): string
	if type(value) ~= "string" then
		return ""
	end
	local trimmed = string.match(value, "^%s*(.-)%s*$")
	return trimmed or ""
end

local function prune_slots<T>(slots: { T }, taken: { boolean }): { T }
	local excess = #slots - MAX_ORDER_SLOTS
	if excess <= 0 then
		return slots
	end
	local kept: { T } = {}
	for idx, slot in ipairs(slots) do
		if not taken[idx] and excess > 0 then
			excess -= 1
		else
			table.insert(kept, slot)
		end
	end
	return kept
end

local function all_indices(count: number): { number }
	local indices: { number } = {}
	for idx = 1, count do
		table.insert(indices, idx)
	end
	return indices
end

local function sorted_unmatched_indices<T>(items: { T }, assigned: { [number]: number }, get_id: (T) -> number): { number }
	local unmatched: { number } = {}
	for idx = 1, #items do
		if assigned[idx] == nil then
			table.insert(unmatched, idx)
		end
	end
	table.sort(unmatched, function(a: number, b: number): boolean
		return get_id(items[a]) < get_id(items[b])
	end)
	return unmatched
end

local function claim_pass<T, S>(
	items: { T },
	slots: { S },
	taken: { boolean },
	assigned: { [number]: number },
	indices: { number },
	matches: (S, T, number) -> boolean,
	on_claim: (S, T, number) -> ()
)
	for _, idx in ipairs(indices) do
		if assigned[idx] == nil then
			local item = items[idx]
			for s_idx, slot in ipairs(slots) do
				if not taken[s_idx] and matches(slot, item, idx) then
					on_claim(slot, item, idx)
					taken[s_idx] = true
					assigned[idx] = s_idx
					break
				end
			end
		end
	end
end

local function reorder_by_slot<T>(items: { T }, assigned: { [number]: number }): { T }
	local indices = all_indices(#items)
	table.sort(indices, function(a: number, b: number): boolean
		return (assigned[a] or 0) < (assigned[b] or 0)
	end)
	local ordered: { T } = {}
	for _, idx in ipairs(indices) do
		table.insert(ordered, items[idx])
	end
	return ordered
end

local function device_id(dev: AudioDeviceEntry): number
	return dev.id
end

local function stream_id(st: AudioStreamEntry): number
	return st.id
end

local function stream_app_key(st: AudioStreamEntry): string
	local app_id_raw = trim(st.app_id)
	if app_id_raw ~= "" then
		return string.lower(app_id_raw)
	end
	local app_raw = trim(st.app_name)
	return string.lower(if app_raw ~= "" then app_raw else trim(st.name))
end

local function stream_media_role(st: AudioStreamEntry): string?
	local role_raw = trim(st.media_role)
	return if role_raw ~= "" then string.lower(role_raw) else nil
end

function Panel.stabilize_devices(
	prev_slots: { DeviceOrderSlot },
	devices: { AudioDeviceEntry }
): ({ AudioDeviceEntry }, { DeviceOrderSlot })
	local slots: { DeviceOrderSlot } = {}
	for _, slot in ipairs(prev_slots) do
		table.insert(slots, { id = slot.id, name = slot.name })
	end
	local taken: { boolean } = {}
	local assigned: { [number]: number } = {}
	local names: { string } = {}
	for idx, dev in ipairs(devices) do
		names[idx] = trim(dev.name)
	end

	claim_pass(
		devices,
		slots,
		taken,
		assigned,
		all_indices(#devices),
		function(slot: DeviceOrderSlot, dev: AudioDeviceEntry, d_idx: number): boolean
			return slot.id == dev.id and slot.name == names[d_idx]
		end,
		function(_slot: DeviceOrderSlot, _dev: AudioDeviceEntry, _d_idx: number) end
	)

	claim_pass(
		devices,
		slots,
		taken,
		assigned,
		sorted_unmatched_indices(devices, assigned, device_id),
		function(slot: DeviceOrderSlot, _dev: AudioDeviceEntry, d_idx: number): boolean
			return names[d_idx] ~= "" and slot.name == names[d_idx]
		end,
		function(slot: DeviceOrderSlot, dev: AudioDeviceEntry, _d_idx: number)
			slot.id = dev.id
		end
	)

	for _, d_idx in ipairs(sorted_unmatched_indices(devices, assigned, device_id)) do
		local dev = devices[d_idx]
		table.insert(slots, { id = dev.id, name = names[d_idx] })
		local s_idx = #slots
		taken[s_idx] = true
		assigned[d_idx] = s_idx
	end

	return reorder_by_slot(devices, assigned), prune_slots(slots, taken)
end

function Panel.stabilize_streams(
	prev_slots: { StreamOrderSlot },
	streams: { AudioStreamEntry }
): ({ AudioStreamEntry }, { StreamOrderSlot })
	local slots: { StreamOrderSlot } = {}
	for _, slot in ipairs(prev_slots) do
		table.insert(slots, {
			id = slot.id,
			app_key = slot.app_key,
			direction = slot.direction,
			label_key = slot.label_key,
			media_role = slot.media_role,
		})
	end
	local app_keys: { string } = {}
	local label_keys: { string } = {}
	local roles: { [number]: string? } = {}
	for idx, st in ipairs(streams) do
		app_keys[idx] = stream_app_key(st)
		label_keys[idx] = string.lower(trim(st.description))
		roles[idx] = stream_media_role(st)
	end

	local taken: { boolean } = {}
	local assigned: { [number]: number } = {}

	claim_pass(
		streams,
		slots,
		taken,
		assigned,
		all_indices(#streams),
		function(slot: StreamOrderSlot, st: AudioStreamEntry, idx: number): boolean
			return slot.id == st.id and slot.app_key == app_keys[idx] and slot.direction == st.direction
		end,
		function(slot: StreamOrderSlot, _st: AudioStreamEntry, idx: number)
			slot.label_key = label_keys[idx]
			slot.media_role = roles[idx]
		end
	)

	local unmatched = sorted_unmatched_indices(streams, assigned, stream_id)
	claim_pass(
		streams,
		slots,
		taken,
		assigned,
		unmatched,
		function(slot: StreamOrderSlot, st: AudioStreamEntry, idx: number): boolean
			return app_keys[idx] ~= ""
				and label_keys[idx] ~= ""
				and slot.app_key == app_keys[idx]
				and slot.direction == st.direction
				and slot.label_key == label_keys[idx]
		end,
		function(slot: StreamOrderSlot, st: AudioStreamEntry, idx: number)
			slot.id = st.id
			slot.media_role = roles[idx]
		end
	)

	claim_pass(
		streams,
		slots,
		taken,
		assigned,
		unmatched,
		function(slot: StreamOrderSlot, st: AudioStreamEntry, idx: number): boolean
			return app_keys[idx] ~= ""
				and slot.app_key == app_keys[idx]
				and slot.direction == st.direction
				and slot.media_role == roles[idx]
		end,
		function(slot: StreamOrderSlot, st: AudioStreamEntry, idx: number)
			slot.id = st.id
			slot.label_key = label_keys[idx]
		end
	)

	for _, idx in ipairs(sorted_unmatched_indices(streams, assigned, stream_id)) do
		local st = streams[idx]
		table.insert(slots, {
			id = st.id,
			app_key = app_keys[idx],
			direction = st.direction,
			label_key = label_keys[idx],
			media_role = roles[idx],
		})
		local s_idx = #slots
		taken[s_idx] = true
		assigned[idx] = s_idx
	end

	return reorder_by_slot(streams, assigned), prune_slots(slots, taken)
end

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

local function label_counts(devices: { AudioDeviceEntry }): { [string]: number }
	local counts: { [string]: number } = {}
	for _, dev in ipairs(devices) do
		local label = Panel.device_label(dev)
		counts[label] = (counts[label] or 0) + 1
	end
	return counts
end

local function build_device_row(
	dev: AudioDeviceEntry,
	is_active: boolean,
	show_subtitle: boolean,
	key_prefix: string,
	action_name: string,
	row_w: number
): ViewNode
	local label = Panel.device_label(dev)
	local subtitle: string? = if show_subtitle and type(dev.active_port) == "string" and dev.active_port ~= ""
		then dev.active_port
		else nil

	local text_col: { ViewNode } = {
		ui.text(label, {
			font_size = 12,
			font_weight = if is_active then "semibold" else "normal",
			color = if is_active then "text.strong" else "text.base",
			wrap = true,
		}),
	}
	if subtitle ~= nil then
		table.insert(
			text_col,
			ui.text(subtitle, {
				font_size = 10.5,
				color = if is_active then "text.base" else "text.muted",
				wrap = true,
			})
		)
	end

	local row_children: { ViewNode } = {
		ui.col({ flex = 1, min_width = 0, gap = ROW_INNER_GAP }, text_col),
	}
	if is_active then
		table.insert(
			row_children,
			ui.icon({
				key = key_prefix .. "_active_check:" .. tostring(dev.id),
				glyph = "check",
				size = 15,
				color = "accent.fg",
			})
		)
	end

	return ui.row({
		key = key_prefix .. ":" .. tostring(dev.id),
		a11y_label = label,
		width = row_w,
		align = "center",
		gap = 8,
		padding = { v = ROW_PAD_V, h = ROW_PAD_H },
		bg = if is_active then "accent.bg" else "surface.raised",
		hover_bg = "hover",
		on_press = ui.action(action_name, { id = dev.id }),
	}, row_children)
end

local function build_stream_row(st: AudioStreamEntry, row_w: number): ViewNode
	local pct = Panel.volume_pct(st)
	local is_record = st.direction == "record"
	local icon = if st.muted then "volume-mute" elseif is_record then "mic" else "volume"
	local slider_w = math.max(100, row_w - 24)

	local header_children: { ViewNode } = {
		ui.button({
			key = "stream_mute:" .. tostring(st.id),
			a11y_label = (if st.muted then "Unmute " else "Mute ") .. Panel.stream_label(st),
			label = "",
			icon = icon,
			variant = if st.muted then "danger" else "ghost",
			width = 24,
			height = 24,
			padding = 0,
			justify = "center",
			tooltip = if st.muted then "Unmute stream" else "Mute stream",
			on_press = ui.action("toggle_stream_mute", { id = st.id }),
		}),
		ui.text(Panel.stream_label(st), {
			flex = 1,
			min_width = 0,
			font_size = 12,
			font_weight = "semibold",
			color = if st.muted then "text.muted" else "text.strong",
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
			font_size = 11.5,
			font_weight = "medium",
			color = if st.muted
				then "text.muted"
				elseif pct > 100 then "accent.fg"
				else "text.base",
		})
	)

	return ui.col({
		key = "stream:" .. tostring(st.id),
		width = row_w,
		padding = { v = ROW_PAD_V, h = ROW_PAD_H },
		gap = ROW_INNER_GAP,
		bg = "surface.raised",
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
			muted = st.muted,
			ticks = { { value = 100, snap = true } },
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
	local scroll_max_h = math.max(200, raw_max_h - 42)
	local row_width = inner_width
	local card_inner_w = math.max(100, row_width - 24)

	local sink = Panel.default_sink(state)
	local src = Panel.default_source(state)
	local out_pct = Panel.volume_pct(sink)
	local out_muted = sink == nil or sink.muted

	local hero_row = ui.row({
		key = "audio_hero",
		width = inner_width,
		height = 28,
		align = "center",
		gap = 8,
	}, {
		ui.icon({
			glyph = "volume",
			size = 16,
			color = "accent.fg",
		}),
		ui.text("Audio", {
			key = "audio_hero_title",
			flex = 1,
			min_width = 0,
			font_size = 14,
			font_weight = "semibold",
			color = "text.strong",
			ellipsize = true,
		}),
		ui.button({
			key = "audio_settings_btn",
			label = "",
			icon = "settings",
			variant = "ghost",
			width = 28,
			height = 28,
			padding = 0,
			justify = "center",
			a11y_label = "Audio settings",
			tooltip = "Open audio settings",
			on_press = "open_settings",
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
				border_color = "border.subtle",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({ glyph = "volume-mute", size = 24, color = "text.muted" }),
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
			gap = 8,
			on_key = "panel_key",
		}, root_children)
	end

	local body_children: { ViewNode } = {}

	local mute_btn = ui.row({
		key = "audio_hero_mute_btn",
		height = 28,
		align = "center",
		justify = "center",
		gap = 6,
		padding = { h = 10 },
		radius = 6,
		bg = if out_muted then "surface.base" else nil,
		border_color = if out_muted then "border.base" else "border.subtle",
		border_width = 1,
		hover_bg = "hover",
		opacity = if sink == nil then 0.5 else 1.0,
		a11y_label = if out_muted then "Unmute default output" else "Mute default output",
		tooltip = if out_muted then "Unmute default output" else "Mute default output",
		on_press = if sink ~= nil then "toggle_output_mute" else nil,
	}, {
		ui.icon({
			glyph = if out_muted then "volume-mute" else "volume",
			size = 14,
			color = if out_muted then "warning" else "text.base",
		}),
		ui.text(if out_muted then "Unmute" else "Mute", {
			font_size = 12,
			font_weight = if out_muted then "semibold" else "medium",
			color = if out_muted then "warning" else "text.base",
		}),
	})

	local out_card_children: { ViewNode } = {}
	local sink_counts = label_counts(state.sinks)
	if #state.sinks > 0 then
		for _, s in ipairs(state.sinks) do
			local is_active = sink ~= nil and s.id == sink.id
			local dup = (sink_counts[Panel.device_label(s)] or 0) > 1
			table.insert(
				out_card_children,
				build_device_row(s, is_active, is_active or dup, "sink", "set_default_sink", row_width)
			)
			table.insert(out_card_children, ui.separator({ width = row_width }))
		end
	else
		table.insert(
			out_card_children,
			ui.box({
				width = row_width,
				padding = { v = ROW_PAD_V, h = ROW_PAD_H },
				bg = "surface.raised",
			}, {
				ui.text("No output devices detected", { font_size = 11, color = "text.muted" }),
			})
		)
		table.insert(out_card_children, ui.separator({ width = row_width }))
	end

	local out_level_heading = if out_muted
		then "Saved volume"
		elseif out_pct > 100 then "Volume · Boost"
		else "Volume"
	local out_level_text = if sink == nil then "--" else string.format("%d%%", out_pct)

	table.insert(
		out_card_children,
		ui.col({
			key = "output_slider_row",
			width = row_width,
			padding = { v = ROW_PAD_V, h = ROW_PAD_H },
			gap = ROW_INNER_GAP,
			bg = "surface.raised",
		}, {
			ui.row({ width = card_inner_w, align = "center", gap = 8 }, {
				ui.text(out_level_heading, {
					flex = 1,
					min_width = 0,
					font_size = 11.5,
					font_weight = "semibold",
					color = if out_muted then "text.strong" else "text.base",
					ellipsize = true,
				}),
				ui.text(out_level_text, {
					key = "output_volume_label",
					font_size = 11.5,
					font_weight = "medium",
					color = if out_pct > 100 and not out_muted then "accent.fg" else "text.base",
				}),
			}),
			ui.slider({
				key = "output_volume_slider",
				width = card_inner_w,
				tooltip = "Output volume (%)",
				min = 0,
				max = 150,
				step = 1,
				value = out_pct,
				muted = out_muted,
				ticks = { { value = 100, snap = true } },
				disabled = sink == nil,
				on_change = "output_volume_change",
				on_commit = "output_volume_commit",
			}),
		})
	)

	local output_section_children: { ViewNode } = {
		ui.section_header({
			width = row_width,
			title = "Output",
			trailing = mute_btn,
		}),
		ui.col({
			key = "audio_output_card",
			width = row_width,
			gap = 0,
			bg = "surface.raised",
			border_color = "border.subtle",
			border_width = 1,
			radius = 6,
			clip = true,
		}, out_card_children),
	}

	table.insert(
		body_children,
		ui.col({ key = "audio_output_section", width = row_width, gap = SECTION_HEADER_GAP }, output_section_children)
	)

	local in_pct = math.clamp(Panel.volume_pct(src), 0, 100)
	local in_muted = src == nil or src.muted
	local in_icon = if in_muted then "mic-off" else "mic"
	local in_value_text = if src == nil then "--" else string.format("%d%%", in_pct)
	local input_slider_w = math.max(80, card_inner_w - 24 - 34 - 16)

	local in_card_children: { ViewNode } = {}
	local source_counts = label_counts(state.sources)
	if #state.sources > 0 then
		for _, source_dev in ipairs(state.sources) do
			local is_active = src ~= nil and source_dev.id == src.id
			local dup = (source_counts[Panel.device_label(source_dev)] or 0) > 1
			table.insert(
				in_card_children,
				build_device_row(source_dev, is_active, dup, "source", "set_default_source", row_width)
			)
			table.insert(in_card_children, ui.separator({ width = row_width }))
		end
	else
		table.insert(
			in_card_children,
			ui.box({
				width = row_width,
				padding = { v = ROW_PAD_V, h = ROW_PAD_H },
				bg = "surface.raised",
			}, {
				ui.text("No input devices detected", { font_size = 11, color = "text.muted" }),
			})
		)
		table.insert(in_card_children, ui.separator({ width = row_width }))
	end

	table.insert(
		in_card_children,
		ui.row({
			key = "input_slider_row",
			width = row_width,
			align = "center",
			gap = 8,
			padding = { v = ROW_PAD_V, h = ROW_PAD_H },
			bg = "surface.raised",
		}, {
			ui.button({
				key = "input_mute_btn",
				label = "",
				icon = in_icon,
				variant = if in_muted then "danger" else "ghost",
				width = 24,
				height = 24,
				padding = 0,
				justify = "center",
				disabled = src == nil,
				a11y_label = if in_muted then "Unmute microphone" else "Mute microphone",
				tooltip = if in_muted then "Unmute microphone" else "Mute microphone",
				on_press = "toggle_input_mute",
			}),
			ui.slider({
				key = "input_volume_slider",
				width = input_slider_w,
				tooltip = "Input volume (%)",
				min = 0,
				max = 100,
				step = 1,
				value = in_pct,
				muted = in_muted,
				disabled = src == nil,
				on_change = "input_volume_change",
				on_commit = "input_volume_commit",
			}),
			ui.text(in_value_text, {
				key = "input_volume_label",
				width = 34,
				align = "right",
				font_size = 11.5,
				font_weight = "medium",
				color = if in_muted then "text.muted" else "text.base",
			}),
		})
	)

	local input_section_children: { ViewNode } = {
		ui.section_header({
			width = row_width,
			title = "Input",
		}),
		ui.col({
			key = "audio_input_card",
			width = row_width,
			gap = 0,
			bg = "surface.raised",
			border_color = "border.subtle",
			border_width = 1,
			radius = 6,
			clip = true,
		}, in_card_children),
	}

	table.insert(
		body_children,
		ui.col({ key = "audio_input_section", width = row_width, gap = SECTION_HEADER_GAP }, input_section_children)
	)

	if #state.streams > 0 then
		local stream_card_children: { ViewNode } = {}
		for idx, st in ipairs(state.streams) do
			if idx > 1 then
				table.insert(stream_card_children, ui.separator({ width = row_width }))
			end
			table.insert(stream_card_children, build_stream_row(st, row_width))
		end
		local streams_children: { ViewNode } = {
			ui.section_header({
				width = row_width,
				title = "App Streams",
				trailing = ui.text(tostring(#state.streams), {
					font_size = 11,
					color = "text.muted",
				}),
			}),
			ui.col({
				key = "audio_streams_card",
				width = row_width,
				gap = 0,
				bg = "surface.raised",
				border_color = "border.subtle",
				border_width = 1,
				radius = 6,
				clip = true,
			}, stream_card_children),
		}
		table.insert(
			body_children,
			ui.col({ key = "audio_streams_section", width = row_width, gap = SECTION_HEADER_GAP }, streams_children)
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
			padding = { bottom = 2 },
			gap = SECTION_GAP,
		}, body_children)
	)

	return ui.col({
		key = "audio_panel_root",
		width = inner_width,
		gap = 6,
		on_key = "panel_key",
	}, root_children)
end

return Panel
