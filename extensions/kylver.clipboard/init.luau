--!strict
-- SPDX-License-Identifier: MIT

local View = require("./view")

type ClipboardItem = View.ClipboardItem
type ClipboardConfig = View.ClipboardConfig
type ClipboardState = View.ClipboardState

local MODAL_ID = "kylver.clipboard"
local TOPIC_CLEAR_DISARM = "clipboard.clear_disarm"
local CLEAR_DISARM_DELAY_MS = 5000
local PAGE_STEP = 6
local MAX_PREVIEW_CHARS = 110
local MAX_PREVIEW_SCAN_BYTES = 1024
local MAX_SEARCH_BLOB_BYTES = 4096
local MAX_FUZZY_SCAN_BYTES = 1024
local PINNED_SEARCH_BONUS = 25

local M = {}

-- UTF-8, Formatting & Sanitization Helpers

local function trim(s: string): string
	-- Avoid quadratic `^%s*(.-)%s*$` backtracking on multi-kilobyte clipboard entries.
	local leading = string.gsub(s, "^%s+", "")
	return (string.gsub(leading, "%s+$", ""))
end

local function is_blank(s: string): boolean
	return string.find(s, "%S") == nil
end

local function utf8_char_len(s: string): number
	local n = utf8.len(s)
	if n ~= nil then
		return n
	end
	return #s
end

local function utf8_byte_prefix(s: string, max_bytes: number): string
	if #s <= max_bytes then
		return s
	end
	if max_bytes <= 0 then
		return ""
	end
	-- Do not cut in the middle of a multi-byte UTF-8 sequence.
	local cut = max_bytes
	local next_b = string.byte(s, cut + 1)
	if next_b ~= nil and next_b >= 0x80 and next_b <= 0xBF then
		while cut > 1 do
			local b = string.byte(s, cut)
			if b ~= nil and b >= 0x80 and b <= 0xBF then
				cut -= 1
			else
				break
			end
		end
		cut -= 1
	end
	if cut <= 0 then
		return ""
	end
	return string.sub(s, 1, cut)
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
	local n = #text
	if n == 0 then
		return false
	end
	for i = 1, n do
		local b = string.byte(text, i)
		if b == nil or b < 0x20 or b == 0x7F then
			return false
		end
	end
	return true
end

local function format_relative_timestamp(raw: any): string
	if type(raw) == "number" then
		local secs = if raw > 1e12 then math.floor(raw / 1000) else math.floor(raw)
		local diff = math.max(0, os.time() - secs)
		if diff < 60 then
			return "just now"
		elseif diff < 3600 then
			return string.format("%dm ago", math.floor(diff / 60))
		elseif diff < 86400 then
			return string.format("%dh ago", math.floor(diff / 3600))
		else
			return string.format("%dd ago", math.floor(diff / 86400))
		end
	elseif type(raw) == "string" then
		return trim(raw)
	end
	return ""
end

local function basename(path: string): string
	local name = string.match(path, "([^/]+)$")
	return if name ~= nil and name ~= "" then name else path
end

local function mime_short_label(mime: string): string
	local lower = string.lower(trim(mime))
	if lower == "image/png" then
		return "PNG"
	elseif lower == "image/jpeg" or lower == "image/jpg" then
		return "JPEG"
	elseif lower == "image/webp" then
		return "WEBP"
	elseif lower == "image/gif" then
		return "GIF"
	elseif lower == "image/bmp" then
		return "BMP"
	elseif lower == "image/tiff" then
		return "TIFF"
	end
	local sub = string.match(lower, "^image/([%w%+%.%-]+)$")
	if sub ~= nil and sub ~= "" then
		return string.upper(sub)
	end
	return "Image"
end

local function build_text_preview(raw_text: string): string
	-- Slice before regex normalization so 60KB+ clipboard blobs stay O(1) to preview.
	local head = utf8_byte_prefix(raw_text, MAX_PREVIEW_SCAN_BYTES)
	local normalized = string.gsub(head, "\r\n", "\n")
	normalized = string.gsub(normalized, "\r", "\n")
	local lines: { string } = {}
	for line in string.gmatch(normalized, "[^\n]+") do
		local stripped = string.gsub(line, "[%z\1-\31\127]", " ")
		local cleaned = trim(string.gsub(stripped, "%s+", " "))
		if cleaned ~= "" then
			table.insert(lines, cleaned)
			if #lines >= 2 then
				break
			end
		end
	end
	if #lines == 0 then
		local stripped = string.gsub(normalized, "[%z\1-\31\127]", " ")
		return View.utf8_truncate(trim(string.gsub(stripped, "%s+", " ")), MAX_PREVIEW_CHARS)
	end
	local joined = table.concat(lines, " ↵ ")
	return View.utf8_truncate(joined, MAX_PREVIEW_CHARS)
end

local function normalize_config(raw: any, base: ClipboardConfig?): ClipboardConfig
	local cfg: any = if type(raw) == "table" then raw else {}
	local b: ClipboardConfig = base or {
		max_visible = 50,
		decode_max_px = 320,
	}
	local max_visible = if type(cfg.max_visible) == "number"
		then math.clamp(math.floor(cfg.max_visible + 0.5), 10, 200)
		else b.max_visible
	local decode_max_px = if type(cfg.decode_max_px) == "number"
		then math.clamp(math.floor(cfg.decode_max_px + 0.5), 128, 512)
		else b.decode_max_px
	return {
		max_visible = max_visible,
		decode_max_px = decode_max_px,
	}
end

local function normalize_entry(item: any, fallback_idx: number): ClipboardItem?
	if type(item) == "string" then
		local t = item
		if is_blank(t) then
			return nil
		end
		local char_count = utf8_char_len(t)
		local count_lbl = if char_count == 1 then "1 char" else (tostring(char_count) .. " chars")
		local search_src = utf8_byte_prefix(t, MAX_SEARCH_BLOB_BYTES)
		return {
			id = "text-" .. tostring(fallback_idx),
			entry_type = "text",
			text = t,
			path = "",
			mime = "text/plain",
			captured_at = "",
			pinned = false,
			width = nil,
			height = nil,
			size_bytes = nil,
			char_count = char_count,
			preview = build_text_preview(t),
			meta_label = count_lbl .. " · text/plain",
			search_blob = string.lower(search_src),
		}
	end

	if type(item) ~= "table" then
		return nil
	end

	local raw_kind = item.type or item.kind
	local raw_path = if type(item.path) == "string" then item.path else ""
	local raw_text = if type(item.text) == "string" then item.text else ""
	local kind: "text" | "image" = if raw_kind == "image"
			or (raw_kind == nil and raw_path ~= "" and raw_text == "")
		then "image"
		else "text"

	local id = if type(item.id) == "string" and item.id ~= ""
		then item.id
		else (kind .. "-" .. tostring(fallback_idx))
	local captured_at = format_relative_timestamp(item.capturedAt or item.captured_at or item.timestamp)
	local pinned = item.pinned == true

	if kind == "image" then
		local safe_path = View.sanitize_image_path(raw_path)
		if safe_path == nil then
			return nil
		end
		local mime = if type(item.mime) == "string" and trim(item.mime) ~= ""
			then trim(item.mime)
			else "image/png"
		local width = if type(item.width) == "number" and item.width > 0
			then math.floor(item.width)
			else nil
		local height = if type(item.height) == "number" and item.height > 0
			then math.floor(item.height)
			else nil
		local size_raw = item.size_bytes or item.file_size or item.bytes
		local size_bytes = if type(size_raw) == "number" and size_raw > 0 then size_raw else nil

		local fmt = mime_short_label(mime)
		local fname = basename(safe_path)
		local meta_parts: { string } = {}
		if width ~= nil and height ~= nil then
			table.insert(meta_parts, string.format("%d×%d", width, height))
		else
			table.insert(meta_parts, fmt)
		end
		local size_str = View.format_bytes(size_bytes)
		if size_str ~= "" then
			table.insert(meta_parts, size_str)
		end
		table.insert(meta_parts, mime)
		if captured_at ~= "" then
			table.insert(meta_parts, captured_at)
		end

		local preview_label = fmt .. " image · " .. fname
		local search_src = utf8_byte_prefix(
			"image " .. fmt .. " " .. mime .. " " .. fname,
			MAX_SEARCH_BLOB_BYTES
		)
		return {
			id = id,
			entry_type = "image",
			text = "",
			path = safe_path,
			mime = mime,
			captured_at = captured_at,
			pinned = pinned,
			width = width,
			height = height,
			size_bytes = size_bytes,
			char_count = 0,
			preview = preview_label,
			meta_label = table.concat(meta_parts, " · "),
			search_blob = string.lower(search_src),
		}
	end

	-- Text entry
	if is_blank(raw_text) then
		return nil
	end
	local mime = if type(item.mime) == "string" and trim(item.mime) ~= ""
		then trim(item.mime)
		else "text/plain"
	local char_count = utf8_char_len(raw_text)
	local count_lbl = if char_count == 1 then "1 char" else (tostring(char_count) .. " chars")
	local meta_parts: { string } = { count_lbl }
	if mime ~= "" then
		table.insert(meta_parts, mime)
	end
	if captured_at ~= "" then
		table.insert(meta_parts, captured_at)
	end
	local search_src = utf8_byte_prefix(raw_text, MAX_SEARCH_BLOB_BYTES)
	return {
		id = id,
		entry_type = "text",
		text = raw_text,
		path = "",
		mime = mime,
		captured_at = captured_at,
		pinned = pinned,
		width = nil,
		height = nil,
		size_bytes = nil,
		char_count = char_count,
		preview = build_text_preview(raw_text),
		meta_label = table.concat(meta_parts, " · "),
		search_blob = string.lower(search_src),
	}
end

local function normalize_entry_list(raw: any): { ClipboardItem }
	local out: { ClipboardItem } = {}
	if type(raw) ~= "table" then
		return out
	end
	local list: any = if type(raw.entries) == "table" then raw.entries else raw
	for i, item in ipairs(list) do
		local entry = normalize_entry(item, i)
		if entry ~= nil then
			table.insert(out, entry)
		end
	end
	return out
end

-- Fuzzy Search & Pinned-First Ranking

local function fuzzy_token_score(haystack: string, token: string): number?
	if token == "" then
		return nil
	end
	-- Exact full-string match ranks highest.
	if haystack == token then
		return 220
	end

	-- Direct contiguous substring match (prefix > word boundary > interior).
	local pos = string.find(haystack, token, 1, true)
	if pos ~= nil then
		if pos == 1 then
			return 160
		end
		local prev = string.byte(haystack, pos - 1)
		local is_boundary = prev == 32
			or prev == 10
			or prev == 9
			or prev == 47
			or prev == 45
			or prev == 95
			or prev == 46
		local base = if is_boundary then 140 else 100
		return base - math.min(pos, 40)
	end

	-- Ordered subsequence fuzzy match with gap penalty (bounded scan length).
	local t_len = #token
	local h_len = math.min(#haystack, MAX_FUZZY_SCAN_BYTES)
	if t_len > h_len then
		return nil
	end
	local h_idx = 1
	local first_pos = 0
	local last_pos = 0
	for t_idx = 1, t_len do
		local tb = string.byte(token, t_idx)
		local found = false
		while h_idx <= h_len do
			if string.byte(haystack, h_idx) == tb then
				if first_pos == 0 then
					first_pos = h_idx
				end
				last_pos = h_idx
				h_idx += 1
				found = true
				break
			end
			h_idx += 1
		end
		if not found then
			return nil
		end
	end
	local span = math.max(t_len, last_pos - first_pos + 1)
	local gaps = span - t_len
	return math.max(1, 40 - math.min(gaps, 39))
end

local function fuzzy_score(haystack: string, tokens: { string }): number?
	local total = 0
	for _, tok in ipairs(tokens) do
		local s = fuzzy_token_score(haystack, tok)
		if s == nil then
			return nil
		end
		total += s
	end
	return total
end

local function selected_entry_id(state: ClipboardState): string?
	if state.selected >= 1 and state.selected <= #state.filtered then
		local cur = state.filtered[state.selected]
		if cur ~= nil then
			return cur.id
		end
	end
	return nil
end

type ScoredItem = { entry: ClipboardItem, score: number, order: number }

local function rebuild_filtered(state: ClipboardState, keep_id: string?)
	local q = string.lower(trim(state.query))
	local tokens: { string } = {}
	if q ~= "" then
		for tok in string.gmatch(q, "%S+") do
			table.insert(tokens, tok)
		end
	end

	local out: { ClipboardItem } = {}
	if #tokens == 0 then
		-- Preserve pinned-first ordering stably when query is empty.
		for _, entry in ipairs(state.entries) do
			if entry.pinned then
				table.insert(out, entry)
			end
		end
		for _, entry in ipairs(state.entries) do
			if not entry.pinned then
				table.insert(out, entry)
			end
		end
	else
		local scored: { ScoredItem } = {}
		for idx, entry in ipairs(state.entries) do
			local sc = fuzzy_score(entry.search_blob, tokens)
			if sc ~= nil then
				local total_score = sc + (if entry.pinned then PINNED_SEARCH_BONUS else 0)
				table.insert(scored, { entry = entry, score = total_score, order = idx })
			end
		end
		table.sort(scored, function(a: ScoredItem, b: ScoredItem): boolean
			if a.score ~= b.score then
				return a.score > b.score
			end
			if a.entry.pinned ~= b.entry.pinned then
				return a.entry.pinned
			end
			return a.order < b.order
		end)
		for _, item in ipairs(scored) do
			table.insert(out, item.entry)
		end
	end

	state.filtered = out
	if #out == 0 then
		state.selected = 0
		return
	end

	if keep_id ~= nil and keep_id ~= "" then
		for idx, entry in ipairs(out) do
			if entry.id == keep_id then
				state.selected = idx
				return
			end
		end
	end

	if state.selected < 1 then
		state.selected = 1
	elseif state.selected > #out then
		state.selected = #out
	end
end

-- Disarm Timer & Clipboard Mutations

local function host_call_succeeded(ok: boolean, res: any): boolean
	if not ok then
		return false
	end
	if res == false then
		return false
	end
	if type(res) == "table" and (res :: any).ok == false then
		return false
	end
	return true
end

local function cancel_clear_timer(state: ClipboardState)
	state.clear_timer_gen += 1
	if state.clear_timer_id ~= nil then
		pcall(shell.timer.cancel, state.clear_timer_id)
		state.clear_timer_id = nil
	end
end

local function disarm_clear(state: ClipboardState)
	cancel_clear_timer(state)
	state.clear_confirm = false
	state.clear_include_pinned = false
end

local function arm_clear(state: ClipboardState, include_pinned: boolean)
	cancel_clear_timer(state)
	state.clear_confirm = true
	state.clear_include_pinned = include_pinned
	local ok_timer, tid = pcall(shell.timer.after_ms, CLEAR_DISARM_DELAY_MS, TOPIC_CLEAR_DISARM, nil)
	if ok_timer and type(tid) == "string" and tid ~= "" then
		state.clear_timer_id = tid
		state.clear_timer_active_gen = state.clear_timer_gen
	end
end

local function refresh_entries(state: ClipboardState, keep_id: string?)
	local ok, raw = pcall(shell.clipboard.list)
	if ok then
		state.entries = normalize_entry_list(raw)
	else
		state.entries = {}
	end
	if #state.entries == 0 then
		disarm_clear(state)
	end
	rebuild_filtered(state, keep_id)
end

local function paste_and_close(state: ClipboardState, index: number)
	if not state.opened or index < 1 or index > #state.filtered then
		return
	end
	local entry = state.filtered[index]
	if entry == nil then
		return
	end

	disarm_clear(state)
	state.opened = false
	pcall(shell.clipboard.paste_entry, entry.id)
	pcall(shell.ui.close_modal, MODAL_ID, "apply")
end

local function copy_only(state: ClipboardState, index: number)
	if not state.opened or index < 1 or index > #state.filtered then
		return
	end
	local entry = state.filtered[index]
	if entry == nil then
		return
	end

	disarm_clear(state)
	pcall(shell.clipboard.copy_entry, entry.id)
end

local function set_local_pin_state(state: ClipboardState, id: string, pinned: boolean)
	for _, entry in ipairs(state.entries) do
		if entry.id == id then
			entry.pinned = pinned
			break
		end
	end
end

local function toggle_pin_by_id(state: ClipboardState, id: string): boolean?
	if id == "" then
		return nil
	end
	disarm_clear(state)
	local ok, res = pcall(shell.clipboard.toggle_pin, id)
	if not ok then
		return nil
	end
	if type(res) == "table" and (res :: any).ok == false then
		return nil
	end

	local next_pinned: boolean? = nil
	if type(res) == "boolean" then
		next_pinned = res
	elseif type(res) == "table" and type((res :: any).pinned) == "boolean" then
		next_pinned = (res :: any).pinned
	end

	for _, entry in ipairs(state.entries) do
		if entry.id == id then
			local resolved = if next_pinned ~= nil then next_pinned else (not entry.pinned)
			entry.pinned = resolved
			next_pinned = resolved
			break
		end
	end
	rebuild_filtered(state, id)
	return next_pinned
end

local function delete_entry_by_id(state: ClipboardState, id: string): boolean
	if id == "" then
		return false
	end
	disarm_clear(state)
	local ok, res = pcall(shell.clipboard.delete, id)
	if not host_call_succeeded(ok, res) then
		return false
	end

	local next_entries: { ClipboardItem } = {}
	for _, entry in ipairs(state.entries) do
		if entry.id ~= id then
			table.insert(next_entries, entry)
		end
	end
	state.entries = next_entries
	rebuild_filtered(state, nil)
	return true
end

local function count_pinned(entries: { ClipboardItem }): number
	local n = 0
	for _, entry in ipairs(entries) do
		if entry.pinned then
			n += 1
		end
	end
	return n
end

local function confirm_clear(state: ClipboardState, include_pinned: boolean): boolean
	disarm_clear(state)
	if state.opened and not include_pinned and count_pinned(state.entries) >= #state.entries then
		return true
	end
	local ok, res = pcall(shell.clipboard.clear, include_pinned)
	if not host_call_succeeded(ok, res) then
		return false
	end

	if include_pinned then
		state.entries = {}
		state.filtered = {}
		state.selected = 0
	else
		local retained: { ClipboardItem } = {}
		for _, entry in ipairs(state.entries) do
			if entry.pinned then
				table.insert(retained, entry)
			end
		end
		state.entries = retained
		rebuild_filtered(state, nil)
	end
	return true
end

local function trigger_clear(state: ClipboardState, include_pinned: boolean)
	if #state.entries == 0 then
		disarm_clear(state)
		return
	end
	if state.clear_confirm then
		local wipe_pinned = include_pinned or state.clear_include_pinned
		confirm_clear(state, wipe_pinned)
	else
		arm_clear(state, include_pinned)
	end
end

local function release_state(state: ClipboardState)
	disarm_clear(state)
	state.opened = false
	state.query = ""
	state.selected = 0
	state.entries = {}
	state.filtered = {}
end

-- Lifecycle Hooks

function M.init(ctx: any): ClipboardState
	pcall(shell.clipboard.on_change, nil)
	pcall(shell.on, TOPIC_CLEAR_DISARM, nil)
	pcall(shell.ipc.register, MODAL_ID, nil)
	pcall(shell.ipc.register, "clipboard", nil)
	local cfg = normalize_config(if type(ctx) == "table" then ctx.config else nil, nil)
	return {
		config = cfg,
		entries = {},
		filtered = {},
		query = "",
		selected = 0,
		clear_confirm = false,
		clear_include_pinned = false,
		clear_timer_id = nil,
		clear_timer_gen = 0,
		clear_timer_active_gen = 0,
		opened = false,
	}
end

function M.destroy(state: ClipboardState)
	release_state(state)
end

function M.on_config_changed(state: ClipboardState, new_config: any)
	state.config = normalize_config(new_config, state.config)
end

function M.on_open(state: ClipboardState, args: any, _modal_ctx: any): any
	disarm_clear(state)
	local tbl: any = if type(args) == "table" then args else {}
	state.query = if type(tbl.query) == "string" then tbl.query else ""
	state.selected = 1
	state.opened = true

	refresh_entries(state, nil)
	return { cancel = false }
end

function M.on_close(state: ClipboardState, _reason: string)
	release_state(state)
end

function M.on_event(state: ClipboardState, topic: string, payload: any): boolean
	if topic == TOPIC_CLEAR_DISARM then
		if not state.opened or not state.clear_confirm or state.clear_timer_id == nil then
			return false
		end
		if state.clear_timer_gen ~= state.clear_timer_active_gen then
			return false
		end
		if
			type(payload) == "table"
			and type(payload.timer_id) == "string"
			and payload.timer_id ~= state.clear_timer_id
		then
			return false
		end
		state.clear_timer_id = nil
		state.clear_timer_gen += 1
		state.clear_confirm = false
		state.clear_include_pinned = false
		return true
	end

	if topic ~= "clipboard.changed" then
		return false
	end

	-- Zero background allocations or redraws while modal is closed.
	if not state.opened then
		return false
	end

	local prev_id = selected_entry_id(state)
	if type(payload) == "table" then
		state.entries = normalize_entry_list(payload)
	else
		local ok, raw = pcall(shell.clipboard.list)
		if ok then
			state.entries = normalize_entry_list(raw)
		end
	end
	if #state.entries == 0 then
		disarm_clear(state)
	end
	rebuild_filtered(state, prev_id)
	return true
end

local function handle_key(state: ClipboardState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end
	local key = if type(ev.key) == "string" then ev.key else ""
	local key_lower = string.lower(key)
	local text = if type(ev.text) == "string" then ev.text else nil
	local shift = ev.shift == true
	local ctrl = ev.ctrl == true
	local alt = ev.alt == true
	local super_mod = (ev.super == true) or (ev.meta == true)

	if key == "Escape" or key == "Esc" then
		if state.clear_confirm then
			disarm_clear(state)
			return true
		end
		if state.query ~= "" then
			state.query = ""
			state.selected = 1
			rebuild_filtered(state, nil)
			return true
		end
		disarm_clear(state)
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
		return true
	end

	local count = #state.filtered

	if
		key == "Up"
		or key == "ArrowUp"
		or (ctrl and not alt and not super_mod and key_lower == "k")
	then
		disarm_clear(state)
		if count > 0 then
			state.selected = math.max(1, state.selected - 1)
		end
		return true
	elseif
		key == "Down"
		or key == "ArrowDown"
		or (ctrl and not alt and not super_mod and (key_lower == "j" or key_lower == "n"))
	then
		disarm_clear(state)
		if count > 0 then
			state.selected = math.min(count, state.selected + 1)
		end
		return true
	elseif key == "PageUp" then
		disarm_clear(state)
		if count > 0 then
			state.selected = math.max(1, state.selected - PAGE_STEP)
		end
		return true
	elseif key == "PageDown" then
		disarm_clear(state)
		if count > 0 then
			state.selected = math.min(count, state.selected + PAGE_STEP)
		end
		return true
	elseif key == "Home" then
		disarm_clear(state)
		if count > 0 then
			state.selected = 1
		end
		return true
	elseif key == "End" then
		disarm_clear(state)
		if count > 0 then
			state.selected = count
		end
		return true
	elseif ctrl and not alt and not super_mod and key_lower == "p" then
		disarm_clear(state)
		if count > 0 and state.selected >= 1 and state.selected <= count then
			toggle_pin_by_id(state, state.filtered[state.selected].id)
		end
		return true
	elseif key == "Enter" or key == "Return" or key == "KP_Enter" then
		if state.clear_confirm then
			confirm_clear(state, state.clear_include_pinned)
		elseif count > 0 and state.selected >= 1 and state.selected <= count then
			paste_and_close(state, state.selected)
		end
		return true
	elseif
		key == "Delete"
		or key == "KP_Delete"
		or (ctrl and not alt and not super_mod and key_lower == "d")
	then
		if shift and (key == "Delete" or key == "KP_Delete") then
			trigger_clear(state, true)
		elseif count > 0 and state.selected >= 1 and state.selected <= count then
			delete_entry_by_id(state, state.filtered[state.selected].id)
		end
		return true
	elseif key == "Backspace" then
		disarm_clear(state)
		if state.query ~= "" then
			state.query = pop_utf8_char(state.query)
			state.selected = 1
			rebuild_filtered(state, nil)
		end
		return true
	elseif ctrl and not alt and not super_mod and key_lower == "u" then
		disarm_clear(state)
		if state.query ~= "" then
			state.query = ""
			state.selected = 1
			rebuild_filtered(state, nil)
		end
		return true
	end

	if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
		disarm_clear(state)
		state.query = state.query .. text
		state.selected = 1
		rebuild_filtered(state, nil)
		return true
	end

	return false
end

-- Reveal the post-filter row on keyboard input, without overriding native wheel scrolling.
function M.on_key(state: ClipboardState, ev: any): (boolean, string?)
	local handled = handle_key(state, ev)
	local selected = state.filtered[state.selected]
	if handled and state.opened and selected ~= nil then
		return true, View.row_key(state.selected, selected.id)
	end
	return handled, nil
end

function M.on_action(state: ClipboardState, action_id: string, payload: any)
	if action_id == "select_entry" or action_id == "paste_entry" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.floor(payload.index)
			if idx >= 1 and idx <= #state.filtered then
				state.selected = idx
				paste_and_close(state, idx)
			end
		elseif type(payload) == "table" and type(payload.id) == "string" and payload.id ~= "" then
			for idx, entry in ipairs(state.filtered) do
				if entry.id == payload.id then
					state.selected = idx
					paste_and_close(state, idx)
					break
				end
			end
		elseif state.selected >= 1 and state.selected <= #state.filtered then
			paste_and_close(state, state.selected)
		end
	elseif action_id == "copy_selected" or action_id == "copy_entry" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.floor(payload.index)
			if idx >= 1 and idx <= #state.filtered then
				state.selected = idx
				copy_only(state, idx)
			end
		elseif type(payload) == "table" and type(payload.id) == "string" and payload.id ~= "" then
			for idx, entry in ipairs(state.filtered) do
				if entry.id == payload.id then
					state.selected = idx
					copy_only(state, idx)
					break
				end
			end
		elseif state.selected >= 1 and state.selected <= #state.filtered then
			copy_only(state, state.selected)
		end
	elseif action_id == "focus_entry" then
		disarm_clear(state)
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.floor(payload.index)
			if idx >= 1 and idx <= #state.filtered then
				state.selected = idx
			end
		end
	elseif action_id == "toggle_pin" then
		if type(payload) == "table" then
			if type(payload.id) == "string" and payload.id ~= "" then
				toggle_pin_by_id(state, payload.id)
			elseif type(payload.index) == "number" then
				local idx = math.floor(payload.index)
				if idx >= 1 and idx <= #state.filtered then
					toggle_pin_by_id(state, state.filtered[idx].id)
				end
			end
		elseif state.selected >= 1 and state.selected <= #state.filtered then
			toggle_pin_by_id(state, state.filtered[state.selected].id)
		end
	elseif action_id == "delete_entry" then
		if type(payload) == "table" then
			if type(payload.id) == "string" and payload.id ~= "" then
				delete_entry_by_id(state, payload.id)
			elseif type(payload.index) == "number" then
				local idx = math.floor(payload.index)
				if idx >= 1 and idx <= #state.filtered then
					delete_entry_by_id(state, state.filtered[idx].id)
				end
			end
		elseif state.selected >= 1 and state.selected <= #state.filtered then
			delete_entry_by_id(state, state.filtered[state.selected].id)
		end
	elseif action_id == "clear" then
		local include_pinned = type(payload) == "table"
			and (payload.include_pinned == true or payload.shift == true)
		trigger_clear(state, include_pinned)
	elseif action_id == "clear_all" then
		trigger_clear(state, true)
	elseif action_id == "cancel_clear" then
		disarm_clear(state)
	elseif action_id == "clear_query" then
		disarm_clear(state)
		state.query = ""
		state.selected = 1
		rebuild_filtered(state, nil)
	elseif action_id == "close" then
		disarm_clear(state)
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
	elseif action_id == "toggle_modal" then
		pcall(shell.ui.toggle_modal, MODAL_ID, nil, nil)
	elseif action_id == "list_wheel" then
		disarm_clear(state)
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
			if delta < 0 then
				state.selected = math.min(#state.filtered, state.selected + 1)
			elseif delta > 0 then
				state.selected = math.max(1, state.selected - 1)
			end
		end
	end
end

function M.render_bar(state: ClipboardState, monitor_ctx: any): ViewNode
	return View.render_bar(state, monitor_ctx)
end

function M.render_modal(state: ClipboardState, modal_ctx: any): ViewNode
	return View.render_modal(state, modal_ctx)
end

function M.on_ipc(state: ClipboardState, action: string, args: any): any
	local arg_list: any = if type(args) == "table" then args else {}

	if action == "ping" then
		return "ok"
	elseif action == "status" or action == "state" then
		local cur: ClipboardItem? = if state.selected >= 1 and state.selected <= #state.filtered
			then state.filtered[state.selected]
			else nil
		return {
			opened = state.opened,
			count = #state.entries,
			filtered = #state.filtered,
			pinned_count = count_pinned(state.entries),
			query = state.query,
			selected = state.selected,
			selected_id = if cur ~= nil then cur.id else nil,
			selected_type = if cur ~= nil then cur.entry_type else nil,
			selected_pinned = if cur ~= nil then cur.pinned else nil,
			clear_confirm = state.clear_confirm,
			clear_include_pinned = state.clear_include_pinned,
			max_visible = state.config.max_visible,
			decode_max_px = state.config.decode_max_px,
		}
	elseif action == "open" then
		local open_args = if type(arg_list[1]) == "table" then arg_list[1] else nil
		pcall(shell.ui.open_modal, MODAL_ID, open_args, nil)
		return { ok = true }
	elseif action == "close" then
		disarm_clear(state)
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "ipc")
		return { ok = true }
	elseif action == "toggle" then
		local open_args = if type(arg_list[1]) == "table" then arg_list[1] else nil
		pcall(shell.ui.toggle_modal, MODAL_ID, open_args, nil)
		return { ok = true }
	elseif action == "pin" then
		local id = arg_list[1]
		if type(id) ~= "string" or trim(id) == "" then
			return { ok = false, error = "pin requires entry id" }
		end
		local ok, res = pcall(shell.clipboard.pin, id)
		local succeeded = host_call_succeeded(ok, res)
		if succeeded and state.opened then
			set_local_pin_state(state, id, true)
			rebuild_filtered(state, selected_entry_id(state))
		end
		return { ok = succeeded, id = id, pinned = true }
	elseif action == "unpin" then
		local id = arg_list[1]
		if type(id) ~= "string" or trim(id) == "" then
			return { ok = false, error = "unpin requires entry id" }
		end
		local ok, res = pcall(shell.clipboard.unpin, id)
		local succeeded = host_call_succeeded(ok, res)
		if succeeded and state.opened then
			set_local_pin_state(state, id, false)
			rebuild_filtered(state, selected_entry_id(state))
		end
		return { ok = succeeded, id = id, pinned = false }
	elseif action == "toggle_pin" then
		local id = arg_list[1]
		if type(id) ~= "string" or trim(id) == "" then
			return { ok = false, error = "toggle_pin requires entry id" }
		end
		local new_pinned = toggle_pin_by_id(state, id)
		return { ok = new_pinned ~= nil, id = id, pinned = new_pinned }
	elseif action == "delete" then
		local id = arg_list[1]
		if type(id) ~= "string" or trim(id) == "" then
			return { ok = false, error = "delete requires entry id" }
		end
		local ok = delete_entry_by_id(state, id)
		return { ok = ok, id = id }
	elseif action == "clear" then
		local first = arg_list[1]
		local include_pinned = first == true
			or first == "all"
			or first == "--all"
			or (type(first) == "table" and (first :: any).include_pinned == true)
		local ok = confirm_clear(state, include_pinned)
		return { ok = ok, include_pinned = include_pinned }
	end

	return { ok = false, error = "unknown action '" .. action .. "'" }
end

return M
