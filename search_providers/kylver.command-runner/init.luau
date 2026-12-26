--!strict
-- SPDX-License-Identifier: MIT

local PRIMARY_RUN_SCORE = -90000
local EMPTY_HISTORY_BASE_SCORE = -80000
local MATCH_HISTORY_BASE_SCORE = -50000
local PATH_BASE_SCORE = 10000

local function trim(value: string): string
	return (string.gsub(value, "^%s*(.-)%s*$", "%1"))
end

local function is_word_boundary(hay_chars: { number }, index: number): boolean
	if index <= 1 then
		return true
	end
	local prev = hay_chars[index - 1]
	return not (
		(prev >= 48 and prev <= 57)
		or (prev >= 65 and prev <= 90)
		or (prev >= 97 and prev <= 122)
	)
end

local function fuzzy_subsequence_score(needle: string, haystack: string): number?
	local needle_chars: { number } = {}
	for _, cp in utf8.codes(needle) do
		if cp ~= 32 and cp ~= 9 and cp ~= 10 and cp ~= 13 then
			table.insert(needle_chars, cp)
		end
	end
	if #needle_chars < 2 then
		return nil
	end
	local hay_chars: { number } = {}
	for _, cp in utf8.codes(haystack) do
		table.insert(hay_chars, cp)
	end
	local ni = 1
	local first_pos: number? = nil
	local prev_pos: number? = nil
	local gaps = 0
	local boundary_hits = 0
	for hi, ch in hay_chars do
		if ni <= #needle_chars and ch == needle_chars[ni] then
			if first_pos == nil then
				first_pos = hi - 1
			end
			if prev_pos ~= nil then
				gaps += (hi - prev_pos - 1)
			end
			if is_word_boundary(hay_chars, hi) then
				boundary_hits += 1
			end
			prev_pos = hi
			ni += 1
		end
	end
	if ni <= #needle_chars then
		return nil
	end
	local start_penalty = math.min(first_pos or 0, 20)
	local gap_penalty = math.min(gaps, 40)
	local boundary_bonus = math.min(boundary_hits, 6) * 2
	return math.max(58, 75 + start_penalty + gap_penalty - boundary_bonus)
end

local function history_match_tier(needle: string, command_lower: string): number?
	if command_lower == needle then
		return 0
	end
	if string.sub(command_lower, 1, #needle) == needle then
		return 10
	end
	for word in string.gmatch(command_lower, "%S+") do
		if string.sub(word, 1, #needle) == needle then
			return 18
		end
	end
	if string.find(command_lower, needle, 1, true) ~= nil then
		return 30
	end
	if string.find(needle, "%s") ~= nil then
		local all_match = true
		for token in string.gmatch(needle, "%S+") do
			if string.find(command_lower, token, 1, true) == nil then
				all_match = false
				break
			end
		end
		if all_match then
			return 40
		end
	end
	return fuzzy_subsequence_score(needle, command_lower)
end

local function make_command_row(id: string, label: string, detail: string, command: string, terminal: boolean, score: number): SearchResultRow
	return {
		id = id,
		kind = "command",
		badge = if terminal then "tui" else "none",
		icon = "terminal",
		label = label,
		detail = detail,
		path = "Run a program",
		score = score,
		section = "command",
		action = {
			kind = "run-command",
			command = command,
			terminal = terminal,
		},
	}
end

local function history_detail(entry: SearchCommandHistoryEntry, now_unix: number): string
	local age = kylver.search.relative_time(entry.last_used_unix, now_unix)
	local runs = math.max(1, entry.run_count)
	if entry.terminal then
		return "History · Run " .. tostring(runs) .. "× · Terminal · " .. age
	end
	return "History · Run " .. tostring(runs) .. "× · " .. age
end

local function query(req: SearchQueryRequest): SearchResponse
	if not req.features.enable_command_runner then
		return { rows = {} }
	end
	local raw = req.query
	if req.predicate == "prefix:>" and string.sub(trim(raw), 1, 1) ~= ">" then
		raw = ">" .. raw
	end
	local cmd = kylver.search.parse_command(raw)
	if cmd == nil then
		return { rows = {} }
	end
	local rows: { SearchResultRow } = {}
	local history = kylver.search.command_history()
	if cmd == "" then
		for idx, entry in history do
			if #rows >= req.limit then
				break
			end
			table.insert(rows, make_command_row(
				"cmd.history." .. tostring(idx - 1),
				entry.command,
				history_detail(entry, req.now_unix),
				entry.command,
				entry.terminal,
				EMPTY_HISTORY_BASE_SCORE + (idx - 1)
			))
		end
		return { rows = rows }
	end

	table.insert(rows, make_command_row(
		"cmd.run",
		cmd,
		"No shell · Enter runs directly · Shift+Enter runs in terminal",
		cmd,
		false,
		PRIMARY_RUN_SCORE
	))

	local needle = string.lower(cmd)
	type RankedHistory = {
		score: number,
		idx: number,
		entry: SearchCommandHistoryEntry,
	}
	local matched_history: { RankedHistory } = {}
	for idx, entry in history do
		local tier = history_match_tier(needle, string.lower(entry.command))
		if tier ~= nil then
			local recency_penalty = math.min(idx - 1, 100) * 6
			local freq_bonus = math.min(entry.run_count, 50) * 8
			local score = MATCH_HISTORY_BASE_SCORE + tier * 100 + recency_penalty - freq_bonus
			table.insert(matched_history, {
				score = score,
				idx = idx - 1,
				entry = entry,
			})
		end
	end
	table.sort(matched_history, function(a: RankedHistory, b: RankedHistory): boolean
		if a.score ~= b.score then
			return a.score < b.score
		end
		if a.idx ~= b.idx then
			return a.idx < b.idx
		end
		return a.entry.command < b.entry.command
	end)

	local seen: { [string]: boolean } = {}
	for _, hit in matched_history do
		if #rows >= req.limit then
			return { rows = rows }
		end
		if not seen[hit.entry.command] then
			seen[hit.entry.command] = true
			table.insert(rows, make_command_row(
				"cmd.history." .. tostring(hit.idx),
				hit.entry.command,
				history_detail(hit.entry, req.now_unix),
				hit.entry.command,
				hit.entry.terminal,
				hit.score
			))
		end
	end

	local remaining = req.limit - #rows
	if remaining > 0 and string.find(cmd, "%s") == nil then
		local path_offset = 0
		for _, exe in kylver.search.path_executables(cmd, remaining + 8) do
			if not seen[exe] then
				seen[exe] = true
				table.insert(rows, make_command_row(
					"cmd.path." .. exe,
					exe,
					"Program in $PATH · Tab completes",
					exe,
					false,
					PATH_BASE_SCORE + path_offset
				))
				path_offset += 1
				if #rows >= req.limit then
					break
				end
			end
		end
	end

	return { rows = rows }
end

return {
	query = query,
}
