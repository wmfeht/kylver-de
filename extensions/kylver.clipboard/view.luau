--!strict
-- kylver.clipboard/view.luau
-- Pure declarative ViewNode builders for the 680px framed-card Clipboard History
-- modal and optional compact bar icon button.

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
local SEARCH_GLYPH = ""
local PIN_GLYPH = "󰐃"
local IMAGE_FALLBACK_GLYPH = "󰋩"

--------------------------------------------------------------------------------
-- Shared Pure UTF-8, Path Sanitization & Formatting Helpers
--------------------------------------------------------------------------------

function View.sanitize_image_path(raw: string): string?
	local leading = string.gsub(raw, "^%s+", "")
	local s = (string.gsub(leading, "%s+$", ""))
	if s == "" then
		return nil
	end
	-- Reject NUL / C0 / DEL control bytes and backslashes.
	if string.find(s, "[%z\1-\31\127]") ~= nil then
		return nil
	end
	if string.find(s, "\\", 1, true) ~= nil then
		return nil
	end
	-- Require an absolute local POSIX path (blocks http://, https://, file://, data:, relative, named icons).
	if string.sub(s, 1, 1) ~= "/" then
		return nil
	end
	-- Reject any '/'-delimited '..' parent traversal segment without false-positiving on filenames like 'shot..1.png'.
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
		-- Back up past trailing UTF-8 continuation bytes so we never split a codepoint.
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

local function sanitize_detail_text(raw_text: string): string
	local truncated = View.utf8_truncate(raw_text, View.MAX_DETAIL_CHARS)
	local normalized = string.gsub(truncated, "\r\n", "\n")
	normalized = string.gsub(normalized, "\r", "\n")
	-- Strip C0/DEL control bytes while preserving newline (\10) and tab (\9).
	local cleaned = string.gsub(normalized, "[%z\1-\8\11-\31\127]", " ")
	return cleaned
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

local function build_detail_meta(entry: ClipboardItem): string
	local parts: { string } = {}
	if entry.pinned then
		table.insert(parts, PIN_GLYPH .. " Pinned")
	end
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
		local count_lbl = if entry.char_count == 1
			then "1 char"
			else (tostring(entry.char_count) .. " chars")
		table.insert(parts, count_lbl)
		if entry.mime ~= "" then
			table.insert(parts, entry.mime)
		end
	end
	if entry.captured_at ~= "" then
		table.insert(parts, entry.captured_at)
	end
	return table.concat(parts, " · ")
end

--------------------------------------------------------------------------------
-- Optional Bar Widget Renderer (Horizontal & Vertical Bars)
--------------------------------------------------------------------------------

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

--------------------------------------------------------------------------------
-- 680px Framed-Card Modal Renderer
--------------------------------------------------------------------------------

function View.render_modal(state: ClipboardState, modal_ctx: any): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table"
			and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local radius = math.min(math.max(0, corner_radius), 12)
	local item_radius = math.min(radius, 8)
	local decode_px = state.config.decode_max_px
	local has_query = state.query ~= ""
	local total_filtered = #state.filtered
	local total_entries = #state.entries
	local pinned_count = count_pinned(state.entries)

	-- Header: Search bar with live filter query, N / Total counter, and 2-click Clear controls
	local search_children: { ViewNode } = {
		ui.text(SEARCH_GLYPH, {
			key = "clipboard-search-icon",
			color = if has_query then "accent" else "text.muted",
			font_size = 13,
		}),
		ui.text(if has_query then state.query else "Search clipboard history...", {
			key = "clipboard-search-query",
			flex = 1,
			min_width = 0,
			color = if has_query then "text.strong" else "text.muted",
			font_size = 14,
			ellipsize = true,
		}),
	}

	if has_query then
		table.insert(
			search_children,
			ui.button({
				key = "clipboard-search-clear",
				label = "×",
				variant = "ghost",
				padding = { v = 1, h = 6 },
				font_size = 12,
				tooltip = "Clear search (Esc)",
				on_press = ui.action("clear_query"),
			})
		)
	end

	table.insert(
		search_children,
		ui.text(string.format("%d / %d", total_filtered, total_entries), {
			key = "clipboard-match-count",
			color = "text.muted",
			font_size = 11,
		})
	)

	local header_children: { ViewNode } = {
		ui.row({
			key = "clipboard-search-bar",
			flex = 1,
			min_width = 0,
			bg = "surface.raised",
			border_color = if has_query then "accent" else "border",
			border_width = 1,
			radius = item_radius,
			padding = { v = 8, h = 12 },
			gap = 8,
			align = "center",
		}, search_children),
	}

	if total_entries > 0 then
		if state.clear_confirm then
			table.insert(
				header_children,
				ui.button({
					key = "clipboard-clear-cancel-btn",
					label = "Cancel",
					variant = "ghost",
					padding = { v = 7, h = 10 },
					font_size = 12,
					tooltip = "Cancel clear (Esc)",
					on_press = ui.action("cancel_clear"),
				})
			)
			if state.clear_include_pinned then
				table.insert(
					header_children,
					ui.button({
						key = "clipboard-clear-btn",
						label = "Confirm Clear All?",
						variant = "danger",
						padding = { v = 7, h = 12 },
						font_size = 12,
						tooltip = "Delete all entries including pinned",
						on_press = ui.action("clear_all"),
					})
				)
			else
				table.insert(
					header_children,
					ui.button({
						key = "clipboard-clear-btn",
						label = "Confirm Clear?",
						variant = "danger",
						padding = { v = 7, h = 12 },
						font_size = 12,
						tooltip = "Clear unpinned entries",
						on_press = ui.action("clear", { include_pinned = false }),
					})
				)
				if pinned_count > 0 then
					table.insert(
						header_children,
						ui.button({
							key = "clipboard-clear-all-btn",
							label = "Clear All",
							variant = "ghost",
							color = "danger",
							padding = { v = 7, h = 10 },
							font_size = 12,
							tooltip = "Clear all entries including pinned",
							on_press = ui.action("clear_all"),
						})
					)
				end
			end
		else
			table.insert(
				header_children,
				ui.button({
					key = "clipboard-clear-btn",
					label = if pinned_count > 0 then "Clear" else "Clear All",
					variant = "ghost",
					padding = { v = 7, h = 12 },
					font_size = 12,
					tooltip = if pinned_count > 0
						then "Clear unpinned entries (Shift+Delete to clear all)"
						else "Clear clipboard history",
					on_press = ui.action("clear", { include_pinned = false }),
				})
			)
		end
	end

	local header = ui.row({
		key = "clipboard-header",
		width = 650,
		align = "center",
		gap = 8,
	}, header_children)

	-- Two-pane body (or empty state)
	local body: ViewNode
	if total_filtered == 0 then
		body = ui.col({
			key = "clipboard-empty",
			width = 650,
			height = 320,
			align = "center",
			justify = "center",
			gap = 8,
		}, {
			ui.text(BAR_CLIPBOARD_GLYPH, {
				key = "clipboard-empty-icon",
				color = "text.muted",
				font_size = 30,
			}),
			ui.text(
				if has_query
					then string.format('No clipboard entries matching "%s"', state.query)
					else "Clipboard history is empty",
				{
					key = "clipboard-empty-label",
					color = "text.muted",
					font_size = 13,
				}
			),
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
		for idx = start_idx, end_idx do
			local entry = state.filtered[idx]
			local is_sel = idx == sel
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
								glyph = IMAGE_FALLBACK_GLYPH,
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
				}, {
					ui.text(PIN_GLYPH, {
						key = "clipboard-row-pin-badge:" .. entry.id,
						color = "accent",
						font_size = 11,
					}),
					ui.text(entry.preview, {
						key = "clipboard-row-preview:" .. entry.id,
						flex = 1,
						min_width = 0,
						color = "text.strong",
						font_size = 13,
						font_weight = if is_sel then "semibold" else "normal",
						ellipsize = true,
					}),
				})
			else
				preview_line = ui.text(entry.preview, {
					key = "clipboard-row-preview:" .. entry.id,
					color = "text.strong",
					font_size = 13,
					font_weight = if is_sel then "semibold" else "normal",
					ellipsize = true,
				})
			end

			table.insert(
				row_children,
				ui.col({
					key = "clipboard-row-text:" .. entry.id,
					flex = 1,
					min_width = 0,
					gap = 2,
				}, {
					preview_line,
					ui.text(entry.meta_label, {
						key = "clipboard-row-meta:" .. entry.id,
						color = "text.muted",
						font_size = 11,
						ellipsize = true,
					}),
				})
			)

			table.insert(
				row_children,
				ui.button({
					key = "clipboard-row-pin:" .. entry.id,
					label = PIN_GLYPH,
					variant = "ghost",
					active = entry.pinned,
					color = if entry.pinned then "accent" else "text.muted",
					padding = { v = 4, h = 6 },
					font_size = 11,
					tooltip = if entry.pinned then "Unpin entry (Ctrl+P)" else "Pin entry (Ctrl+P)",
					on_press = ui.action("toggle_pin", { id = entry.id, index = idx }),
				})
			)

			table.insert(
				row_children,
				ui.button({
					key = "clipboard-row-delete:" .. entry.id,
					label = "✕",
					variant = "ghost",
					padding = { v = 4, h = 6 },
					font_size = 11,
					tooltip = "Delete entry (Delete)",
					on_press = ui.action("delete_entry", { id = entry.id, index = idx }),
				})
			)

			table.insert(
				row_nodes,
				ui.row({
					key = "clipboard-row:" .. tostring(idx) .. ":" .. entry.id,
					width = 358,
					align = "center",
					gap = 8,
					padding = { v = 8, h = 10 },
					radius = item_radius,
					bg = if is_sel then "accent.bg" else "surface.raised",
					border_color = if is_sel then "accent" else "border",
					border_width = if is_sel then 1.5 else 0,
					hover_bg = if is_sel then "accent.bg" else "hover",
					on_press = ui.action("select_entry", { index = idx }),
				}, row_children)
			)
		end

		local list_pane = ui.scroll({
			key = "clipboard-list-scroll",
			width = 374,
			axis = "vertical",
			max_height = 380,
			clip = true,
			padding = { right = 16, bottom = 4 },
			gap = 6,
			on_wheel = ui.action("list_wheel"),
		}, row_nodes)

		-- Right detail preview pane for the selected entry
		local active = state.filtered[sel]
		local preview_children: { ViewNode } = {}
		local detail_meta = build_detail_meta(active)

		if active.entry_type == "image" then
			local safe_preview_path = View.sanitize_image_path(active.path)
			if safe_preview_path ~= nil then
				table.insert(
					preview_children,
					ui.image({
						key = "clipboard-preview-image:" .. active.id,
						source = safe_preview_path,
						width = 240,
						height = 190,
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
						width = 240,
						height = 190,
						align = "center",
						justify = "center",
						bg = "surface.opaque",
						radius = item_radius,
					}, {
						ui.icon({
							glyph = IMAGE_FALLBACK_GLYPH,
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
			table.insert(
				preview_children,
				ui.text(detail_meta, {
					key = "clipboard-preview-img-meta",
					color = "text.muted",
					font_size = 11,
					wrap = true,
				})
			)
		else
			local detail_text = sanitize_detail_text(active.text)
			table.insert(
				preview_children,
				ui.scroll({
					key = "clipboard-preview-text-scroll",
					width = 238,
					axis = "vertical",
					max_height = 266,
					clip = true,
					padding = { right = 12, bottom = 4 },
				}, {
					ui.text(detail_text, {
						key = "clipboard-preview-text-body",
						color = "text.strong",
						font_size = 12,
						wrap = true,
					}),
				})
			)
			table.insert(
				preview_children,
				ui.text(detail_meta, {
					key = "clipboard-preview-text-meta",
					color = "text.muted",
					font_size = 11,
					ellipsize = true,
				})
			)
		end

		table.insert(
			preview_children,
			ui.spacer(1)
		)

		table.insert(
			preview_children,
			ui.row({
				key = "clipboard-preview-actions",
				align = "center",
				gap = 6,
			}, {
				ui.button({
					key = "clipboard-preview-copy-btn",
					label = "Copy",
					variant = "primary",
					padding = { v = 5, h = 10 },
					font_size = 11,
					tooltip = "Copy to clipboard and close (Enter)",
					on_press = ui.action("copy_selected", { id = active.id, index = sel }),
				}),
				ui.button({
					key = "clipboard-preview-pin-btn",
					label = if active.pinned then "Unpin" else "Pin",
					variant = "ghost",
					active = active.pinned,
					padding = { v = 5, h = 8 },
					font_size = 11,
					tooltip = "Toggle pin (Ctrl+P)",
					on_press = ui.action("toggle_pin", { id = active.id, index = sel }),
				}),
				ui.button({
					key = "clipboard-preview-delete-btn",
					label = "Remove",
					variant = "ghost",
					padding = { v = 5, h = 8 },
					font_size = 11,
					tooltip = "Delete entry (Delete)",
					on_press = ui.action("delete_entry", { id = active.id, index = sel }),
				}),
			})
		)

		local preview_pane = ui.col({
			key = "clipboard-preview-pane",
			width = 264,
			max_height = 380,
			padding = 12,
			radius = item_radius,
			bg = "surface.raised",
			border_color = "border",
			border_width = 1,
			gap = 8,
		}, preview_children)

		body = ui.row({
			key = "clipboard-split",
			width = 650,
			gap = 12,
			align = "stretch",
		}, {
			list_pane,
			preview_pane,
		})
	end

	-- Action footer
	local footer_hint: string
	if state.clear_confirm then
		if state.clear_include_pinned then
			footer_hint = "Click Confirm Clear All? or press Enter to wipe all · Esc Cancel"
		else
			footer_hint = "Click Confirm Clear? or press Enter to clear unpinned · Esc Cancel"
		end
	else
		footer_hint = "Enter Copy · Ctrl+P Pin/Unpin · Delete Remove · Esc Close"
	end

	local count_text = if total_entries == 1
		then "1 item"
		else (tostring(total_entries) .. " items")
	if pinned_count > 0 then
		count_text = count_text .. string.format(" · %d pinned", pinned_count)
	end

	local footer = ui.row({
		key = "clipboard-footer",
		width = 650,
		align = "center",
		justify = "space-between",
		padding = { top = 4 },
		gap = 8,
	}, {
		ui.text(footer_hint, {
			key = "clipboard-footer-hint",
			color = if state.clear_confirm then "danger" else "text.muted",
			font_size = 11,
			flex = 1,
			min_width = 0,
			ellipsize = true,
		}),
		ui.text(count_text, {
			key = "clipboard-footer-total",
			color = "text.muted",
			font_size = 11,
		}),
	})

	return ui.col({
		key = "kylver-clipboard-modal",
		width = 650,
		gap = 10,
	}, {
		header,
		body,
		ui.separator({ key = "clipboard-footer-sep", width = 650 }),
		footer,
	})
end

return View
