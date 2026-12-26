--!strict
-- SPDX-License-Identifier: MIT

local TIER_EXACT = -90000
local TIER_NAME = -50000
local TIER_SECONDARY = -10000
local TIER_SPAN = 29990
local MAX_COMBINED = 2999
local SCORE_SCALE = 10

local function combined_score(tier_base: number, fzf: number): number
	local clamped = math.clamp(math.max(0, fzf), 0, MAX_COMBINED)
	return tier_base + math.round(TIER_SPAN - clamped * SCORE_SCALE)
end

local function trim(value: string): string
	return (string.gsub(value, "^%s*(.-)%s*$", "%1"))
end

local function window_row(win: SearchWindowEntry, score: number, disambiguate: boolean, match_ranges: { SearchMatchSpan }, detail_ranges: { SearchMatchSpan }): SearchResultRow
	local detail = if disambiguate then win.detail .. " · Window #" .. tostring(win.window_id) else win.detail
	return {
		id = win.item_id,
		kind = "window",
		badge = "none",
		icon = "app-window",
		app_icon = win.app_id,
		app_id = win.app_id,
		label = win.label,
		original_label = win.label,
		detail = detail,
		path = "Open Windows",
		score = score,
		section = "windows",
		match_ranges = match_ranges,
		detail_match_ranges = detail_ranges,
		action = {
			kind = "focus-window",
			window_id = win.window_id,
		},
	}
end

local function query(req: SearchQueryRequest): SearchResponse
	if not req.features.show_open_windows then
		return { rows = {} }
	end
	local scoped = req.predicate == "prefix:@"
	if not scoped and req.scope ~= "root" and req.scope ~= "windows" then
		return { rows = {} }
	end
	local trimmed = trim(req.query)
	if scoped and string.sub(trimmed, 1, 1) == "@" then
		trimmed = trim(string.sub(trimmed, 2))
	end
	if not scoped and trimmed == "" then
		return { rows = {} }
	end

	local windows = kylver.search.windows()
	local counts: { [string]: number } = {}
	for _, win in windows do
		local key = string.lower(win.label) .. "\0" .. string.lower(win.app_id) .. "\0" .. tostring(win.workspace_id)
		counts[key] = (counts[key] or 0) + 1
	end

	local rows: { SearchResultRow } = {}
	local needle = string.lower(trimmed)
	for idx, win in windows do
		local key = string.lower(win.label) .. "\0" .. string.lower(win.app_id) .. "\0" .. tostring(win.workspace_id)
		local disambiguate = (counts[key] or 0) > 1
		if trimmed == "" then
			table.insert(rows, window_row(win, idx, disambiguate, {}, {}))
		else
			local primary = kylver.search.fzf_score(trimmed, win.label)
			if primary ~= nil then
				local tier = if string.lower(win.label) == needle then TIER_EXACT else TIER_NAME
				table.insert(rows, window_row(win, combined_score(tier, primary.score), disambiguate, primary.ranges, {}))
			else
				local extra = kylver.search.searchable_token(win.app_id) .. " " .. win.app_id .. " workspace " .. tostring(win.workspace_id)
				local secondary = kylver.search.fzf_score(trimmed, extra)
				if secondary ~= nil then
					local d_ranges: { SearchMatchSpan } = {}
					local d_hit = kylver.search.fzf_score(trimmed, win.detail)
					if d_hit ~= nil then
						d_ranges = d_hit.ranges
					end
					table.insert(rows, window_row(win, combined_score(TIER_SECONDARY, secondary.score), disambiguate, {}, d_ranges))
				end
			end
		end
	end

	table.sort(rows, function(a: SearchResultRow, b: SearchResultRow): boolean
		if a.score ~= b.score then
			return a.score < b.score
		end
		local la = string.lower(a.label)
		local lb = string.lower(b.label)
		if la ~= lb then
			return la < lb
		end
		return a.id < b.id
	end)

	local limit = math.min(#rows, req.limit)
	local out: { SearchResultRow } = {}
	for i = 1, limit do
		table.insert(out, rows[i])
	end
	return { rows = out }
end

return {
	query = query,
}
