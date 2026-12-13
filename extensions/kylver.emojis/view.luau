--!strict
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
	loaded_path: string,
	active_recents_path: string,
	opened: boolean,
}

local View = {}

View.MAX_VISIBLE_ROWS = 7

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

function View.render_modal(state: EmojiState, modal_ctx: any): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local radius = math.min(math.max(0, corner_radius), 12)
	local cell_radius = math.min(radius, 8)
	local cols = math.clamp(math.floor(state.config.columns), 4, 12)

	-- Outer 480px framed card with standard padding yields ~450px inner content width.
	local inner_w = 450
	local grid_gap = 6
	local cell_size = math.clamp(math.floor((inner_w - (cols - 1) * grid_gap) / cols), 30, 54)
	local grid_w = cols * cell_size + (cols - 1) * grid_gap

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

	-- Category tab bar (Recent, All, plus the 8 canonical categories)
	local tab_nodes: { ViewNode } = {}
	for i, cat in ipairs(state.categories) do
		local is_active = (not has_query) and (cat == state.active_category)
		table.insert(
			tab_nodes,
			ui.button({
				key = "emoji-tab:" .. tostring(i) .. ":" .. cat,
				label = cat,
				variant = if is_active then "pill" else "ghost",
				active = is_active,
				padding = { v = 4, h = 10 },
				font_size = 11,
				on_press = ui.action("select_category", { category = cat }),
			})
		)
	end
	local tab_bar = ui.scroll({
		key = "emoji-category-tabs",
		width = inner_w,
		axis = "horizontal",
		clip = true,
		padding = { bottom = 10 },
		gap = 4,
	}, {
		ui.row({
			key = "emoji-category-row",
			gap = 4,
			align = "center",
		}, tab_nodes),
	})

	-- Windowed 2D emoji grid (columns × MAX_VISIBLE_ROWS centered around selected)
	local grid_content: ViewNode
	local total = #state.filtered
	if total == 0 then
		local empty_msg = if has_query
			then string.format('No emojis matching "%s"', state.query)
			elseif state.active_category == "Recent" then "No recent emojis yet"
			else "No emojis available"
		grid_content = ui.col({
			key = "emoji-empty",
			width = inner_w,
			height = 220,
			align = "center",
			justify = "center",
			gap = 8,
		}, {
			ui.text(EMPTY_GLYPH, {
				key = "emoji-empty-icon",
				color = "text.muted",
				font_size = 28,
			}),
			ui.text(empty_msg, {
				key = "emoji-empty-label",
				color = "text.muted",
				font_size = 13,
			}),
		})
	else
		local sel = math.clamp(state.selected, 1, total)
		local sel_row = math.floor((sel - 1) / cols)
		local total_rows = math.ceil(total / cols)
		local start_row = math.max(
			0,
			math.min(sel_row - math.floor(View.MAX_VISIBLE_ROWS / 2), total_rows - View.MAX_VISIBLE_ROWS)
		)
		local start_idx = start_row * cols + 1
		local end_idx = math.min(total, (start_row + View.MAX_VISIBLE_ROWS) * cols)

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
					ui.text(item.glyph, {
						key = "emoji-glyph:" .. tostring(idx),
						font_size = 24,
						align = "center",
					}),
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
				row_gap = grid_gap,
				col_gap = grid_gap,
			}, cells),
		})
	end

	-- Footer bar: focused emoji's large glyph, full CLDR name, keywords, and key hint
	local cur: EmojiEntry? = if state.selected >= 1 and state.selected <= total
		then state.filtered[state.selected]
		else nil
	local footer_name = if cur ~= nil then cur.name else "Select an emoji"
	local footer_keywords = "Type to search across all categories"
	if cur ~= nil then
		if cur.keywords_display ~= "" then
			footer_keywords = cur.keywords_display
		elseif cur.keywords ~= "" then
			local kw = cur.keywords
			if string.byte(kw, 1) == 34 and #kw >= 2 then
				kw = string.gsub(string.sub(kw, 2, -2), '","', " · ")
			end
			footer_keywords = kw
		else
			footer_keywords = cur.category
		end
	end

	local footer = ui.row({
		key = "emoji-footer",
		width = inner_w,
		align = "center",
		justify = "space-between",
		padding = { top = 4 },
		gap = 10,
	}, {
		ui.row({
			key = "emoji-footer-preview",
			align = "center",
			gap = 10,
			flex = 1,
			min_width = 0,
		}, {
			ui.text(if cur ~= nil then cur.glyph else "", {
				key = "emoji-footer-glyph",
				font_size = 26,
			}),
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
				ui.text(footer_keywords, {
					key = "emoji-footer-keywords",
					color = "text.muted",
					font_size = 11,
					ellipsize = true,
				}),
			}),
		}),
		ui.text("Enter copy · Tab category · Esc close", {
			key = "emoji-footer-hint",
			color = "text.muted",
			font_size = 10,
		}),
	})

	return ui.col({
		key = "kylver-emojis-modal",
		width = inner_w,
		gap = 10,
	}, {
		search_bar,
		tab_bar,
		grid_content,
		ui.separator({ key = "emoji-footer-sep", width = inner_w }),
		footer,
	})
end

return View
