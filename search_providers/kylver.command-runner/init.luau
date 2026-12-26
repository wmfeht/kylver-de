--!strict
-- SPDX-License-Identifier: MIT

local function trim(value: string): string
	return (string.gsub(value, "^%s*(.-)%s*$", "%1"))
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
	local score = 0
	if cmd ~= "" then
		table.insert(rows, make_command_row(
			"cmd.run",
			cmd,
			"No shell · Enter runs directly · Shift+Enter runs in terminal",
			cmd,
			false,
			score
		))
		score += 1
	end

	local needle = string.lower(cmd)
	local seen: { [string]: boolean } = {}
	local history = kylver.search.command_history()
	for idx, entry in history do
		if needle == "" or string.find(string.lower(entry.command), needle, 1, true) ~= nil then
			if not seen[entry.command] then
				seen[entry.command] = true
				local age = kylver.search.relative_time(entry.last_used_unix, req.now_unix)
				local detail = if entry.terminal
					then "History · Terminal · " .. age
					else "History · " .. age
				table.insert(rows, make_command_row(
					"cmd.history." .. tostring(idx),
					entry.command,
					detail,
					entry.command,
					entry.terminal,
					score
				))
				score += 1
				if #rows >= req.limit then
					return { rows = rows }
				end
			end
		end
	end

	local remaining = req.limit - #rows
	if remaining > 0 then
		local first_word = string.match(cmd, "^(%S+)") or ""
		local has_args = string.find(cmd, "%s") ~= nil
		if not has_args then
			for _, exe in kylver.search.path_executables(first_word, remaining + 8) do
				if not seen[exe] then
					seen[exe] = true
					table.insert(rows, make_command_row(
						"cmd.path." .. exe,
						exe,
						"Program in $PATH · Tab completes",
						exe,
						false,
						score
					))
					score += 1
					if #rows >= req.limit then
						break
					end
				end
			end
		end
	end

	return { rows = rows }
end

return {
	query = query,
}
