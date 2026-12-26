--!strict
-- SPDX-License-Identifier: MIT

type Bookmark = {
	id: string,
	title: string,
	url: string,
}

local BOOKMARKS: { Bookmark } = {
	{ id = "bm.docs", title = "Kylver Documentation", url = "https://kylver.dev/docs" },
	{ id = "bm.github", title = "Kylver GitHub", url = "https://github.com/wmfeht/kylver-de" },
	{ id = "bm.rust", title = "Rust Reference", url = "https://doc.rust-lang.org/reference/" },
}

local function trim(value: string): string
	return (string.gsub(value, "^%s*(.-)%s*$", "%1"))
end

local function query(req: SearchQueryRequest): SearchResponse
	local needle = trim(req.query)
	local rows: { SearchResultRow } = {}
	for idx, bm in BOOKMARKS do
		if needle == "" then
			table.insert(rows, {
				id = bm.id,
				kind = "action",
				icon = "globe",
				label = bm.title,
				detail = bm.url,
				path = "Bookmarks",
				score = idx,
				section = "extension",
				action = {
					kind = "copy-text",
					value = bm.url,
					feedback = "Copied " .. bm.title,
				},
			})
		else
			local hit = kylver.search.fzf_score(needle, bm.title) or kylver.search.fzf_score(needle, bm.url)
			if hit ~= nil then
				table.insert(rows, {
					id = bm.id,
					kind = "action",
					icon = "globe",
					label = bm.title,
					detail = bm.url,
					path = "Bookmarks",
					score = -hit.score,
					section = "extension",
					match_ranges = hit.ranges,
					action = {
						kind = "copy-text",
						value = bm.url,
						feedback = "Copied " .. bm.title,
					},
				})
			end
		end
	end
	table.sort(rows, function(a, b)
		if a.score ~= b.score then
			return a.score < b.score
		end
		return a.id < b.id
	end)
	return { rows = rows }
end

return {
	query = query,
}
