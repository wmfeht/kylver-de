--!strict
-- SPDX-License-Identifier: MIT

-- kylver.emojis/init.luau
-- 480px framed-card Emoji Picker modal with live cross-category search,
-- canonical CLDR category tabs, atomic recents persistence, 2D grid navigation,
-- and instant clipboard copy via shell.clipboard.copy.

local View = require("./view")

type EmojiEntry = View.EmojiEntry
type EmojiConfig = View.EmojiConfig
type EmojiState = View.EmojiState

local MODAL_ID = "kylver.emojis"

local SYSTEM_DATA_PATHS: { string } = {
	"/usr/share/kylver/emojis/emojis.json",
	"/usr/local/share/kylver/emojis/emojis.json",
}

local CANONICAL_CATEGORIES: { string } = {
	"Smileys & Emotion",
	"People & Body",
	"Animals & Nature",
	"Food & Drink",
	"Travel & Places",
	"Activities",
	"Objects",
	"Symbols & Flags",
}

local M = {}

--------------------------------------------------------------------------------
-- Built-in Fallback Dataset (36 common emojis across all 8 canonical categories)
--------------------------------------------------------------------------------

type RawFallbackEmoji = {
	glyph: string,
	name: string,
	keywords: { string },
	category: string,
}

local BUILTIN_FALLBACK: { RawFallbackEmoji } = {
	-- Smileys & Emotion
	{ glyph = "😀", name = "grinning face", keywords = { "smile", "happy", "grin", "face" }, category = "Smileys & Emotion" },
	{ glyph = "😂", name = "face with tears of joy", keywords = { "laugh", "joy", "tears", "funny" }, category = "Smileys & Emotion" },
	{ glyph = "😊", name = "smiling face with smiling eyes", keywords = { "blush", "happy", "smile", "warm" }, category = "Smileys & Emotion" },
	{ glyph = "😍", name = "smiling face with heart-eyes", keywords = { "love", "heart", "eyes", "crush" }, category = "Smileys & Emotion" },
	{ glyph = "🤔", name = "thinking face", keywords = { "think", "hmm", "ponder", "question" }, category = "Smileys & Emotion" },
	{ glyph = "❤️", name = "red heart", keywords = { "love", "heart", "red", "romance" }, category = "Smileys & Emotion" },

	-- People & Body
	{ glyph = "👍", name = "thumbs up", keywords = { "ok", "yes", "approve", "like", "hand" }, category = "People & Body" },
	{ glyph = "👋", name = "waving hand", keywords = { "wave", "hello", "hi", "bye", "hand" }, category = "People & Body" },
	{ glyph = "🙏", name = "folded hands", keywords = { "please", "thanks", "pray", "grateful" }, category = "People & Body" },
	{ glyph = "👏", name = "clapping hands", keywords = { "clap", "applause", "bravo", "congrats" }, category = "People & Body" },
	{ glyph = "💪", name = "flexed biceps", keywords = { "strong", "muscle", "flex", "power" }, category = "People & Body" },

	-- Animals & Nature
	{ glyph = "🐶", name = "dog face", keywords = { "dog", "puppy", "pet", "animal" }, category = "Animals & Nature" },
	{ glyph = "🐱", name = "cat face", keywords = { "cat", "kitty", "pet", "animal" }, category = "Animals & Nature" },
	{ glyph = "🦀", name = "crab", keywords = { "crab", "rust", "sea", "animal" }, category = "Animals & Nature" },
	{ glyph = "🐧", name = "penguin", keywords = { "penguin", "linux", "bird", "cold" }, category = "Animals & Nature" },
	{ glyph = "🌸", name = "cherry blossom", keywords = { "flower", "spring", "sakura", "nature" }, category = "Animals & Nature" },

	-- Food & Drink
	{ glyph = "☕", name = "hot beverage", keywords = { "coffee", "tea", "cafe", "drink" }, category = "Food & Drink" },
	{ glyph = "🍕", name = "pizza", keywords = { "pizza", "slice", "cheese", "food" }, category = "Food & Drink" },
	{ glyph = "🍔", name = "hamburger", keywords = { "burger", "food", "fast", "lunch" }, category = "Food & Drink" },
	{ glyph = "🍎", name = "red apple", keywords = { "apple", "fruit", "red", "healthy" }, category = "Food & Drink" },

	-- Travel & Places
	{ glyph = "🚀", name = "rocket", keywords = { "rocket", "launch", "space", "ship", "fast" }, category = "Travel & Places" },
	{ glyph = "🔥", name = "fire", keywords = { "fire", "flame", "hot", "lit" }, category = "Travel & Places" },
	{ glyph = "🏠", name = "house", keywords = { "home", "house", "building" }, category = "Travel & Places" },
	{ glyph = "🌍", name = "globe showing Europe-Africa", keywords = { "earth", "world", "globe", "planet" }, category = "Travel & Places" },

	-- Activities
	{ glyph = "🎉", name = "party popper", keywords = { "party", "celebration", "tada", "confetti" }, category = "Activities" },
	{ glyph = "✨", name = "sparkles", keywords = { "sparkle", "magic", "shine", "stars" }, category = "Activities" },
	{ glyph = "🎵", name = "musical note", keywords = { "music", "note", "song", "audio" }, category = "Activities" },
	{ glyph = "🎮", name = "video game", keywords = { "game", "controller", "play", "gaming" }, category = "Activities" },

	-- Objects
	{ glyph = "💻", name = "laptop", keywords = { "computer", "laptop", "code", "dev", "pc" }, category = "Objects" },
	{ glyph = "⚙️", name = "gear", keywords = { "settings", "config", "gear", "cog" }, category = "Objects" },
	{ glyph = "🔑", name = "key", keywords = { "key", "lock", "password", "secret" }, category = "Objects" },
	{ glyph = "📝", name = "memo", keywords = { "note", "write", "memo", "edit" }, category = "Objects" },

	-- Symbols & Flags
	{ glyph = "✅", name = "check mark button", keywords = { "check", "done", "ok", "yes", "pass" }, category = "Symbols & Flags" },
	{ glyph = "❌", name = "cross mark", keywords = { "cross", "no", "cancel", "error", "x" }, category = "Symbols & Flags" },
	{ glyph = "⚠️", name = "warning", keywords = { "warning", "alert", "caution", "danger" }, category = "Symbols & Flags" },
	{ glyph = "🏳️‍🌈", name = "rainbow flag", keywords = { "rainbow", "pride", "flag" }, category = "Symbols & Flags" },
}

--------------------------------------------------------------------------------
-- Pure-Luau RFC 8259 JSON Codec (UTF-16 surrogate pair decoding + fast path)
--------------------------------------------------------------------------------

local function skip_ws(s: string, i: number): number
	local n = #s
	while i <= n do
		local b = string.byte(s, i)
		if b == 32 or b == 9 or b == 10 or b == 13 then
			i += 1
		else
			break
		end
	end
	return i
end

local function encode_utf8(cp: number): string
	if cp < 0x80 then
		return string.char(cp)
	elseif cp < 0x800 then
		return string.char(0xC0 + math.floor(cp / 64), 0x80 + (cp % 64))
	elseif cp < 0x10000 then
		return string.char(
			0xE0 + math.floor(cp / 4096),
			0x80 + (math.floor(cp / 64) % 64),
			0x80 + (cp % 64)
		)
	end
	return string.char(
		0xF0 + math.floor(cp / 262144),
		0x80 + (math.floor(cp / 4096) % 64),
		0x80 + (math.floor(cp / 64) % 64),
		0x80 + (cp % 64)
	)
end

local parse_json_value: (s: string, i: number) -> (any, number)

local function parse_json_string(s: string, i: number): (string, number)
	i += 1 -- skip opening '"'
	local first_special = string.find(s, '[\\"]', i)
	if first_special == nil then
		error("unterminated JSON string")
	end
	if string.byte(s, first_special) == 34 then
		return string.sub(s, i, first_special - 1), first_special + 1
	end

	local parts: { string } = {}
	local n = #s
	local next_special: number? = first_special
	while i <= n do
		if next_special == nil then
			error("unterminated JSON string")
		end
		if next_special > i then
			table.insert(parts, string.sub(s, i, next_special - 1))
		end
		if string.byte(s, next_special) == 34 then
			return table.concat(parts), next_special + 1
		end
		local esc = string.sub(s, next_special + 1, next_special + 1)
		if esc == '"' or esc == "\\" or esc == "/" then
			table.insert(parts, esc)
			i = next_special + 2
		elseif esc == "b" then
			table.insert(parts, "\b")
			i = next_special + 2
		elseif esc == "f" then
			table.insert(parts, "\f")
			i = next_special + 2
		elseif esc == "n" then
			table.insert(parts, "\n")
			i = next_special + 2
		elseif esc == "r" then
			table.insert(parts, "\r")
			i = next_special + 2
		elseif esc == "t" then
			table.insert(parts, "\t")
			i = next_special + 2
		elseif esc == "u" then
			local hex = string.sub(s, next_special + 2, next_special + 5)
			if #hex ~= 4 or string.match(hex, "^%x%x%x%x$") == nil then
				error("invalid unicode escape")
			end
			local cp = tonumber(hex, 16)
			if cp == nil then
				error("invalid unicode escape")
			end
			if cp >= 0xD800 and cp <= 0xDBFF then
				if string.sub(s, next_special + 6, next_special + 7) == "\\u" then
					local low_hex = string.sub(s, next_special + 8, next_special + 11)
					if #low_hex ~= 4 or string.match(low_hex, "^%x%x%x%x$") == nil then
						error("invalid unicode escape")
					end
					local low = tonumber(low_hex, 16)
					if low ~= nil and low >= 0xDC00 and low <= 0xDFFF then
						local combined = 0x10000 + (cp - 0xD800) * 1024 + (low - 0xDC00)
						table.insert(parts, encode_utf8(combined))
						i = next_special + 12
					else
						table.insert(parts, "\xEF\xBF\xBD")
						i = next_special + 6
					end
				else
					table.insert(parts, "\xEF\xBF\xBD")
					i = next_special + 6
				end
			elseif cp >= 0xDC00 and cp <= 0xDFFF then
				table.insert(parts, "\xEF\xBF\xBD")
				i = next_special + 6
			else
				table.insert(parts, encode_utf8(cp))
				i = next_special + 6
			end
		else
			error("invalid JSON escape \\" .. esc)
		end
		next_special = string.find(s, '[\\"]', i)
	end
	error("unterminated JSON string")
end

local function parse_json_array(s: string, i: number): ({ any }, number)
	i = skip_ws(s, i + 1)
	local out: { any } = {}
	if string.byte(s, i) == 93 then -- ']'
		return out, i + 1
	end
	local count = 0
	while true do
		local val: any
		val, i = parse_json_value(s, i)
		count += 1
		out[count] = val
		i = skip_ws(s, i)
		local b = string.byte(s, i)
		if b == 93 then -- ']'
			return out, i + 1
		elseif b == 44 then -- ','
			i = skip_ws(s, i + 1)
		else
			error("expected ',' or ']' in JSON array")
		end
	end
end

local function parse_json_object(s: string, i: number): ({ [string]: any }, number)
	i = skip_ws(s, i + 1)
	local out: { [string]: any } = {}
	if string.byte(s, i) == 125 then -- '}'
		return out, i + 1
	end
	while true do
		if string.byte(s, i) ~= 34 then -- '"'
			error("expected string key in JSON object")
		end
		local key: string
		key, i = parse_json_string(s, i)
		i = skip_ws(s, i)
		if string.byte(s, i) ~= 58 then -- ':'
			error("expected ':' in JSON object")
		end
		i = skip_ws(s, i + 1)
		local val: any
		val, i = parse_json_value(s, i)
		out[key] = val
		i = skip_ws(s, i)
		local b = string.byte(s, i)
		if b == 125 then -- '}'
			return out, i + 1
		elseif b == 44 then -- ','
			i = skip_ws(s, i + 1)
		else
			error("expected ',' or '}' in JSON object")
		end
	end
end

parse_json_value = function(s: string, i: number): (any, number)
	i = skip_ws(s, i)
	local b = string.byte(s, i)
	if b == 34 then -- '"'
		return parse_json_string(s, i)
	elseif b == 91 then -- '['
		return parse_json_array(s, i)
	elseif b == 123 then -- '{'
		return parse_json_object(s, i)
	elseif b == 116 and string.sub(s, i, i + 3) == "true" then
		return true, i + 4
	elseif b == 102 and string.sub(s, i, i + 4) == "false" then
		return false, i + 5
	elseif b == 110 and string.sub(s, i, i + 3) == "null" then
		return nil, i + 4
	else
		local num_str = string.match(s, "^%-?%d+%.?%d*[eE]?[%+%-]?%d*", i)
		if num_str == nil or num_str == "" then
			error("unexpected JSON token")
		end
		local num = tonumber(num_str)
		if num == nil then
			error("invalid JSON number")
		end
		return num, i + #num_str
	end
end

local function json_decode(raw: string?): any
	if type(raw) ~= "string" or raw == "" then
		return nil
	end
	local ok, val: any = pcall(function(): any
		local parsed, next_i = parse_json_value(raw, 1)
		local trailing = skip_ws(raw, next_i)
		if trailing <= #raw then
			error("trailing JSON characters")
		end
		return parsed
	end)
	if not ok then
		return nil
	end
	return val
end

local function json_escape_string(s: string): string
	local escaped = string.gsub(s, '[\\"\b\f\n\r\t%z\1-\31]', function(c: string): string
		if c == "\\" then
			return "\\\\"
		elseif c == '"' then
			return '\\"'
		elseif c == "\b" then
			return "\\b"
		elseif c == "\f" then
			return "\\f"
		elseif c == "\n" then
			return "\\n"
		elseif c == "\r" then
			return "\\r"
		elseif c == "\t" then
			return "\\t"
		end
		return string.format("\\u%04x", string.byte(c) or 0)
	end)
	return '"' .. escaped .. '"'
end

local function json_encode_string_array(items: { string }): string
	local parts: { string } = {}
	for i, v in ipairs(items) do
		parts[i] = json_escape_string(v)
	end
	return "[" .. table.concat(parts, ",") .. "]"
end

--------------------------------------------------------------------------------
-- Helpers
--------------------------------------------------------------------------------

local function trim(s: string): string
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function strip_trailing_slash(path: string): string
	local res = path
	while #res > 1 and string.sub(res, -1) == "/" do
		res = string.sub(res, 1, #res - 1)
	end
	return res
end

local function pop_utf8_char(s: string): string
	local len = #s
	if len == 0 then
		return ""
	end
	local i = len
	while i > 1 do
		local b = string.byte(s, i)
		if b ~= nil and b >= 0x80 and b <= 0xBF then
			i -= 1
		else
			break
		end
	end
	return string.sub(s, 1, i - 1)
end

local function is_printable_text(text: string): boolean
	if #text == 0 then
		return false
	end
	local b = string.byte(text, 1)
	if b == nil or b < 0x20 or b == 0x7F then
		return false
	end
	return true
end

local function normalize_config(raw: any, base: EmojiConfig?): EmojiConfig
	local cfg: any = if type(raw) == "table" then raw else {}
	local b: EmojiConfig = base or {
		emojis_path = "",
		columns = 8,
		max_recents = 32,
	}
	local emojis_path = if type(cfg.emojis_path) == "string" then trim(cfg.emojis_path) else b.emojis_path
	local columns = if type(cfg.columns) == "number"
		then math.clamp(math.floor(cfg.columns + 0.5), 4, 12)
		else b.columns
	local max_recents = if type(cfg.max_recents) == "number"
		then math.clamp(math.floor(cfg.max_recents + 0.5), 8, 64)
		else b.max_recents
	return {
		emojis_path = emojis_path,
		columns = columns,
		max_recents = max_recents,
	}
end

local function normalize_keywords(raw: any): (string, string)
	if type(raw) == "string" then
		local cleaned = trim(raw)
		if cleaned == "" then
			return "", ""
		end
		local parts: { string } = {}
		for w in string.gmatch(cleaned, "%S+") do
			table.insert(parts, w)
		end
		return cleaned, table.concat(parts, " · ")
	elseif type(raw) == "table" then
		local parts: { string } = {}
		for _, kw in ipairs(raw) do
			if type(kw) == "string" and kw ~= "" then
				table.insert(parts, kw)
			end
		end
		return table.concat(parts, " "), table.concat(parts, " · ")
	end
	return "", ""
end

local function derive_name(name_raw: any, keywords: string): string
	if type(name_raw) == "string" and trim(name_raw) ~= "" then
		return trim(name_raw)
	end
	if keywords == "" then
		return "Emoji"
	end
	local words: { string } = {}
	for w in string.gmatch(keywords, "%S+") do
		table.insert(words, (string.gsub(w, "_", " ")))
		if #words >= 3 then
			break
		end
	end
	return table.concat(words, " ")
end

local function parse_emoji_items(decoded: any): ({ EmojiEntry }, { [string]: EmojiEntry })
	local out: { EmojiEntry } = {}
	local by_glyph: { [string]: EmojiEntry } = {}
	if type(decoded) ~= "table" then
		return out, by_glyph
	end

	local list: any = decoded
	if type(decoded.emojis) == "table" then
		list = decoded.emojis
	end

	local count = 0
	for _, item_any in ipairs(list) do
		local item: any = item_any
		if type(item) == "table" then
			local glyph_raw = item.glyph or item.e or item.emoji or item.char
			if type(glyph_raw) == "string" and glyph_raw ~= "" and by_glyph[glyph_raw] == nil then
				local keywords, keywords_display = normalize_keywords(item.keywords or item.k)
				local name = derive_name(item.name or item.label, keywords)
				local cat_raw = item.category or item.group
				local category = if type(cat_raw) == "string" and trim(cat_raw) ~= ""
					then trim(cat_raw)
					else "Objects"
				local entry: EmojiEntry = {
					glyph = glyph_raw,
					name = name,
					keywords = keywords,
					keywords_display = keywords_display,
					search_blob = string.lower(name .. " " .. keywords .. " " .. category .. " " .. glyph_raw),
					category = category,
				}
				count += 1
				out[count] = entry
				by_glyph[glyph_raw] = entry
			end
		end
	end

	return out, by_glyph
end

local function build_fallback_catalog(): ({ EmojiEntry }, { [string]: EmojiEntry })
	local out: { EmojiEntry } = {}
	local by_glyph: { [string]: EmojiEntry } = {}
	for i, item in ipairs(BUILTIN_FALLBACK) do
		local keywords = table.concat(item.keywords, " ")
		local keywords_display = table.concat(item.keywords, " · ")
		local entry: EmojiEntry = {
			glyph = item.glyph,
			name = item.name,
			keywords = keywords,
			keywords_display = keywords_display,
			search_blob = string.lower(item.name .. " " .. keywords .. " " .. item.category .. " " .. item.glyph),
			category = item.category,
		}
		out[i] = entry
		by_glyph[item.glyph] = entry
	end
	return out, by_glyph
end

--------------------------------------------------------------------------------
-- Dataset Resolution & Atomic Recents Persistence
--------------------------------------------------------------------------------

local function normalize_path(path: string): string
	if path == "" then
		return ""
	end
	local is_abs = string.byte(path, 1) == 47 -- '/'
	local stack: { string } = {}
	local depth = 0
	for seg in string.gmatch(path, "[^/]+") do
		if seg == "." then
			-- skip current-dir segment
		elseif seg == ".." then
			if depth > 0 and stack[depth] ~= ".." then
				stack[depth] = nil
				depth -= 1
			elseif not is_abs then
				depth += 1
				stack[depth] = ".."
			end
		else
			depth += 1
			stack[depth] = seg
		end
	end
	local joined = table.concat(stack, "/")
	if is_abs then
		return "/" .. joined
	end
	return if joined ~= "" then joined else "."
end

local function candidate_dataset_paths(state: EmojiState, explicit_override: string): { string }
	local candidates: { string } = {}
	local seen: { [string]: boolean } = {}
	local function add(p: string)
		local norm = normalize_path(p)
		if norm ~= "" and not seen[norm] then
			seen[norm] = true
			table.insert(candidates, norm)
		end
	end

	-- 1. Explicit override / config.emojis_path
	if explicit_override ~= "" then
		add(explicit_override)
	end
	if state.config.emojis_path ~= "" then
		add(state.config.emojis_path)
	end

	-- 2. Installed sibling (<prefix>/share/kylver/emojis/emojis.json) and dev workspace
	--    checkout (<repo>/data/emojis/emojis.json) relative to <ctx.dir>.
	if state.ext_dir ~= "" then
		local base_dir = strip_trailing_slash(state.ext_dir)
		add(base_dir .. "/../../emojis/emojis.json")
		add(base_dir .. "/../../data/emojis/emojis.json")
	end

	-- 3. User-local XDG data directory (<xdg.data_home>/kylver/emojis/emojis.json)
	local ok_xdg, xdg_paths: any = pcall(shell.fs.xdg_paths)
	if ok_xdg and type(xdg_paths) == "table" then
		local data_home = ""
		if type(xdg_paths.data_home) == "string" and xdg_paths.data_home ~= "" then
			data_home = strip_trailing_slash(xdg_paths.data_home)
		elseif type(xdg_paths.home) == "string" and xdg_paths.home ~= "" then
			data_home = strip_trailing_slash(xdg_paths.home) .. "/.local/share"
		end
		if data_home ~= "" then
			add(data_home .. "/kylver/emojis/emojis.json")
		end
	end

	-- 4. Installed system distro data paths
	for _, sys_path in ipairs(SYSTEM_DATA_PATHS) do
		add(sys_path)
	end

	return candidates
end

local function fs_exists_safe(path: string): boolean
	local ok, exists: any = pcall(shell.fs.exists, path)
	return ok and exists == true
end

local function try_parse_compact_catalog(raw: string): ({ EmojiEntry }?, { [string]: EmojiEntry }?)
	local byte = string.byte
	local sub = string.sub
	local find = string.find
	local gsub = string.gsub
	local lower = string.lower

	if byte(raw, 1) ~= 91 or find(raw, "\\", 1, true) ~= nil then
		return nil, nil
	end

	local out: { EmojiEntry } = {}
	local by_glyph: { [string]: EmojiEntry } = {}
	local count = 0
	local pos = 2
	local n = #raw

	while pos <= n do
		if sub(raw, pos, pos + 9) ~= '{"glyph":"' then
			return nil, nil
		end
		local g_start = pos + 10
		local g_end = find(raw, '","name":"', g_start, true)
		if g_end == nil then
			return nil, nil
		end
		local glyph = sub(raw, g_start, g_end - 1)
		if find(glyph, '"', 1, true) ~= nil then
			return nil, nil
		end

		local n_start = g_end + 10
		local n_end = find(raw, '","keywords":[', n_start, true)
		if n_end == nil then
			return nil, nil
		end
		local name = sub(raw, n_start, n_end - 1)
		if find(name, '"', 1, true) ~= nil then
			return nil, nil
		end

		local k_start = n_end + 14
		local k_end = find(raw, '],"category":"', k_start, true)
		if k_end == nil then
			return nil, nil
		end
		local kws_raw = sub(raw, k_start, k_end - 1)
		local kw_display = ""
		if kws_raw ~= "" then
			if #kws_raw < 2 or byte(kws_raw, 1) ~= 34 or byte(kws_raw, #kws_raw) ~= 34 then
				return nil, nil
			end
			kw_display = gsub(sub(kws_raw, 2, -2), '","', " · ")
			if find(kw_display, '"', 1, true) ~= nil then
				return nil, nil
			end
		end

		local c_start = k_end + 14
		local c_end = find(raw, '"}', c_start, true)
		if c_end == nil then
			return nil, nil
		end
		local cat = sub(raw, c_start, c_end - 1)
		if find(cat, '"', 1, true) ~= nil then
			return nil, nil
		end

		if glyph ~= "" and by_glyph[glyph] == nil then
			local entry: EmojiEntry = {
				glyph = glyph,
				name = name,
				keywords = kw_display,
				keywords_display = kw_display,
				search_blob = lower(name .. " " .. kw_display .. " " .. cat .. " " .. glyph),
				category = cat,
			}
			count += 1
			out[count] = entry
			by_glyph[glyph] = entry
		end

		local sep = byte(raw, c_end + 2)
		if sep == 44 then -- ','
			pos = c_end + 3
		elseif sep == 93 then -- ']'
			if skip_ws(raw, c_end + 3) <= n then
				return nil, nil
			end
			return out, by_glyph
		else
			return nil, nil
		end
	end

	return nil, nil
end

local function load_catalog(state: EmojiState, explicit_path: string, inline_emojis: any)
	if type(inline_emojis) == "table" then
		local items, by_glyph = parse_emoji_items(inline_emojis)
		if #items > 0 then
			state.emojis = items
			state.by_glyph = by_glyph
			state.loaded_path = "<inline>"
			return
		end
	end

	local candidates = candidate_dataset_paths(state, explicit_path)
	for _, path in ipairs(candidates) do
		if fs_exists_safe(path) then
			if state.loaded_path == path and #state.emojis > 0 then
				return
			end
			local ok_rd, raw: any = pcall(shell.fs.read, path)
			if ok_rd and type(raw) == "string" and raw ~= "" then
				local fast_items, fast_by_glyph = try_parse_compact_catalog(raw)
				if fast_items ~= nil and fast_by_glyph ~= nil and #fast_items > 0 then
					state.emojis = fast_items
					state.by_glyph = fast_by_glyph
					state.loaded_path = path
					return
				end
				local decoded = json_decode(raw)
				local items, by_glyph = parse_emoji_items(decoded)
				if #items > 0 then
					state.emojis = items
					state.by_glyph = by_glyph
					state.loaded_path = path
					return
				end
			end
		end
	end

	-- 5. Built-in minimal fallback table (never crashes offline)
	if state.loaded_path == "<fallback>" and #state.emojis > 0 then
		return
	end
	local fallback_items, fallback_by_glyph = build_fallback_catalog()
	state.emojis = fallback_items
	state.by_glyph = fallback_by_glyph
	state.loaded_path = "<fallback>"
end

local function resolve_recents_path(explicit_path: string): string
	if explicit_path ~= "" then
		return normalize_path(explicit_path)
	end
	local ok, paths: any = pcall(shell.fs.xdg_paths)
	if ok and type(paths) == "table" then
		local state_home = ""
		if type(paths.state_home) == "string" and paths.state_home ~= "" then
			state_home = strip_trailing_slash(paths.state_home)
		elseif type(paths.home) == "string" and paths.home ~= "" then
			state_home = strip_trailing_slash(paths.home) .. "/.local/state"
		end
		if state_home ~= "" then
			return normalize_path(state_home .. "/kylver/emojis/recents.json")
		end
	end
	return ""
end

local function load_recents(explicit_path: string, max_recents: number): ({ string }, string)
	local recents_path = resolve_recents_path(explicit_path)
	if recents_path == "" then
		return {}, ""
	end

	local ok_rd, content: any = pcall(shell.fs.read, recents_path)
	local recents: { string } = {}
	if ok_rd and type(content) == "string" and content ~= "" then
		local decoded = json_decode(content)
		if type(decoded) == "table" then
			local seen: { [string]: boolean } = {}
			for _, item_any in ipairs(decoded) do
				local item: any = item_any
				local g: string? = nil
				if type(item) == "string" and item ~= "" then
					g = item
				elseif type(item) == "table" then
					local candidate = item.glyph or item.e or item.emoji
					if type(candidate) == "string" and candidate ~= "" then
						g = candidate
					end
				end
				if g ~= nil and not seen[g] then
					seen[g] = true
					table.insert(recents, g)
					if #recents >= max_recents then
						break
					end
				end
			end
		end
	end
	return recents, recents_path
end

local function save_recents(state: EmojiState)
	local recents_path = resolve_recents_path(state.active_recents_path)
	if recents_path == "" then
		return
	end
	local encoded = json_encode_string_array(state.recents)
	pcall(shell.fs.write_atomic, recents_path, encoded)
end

local function record_recent(state: EmojiState, glyph: string)
	local next_recents: { string } = { glyph }
	local limit = state.config.max_recents
	for _, existing in ipairs(state.recents) do
		if existing ~= glyph then
			table.insert(next_recents, existing)
			if #next_recents >= limit then
				break
			end
		end
	end
	state.recents = next_recents
	save_recents(state)
end

--------------------------------------------------------------------------------
-- Filtering, Categories, and Grid Navigation
--------------------------------------------------------------------------------

local function rebuild_categories(state: EmojiState)
	local cats: { string } = { "Recent", "All" }
	local seen: { [string]: boolean } = { Recent = true, All = true }
	local present: { [string]: boolean } = {}
	for _, entry in ipairs(state.emojis) do
		if entry.category ~= "" then
			present[entry.category] = true
		end
	end

	-- Preserve canonical 8-category ordering first
	for _, canon in ipairs(CANONICAL_CATEGORIES) do
		if present[canon] and not seen[canon] then
			seen[canon] = true
			table.insert(cats, canon)
		end
	end
	-- Append any extra custom categories in dataset order
	for _, entry in ipairs(state.emojis) do
		if entry.category ~= "" and not seen[entry.category] then
			seen[entry.category] = true
			table.insert(cats, entry.category)
		end
	end
	state.categories = cats

	local still_valid = false
	for _, c in ipairs(cats) do
		if c == state.active_category then
			still_valid = true
			break
		end
	end
	if not still_valid then
		state.active_category = "All"
	end
end

local function matches_query(entry: EmojiEntry, tokens: { string }): boolean
	for _, tok in ipairs(tokens) do
		if string.find(entry.search_blob, tok, 1, true) == nil then
			return false
		end
	end
	return true
end

local function rebuild_filtered(state: EmojiState)
	local q = string.lower(trim(state.query))
	local tokens: { string } = {}
	if q ~= "" then
		for tok in string.gmatch(q, "%S+") do
			table.insert(tokens, tok)
		end
	end

	local out: { EmojiEntry } = {}
	local out_count = 0
	if #tokens > 0 then
		-- Typing filters immediately across all categories, ranking exact/prefix CLDR names first.
		local exact: { EmojiEntry } = {}
		local prefix: { EmojiEntry } = {}
		local other: { EmojiEntry } = {}
		local q_len = #q
		local find = string.find
		local lower = string.lower
		local sub = string.sub
		for _, entry in ipairs(state.emojis) do
			if matches_query(entry, tokens) then
				local name_lower = lower(entry.name)
				if name_lower == q then
					table.insert(exact, entry)
				elseif sub(name_lower, 1, q_len) == q then
					table.insert(prefix, entry)
				elseif find(name_lower, q, 1, true) ~= nil then
					table.insert(prefix, entry)
				else
					table.insert(other, entry)
				end
			end
		end
		for _, entry in ipairs(exact) do
			out_count += 1
			out[out_count] = entry
		end
		for _, entry in ipairs(prefix) do
			out_count += 1
			out[out_count] = entry
		end
		for _, entry in ipairs(other) do
			out_count += 1
			out[out_count] = entry
		end
	elseif state.active_category == "Recent" then
		for _, glyph in ipairs(state.recents) do
			local entry = state.by_glyph[glyph]
			if entry == nil then
				entry = {
					glyph = glyph,
					name = glyph,
					keywords = "",
					keywords_display = "",
					search_blob = string.lower(glyph),
					category = "Recent",
				}
			end
			out_count += 1
			out[out_count] = entry
		end
	else
		local show_all = state.active_category == "All"
		for _, entry in ipairs(state.emojis) do
			if show_all or entry.category == state.active_category then
				out_count += 1
				out[out_count] = entry
			end
		end
	end

	state.filtered = out
	if out_count == 0 then
		state.selected = 0
	elseif state.selected < 1 then
		state.selected = 1
	elseif state.selected > out_count then
		state.selected = out_count
	end
end

local function select_and_copy(state: EmojiState, index: number)
	if index < 1 or index > #state.filtered then
		return
	end
	local item = state.filtered[index]
	if item == nil then
		return
	end

	pcall(shell.clipboard.copy, item.glyph)
	record_recent(state, item.glyph)
	rebuild_categories(state)

	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, "apply")
end

local function cycle_category(state: EmojiState, delta: number)
	local count = #state.categories
	if count <= 1 then
		return
	end
	local cur_idx = table.find(state.categories, state.active_category) or 1
	local next_idx = ((cur_idx - 1 + delta) % count) + 1
	state.active_category = state.categories[next_idx]
	state.query = ""
	state.selected = 1
	rebuild_filtered(state)
end

local function move_grid(state: EmojiState, dir: string)
	local count = #state.filtered
	if count == 0 then
		state.selected = 0
		return
	end
	local cols = state.config.columns
	local sel = math.clamp(state.selected, 1, count)
	local row = math.floor((sel - 1) / cols)
	local last_row = math.floor((count - 1) / cols)

	if dir == "left" then
		state.selected = math.max(1, sel - 1)
	elseif dir == "right" then
		state.selected = math.min(count, sel + 1)
	elseif dir == "up" then
		if row > 0 then
			state.selected = sel - cols
		else
			state.selected = sel
		end
	elseif dir == "down" then
		if row < last_row then
			state.selected = math.min(count, sel + cols)
		else
			state.selected = sel
		end
	elseif dir == "page_up" then
		state.selected = math.max(1, sel - cols * state.page_rows)
	elseif dir == "page_down" then
		state.selected = math.min(count, sel + cols * state.page_rows)
	elseif dir == "home" then
		state.selected = 1
	elseif dir == "end" then
		state.selected = count
	end
end

--------------------------------------------------------------------------------
-- Extension Lifecycle Hooks
--------------------------------------------------------------------------------

function M.init(ctx: any): EmojiState
	pcall(shell.ipc.register, "emojis", nil)
	local ctx_tbl: any = if type(ctx) == "table" then ctx else {}
	local ext_dir = if type(ctx_tbl.dir) == "string" then ctx_tbl.dir else ""
	local cfg = normalize_config(ctx_tbl.config, nil)
	return {
		ext_dir = ext_dir,
		config = cfg,
		emojis = {},
		by_glyph = {},
		filtered = {},
		categories = { "Recent", "All" },
		active_category = "All",
		recents = {},
		query = "",
		selected = 0,
		page_rows = 1,
		loaded_path = "",
		active_recents_path = "",
		opened = false,
	}
end

function M.on_config_changed(state: EmojiState, new_config: any)
	local prev_path = state.config.emojis_path
	state.config = normalize_config(new_config, state.config)
	local path_changed = state.config.emojis_path ~= prev_path
	if path_changed then
		state.loaded_path = ""
	end
	local recents_trimmed = false
	if #state.recents > state.config.max_recents then
		local trimmed: { string } = {}
		for i = 1, state.config.max_recents do
			trimmed[i] = state.recents[i]
		end
		state.recents = trimmed
		recents_trimmed = true
	end
	if state.opened then
		if path_changed then
			load_catalog(state, "", nil)
			rebuild_categories(state)
			rebuild_filtered(state)
		elseif recents_trimmed then
			rebuild_filtered(state)
		end
	end
end

function M.on_open(state: EmojiState, args: any, modal_ctx: any): any
	local tbl: any = if type(args) == "table" then args else {}
	local explicit_path = if type(tbl.emojis_path) == "string" then trim(tbl.emojis_path) else ""
	local recents_override = if type(tbl.recents_path) == "string" then trim(tbl.recents_path) else ""

	state.active_recents_path = recents_override
	state.query = if type(tbl.query) == "string" then tbl.query else ""
	state.active_category = if type(tbl.category) == "string" and trim(tbl.category) ~= ""
		then trim(tbl.category)
		else "All"
	state.selected = 1
	state.page_rows = View.layout(state.config, modal_ctx).rows
	state.opened = true

	load_catalog(state, explicit_path, tbl.emojis)
	local recents, _resolved_recents = load_recents(recents_override, state.config.max_recents)
	state.recents = recents
	rebuild_categories(state)
	rebuild_filtered(state)

	return { cancel = false }
end

function M.on_close(state: EmojiState, _reason: string)
	state.opened = false
end

function M.on_key(state: EmojiState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end
	local key = if type(ev.key) == "string" then ev.key else ""
	local text = if type(ev.text) == "string" then ev.text else nil
	local shift = ev.shift == true
	local ctrl = ev.ctrl == true
	local alt = ev.alt == true
	local super_mod = (ev.super == true) or (ev.meta == true)

	if key == "Escape" or key == "Esc" then
		if state.query ~= "" then
			state.query = ""
			state.selected = 1
			rebuild_filtered(state)
			return true
		end
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
		return true
	end

	-- 2D grid navigation: Arrow keys + Ctrl+H/J/K/L
	local key_lower = string.lower(key)
	if key == "Left" or key == "ArrowLeft" or (ctrl and not alt and not super_mod and key_lower == "h") then
		move_grid(state, "left")
		return true
	elseif key == "Right" or key == "ArrowRight" or (ctrl and not alt and not super_mod and key_lower == "l") then
		move_grid(state, "right")
		return true
	elseif key == "Up" or key == "ArrowUp" or (ctrl and not alt and not super_mod and key_lower == "k") then
		move_grid(state, "up")
		return true
	elseif key == "Down" or key == "ArrowDown" or (ctrl and not alt and not super_mod and key_lower == "j") then
		move_grid(state, "down")
		return true
	elseif key == "PageUp" then
		move_grid(state, "page_up")
		return true
	elseif key == "PageDown" then
		move_grid(state, "page_down")
		return true
	elseif key == "Home" then
		move_grid(state, "home")
		return true
	elseif key == "End" then
		move_grid(state, "end")
		return true
	elseif key == "ISO_Left_Tab" or key == "BackTab" then
		cycle_category(state, -1)
		return true
	elseif key == "Tab" then
		cycle_category(state, if shift then -1 else 1)
		return true
	elseif key == "Enter" or key == "Return" or key == "KP_Enter" then
		if #state.filtered > 0 then
			select_and_copy(state, state.selected)
		end
		return true
	elseif key == "Backspace" then
		if state.query ~= "" then
			state.query = pop_utf8_char(state.query)
			state.selected = 1
			rebuild_filtered(state)
		end
		return true
	elseif ctrl and not alt and not super_mod and key_lower == "u" then
		if state.query ~= "" then
			state.query = ""
			state.selected = 1
			rebuild_filtered(state)
		end
		return true
	end

	if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
		state.query = state.query .. text
		state.selected = 1
		rebuild_filtered(state)
		return true
	end

	return false
end

function M.on_action(state: EmojiState, action_id: string, payload: any)
	if action_id == "select_emoji" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.floor(payload.index)
			if idx >= 1 and idx <= #state.filtered then
				state.selected = idx
				select_and_copy(state, idx)
			end
		end
	elseif action_id == "cycle_category" and type(payload) == "table" then
		if payload.direction == "left" or payload.direction == "up" then
			cycle_category(state, -1)
		elseif payload.direction == "right" or payload.direction == "down" then
			cycle_category(state, 1)
		end
	elseif action_id == "select_category" then
		if type(payload) == "table" and type(payload.category) == "string" then
			state.active_category = payload.category
			state.query = ""
			state.selected = 1
			rebuild_filtered(state)
		end
	elseif action_id == "clear_query" then
		state.query = ""
		state.selected = 1
		rebuild_filtered(state)
	elseif action_id == "close" then
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
	elseif action_id == "toggle_modal" then
		pcall(shell.ui.toggle_modal, MODAL_ID, nil, nil)
	elseif action_id == "grid_wheel" then
		if #state.filtered > 0 and type(payload) == "table" then
			local delta = 0
			if type(payload.step_y) == "number" and payload.step_y ~= 0 then
				delta = payload.step_y
			elseif type(payload.steps_y) == "number" and payload.steps_y ~= 0 then
				delta = payload.steps_y
			elseif type(payload.steps) == "number" and payload.steps ~= 0 then
				delta = payload.steps
			elseif payload.direction == "down" then
				delta = -1
			elseif payload.direction == "up" then
				delta = 1
			end
			-- Kylver wheel convention: positive step_y / "up" scrolls up; negative / "down" scrolls down
			if delta < 0 then
				move_grid(state, "down")
			elseif delta > 0 then
				move_grid(state, "up")
			end
		end
	end
end

function M.render_bar(state: EmojiState, monitor_ctx: any): ViewNode
	return View.render_bar(state, monitor_ctx)
end

function M.render_modal(state: EmojiState, modal_ctx: any): ViewNode
	local layout = View.layout(state.config, modal_ctx)
	-- Page keys follow the latest rendered viewport after a resize or column change.
	state.page_rows = layout.rows
	return View.render_modal(state, modal_ctx, layout)
end

function M.on_ipc(state: EmojiState, action: string, args: any): any
	if action == "ping" then
		return "ok"
	elseif action == "state" then
		local cur: EmojiEntry? = if state.selected >= 1 and state.selected <= #state.filtered
			then state.filtered[state.selected]
			else nil
		return {
			opened = state.opened,
			count = #state.emojis,
			filtered = #state.filtered,
			query = state.query,
			category = state.active_category,
			categories = state.categories,
			selected = state.selected,
			selected_glyph = if cur ~= nil then cur.glyph else nil,
			selected_name = if cur ~= nil then cur.name else nil,
			loaded_path = state.loaded_path,
			columns = state.config.columns,
			max_recents = state.config.max_recents,
			recents = state.recents,
		}
	elseif action == "open" then
		local open_args = if type(args) == "table" and type(args[1]) == "table" then args[1] else nil
		pcall(shell.ui.open_modal, MODAL_ID, open_args, nil)
		return "ok"
	end
	return "error: unknown action '" .. action .. "'"
end

return M
