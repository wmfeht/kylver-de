--!strict
-- SPDX-License-Identifier: MIT

local TIER_EXACT = -90000
local TIER_NAME = -50000
local TIER_SECONDARY = -10000
local TIER_SPAN = 29990
local MAX_COMBINED = 2999
local SCORE_SCALE = 10

local function combined_score(tier_base: number, fzf: number, frecency: number): number
	local sum = math.max(0, fzf) + math.max(0, frecency)
	if sum > MAX_COMBINED then
		sum = MAX_COMBINED
	end
	return tier_base + math.round(TIER_SPAN - sum * SCORE_SCALE)
end

local function match_either(trimmed: string, query_norm: string, hay: string): FzfMatch?
	local hit = kylver.search.fzf_score(trimmed, hay)
	if hit ~= nil then
		return hit
	end
	if query_norm ~= "" and query_norm ~= trimmed then
		return kylver.search.fzf_score(query_norm, hay)
	end
	return nil
end

local function format_alias_detail(parent_path: string, matched: string, description: string, ranges: { SearchMatchSpan }): (string, { SearchMatchSpan })
	local prefix = if parent_path ~= "" then parent_path .. ' · Matches "' else 'Matches "'
	local offset = #prefix
	local shifted: { SearchMatchSpan } = {}
	for _, span in ranges do
		table.insert(shifted, { start = offset + span.start, ["end"] = offset + span["end"] })
	end
	if parent_path ~= "" then
		return prefix .. matched .. '"', shifted
	elseif description ~= "" then
		return prefix .. matched .. '" · ' .. description, shifted
	else
		return prefix .. matched .. '"', shifted
	end
end

local function best_secondary(item: SearchMenuItem, trimmed: string, query_norm: string): (number?, string?, { SearchMatchSpan }, boolean)
	local best_score: number? = nil
	local best_text: string? = nil
	local best_ranges: { SearchMatchSpan } = {}
	local best_alias = false
	local label_norm = kylver.search.normalize_phrase(item.label)

	local function consider(score: number, text_val: string, ranges: { SearchMatchSpan }, is_alias: boolean)
		if best_score == nil or score > best_score then
			best_score = score
			best_text = text_val
			best_ranges = ranges
			best_alias = is_alias
		end
	end

	if item.description ~= "" then
		local hit = match_either(trimmed, query_norm, item.description)
		if hit ~= nil then
			consider(hit.score, item.description, hit.ranges, false)
		end
	end

	for _, alias in item.aliases do
		if alias ~= "" and kylver.search.normalize_phrase(alias) ~= label_norm then
			local hit = match_either(trimmed, query_norm, alias)
			if hit ~= nil then
				consider(hit.score, alias, hit.ranges, true)
			end
		end
	end

	for _, term in item.search_terms do
		local tok = kylver.search.searchable_token(term)
		local hit = match_either(trimmed, query_norm, tok)
		if hit ~= nil then
			consider(hit.score, tok, hit.ranges, true)
		end
	end

	if item.app_id ~= "" then
		local tok = kylver.search.searchable_token(item.app_id)
		local hit = match_either(trimmed, query_norm, tok)
		if hit ~= nil then
			consider(hit.score, tok, hit.ranges, true)
		end
	end

	if item.original_label ~= "" and item.original_label ~= item.label then
		local hit = match_either(trimmed, query_norm, item.original_label)
		if hit ~= nil then
			consider(hit.score, item.original_label, hit.ranges, true)
		end
	end

	if best_score == nil then
		return nil, nil, {}, false
	end
	return best_score, best_text, best_ranges, best_alias
end

local function query(req: SearchQueryRequest): SearchResponse
	local trimmed = string.gsub(req.query, "^%s*(.-)%s*$", "%1")
	if trimmed == "" or (req.scope ~= "root" and req.scope ~= "apps") then
		return { rows = {} }
	end
	local query_norm = kylver.search.normalize_phrase(trimmed)
	if query_norm == "" then
		return { rows = {} }
	end
	local needle = string.lower(trimmed)
	local rows: { SearchResultRow } = {}

	for _, item in kylver.search.apps() do
		local is_exact = string.lower(item.label) == needle or kylver.search.normalize_phrase(item.label) == query_norm
		local primary = match_either(trimmed, query_norm, item.label)
		local tier_base: number? = nil
		local fzf_score = 0
		local match_ranges: { SearchMatchSpan } = {}
		local detail = if item.description ~= "" then item.description else item.parent_path
		local detail_ranges: { SearchMatchSpan } = {}

		if primary ~= nil then
			tier_base = if is_exact then TIER_EXACT else TIER_NAME
			fzf_score = primary.score
			match_ranges = primary.ranges
		elseif is_exact then
			tier_base = TIER_EXACT
			match_ranges = { { start = 0, ["end"] = #item.label } }
		else
			local s_score, s_text, s_ranges, s_alias = best_secondary(item, trimmed, query_norm)
			if s_score ~= nil and s_text ~= nil then
				tier_base = TIER_SECONDARY
				fzf_score = s_score
				if s_alias then
					detail, detail_ranges = format_alias_detail(item.parent_path, s_text, item.description, s_ranges)
				else
					local start_pos = string.find(detail, s_text, 1, true)
					if start_pos ~= nil then
						local offset = start_pos - 1
						for _, span in s_ranges do
							table.insert(detail_ranges, { start = offset + span.start, ["end"] = offset + span["end"] })
						end
					else
						detail = s_text
						detail_ranges = s_ranges
					end
				end
			end
		end

		if tier_base ~= nil then
			local frecency = kylver.search.frecency_boost(item.app_id, req.now_unix)
			local last_launched = kylver.search.last_launched(item.app_id)
			table.insert(rows, {
				id = item.id,
				kind = "app" :: SearchRowKind,
				badge = item.badge,
				icon = item.icon,
				app_icon = item.app_icon,
				icon_path = item.icon_path,
				app_id = item.app_id,
				label = item.label,
				original_label = item.original_label,
				icon_override = item.icon_override,
				color_override = item.color_override,
				target = item.target,
				detail = detail,
				path = item.path,
				child_count = item.child_count,
				pinned = item.pinned,
				score = combined_score(tier_base, fzf_score, frecency),
				section = "apps" :: SearchRowSection,
				match_ranges = match_ranges,
				detail_match_ranges = detail_ranges,
				last_launched = last_launched,
				action = item.action,
			})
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
