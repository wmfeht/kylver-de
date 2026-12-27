--!strict
-- SPDX-License-Identifier: MIT

export type EmojiEntry = {
	glyph: string,
	name: string,
	keywords: string,
	keywords_display: string,
	search_blob: string,
	category: string,
}

export type EmojiConfig = {
	emojis_path: string,
	columns: number,
	max_recents: number,
}

export type EmojiState = {
	ext_dir: string,
	config: EmojiConfig,
	emojis: { EmojiEntry },
	by_glyph: { [string]: EmojiEntry },
	filtered: { EmojiEntry },
	categories: { string },
	active_category: string,
	recents: { string },
	query: string,
	selected: number,
	page_rows: number,
	loaded_path: string,
	active_recents_path: string,
	opened: boolean,
}

local View = {}

local MAX_VISIBLE_ROWS = 5
local GRID_GAP = 4
local CARD_PADDING = 14
local SECTION_GAP = 12
local COMPACT_GAP = 4

local BAR_EMOJI_GLYPH = "󰞅"

function View.render_bar(state: EmojiState, _monitor_ctx: any): ViewNode
	return ui.bar_icon_button({
		key = "emojis-bar-widget",
		glyph = BAR_EMOJI_GLYPH,
		slot = "icon",
		active = state.opened,
		tooltip = "Emoji Picker",
		on_press = ui.action("toggle_modal"),
	})
end

type Layout = {
	width: number,
	cell: number,
	glyph_size: number,
	rows: number,
	empty_height: number,
	tab_count: number,
	stack_footer: boolean,
	short_hint: boolean,
	compact_count: boolean,
	compact: boolean,
	copy_height: number,
}

function View.layout(config: EmojiConfig, modal_ctx: any): Layout
	local ctx: any = if type(modal_ctx) == "table" then modal_ctx else {}
	local scale = math.max(1, ctx.font_scale or 1)
	-- Match the manifest's card envelope and panel_card_frame_with_effects padding.
	local width = math.min(480, math.max(320, ctx.monitor_width or 1920) * 0.90) - 2 * CARD_PADDING
	local height = math.max(240, ctx.monitor_height or 1080) * 0.85 - 2 * CARD_PADDING
	local cols = config.columns
	local cell = math.min(54, math.floor((width - (cols - 1) * GRID_GAP) / cols))
	local copy_height = math.max(30, math.ceil(26 * scale))
	local stack_footer = width < 350 * scale
	local search = 12 + math.max(26, math.ceil(18 * scale))
	local tabs = 6 + math.max(30, math.ceil(20 * scale))
	local footer_row = copy_height
	local hint_extra = if stack_footer then 6 + copy_height else 0
	local body = height - search - tabs - 1 - footer_row - hint_extra
	local available = body - math.max(38, math.ceil(40 * scale)) - 5 * SECTION_GAP
	local compact = available < math.max(cell, math.ceil(56 * scale))
	if compact then
		available = body - math.ceil(21 * scale) - 5 * COMPACT_GAP
		cell = math.min(cell, math.max(16, math.floor(available)))
	end
	return {
		compact = compact,
		width = width,
		cell = cell,
		glyph_size = math.min(24, math.floor(cell * 0.72) / scale),
		rows = math.clamp(math.floor((available + GRID_GAP) / (cell + GRID_GAP)), 1, MAX_VISIBLE_ROWS),
		empty_height = math.clamp(available, math.ceil(17 * scale), 220),
		tab_count = if width >= 350 * scale then 3 else 1,
		stack_footer = stack_footer,
		short_hint = width < 260 * scale,
		compact_count = width < 280 * scale,
		copy_height = copy_height,
	}
end

local function format_count(n: number): string
	local s = tostring(math.max(0, math.floor(n)))
	local out = s
	while true do
		local next_s, k = string.gsub(out, "^(%d+)(%d%d%d)", "%1,%2")
		out = next_s
		if k == 0 then
			break
		end
	end
	return out
end

local function sentence_case(s: string): string
	if s == "" then
		return s
	end
	local first = string.byte(s, 1)
	if first ~= nil and first >= 97 and first <= 122 then
		return string.upper(string.sub(s, 1, 1)) .. string.sub(s, 2)
	end
	return s
end

local function category_arrow(previous: boolean): ViewNode
	return ui.button({
		key = if previous then "emoji-category-prev" else "emoji-category-next",
		icon = if previous then "chevron-left" else "chevron-right",
		label = "",
		tooltip = if previous then "Previous category (Shift+Tab)" else "Next category (Tab)",
		variant = "ghost",
		width = 24,
		height = 28,
		padding = 0,
		font_size = 14,
		justify = "center",
		on_press = ui.action("cycle_category", { direction = if previous then "left" else "right" }),
	})
end

local function category_tab_weight(cat: string): number
	-- Give longer category names (e.g. "Smileys & Emotion") extra horizontal room in the 3-tab track.
	return math.clamp(#cat / 8, 0.75, 1.85)
end

local function category_tabs(state: EmojiState, width: number, tab_count: number, tab_radius: number): ViewNode
	-- Luau scroll nodes have no reveal-by-key API. Slide a window of whole tabs
	-- with the selection, leaving both ends reachable by pointer and wheel.
	-- While searching across all categories, underline "All" to show the searched scope.
	local displayed = if state.query ~= "" then "All" else state.active_category
	local active = table.find(state.categories, displayed) or 1
	local count = math.min(tab_count, #state.categories)
	local first = math.clamp(active - math.floor(count / 2), 1, #state.categories - count + 1)
	local inner_tabs: { ViewNode } = {}
	local inner_tab_radius = math.max(0, tab_radius - 3)
	for i = first, first + count - 1 do
		local cat = state.categories[i]
		local selected = i == active
		table.insert(inner_tabs, ui.col({
			key = "emoji-tab:" .. tostring(i) .. ":" .. cat,
			flex = if count == 1 then 1 else category_tab_weight(cat),
			min_width = 0,
			radius = inner_tab_radius,
			clip = true,
			align = "stretch",
			justify = "space-between",
			bg = if selected then "surface.elevated" else "transparent",
			hover_bg = if selected then "surface.elevated" else "hover",
			tooltip = cat,
			on_press = ui.action("select_category", { category = cat }),
		}, {
			ui.row({
				key = "emoji-tab-label:" .. tostring(i),
				align = "center",
				justify = "center",
				padding = { v = 6, h = 6 },
			}, {
				ui.text(cat, {
					color = if selected then "text.accent" else "text.base",
					font_size = 12,
					font_weight = if selected then "semibold" else "medium",
					align = "center",
					ellipsize = true,
				}),
			}),
			ui.box({
				key = "emoji-tab-underline:" .. tostring(i),
				height = 2,
				bg = if selected then "accent" else "transparent",
			}),
		}))
	end
	return ui.row({
		key = "emoji-category-tabs",
		width = width,
		gap = 6,
		align = "center",
		on_wheel = ui.action("cycle_category"),
	}, {
		category_arrow(true),
		ui.row({
			key = "emoji-category-track",
			flex = 1,
			min_width = 0,
			bg = "surface.deep",
			radius = tab_radius,
			padding = { v = 3, h = 3 },
			clip = true,
			gap = 0,
			align = "stretch",
		}, inner_tabs),
		category_arrow(false),
	})
end

local FILLER_WORDS: { [string]: boolean } = {
	a = true,
	an = true,
	["and"] = true,
	face = true,
	["in"] = true,
	of = true,
	on = true,
	showing = true,
	the = true,
	to = true,
	with = true,
}

local function fallback_words(name: string): { string }
	local kept: { string } = {}
	local all: { string } = {}
	for word in string.gmatch(name, "%S+") do
		table.insert(all, word)
		if not FILLER_WORDS[string.lower(word)] then
			table.insert(kept, word)
		end
	end
	if #kept > 0 then
		return kept
	end
	if #all > 0 then
		return all
	end
	return { "?" }
end

local function utf8_char_at(s: string, index: number): string
	local start_byte = utf8.offset(s, index)
	if start_byte == nil or start_byte > #s then
		return ""
	end
	local next_byte = utf8.offset(s, index + 1)
	local end_byte = if next_byte ~= nil then next_byte - 1 else #s
	return string.sub(s, start_byte, end_byte)
end

local function fallback_glyph_node(idx: number, name: string, cell_size: number): ViewNode
	local words = fallback_words(name)
	local fg = "text.strong"
	local max_w = math.max(8, cell_size - 6)
	local key = "emoji-glyph:" .. tostring(idx)
	if cell_size < 32 then
		local first = utf8_char_at(words[1], 1)
		local second = if #words >= 2 then utf8_char_at(words[2], 1) else utf8_char_at(words[1], 2)
		return ui.text(string.upper(first .. second), {
			key = key,
			font_size = 9,
			font_weight = "semibold",
			color = fg,
			max_width = max_w,
			align = "center",
			ellipsize = true,
		})
	end
	if #words == 1 then
		return ui.text(words[1], {
			key = key,
			font_size = 9,
			color = fg,
			max_width = max_w,
			align = "center",
			ellipsize = true,
		})
	end
	local rest = table.concat(words, " ", 2)
	return ui.col({
		key = key,
		width = max_w,
		align = "center",
		justify = "center",
		gap = 0,
	}, {
		ui.text(words[1], {
			key = key .. ":l1",
			font_size = 9,
			color = fg,
			max_width = max_w,
			align = "center",
			ellipsize = true,
		}),
		ui.text(rest, {
			key = key .. ":l2",
			font_size = 9,
			color = fg,
			max_width = max_w,
			align = "center",
			ellipsize = true,
		}),
	})
end

local function render_keycap(
	key: string,
	label: string,
	radius: number,
	border_color: string,
	text_color: string,
	bg: string?
): ViewNode
	return ui.row({
		key = key,
		bg = bg,
		border_width = 1,
		border_color = border_color,
		radius = radius,
		padding = { v = 1, h = 5 },
		align = "center",
		justify = "center",
	}, {
		ui.text(label, {
			color = text_color,
			font_size = 10.5,
			font_weight = "medium",
		}),
	})
end

local function render_hint_group(key: string, cap: string, label: string, radius: number): ViewNode
	return ui.row({
		key = key,
		align = "center",
		gap = 5,
	}, {
		render_keycap(key .. ":cap", cap, radius, "text.muted", "text.strong", "surface.deep"),
		ui.text(label, {
			color = "text.base",
			font_size = 11,
		}),
	})
end

function View.render_modal(state: EmojiState, modal_ctx: any, layout: Layout): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local has_emoji_font = if type(modal_ctx) == "table" and modal_ctx.emoji_font == false
		then false
		else true
	local radius = math.min(math.max(0, corner_radius), 12)
	local cell_radius = math.min(radius, 8)
	local tab_radius = math.min(radius, 6)
	local btn_radius = math.min(radius, 6)
	local keycap_radius = math.min(radius, 3)
	local cols = state.config.columns
	local inner_w = layout.width
	local cell_size = layout.cell
	local grid_w = cols * cell_size + (cols - 1) * GRID_GAP

	-- Search input header
	local has_query = state.query ~= ""
	local show_ratio = has_query or state.active_category ~= "All"
	local count_label = if layout.compact_count or not show_ratio
		then format_count(#state.filtered)
		else format_count(#state.filtered) .. " of " .. format_count(#state.emojis)

	local search_children: { ViewNode } = {
		ui.icon({
			key = "emoji-search-icon",
			name = "search",
			size = 14,
			color = "text.strong",
		}),
		ui.text(if has_query then state.query else "Search emojis...", {
			key = "emoji-search-query",
			flex = 1,
			min_width = 0,
			color = if has_query then "text.strong" else "text.muted",
			font_size = 13,
			ellipsize = true,
		}),
		ui.text(count_label, {
			key = "emoji-match-count",
			color = "text.base",
			font_size = 12,
		}),
	}
	if has_query then
		table.insert(
			search_children,
			ui.button({
				key = "emoji-search-clear",
				icon = "close",
				label = "",
				variant = "ghost",
				width = 22,
				height = 22,
				padding = 0,
				font_size = 13,
				tooltip = "Clear search (Esc)",
				on_press = ui.action("clear_query"),
			})
		)
	end

	local search_bar = ui.row({
		key = "emoji-search-bar",
		width = inner_w,
		bg = "surface.deep",
		border_color = "accent",
		border_width = 1,
		radius = cell_radius,
		padding = { v = 6, h = 10 },
		gap = 8,
		align = "center",
	}, search_children)

	-- Windowed 2D emoji grid centered around the selection.
	local grid_content: ViewNode
	local total = #state.filtered
	if total == 0 then
		local empty_msg = if has_query
			then 'No matches for "' .. state.query .. '"'
			elseif state.active_category == "Recent" then "No recent emojis yet"
			else "No emojis available"
		local label = ui.text(empty_msg, {
			key = "emoji-empty-label",
			max_width = inner_w,
			ellipsize = true,
			color = "text.base",
			font_size = 13,
		})
		grid_content = ui.col({
			key = "emoji-empty",
			width = inner_w,
			height = layout.empty_height,
			align = "center",
			justify = "center",
			gap = 8,
		}, if layout.compact then { label } else {
			ui.icon({
				key = "emoji-empty-icon",
				name = "search",
				size = 24,
				color = "text.muted",
			}),
			label,
		})
	else
		local sel = math.clamp(state.selected, 1, total)
		local sel_row = math.floor((sel - 1) / cols)
		local total_rows = math.ceil(total / cols)
		local rows = layout.rows
		local start_row = math.max(0, math.min(sel_row - math.floor(rows / 2), total_rows - rows))
		local start_idx = start_row * cols + 1
		local end_idx = math.min(total, (start_row + rows) * cols)

		local cells: { ViewNode } = {}
		for idx = start_idx, end_idx do
			local item = state.filtered[idx]
			local is_sel = idx == sel
			table.insert(
				cells,
				ui.box({
					key = "emoji-cell:" .. tostring(idx),
					width = cell_size,
					height = cell_size,
					radius = cell_radius,
					align = "center",
					justify = "center",
					bg = if is_sel then "accent.bg" else "transparent",
					border_color = if is_sel then "accent" else "transparent",
					border_width = if is_sel then 2 else 0,
					hover_bg = if is_sel then "accent.bg" else "hover",
					tooltip = item.name,
					on_press = ui.action("select_emoji", { index = idx }),
				}, {
					if has_emoji_font
						then ui.text(item.glyph, {
							key = "emoji-glyph:" .. tostring(idx),
							font_size = layout.glyph_size,
							align = "center",
						})
						else fallback_glyph_node(idx, item.name, cell_size),
				})
			)
		end

		grid_content = ui.box({
			key = "emoji-grid-scroll",
			width = inner_w,
			align = "center",
			justify = "center",
			on_wheel = ui.action("grid_wheel"),
		}, {
			ui.grid({
				key = "emoji-grid",
				width = grid_w,
				columns = cols,
				row_gap = GRID_GAP,
				col_gap = GRID_GAP,
			}, cells),
		})
	end

	-- Preview bar: focused emoji's large glyph, sentence-cased name, and full keywords line.
	local cur: EmojiEntry? = if state.selected >= 1 and state.selected <= total
		then state.filtered[state.selected]
		else nil
	local footer_name = if cur ~= nil then sentence_case(cur.name) else "No emoji selected"
	local footer_keywords = if cur ~= nil and cur.keywords_display ~= ""
		then cur.keywords_display
		elseif cur ~= nil then cur.category
		elseif has_query then "Try a different keyword or clear the filter"
		else "Type to search across all categories"

	local preview_children: { ViewNode } = {}
	if has_emoji_font and cur ~= nil then
		table.insert(
			preview_children,
			ui.text(cur.glyph, {
				key = "emoji-footer-glyph",
				font_size = if layout.compact then 14 else 32,
			})
		)
	end
	table.insert(
		preview_children,
		ui.col({
			key = "emoji-footer-meta",
			flex = 1,
			min_width = 0,
			gap = 4,
		}, {
			ui.text(footer_name, {
				key = "emoji-footer-name",
				color = "text.strong",
				font_size = if layout.compact then 12 else 14,
				font_weight = "semibold",
				ellipsize = true,
			}),
			if layout.compact then nil else ui.text(footer_keywords, {
				key = "emoji-footer-keywords",
				color = "text.muted",
				font_size = 11.5,
				ellipsize = true,
			}),
		})
	)

	local preview_bar = ui.row({
		key = "emoji-footer-preview",
		width = inner_w,
		align = "center",
		gap = 12,
	}, preview_children)

	-- Footer row: keyboard hints on left, solid accent Copy [Enter] button on right.
	local escape_label = if has_query then "Clear" else "Close"
	local hint_children: { ViewNode } = {}
	if not layout.short_hint then
		if cur ~= nil then
			table.insert(hint_children, render_hint_group("emoji-hint-move", "← → ↑ ↓", "Move", keycap_radius))
		end
		table.insert(hint_children, render_hint_group("emoji-hint-tab", "Tab", "Category", keycap_radius))
	end
	table.insert(hint_children, render_hint_group("emoji-hint-esc", "Esc", escape_label, keycap_radius))

	local footer_hint = ui.row({
		key = "emoji-footer-hint",
		align = "center",
		gap = if layout.stack_footer then 8 else 12,
		min_width = 0,
	}, hint_children)

	local footer_children: { ViewNode } = { footer_hint }
	if cur ~= nil then
		table.insert(
			footer_children,
			ui.row({
				key = "emoji-footer-copy",
				bg = "accent",
				radius = btn_radius,
				height = layout.copy_height,
				padding = { v = 0, h = 10 },
				gap = 7,
				align = "center",
				justify = "center",
				tooltip = "Copy selected emoji (Enter)",
				press_scale = 0.98,
				on_press = ui.action("select_emoji", { index = state.selected }),
			}, {
				ui.text("Copy", {
					color = "text.inverse",
					font_size = 12,
					font_weight = "semibold",
				}),
				render_keycap("emoji-footer-copy-cap", "Enter", keycap_radius, "text.inverse", "text.inverse", nil),
			})
		)
	end

	local footer_container: typeof(ui.col) = if layout.stack_footer then ui.col else ui.row
	local footer = footer_container({
		key = "emoji-footer",
		width = inner_w,
		align = if layout.stack_footer then "start" else "center",
		justify = if layout.stack_footer then "start" else "space-between",
		gap = if layout.stack_footer then 6 else 10,
	}, footer_children)

	return ui.col({
		key = "kylver-emojis-modal",
		width = inner_w,
		gap = if layout.compact then COMPACT_GAP else SECTION_GAP,
	}, {
		search_bar,
		category_tabs(state, inner_w, layout.tab_count, tab_radius),
		grid_content,
		ui.separator({ key = "emoji-footer-sep", width = inner_w }),
		preview_bar,
		footer,
	})
end

return View
