--!strict
-- SPDX-License-Identifier: MIT

-- kylver.notifications/panel.luau
-- Notification Center bar widget and history panel ViewNode builders.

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
	items: { NotificationEntry },
	ids: { number },
	unread_count: number,
}

local Panel = {}

local MAX_VISIBLE_ACTIONS = 3
local MAX_SUMMARY_CHARS = 96
local MAX_BODY_PREVIEW_CHARS = 140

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
	-- The display label can be a web origin or the synthetic "Notification".
	return sender_id(item.app_name) or sender_id(item.desktop_entry)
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
	if state.dnd then
		if state.unread_count > 0 then
			return string.format("Do Not Disturb: On (%d unread)", state.unread_count)
		end
		return "Do Not Disturb: On"
	end
	if state.unread_count > 0 then
		return string.format("Notifications · %d unread", state.unread_count)
	end
	return "Notifications · All caught up"
end

function Panel.render_bar(state: NotificationsState, monitor_ctx: MonitorCtx): ViewNode
	local monitor_name = monitor_ctx.monitor_name
	local active_on_monitor = monitor_ctx.panel_open == true
	local vertical = monitor_ctx.vertical == true
	local glyph = if state.dnd then "󰂛" else "󰂚"
	local label = Panel.format_unread_badge(state.unread_count, state.show_unread_count)
	local name = Panel.bar_tooltip(state)
	local accessible = if state.dnd then "Notifications · " .. name else name

	local color: string? = nil
	if state.dnd then
		color = "urgent"
	elseif state.unread_count > 0 then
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
				glyph = glyph,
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

local function is_app_muted(state: NotificationsState, app_name: string): boolean
	local key = string.lower(trim(app_name))
	if key == "" then
		return false
	end
	return state.muted_apps[key] == true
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

local HISTORY_INSET = 10

local function build_notification_card(
	state: NotificationsState,
	item: NotificationEntry,
	row_w: number,
	now_ms: number,
	font_scale: number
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

	local icon_node: ViewNode
	if type(item.app_icon_path) == "string" and item.app_icon_path ~= "" then
		icon_node = ui.image({
			key = "notif_icon_img:" .. tostring(item.id),
			source = item.app_icon_path,
			width = 16,
			height = 16,
			decode_width = 32,
			decode_height = 32,
			fit = "contain",
			symbolic_tint = item.app_icon_symbolic,
		})
	else
		icon_node = ui.icon({
			key = "notif_icon:" .. tostring(item.id),
			glyph = Panel.app_glyph(item),
			size = 14,
			color = if is_critical then "urgent" elseif is_unread then "accent.fg" else "text.muted",
		})
	end

	local meta_children: { ViewNode } = {
		icon_node,
		ui.col({ flex = 1, min_width = 0, clip = true }, {
			ui.text(string.upper(source), {
				key = "notif_source:" .. tostring(item.id),
				font_size = 10,
				font_weight = "semibold",
				color = if is_critical then "urgent" else "accent.fg",
				ellipsize = true,
			}),
		}),
	}

	if rel_time ~= "" then
		table.insert(
			meta_children,
			ui.text(rel_time, {
				key = "notif_time:" .. tostring(item.id),
				font_size = 10,
				color = "text.muted",
			})
		)
	end

	local mute_app = Panel.mute_target_app(item)
	if mute_app ~= nil then
		local muted = is_app_muted(state, mute_app)
		local mute_label = if muted then ("Unmute " .. mute_app) else ("Mute " .. mute_app)
		table.insert(
			meta_children,
			ui.button({
				key = "notif_mute_app:" .. tostring(item.id),
				label = "",
				icon = if muted then "󰂚" else "󰂛",
				variant = if muted then "danger" else "ghost",
				width = 24,
				height = 24,
				align = "center",
				justify = "center",
				padding = 0,
				gap = 0,
				tooltip = mute_label,
				a11y_label = mute_label,
				on_press = ui.action("toggle_app_muted", {
					app_name = mute_app,
					muted = not muted,
				}),
			})
		)
	end

	table.insert(
		meta_children,
		ui.button({
			key = "notif_remove:" .. tostring(item.id),
			label = "",
			icon = "󰅖",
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

	local card_children: { ViewNode } = {
		ui.row({
			key = "notif_card_meta:" .. tostring(item.id),
			width = inner_card_w,
			align = "center",
			gap = 6,
		}, meta_children),
		build_wrapped_text(
			"notif_summary:" .. tostring(item.id),
			summary_text,
			inner_card_w,
			12.5,
			"bold",
			"text.strong",
			font_scale,
			2,
			nil
		),
	}

	local body_preview = truncate_utf8_chars(collapse_whitespace(item.body_plain), MAX_BODY_PREVIEW_CHARS)
	if body_preview ~= "" then
		table.insert(
			card_children,
			build_wrapped_text(
				"notif_body:" .. tostring(item.id),
				body_preview,
				inner_card_w,
				11.5,
				nil,
				"text.muted",
				font_scale,
				3,
				nil
			)
		)
	end

	local actions = visible_actions(item)
	if #actions > 0 then
		local action_gap = 6
		local action_max_w = math.max(48, math.floor((inner_card_w - action_gap * (#actions - 1)) / #actions))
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
		table.insert(
			card_children,
			ui.row({
				key = "notif_actions:" .. tostring(item.id),
				width = inner_card_w,
				align = "center",
				gap = action_gap,
				padding = { top = 2 },
			}, action_buttons)
		)
	end

	local bg = "surface.raised"
	local border_color = "border.muted"
	if is_critical then
		bg = "urgent.bg"
		border_color = "urgent"
	elseif is_unread then
		bg = "accent.bg"
		border_color = "accent"
	end

	return ui.col({
		key = "notif_card:" .. tostring(item.id),
		width = row_w,
		clip = true,
		padding = { v = 8, h = HISTORY_INSET },
		gap = 4,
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
				items = {},
				ids = {},
				unread_count = 0,
			}
			by_key[key] = group
			table.insert(groups, group)
		end
		table.insert(group.items, item)
		table.insert(group.ids, item.id)
		if not item.read then
			group.unread_count += 1
		end
	end

	return groups
end

local function build_group_header(state: NotificationsState, group: AppGroup, row_w: number): ViewNode
	local collapsed = state.collapsed_groups[group.key] == true
	local chevron = if collapsed then "󰅂" else "󰅀"
	local count = string.format(
		"%d notification%s from %s",
		#group.items,
		if #group.items == 1 then "" else "s",
		group.label
	)
	local dismiss = "Dismiss " .. group.label .. " notifications"

	return ui.row({
		key = "notif_group_header:" .. group.key,
		width = row_w,
		align = "center",
		gap = 6,
		padding = { v = 6, h = HISTORY_INSET },
		bg = "surface.raised",
		border_color = "border.muted",
		border_width = 1,
		radius = 6,
		hover_bg = "hover",
		a11y_label = (if collapsed then "Expand " else "Collapse ") .. count,
		on_press = ui.action("toggle_group", { group = group.key }),
	}, {
		ui.icon({
			key = "notif_group_chevron:" .. group.key,
			glyph = chevron,
			size = 13,
			color = "text.muted",
		}),
		ui.icon({
			glyph = group.glyph,
			size = 14,
			color = if group.unread_count > 0 then "accent.fg" else "text.muted",
		}),
		ui.col({ flex = 1, min_width = 0, clip = true }, {
			ui.text(group.label, {
				key = "notif_group_title:" .. group.key,
				font_size = 12,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
		}),
		ui.box({
			key = "notif_group_count:" .. group.key,
			a11y_label = count,
			padding = { h = 6, v = 1 },
			radius = 999,
			bg = if group.unread_count > 0 then "accent" else "surface.raised",
			border_color = if group.unread_count > 0 then "accent" else "border.muted",
			border_width = 1,
		}, {
			ui.text(tostring(#group.items), {
				font_size = 10,
				font_weight = "semibold",
				color = if group.unread_count > 0 then "text.inverse" else "text.muted",
			}),
		}),
		ui.button({
			key = "notif_group_dismiss:" .. group.key,
			label = "",
			icon = "󰅖",
			variant = "ghost",
			width = 24,
			height = 24,
			align = "center",
			justify = "center",
			padding = 0,
			gap = 0,
			tooltip = dismiss,
			a11y_label = dismiss,
			on_press = ui.action("dismiss_group", {
				group = group.key,
				ids = group.ids,
			}),
		}),
	})
end

-- Muting removes the sender's history cards, including their action buttons.
local function unmute_controls(apps: { string }, width: number): { ViewNode }
	local buttons: { ViewNode } = {}
	for _, app in ipairs(apps) do
		local label = "Unmute " .. app
		table.insert(buttons, ui.button({
			key = "notif_unmute_app:" .. app,
			label = label,
			tooltip = label,
			variant = "ghost",
			width = width,
			height = 30,
			min_height = 30,
			clip = true,
			on_press = ui.action("toggle_app_muted", { app_name = app, muted = false }),
		}))
	end
	return buttons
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
	local gap = if compact then 5 else 10
	local row_width = inner_width
	local now_ms = if type(now_ms_override) == "number" then now_ms_override else os.time() * 1000

	local history_count = #state.history
	local show_unread_bar = history_count > 0 and state.unread_count > 0
	-- Only the hero, optional unread bar, separators and settings stay outside the scroll.
	local line_scale = 1.25 * font_scale
	local hero_height = math.max(38, math.ceil((14 + 11) * line_scale) + 2)
	local unread_bar_height = if show_unread_bar
		then math.max(30, math.ceil(12 * line_scale) + 12) + gap
		else 0
	local scroll_max_h = raw_max_h - hero_height - unread_bar_height - 2 - 30 - 4 * gap
	local hero_subtitle: string
	if state.dnd then
		hero_subtitle = "Do Not Disturb"
	elseif history_count > 0 then
		hero_subtitle = string.format("%d recent", history_count)
	else
		hero_subtitle = "All caught up"
	end

	local trailing_controls: { ViewNode } = {}
	if history_count > 0 then
		table.insert(
			trailing_controls,
			ui.button({
				key = "notif_clear_btn",
				label = "Clear",
				variant = "ghost",
				padding = { h = 8 },
				tooltip = "Clear notification history",
				a11y_label = "Clear notification history",
				on_press = "clear_history",
			})
		)
	end
	table.insert(
		trailing_controls,
		ui.toggle({
			key = "notif_dnd_toggle",
			label = "DND",
			a11y_label = "Do Not Disturb",
			width = 90,
			padding = { h = 6 },
			gap = 4,
			tooltip = "Toggle Do Not Disturb",
			checked = state.dnd,
			on_change = "toggle_dnd",
		})
	)

	local hero_row = ui.row({
		key = "notif_hero",
		width = inner_width,
		align = "center",
		gap = 8,
	}, {
		ui.box({
			key = "notif_hero_badge",
			width = 38,
			height = 38,
			align = "center",
			justify = "center",
			radius = 6,
			bg = if state.dnd then "urgent.bg" elseif state.unread_count > 0 then "accent.bg" else "surface.raised",
			border_color = if state.dnd then "urgent" elseif state.unread_count > 0 then "accent" else "border.muted",
			border_width = 1,
		}, {
			ui.icon({
				glyph = if state.dnd then "󰂛" else "󰂚",
				size = 18,
				color = if state.dnd then "urgent" elseif state.unread_count > 0 then "accent.fg" else "text.muted",
			}),
		}),
		ui.col({ flex = 1, min_width = 0, clip = true, gap = 2 }, {
			ui.text("Notifications", {
				key = "notif_hero_title",
				font_size = 14,
				font_weight = "semibold",
				color = "text.strong",
				ellipsize = true,
			}),
			ui.text(hero_subtitle, {
				key = "notif_hero_subtitle",
				font_size = 11,
				color = if state.dnd then "urgent" else "text.muted",
				ellipsize = true,
			}),
		}),
		ui.row({ align = "center", gap = 4 }, trailing_controls),
	})

	local root_children: { ViewNode } = {
		hero_row,
	}
	if show_unread_bar then
		table.insert(
			root_children,
			ui.row({
				key = "notif_unread_bar",
				width = inner_width,
				align = "center",
				gap = 6,
			}, {
				ui.col({ flex = 1, min_width = 0, clip = true }, {
					ui.text(string.format("%d unread", state.unread_count), {
						key = "notif_unread_summary",
						font_size = 11,
						font_weight = "semibold",
						color = "accent.fg",
						ellipsize = true,
					}),
				}),
				ui.button({
					key = "notif_mark_all_read_btn",
					label = "Mark all read",
					icon = "󰄬",
					variant = "ghost",
					padding = { h = 8, v = 3 },
					tooltip = "Mark all notifications as read",
					a11y_label = "Mark all read",
					on_press = "mark_all_read",
				}),
			})
		)
	end
	table.insert(root_children, ui.separator({ width = inner_width }))

	local list_children = unmute_controls(Panel.muted_apps(state), inner_width)
	if not state.owned_dbus then
		local standby_msg = if type(state.owner_name) == "string" and trim(state.owner_name) ~= ""
			then string.format("Standby · %s owns org.freedesktop.Notifications", trim(state.owner_name))
			else "Standby · Another daemon owns org.freedesktop.Notifications"
		local standby_text_w = math.max(120, inner_width - 42)
		table.insert(
			list_children,
			ui.row({
				key = "notif_standby_banner",
				width = inner_width,
				clip = true,
				align = "center",
				gap = 6,
				padding = { v = 6, h = 10 },
				bg = "urgent.bg",
				border_color = "urgent",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({ glyph = "󰀦", size = 14, color = "urgent" }),
				build_wrapped_text(
					"notif_standby_text",
					standby_msg,
					standby_text_w,
					11,
					nil,
					"urgent",
					font_scale,
					2,
					nil
				),
			})
		)
	end

	if history_count == 0 then
		local empty_inner_w = math.max(120, inner_width - 34)
		table.insert(
			list_children,
			ui.col({
				key = "notif_empty_state",
				width = inner_width,
				clip = true,
				align = "center",
				padding = { v = if compact then 6 else 24, h = 16 },
				gap = 8,
				bg = "surface.raised",
				border_color = "border.muted",
				border_width = 1,
				radius = 6,
			}, {
				ui.icon({
					glyph = if state.dnd then "󰂛" else "󰂚",
					size = 24,
					color = if state.dnd then "urgent" else "text.muted",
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
					"text.muted",
					font_scale,
					2,
					"center"
				),
				ui.button({
					key = "notif_send_test_btn",
					label = "Send test",
					icon = "󰂚",
					variant = "ghost",
					padding = { h = 10, v = 4 },
					tooltip = "Send a local test notification",
					on_press = "send_test",
				}),
			})
		)
	else
		table.insert(
			list_children,
			1,
			ui.segmented({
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
		)

		if state.view_mode == "grouped" then
			local groups = Panel.group_history(state.history)
			for _, group in ipairs(groups) do
				local group_nodes: { ViewNode } = {
					build_group_header(state, group, row_width),
				}
				if state.collapsed_groups[group.key] ~= true then
					for _, item in ipairs(group.items) do
						table.insert(
							group_nodes,
							build_notification_card(state, item, row_width, now_ms, font_scale)
						)
					end
				end
				table.insert(
					list_children,
					ui.col({
						key = "notif_group:" .. group.key,
						width = row_width,
						gap = 6,
					}, group_nodes)
				)
			end
		else
			local filtered: { NotificationEntry } = {}
			for _, item in ipairs(state.history) do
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
						ui.icon({ glyph = "󰂚", size = 20, color = "text.muted" }),
						ui.text("No unread notifications", {
							font_size = 12,
							font_weight = "semibold",
							color = "text.strong",
						}),
					})
				)
			else
				for _, item in ipairs(filtered) do
					table.insert(
						list_children,
						build_notification_card(state, item, row_width, now_ms, font_scale)
					)
				end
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
	table.insert(
		root_children,
		ui.button({
			key = "notif_settings_btn",
			width = inner_width,
			label = "Notification settings",
			icon = "󰒓",
			variant = "ghost",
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
