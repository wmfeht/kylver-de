--!strict
-- SPDX-License-Identifier: MIT

-- kylver.emojis/view.luau
-- Pure declarative ViewNode builders for the 480px framed-card Emoji Picker modal
-- and optional compact bar icon button.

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

local MAX_VISIBLE_ROWS = 7
local GRID_GAP = 6
local CARD_PADDING = 14
local SECTION_GAP = 10
local COMPACT_GAP = 4

local BAR_EMOJI_GLYPH = "󰞅"
local SEARCH_GLYPH = ""
local EMPTY_GLYPH = "󰈉"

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
	compact: boolean,
}

function View.layout(config: EmojiConfig, modal_ctx: any): Layout
	local ctx: any = if type(modal_ctx) == "table" then modal_ctx else {}
	local scale = math.max(1, ctx.font_scale or 1)
	-- Match the manifest's card envelope and panel_card_frame_with_effects padding.
	local width = math.min(480, math.max(320, ctx.monitor_width or 1920) * 0.90) - 2 * CARD_PADDING
	local height = math.max(240, ctx.monitor_height or 1080) * 0.85 - 2 * CARD_PADDING
	local cols = config.columns
	local cell = math.min(54, math.floor((width - (cols - 1) * GRID_GAP) / cols))
	local stack_footer = width < 380 * scale
	-- Budget the taller search state, tabs, divider, preview and any separate hint line.
	local search = 16 + math.max(30, math.ceil(18 * scale))
	local hints = if stack_footer then 4 + math.ceil(14 * scale) else 0
	local body = height - search - 30 - 1 - hints
	local available = body - math.ceil(42 * scale) - 4 * SECTION_GAP
	-- On short displays trade the keywords and empty-state icon for a complete row.
	local compact = available < math.max(cell, math.ceil(56 * scale))
	if compact then
		available = body - math.ceil(21 * scale) - 4 * COMPACT_GAP
		cell = math.min(cell, math.max(16, math.floor(available)))
	end
	return {
		compact = compact,
		width = width,
		cell = cell,
		-- Rune scales font_size before laying out the glyph and its line box.
		glyph_size = math.min(24, math.floor(cell * 0.75) / scale),
		rows = math.clamp(math.floor((available + GRID_GAP) / (cell + GRID_GAP)), 1, MAX_VISIBLE_ROWS),
		empty_height = math.clamp(available, math.ceil(17 * scale), 220),
		tab_count = if width >= 440 * scale then 3 else 1,
		stack_footer = stack_footer,
		short_hint = width < 220 * scale,
	}
end

local function category_arrow(previous: boolean): ViewNode
	return ui.button({
		key = if previous then "emoji-category-prev" else "emoji-category-next",
		label = if previous then "‹" else "›",
		tooltip = if previous then "Previous category (Shift+Tab)" else "Next category (Tab)",
		variant = "ghost",
		width = 26,
		justify = "center",
		on_press = ui.action("cycle_category", { direction = if previous then "left" else "right" }),
	})
end

local function category_tabs(state: EmojiState, width: number, tab_count: number): ViewNode
	-- Luau scroll nodes have no reveal-by-key API. Slide a window of whole tabs
	-- with the selection, leaving both ends reachable by pointer and wheel.
	local active = table.find(state.categories, state.active_category) or 1
	local count = math.min(tab_count, #state.categories)
	local first = math.clamp(active - math.floor(count / 2), 1, #state.categories - count + 1)
	local tabs: { ViewNode } = { category_arrow(true) }
	for i = first, first + count - 1 do
		local cat = state.categories[i]
		local selected = state.query == "" and i == active
		table.insert(tabs, ui.button({
			key = "emoji-tab:" .. tostring(i) .. ":" .. cat,
			label = cat,
			tooltip = cat,
			variant = if selected then "pill" else "ghost",
			active = selected,
			flex = 1,
			min_width = 0,
			clip = true,
			justify = "center",
			padding = { v = 4, h = 4 },
			on_press = ui.action("select_category", { category = cat }),
		}))
	end
	table.insert(tabs, category_arrow(false))
	return ui.row({
		key = "emoji-category-tabs",
		width = width,
		gap = 4,
		align = "center",
		on_wheel = ui.action("cycle_category"),
	}, tabs)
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

local function fallback_glyph_node(idx: number, name: string, cell_size: number, is_sel: boolean): ViewNode
	local words = fallback_words(name)
	local fg = if is_sel then "text.inverse" else "text.strong"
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

function View.render_modal(state: EmojiState, modal_ctx: any, layout: Layout): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local has_emoji_font = if type(modal_ctx) == "table" and modal_ctx.emoji_font == false
		then false
		else true
	local radius = math.min(math.max(0, corner_radius), 12)
	local cell_radius = math.min(radius, 8)
	local cols = state.config.columns
	local inner_w = layout.width
	local cell_size = layout.cell
	local grid_w = cols * cell_size + (cols - 1) * GRID_GAP

	-- Search input header
	local has_query = state.query ~= ""
	local search_children: { ViewNode } = {
		ui.text(SEARCH_GLYPH, {
			key = "emoji-search-icon",
			color = if has_query then "accent" else "text.muted",
			font_size = 13,
		}),
		ui.text(if has_query then state.query else "Search emojis...", {
			key = "emoji-search-query",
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
				key = "emoji-search-clear",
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
		ui.text(tostring(#state.filtered), {
			key = "emoji-match-count",
			color = "text.muted",
			font_size = 11,
		})
	)

	local search_bar = ui.row({
		key = "emoji-search-bar",
		width = inner_w,
		bg = "surface.raised",
		border_color = if has_query then "accent" else "border",
		border_width = 1,
		radius = cell_radius,
		padding = { v = 8, h = 12 },
		gap = 8,
		align = "center",
	}, search_children)

	-- Windowed 2D emoji grid centered around the selection.
	local grid_content: ViewNode
	local total = #state.filtered
	if total == 0 then
		local empty_msg = if has_query
			then "No matching emojis"
			elseif state.active_category == "Recent" then "No recent emojis yet"
			else "No emojis available"
		local label = ui.text(empty_msg, {
			key = "emoji-empty-label",
			max_width = inner_w,
			ellipsize = true,
			color = "text.muted",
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
			ui.text(EMPTY_GLYPH, {
				key = "emoji-empty-icon",
				color = "text.muted",
				font_size = 28,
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
					bg = if is_sel then "accent" else "surface.raised",
					border_color = if is_sel then "accent" else "border",
					border_width = if is_sel then 2 else 0,
					hover_bg = if is_sel then "accent" else "hover",
					tooltip = item.name,
					on_press = ui.action("select_emoji", { index = idx }),
				}, {
					if has_emoji_font
						then ui.text(item.glyph, {
							key = "emoji-glyph:" .. tostring(idx),
							font_size = layout.glyph_size,
							align = "center",
						})
						else fallback_glyph_node(idx, item.name, cell_size, is_sel),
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

	-- Footer bar: focused emoji's large glyph, full CLDR name, keywords, and key hint
	local cur: EmojiEntry? = if state.selected >= 1 and state.selected <= total
		then state.filtered[state.selected]
		else nil
	local footer_name = if cur ~= nil then cur.name else "Select an emoji"
	local footer_keywords = if cur ~= nil and cur.keywords_display ~= ""
		then cur.keywords_display
		elseif cur ~= nil then cur.category
		else "Type to search across all categories"

	local copy_hint = if cur ~= nil then "Enter copy · " else ""
	local tab_hint = if layout.short_hint then "" else "Tab category · "
	local escape_hint = if has_query then "Esc clear" else "Esc close"
	local preview_children: { ViewNode } = {}
	if has_emoji_font then
		table.insert(
			preview_children,
			ui.text(if cur ~= nil then cur.glyph else "", {
				key = "emoji-footer-glyph",
				font_size = if layout.compact then 14 else 26,
			})
		)
	end
	table.insert(
		preview_children,
		ui.col({
			key = "emoji-footer-meta",
			flex = 1,
			min_width = 0,
			gap = 2,
		}, {
			ui.text(footer_name, {
				key = "emoji-footer-name",
				color = "text.strong",
				font_size = 13,
				font_weight = "semibold",
				ellipsize = true,
			}),
			if layout.compact then nil else ui.text(footer_keywords, {
				key = "emoji-footer-keywords",
				color = "text.muted",
				font_size = 11,
				ellipsize = true,
			}),
		})
	)
	local footer_container: typeof(ui.col) = if layout.stack_footer then ui.col else ui.row
	local footer = footer_container({
		key = "emoji-footer",
		width = inner_w,
		align = "center",
		justify = "space-between",
		padding = { top = 4 },
		gap = if layout.stack_footer then 4 else 10,
	}, {
		ui.row({
			key = "emoji-footer-preview",
			align = "center",
			gap = 10,
			width = if layout.stack_footer then inner_w else nil,
			flex = if layout.stack_footer then nil else 1,
			min_width = 0,
		}, preview_children),
		ui.text(copy_hint .. tab_hint .. escape_hint, {
			key = "emoji-footer-hint",
			color = "text.muted",
			font_size = 10,
		}),
	})

	return ui.col({
		key = "kylver-emojis-modal",
		width = inner_w,
		gap = if layout.compact then COMPACT_GAP else SECTION_GAP,
	}, {
		search_bar,
		category_tabs(state, inner_w, layout.tab_count),
		grid_content,
		ui.separator({ key = "emoji-footer-sep", width = inner_w }),
		footer,
	})
end

return View
