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

local function recent_row(file: SearchRecentFile, score: number, match_ranges: { SearchMatchSpan }, detail_ranges: { SearchMatchSpan }): SearchResultRow
	return {
		id = "recent." .. file.path,
		kind = "recent-file",
		badge = "none",
		icon = if file.is_dir then "folder" else "file-text",
		label = file.name,
		original_label = file.name,
		detail = file.detail,
		path = file.path,
		score = score,
		section = "recent",
		match_ranges = match_ranges,
		detail_match_ranges = detail_ranges,
		action = {
			kind = "open-file",
			path = file.path,
		},
	}
end

local function indexed_row(file: SearchIndexedFile): SearchResultRow
	return {
		id = "file." .. file.path,
		kind = "recent-file",
		badge = "none",
		icon = if file.is_dir then "folder" else "file-text",
		label = file.name,
		original_label = file.name,
		detail = file.parent_display,
		path = file.path,
		score = file.score,
		section = "recent",
		match_ranges = file.match_ranges,
		detail_match_ranges = file.detail_match_ranges,
		action = {
			kind = "open-file",
			path = file.path,
		},
	}
end

local function search_recent(trimmed: string, scope: string, limit: number): { SearchResultRow }
	if scope ~= "root" and scope ~= "recent" then
		return {}
	end
	local rows: { SearchResultRow } = {}
	local needle = string.lower(trimmed)
	for idx, file in kylver.search.recent_files() do
		if trimmed == "" then
			table.insert(rows, recent_row(file, idx, {}, {}))
		else
			local primary = kylver.search.fzf_score(trimmed, file.name)
			if primary ~= nil then
				local tier = if string.lower(file.name) == needle then TIER_EXACT else TIER_NAME
				table.insert(rows, recent_row(file, combined_score(tier, primary.score), primary.ranges, {}))
			else
				local secondary = kylver.search.fzf_score(trimmed, file.parent_display)
				if secondary ~= nil then
					local d_ranges = secondary.ranges
					local d_hit = kylver.search.fzf_score(trimmed, file.detail)
					if d_hit ~= nil then
						d_ranges = d_hit.ranges
					end
					table.insert(rows, recent_row(file, combined_score(TIER_SECONDARY, secondary.score), {}, d_ranges))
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
	local out: { SearchResultRow } = {}
	for i = 1, math.min(#rows, limit) do
		table.insert(out, rows[i])
	end
	return out
end

local function query(req: SearchQueryRequest): SearchResponse
	local scoped = req.predicate == "prefix:/"
	local trimmed = trim(req.query)
	if scoped then
		if string.sub(trimmed, 1, 1) == "/" then
			trimmed = trim(string.sub(trimmed, 2))
		end
		local rows: { SearchResultRow } = {}
		local indexed = kylver.search.search_files(trimmed, req.limit)
		for _, file in indexed do
			table.insert(rows, indexed_row(file))
		end
		if #rows == 0 and req.features.max_recent > 0 then
			return { rows = search_recent(trimmed, "recent", req.limit) }
		end
		return { rows = rows }
	end
	if req.features.max_recent == 0 or trimmed == "" then
		return { rows = {} }
	end
	return { rows = search_recent(trimmed, req.scope, req.limit) }
end

return {
	query = query,
}
