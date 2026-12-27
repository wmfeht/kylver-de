--!strict
-- SPDX-License-Identifier: MIT

local Confirm = require("./confirm")

type ConfirmState = Confirm.ConfirmState

local MODAL_ID = "kylver.menu-dialog"
local PAGE_STEP = 12
-- Ordinary lists use Rune scrolling. Keep larger trees well below the 16,384-node
-- sandbox limit even when each result includes a heading, badge and description.
local NATIVE_SCROLL_ROWS = 256
local CONFIRM_TICK_TOPIC = "menu_dialog.confirm_tick"

export type SelectOption = {
	index: number,
	icon: string,
	label: string,
	subtext: string,
	value: string,
	search_text: string,
}

export type KeybindingRow = {
	index: number,
	id: string,
	icon: string,
	keys: string,
	label: string,
	description: string,
	category: string,
	layout: string,
	overridden: boolean,
	search_text: string,
}

export type PowerOption = {
	id: string,
	icon: string,
	label: string,
	subtext: string,
	available: boolean,
	destructive: boolean,
}

export type DialogState = {
	opened: boolean,
	mode: string, -- "select" | "input" | "keybindings" | "power" | "confirm"
	prompt: string,
	placeholder: string,
	password: boolean,
	width: number,
	max_height: number,
	open_generation: number,
	first_row: number,
	page_size: number,

	-- Select mode state
	options: { SelectOption },
	filtered_options: { SelectOption },
	selected_index: number,
	multiple: boolean,
	checked: { [string]: boolean },
	saved_checked: { [string]: boolean },
	on_change_cmd: { string },

	-- Input & search text
	query: string,
	input_text: string,

	-- Keybindings mode state
	keybindings: { KeybindingRow },
	filtered_keybindings: { KeybindingRow },

	-- Power mode state
	power_items: { PowerOption },
	power_countdown_secs: number,

	-- Confirm mode state (delegated to confirm.luau)
	confirm: ConfirmState,
	confirm_timer_active_gen: number,

	-- Calling script handoff files
	selection_file: string,
	done_file: string,
	request_settled: boolean,
}

local M = {}

local CATEGORY_ORDER: { [string]: number } = {
	["Shell & Apps"] = 1,
	["Windows & Layout"] = 2,
	["Workspaces & Session"] = 3,
	["Hardware & Media"] = 4,
	["System & Overlays"] = 5,
	["Custom Workflows"] = 6,
}

local CATEGORY_ALIASES: { [string]: string } = {
	["shell & apps"] = "Shell & Apps",
	["shell-apps"] = "Shell & Apps",
	["shell_apps"] = "Shell & Apps",
	["apps & menus"] = "Shell & Apps",
	["capture"] = "Shell & Apps",
	["windows & layout"] = "Windows & Layout",
	["windows-layout"] = "Windows & Layout",
	["windows_layout"] = "Windows & Layout",
	["windows"] = "Windows & Layout",
	["workspaces & session"] = "Workspaces & Session",
	["workspaces-session"] = "Workspaces & Session",
	["workspaces_session"] = "Workspaces & Session",
	["workspaces"] = "Workspaces & Session",
	["hardware & media"] = "Hardware & Media",
	["hardware-media"] = "Hardware & Media",
	["hardware_media"] = "Hardware & Media",
	["media"] = "Hardware & Media",
	["system & overlays"] = "System & Overlays",
	["system-overlays"] = "System & Overlays",
	["system_overlays"] = "System & Overlays",
	["system"] = "System & Overlays",
}

-- Pure-Luau RFC 8259 JSON Codec (strict 4-hex \uXXXX + U+FFFD lone surrogates)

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
	i += 1
	local parts: { string } = {}
	local n = #s
	while i <= n do
		local next_special = string.find(s, '[\\"]', i)
		if next_special == nil then
			error("unterminated string")
		end
		if next_special > i then
			table.insert(parts, string.sub(s, i, next_special - 1))
		end
		if string.sub(s, next_special, next_special) == '"' then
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
						table.insert(parts, encode_utf8(0x10000 + (cp - 0xD800) * 1024 + (low - 0xDC00)))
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
			error("invalid escape")
		end
	end
	error("unterminated string")
end

local function parse_json_array(s: string, i: number): ({ any }, number)
	i = skip_ws(s, i + 1)
	local out: { any } = {}
	if string.sub(s, i, i) == "]" then
		return out, i + 1
	end
	while true do
		local val
		val, i = parse_json_value(s, i)
		table.insert(out, val)
		i = skip_ws(s, i)
		local ch = string.sub(s, i, i)
		if ch == "]" then
			return out, i + 1
		elseif ch == "," then
			i = skip_ws(s, i + 1)
		else
			error("expected ',' or ']'")
		end
	end
end

local function parse_json_object(s: string, i: number): ({ [string]: any }, number)
	i = skip_ws(s, i + 1)
	local out: { [string]: any } = {}
	if string.sub(s, i, i) == "}" then
		return out, i + 1
	end
	while true do
		if string.sub(s, i, i) ~= '"' then
			error("expected key")
		end
		local key
		key, i = parse_json_string(s, i)
		i = skip_ws(s, i)
		if string.sub(s, i, i) ~= ":" then
			error("expected ':'")
		end
		i = skip_ws(s, i + 1)
		local val
		val, i = parse_json_value(s, i)
		out[key] = val
		i = skip_ws(s, i)
		local ch = string.sub(s, i, i)
		if ch == "}" then
			return out, i + 1
		elseif ch == "," then
			i = skip_ws(s, i + 1)
		else
			error("expected ',' or '}'")
		end
	end
end

parse_json_value = function(s: string, i: number): (any, number)
	i = skip_ws(s, i)
	local ch = string.sub(s, i, i)
	if ch == '"' then
		return parse_json_string(s, i)
	elseif ch == "[" then
		return parse_json_array(s, i)
	elseif ch == "{" then
		return parse_json_object(s, i)
	elseif string.sub(s, i, i + 3) == "true" then
		return true, i + 4
	elseif string.sub(s, i, i + 4) == "false" then
		return false, i + 5
	elseif string.sub(s, i, i + 3) == "null" then
		return nil, i + 4
	else
		local num_str = string.match(s, "^%-?%d+%.?%d*[eE]?[%+%-]?%d*", i)
		if num_str == nil or num_str == "" then
			error("unexpected token")
		end
		local num = tonumber(num_str)
		if num == nil then
			error("invalid number")
		end
		return num, i + #num_str
	end
end

local function json_decode(raw: string): any
	local ok, val = pcall(function()
		local parsed, next_i = parse_json_value(raw, 1)
		local trailing = skip_ws(raw, next_i)
		if trailing <= #raw then
			error("trailing characters")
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

local function copy_bool_map(src: { [string]: boolean }): { [string]: boolean }
	local out: { [string]: boolean } = {}
	for k, v in pairs(src) do
		if v then
			out[k] = true
		end
	end
	return out
end

local function build_checked_map(options: { SelectOption }, raw_selected: any): { [string]: boolean }
	local out: { [string]: boolean } = {}
	if type(raw_selected) ~= "table" then
		return out
	end
	local by_label: { [string]: string } = {}
	local valid_values: { [string]: boolean } = {}
	for _, opt in ipairs(options) do
		valid_values[opt.value] = true
		if by_label[opt.label] == nil then
			by_label[opt.label] = opt.value
		end
	end
	for _, sel in ipairs(raw_selected) do
		if type(sel) == "string" then
			if valid_values[sel] then
				out[sel] = true
			elseif by_label[sel] ~= nil then
				out[by_label[sel]] = true
			end
		end
	end
	return out
end

-- Helpers

local function trim(s: string): string
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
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

local function utf8_char_count(s: string): number
	local count = 0
	for i = 1, #s do
		local b = string.byte(s, i)
		if b ~= nil and (b < 0x80 or b >= 0xC0) then
			count += 1
		end
	end
	return count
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

local function split_tabs(s: string): { string }
	local parts: { string } = {}
	local start = 1
	local len = #s
	while true do
		local tab_pos = string.find(s, "\t", start, true)
		if tab_pos == nil then
			table.insert(parts, string.sub(s, start, len))
			break
		end
		table.insert(parts, string.sub(s, start, tab_pos - 1))
		start = tab_pos + 1
	end
	return parts
end

-- Returns a match rank (lower is better), or nil if no match.
-- 0 = prefix match, 1 = contiguous substring match, 2 = fuzzy subsequence match.
local function fuzzy_score(haystack_lower: string, needle_lower: string): number?
	if needle_lower == "" then
		return 0
	end
	local pos = string.find(haystack_lower, needle_lower, 1, true)
	if pos ~= nil then
		if pos == 1 then
			return 0
		end
		return 1
	end
	-- Fuzzy subsequence match
	local h_len = #haystack_lower
	local n_len = #needle_lower
	local hi = 1
	for ni = 1, n_len do
		local nb = string.byte(needle_lower, ni)
		local found = false
		while hi <= h_len do
			if string.byte(haystack_lower, hi) == nb then
				found = true
				hi += 1
				break
			end
			hi += 1
		end
		if not found then
			return nil
		end
	end
	return 2
end

-- Countdown Timer & Request Settlement (NEVER hang waiting scripts)

local function cancel_confirm_timer(state: DialogState)
	state.confirm.timer_gen += 1
	if state.confirm.timer_id ~= nil then
		pcall(shell.timer.cancel, state.confirm.timer_id)
		state.confirm.timer_id = nil
	end
end

local function start_confirm_timer(state: DialogState)
	cancel_confirm_timer(state)
	if state.confirm.countdown_remaining <= 0 then
		return
	end
	local ok, tid = pcall(shell.timer.every_ms, 1000, CONFIRM_TICK_TOPIC, nil)
	if ok and type(tid) == "string" and tid ~= "" then
		state.confirm.timer_id = tid
		state.confirm_timer_active_gen = state.confirm.timer_gen
	end
end

local function settle_request(state: DialogState, selection_text: string?)
	if state.request_settled then
		return
	end
	state.request_settled = true

	local sel_path = state.selection_file
	local done_path = state.done_file
	state.selection_file = ""
	state.done_file = ""

	if sel_path ~= "" then
		if selection_text ~= nil and selection_text ~= "" then
			local data = if string.sub(selection_text, -1) == "\n" then selection_text else selection_text .. "\n"
			pcall(shell.fs.write_atomic, sel_path, data)
		else
			pcall(shell.fs.write_atomic, sel_path, "")
		end
	end

	if done_path ~= "" then
		pcall(shell.fs.write_atomic, done_path, "")
	end
end

local function cancel_and_close(state: DialogState, reason: string)
	cancel_confirm_timer(state)
	settle_request(state, nil)
	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, reason)
end

local function execute_confirm(state: DialogState)
	cancel_confirm_timer(state)
	local action = state.confirm.session_action
	if action ~= "" then
		pcall(shell.power.session_action, action, true)
	end
	settle_request(state, if action ~= "" then action else "confirmed")
	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, "apply")
end

-- Option, Keybinding, & Power Menu Builders

local function parse_options(raw_options: { string | JsonObject }?): { SelectOption }
	local out: { SelectOption } = {}
	if type(raw_options) ~= "table" then
		return out
	end
	for i, item in ipairs(raw_options) do
		if type(item) == "string" then
			local parts = split_tabs(item)
			local icon = ""
			local label = ""
			local subtext = ""
			if #parts == 1 then
				label = parts[1]
			elseif #parts == 2 then
				icon = parts[1]
				label = parts[2]
			else
				icon = parts[1]
				label = parts[2]
				local rest: { string } = {}
				for p = 3, #parts do
					table.insert(rest, parts[p])
				end
				subtext = table.concat(rest, "\t")
			end
			local value = if subtext ~= "" then label .. "\t" .. subtext else label
			table.insert(out, {
				index = i,
				icon = icon,
				label = label,
				subtext = subtext,
				value = value,
				search_text = string.lower(label .. " " .. subtext),
			})
		elseif type(item) == "table" then
			local icon = if type(item.icon) == "string" then item.icon else ""
			local label = if type(item.label) == "string"
				then item.label
				elseif type(item.value) == "string" then item.value
				else ""
			local subtext = if type(item.subtext) == "string"
				then item.subtext
				elseif type(item.detail) == "string" then item.detail
				else ""
			local value = if type(item.value) == "string" and item.value ~= ""
				then item.value
				elseif subtext ~= "" then label .. "\t" .. subtext
				else label
			table.insert(out, {
				index = i,
				icon = icon,
				label = label,
				subtext = subtext,
				value = value,
				search_text = string.lower(label .. " " .. subtext),
			})
		end
	end
	return out
end

local function normalize_kb_category(raw_cat: string, desc_lower: string): string
	local cleaned = trim(raw_cat)
	if cleaned ~= "" then
		local mapped = CATEGORY_ALIASES[string.lower(cleaned)]
		if mapped ~= nil then
			return mapped
		end
		if CATEGORY_ORDER[cleaned] ~= nil then
			return cleaned
		end
		return cleaned
	end
	if
		string.find(desc_lower, "workspace", 1, true)
		or string.find(desc_lower, "session", 1, true)
		or string.find(desc_lower, "logout", 1, true)
		or string.find(desc_lower, "log out", 1, true)
	then
		return "Workspaces & Session"
	elseif
		string.find(desc_lower, "window", 1, true)
		or string.find(desc_lower, "focus", 1, true)
		or string.find(desc_lower, "float", 1, true)
		or string.find(desc_lower, "fullscreen", 1, true)
		or string.find(desc_lower, "layout", 1, true)
		or string.find(desc_lower, "resize", 1, true)
	then
		return "Windows & Layout"
	elseif
		string.find(desc_lower, "volume", 1, true)
		or string.find(desc_lower, "audio", 1, true)
		or string.find(desc_lower, "mute", 1, true)
		or string.find(desc_lower, "brightness", 1, true)
		or string.find(desc_lower, "media", 1, true)
		or string.find(desc_lower, "play", 1, true)
	then
		return "Hardware & Media"
	elseif
		string.find(desc_lower, "terminal", 1, true)
		or string.find(desc_lower, "launcher", 1, true)
		or string.find(desc_lower, "wallpaper", 1, true)
		or string.find(desc_lower, "screenshot", 1, true)
		or string.find(desc_lower, "record", 1, true)
		or string.find(desc_lower, "settings", 1, true)
	then
		return "Shell & Apps"
	end
	return "System & Overlays"
end

local function category_rank(cat: string): number
	return CATEGORY_ORDER[cat] or 99
end

local KEY_SEARCH_ALIASES: { { tokens: { string }, alias: string } } = {
	{ tokens = { "mod+" }, alias = "super" },
	{ tokens = { "slash" }, alias = "/" },
	{ tokens = { "return" }, alias = "enter" },
	{ tokens = { "escape" }, alias = "esc" },
	{ tokens = { "prior", "page_up" }, alias = "pageup pgup" },
	{ tokens = { "next", "page_down" }, alias = "pagedown pgdn" },
	{ tokens = { "comma" }, alias = "," },
	{ tokens = { "period" }, alias = "." },
	{ tokens = { "minus" }, alias = "-" },
	{ tokens = { "equal" }, alias = "=" },
	{ tokens = { "grave" }, alias = "`" },
	{ tokens = { "bracketleft" }, alias = "[" },
	{ tokens = { "bracketright" }, alias = "]" },
}

local function key_search_aliases(keys_lower: string): string
	local parts: { string } = {}
	for _, entry in KEY_SEARCH_ALIASES do
		for _, token in entry.tokens do
			if string.find(keys_lower, token, 1, true) ~= nil then
				table.insert(parts, entry.alias)
				break
			end
		end
	end
	return table.concat(parts, " ")
end

local function build_kb_search_text(
	keys: string,
	id: string,
	label: string,
	desc: string,
	category: string,
	layout: string
): string
	local keys_lower = string.lower(keys)
	local aliases = key_search_aliases(keys_lower)
	return string.lower(keys .. " " .. aliases .. " " .. id .. " " .. label .. " " .. desc .. " " .. category .. " " .. layout)
end

local function exact_token_score(haystack_lower: string, query_lower: string): number?
	if query_lower == "" then
		return 0
	end
	local total = 0
	for token in string.gmatch(query_lower, "%S+") do
		local pos = string.find(haystack_lower, token, 1, true)
		if pos == nil then
			return nil
		end
		total += if pos == 1 then 0 else 1
	end
	return total
end

local function query_match_score(haystack_lower: string, query_lower: string): number?
	if query_lower == "" then
		return 0
	end
	local total = 0
	local count = 0
	for token in string.gmatch(query_lower, "%S+") do
		local score = fuzzy_score(haystack_lower, token)
		if score == nil then
			return nil
		end
		total += score
		count += 1
	end
	if count == 0 then
		return 0
	end
	return total
end

local function format_layout_badge(layout: string): string
	local dot = string.find(layout, ".", 1, true)
	if dot ~= nil then
		return string.sub(layout, dot + 1)
	end
	return layout
end

local function parse_keybinding_line(line: string, index: number): KeybindingRow?
	local cleaned = trim(line)
	if cleaned == "" then
		return nil
	end

	local parts = split_tabs(line)
	local first = parts[1] or ""

	local arrow_start, arrow_end = string.find(first, " → ", 1, true)
	if arrow_start ~= nil and arrow_end ~= nil then
		local keys = trim(string.sub(first, 1, arrow_start - 1))
		local label = trim(string.sub(first, arrow_end + 1))
		local category = normalize_kb_category("", string.lower(label))
		return {
			index = index,
			id = "",
			icon = "",
			keys = keys,
			label = label,
			description = "",
			category = category,
			layout = "",
			overridden = false,
			search_text = build_kb_search_text(keys, "", label, "", category, ""),
		}
	end

	if #parts >= 2 then
		local keys = trim(parts[1])
		local label = trim(parts[2])
		local raw_cat = if #parts >= 3 then parts[3] else ""
		local category = normalize_kb_category(raw_cat, string.lower(label))
		return {
			index = index,
			id = "",
			icon = "",
			keys = keys,
			label = label,
			description = "",
			category = category,
			layout = "",
			overridden = false,
			search_text = build_kb_search_text(keys, "", label, "", category, ""),
		}
	end

	return {
		index = index,
		id = "",
		icon = "",
		keys = "",
		label = cleaned,
		description = "",
		category = "System & Overlays",
		layout = "",
		overridden = false,
		search_text = string.lower(cleaned),
	}
end

local function parse_structured_keybindings(items: { string | JsonObject }?): { KeybindingRow }
	local out: { KeybindingRow } = {}
	if type(items) ~= "table" then
		return out
	end
	for i, item in ipairs(items) do
		if type(item) == "table" then
			local id = if type(item.id) == "string" then trim(item.id) else ""
			local icon = if type(item.icon) == "string" then trim(item.icon) else ""
			local keys = if type(item.chord) == "string"
				then trim(item.chord)
				elseif type(item.keys) == "string" then trim(item.keys)
				elseif type(item.default_chord) == "string" then trim(item.default_chord)
				else ""
			local label = if type(item.label) == "string" and trim(item.label) ~= ""
				then trim(item.label)
				elseif type(item.description) == "string" and trim(item.description) ~= "" then trim(item.description)
				elseif type(item.action) == "string" then trim(item.action)
				else ""
			local desc = if type(item.description) == "string" then trim(item.description) else ""
			if desc == label then
				desc = ""
			end
			local raw_cat = if type(item.category) == "string" then item.category else ""
			local category = normalize_kb_category(raw_cat, string.lower(label .. " " .. desc))
			local layout = if type(item.layout) == "string" then trim(item.layout) else ""
			local overridden = item.overridden == true
			if keys ~= "" or label ~= "" then
				table.insert(out, {
					index = i,
					id = id,
					icon = icon,
					keys = keys,
					label = label,
					description = desc,
					category = category,
					layout = layout,
					overridden = overridden,
					search_text = build_kb_search_text(keys, id, label, desc, category, layout),
				})
			end
		elseif type(item) == "string" then
			local row = parse_keybinding_line(item, i)
			if row ~= nil then
				table.insert(out, row)
			end
		end
	end
	return out
end

local function sort_keybindings_by_category(rows: { KeybindingRow })
	table.sort(rows, function(a: KeybindingRow, b: KeybindingRow): boolean
		local ra = category_rank(a.category)
		local rb = category_rank(b.category)
		if ra ~= rb then
			return ra < rb
		end
		if a.category ~= b.category then
			return a.category < b.category
		end
		return a.index < b.index
	end)
	for i, row in ipairs(rows) do
		row.index = i
	end
end

local function load_keybindings(tbl: { [string]: any }): { KeybindingRow }
	local structured = tbl.keybindings or tbl.bindings or tbl.rows
	if type(structured) == "table" then
		local rows = parse_structured_keybindings(structured)
		sort_keybindings_by_category(rows)
		return rows
	end

	if type(tbl.options) == "table" then
		local rows = parse_structured_keybindings(tbl.options)
		sort_keybindings_by_category(rows)
		return rows
	end

	if type(tbl.records) == "string" and tbl.records ~= "" then
		local rows: { KeybindingRow } = {}
		local idx = 0
		for line in string.gmatch(tbl.records, "[^\r\n]+") do
			idx += 1
			local row = parse_keybinding_line(line, idx)
			if row ~= nil then
				table.insert(rows, row)
			end
		end
		sort_keybindings_by_category(rows)
		return rows
	end

	-- Native Kylver compositor keybind catalog (zero subprocess spawns).
	local ok, native_entries = pcall(shell.compositor.keybinds)
	if ok and type(native_entries) == "table" then
		local rows = parse_structured_keybindings(native_entries :: { string | JsonObject })
		sort_keybindings_by_category(rows)
		return rows
	end

	return {}
end

local function load_power_items(): { PowerOption }
	local can_suspend = true
	local can_reboot = true
	local can_poweroff = true

	local ok, caps = pcall(shell.power.capabilities)
	if ok and type(caps) == "table" then
		local caps_tbl: any = caps
		if type(caps_tbl.can_suspend) == "boolean" then
			can_suspend = caps_tbl.can_suspend
		end
		if type(caps_tbl.can_reboot) == "boolean" then
			can_reboot = caps_tbl.can_reboot
		end
		if type(caps_tbl.can_poweroff) == "boolean" then
			can_poweroff = caps_tbl.can_poweroff
		end
	end

	return {
		{
			id = "lock",
			icon = "lock",
			label = "Lock",
			subtext = "",
			available = true,
			destructive = false,
		},
		{
			id = "suspend",
			icon = "moon",
			label = "Suspend",
			subtext = if can_suspend then "" else "Unavailable on this system",
			available = can_suspend,
			destructive = true,
		},
		{
			id = "logout",
			icon = "log-out",
			label = "Log Out...",
			subtext = "",
			available = true,
			destructive = true,
		},
		{
			id = "reboot",
			icon = "refresh",
			label = "Reboot...",
			subtext = if can_reboot then "" else "Unavailable (requires logind privilege)",
			available = can_reboot,
			destructive = true,
		},
		{
			id = "shutdown",
			icon = "power",
			label = "Shut Down...",
			subtext = if can_poweroff then "" else "Unavailable (requires logind privilege)",
			available = can_poweroff,
			destructive = true,
		},
	}
end

local function parse_on_change(raw: any): { string }
	local cmd: { string } = {}
	if type(raw) == "string" then
		local prog = trim(raw)
		if prog ~= "" then
			table.insert(cmd, prog)
		end
		return cmd
	end
	if type(raw) == "table" then
		local n = #raw
		if n == 0 then
			return cmd
		end
		local first = raw[1]
		if type(first) ~= "string" or trim(first) == "" then
			return cmd
		end
		for i = 1, n do
			local part = raw[i]
			if type(part) ~= "string" then
				return {}
			end
			table.insert(cmd, part)
		end
	end
	return cmd
end

type RankedOption = { opt: SelectOption, score: number }
type RankedKeybinding = { row: KeybindingRow, score: number }

local function rebuild_filtered(state: DialogState)
	state.first_row = 1
	local q = string.lower(trim(state.query))

	if state.mode == "select" then
		local ranked: { RankedOption } = {}
		for _, opt in ipairs(state.options) do
			local score = fuzzy_score(opt.search_text, q)
			if score ~= nil then
				table.insert(ranked, { opt = opt, score = score })
			end
		end
		if q ~= "" then
			table.sort(ranked, function(a: RankedOption, b: RankedOption)
				if a.score ~= b.score then
					return a.score < b.score
				end
				return a.opt.index < b.opt.index
			end)
		end
		local out: { SelectOption } = {}
		for _, item in ipairs(ranked) do
			table.insert(out, item.opt)
		end
		state.filtered_options = out
		if #out == 0 then
			state.selected_index = 0
		elseif state.selected_index < 1 or state.selected_index > #out then
			state.selected_index = 1
		end
	elseif state.mode == "keybindings" then
		local exact_kb: { RankedKeybinding } = {}
		local fuzzy_kb: { RankedKeybinding } = {}
		for _, row in ipairs(state.keybindings) do
			local exact = exact_token_score(row.search_text, q)
			if exact ~= nil then
				table.insert(exact_kb, { row = row, score = exact })
			elseif #exact_kb == 0 then
				local fuzzy = query_match_score(row.search_text, q)
				if fuzzy ~= nil then
					table.insert(fuzzy_kb, { row = row, score = fuzzy })
				end
			end
		end
		local ranked_kb = if #exact_kb > 0 then exact_kb else fuzzy_kb
		if q ~= "" then
			table.sort(ranked_kb, function(a: RankedKeybinding, b: RankedKeybinding)
				if a.score ~= b.score then
					return a.score < b.score
				end
				return a.row.index < b.row.index
			end)
		end
		local out_kb: { KeybindingRow } = {}
		for _, item in ipairs(ranked_kb) do
			table.insert(out_kb, item.row)
		end
		state.filtered_keybindings = out_kb
		if #out_kb == 0 then
			state.selected_index = 0
		elseif state.selected_index < 1 or state.selected_index > #out_kb then
			state.selected_index = 1
		end
	end
end

local function collect_multiple_selections(state: DialogState): { string }
	local out: { string } = {}
	local seen: { [string]: boolean } = {}
	for _, opt in ipairs(state.options) do
		if state.checked[opt.value] and not seen[opt.value] then
			seen[opt.value] = true
			table.insert(out, opt.value)
		end
	end
	return out
end

local function run_on_change(state: DialogState)
	if not state.multiple or #state.on_change_cmd == 0 then
		return
	end
	local selected_json = json_encode_string_array(collect_multiple_selections(state))
	local program = state.on_change_cmd[1]
	local argv: { string } = {}
	for i = 2, #state.on_change_cmd do
		table.insert(argv, state.on_change_cmd[i])
	end
	table.insert(argv, selected_json)

	local opts: ProcessRunOpts = { timeout_ms = 5000 }
	local ok, res = pcall(shell.process.run, program, argv, opts)
	if ok and type(res) == "table" and res.exit_code == 0 then
		if type(res.stdout) == "string" and trim(res.stdout) ~= "" then
			local decoded = json_decode(res.stdout)
			if type(decoded) == "table" then
				local is_array = true
				for k, v in pairs(decoded) do
					if type(k) ~= "number" or k < 1 or k ~= math.floor(k) or type(v) ~= "string" then
						is_array = false
						break
					end
				end
				if is_array then
					state.checked = build_checked_map(state.options, decoded)
				end
			end
		end
		state.saved_checked = copy_bool_map(state.checked)
	else
		state.checked = copy_bool_map(state.saved_checked)
	end
end

local function toggle_checked_at(state: DialogState, idx: number)
	if idx < 1 or idx > #state.filtered_options then
		return
	end
	local opt = state.filtered_options[idx]
	if opt == nil then
		return
	end
	if state.checked[opt.value] then
		state.checked[opt.value] = nil
	else
		state.checked[opt.value] = true
	end
	if #state.on_change_cmd > 0 then
		run_on_change(state)
	end
end

local function activate_power_item(state: DialogState, idx: number)
	if idx < 1 or idx > #state.power_items then
		return
	end
	local item = state.power_items[idx]
	if item == nil or not item.available then
		return
	end

	if item.id == "lock" then
		pcall(shell.power.session_action, "lock", true)
		settle_request(state, "lock")
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "apply")
		return
	end

	-- Transition in-place to confirm mode with zero modal flicker.
	local confirm_args: { [string]: any } = {
		session_action = item.id,
		countdown_secs = state.power_countdown_secs,
	}
	state.mode = "confirm"
	state.confirm = Confirm.from_args(confirm_args, item.id, state.confirm.timer_gen)
	state.width = 400
	start_confirm_timer(state)
end

local function submit_current(state: DialogState)
	if state.mode == "input" then
		settle_request(state, state.input_text)
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "apply")
		return
	end

	if state.mode == "select" then
		if state.multiple then
			if #state.on_change_cmd > 0 then
				toggle_checked_at(state, state.selected_index)
			else
				local picked = collect_multiple_selections(state)
				local encoded = json_encode_string_array(picked)
				settle_request(state, encoded)
				state.opened = false
				pcall(shell.ui.close_modal, MODAL_ID, "apply")
			end
		else
			if state.selected_index >= 1 and state.selected_index <= #state.filtered_options then
				local opt = state.filtered_options[state.selected_index]
				settle_request(state, opt.value)
				state.opened = false
				pcall(shell.ui.close_modal, MODAL_ID, "apply")
			end
		end
		return
	end

	if state.mode == "power" then
		activate_power_item(state, state.selected_index)
		return
	end

	if state.mode == "confirm" then
		execute_confirm(state)
		return
	end

	if state.mode == "keybindings" then
		local picked: string? = nil
		if state.selected_index >= 1 and state.selected_index <= #state.filtered_keybindings then
			local row = state.filtered_keybindings[state.selected_index]
			picked = row.keys
		end
		settle_request(state, picked)
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "apply")
	end
end

local function current_list_count(state: DialogState): number
	if state.mode == "keybindings" then
		return #state.filtered_keybindings
	elseif state.mode == "power" then
		return #state.power_items
	end
	return #state.filtered_options
end

local function list_window(state: DialogState, total: number): (number, number, ActionRef?)
	if total <= NATIVE_SCROLL_ROWS then
		return 1, total, nil
	end
	return state.first_row, state.first_row + state.page_size - 1, "window_wheel"
end

local function reveal_selection(state: DialogState)
	if current_list_count(state) > NATIVE_SCROLL_ROWS then
		local selected = state.selected_index
		state.first_row = math.clamp(state.first_row, selected - state.page_size + 1, selected)
	end
end

local function move_selection(state: DialogState, delta: number, clamp: boolean?)
	local count = current_list_count(state)
	if count == 0 then
		state.selected_index = 0
		return
	end
	local prev = state.selected_index
	if prev < 1 or prev > count then
		prev = 1
	end
	if clamp then
		state.selected_index = math.clamp(prev + delta, 1, count)
	else
		state.selected_index = ((prev - 1 + delta) % count) + 1
	end
end

local function infer_mode(tbl: { [string]: any }): string
	if type(tbl.mode) == "string" then
		local m = string.lower(trim(tbl.mode))
		if m == "select" or m == "input" or m == "keybindings" or m == "power" or m == "confirm" then
			return m
		end
	end

	if type(tbl._command) == "string" then
		local cmd = string.lower(trim(tbl._command))
		if cmd == "menu.select" then
			return "select"
		elseif cmd == "menu.input" then
			return "input"
		elseif cmd == "menu.keybindings" then
			return "keybindings"
		elseif cmd == "menu.power" then
			return "power"
		elseif cmd == "menu.confirm" then
			return "confirm"
		end
	end

	if
		tbl.session_action ~= nil
		or tbl.sessionAction ~= nil
		or tbl.action ~= nil
		or tbl.confirm_label ~= nil
		or tbl.confirmLabel ~= nil
		or tbl.countdown_secs ~= nil
		or tbl.default_focus ~= nil
	then
		return "confirm"
	end
	if tbl.keybindings ~= nil or tbl.bindings ~= nil or tbl.rows ~= nil or tbl.records ~= nil then
		return "keybindings"
	end
	if type(tbl.options) == "table" then
		return "select"
	end
	return "input"
end

-- Lifecycle Hooks

function M.init(_ctx: any): DialogState
	pcall(shell.ipc.register, "menu-dialog", nil)
	return {
		opened = false,
		mode = "select",
		prompt = "Select",
		placeholder = "",
		password = false,
		width = 460,
		max_height = 460,
		open_generation = 0,
		first_row = 1,
		page_size = PAGE_STEP,
		options = {},
		filtered_options = {},
		selected_index = 0,
		multiple = false,
		checked = {},
		saved_checked = {},
		on_change_cmd = {},
		query = "",
		input_text = "",
		keybindings = {},
		filtered_keybindings = {},
		power_items = {},
		power_countdown_secs = 0,
		confirm = Confirm.default_state(),
		confirm_timer_active_gen = 0,
		selection_file = "",
		done_file = "",
		request_settled = true,
	}
end

function M.on_open(state: DialogState, args: any, modal_ctx: any): any
	-- Cancel any pending countdown timer and settle any prior unsettled request first.
	cancel_confirm_timer(state)
	if not state.request_settled then
		settle_request(state, nil)
	end

	local tbl: { [string]: any } = if type(args) == "table" then args else {}
	local mode = infer_mode(tbl)

	state.opened = true
	state.mode = mode
	state.query = ""
	state.selected_index = 1
	-- The shell bridge can reuse its generation when replacing a visible request.
	-- Give every opening fresh scroll keys, even when the mode and options match.
	state.open_generation += 1

	local default_prompt = if mode == "input"
		then "Input"
		elseif mode == "keybindings" then "Keybindings"
		elseif mode == "power" then "Power"
		elseif mode == "confirm" then "Confirm"
		else "Select"
	state.prompt = if type(tbl.prompt) == "string" and tbl.prompt ~= "" then tbl.prompt else default_prompt
	state.placeholder = if type(tbl.placeholder) == "string" then tbl.placeholder else ""
	state.password = (tbl.password == true) or (tbl.secret == true)

	local default_width = if mode == "keybindings"
		then 740
		elseif mode == "input" then 440
		elseif mode == "power" then 440
		elseif mode == "confirm" then 440
		else 460
	state.width = if type(tbl.width) == "number" and tbl.width >= 240
		then math.floor(tbl.width)
		else default_width
	state.max_height = if type(tbl.maxHeight) == "number" and tbl.maxHeight > 0
		then math.floor(tbl.maxHeight)
		elseif type(tbl.max_height) == "number" and tbl.max_height > 0 then math.floor(tbl.max_height)
		else 460

	-- Reserve room for two lines per row, plus a category heading per binding.
	local scale = if type(modal_ctx) == "table" and type(modal_ctx.font_scale) == "number"
		then modal_ctx.font_scale
		else 1
	local row_height = if mode == "keybindings" then 36 + 46 * scale else 24 + 32 * scale
	state.page_size = math.clamp(math.floor(state.max_height / row_height), 1, PAGE_STEP)

	local sel_file = tbl.selectionFile or tbl.selection_file
	local done_file = tbl.doneFile or tbl.done_file
	state.selection_file = if type(sel_file) == "string" then sel_file else ""
	state.done_file = if type(done_file) == "string" then done_file else ""
	state.request_settled = (state.selection_file == "" and state.done_file == "")

	state.options = {}
	state.filtered_options = {}
	state.multiple = false
	state.checked = {}
	state.saved_checked = {}
	state.on_change_cmd = {}
	state.keybindings = {}
	state.filtered_keybindings = {}
	state.power_items = {}
	state.power_countdown_secs = 0
	state.input_text = ""

	if mode == "select" then
		state.options = parse_options(tbl.options)
		state.multiple = tbl.multiple == true
		state.on_change_cmd = if state.multiple then parse_on_change(tbl.onChange or tbl.on_change) else {}

		if state.multiple then
			state.checked = build_checked_map(state.options, tbl.selected)
			state.saved_checked = copy_bool_map(state.checked)
		end

		rebuild_filtered(state)
	elseif mode == "input" then
		local initial = tbl.initial or tbl.default or tbl.value
		state.input_text = if type(initial) == "string" then initial else ""
		state.selected_index = 0
	elseif mode == "keybindings" then
		state.keybindings = load_keybindings(tbl)
		rebuild_filtered(state)
	elseif mode == "power" then
		local raw_cd = tbl.countdown_secs or tbl.countdownSecs or tbl.countdown
		if type(raw_cd) == "number" and raw_cd == raw_cd and raw_cd > 0 and raw_cd < math.huge then
			state.power_countdown_secs = math.floor(raw_cd)
		end
		state.power_items = load_power_items()
		state.selected_index = if #state.power_items > 0 then 1 else 0
	elseif mode == "confirm" then
		state.confirm = Confirm.from_args(tbl, nil, state.confirm.timer_gen)
		state.selected_index = 0
		start_confirm_timer(state)
	end

	return { cancel = false }
end

function M.on_close(state: DialogState, _reason: string)
	-- Guarantee calling scripts never hang and timers never leak on outside-click, Escape, replace, or IPC close.
	cancel_confirm_timer(state)
	settle_request(state, nil)
	state.opened = false
end

function M.destroy(state: DialogState)
	cancel_confirm_timer(state)
	settle_request(state, nil)
	state.opened = false
end

function M.on_event(state: DialogState, topic: string, payload: any): boolean
	if topic ~= CONFIRM_TICK_TOPIC then
		return false
	end
	if not state.opened or state.mode ~= "confirm" or state.confirm.timer_id == nil then
		return false
	end
	if state.confirm.timer_gen ~= state.confirm_timer_active_gen then
		return false
	end
	if type(payload) == "table" and type(payload.timer_id) == "string" and payload.timer_id ~= state.confirm.timer_id then
		return false
	end

	state.confirm.countdown_remaining -= 1
	if state.confirm.countdown_remaining <= 0 then
		state.confirm.countdown_remaining = 0
		execute_confirm(state)
		return true
	end
	return true
end

local function handle_key(state: DialogState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end

	if state.mode == "confirm" then
		local outcome = Confirm.on_key(state.confirm, ev)
		if outcome == "confirm" then
			execute_confirm(state)
			return true
		elseif outcome == "cancel" then
			cancel_and_close(state, "escape")
			return true
		elseif outcome == "handled" then
			return true
		end
		return false
	end

	local key = if type(ev.key) == "string" then ev.key else ""
	local text = if type(ev.text) == "string" then ev.text else nil
	local ctrl = ev.ctrl == true
	local alt = ev.alt == true
	local super_mod = (ev.super == true) or (ev.meta == true)

	if key == "Escape" or key == "Esc" then
		cancel_and_close(state, "escape")
		return true
	end

	if state.mode == "input" then
		if key == "Enter" or key == "Return" then
			submit_current(state)
			return true
		elseif key == "Backspace" then
			if state.input_text ~= "" then
				state.input_text = pop_utf8_char(state.input_text)
			end
			return true
		elseif ctrl and (key == "u" or key == "U") then
			state.input_text = ""
			return true
		elseif text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
			state.input_text = state.input_text .. text
			return true
		end
		return false
	end

	if state.mode == "power" then
		if key == "Up" or key == "ArrowUp" or key == "k" or key == "K" then
			move_selection(state, -1)
			return true
		elseif key == "Down" or key == "ArrowDown" or key == "j" or key == "J" then
			move_selection(state, 1)
			return true
		elseif key == "Home" then
			if #state.power_items > 0 then
				state.selected_index = 1
			end
			return true
		elseif key == "End" then
			if #state.power_items > 0 then
				state.selected_index = #state.power_items
			end
			return true
		elseif key == "Enter" or key == "Return" then
			submit_current(state)
			return true
		end
		return false
	end

	-- Select & Keybindings modes
	local page = if current_list_count(state) > NATIVE_SCROLL_ROWS then state.page_size else PAGE_STEP
	if key == "Up" or key == "ArrowUp" then
		move_selection(state, -1)
		return true
	elseif key == "Down" or key == "ArrowDown" then
		move_selection(state, 1)
		return true
	elseif key == "PageUp" then
		move_selection(state, -page, state.mode == "keybindings")
		return true
	elseif key == "PageDown" then
		move_selection(state, page, state.mode == "keybindings")
		return true
	elseif key == "Home" then
		local count = current_list_count(state)
		if count > 0 and state.selected_index ~= 1 then
			state.selected_index = 1
		end
		return true
	elseif key == "End" then
		local count = current_list_count(state)
		if count > 0 and state.selected_index ~= count then
			state.selected_index = count
		end
		return true
	elseif key == "Enter" or key == "Return" then
		submit_current(state)
		return true
	elseif key == "Backspace" then
		if state.query ~= "" then
			state.query = pop_utf8_char(state.query)
			state.selected_index = 1
			rebuild_filtered(state)
		end
		return true
	elseif ctrl and (key == "u" or key == "U") then
		if state.query ~= "" then
			state.query = ""
			state.selected_index = 1
			rebuild_filtered(state)
		end
		return true
	end

	-- Multi-select checkmark toggle via Space or Tab
	local is_space = (key == "Space" or key == " " or text == " ")
	if state.mode == "select" and state.multiple and (key == "Tab" or (is_space and not ctrl and not alt and not super_mod)) then
		toggle_checked_at(state, state.selected_index)
		return true
	end

	if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
		state.query = state.query .. text
		state.selected_index = 1
		rebuild_filtered(state)
		return true
	end

	return false
end

-- Reveal the cursor on keyboard input only, so wheel scrolling can browse away from it.
function M.on_key(state: DialogState, ev: any): (boolean, string?)
	local handled = handle_key(state, ev)
	if handled and state.opened and state.selected_index > 0 then
		reveal_selection(state)
		if state.mode == "select" then
			return true, "menu-opt-row:" .. tostring(state.selected_index)
		elseif state.mode == "keybindings" then
			return true, "menu-kb-row:" .. tostring(state.selected_index)
		end
	end
	return handled, nil
end

function M.on_action(state: DialogState, action_id: string, payload: any)
	if action_id == "cancel" or action_id == "confirm_cancel" then
		cancel_and_close(state, "escape")
	elseif action_id == "confirm_apply" then
		execute_confirm(state)
	elseif action_id == "submit" then
		submit_current(state)
	elseif action_id == "window_wheel" then
		local total = current_list_count(state)
		if total > NATIVE_SCROLL_ROWS and type(payload) == "table" and type(payload.steps_y) == "number" then
			state.first_row = math.clamp(state.first_row - payload.steps_y, 1, total - state.page_size + 1)
		end
	elseif action_id == "select_row" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.floor(payload.index)
			if state.mode == "select" and idx >= 1 and idx <= #state.filtered_options then
				state.selected_index = idx
				if state.multiple then
					toggle_checked_at(state, idx)
				else
					submit_current(state)
				end
			elseif state.mode == "keybindings" and idx >= 1 and idx <= #state.filtered_keybindings then
				state.selected_index = idx
				submit_current(state)
			elseif state.mode == "power" and idx >= 1 and idx <= #state.power_items then
				local item = state.power_items[idx]
				if item ~= nil and item.available then
					state.selected_index = idx
					activate_power_item(state, idx)
				end
			end
		end
	end
end

function M.on_ipc(state: DialogState, action: string, args: any): any
	if action == "ping" then
		return "ok"
	elseif action == "state" then
		local checked_list = collect_multiple_selections(state)
		local filtered_count = current_list_count(state)
		return {
			opened = state.opened,
			mode = state.mode,
			prompt = state.prompt,
			query = state.query,
			input_text = state.input_text,
			selected_index = state.selected_index,
			filtered_count = filtered_count,
			multiple = state.multiple,
			checked = checked_list,
			request_settled = state.request_settled,
			power_items_count = #state.power_items,
			confirm_action = state.confirm.session_action,
			confirm_focus = state.confirm.focus,
			confirm_countdown = state.confirm.countdown_remaining,
			confirm_timer_active = state.confirm.timer_id ~= nil,
		}
	elseif action == "open" then
		local open_args = if type(args) == "table" and type(args[1]) == "table" then args[1] else nil
		pcall(shell.ui.open_modal, MODAL_ID, open_args, nil)
		return "ok"
	end
	return "error: unknown action '" .. action .. "'"
end

-- Rendering

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

local function resolve_dialog_width(base_width: number, modal_ctx: any): number
	if type(modal_ctx) == "table" and type(modal_ctx.monitor_width) == "number" and modal_ctx.monitor_width > 0 then
		local usable = math.max(240, math.floor(modal_ctx.monitor_width * 0.90) - 30)
		return math.min(base_width, usable)
	end
	return base_width
end

local function render_keycap(key: string, label: string, keycap_radius: number): ViewNode
	local pad_h = if label == "↑↓" then 9 else 7
	return ui.box({
		key = key,
		bg = "surface.base",
		border_color = "text.muted",
		border_width = 1,
		radius = keycap_radius,
		padding = { v = 3, h = pad_h },
		align = "center",
		justify = "center",
	}, {
		ui.text(label, {
			color = "text.strong",
			font_size = 11,
			font_weight = "medium",
		}),
	})
end

local function render_keycap_hint(key: string, key_label: string, desc: string, keycap_radius: number): ViewNode
	return ui.row({
		key = key,
		align = "center",
		gap = 6,
	}, {
		render_keycap(key .. "-keycap", key_label, keycap_radius),
		ui.text(desc, {
			color = "text.muted",
			font_size = 11,
		}),
	})
end

local function render_header(key_prefix: string, icon_name: string, title: string, trailing: ViewNode?): ViewNode
	local children: { ViewNode } = {
		ui.icon({
			key = key_prefix .. "-icon",
			name = icon_name,
			size = 16,
			color = "text.strong",
		}),
		ui.text(title, {
			key = key_prefix .. "-title",
			color = "text.strong",
			font_size = 15,
			font_weight = "semibold",
			ellipsize = true,
			flex = 1,
		}),
	}
	if trailing ~= nil then
		table.insert(children, trailing)
	end
	return ui.row({
		key = key_prefix .. "-header",
		align = "center",
		gap = 8,
	}, children)
end

local function render_outlined_button(
	key: string,
	label: string,
	action_id: string,
	radius: number,
	min_width: number?
): ViewNode
	return ui.button({
		key = key,
		label = label,
		variant = "default",
		bg = "surface.base",
		color = "text.strong",
		border_color = "text.muted",
		border_width = 1,
		radius = radius,
		min_width = min_width,
		on_press = action_id,
	})
end

local function render_primary_button(
	key: string,
	label: string,
	action_id: string,
	radius: number,
	min_width: number?
): ViewNode
	return ui.button({
		key = key,
		label = label,
		variant = "primary",
		bg = "accent",
		color = "text.inverse",
		radius = radius,
		min_width = min_width,
		on_press = action_id,
	})
end

local function render_option_icon(key: string, icon: string, size: number, color: string): ViewNode
	if string.match(icon, "^[a-z][a-z0-9_%-]*$") ~= nil then
		return ui.row({
			key = key,
			width = size + 6,
			align = "center",
			justify = "center",
		}, {
			ui.icon({ name = icon, size = size, color = color }),
		})
	end
	return ui.row({
		key = key,
		width = size + 8,
		align = "center",
		justify = "center",
	}, {
		ui.text(icon, { color = color, font_size = size }),
	})
end

local function split_key_combo(keys: string): { string }
	local out: { string } = {}
	for part in string.gmatch(keys, "[^+]+") do
		local cleaned = trim(part)
		if cleaned ~= "" then
			table.insert(out, cleaned)
		end
	end
	if #out == 0 and trim(keys) ~= "" then
		table.insert(out, trim(keys))
	end
	return out
end

local function render_key_combo(key: string, keys: string, keycap_radius: number, is_sel: boolean): ViewNode
	local parts = split_key_combo(keys)
	local children: { ViewNode } = {}
	for i, part in ipairs(parts) do
		if i > 1 then
			table.insert(
				children,
				ui.text("+", {
					color = if is_sel then "text.strong" else "text.muted",
					font_size = 11,
				})
			)
		end
		table.insert(children, render_keycap(key .. ":" .. tostring(i), part, keycap_radius))
	end
	return ui.row({
		key = key,
		align = "center",
		gap = 5,
	}, children)
end

local function resolve_kb_icon(kb: KeybindingRow): string
	if kb.icon ~= "" then
		return kb.icon
	end
	local hay = string.lower(kb.id .. " " .. kb.label)
	if string.find(hay, "launcher", 1, true) then
		return "launcher"
	elseif string.find(hay, "terminal", 1, true) then
		return "terminal"
	elseif string.find(hay, "power", 1, true) or string.find(hay, "shutdown", 1, true) then
		return "power"
	elseif string.find(hay, "lock", 1, true) then
		return "lock"
	elseif string.find(hay, "display", 1, true) or string.find(hay, "monitor", 1, true) then
		return "monitor"
	elseif string.find(hay, "volume", 1, true) or string.find(hay, "audio", 1, true) or string.find(hay, "mute", 1, true) then
		return "volume"
	elseif string.find(hay, "window", 1, true) then
		return "app-window"
	elseif string.find(hay, "workspace", 1, true) then
		return "layout-grid"
	end
	return "keyboard"
end

local function render_input_mode(state: DialogState, modal_ctx: any, corner_radius: number): ViewNode
	local width = resolve_dialog_width(state.width, modal_ctx)
	local narrow = width < 340
	local field_radius = resolve_radius(corner_radius, 8)
	local button_radius = resolve_radius(corner_radius, 6)
	local keycap_radius = resolve_radius(corner_radius, 4)

	local display_text: string
	local is_placeholder = false
	if state.input_text == "" then
		display_text = if state.placeholder ~= "" then state.placeholder else "Type value..."
		is_placeholder = true
	elseif state.password then
		display_text = string.rep("•", utf8_char_count(state.input_text))
	else
		display_text = state.input_text
	end

	local field_children: { ViewNode } = {}
	if is_placeholder then
		table.insert(
			field_children,
			ui.box({
				key = "menu-input-caret",
				width = 1.5,
				height = 16,
				bg = "border.focus",
			})
		)
		table.insert(
			field_children,
			ui.text(display_text, {
				key = "menu-input-value",
				color = "text.muted",
				font_size = 13,
				ellipsize = true,
				flex = 1,
				min_width = 0,
			})
		)
	else
		table.insert(
			field_children,
			ui.text(display_text, {
				key = "menu-input-value",
				color = "text.strong",
				font_size = 13,
				ellipsize = true,
				min_width = 0,
			})
		)
		table.insert(
			field_children,
			ui.box({
				key = "menu-input-caret",
				width = 1.5,
				min_width = 1.5,
				height = 16,
				bg = "text.strong",
			})
		)
	end

	local buttons = ui.row({
		key = "menu-input-buttons",
		gap = 8,
		align = "center",
	}, {
		render_outlined_button("menu-input-cancel", "Cancel", "cancel", button_radius, 64),
		render_primary_button("menu-input-submit", "OK", "submit", button_radius, 64),
	})

	local footer: ViewNode
	if narrow then
		footer = ui.col({
			key = "menu-input-footer",
			gap = 8,
			padding = { top = 2 },
		}, {
			ui.row({
				key = "menu-input-buttons-wrap",
				justify = "end",
				align = "center",
			}, { buttons }),
			render_keycap_hint("menu-input-hint", "Enter", "Confirm", keycap_radius),
		})
	else
		footer = ui.row({
			key = "menu-input-footer",
			align = "center",
			justify = "space-between",
			gap = 8,
			padding = { top = 2 },
		}, {
			render_keycap_hint("menu-input-hint", "Enter", "Confirm", keycap_radius),
			buttons,
		})
	end

	return ui.col({
		key = "menu-dialog-input",
		width = width,
		padding = 4,
		gap = 14,
	}, {
		render_header("menu-input", "pencil", state.prompt, nil),
		ui.row({
			key = "menu-input-field",
			bg = "surface.base",
			border_color = "border.focus",
			border_width = 2,
			radius = field_radius,
			padding = { v = 10, h = 12 },
			gap = 1,
			align = "center",
		}, field_children),
		footer,
	})
end

local function render_select_mode(state: DialogState, modal_ctx: any, corner_radius: number): ViewNode
	local width = resolve_dialog_width(state.width, modal_ctx)
	local narrow = width < 360
	local row_radius = resolve_radius(corner_radius, 8)
	local button_radius = resolve_radius(corner_radius, 6)
	local keycap_radius = resolve_radius(corner_radius, 4)

	local has_query = state.query ~= ""
	local total = #state.filtered_options
	local checked_count = #collect_multiple_selections(state)
	local show_search = has_query or #state.options > 4

	local count_node: ViewNode? = nil
	if state.multiple or has_query or #state.options > 4 then
		count_node = ui.text(
			if state.multiple then string.format("%d selected", checked_count) else tostring(total),
			{
				key = "menu-select-count",
				color = "text.muted",
				font_size = 11,
			}
		)
	end

	local children: { ViewNode } = {
		render_header("menu-select", "list", state.prompt, count_node),
	}

	if show_search then
		table.insert(
			children,
			ui.row({
				key = "menu-select-search",
				bg = "surface.base",
				border_color = if has_query then "border.focus" else "text.muted",
				border_width = 1,
				radius = row_radius,
				padding = { v = 8, h = 12 },
				gap = 8,
				align = "center",
			}, {
				ui.icon({
					key = "menu-select-search-icon",
					name = "search",
					color = if has_query then "text.accent" else "text.muted",
					size = 13,
				}),
				ui.text(if has_query then state.query else "Filter options...", {
					key = "menu-select-search-text",
					flex = 1,
					color = if has_query then "text.strong" else "text.muted",
					font_size = 13,
					ellipsize = true,
				}),
			})
		)
	end

	local list_node: ViewNode
	if total == 0 then
		list_node = ui.box({
			key = "menu-select-empty",
			height = 100,
			align = "center",
			justify = "center",
		}, {
			ui.text("No matching options", {
				key = "menu-select-empty-text",
				color = "text.muted",
				font_size = 13,
			}),
		})
	else
		local sel = math.clamp(state.selected_index, 1, total)
		local row_nodes: { ViewNode } = {}
		local first, last, wheel = list_window(state, total)
		for idx = first, last do
			local opt = state.filtered_options[idx]
			local is_sel = idx == sel
			local is_checked = state.multiple and state.checked[opt.value] == true
			local lead_icon = if state.multiple then (if is_checked then "✓" else "○") else opt.icon

			local label_weight: FontWeight = if is_sel then "semibold" else "normal"
			local label_nodes: { ViewNode } = {
				ui.text(opt.label, {
					key = "menu-opt-label:" .. tostring(idx),
					color = if is_sel then "text.accent" else "text.base",
					font_size = 13,
					font_weight = label_weight,
					ellipsize = true,
				}),
			}
			if opt.subtext ~= "" then
				table.insert(
					label_nodes,
					ui.text(opt.subtext, {
						key = "menu-opt-subtext:" .. tostring(idx),
						color = if is_sel then "text.base" else "text.muted",
						font_size = 11,
						ellipsize = true,
					})
				)
			end

			local row_children: { ViewNode } = {}
			if lead_icon ~= "" then
				table.insert(
					row_children,
					render_option_icon(
						"menu-opt-icon:" .. tostring(idx),
						lead_icon,
						15,
						if is_checked or is_sel then "text.accent" else "text.base"
					)
				)
			end
			table.insert(
				row_children,
				ui.col({
					key = "menu-opt-text:" .. tostring(idx),
					flex = 1,
					min_width = 0,
					gap = 2,
				}, label_nodes)
			)
			if not state.multiple and is_sel then
				table.insert(
					row_children,
					ui.icon({
						key = "menu-opt-check:" .. tostring(idx),
						name = "check",
						size = 14,
						color = "text.accent",
					})
				)
			end

			table.insert(
				row_nodes,
				ui.row({
					key = "menu-opt-row:" .. tostring(idx),
					bg = if is_sel then "accent.bg" else "transparent",
					border_color = if is_sel then "border.focus" else "transparent",
					border_width = if is_sel then 2 else 0,
					radius = row_radius,
					padding = { v = 10, h = 12 },
					gap = 10,
					align = "center",
					on_press = ui.action("select_row", { index = idx }),
				}, row_children)
			)
		end

		list_node = ui.scroll({
			key = "menu-select-scroll:" .. tostring(state.open_generation),
			axis = "vertical",
			max_height = state.max_height,
			padding = if total > 4 then { right = 12 } else nil,
			on_wheel = wheel,
		}, {
			ui.col({
				key = "menu-select-list",
				gap = 4,
			}, row_nodes),
		})
	end
	table.insert(children, list_node)

	local has_on_change = state.multiple and #state.on_change_cmd > 0
	local hint_row: ViewNode = if state.multiple
		then ui.text(
			if has_on_change then "Space/Enter toggle · Esc close" else "Space/Tab toggle · Enter apply",
			{
				key = "menu-select-hint",
				color = "text.muted",
				font_size = 11,
				flex = 1,
				wrap = true,
			}
		)
		else ui.row({
			key = "menu-select-hint",
			align = "center",
			gap = 12,
		}, {
			render_keycap_hint("menu-select-hint-move", "↑↓", "Move", keycap_radius),
			render_keycap_hint("menu-select-hint-enter", "Enter", "Select", keycap_radius),
		})

	local btn_children: { ViewNode } = {
		render_outlined_button("menu-select-cancel-btn", "Cancel", "cancel", button_radius),
	}
	if state.multiple and not has_on_change then
		table.insert(btn_children, render_primary_button("menu-select-apply-btn", "Apply", "submit", button_radius))
	end
	local action_row = ui.row({
		key = "menu-select-buttons",
		gap = 8,
		align = "center",
	}, btn_children)

	if narrow then
		table.insert(
			children,
			ui.col({
				key = "menu-select-footer",
				gap = 8,
				padding = { top = 2 },
			}, {
				ui.row({
					key = "menu-select-buttons-wrap",
					justify = "end",
					align = "center",
				}, { action_row }),
				hint_row,
			})
		)
	else
		table.insert(
			children,
			ui.row({
				key = "menu-select-footer",
				align = "center",
				justify = "space-between",
				gap = 8,
				padding = { top = 2 },
			}, { hint_row, action_row })
		)
	end

	return ui.col({
		key = "menu-dialog-select",
		width = width,
		padding = 4,
		gap = 12,
	}, children)
end

local function render_keybindings_mode(state: DialogState, modal_ctx: any, corner_radius: number): ViewNode
	local width = resolve_dialog_width(state.width, modal_ctx)
	local narrow = width < 420
	local row_radius = resolve_radius(corner_radius, 8)
	local button_radius = resolve_radius(corner_radius, 6)
	local keycap_radius = resolve_radius(corner_radius, 4)

	local has_query = state.query ~= ""
	local total = #state.filtered_keybindings
	local show_full_chrome = has_query or #state.keybindings > 4

	local count_node: ViewNode? = if show_full_chrome
		then ui.text(string.format("%d bindings", total), {
			key = "menu-kb-count",
			color = "text.muted",
			font_size = 11,
		})
		else nil

	local children: { ViewNode } = {
		render_header("menu-kb", "keyboard", state.prompt, count_node),
	}

	if show_full_chrome then
		table.insert(
			children,
			ui.row({
				key = "menu-kb-search",
				bg = "surface.base",
				border_color = if has_query then "border.focus" else "text.muted",
				border_width = 1,
				radius = row_radius,
				padding = { v = 8, h = 12 },
				gap = 8,
				align = "center",
			}, {
				ui.icon({
					key = "menu-kb-search-icon",
					name = "search",
					color = if has_query then "text.accent" else "text.muted",
					size = 13,
				}),
				ui.text(if has_query then state.query else "Search keys, actions, or descriptions...", {
					key = "menu-kb-search-text",
					flex = 1,
					color = if has_query then "text.strong" else "text.muted",
					font_size = 13,
					ellipsize = true,
				}),
			})
		)
	end

	local table_node: ViewNode
	if total == 0 then
		table_node = ui.box({
			key = "menu-kb-empty",
			height = 120,
			align = "center",
			justify = "center",
		}, {
			ui.text("No matching keybindings", {
				key = "menu-kb-empty-text",
				color = "text.muted",
				font_size = 13,
			}),
		})
	else
		local sel = math.clamp(state.selected_index, 1, total)
		local rows: { ViewNode } = {}
		local last_cat = ""
		local first, last, wheel = list_window(state, total)
		for idx = first, last do
			local kb = state.filtered_keybindings[idx]
			if show_full_chrome and kb.category ~= last_cat then
				last_cat = kb.category
				table.insert(
					rows,
					ui.text(kb.category, {
						key = "menu-kb-group:" .. kb.category .. ":" .. tostring(idx),
						color = "text.accent",
						font_size = 11,
						font_weight = "semibold",
						padding = { top = if idx == first then 2 else 8, bottom = 2, left = 4 },
					})
				)
			end

			local is_sel = idx == sel
			local kb_weight: FontWeight = if is_sel then "semibold" else "normal"
			local text_col_children: { ViewNode } = {
				ui.text(kb.label, {
					key = "menu-kb-label:" .. tostring(idx),
					color = if is_sel then "text.strong" else "text.base",
					font_size = 13,
					font_weight = kb_weight,
					ellipsize = true,
				}),
			}
			if show_full_chrome and kb.description ~= "" then
				table.insert(
					text_col_children,
					ui.text(kb.description, {
						key = "menu-kb-desc:" .. tostring(idx),
						color = if is_sel then "text.base" else "text.muted",
						font_size = 11,
						ellipsize = true,
					})
				)
			end

			local badge_children: { ViewNode } = {}
			if kb.layout ~= "" then
				table.insert(
					badge_children,
					ui.text(format_layout_badge(kb.layout), {
						key = "menu-kb-layout:" .. tostring(idx),
						color = if is_sel then "text.base" else "text.muted",
						font_size = 10,
						font_weight = "semibold",
					})
				)
			end
			if kb.overridden then
				table.insert(
					badge_children,
					ui.text("Custom", {
						key = "menu-kb-custom:" .. tostring(idx),
						color = "text.accent",
						font_size = 10,
						font_weight = "semibold",
					})
				)
			end
			if kb.keys ~= "" then
				table.insert(badge_children, render_key_combo("menu-kb-keys:" .. tostring(idx), kb.keys, keycap_radius, is_sel))
			end

			local row_content: ViewNode
			if narrow then
				row_content = ui.col({
					key = "menu-kb-inner:" .. tostring(idx),
					flex = 1,
					min_width = 0,
					gap = 6,
				}, {
					ui.row({
						align = "center",
						gap = 10,
					}, {
						ui.icon({
							key = "menu-kb-icon:" .. tostring(idx),
							name = resolve_kb_icon(kb),
							size = 15,
							color = if is_sel then "text.strong" else "text.base",
						}),
						ui.col({
							key = "menu-kb-text:" .. tostring(idx),
							flex = 1,
							min_width = 0,
							gap = 1,
						}, text_col_children),
					}),
					ui.row({
						align = "center",
						gap = 8,
						padding = { left = 25 },
					}, badge_children),
				})
			else
				local row_children: { ViewNode } = {
					ui.icon({
						key = "menu-kb-icon:" .. tostring(idx),
						name = resolve_kb_icon(kb),
						size = 15,
						color = if is_sel then "text.strong" else "text.base",
					}),
					ui.col({
						key = "menu-kb-text:" .. tostring(idx),
						flex = 1,
						min_width = 0,
						gap = 1,
					}, text_col_children),
				}
				if #badge_children > 0 then
					table.insert(
						row_children,
						ui.row({
							key = "menu-kb-badges:" .. tostring(idx),
							align = "center",
							gap = 8,
						}, badge_children)
					)
				end
				row_content = ui.row({
					key = "menu-kb-inner:" .. tostring(idx),
					flex = 1,
					align = "center",
					gap = 10,
				}, row_children)
			end

			table.insert(
				rows,
				ui.row({
					key = "menu-kb-row:" .. tostring(idx),
					bg = if is_sel then "accent.bg" else "transparent",
					border_color = if is_sel then "border.focus" else "transparent",
					border_width = if is_sel then 2 else 0,
					radius = row_radius,
					padding = { v = 10, h = 12 },
					align = "center",
					on_press = ui.action("select_row", { index = idx }),
				}, { row_content })
			)
		end

		table_node = ui.scroll({
			key = "menu-kb-scroll:" .. tostring(state.open_generation),
			axis = "vertical",
			max_height = state.max_height,
			padding = if total > 4 then { right = 12 } else nil,
			on_wheel = wheel,
		}, {
			ui.col({
				key = "menu-kb-table",
				gap = 4,
			}, rows),
		})
	end
	table.insert(children, table_node)

	table.insert(
		children,
		ui.row({
			key = "menu-kb-footer",
			align = "center",
			justify = "space-between",
			gap = 8,
			padding = { top = 2 },
		}, {
			render_keycap_hint("menu-kb-hint", "Esc", "Close", keycap_radius),
			render_outlined_button("menu-kb-close-btn", "Close", "cancel", button_radius),
		})
	)

	return ui.col({
		key = "menu-dialog-keybindings",
		width = width,
		padding = 4,
		gap = 12,
	}, children)
end

local function render_power_mode(state: DialogState, modal_ctx: any, corner_radius: number): ViewNode
	local width = resolve_dialog_width(state.width, modal_ctx)
	local narrow = width < 340
	local row_radius = resolve_radius(corner_radius, 8)
	local button_radius = resolve_radius(corner_radius, 6)
	local keycap_radius = resolve_radius(corner_radius, 4)

	local total = #state.power_items
	local sel = if total > 0 then math.clamp(state.selected_index, 1, total) else 0
	local row_nodes: { ViewNode } = {}

	for idx, item in ipairs(state.power_items) do
		if item.id == "reboot" and idx > 1 then
			table.insert(
				row_nodes,
				ui.box({
					key = "menu-power-group-sep",
					padding = { v = 4, h = 12 },
				}, {
					ui.separator({ key = "menu-power-sep-line" }),
				})
			)
		end

		local is_sel = idx == sel
		local icon_color = if not item.available
			then "text.muted"
			elseif is_sel then "text.strong"
			else "text.base"
		local item_weight: FontWeight = if is_sel then "semibold" else "normal"
		local press_action: ActionRef? = if item.available then ui.action("select_row", { index = idx }) else nil

		local text_children: { ViewNode } = {
			ui.text(item.label, {
				key = "menu-power-label:" .. item.id,
				color = if not item.available
					then "text.muted"
					elseif is_sel then "text.strong"
					else "text.base",
				font_size = 13,
				font_weight = item_weight,
				ellipsize = true,
			}),
		}
		if item.subtext ~= "" then
			table.insert(
				text_children,
				ui.text(item.subtext, {
					key = "menu-power-subtext:" .. item.id,
					color = if is_sel then "text.base" else "text.muted",
					font_size = 11,
					ellipsize = true,
				})
			)
		end

		local row_children: { ViewNode } = {
			ui.row({
				key = "menu-power-icon:" .. item.id,
				width = 20,
				align = "center",
				justify = "center",
			}, {
				ui.icon({
					name = item.icon,
					size = 16,
					color = icon_color,
				}),
			}),
			ui.col({
				key = "menu-power-text:" .. item.id,
				flex = 1,
				min_width = 0,
				gap = 2,
			}, text_children),
		}
		if is_sel and item.available then
			table.insert(
				row_children,
				ui.icon({
					key = "menu-power-enter:" .. item.id,
					name = "corner-down-left",
					size = 14,
					color = "text.strong",
				})
			)
		end

		table.insert(
			row_nodes,
			ui.row({
				key = "menu-power-row:" .. item.id,
				bg = if is_sel then "accent.bg" else "transparent",
				border_color = if is_sel and item.available
					then "border.focus"
					elseif is_sel then "text.muted"
					else "transparent",
				border_width = if is_sel then 2 else 0,
				radius = row_radius,
				padding = { v = 12, h = 12 },
				gap = 10,
				align = "center",
				opacity = if item.available then 1.0 else 0.45,
				on_press = press_action,
			}, row_children)
		)
	end

	local hint_row = ui.row({
		key = "menu-power-hint",
		align = "center",
		gap = 12,
	}, {
		render_keycap_hint("menu-power-hint-move", "↑↓", "Move", keycap_radius),
		render_keycap_hint("menu-power-hint-enter", "Enter", "Continue", keycap_radius),
	})
	local cancel_btn = render_outlined_button("menu-power-cancel-btn", "Cancel", "cancel", button_radius)

	local footer: ViewNode
	if narrow then
		footer = ui.col({
			key = "menu-power-footer",
			gap = 8,
			padding = { top = 2 },
		}, {
			ui.row({
				key = "menu-power-cancel-wrap",
				justify = "end",
				align = "center",
			}, { cancel_btn }),
			hint_row,
		})
	else
		footer = ui.row({
			key = "menu-power-footer",
			align = "center",
			justify = "space-between",
			gap = 8,
			padding = { top = 2 },
		}, { hint_row, cancel_btn })
	end

	return ui.col({
		key = "menu-dialog-power",
		width = width,
		padding = 4,
		gap = 12,
	}, {
		render_header("menu-power", "power", state.prompt, nil),
		ui.col({
			key = "menu-power-list",
			gap = 4,
		}, row_nodes),
		footer,
	})
end

function M.render_modal(state: DialogState, modal_ctx: any): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12

	if state.mode == "confirm" then
		return Confirm.render(state.confirm, modal_ctx, state.width)
	elseif state.mode == "power" then
		return render_power_mode(state, modal_ctx, corner_radius)
	elseif state.mode == "input" then
		return render_input_mode(state, modal_ctx, corner_radius)
	elseif state.mode == "keybindings" then
		return render_keybindings_mode(state, modal_ctx, corner_radius)
	end
	return render_select_mode(state, modal_ctx, corner_radius)
end

return M
