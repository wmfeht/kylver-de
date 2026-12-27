--!strict
-- SPDX-License-Identifier: MIT

export type NotificationActionEntry = {
	key: string,
	label: string,
	icon_name: string?,
}

export type NotificationEntry = {
	id: number,
	app_name: string,
	desktop_entry: string?,
	source_origin: string?,
	category: string?,
	app_icon: string?,
	app_icon_path: string?,
	app_icon_symbolic: boolean,
	image_path: string?,
	summary: string,
	body_plain: string,
	urgency: string,
	actions: { NotificationActionEntry },
	glyph: string?,
	created_at_ms: number,
	silenced: boolean,
	read: boolean,
	is_active: boolean,
}

export type NotificationsState = {
	config: { [string]: any },
	show_unread_count: boolean,
	group_by_app: boolean,
	view_mode: string,
	view_mode_overridden: boolean,
	owned_dbus: boolean,
	owner_name: string?,
	dnd: boolean,
	active_count: number,
	unread_count: number,
	active_ids: { [number]: boolean },
	muted_apps: { [string]: boolean },
	history: { NotificationEntry },
	collapsed_groups: { [string]: boolean },
	viewed_ids: { [number]: boolean },
	panel_open: boolean,
	saw_host_panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	fingerprint: string,
	destroyed: boolean,
}

type AppGroup = {
	key: string,
	label: string,
	glyph: string,
	mute_app: string?,
	items: { NotificationEntry },
	ids: { number },
	unread_count: number,
}

local Panel = {}

local MAX_VISIBLE_ACTIONS = 3
local MAX_SUMMARY_CHARS = 96
local MAX_BODY_PREVIEW_CHARS = 140
local HISTORY_INSET = 10
local DOT_SLOT_WIDTH = 10
local DOT_GAP = 6
local BODY_INDENT = DOT_SLOT_WIDTH + DOT_GAP

local function is_ascii_space(b: number?): boolean
	return b == 32 or (b ~= nil and b >= 9 and b <= 13)
end

local function trim(s: string): string
	local len = #s
	if len == 0 then
		return ""
	end
	local first = string.find(s, "%S")
	if first == nil then
		return ""
	end
	local last = len
	if is_ascii_space(string.byte(s, len)) then
		local rev_first = string.find(string.reverse(s), "%S")
		if rev_first == nil then
			return ""
		end
		last = len - rev_first + 1
	end
	if first == 1 and last == len then
		return s
	end
	return string.sub(s, first, last)
end

local function normalize_mute_key(value: string?): string
	local trimmed = string.lower(trim(value or ""))
	if #trimmed > 8 and string.sub(trimmed, -8) == ".desktop" then
		return string.sub(trimmed, 1, -9)
	end
	return trimmed
end

local function truncate_utf8_chars(text: string, max_chars: number): string
	if text == "" or max_chars <= 0 then
		return ""
	end
	local char_len = utf8.len(text)
	if char_len == nil then
		if #text <= max_chars then
			return text
		end
		return string.sub(text, 1, max_chars) .. "…"
	end
	if char_len <= max_chars then
		return text
	end
	local cutoff = utf8.offset(text, max_chars + 1)
	if cutoff == nil then
		return text
	end
	return trim(string.sub(text, 1, cutoff - 1)) .. "…"
end

local function collapse_whitespace(text: string): string
	local collapsed = string.gsub(text, "[%c%s]+", " ")
	return trim(collapsed)
end

local function estimate_codepoint_width(cp: number, font_size: number, bold: boolean): number
	local factor = 0.56
	if cp == 32 then
		factor = 0.29
	elseif
		cp == 33
		or cp == 39
		or cp == 44
		or cp == 46
		or cp == 58
		or cp == 59
		or cp == 73
		or cp == 105
		or cp == 106
		or cp == 108
		or cp == 124
		or cp == 183
		or cp == 8226
	then
		factor = 0.32
	elseif
		cp == 40
		or cp == 41
		or cp == 45
		or cp == 47
		or cp == 49
		or cp == 102
		or cp == 114
		or cp == 116
	then
		factor = 0.40
	elseif
		cp == 77
		or cp == 87
		or cp == 109
		or cp == 119
		or cp == 64
		or cp == 37
		or cp == 8212
		or cp == 8230
	then
		factor = 0.86
	elseif cp >= 65 and cp <= 90 then
		factor = 0.68
	elseif cp >= 48 and cp <= 57 then
		factor = 0.58
	elseif cp > 127 then
		factor = 0.65
	end
	if bold then
		factor *= 1.08
	end
	return font_size * factor
end

local function estimate_text_width(text: string, font_size: number, bold: boolean): number
	local total = 0
	for _, cp in utf8.codes(text) do
		total += estimate_codepoint_width(cp, font_size, bold)
	end
	return total
end

local function fit_prefix_with_ellipsis(text: string, max_width: number, font_size: number, bold: boolean): string
	local ellipsis_w = estimate_codepoint_width(8230, font_size, bold)
	local budget = math.max(font_size, max_width - ellipsis_w)
	local acc = 0
	local last_end = 0
	for pos, cp in utf8.codes(text) do
		local cw = estimate_codepoint_width(cp, font_size, bold)
		if acc + cw > budget and last_end > 0 then
			break
		end
		acc += cw
		last_end = pos + #utf8.char(cp) - 1
	end
	if last_end <= 0 then
		return "…"
	end
	return trim(string.sub(text, 1, last_end)) .. "…"
end

local function split_long_word(word: string, max_width: number, font_size: number, bold: boolean): { string }
	local chunks: { string } = {}
	local acc = 0
	local chunk_start = 1
	local last_pos = 0
	for pos, cp in utf8.codes(word) do
		local cw = estimate_codepoint_width(cp, font_size, bold)
		if acc + cw > max_width and last_pos >= chunk_start then
			table.insert(chunks, string.sub(word, chunk_start, pos - 1))
			chunk_start = pos
			acc = cw
		else
			acc += cw
		end
		last_pos = pos
	end
	if chunk_start <= #word then
		table.insert(chunks, string.sub(word, chunk_start))
	end
	return chunks
end

local function wrap_text_lines(
	text: string,
	max_width: number,
	font_size: number,
	bold: boolean,
	max_lines: number
): { string }
	local cleaned = collapse_whitespace(text)
	if cleaned == "" then
		return {}
	end
	local safe_w = math.max(font_size * 4, max_width - 8)
	if estimate_text_width(cleaned, font_size, bold) <= safe_w then
		return { cleaned }
	end

	local words: { string } = {}
	for word in string.gmatch(cleaned, "%S+") do
		table.insert(words, word)
	end

	local lines: { string } = {}
	local current = ""
	local current_w = 0
	local space_w = estimate_codepoint_width(32, font_size, bold)
	local truncated = false

	local function push_line(line: string): boolean
		if #lines >= max_lines then
			truncated = true
			return false
		end
		table.insert(lines, line)
		return true
	end

	for _, word in ipairs(words) do
		local word_w = estimate_text_width(word, font_size, bold)
		if current == "" then
			if word_w <= safe_w then
				current = word
				current_w = word_w
			else
				local parts = split_long_word(word, safe_w, font_size, bold)
				for idx, part in ipairs(parts) do
					if idx < #parts then
						if not push_line(part) then
							break
						end
					else
						current = part
						current_w = estimate_text_width(part, font_size, bold)
					end
				end
				if truncated then
					break
				end
			end
		elseif current_w + space_w + word_w <= safe_w then
			current = current .. " " .. word
			current_w += space_w + word_w
		else
			if not push_line(current) then
				break
			end
			if #lines >= max_lines then
				truncated = true
				current = ""
				break
			end
			if word_w <= safe_w then
				current = word
				current_w = word_w
			else
				local parts = split_long_word(word, safe_w, font_size, bold)
				current = ""
				current_w = 0
				for idx, part in ipairs(parts) do
					if idx < #parts then
						if not push_line(part) then
							break
						end
					else
						current = part
						current_w = estimate_text_width(part, font_size, bold)
					end
				end
				if truncated then
					break
				end
			end
		end
	end

	if current ~= "" and not truncated then
		if not push_line(current) then
			truncated = true
		end
	end

	if truncated and #lines > 0 then
		lines[#lines] = fit_prefix_with_ellipsis(lines[#lines], safe_w, font_size, bold)
	end

	return lines
end

local function build_wrapped_text(
	key: string,
	text: string,
	max_width: number,
	font_size: number,
	font_weight: FontWeight?,
	color: string,
	font_scale: number,
	max_lines: number,
	align: TextAlign?
): ViewNode
	local bold = (font_weight == "bold" or font_weight == "semibold")
	local lines = wrap_text_lines(text, max_width, font_size * font_scale, bold, max_lines)
	if #lines <= 1 then
		return ui.col({
			width = max_width,
			min_width = 0,
			clip = true,
			align = if align == "center" then "center" else nil,
		}, {
			ui.text(lines[1] or "", {
				key = key,
				font_size = font_size,
				font_weight = font_weight,
				color = color,
				ellipsize = true,
				align = align,
			}),
		})
	end

	local nodes: { ViewNode } = {}
	for idx, line in ipairs(lines) do
		table.insert(
			nodes,
			ui.text(line, {
				key = if idx == 1 then key else (key .. ":l" .. tostring(idx)),
				font_size = font_size,
				font_weight = font_weight,
				color = color,
				ellipsize = true,
				align = align,
			})
		)
	end
	return ui.col({
		width = max_width,
		min_width = 0,
		clip = true,
		gap = 1,
		align = if align == "center" then "center" else nil,
	}, nodes)
end

function Panel.display_source(item: NotificationEntry): string
	if type(item.source_origin) == "string" and item.source_origin ~= "" then
		local s = trim(item.source_origin)
		if s ~= "" then
			return s
		end
	end
	if type(item.app_name) == "string" and item.app_name ~= "" then
		local s = trim(item.app_name)
		if s ~= "" then
			return s
		end
	end
	if type(item.desktop_entry) == "string" and item.desktop_entry ~= "" then
		local s = trim(item.desktop_entry)
		if s ~= "" then
			return s
		end
	end
	return "Notification"
end

local function sender_id(value: string?): string?
	local id = trim(value or "")
	if id == "" or string.lower(id) == ".desktop" then
		return nil
	end
	return id
end

function Panel.mute_target_app(item: NotificationEntry): string?
	return sender_id(item.app_name) or sender_id(item.desktop_entry)
end

function Panel.muted_apps(state: NotificationsState): { string }
	local names: { string } = {}
	for app, muted in pairs(state.muted_apps) do
		if muted then
			table.insert(names, app)
		end
	end
	table.sort(names)
	return names
end

local function is_key_muted(state: NotificationsState, candidate: string?): boolean
	local target = normalize_mute_key(candidate)
	if target == "" then
		return false
	end
	for app, muted in pairs(state.muted_apps) do
		if muted and normalize_mute_key(app) == target then
			return true
		end
	end
	return false
end

function Panel.is_item_muted(state: NotificationsState, item: NotificationEntry): boolean
	return is_key_muted(state, item.app_name) or is_key_muted(state, item.desktop_entry)
end

function Panel.visible_history(state: NotificationsState): { NotificationEntry }
	local has_muted = false
	for _, muted in pairs(state.muted_apps) do
		if muted then
			has_muted = true
			break
		end
	end
	if not has_muted then
		return state.history
	end
	local out: { NotificationEntry } = {}
	for _, item in ipairs(state.history) do
		if not Panel.is_item_muted(state, item) then
			table.insert(out, item)
		end
	end
	return out
end

function Panel.visible_unread_count(state: NotificationsState): number
	local hidden_unread = 0
	for _, item in ipairs(state.history) do
		if not item.read and Panel.is_item_muted(state, item) then
			hidden_unread += 1
		end
	end
	return math.max(0, state.unread_count - hidden_unread)
end

function Panel.app_glyph(item: NotificationEntry): string
	if type(item.glyph) == "string" and item.glyph ~= "" then
		return item.glyph
	end
	if item.urgency == "critical" then
		return "󰀦"
	end
	local haystack = string.lower(
		(item.app_name or "")
			.. " "
			.. (item.desktop_entry or "")
			.. " "
			.. (item.category or "")
			.. " "
			.. (item.app_icon or "")
	)
	if string.find(haystack, "mail", 1, true) ~= nil or string.find(haystack, "email", 1, true) ~= nil then
		return "󰇮"
	elseif
		string.find(haystack, "im.", 1, true) ~= nil
		or string.find(haystack, "chat", 1, true) ~= nil
		or string.find(haystack, "slack", 1, true) ~= nil
		or string.find(haystack, "signal", 1, true) ~= nil
	then
		return "󰍡"
	elseif
		string.find(haystack, "browser", 1, true) ~= nil
		or string.find(haystack, "firefox", 1, true) ~= nil
		or string.find(haystack, "chromium", 1, true) ~= nil
	then
		return "󰈹"
	elseif string.find(haystack, "terminal", 1, true) ~= nil or string.find(haystack, "foot", 1, true) ~= nil then
		return "󰆍"
	elseif string.find(haystack, "music", 1, true) ~= nil or string.find(haystack, "media", 1, true) ~= nil then
		return "󰎆"
	elseif string.find(haystack, "battery", 1, true) ~= nil or string.find(haystack, "power", 1, true) ~= nil then
		return "󰁹"
	elseif string.find(haystack, "network", 1, true) ~= nil or string.find(haystack, "wifi", 1, true) ~= nil then
		return "󰤨"
	elseif string.find(haystack, "bluetooth", 1, true) ~= nil then
		return "󰂯"
	elseif string.find(haystack, "calendar", 1, true) ~= nil then
		return "󰃭"
	end
	return "󰂚"
end

function Panel.format_unread_badge(count: number, show_count: boolean): string?
	if count <= 0 then
		return nil
	end
	if not show_count then
		return "•"
	end
	if count > 99 then
		return "99+"
	end
	return tostring(count)
end

function Panel.format_relative_time(created_at_ms: number, now_ms: number): string
	if type(created_at_ms) ~= "number" or created_at_ms <= 0 then
		return ""
	end
	local diff_secs = math.max(0, math.floor((now_ms - created_at_ms) / 1000))
	if diff_secs < 45 then
		return "now"
	elseif diff_secs < 3600 then
		return string.format("%dm", math.max(1, math.floor(diff_secs / 60)))
	elseif diff_secs < 86400 then
		return string.format("%dh", math.floor(diff_secs / 3600))
	end
	return string.format("%dd", math.floor(diff_secs / 86400))
end

function Panel.bar_tooltip(state: NotificationsState): string
	local unread = Panel.visible_unread_count(state)
	if state.dnd then
		if unread > 0 then
			return string.format("Do Not Disturb: On (%d unread)", unread)
		end
		return "Do Not Disturb: On"
	end
	if unread > 0 then
		return string.format("Notifications · %d unread", unread)
	end
	return "Notifications · All caught up"
end

function Panel.render_bar(state: NotificationsState, monitor_ctx: MonitorCtx): ViewNode
	local monitor_name = monitor_ctx.monitor_name
	local active_on_monitor = monitor_ctx.panel_open == true
	local vertical = monitor_ctx.vertical == true
	local unread = Panel.visible_unread_count(state)
	local glyph = if state.dnd then "bell-off" else "bell"
	local label = Panel.format_unread_badge(unread, state.show_unread_count)
	local name = Panel.bar_tooltip(state)
	local accessible = if state.dnd then "Notifications · " .. name else name

	local color: string? = nil
	if state.dnd then
		color = "urgent"
	elseif unread > 0 then
		color = "accent"
	end

	if vertical and label ~= nil and label ~= "" then
		local bar_thickness = if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
			then monitor_ctx.bar_thickness
			else 32
		local fg_color = color or (if active_on_monitor then "accent" else "bar.fg")
		local bg_color: string? = nil
		if state.dnd then
			bg_color = "urgent.bg"
		elseif active_on_monitor then
			bg_color = "accent.bg"
		end

		return ui.col({
			key = "notif_bar_btn",
			width = bar_thickness,
			align = "center",
			justify = "center",
			gap = 1,
			padding = { v = 4, h = 2 },
			radius = 6,
			clip = true,
			bg = bg_color,
			hover_bg = "hover",
			tooltip = name,
			a11y_label = accessible,
			on_press = ui.action("toggle_panel", { monitor = monitor_name }),
			on_secondary_press = "toggle_dnd",
			on_middle_press = "toggle_dnd",
		}, {
			ui.icon({
				name = glyph,
				size = 13,
				color = fg_color,
			}),
			ui.text(label, {
				font_size = 10,
				font_weight = "medium",
				color = fg_color,
				tabular_nums = true,
			}),
		})
	end

	return ui.bar_icon_button({
		key = "notif_bar_btn",
		glyph = glyph,
		label = label,
		slot = "status",
		active = active_on_monitor or state.dnd,
		color = color,
		tooltip = name,
		a11y_label = accessible,
		on_press = ui.action("toggle_panel", { monitor = monitor_name }),
		on_secondary_press = "toggle_dnd",
		on_middle_press = "toggle_dnd",
	})
end

local function visible_actions(item: NotificationEntry): { NotificationActionEntry }
	local out: { NotificationActionEntry } = {}
	for _, act in ipairs(item.actions) do
		if act.key ~= "default" and trim(act.label) ~= "" then
			table.insert(out, act)
			if #out >= MAX_VISIBLE_ACTIONS then
				break
			end
		end
	end
	return out
end

local function build_action_row(item: NotificationEntry, max_w: number): ViewNode?
	local actions = visible_actions(item)
	if #actions == 0 then
		return nil
	end
	local action_gap = 6
	local action_max_w = math.max(48, math.floor((max_w - action_gap * (#actions - 1)) / #actions))
	local action_buttons: { ViewNode } = {}
	for _, act in ipairs(actions) do
		table.insert(
			action_buttons,
			ui.button({
				key = "notif_action:" .. tostring(item.id) .. ":" .. act.key,
				label = truncate_utf8_chars(act.label, 24),
				a11y_label = act.label,
				variant = "pill",
				flex = if #actions > 1 then 1 else nil,
				min_width = if #actions > 1 then 0 else nil,
				max_width = action_max_w,
				ellipsize = true,
				padding = { h = 8, v = 3 },
				on_press = ui.action("invoke_action", {
					id = item.id,
					key = act.key,
				}),
			})
		)
	end
	return ui.row({
		key = "notif_actions:" .. tostring(item.id),
		width = max_w,
		align = "center",
		gap = action_gap,
		padding = { top = 3 },
	}, action_buttons)
end

local function build_unread_dot_slot(is_unread: boolean, is_critical: boolean): ViewNode
	if is_unread then
		return ui.box({
			width = DOT_SLOT_WIDTH,
			height = 16,
			align = "center",
			justify = "center",
		}, {
			ui.dot({
				diameter = 6,
				fill = if is_critical then "warning" else "accent",
			}),
		})
	end
	return ui.box({ width = DOT_SLOT_WIDTH, height = 1 })
end

local function build_group_item_row(
	item: NotificationEntry,
	row_w: number,
	now_ms: number,
	font_scale: number
): ViewNode
	local source = Panel.display_source(item)
	local is_critical = item.urgency == "critical"
	local is_unread = not item.read
	local rel_time = Panel.format_relative_time(item.created_at_ms, now_ms)
	local inner_w = math.max(0, row_w - 2 * HISTORY_INSET)
	local summary_text = truncate_utf8_chars(collapse_whitespace(item.summary), MAX_SUMMARY_CHARS)
	if summary_text == "" then
		summary_text = source
	end

	local time_w = if rel_time ~= ""
		then math.ceil(estimate_text_width(rel_time, 11 * font_scale, false)) + DOT_GAP
		else 0
	local close_w = 24
	local summary_w = math.max(60, inner_w - BODY_INDENT - time_w - close_w - DOT_GAP)

	local meta_children: { ViewNode } = {
		build_unread_dot_slot(is_unread, is_critical),
		ui.col({ flex = 1, min_width = 0, clip = true }, {
			build_wrapped_text(
				"notif_summary:" .. tostring(item.id),
				summary_text,
				summary_w,
				12.5,
				"semibold",
				"text.strong",
				font_scale,
				2,
				nil
			),
		}),
	}

	if rel_time ~= "" then
		table.insert(
			meta_children,
			ui.text(rel_time, {
				key = "notif_time:" .. tostring(item.id),
				font_size = 11,
				color = if is_critical then "text.strong" else "text.base",
			})
		)
	end

	table.insert(
		meta_children,
		ui.button({
			key = "notif_remove:" .. tostring(item.id),
			label = "",
			icon = "close",
			variant = "ghost",
			width = close_w,
			height = 24,
			align = "center",
			justify = "center",
			padding = 0,
			gap = 0,
			tooltip = "Remove notification",
			a11y_label = "Remove notification from " .. source .. ": " .. summary_text,
			on_press = ui.action("remove_history", { id = item.id }),
		})
	)

	local row_children: { ViewNode } = {
		ui.row({
			key = "notif_card_meta:" .. tostring(item.id),
			width = inner_w,
			align = "center",
			gap = DOT_GAP,
		}, meta_children),
	}

	local indented_w = math.max(60, inner_w - BODY_INDENT)
	local body_preview = truncate_utf8_chars(collapse_whitespace(item.body_plain), MAX_BODY_PREVIEW_CHARS)
	if body_preview ~= "" then
		table.insert(
			row_children,
			ui.box({ padding = { left = BODY_INDENT } }, {
				build_wrapped_text(
					"notif_body:" .. tostring(item.id),
					body_preview,
					indented_w,
					11.5,
					nil,
					if is_critical then "text.strong" else "text.base",
					font_scale,
					3,
					nil
				),
			})
		)
	end

	local actions_row = build_action_row(item, indented_w)
	if actions_row ~= nil then
		table.insert(row_children, ui.box({ padding = { left = BODY_INDENT } }, { actions_row }))
	end

	return ui.col({
		key = "notif_card:" .. tostring(item.id),
		width = row_w,
		clip = true,
		padding = { v = 10, h = HISTORY_INSET },
		gap = 3,
		bg = if is_critical then "warning.bg" else nil,
		hover_bg = "hover",
		a11y_label = "Open notification from " .. source .. ": " .. summary_text,
		on_press = ui.action("invoke_notification", { id = item.id }),
	}, row_children)
end

local function build_flat_notification_card(
	item: NotificationEntry,
	row_w: number,
	now_ms: number,
	font_scale: number,
	mute_focus_target: string
): ViewNode
	local source = Panel.display_source(item)
	local is_critical = item.urgency == "critical"
	local is_unread = not item.read
	local rel_time = Panel.format_relative_time(item.created_at_ms, now_ms)
	local inner_card_w = math.max(0, row_w - 2 * HISTORY_INSET)
	local summary_text = truncate_utf8_chars(collapse_whitespace(item.summary), MAX_SUMMARY_CHARS)
	if summary_text == "" then
		summary_text = source
	end

	local meta_children: { ViewNode } = {
		build_unread_dot_slot(is_unread, is_critical),
		ui.col({ flex = 1, min_width = 0, clip = true }, {
			ui.text(source, {
				key = "notif_source:" .. tostring(item.id),
				font_size = 11,
				font_weight = "semibold",
				color = if is_critical then "text.strong" else "accent.fg",
				ellipsize = true,
			}),
		}),
	}

	if rel_time ~= "" then
		table.insert(
			meta_children,
			ui.text(rel_time, {
				key = "notif_time:" .. tostring(item.id),
				font_size = 11,
				color = if is_critical then "text.strong" else "text.base",
			})
		)
	end

	local mute_app = Panel.mute_target_app(item)
	if mute_app ~= nil then
		local mute_label = "Mute " .. mute_app
		table.insert(
			meta_children,
			ui.button({
				key = "notif_mute_app:" .. tostring(item.id),
				label = "",
				icon = "bell-off",
				variant = "ghost",
				width = 24,
				height = 24,
				align = "center",
				justify = "center",
				padding = 0,
				gap = 0,
				tooltip = mute_label,
				a11y_label = mute_label,
				focus_after_press = mute_focus_target,
				on_press = ui.action("toggle_app_muted", {
					app_name = mute_app,
					muted = true,
				}),
			})
		)
	end

	table.insert(
		meta_children,
		ui.button({
			key = "notif_remove:" .. tostring(item.id),
			label = "",
			icon = "close",
			variant = "ghost",
			width = 24,
			height = 24,
			align = "center",
			justify = "center",
			padding = 0,
			gap = 0,
			tooltip = "Remove notification",
			a11y_label = "Remove notification from " .. source .. ": " .. summary_text,
			on_press = ui.action("remove_history", { id = item.id }),
		})
	)

	local indented_w = math.max(60, inner_card_w - BODY_INDENT)
	local card_children: { ViewNode } = {
		ui.row({
			key = "notif_card_meta:" .. tostring(item.id),
			width = inner_card_w,
			align = "center",
			gap = DOT_GAP,
		}, meta_children),
		ui.box({ padding = { left = BODY_INDENT } }, {
			build_wrapped_text(
				"notif_summary:" .. tostring(item.id),
				summary_text,
				indented_w,
				12.5,
				"semibold",
				"text.strong",
				font_scale,
				2,
				nil
			),
		}),
	}

	local body_preview = truncate_utf8_chars(collapse_whitespace(item.body_plain), MAX_BODY_PREVIEW_CHARS)
	if body_preview ~= "" then
		table.insert(
			card_children,
			ui.box({ padding = { left = BODY_INDENT } }, {
				build_wrapped_text(
					"notif_body:" .. tostring(item.id),
					body_preview,
					indented_w,
					11.5,
					nil,
					if is_critical then "text.strong" else "text.base",
					font_scale,
					3,
					nil
				),
			})
		)
	end

	local actions_row = build_action_row(item, indented_w)
	if actions_row ~= nil then
		table.insert(card_children, ui.box({ padding = { left = BODY_INDENT } }, { actions_row }))
	end

	local bg = "surface.raised"
	local border_color = "border.muted"
	if is_critical then
		bg = "warning.bg"
		border_color = "warning"
	end

	return ui.col({
		key = "notif_card:" .. tostring(item.id),
		width = row_w,
		clip = true,
		padding = { v = 8, h = HISTORY_INSET },
		gap = 3,
		bg = bg,
		border_color = border_color,
		border_width = 1,
		radius = 6,
		hover_bg = "hover",
		a11y_label = "Open notification from " .. source .. ": " .. summary_text,
		on_press = ui.action("invoke_notification", { id = item.id }),
	}, card_children)
end

function Panel.group_history(items: { NotificationEntry }): { AppGroup }
	local groups: { AppGroup } = {}
	local by_key: { [string]: AppGroup } = {}

	for _, item in ipairs(items) do
		local label = Panel.display_source(item)
		local key = string.lower(label)
		local group = by_key[key]
		if group == nil then
			group = {
				key = key,
				label = label,
				glyph = Panel.app_glyph(item),
				mute_app = Panel.mute_target_app(item),
				items = {},
				ids = {},
				unread_count = 0,
			}
			by_key[key] = group
			table.insert(groups, group)
		elseif group.mute_app == nil then
			group.mute_app = Panel.mute_target_app(item)
		end
		table.insert(group.items, item)
		table.insert(group.ids, item.id)
		if not item.read then
			group.unread_count += 1
		end
	end

	return groups
end

local function item_survives_mute(item: NotificationEntry, muted_key: string): boolean
	if muted_key == "" then
		return true
	end
	return normalize_mute_key(item.app_name) ~= muted_key
		and normalize_mute_key(item.desktop_entry) ~= muted_key
end

local function has_surviving_item(items: { NotificationEntry }, muted_key: string): boolean
	for _, item in ipairs(items) do
		if item_survives_mute(item, muted_key) then
			return true
		end
	end
	return false
end

local function next_group_focus_target(groups: { AppGroup }, idx: number): string
	local current_key = normalize_mute_key(groups[idx].mute_app)
	for i = idx + 1, #groups do
		if has_surviving_item(groups[i].items, current_key) then
			return "notif_group_header:" .. groups[i].key
		end
	end
	for i = idx - 1, 1, -1 do
		if has_surviving_item(groups[i].items, current_key) then
			return "notif_group_header:" .. groups[i].key
		end
	end
	return "notif_send_test_btn"
end

local function next_flat_focus_target(
	items: { NotificationEntry },
	idx: number,
	visible_items: { NotificationEntry }
): string
	local current_key = normalize_mute_key(Panel.mute_target_app(items[idx]))
	for i = idx + 1, #items do
		if item_survives_mute(items[i], current_key) then
			return "notif_card:" .. tostring(items[i].id)
		end
	end
	for i = idx - 1, 1, -1 do
		if item_survives_mute(items[i], current_key) then
			return "notif_card:" .. tostring(items[i].id)
		end
	end
	if has_surviving_item(visible_items, current_key) then
		return "notif_clear_btn"
	end
	return "notif_send_test_btn"
end

local function build_group_header(
	state: NotificationsState,
	group: AppGroup,
	row_w: number,
	mute_focus_target: string
): ViewNode
	local collapsed = state.collapsed_groups[group.key] == true
	local chevron = if collapsed then "chevron-right" else "chevron-down"
	local count = string.format(
		"%d notification%s from %s",
		#group.items,
		if #group.items == 1 then "" else "s",
		group.label
	)
	local dismiss = "Dismiss " .. group.label .. " notifications"

	local children: { ViewNode } = {
		ui.icon({
			key = "notif_group_chevron:" .. group.key,
			name = chevron,
			size = 14,
			color = "text.muted",
		}),
		ui.col({ flex = 1, min_width = 0, clip = true }, {
			ui.text(group.label, {
				key = "notif_group_title:" .. group.key,
				font_size = 12.5,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
		}),
	}

	local mute_app = group.mute_app
	if mute_app ~= nil then
		local mute_label = "Mute " .. mute_app
		table.insert(
			children,
			ui.button({
				key = "notif_group_mute:" .. group.key,
				label = "",
				icon = "bell-off",
				variant = "ghost",
				width = 28,
				height = 28,
				align = "center",
				justify = "center",
				padding = 0,
				gap = 0,
				tooltip = mute_label,
				a11y_label = mute_label,
				focus_after_press = mute_focus_target,
				on_press = ui.action("toggle_app_muted", {
					app_name = mute_app,
					muted = true,
				}),
			})
		)
	end

	table.insert(
		children,
		ui.button({
			key = "notif_group_dismiss:" .. group.key,
			label = string.format("Dismiss %d", #group.items),
			variant = "default",
			height = 28,
			padding = { h = 8 },
			tooltip = dismiss,
			a11y_label = dismiss,
			on_press = ui.action("dismiss_group", {
				group = group.key,
				ids = group.ids,
			}),
		})
	)

	return ui.row({
		key = "notif_group_header:" .. group.key,
		width = row_w,
		align = "center",
		gap = 6,
		padding = { v = 8, h = HISTORY_INSET },
		corners = if collapsed then { 6, 6, 6, 6 } else { 6, 6, 0, 0 },
		hover_bg = "hover",
		a11y_label = (if collapsed then "Expand " else "Collapse ") .. count,
		on_press = ui.action("toggle_group", { group = group.key }),
	}, children)
end

local function build_standby_banner(state: NotificationsState, inner_width: number, font_scale: number): ViewNode
	local owner = if type(state.owner_name) == "string" then trim(state.owner_name) else ""
	local detail = if owner ~= ""
		then string.format("%s handles notifications.", owner)
		else "Another daemon handles notifications."
	local full_text = "Standby. " .. detail
	local text_w = math.max(100, inner_width - 23)
	local lines = wrap_text_lines(full_text, text_w, 11.5 * font_scale, false, 3)
	local text_nodes: { ViewNode } = {}
	local prefix = "Standby."
	for idx, line in ipairs(lines) do
		if idx == 1 and string.sub(line, 1, #prefix) == prefix then
			local rest = trim(string.sub(line, #prefix + 1))
			local first_children: { ViewNode } = {
				ui.text(prefix, {
					key = "notif_standby_title",
					font_size = 11.5,
					font_weight = "semibold",
					color = "warning",
				}),
			}
			if rest ~= "" then
				table.insert(
					first_children,
					ui.col({ flex = 1, min_width = 0, clip = true }, {
						ui.text(rest, {
							key = "notif_standby_text",
							font_size = 11.5,
							color = "text.base",
							ellipsize = true,
						}),
					})
				)
			end
			table.insert(
				text_nodes,
				ui.row({
					width = text_w,
					min_width = 0,
					align = "center",
					gap = 4,
				}, first_children)
			)
		else
			table.insert(
				text_nodes,
				ui.text(line, {
					key = if idx == 1 then "notif_standby_text" else ("notif_standby_text:l" .. tostring(idx)),
					font_size = 11.5,
					color = "text.base",
					ellipsize = true,
				})
			)
		end
	end
	return ui.row({
		key = "notif_standby_banner",
		width = inner_width,
		clip = true,
		align = "start",
		gap = 8,
		padding = { v = 2 },
	}, {
		ui.box({ padding = { top = 1 } }, {
			ui.icon({ name = "info", size = 15, color = "warning" }),
		}),
		ui.col({ flex = 1, min_width = 0, gap = 1 }, text_nodes),
	})
end

function Panel.render(state: NotificationsState, panel_ctx: PanelCtx, now_ms_override: number?): ViewNode
	local inner_width = if type(panel_ctx.width) == "number" and panel_ctx.width > 0 then panel_ctx.width else 356
	local font_scale = if type(panel_ctx.font_scale) == "number" and panel_ctx.font_scale > 0
		then math.clamp(panel_ctx.font_scale, 0.75, 2.0)
		else 1.0
	local raw_max_h = if type(panel_ctx.max_height) == "number" and panel_ctx.max_height > 0
		then panel_ctx.max_height
		else 560
	local compact = raw_max_h < 340
	local gap = if compact then 6 else 10
	local row_width = inner_width
	local now_ms = if type(now_ms_override) == "number" then now_ms_override else os.time() * 1000

	local visible_items = Panel.visible_history(state)
	local visible_count = #visible_items
	local unread_count = Panel.visible_unread_count(state)
	local show_unread_bar = visible_count > 0 and unread_count > 0
	local show_standby = not state.owned_dbus

	local line_scale = 1.25 * font_scale
	local hero_height = math.max(32, math.ceil(15 * line_scale) + 12)
	local unread_bar_height = if show_unread_bar then math.max(28, math.ceil(12 * line_scale) + 10) else 0
	local filter_height = if visible_count > 0 then 32 else 0
	local history_header_height = if visible_count > 0 then math.max(30, math.ceil(11 * line_scale) + 12) else 0
	local standby_lines = if show_standby
		then math.max(
			1,
			#wrap_text_lines(
				"Standby. "
					.. (
						if type(state.owner_name) == "string" and trim(state.owner_name) ~= ""
							then string.format("%s handles notifications.", trim(state.owner_name))
							else "Another daemon handles notifications."
					),
				math.max(100, inner_width - 23),
				11.5 * font_scale,
				false,
				3
			)
		)
		else 0
	local standby_height = if show_standby then math.max(22, math.ceil(11.5 * line_scale * standby_lines) + 8) else 0
	local settings_height = if show_standby then 34 else 30

	local pin_controls_outside = not compact
	local pin_standby_outside = show_standby and not compact

	local fixed_gaps = 3 * gap
	if pin_controls_outside then
		if show_unread_bar then
			fixed_gaps += gap
		end
		if visible_count > 0 then
			fixed_gaps += 2 * gap
		end
	end
	if pin_standby_outside then
		fixed_gaps += gap
	end
	local scroll_max_h = raw_max_h - hero_height - 2 - settings_height - fixed_gaps - 6
	if pin_controls_outside then
		scroll_max_h -= unread_bar_height + filter_height + history_header_height
	end
	if pin_standby_outside then
		scroll_max_h -= standby_height
	end

	local dnd_toggle_w = math.min(
		math.floor(inner_width * 0.46),
		math.max(88, math.ceil(36 * font_scale) + 52)
	)
	local hero_row = ui.row({
		key = "notif_hero",
		width = inner_width,
		align = "center",
		gap = 8,
	}, {
		ui.icon({
			key = "notif_hero_icon",
			name = if state.dnd then "bell-off" else "bell",
			size = 18,
			color = if state.dnd then "warning" else "text.strong",
		}),
		ui.col({ flex = 1, min_width = 0 }, {
			ui.text("Notifications", {
				key = "notif_hero_title",
				font_size = 15,
				font_weight = "bold",
				color = "text.strong",
				ellipsize = true,
			}),
		}),
		ui.toggle({
			key = "notif_dnd_toggle",
			label = "DND",
			a11y_label = "Do Not Disturb",
			width = dnd_toggle_w,
			padding = { h = 6 },
			gap = 6,
			tooltip = "Toggle Do Not Disturb",
			checked = state.dnd,
			on_change = "toggle_dnd",
		}),
	})

	local unread_bar_node: ViewNode? = nil
	if show_unread_bar then
		unread_bar_node = ui.row({
			key = "notif_unread_bar",
			width = inner_width,
			align = "center",
			gap = 6,
		}, {
			ui.col({ flex = 1, min_width = 0, clip = true }, {
				ui.text(string.format("%d unread", unread_count), {
					key = "notif_unread_summary",
					font_size = 12,
					font_weight = "semibold",
					color = "accent.fg",
					ellipsize = true,
				}),
			}),
			ui.button({
				key = "notif_mark_all_read_btn",
				label = "Mark all read",
				icon = "check",
				variant = "ghost",
				height = 26,
				padding = { h = 6 },
				tooltip = "Mark all notifications as read",
				a11y_label = "Mark all read",
				on_press = "mark_all_read",
			}),
		})
	end

	local view_filter_node: ViewNode? = nil
	local history_header_node: ViewNode? = nil
	if visible_count > 0 then
		view_filter_node = ui.segmented({
			key = "notif_view_filter",
			a11y_label = "Notification history view",
			width = inner_width,
			selected = state.view_mode,
			options = {
				{ value = "all", label = "All" },
				{ value = "unread", label = "Unread" },
				{ value = "grouped", label = "Grouped" },
			},
			on_change = "set_view_mode",
		})
		history_header_node = ui.row({
			key = "notif_history_header",
			width = inner_width,
			align = "center",
			gap = 8,
		}, {
			ui.col({ flex = 1, min_width = 0, clip = true }, {
				ui.text("HISTORY", {
					key = "notif_history_heading",
					font_size = 11,
					font_weight = "bold",
					color = "text.muted",
					ellipsize = true,
				}),
			}),
			ui.button({
				key = "notif_clear_btn",
				label = "Clear",
				icon = "trash",
				variant = "default",
				height = 28,
				padding = { h = 10 },
				tooltip = "Clear notification history",
				a11y_label = if visible_count == 1
					then "Clear 1 notification"
					else string.format("Clear %d notifications", visible_count),
				on_press = "clear_history",
			}),
		})
	end

	local root_children: { ViewNode } = {
		hero_row,
		ui.separator({ width = inner_width }),
	}
	local list_children: { ViewNode } = {}

	if pin_controls_outside then
		if unread_bar_node ~= nil then
			table.insert(root_children, unread_bar_node)
		end
		if view_filter_node ~= nil then
			table.insert(root_children, view_filter_node)
		end
		if history_header_node ~= nil then
			table.insert(root_children, history_header_node)
		end
	else
		if unread_bar_node ~= nil then
			table.insert(list_children, unread_bar_node)
		end
		if view_filter_node ~= nil then
			table.insert(list_children, view_filter_node)
		end
		if history_header_node ~= nil then
			table.insert(list_children, history_header_node)
		end
	end

	if show_standby and not pin_standby_outside then
		table.insert(list_children, build_standby_banner(state, inner_width, font_scale))
	end

	if visible_count == 0 then
		local empty_inner_w = math.max(120, inner_width - 34)
		table.insert(
			list_children,
			ui.col({
				key = "notif_empty_state",
				width = inner_width,
				clip = true,
				align = "center",
				padding = { v = if compact then 10 else 24, h = 16 },
				gap = 8,
				bg = "surface.raised",
				border_color = "border.muted",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({
					name = if state.dnd then "bell-off" else "bell",
					size = 24,
					color = if state.dnd then "warning" else "text.muted",
				}),
				ui.text(if state.dnd then "Do Not Disturb is enabled" else "All caught up", {
					key = "notif_empty_title",
					font_size = 13,
					font_weight = "semibold",
					color = "text.strong",
					align = "center",
				}),
				build_wrapped_text(
					"notif_empty_body",
					if state.dnd
						then "Incoming notifications are silenced and saved here."
						else "New notifications will appear here.",
					empty_inner_w,
					11,
					nil,
					"text.base",
					font_scale,
					2,
					"center"
				),
				ui.button({
					key = "notif_send_test_btn",
					label = "Send test",
					icon = "bell",
					variant = "default",
					height = 30,
					padding = { h = 12 },
					tooltip = "Send a local test notification",
					on_press = "send_test",
				}),
			})
		)
	elseif state.view_mode == "grouped" then
		local groups = Panel.group_history(visible_items)
		for idx, group in ipairs(groups) do
			local group_nodes: { ViewNode } = {
				build_group_header(state, group, row_width, next_group_focus_target(groups, idx)),
			}
			if state.collapsed_groups[group.key] ~= true then
				for _, item in ipairs(group.items) do
					table.insert(group_nodes, ui.separator({ width = row_width }))
					table.insert(
						group_nodes,
						build_group_item_row(item, row_width, now_ms, font_scale)
					)
				end
			end
			table.insert(
				list_children,
				ui.col({
					key = "notif_group:" .. group.key,
					width = row_width,
					clip = true,
					gap = 0,
					bg = "surface.raised",
					border_color = "border.muted",
					border_width = 1,
					radius = 6,
				}, group_nodes)
			)
		end
	else
		local filtered: { NotificationEntry } = {}
		for _, item in ipairs(visible_items) do
			if state.view_mode ~= "unread" or not item.read then
				table.insert(filtered, item)
			end
		end

		if #filtered == 0 then
			table.insert(
				list_children,
				ui.col({
					key = "notif_unread_empty",
					width = row_width,
					align = "center",
					justify = "center",
					padding = { v = 20, h = 12 },
					gap = 6,
					bg = "surface.raised",
					border_color = "border.muted",
					border_width = 1,
					radius = 6,
				}, {
					ui.icon({ name = "bell", size = 20, color = "text.muted" }),
					ui.text("No unread notifications", {
						font_size = 12,
						font_weight = "semibold",
						color = "text.strong",
					}),
				})
			)
		else
			for idx, item in ipairs(filtered) do
				table.insert(
					list_children,
					build_flat_notification_card(
						item,
						row_width,
						now_ms,
						font_scale,
						next_flat_focus_target(filtered, idx, visible_items)
					)
				)
			end
		end
	end

	table.insert(
		root_children,
		ui.scroll({
			key = "notif_panel_scroll",
			width = inner_width,
			axis = "vertical",
			max_height = math.max(0, scroll_max_h),
			clip = true,
			padding = { top = 1, bottom = 4 },
			gap = 8,
		}, list_children)
	)
	table.insert(root_children, ui.separator({ width = inner_width }))
	if pin_standby_outside then
		table.insert(root_children, build_standby_banner(state, inner_width, font_scale))
	end
	table.insert(
		root_children,
		ui.button({
			key = "notif_settings_btn",
			width = inner_width,
			height = settings_height,
			label = if show_standby then "Review notification settings" else "Notification settings",
			icon = "settings",
			variant = if show_standby then "default" else "ghost",
			tooltip = "Open Kylver notification settings",
			on_press = "open_settings",
		})
	)

	return ui.col({
		key = "notif_panel_root",
		width = inner_width,
		gap = gap,
		on_key = "panel_key",
	}, root_children)
end

return Panel
