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

local function all_short_terms(query: string): boolean
	local saw = false
	for word in string.gmatch(string.lower(query), "[%w]+") do
		saw = true
		if #word >= 3 then
			return false
		end
	end
	return saw
end

local function short_terms_match_item(item: SearchMenuItem, query: string): boolean
	local label_lower = string.lower(item.label)
	for term in string.gmatch(string.lower(query), "[%w]+") do
		local ok = false
		for w in string.gmatch(label_lower, "[%w]+") do
			if string.sub(w, 1, #term) == term then
				ok = true
				break
			end
		end
		if not ok then
			for _, alias in item.aliases do
				for w in string.gmatch(string.lower(alias), "[%w]+") do
					if string.sub(w, 1, #term) == term then
						ok = true
						break
					end
				end
				if ok then
					break
				end
			end
		end
		if not ok then
			return false
		end
	end
	return true
end

local function row_detail(item: SearchMenuItem): string
	if item.parent_path == "" then
		return item.description
	end
	if item.parent == "settings" and item.description ~= "" then
		return item.parent_path .. " · " .. item.description
	end
	return item.parent_path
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

local function query(req: SearchQueryRequest): SearchResponse
	local trimmed = string.gsub(req.query, "^%s*(.-)%s*$", "%1")
	if trimmed == "" or req.scope == "windows" or req.scope == "recent" then
		return { rows = {} }
	end
	local query_norm = kylver.search.normalize_phrase(trimmed)
	if query_norm == "" then
		return { rows = {} }
	end
	local needle = string.lower(trimmed)
	local short_query = all_short_terms(needle)

	type Candidate = {
		item: SearchMenuItem,
		tier_base: number,
		fzf_score: number,
		match_ranges: { SearchMatchSpan },
		detail: string,
		detail_ranges: { SearchMatchSpan },
	}
	local matched: { Candidate } = {}
	local has_settings_child = false

	for _, item in kylver.search.menu_items(req.scope) do
		if item.id ~= "root" and item.kind ~= "app" then
			if item.parent == "settings" and short_query and not short_terms_match_item(item, needle) then
				continue
			end
			local is_exact = string.lower(item.label) == needle or kylver.search.normalize_phrase(item.label) == query_norm
			local primary = match_either(trimmed, query_norm, item.label)
			local tier_base: number? = nil
			local fzf_score = 0
			local match_ranges: { SearchMatchSpan } = {}
			local detail = row_detail(item)
			local detail_ranges: { SearchMatchSpan } = {}

			if primary ~= nil then
				tier_base = if is_exact then TIER_EXACT else TIER_NAME
				fzf_score = primary.score
				match_ranges = primary.ranges
			elseif is_exact then
				tier_base = TIER_EXACT
				match_ranges = { { start = 0, ["end"] = #item.label } }
			else
				local best_s: number? = nil
				local best_text = ""
				local best_r: { SearchMatchSpan } = {}
				local best_alias = false

				local function consider(score: number, val: string, ranges: { SearchMatchSpan }, is_alias: boolean)
					if best_s == nil or score > best_s then
						best_s = score
						best_text = val
						best_r = ranges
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
					local hit = match_either(trimmed, query_norm, alias)
					if hit ~= nil then
						consider(hit.score, alias, hit.ranges, true)
					end
				end
				for _, term in item.search_terms do
					local tok = kylver.search.searchable_token(term)
					local hit = match_either(trimmed, query_norm, tok)
					if hit ~= nil then
						consider(hit.score, tok, hit.ranges, true)
					end
				end

				if best_s ~= nil then
					tier_base = TIER_SECONDARY
					fzf_score = best_s
					if best_alias then
						detail, detail_ranges = format_alias_detail(item.parent_path, best_text, item.description, best_r)
					else
						local start_pos = string.find(detail, best_text, 1, true)
						if start_pos ~= nil then
							local offset = start_pos - 1
							for _, span in best_r do
								table.insert(detail_ranges, { start = offset + span.start, ["end"] = offset + span["end"] })
							end
						end
					end
				end
			end

			if tier_base ~= nil then
				if item.parent == "settings" then
					has_settings_child = true
				end
				table.insert(matched, {
					item = item,
					tier_base = tier_base,
					fzf_score = fzf_score,
					match_ranges = match_ranges,
					detail = detail,
					detail_ranges = detail_ranges,
				})
			end
		end
	end

	local effective_scope = if req.scope == "power" then "session" else req.scope
	local rows: { SearchResultRow } = {}
	for _, c in matched do
		if not (c.item.id == "settings" and has_settings_child and c.tier_base > TIER_NAME) then
			local section: SearchRowSection = if c.item.parent == effective_scope then "main" else "drilldown"
			table.insert(rows, {
				id = c.item.id,
				kind = c.item.kind,
				badge = c.item.badge,
				icon = c.item.icon,
				app_icon = c.item.app_icon,
				icon_path = c.item.icon_path,
				app_id = c.item.app_id,
				label = c.item.label,
				original_label = c.item.original_label,
				icon_override = c.item.icon_override,
				color_override = c.item.color_override,
				target = c.item.target,
				detail = c.detail,
				path = c.item.path,
				child_count = c.item.child_count,
				pinned = c.item.pinned,
				score = combined_score(c.tier_base, c.fzf_score),
				section = section,
				match_ranges = c.match_ranges,
				detail_match_ranges = c.detail_ranges,
				action = c.item.action,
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
