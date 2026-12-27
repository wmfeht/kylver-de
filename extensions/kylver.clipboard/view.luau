--!strict
-- SPDX-License-Identifier: MIT

export type ClipboardItem = {
	id: string,
	entry_type: "text" | "image",
	text: string,
	path: string,
	mime: string,
	captured_at: string,
	pinned: boolean,
	width: number?,
	height: number?,
	size_bytes: number?,
	char_count: number,
	preview: string,
	meta_label: string,
	search_blob: string,
}

export type ClipboardConfig = {
	max_visible: number,
	decode_max_px: number,
}

export type ClipboardState = {
	config: ClipboardConfig,
	entries: { ClipboardItem },
	filtered: { ClipboardItem },
	query: string,
	selected: number,
	clear_confirm: boolean,
	clear_include_pinned: boolean,
	clear_timer_id: string?,
	clear_timer_gen: number,
	clear_timer_active_gen: number,
	opened: boolean,
}

local View = {}

View.THUMB_DECODE_PX = 64
View.MAX_THUMB_WINDOW_RADIUS = 28
View.MAX_DETAIL_CHARS = 1200

local BAR_CLIPBOARD_GLYPH = "󰅌"

function View.sanitize_image_path(raw: string): string?
	local leading = string.gsub(raw, "^%s+", "")
	local s = (string.gsub(leading, "%s+$", ""))
	if s == "" then
		return nil
	end
	if string.find(s, "[%z\1-\31\127]") ~= nil then
		return nil
	end
	if string.find(s, "\\", 1, true) ~= nil then
		return nil
	end
	if string.sub(s, 1, 1) ~= "/" then
		return nil
	end
	for seg in string.gmatch(s, "[^/]+") do
		if seg == ".." then
			return nil
		end
	end
	return s
end

function View.utf8_truncate(s: string, max_chars: number): string
	if max_chars <= 0 then
		return ""
	end
	if #s <= max_chars then
		return s
	end
	local count = 0
	local n = math.min(#s, max_chars * 4 + 4)
	local i = 1
	while i <= n do
		local b = string.byte(s, i)
		if b ~= nil and (b < 0x80 or b >= 0xC0) then
			if count == max_chars then
				return string.sub(s, 1, i - 1) .. "…"
			end
			count += 1
		end
		i += 1
	end
	if #s > n then
		local cut = n
		while cut > 1 do
			local b = string.byte(s, cut)
			if b ~= nil and b >= 0x80 and b <= 0xBF then
				cut -= 1
			else
				break
			end
		end
		return string.sub(s, 1, cut - 1) .. "…"
	end
	return s
end

function View.format_bytes(bytes: number?): string
	if bytes == nil or bytes <= 0 then
		return ""
	end
	if bytes < 1024 then
		return string.format("%d B", math.floor(bytes))
	elseif bytes < 1024 * 1024 then
		return string.format("%.1f KB", bytes / 1024)
	else
		return string.format("%.1f MB", bytes / (1024 * 1024))
	end
end

local function trim(s: string): string
	local leading = string.gsub(s, "^%s+", "")
	return (string.gsub(leading, "%s+$", ""))
end

local function sanitize_detail_text(raw_text: string): string
	local truncated = View.utf8_truncate(raw_text, View.MAX_DETAIL_CHARS)
	local normalized = string.gsub(truncated, "\r\n", "\n")
	normalized = string.gsub(normalized, "\r", "\n")
	return (string.gsub(normalized, "[%z\1-\8\11-\31\127]", " "))
end

local function count_pinned(entries: { ClipboardItem }): number
	local n = 0
	for _, entry in ipairs(entries) do
		if entry.pinned then
			n += 1
		end
	end
	return n
end

local function pin_noun(count: number): string
	return if count == 1 then "pin" else "pins"
end

local function entry_noun(count: number): string
	return if count == 1 then "entry" else "entries"
end

local function item_summary(total_entries: number, pinned_count: number): string
	local count_text = if total_entries == 1
		then "1 item"
		else (tostring(total_entries) .. " items")
	if pinned_count > 0 then
		return count_text .. string.format(" · %d pinned", pinned_count)
	end
	return count_text
end

local function match_count_label(has_query: boolean, total_filtered: number, total_entries: number): string
	if has_query then
		return if total_filtered == 1
			then "1 match"
			else (tostring(total_filtered) .. " matches")
	end
	return if total_entries == 1
		then "1 item"
		else (tostring(total_entries) .. " items")
end

local function clear_unpinned_label(unpinned_count: number): string
	return string.format("Clear %d unpinned", unpinned_count)
end

local function delete_all_label(total_entries: number, pinned_count: number): string
	if total_entries == 1 then
		return if pinned_count > 0 then "Delete 1 pinned entry" else "Delete 1 entry"
	end
	if pinned_count > 0 then
		return string.format(
			"Delete all %d, including %d %s",
			total_entries,
			pinned_count,
			pin_noun(pinned_count)
		)
	end
	return string.format("Delete all %d", total_entries)
end

local function clear_confirm_footer_hint(
	total_entries: number,
	pinned_count: number,
	clear_include_pinned: boolean
): string
	if clear_include_pinned or pinned_count == 0 then
		return string.format("Enter: %s · Esc: Cancel", delete_all_label(total_entries, pinned_count))
	end
	local unpinned_count = total_entries - pinned_count
	if unpinned_count == 0 then
		if total_entries == 1 then
			return "No unpinned items · Red deletes 1 pinned entry · Esc: Cancel"
		end
		return string.format(
			"No unpinned items · Red deletes all %d (%d %s) · Esc: Cancel",
			total_entries,
			pinned_count,
			pin_noun(pinned_count)
		)
	end
	return string.format(
		"Enter: Clear %d unpinned · Red deletes all %d (%d %s) · Esc: Cancel",
		unpinned_count,
		total_entries,
		pinned_count,
		pin_noun(pinned_count)
	)
end

local function build_clear_confirm_bar(
	width: number,
	stacked: boolean,
	item_radius: number,
	total_entries: number,
	pinned_count: number,
	clear_include_pinned: boolean
): ViewNode
	local unpinned_count = total_entries - pinned_count
	local wipe_mode = clear_include_pinned or pinned_count == 0
	local buttons: { ViewNode } = {
		ui.button({
			key = "clipboard-clear-cancel-btn",
			motion = "none",
			label = "Cancel",
			variant = "ghost",
			padding = { v = 6, h = if stacked then 8 else 10 },
			font_size = 12,
			tooltip = "Cancel clear (Esc)",
			on_press = ui.action("cancel_clear"),
		}),
	}
	if wipe_mode then
		local tooltip = if pinned_count > 0
			then string.format(
				"Permanently delete all %d %s including %d %s (Enter)",
				total_entries,
				entry_noun(total_entries),
				pinned_count,
				pin_noun(pinned_count)
			)
			else string.format(
				"Permanently delete %s (Enter)",
				if total_entries == 1
					then "1 entry"
					else ("all " .. tostring(total_entries) .. " entries")
			)
		local action = if clear_include_pinned
			then ui.action("clear_all")
			else ui.action("clear", { include_pinned = false })
		table.insert(
			buttons,
			ui.button({
				key = "clipboard-clear-btn",
				motion = "none",
				label = delete_all_label(total_entries, pinned_count),
				variant = "danger",
				padding = { v = 6, h = 12 },
				font_size = 12,
				tooltip = tooltip,
				on_press = action,
			})
		)
	else
		if unpinned_count > 0 then
			table.insert(
				buttons,
				ui.button({
					key = "clipboard-clear-btn",
					motion = "none",
					label = clear_unpinned_label(unpinned_count),
					variant = "default",
					padding = { v = 6, h = 12 },
					font_size = 12,
					tooltip = string.format(
						"Clear %d unpinned %s and keep %d %s (Enter)",
						unpinned_count,
						entry_noun(unpinned_count),
						pinned_count,
						pin_noun(pinned_count)
					),
					on_press = ui.action("clear", { include_pinned = false }),
				})
			)
		end
		table.insert(
			buttons,
			ui.button({
				key = "clipboard-clear-all-btn",
				motion = "none",
				label = delete_all_label(total_entries, pinned_count),
				variant = "danger",
				padding = { v = 6, h = 12 },
				font_size = 12,
				tooltip = string.format(
					"Permanently delete all %d %s including %d %s",
					total_entries,
					entry_noun(total_entries),
					pinned_count,
					pin_noun(pinned_count)
				),
				on_press = ui.action("clear_all"),
			})
		)
	end

	local border_color = if wipe_mode then "danger" else "border"
	if stacked and pinned_count > 0 then
		local top_row: { ViewNode } = {}
		for i = 1, #buttons - 1 do
			table.insert(top_row, buttons[i])
		end
		return ui.col({
			key = "clipboard-clear-confirm-bar",
			motion = "none",
			width = width,
			padding = { v = 5, h = 8 },
			radius = item_radius,
			bg = "surface.raised",
			border_color = border_color,
			border_width = 1,
			gap = 6,
			align = "end",
		}, {
			ui.row({
				key = "clipboard-clear-confirm-actions",
				width = width - 16,
				align = "center",
				justify = "end",
				gap = 8,
			}, top_row),
			buttons[#buttons],
		})
	end

	return ui.row({
		key = "clipboard-clear-confirm-bar",
		motion = "none",
		width = width,
		padding = { v = 5, h = 8 },
		radius = item_radius,
		bg = "surface.raised",
		border_color = border_color,
		border_width = 1,
		align = "center",
		justify = "end",
		gap = 8,
	}, buttons)
end

local function build_detail_meta(entry: ClipboardItem): string
	local parts: { string } = {}
	if entry.entry_type == "image" then
		if entry.width ~= nil and entry.height ~= nil then
			table.insert(parts, string.format("%d×%d", entry.width, entry.height))
		end
		local size_str = View.format_bytes(entry.size_bytes)
		if size_str ~= "" then
			table.insert(parts, size_str)
		end
		if entry.mime ~= "" then
			table.insert(parts, entry.mime)
		end
	else
		if entry.mime ~= "" then
			table.insert(parts, entry.mime)
		end
		local count_lbl = if entry.char_count == 1
			then "1 char"
			else (tostring(entry.char_count) .. " chars")
		table.insert(parts, count_lbl)
	end
	return table.concat(parts, " · ")
end

local function row_secondary_label(entry: ClipboardItem): string
	if entry.entry_type == "image" then
		return entry.meta_label
	end
	if entry.captured_at ~= "" then
		return entry.captured_at
	end
	return entry.meta_label
end

local function first_query_token(query: string): string
	local q = string.lower(trim(query))
	if q == "" then
		return ""
	end
	local tok = string.match(q, "%S+")
	return if tok ~= nil then tok else ""
end

local function build_highlighted_preview(
	entry: ClipboardItem,
	is_sel: boolean,
	query_token: string,
	flex_mode: boolean
): ViewNode
	local weight = if is_sel then "semibold" else "normal"
	local preview = entry.preview

	if query_token ~= "" then
		local lower_preview = string.lower(preview)
		-- Byte-length guard avoids splitting UTF-8 codepoints on rare case-folding expansions.
		if #lower_preview == #preview then
			local start_idx, end_idx = string.find(lower_preview, query_token, 1, true)
			if start_idx ~= nil and end_idx ~= nil then
				local before = string.sub(preview, 1, start_idx - 1)
				local matched = string.sub(preview, start_idx, end_idx)
				local after = string.sub(preview, end_idx + 1)
				local parts: { ViewNode } = {}
				if before ~= "" then
					table.insert(
						parts,
						ui.text(before, {
							color = "text.strong",
							font_size = 13,
							font_weight = weight,
						})
					)
				end
				table.insert(
					parts,
					ui.text(matched, {
						key = "clipboard-row-match:" .. entry.id,
						color = "text.accent",
						font_size = 13,
						font_weight = "semibold",
					})
				)
				if after ~= "" then
					table.insert(
						parts,
						ui.text(after, {
							flex = 1,
							min_width = 0,
							color = "text.strong",
							font_size = 13,
							font_weight = weight,
							ellipsize = true,
						})
					)
				end
				return ui.row({
					key = "clipboard-row-preview:" .. entry.id,
					flex = if flex_mode then 1 else nil,
					min_width = 0,
					gap = 0,
					align = "center",
					clip = true,
				}, parts)
			end
		end
	end

	return ui.text(preview, {
		key = "clipboard-row-preview:" .. entry.id,
		flex = if flex_mode then 1 else nil,
		min_width = if flex_mode then 0 else nil,
		color = "text.strong",
		font_size = 13,
		font_weight = weight,
		ellipsize = true,
	})
end

local function build_keycap_pair(id: string, key_label: string, action_label: string, radius: number): ViewNode
	local cap_radius = math.min(radius, 3)
	return ui.row({
		key = "clipboard-keycap-pair-" .. id,
		align = "center",
		gap = 7,
	}, {
		ui.box({
			key = "clipboard-keycap-" .. id,
			bg = "surface.bar",
			border_color = "text.muted",
			border_width = 1,
			radius = cap_radius,
			padding = { v = 3, h = 7 },
			align = "center",
			justify = "center",
		}, {
			ui.text(key_label, {
				font_size = 11,
				font_weight = "medium",
				color = "text.strong",
			}),
		}),
		ui.text(action_label, {
			font_size = 11,
			color = "text.base",
		}),
	})
end

local function build_search_field(
	field_width: number,
	item_radius: number,
	has_query: boolean,
	query: string,
	total_filtered: number,
	total_entries: number
): ViewNode
	local focus_radius = if item_radius <= 0 then 0 else item_radius + 2
	local search_children: { ViewNode } = {
		ui.icon({
			key = "clipboard-search-icon",
			name = "search",
			size = 14,
			color = if has_query then "text.strong" else "text.muted",
		}),
		ui.text(
			if has_query
				then query
				elseif field_width < 240 then "Search..."
				else "Search clipboard...",
			{
				key = "clipboard-search-query",
				motion = "none",
				flex = 1,
				min_width = 0,
				color = if has_query then "text.strong" else "text.muted",
				font_size = 13,
				ellipsize = true,
			}
		),
		ui.text(match_count_label(has_query, total_filtered, total_entries), {
			key = "clipboard-match-count",
			motion = "none",
			color = "text.muted",
			font_size = 11,
		}),
	}

	if has_query then
		table.insert(
			search_children,
			ui.button({
				key = "clipboard-search-clear",
				motion = "none",
				label = "",
				icon = "close",
				variant = "ghost",
				height = 24,
				padding = { v = 2, h = 4 },
				font_size = 12,
				tooltip = "Clear search (Esc)",
				on_press = ui.action("clear_query"),
			})
		)
	end

	local search_inner = ui.row({
		key = "clipboard-search-bar",
		motion = "none",
		width = math.max(80, field_width - 12),
		height = 36,
		bg = "surface.bar",
		border_color = "text.muted",
		border_width = 1,
		radius = item_radius,
		padding = { v = 3, h = 10 },
		gap = 8,
		align = "center",
	}, search_children)

	return ui.box({
		key = "clipboard-search-focus",
		motion = "none",
		width = field_width,
		padding = 2,
		radius = focus_radius,
		border_color = "border.focus",
		border_width = 2,
		align = "center",
		justify = "center",
	}, {
		search_inner,
	})
end

local function build_header(
	width: number,
	stacked: boolean,
	total_entries: number,
	pinned_count: number,
	show_clear_confirm: boolean
): ViewNode
	local left_items: { ViewNode } = {
		ui.icon({
			key = "clipboard-title-icon",
			name = "clipboard",
			size = 18,
			color = "accent",
		}),
		ui.text("Clipboard", {
			key = "clipboard-title",
			color = "text.strong",
			font_size = 15,
			font_weight = "bold",
		}),
	}
	if not stacked then
		table.insert(
			left_items,
			ui.text(item_summary(total_entries, pinned_count), {
				key = "clipboard-header-summary",
				color = "text.muted",
				font_size = 12,
				ellipsize = true,
			})
		)
	end

	local right_items: { ViewNode } = {}
	if total_entries > 0 and not show_clear_confirm then
		table.insert(
			right_items,
			ui.button({
				key = "clipboard-clear-btn",
				motion = "none",
				label = if stacked then "Clear" else "Clear history",
				icon = "trash",
				icon_color = "danger",
				variant = "danger",
				bg = "surface.base",
				color = "text.strong",
				padding = { v = 4, h = 10 },
				font_size = 12,
				tooltip = if pinned_count > 0
					then "Clear unpinned entries (Shift+Delete to clear all including pinned)"
					else "Clear clipboard history",
				on_press = ui.action("clear", { include_pinned = false }),
			})
		)
	end
	table.insert(
		right_items,
		ui.button({
			key = "clipboard-close-btn",
			motion = "none",
			label = "",
			icon = "close",
			variant = "ghost",
			padding = { v = 4, h = 6 },
			font_size = 14,
			tooltip = "Close (Esc)",
			on_press = ui.action("close"),
		})
	)

	local pad_h = if stacked then 10 else 16
	return ui.row({
		key = "clipboard-header",
		width = width,
		bg = "surface.base",
		padding = { top = 10, bottom = 10, left = pad_h, right = pad_h },
		clip = true,
		align = "center",
		justify = "space-between",
		gap = 8,
	}, {
		ui.row({
			key = "clipboard-header-left",
			flex = 1,
			min_width = 0,
			align = "center",
			gap = 8,
		}, left_items),
		ui.row({
			key = "clipboard-header-right",
			align = "center",
			gap = 4,
		}, right_items),
	})
end

local function build_row_node(
	entry: ClipboardItem,
	idx: number,
	is_sel: boolean,
	sel: number,
	list_row_width: number,
	item_radius: number,
	query_token: string
): ViewNode
	local row_children: { ViewNode } = {}

	if entry.entry_type == "image" then
		local safe_thumb_path = View.sanitize_image_path(entry.path)
		if safe_thumb_path ~= nil and math.abs(idx - sel) <= View.MAX_THUMB_WINDOW_RADIUS then
			table.insert(
				row_children,
				ui.image({
					key = "clipboard-thumb:" .. entry.id,
					source = safe_thumb_path,
					width = 44,
					height = 44,
					fit = "cover",
					decode_width = View.THUMB_DECODE_PX,
					decode_height = View.THUMB_DECODE_PX,
					placeholder_bg = "surface.opaque",
					radius = math.min(item_radius, 6),
				})
			)
		else
			table.insert(
				row_children,
				ui.box({
					key = "clipboard-thumb-placeholder:" .. entry.id,
					width = 44,
					height = 44,
					align = "center",
					justify = "center",
					bg = "surface.opaque",
					radius = math.min(item_radius, 6),
				}, {
					ui.icon({
						name = "image",
						size = 18,
						color = "text.muted",
					}),
				})
			)
		end
	end

	local preview_line: ViewNode
	if entry.pinned then
		preview_line = ui.row({
			key = "clipboard-row-title-row:" .. entry.id,
			align = "center",
			gap = 5,
			min_width = 0,
		}, {
			ui.icon({
				key = "clipboard-row-pin-badge:" .. entry.id,
				name = "pin",
				size = 11,
				color = "accent",
			}),
			build_highlighted_preview(entry, is_sel, query_token, true),
		})
	else
		preview_line = build_highlighted_preview(entry, is_sel, query_token, false)
	end

	local meta_children: { ViewNode } = {
		ui.text(row_secondary_label(entry), {
			key = "clipboard-row-meta:" .. entry.id,
			flex = 1,
			min_width = 0,
			color = if is_sel then "text.base" else "text.muted",
			font_size = 11,
			ellipsize = true,
		}),
	}
	if is_sel then
		table.insert(
			meta_children,
			ui.text("Click to paste", {
				key = "clipboard-row-hint:" .. entry.id,
				color = "text.accent",
				font_size = 11,
				font_weight = "medium",
			})
		)
	end

	table.insert(
		row_children,
		ui.col({
			key = "clipboard-row-text:" .. entry.id,
			flex = 1,
			min_width = 0,
			gap = 3,
		}, {
			preview_line,
			ui.row({
				key = "clipboard-row-meta-row:" .. entry.id,
				align = "center",
				justify = "space-between",
				gap = 6,
				min_width = 0,
			}, meta_children),
		})
	)

	return ui.row({
		key = View.row_key(idx, entry.id),
		a11y_label = "Paste clipboard entry " .. tostring(idx),
		width = list_row_width,
		align = "center",
		gap = 8,
		padding = { v = 10, h = 12 },
		radius = item_radius,
		bg = if is_sel then "accent.bg" else "transparent",
		hover_bg = if is_sel then "accent.bg" else "hover",
		on_press = ui.action("select_entry", { id = entry.id, index = idx }),
	}, row_children)
end

local function build_preview_pane(
	active: ClipboardItem,
	sel: number,
	preview_width: number,
	pane_height: number,
	stacked: boolean,
	item_radius: number,
	decode_px: number
): ViewNode
	local pad_h = if stacked or preview_width < 290 then 10 else 16
	local tight_v = pane_height < 120
	local compact_v = pane_height < 160
	local pad_v = if tight_v then 8 elseif compact_v then 10 else 12
	local content_width = math.max(120, preview_width - pad_h * 2)
	local detail_meta = build_detail_meta(active)
	local meta_key = if active.entry_type == "image"
		then "clipboard-preview-img-meta"
		else "clipboard-preview-text-meta"

	local preview_header_right: { ViewNode } = {}
	if active.pinned then
		table.insert(
			preview_header_right,
			ui.icon({
				key = "clipboard-preview-pin-badge",
				name = "pin",
				size = 12,
				color = "accent",
			})
		)
	end
	table.insert(
		preview_header_right,
		ui.text(detail_meta, {
			key = meta_key,
			color = "text.muted",
			font_size = 11,
			ellipsize = true,
		})
	)

	local preview_children: { ViewNode } = {
		ui.row({
			key = "clipboard-preview-header",
			width = content_width,
			align = "center",
			justify = "space-between",
			gap = 8,
		}, {
			ui.text("Preview", {
				key = "clipboard-preview-heading",
				color = "text.strong",
				font_size = 13,
				font_weight = "semibold",
			}),
			ui.row({
				key = "clipboard-preview-meta-group",
				align = "center",
				gap = 5,
				min_width = 0,
			}, preview_header_right),
		}),
	}

	if active.entry_type == "image" then
		local safe_preview_path = View.sanitize_image_path(active.path)
		local image_height = math.clamp(pane_height - 150, 32, 180)
		if safe_preview_path ~= nil then
			table.insert(
				preview_children,
				ui.image({
					key = "clipboard-preview-image:" .. active.id,
					source = safe_preview_path,
					width = content_width,
					height = image_height,
					fit = "contain",
					decode_width = decode_px,
					decode_height = decode_px,
					placeholder_bg = "surface.opaque",
					radius = item_radius,
				})
			)
		else
			table.insert(
				preview_children,
				ui.box({
					key = "clipboard-preview-image-placeholder:" .. active.id,
					width = content_width,
					height = image_height,
					align = "center",
					justify = "center",
					bg = "surface.opaque",
					radius = item_radius,
				}, {
					ui.icon({
						name = "image",
						size = 32,
						color = "text.muted",
					}),
				})
			)
		end
		table.insert(
			preview_children,
			ui.text(active.preview, {
				key = "clipboard-preview-img-title",
				color = "text.strong",
				font_size = 12,
				font_weight = "medium",
				ellipsize = true,
			})
		)
	else
		local detail_text = sanitize_detail_text(active.text)
		table.insert(
			preview_children,
			ui.scroll({
				key = "clipboard-preview-text-scroll:" .. active.id,
				width = content_width,
				axis = "vertical",
				max_height = math.max(16, pane_height - (if tight_v then 78 elseif compact_v then 92 else 116)),
				clip = true,
				padding = { right = 12, bottom = 4 },
			}, {
				ui.text(detail_text, {
					key = "clipboard-preview-text-body",
					width = content_width - 12,
					color = "text.strong",
					font_size = 12,
					wrap = true,
				}),
			})
		)
	end

	table.insert(preview_children, ui.spacer(1))

	local action_gap = if stacked or content_width < 272 then 4 else 8
	local copy_btn = ui.button({
		key = "clipboard-preview-copy-btn",
		label = "Copy",
		icon = "copy",
		variant = "primary",
		bg = "accent",
		color = "text.inverse",
		padding = { v = 6, h = if stacked then 10 else 16 },
		font_size = 12,
		tooltip = "Copy to clipboard without pasting",
		on_press = ui.action("copy_selected", { id = active.id, index = sel }),
	})
	local pin_btn = ui.button({
		key = "clipboard-preview-pin-btn",
		label = if active.pinned then "Unpin" else "Pin",
		icon = if active.pinned then "pin-off" else "pin",
		variant = "default",
		bg = if active.pinned then "accent.bg" else "surface.bar",
		color = if active.pinned then "text.accent" else "text.strong",
		border_color = if active.pinned then "border.accent" else "text.muted",
		border_width = 1,
		active = active.pinned,
		padding = { v = 6, h = if stacked then 8 else 14 },
		font_size = 12,
		tooltip = "Toggle pin (Ctrl+P)",
		on_press = ui.action("toggle_pin", { id = active.id, index = sel }),
	})
	local remove_btn = ui.button({
		key = "clipboard-preview-delete-btn",
		label = "Remove",
		icon = "trash",
		icon_color = "danger",
		variant = "danger",
		bg = "surface.bar",
		color = "text.strong",
		padding = { v = 6, h = if stacked then 6 else 6 },
		font_size = 12,
		tooltip = "Delete entry (Delete)",
		on_press = ui.action("delete_entry", { id = active.id, index = sel }),
	})

	local actions_row: ViewNode
	if stacked or content_width < 252 then
		actions_row = ui.col({
			key = "clipboard-preview-actions",
			width = content_width,
			align = "start",
			gap = 6,
		}, {
			ui.row({
				key = "clipboard-preview-actions-left",
				align = "center",
				gap = action_gap,
			}, {
				copy_btn,
				pin_btn,
			}),
			remove_btn,
		})
	else
		actions_row = ui.row({
			key = "clipboard-preview-actions",
			width = content_width,
			align = "center",
			justify = "space-between",
			clip = true,
			gap = action_gap,
		}, {
			ui.row({
				key = "clipboard-preview-actions-left",
				align = "center",
				gap = action_gap,
			}, {
				copy_btn,
				pin_btn,
			}),
			remove_btn,
		})
	end

	table.insert(preview_children, actions_row)

	return ui.col({
		key = "clipboard-preview-pane",
		width = preview_width,
		max_height = pane_height,
		bg = "surface.bar",
		padding = { top = pad_v, bottom = pad_v, left = pad_h, right = pad_h },
		gap = if tight_v then 6 elseif compact_v then 8 else 10,
	}, preview_children)
end

local function build_footer(
	width: number,
	stacked: boolean,
	item_radius: number,
	has_query: boolean,
	show_clear_confirm: boolean,
	total_entries: number,
	pinned_count: number,
	clear_include_pinned: boolean
): ViewNode
	local pad_h = if stacked then 10 else 16
	if show_clear_confirm then
		local footer_hint = clear_confirm_footer_hint(total_entries, pinned_count, clear_include_pinned)
		local footer_hint_color = if clear_include_pinned or pinned_count == 0
			then "danger"
			else "text.strong"
		return ui.row({
			key = "clipboard-footer",
			width = width,
			bg = "surface.base",
			align = "center",
			justify = "space-between",
			padding = { top = 10, bottom = 10, left = pad_h, right = pad_h },
			gap = 8,
		}, {
			ui.text(footer_hint, {
				key = "clipboard-footer-hint",
				color = footer_hint_color,
				font_size = 11,
				flex = 1,
				min_width = 0,
				ellipsize = true,
			}),
			ui.text(item_summary(total_entries, pinned_count), {
				key = "clipboard-footer-total",
				color = "text.muted",
				font_size = 11,
			}),
		})
	end

	local esc_label = if has_query then "Clear search" else "Close"
	local pairs: { ViewNode }
	if stacked then
		pairs = {
			build_keycap_pair("enter", "Enter", "Paste", item_radius),
			build_keycap_pair("esc", "Esc", esc_label, item_radius),
		}
	else
		pairs = {
			build_keycap_pair("move", "↑↓", "Move", item_radius),
			build_keycap_pair("enter", "Enter", "Paste", item_radius),
			build_keycap_pair("pin", "Ctrl+P", "Pin", item_radius),
			build_keycap_pair("delete", "Delete", "Remove", item_radius),
			build_keycap_pair("esc", "Esc", esc_label, item_radius),
		}
	end

	return ui.row({
		key = "clipboard-footer",
		width = width,
		bg = "surface.base",
		align = "center",
		justify = "space-between",
		padding = { top = 10, bottom = 10, left = pad_h, right = pad_h },
		gap = 8,
		clip = true,
	}, pairs)
end

function View.row_key(index: number, id: string): string
	return "clipboard-row:" .. tostring(index) .. ":" .. id
end

function View.render_bar(state: ClipboardState, monitor_ctx: any): ViewNode
	local is_vertical = type(monitor_ctx) == "table" and monitor_ctx.vertical == true
	local bar_padding: EdgeInsets? = if is_vertical then { v = 6, h = 4 } else nil
	return ui.bar_icon_button({
		key = "clipboard-bar-widget",
		glyph = BAR_CLIPBOARD_GLYPH,
		slot = "icon",
		active = state.opened,
		padding = bar_padding,
		tooltip = "Clipboard History (Mod+Shift+V)",
		on_press = ui.action("toggle_modal"),
	})
end

function View.render_modal(state: ClipboardState, modal_ctx: any): ViewNode
	local ctx: any = if type(modal_ctx) == "table" then modal_ctx else {}
	local mon_w = math.max(320, ctx.monitor_width or 1920)
	local width = math.min(760, math.max(240, mon_w * 0.90))
	local height = math.max(240, ctx.monitor_height or 1080) * 0.85
	local stacked = width < 490
	local total_entries = #state.entries
	local pinned_count = count_pinned(state.entries)
	local show_clear_confirm = state.clear_confirm and total_entries > 0
	local confirm_reserve = if show_clear_confirm
		then (if stacked and pinned_count > 0 then 86 else 52)
		else 0
	local pane_height = math.clamp(height - 150 - confirm_reserve, 96, 360)
	local side_pad = if stacked then 10 else 16
	local inner_width = width - side_pad * 2
	local list_width = if stacked then width else math.floor((width - 1) * 0.5)
	local list_row_width = if stacked then inner_width else list_width - side_pad * 2
	local preview_width = if stacked then width else width - list_width - 1
	local corner_radius: number = if type(ctx.corner_radius) == "number" then ctx.corner_radius else 12
	local radius = math.min(math.max(0, corner_radius), 12)
	local item_radius = math.min(radius, 8)
	local decode_px = state.config.decode_max_px
	local has_query = state.query ~= ""
	local total_filtered = #state.filtered
	local query_token = first_query_token(state.query)

	local header = build_header(width, stacked, total_entries, pinned_count, show_clear_confirm)
	local search_field = build_search_field(
		if total_filtered == 0 then inner_width else list_row_width,
		item_radius,
		has_query,
		state.query,
		total_filtered,
		total_entries
	)

	local body: ViewNode
	if total_filtered == 0 then
		body = ui.col({
			key = "clipboard-body-shell",
			width = width,
			bg = "surface.base",
			padding = { top = 12, bottom = 12, left = side_pad, right = side_pad },
			gap = 10,
		}, {
			search_field,
			ui.col({
				key = "clipboard-empty",
				width = inner_width,
				height = math.max(96, math.min(260, pane_height - 56)),
				align = "center",
				justify = "center",
				gap = 8,
			}, {
				ui.icon({
					key = "clipboard-empty-icon",
					name = "clipboard",
					size = 28,
					color = "text.muted",
				}),
				ui.text(if has_query then "No matching clipboard entries" else "Clipboard history is empty", {
					key = "clipboard-empty-label",
					color = "text.muted",
					font_size = 13,
					max_width = inner_width,
					ellipsize = true,
				}),
			}),
		})
	else
		local sel = math.clamp(state.selected, 1, total_filtered)
		local max_vis = state.config.max_visible
		local start_idx = 1
		local end_idx = total_filtered
		if total_filtered > max_vis then
			start_idx = math.max(1, math.min(sel - math.floor(max_vis / 2), total_filtered - max_vis + 1))
			end_idx = math.min(total_filtered, start_idx + max_vis - 1)
		end

		local row_nodes: { ViewNode } = {}
		local scroll_row_width = if total_filtered > 4 then list_row_width - 8 else list_row_width
		for idx = start_idx, end_idx do
			local entry = state.filtered[idx]
			table.insert(
				row_nodes,
				build_row_node(entry, idx, idx == sel, sel, scroll_row_width, item_radius, query_token)
			)
		end

		local list_pad_v = if pane_height < 160 then 8 else 12
		local list_pane = ui.col({
			key = "clipboard-left-pane",
			width = list_width,
			bg = "surface.base",
			padding = { top = list_pad_v, bottom = list_pad_v },
			gap = if pane_height < 160 then 6 else 10,
		}, {
			ui.box({
				key = "clipboard-search-wrap",
				width = list_width,
				padding = { left = side_pad, right = side_pad },
			}, {
				search_field,
			}),
			ui.scroll({
				key = "clipboard-list-scroll",
				width = list_width,
				axis = "vertical",
				max_height = if stacked then 148 else math.max(48, pane_height - (if pane_height < 160 then 54 else 62)),
				clip = true,
				padding = { left = side_pad, right = side_pad, bottom = 2 },
				gap = 4,
				on_wheel = ui.action("list_wheel"),
			}, row_nodes),
		})

		local active = state.filtered[sel]
		local preview_pane = build_preview_pane(
			active,
			sel,
			preview_width,
			pane_height,
			stacked,
			item_radius,
			decode_px
		)

		local split_children: { ViewNode }
		if stacked then
			split_children = {
				list_pane,
				ui.box({ key = "clipboard-split-divider", width = width, height = 1, bg = "border.base" }, {}),
				preview_pane,
			}
		else
			split_children = {
				list_pane,
				ui.box({
					key = "clipboard-split-divider",
					width = 1,
					bg = "border.base",
				}, {}),
				preview_pane,
			}
		end

		local split: typeof(ui.col) = if stacked then ui.col else ui.row
		body = ui.box({
			key = "clipboard-body-shell",
			width = width,
			bg = "surface.base",
			clip = true,
		}, {
			split({
				key = "clipboard-split",
				width = width,
				gap = 0,
				align = "stretch",
			}, split_children),
		})
	end

	local footer = build_footer(
		width,
		stacked,
		item_radius,
		has_query,
		show_clear_confirm,
		total_entries,
		pinned_count,
		state.clear_include_pinned
	)

	local modal_children: { ViewNode } = {
		header,
		ui.box({ key = "clipboard-header-sep", width = width, height = 1, bg = "border.base" }, {}),
	}
	if show_clear_confirm then
		table.insert(
			modal_children,
			ui.box({
				key = "clipboard-clear-confirm-wrap",
				width = width,
				bg = "surface.base",
				padding = { top = 8, bottom = 0, left = side_pad, right = side_pad },
			}, {
				build_clear_confirm_bar(
					inner_width,
					stacked,
					item_radius,
					total_entries,
					pinned_count,
					state.clear_include_pinned
				),
			})
		)
	end
	table.insert(modal_children, body)
	table.insert(modal_children, ui.box({ key = "clipboard-footer-sep", width = width, height = 1, bg = "border.base" }, {}))
	table.insert(modal_children, footer)

	local container: typeof(ui.scroll) = if stacked
			or height < 260
			or (show_clear_confirm and height < 320)
		then ui.scroll
		else ui.col
	return container({
		key = "kylver-clipboard-modal",
		width = width,
		max_height = height,
		bg = "surface.base",
		clip = true,
		gap = 0,
	}, modal_children)
end

return View
