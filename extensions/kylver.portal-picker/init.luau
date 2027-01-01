--!strict
-- SPDX-License-Identifier: MIT

local MODAL_ID = "kylver.portal-picker"
local BODY_PAD_V = 12
local BODY_PAD_H = 16
local CHROME_PAD_V = 10
local CHROME_PAD_H = 16
local GRID_COLUMNS = 2
local GRID_GAP = 12
local SECTION_GAP = 12
local CARD_PAD = 8
local SUMMARY_PAD_V = 6
local SUMMARY_PAD_H = 8
local SUMMARY_BORDER = 1
local SUMMARY_ROW_GAP = 4
local SUMMARY_ROW_PAD_V = 2
local SUMMARY_ROW_PAD_H = 6
local SUMMARY_ROW_BORDER = 1
local SUMMARY_ITEM_GAP = 6
local SUMMARY_ICON_SIZE = 13
local SUMMARY_REMOVE_SIZE = 20
local SUMMARY_CHROME_V = 2 * SUMMARY_PAD_V + 2 * SUMMARY_BORDER
local SUMMARY_CHROME_H = 2 * SUMMARY_PAD_H + 2 * SUMMARY_BORDER
local SUMMARY_ROW_CHROME_V = 2 * SUMMARY_ROW_PAD_V + 2 * SUMMARY_ROW_BORDER
local SUMMARY_ROW_CHROME_H = 2 * SUMMARY_ROW_PAD_H + 2 * SUMMARY_ROW_BORDER

export type PortalCandidateItem = {
	id: string,
	kind: "monitor" | "window",
	title: string,
	subtitle: string,
	app_id: string?,
	width: number,
	height: number,
	thumbnail_path: string?,
	icon_name: string?,
	icon_path: string?,
}

export type WallpaperPreviewItem = {
	target: "background" | "lockscreen" | "both",
	filename: string,
	preview_path: string?,
	width: number,
	height: number,
}

export type ShortcutApprovalItem = {
	id: string,
	description: string,
	trigger: string,
	preferred_trigger: string?,
	enabled: boolean,
	conflict: string?,
	server_conflict: string?,
	initial_trigger: string?,
}

local DEVICE_KEYBOARD = 1
local DEVICE_POINTER = 2
local DEVICE_TOUCH = 4
local DEVICE_ALL_MASK = 7
local DEVICE_IC_MASK = 3
local MAX_DISPLAY_APP_ID_BYTES = 256

export type PortalPickerState = {
	opened: boolean,
	resolved: boolean,
	request_id: string,
	app_id: string,
	mode: "screen-cast" | "wallpaper-preview" | "global-shortcuts" | "remote-desktop" | "input-capture",
	allow_monitors: boolean,
	allow_windows: boolean,
	multiple: boolean,
	allow_persist: boolean,
	cursor_mode: number,
	candidates: { PortalCandidateItem },
	wallpaper: WallpaperPreviewItem?,
	wallpaper_focus: "apply" | "cancel",
	shortcuts_configure_only: boolean,
	shortcut_items: { ShortcutApprovalItem },
	capturing_shortcut_index: number,
	rd_requested_devices: number,
	rd_granted_devices: number,
	rd_has_screencast: boolean,
	rd_device_focus_index: number,
	ic_release_chord: string,
	active_tab: "monitor" | "window",
	focused_index: number,
	selected_ids: { string },
	persist: boolean,
}

local M = {}

-- Parsing & Selection Helpers

local function trim(s: string): string
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function parse_candidates(raw: { PortalCandidate }?): { PortalCandidateItem }
	local out: { PortalCandidateItem } = {}
	if type(raw) ~= "table" then
		return out
	end
	local seen: { [string]: boolean } = {}
	for _, item in ipairs(raw) do
		if type(item) == "table" and type(item.id) == "string" and item.id ~= "" and not seen[item.id] then
			seen[item.id] = true
			local raw_kind = if type(item.kind) == "string" then string.lower(item.kind) else "monitor"
			local kind: "monitor" | "window" = if raw_kind == "window" then "window" else "monitor"
			local thumb = if type(item.thumbnail_path) == "string" and trim(item.thumbnail_path) ~= ""
				then trim(item.thumbnail_path)
				else nil
			local app_id = if type(item.app_id) == "string" and trim(item.app_id) ~= ""
				then trim(item.app_id)
				else nil
			local icon_name = if type(item.icon_name) == "string" and trim(item.icon_name) ~= ""
				then trim(item.icon_name)
				else nil
			local icon_path = if type(item.icon_path) == "string" and trim(item.icon_path) ~= ""
				then trim(item.icon_path)
				else nil
			table.insert(out, {
				id = item.id,
				kind = kind,
				title = if type(item.title) == "string" and trim(item.title) ~= "" then trim(item.title) else item.id,
				subtitle = if type(item.subtitle) == "string" then trim(item.subtitle) else "",
				app_id = app_id,
				width = if type(item.width) == "number" and item.width > 0 then math.floor(item.width) else 0,
				height = if type(item.height) == "number" and item.height > 0 then math.floor(item.height) else 0,
				thumbnail_path = thumb,
				icon_name = icon_name,
				icon_path = icon_path,
			})
		end
	end
	return out
end

local function permitted(state: PortalPickerState, cand: PortalCandidateItem): boolean
	return if cand.kind == "monitor" then state.allow_monitors else state.allow_windows
end

local function visible_candidates(state: PortalPickerState): { PortalCandidateItem }
	local out: { PortalCandidateItem } = {}
	for _, cand in ipairs(state.candidates) do
		if cand.kind == state.active_tab and permitted(state, cand) then
			table.insert(out, cand)
		end
	end
	return out
end

-- A refresh can remove a source, revoke a kind or force a tab change.
local function reconcile_selection(state: PortalPickerState)
	local allowed: { [string]: boolean } = {}
	for _, cand in ipairs(state.candidates) do
		allowed[cand.id] = permitted(state, cand) and (state.multiple or cand.kind == state.active_tab)
	end
	local kept: { string } = {}
	for _, id in ipairs(state.selected_ids) do
		if allowed[id] then
			table.insert(kept, id)
		end
	end
	state.selected_ids = kept
end

local function clamp_focus(state: PortalPickerState, count: number)
	state.focused_index = if count == 0 then 0 else math.clamp(state.focused_index, 1, count)
end

local function is_selected(state: PortalPickerState, id: string): boolean
	for _, sid in ipairs(state.selected_ids) do
		if sid == id then
			return true
		end
	end
	return false
end

local function remove_selection(state: PortalPickerState, id: string)
	if id == "" then
		return
	end
	for i, sid in ipairs(state.selected_ids) do
		if sid == id then
			table.remove(state.selected_ids, i)
			return
		end
	end
end

local function toggle_selection(state: PortalPickerState, id: string)
	if id == "" then
		return
	end
	if state.multiple then
		if is_selected(state, id) then
			remove_selection(state, id)
		else
			table.insert(state.selected_ids, id)
		end
	else
		if #state.selected_ids == 1 and state.selected_ids[1] == id then
			state.selected_ids = {}
		else
			state.selected_ids = { id }
		end
	end
end

local function select_single(state: PortalPickerState, id: string)
	if id == "" then
		return
	end
	if state.multiple then
		toggle_selection(state, id)
	else
		state.selected_ids = { id }
	end
end

local function count_by_kind(candidates: { PortalCandidateItem }, kind: "monitor" | "window"): number
	local count = 0
	for _, cand in ipairs(candidates) do
		if cand.kind == kind then
			count += 1
		end
	end
	return count
end

local function fetch_active_request(): any
	local ok, res = pcall(shell.portal.active)
	if ok and type(res) == "table" and type(res.request_id) == "string" and res.request_id ~= "" then
		return res
	end
	return nil
end

local function parse_wallpaper_preview(raw: any): WallpaperPreviewItem?
	if type(raw) ~= "table" then
		return nil
	end
	local raw_target = if type(raw.target) == "string" then string.lower(trim(raw.target)) else "both"
	local target: "background" | "lockscreen" | "both" = if raw_target == "background"
		then "background"
		elseif raw_target == "lockscreen" then "lockscreen"
		else "both"
	local filename = if type(raw.filename) == "string" and trim(raw.filename) ~= ""
		then trim(raw.filename)
		else "Selected image"
	local preview_path = if type(raw.preview_path) == "string" and trim(raw.preview_path) ~= ""
		then trim(raw.preview_path)
		else nil
	local width = if type(raw.width) == "number" and raw.width > 0 then math.floor(raw.width) else 0
	local height = if type(raw.height) == "number" and raw.height > 0 then math.floor(raw.height) else 0
	return {
		target = target,
		filename = filename,
		preview_path = preview_path,
		width = width,
		height = height,
	}
end

local function wallpaper_target_label(target: "background" | "lockscreen" | "both"): string
	if target == "background" then
		return "Desktop background"
	elseif target == "lockscreen" then
		return "Lock screen"
	end
	return "Desktop & lock screen"
end

local function parse_shortcut_items(raw: any): (boolean, { ShortcutApprovalItem })
	if type(raw) ~= "table" then
		return false, {}
	end
	local configure_only = raw.configure_only == true
	local items_raw = if type(raw.items) == "table" then raw.items else {}
	local out: { ShortcutApprovalItem } = {}
	local seen: { [string]: boolean } = {}
	for _, entry in ipairs(items_raw) do
		local raw_entry: any = entry
		if type(raw_entry) == "table" and type(raw_entry.id) == "string" then
			local id = trim(raw_entry.id)
			if id ~= "" and not seen[id] then
				seen[id] = true
				local desc = if type(raw_entry.description) == "string" and trim(raw_entry.description) ~= ""
					then trim(raw_entry.description)
					else id
				local trig = if type(raw_entry.trigger) == "string" then trim(raw_entry.trigger) else ""
				local pref = if type(raw_entry.preferred_trigger) == "string" and trim(raw_entry.preferred_trigger) ~= ""
					then trim(raw_entry.preferred_trigger)
					else nil
				local conflict = if type(raw_entry.conflict) == "string" and trim(raw_entry.conflict) ~= ""
					then trim(raw_entry.conflict)
					else nil
				table.insert(out, {
					id = id,
					description = desc,
					trigger = trig,
					preferred_trigger = pref,
					enabled = raw_entry.enabled ~= false,
					conflict = conflict,
					server_conflict = conflict,
					initial_trigger = trig,
				})
			end
		end
	end
	return configure_only, out
end

local function sanitize_display_text(raw: string, max_bytes: number): string
	local stripped = string.gsub(raw, "[%c]", "")
	stripped = string.gsub(stripped, "\226\128[\139-\143\168-\174]", "")
	stripped = string.gsub(stripped, "\226\129[\160-\169]", "")
	stripped = string.gsub(stripped, "\239\187\191", "")
	stripped = trim(stripped)
	if #stripped > max_bytes then
		local cutoff = max_bytes
		while cutoff > 0 do
			local next_byte = string.byte(stripped, cutoff + 1)
			if next_byte == nil or next_byte < 0x80 or next_byte > 0xBF then
				break
			end
			cutoff -= 1
		end
		return string.sub(stripped, 1, cutoff)
	end
	return stripped
end

local function recompute_shortcut_conflicts(state: PortalPickerState)
	local counts: { [string]: number } = {}
	for _, item in ipairs(state.shortcut_items) do
		local norm = string.upper(trim(item.trigger))
		if item.enabled and norm ~= "" then
			counts[norm] = (counts[norm] or 0) + 1
		end
	end
	for _, item in ipairs(state.shortcut_items) do
		local norm = string.upper(trim(item.trigger))
		if item.enabled and norm ~= "" and (counts[norm] or 0) > 1 then
			item.conflict = "another shortcut in this dialog"
		elseif item.server_conflict ~= nil and trim(item.trigger) == trim(item.initial_trigger or "") then
			item.conflict = item.server_conflict
		else
			item.conflict = nil
		end
	end
end

local function requested_device_bits(state: PortalPickerState): { number }
	local out: { number } = {}
	local mask = if state.mode == "input-capture" then DEVICE_IC_MASK else DEVICE_ALL_MASK
	local req = bit32.band(state.rd_requested_devices, mask)
	if bit32.band(req, DEVICE_KEYBOARD) ~= 0 then
		table.insert(out, DEVICE_KEYBOARD)
	end
	if bit32.band(req, DEVICE_POINTER) ~= 0 then
		table.insert(out, DEVICE_POINTER)
	end
	if bit32.band(req, DEVICE_TOUCH) ~= 0 then
		table.insert(out, DEVICE_TOUCH)
	end
	return out
end

local function json_escape_string(s: string): string
	local escaped = string.gsub(s, "\\", "\\\\")
	escaped = string.gsub(escaped, "\"", "\\\"")
	escaped = string.gsub(escaped, "\n", "\\n")
	escaped = string.gsub(escaped, "\r", "\\r")
	escaped = string.gsub(escaped, "\t", "\\t")
	return "\"" .. escaped .. "\""
end

local function encode_shortcut_decisions(items: { ShortcutApprovalItem }): string
	local parts: { string } = {}
	for _, item in ipairs(items) do
		local enabled_str = if item.enabled then "true" else "false"
		table.insert(
			parts,
			"{\"id\":"
				.. json_escape_string(item.id)
				.. ",\"trigger\":"
				.. json_escape_string(trim(item.trigger))
				.. ",\"enabled\":"
				.. enabled_str
				.. "}"
		)
	end
	return "[" .. table.concat(parts, ",") .. "]"
end

local function encode_remote_desktop_decision(device_types: number, selected_ids: { string }): string
	local id_parts: { string } = {}
	for _, id in ipairs(selected_ids) do
		table.insert(id_parts, json_escape_string(id))
	end
	return "{\"device_types\":"
		.. tostring(math.floor(device_types))
		.. ",\"selected_ids\":["
		.. table.concat(id_parts, ",")
		.. "]}"
end

local function encode_input_capture_decision(capabilities: number): string
	return "{\"capabilities\":" .. tostring(math.floor(capabilities)) .. "}"
end

local function can_confirm_remote_desktop(state: PortalPickerState): boolean
	if state.request_id == "" then
		return false
	end
	if state.mode == "input-capture" then
		return state.rd_granted_devices > 0
	end
	if state.rd_has_screencast then
		return #state.selected_ids >= 1
	end
	return state.rd_granted_devices > 0
end

local function is_modifier_only_key(key: string): boolean
	return key == "Shift"
		or key == "Shift_L"
		or key == "Shift_R"
		or key == "Control"
		or key == "Control_L"
		or key == "Control_R"
		or key == "Alt"
		or key == "Alt_L"
		or key == "Alt_R"
		or key == "Super"
		or key == "Super_L"
		or key == "Super_R"
		or key == "Meta"
		or key == "Meta_L"
		or key == "Meta_R"
end

local KEY_NAME_MAP: { [string]: string? } = {
	ArrowUp = "Up",
	ArrowDown = "Down",
	ArrowLeft = "Left",
	ArrowRight = "Right",
	PageUp = "Prior",
	PageDown = "Next",
	Enter = "Return",
	Backspace = "BackSpace",
	Delete = "Delete",
	Escape = "Escape",
	Tab = "Tab",
	Home = "Home",
	End = "End",
	Space = "space",
	[" "] = "space",
}

local function normalize_captured_key(raw: string): string?
	local mapped = KEY_NAME_MAP[raw]
	if mapped ~= nil then
		return mapped
	end
	local cmd_char = string.match(raw, "^Command%('(.)'%)$")
	if cmd_char ~= nil then
		return string.lower(cmd_char)
	end
	local ch_str = string.match(raw, "^Character%(\"(.)\"%)$")
	if ch_str ~= nil then
		return ch_str
	end
	local fn_num = string.match(raw, "^Function%((%d+)%)$")
	if fn_num ~= nil then
		return "F" .. fn_num
	end
	if string.match(raw, "^F%d+$") ~= nil then
		return raw
	end
	if string.match(raw, "^XF86[%w_]+$") ~= nil then
		return raw
	end
	if #raw == 1 then
		return raw
	end
	if is_modifier_only_key(raw) then
		return raw
	end
	return nil
end

local function is_safe_unmodified_key(key_token: string): boolean
	if string.match(key_token, "^F%d+$") ~= nil then
		return true
	end
	if string.match(key_token, "^XF86[%w_]+$") ~= nil then
		return true
	end
	if is_modifier_only_key(key_token) then
		return true
	end
	return false
end

local function format_captured_trigger(ev: any): string?
	local raw_key = if type(ev.key) == "string" then trim(ev.key) else ""
	if raw_key == "" then
		return nil
	end
	local key_token = normalize_captured_key(raw_key)
	if key_token == nil then
		return nil
	end
	if is_modifier_only_key(key_token) then
		return key_token
	end
	local mods = if type(ev.mods) == "table" then ev.mods else nil
	local parts: { string } = {}
	local has_ctrl = (mods ~= nil and mods.ctrl == true) or ev.ctrl == true
	local has_alt = (mods ~= nil and mods.alt == true) or ev.alt == true
	local has_shift = (mods ~= nil and mods.shift == true) or ev.shift == true
	local has_super = (mods ~= nil and (mods.super == true or mods.logo == true or mods.meta == true))
		or ev.super == true
		or ev.logo == true
	if has_ctrl then
		table.insert(parts, "CTRL")
	end
	if has_alt then
		table.insert(parts, "ALT")
	end
	if has_shift then
		table.insert(parts, "SHIFT")
	end
	if has_super then
		table.insert(parts, "LOGO")
	end
	if #parts == 0 and not is_safe_unmodified_key(key_token) then
		return nil
	end
	table.insert(parts, key_token)
	return table.concat(parts, "+")
end

local function apply_request(state: PortalPickerState, req: any)
	local req_id = if type(req.request_id) == "string" then trim(req.request_id) else ""
	local is_new = req_id ~= state.request_id

	state.request_id = req_id
	state.resolved = false
	state.app_id = if type(req.app_id) == "string"
		then sanitize_display_text(req.app_id, MAX_DISPLAY_APP_ID_BYTES)
		else ""
	local wallpaper = parse_wallpaper_preview(req.wallpaper)
	local is_wallpaper = req.mode == "wallpaper-preview" or wallpaper ~= nil
	if is_wallpaper then
		state.mode = "wallpaper-preview"
		state.wallpaper = wallpaper
			or {
				target = "both",
				filename = "Selected image",
				preview_path = nil,
				width = 0,
				height = 0,
			}
		state.shortcuts_configure_only = false
		state.shortcut_items = {}
		state.capturing_shortcut_index = 0
		state.allow_monitors = false
		state.allow_windows = false
		state.multiple = false
		state.allow_persist = false
		state.candidates = {}
		state.selected_ids = { "wallpaper" }
		state.persist = false
		state.focused_index = 0
		if is_new then
			state.wallpaper_focus = "apply"
		end
		return
	end

	if req.mode == "global-shortcuts" or type(req.shortcuts) == "table" then
		state.mode = "global-shortcuts"
		state.wallpaper = nil
		local configure_only, items = parse_shortcut_items(req.shortcuts)
		state.shortcuts_configure_only = configure_only
		if is_new then
			state.shortcut_items = items
			state.capturing_shortcut_index = 0
			state.focused_index = if #items > 0 then 1 else 0
		end
		state.allow_monitors = false
		state.allow_windows = false
		state.multiple = false
		state.allow_persist = false
		state.candidates = {}
		state.selected_ids = { encode_shortcut_decisions(state.shortcut_items) }
		state.persist = false
		return
	end

	if req.mode == "remote-desktop" or type(req.remote_desktop) == "table" then
		state.mode = "remote-desktop"
		state.wallpaper = nil
		state.shortcuts_configure_only = false
		state.shortcut_items = {}
		state.capturing_shortcut_index = 0
		local rd: any = if type(req.remote_desktop) == "table" then req.remote_desktop else {}
		local req_devices = if type(rd.device_types) == "number"
			then bit32.band(math.floor(rd.device_types), DEVICE_ALL_MASK)
			else 0
		local has_sc = rd.has_screencast == true
		state.rd_requested_devices = req_devices
		state.rd_has_screencast = has_sc
		state.allow_persist = req.allow_persist == true
		state.cursor_mode = if type(req.cursor_mode) == "number" then req.cursor_mode else 1
		if has_sc then
			state.allow_monitors = if type(req.allow_monitors) == "boolean" then req.allow_monitors else true
			state.allow_windows = if type(req.allow_windows) == "boolean" then req.allow_windows else false
			if not state.allow_monitors and not state.allow_windows then
				state.allow_monitors = true
			end
			state.multiple = req.multiple == true
			state.candidates = parse_candidates(req.candidates)
		else
			state.allow_monitors = false
			state.allow_windows = false
			state.multiple = false
			state.candidates = {}
		end
		if is_new then
			state.rd_granted_devices = 0
			state.rd_device_focus_index = if req_devices ~= 0 then 1 else 0
			state.selected_ids = {}
			state.persist = false
			if has_sc then
				if state.allow_monitors and not state.allow_windows then
					state.active_tab = "monitor"
				elseif state.allow_windows and not state.allow_monitors then
					state.active_tab = "window"
				elseif count_by_kind(state.candidates, "monitor") > 0 then
					state.active_tab = "monitor"
				elseif count_by_kind(state.candidates, "window") > 0 then
					state.active_tab = "window"
				else
					state.active_tab = "monitor"
				end
				state.focused_index = 1
			else
				state.focused_index = 0
			end
		elseif has_sc then
			state.rd_granted_devices = bit32.band(state.rd_granted_devices, req_devices)
			reconcile_selection(state)
		else
			state.rd_granted_devices = bit32.band(state.rd_granted_devices, req_devices)
		end
		if has_sc then
			clamp_focus(state, #visible_candidates(state))
		end
		return
	end

	if req.mode == "input-capture" or type(req.input_capture) == "table" then
		state.mode = "input-capture"
		state.wallpaper = nil
		state.shortcuts_configure_only = false
		state.shortcut_items = {}
		state.capturing_shortcut_index = 0
		local ic: any = if type(req.input_capture) == "table" then req.input_capture else {}
		local req_caps = if type(ic.capabilities) == "number"
			then bit32.band(math.floor(ic.capabilities), DEVICE_IC_MASK)
			else 0
		state.ic_release_chord = if type(ic.release_chord) == "string" and trim(ic.release_chord) ~= ""
			then sanitize_display_text(ic.release_chord, 64)
			else "Super+Escape"
		state.rd_requested_devices = req_caps
		state.rd_has_screencast = false
		state.allow_monitors = false
		state.allow_windows = false
		state.multiple = false
		state.allow_persist = req.allow_persist == true
		state.cursor_mode = 1
		state.candidates = {}
		if is_new then
			state.rd_granted_devices = 0
			state.rd_device_focus_index = if req_caps ~= 0 then 1 else 0
			state.selected_ids = {}
			state.persist = false
			state.focused_index = 0
		else
			state.rd_granted_devices = bit32.band(state.rd_granted_devices, req_caps)
		end
		return
	end

	state.mode = "screen-cast"
	state.wallpaper = nil
	state.shortcuts_configure_only = false
	state.shortcut_items = {}
	state.capturing_shortcut_index = 0
	state.rd_requested_devices = 0
	state.rd_granted_devices = 0
	state.rd_has_screencast = false
	state.allow_monitors = if type(req.allow_monitors) == "boolean" then req.allow_monitors else true
	state.allow_windows = if type(req.allow_windows) == "boolean" then req.allow_windows else true
	if not state.allow_monitors and not state.allow_windows then
		state.allow_monitors = true
	end
	local multiple = req.multiple == true
	if state.multiple ~= multiple then
		state.selected_ids = {}
	end
	state.multiple = multiple
	state.allow_persist = req.allow_persist == true
	state.cursor_mode = if type(req.cursor_mode) == "number" then req.cursor_mode else 1
	state.candidates = parse_candidates(req.candidates)

	if is_new then
		state.selected_ids = {}
		state.persist = false
		if state.allow_monitors and not state.allow_windows then
			state.active_tab = "monitor"
		elseif state.allow_windows and not state.allow_monitors then
			state.active_tab = "window"
		elseif count_by_kind(state.candidates, "monitor") > 0 then
			state.active_tab = "monitor"
		elseif count_by_kind(state.candidates, "window") > 0 then
			state.active_tab = "window"
		else
			state.active_tab = "monitor"
		end
		state.focused_index = 1
	else
		if state.active_tab == "monitor" and not state.allow_monitors then
			state.active_tab = "window"
		elseif state.active_tab == "window" and not state.allow_windows then
			state.active_tab = "monitor"
		end
		reconcile_selection(state)
	end

	clamp_focus(state, #visible_candidates(state))
end

local function extract_active_from_payload(payload: any): (boolean, any)
	if type(payload) ~= "table" then
		return false, nil
	end
	if type(payload.request_id) == "string" and payload.request_id ~= "" then
		return true, payload
	end
	if payload.active ~= nil then
		if type(payload.active) == "table" and type(payload.active.request_id) == "string" then
			return true, payload.active
		end
		return true, nil
	end
	if type(payload.queue_len) == "number" then
		return true, nil
	end
	return false, nil
end

local function switch_tab(state: PortalPickerState, target: "monitor" | "window")
	if target == "monitor" and not state.allow_monitors then
		return
	end
	if target == "window" and not state.allow_windows then
		return
	end
	if state.active_tab ~= target then
		if not state.multiple then
			state.selected_ids = {}
		end
		state.active_tab = target
		state.focused_index = 1
		clamp_focus(state, #visible_candidates(state))
	end
end

local function toggle_tab(state: PortalPickerState)
	if not (state.allow_monitors and state.allow_windows) then
		return
	end
	if state.active_tab == "monitor" then
		switch_tab(state, "window")
	else
		switch_tab(state, "monitor")
	end
end

local function cancel_and_close(state: PortalPickerState, reason: string)
	local req_id = state.request_id
	local should_cancel = req_id ~= "" and not state.resolved
	state.resolved = true
	state.selected_ids = {}
	state.persist = false
	if should_cancel then
		pcall(shell.portal.cancel, req_id)
		local next_req = fetch_active_request()
		if next_req ~= nil and next_req.request_id ~= req_id then
			apply_request(state, next_req)
			state.opened = true
			return
		end
	end
	state.request_id = ""
	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, reason)
end

local function confirm_and_close(state: PortalPickerState)
	if state.request_id == "" or #state.selected_ids == 0 then
		return
	end
	local req_id = state.request_id
	local chosen: { string } = {}
	for i, sid in ipairs(state.selected_ids) do
		chosen[i] = sid
	end
	local persist = state.allow_persist and state.persist
	state.resolved = true
	pcall(shell.portal.confirm, req_id, chosen, persist)

	local next_req = fetch_active_request()
	if next_req ~= nil and next_req.request_id ~= req_id then
		apply_request(state, next_req)
		state.opened = true
		return
	end

	state.request_id = ""
	state.selected_ids = {}
	state.persist = false
	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, "apply")
end

local function confirm_remote_desktop_and_close(state: PortalPickerState)
	if not can_confirm_remote_desktop(state) then
		return
	end
	local source_ids: { string } = if state.rd_has_screencast then state.selected_ids else {}
	state.selected_ids = { encode_remote_desktop_decision(state.rd_granted_devices, source_ids) }
	confirm_and_close(state)
end

local function confirm_input_capture_and_close(state: PortalPickerState)
	if not can_confirm_remote_desktop(state) then
		return
	end
	state.selected_ids = { encode_input_capture_decision(state.rd_granted_devices) }
	confirm_and_close(state)
end

-- Lifecycle Hooks

function M.init(_ctx: any): PortalPickerState
	pcall(shell.portal.on_change, nil)
	return {
		opened = false,
		resolved = false,
		request_id = "",
		app_id = "",
		mode = "screen-cast",
		allow_monitors = true,
		allow_windows = true,
		multiple = false,
		allow_persist = false,
		cursor_mode = 1,
		candidates = {},
		wallpaper = nil,
		wallpaper_focus = "apply",
		shortcuts_configure_only = false,
		shortcut_items = {},
		capturing_shortcut_index = 0,
		rd_requested_devices = 0,
		rd_granted_devices = 0,
		rd_has_screencast = false,
		rd_device_focus_index = 0,
		ic_release_chord = "Super+Escape",
		active_tab = "monitor",
		focused_index = 0,
		selected_ids = {},
		persist = false,
	}
end

function M.on_open(state: PortalPickerState, args: any, _modal_ctx: any): any
	state.opened = true
	state.resolved = false
	state.selected_ids = {}
	state.persist = false

	local active = fetch_active_request()
	if active ~= nil then
		apply_request(state, active)
		return { cancel = false }
	end

	if type(args) == "table" and type(args.request_id) == "string" and trim(args.request_id) ~= "" then
		apply_request(state, args)
		return { cancel = false }
	end

	state.request_id = ""
	state.app_id = ""
	state.candidates = {}
	state.focused_index = 0
	return { cancel = false }
end

function M.on_close(state: PortalPickerState, reason: string)
	local req_id = state.request_id
	local should_cancel = req_id ~= ""
		and not state.resolved
		and reason ~= "apply"
		and reason ~= "portal-cancelled"

	state.opened = false
	state.resolved = true
	state.request_id = ""
	state.selected_ids = {}
	state.persist = false

	if should_cancel then
		pcall(shell.portal.cancel, req_id)
	end
end

function M.destroy(state: PortalPickerState)
	local req_id = state.request_id
	local should_cancel = req_id ~= "" and not state.resolved
	state.opened = false
	state.resolved = true
	state.request_id = ""
	state.selected_ids = {}
	state.persist = false
	if should_cancel then
		pcall(shell.portal.cancel, req_id)
	end
end

function M.on_event(state: PortalPickerState, topic: string, payload: any): boolean
	if topic ~= "portal.changed" then
		return false
	end

	if not state.opened then
		return false
	end

	local has_payload, active = extract_active_from_payload(payload)
	if not has_payload then
		active = fetch_active_request()
	end

	if active ~= nil then
		apply_request(state, active)
		return true
	end

	if state.request_id ~= "" then
		state.resolved = true
		state.request_id = ""
		state.selected_ids = {}
		state.persist = false
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "portal-cancelled")
		return true
	end

	return false
end

local ARROW_DELTA: { [string]: number? } = {
	ArrowLeft = -1,
	Left = -1,
	ArrowRight = 1,
	Right = 1,
	ArrowUp = -GRID_COLUMNS,
	Up = -GRID_COLUMNS,
	ArrowDown = GRID_COLUMNS,
	Down = GRID_COLUMNS,
}

function M.on_key(state: PortalPickerState, ev: any): (boolean, string?)
	if type(ev) ~= "table" then
		return false, nil
	end
	local key = if type(ev.key) == "string" then ev.key else ""
	local space = key == "Space" or key == " " or ev.text == " "
	local delta = ARROW_DELTA[key]

	if state.mode == "global-shortcuts" then
		if state.capturing_shortcut_index > 0 then
			if key == "Escape" or key == "Esc" then
				state.capturing_shortcut_index = 0
				return true, nil
			end
			local captured = format_captured_trigger(ev)
			local item = state.shortcut_items[state.capturing_shortcut_index]
			if captured ~= nil and item ~= nil then
				item.trigger = captured
				recompute_shortcut_conflicts(state)
				state.capturing_shortcut_index = 0
				state.selected_ids = { encode_shortcut_decisions(state.shortcut_items) }
			end
			return true, nil
		end
		if key == "Escape" or key == "Esc" then
			cancel_and_close(state, "escape")
			return true, nil
		elseif key == "Enter" or key == "Return" or key == "KP_Enter" then
			state.selected_ids = { encode_shortcut_decisions(state.shortcut_items) }
			confirm_and_close(state)
			return true, nil
		elseif key == "ArrowUp" or key == "Up" then
			state.focused_index = state.focused_index - 1
			clamp_focus(state, #state.shortcut_items)
			local item = state.shortcut_items[state.focused_index]
			return true, if item ~= nil then ("portal-shortcut-row:" .. item.id) else nil
		elseif key == "ArrowDown" or key == "Down" then
			state.focused_index = state.focused_index + 1
			clamp_focus(state, #state.shortcut_items)
			local item = state.shortcut_items[state.focused_index]
			return true, if item ~= nil then ("portal-shortcut-row:" .. item.id) else nil
		elseif space then
			local item = state.shortcut_items[state.focused_index]
			if item ~= nil then
				item.enabled = not item.enabled
				recompute_shortcut_conflicts(state)
				state.selected_ids = { encode_shortcut_decisions(state.shortcut_items) }
				return true, "portal-shortcut-row:" .. item.id
			end
			return true, nil
		end
		return false, nil
	end

	if state.mode == "wallpaper-preview" then
		if key == "Escape" or key == "Esc" then
			cancel_and_close(state, "escape")
			return true, nil
		elseif key == "Tab" or key == "ISO_Left_Tab" or key == "ArrowLeft" or key == "Left" or key == "ArrowRight" or key == "Right" then
			state.wallpaper_focus = if state.wallpaper_focus == "apply" then "cancel" else "apply"
			return true, if state.wallpaper_focus == "apply" then "portal-apply-btn" else "portal-cancel-btn"
		elseif key == "Enter" or key == "Return" or key == "KP_Enter" then
			if state.wallpaper_focus == "cancel" then
				cancel_and_close(state, "escape")
			else
				state.selected_ids = { "wallpaper" }
				confirm_and_close(state)
			end
			return true, nil
		end
		return false, nil
	end

	if state.mode == "input-capture" or (state.mode == "remote-desktop" and not state.rd_has_screencast) then
		local bits = requested_device_bits(state)
		if key == "Escape" or key == "Esc" then
			cancel_and_close(state, "escape")
			return true, nil
		elseif key == "Tab" or key == "ArrowDown" or key == "Down" then
			if #bits > 0 then
				state.rd_device_focus_index = (state.rd_device_focus_index % #bits) + 1
				return true, "portal-rd-device:" .. tostring(bits[state.rd_device_focus_index])
			end
			return false, nil
		elseif key == "ISO_Left_Tab" or key == "ArrowUp" or key == "Up" then
			if #bits > 0 then
				state.rd_device_focus_index = ((state.rd_device_focus_index - 2) % #bits) + 1
				return true, "portal-rd-device:" .. tostring(bits[state.rd_device_focus_index])
			end
			return false, nil
		elseif space then
			local bit = bits[state.rd_device_focus_index]
			if bit ~= nil then
				if bit32.band(state.rd_granted_devices, bit) ~= 0 then
					state.rd_granted_devices = bit32.band(state.rd_granted_devices, bit32.bnot(bit))
				else
					state.rd_granted_devices = bit32.bor(state.rd_granted_devices, bit)
				end
				return true, "portal-rd-device:" .. tostring(bit)
			end
			return false, nil
		elseif key == "Enter" or key == "Return" or key == "KP_Enter" then
			if state.mode == "input-capture" then
				confirm_input_capture_and_close(state)
			else
				confirm_remote_desktop_and_close(state)
			end
			return true, nil
		end
		return false, nil
	end

	if key == "Escape" or key == "Esc" then
		cancel_and_close(state, "escape")
		return true, nil
	elseif key == "Enter" or key == "Return" or key == "KP_Enter" then
		if state.mode == "remote-desktop" then
			confirm_remote_desktop_and_close(state)
		else
			confirm_and_close(state)
		end
		return true, nil
	elseif key == "Tab" or key == "ISO_Left_Tab" then
		toggle_tab(state)
	elseif not delta and not space then
		return false, nil
	end

	local vis = visible_candidates(state)
	if delta then
		state.focused_index += delta
		clamp_focus(state, #vis)
	end
	local focused = vis[state.focused_index]
	if focused == nil then
		return true, nil
	end
	if space then
		toggle_selection(state, focused.id)
	end
	return true, "portal-card:" .. focused.id
end

function M.on_action(state: PortalPickerState, action_id: string, payload: any)
	if action_id == "cancel" then
		if type(payload) == "table" and type(payload.request_id) == "string" and payload.request_id ~= state.request_id then
			return
		end
		cancel_and_close(state, "escape")
	elseif action_id == "confirm" then
		confirm_and_close(state)
	elseif action_id == "confirm_wallpaper" then
		if state.mode ~= "wallpaper-preview" or state.request_id == "" then
			return
		end
		if type(payload) == "table" and payload.request_id ~= state.request_id then
			return
		end
		state.selected_ids = { "wallpaper" }
		confirm_and_close(state)
	elseif action_id == "confirm_shortcuts" then
		if state.mode ~= "global-shortcuts" or state.request_id == "" then
			return
		end
		if type(payload) == "table" and payload.request_id ~= state.request_id then
			return
		end
		state.capturing_shortcut_index = 0
		state.selected_ids = { encode_shortcut_decisions(state.shortcut_items) }
		confirm_and_close(state)
	elseif action_id == "toggle_device" then
		if (state.mode ~= "remote-desktop" and state.mode ~= "input-capture") or state.request_id == "" or type(payload) ~= "table" or type(payload.bit) ~= "number" then
			return
		end
		if payload.request_id ~= state.request_id then
			return
		end
		local bit = math.floor(payload.bit)
		if bit ~= DEVICE_KEYBOARD and bit ~= DEVICE_POINTER and bit ~= DEVICE_TOUCH then
			return
		end
		if state.mode == "input-capture" and bit == DEVICE_TOUCH then
			return
		end
		if bit32.band(state.rd_requested_devices, bit) == 0 then
			return
		end
		local enabled = if type(payload.checked) == "boolean"
			then payload.checked
			else bit32.band(state.rd_granted_devices, bit) == 0
		if enabled then
			state.rd_granted_devices = bit32.bor(state.rd_granted_devices, bit)
		else
			state.rd_granted_devices = bit32.band(state.rd_granted_devices, bit32.bnot(bit))
		end
	elseif action_id == "confirm_remote_desktop" then
		if state.mode ~= "remote-desktop" or state.request_id == "" then
			return
		end
		if type(payload) == "table" and payload.request_id ~= state.request_id then
			return
		end
		confirm_remote_desktop_and_close(state)
	elseif action_id == "confirm_input_capture" then
		if state.mode ~= "input-capture" or state.request_id == "" then
			return
		end
		if type(payload) == "table" and payload.request_id ~= state.request_id then
			return
		end
		confirm_input_capture_and_close(state)
	elseif action_id == "toggle_shortcut" then
		if state.mode ~= "global-shortcuts" or state.request_id == "" or type(payload) ~= "table" or type(payload.id) ~= "string" then
			return
		end
		if payload.request_id ~= state.request_id then
			return
		end
		for _, item in ipairs(state.shortcut_items) do
			if item.id == payload.id then
				item.enabled = if type(payload.checked) == "boolean"
					then payload.checked
					else not item.enabled
				recompute_shortcut_conflicts(state)
				state.selected_ids = { encode_shortcut_decisions(state.shortcut_items) }
				return
			end
		end
	elseif action_id == "capture_shortcut" then
		if state.mode ~= "global-shortcuts" or state.request_id == "" or type(payload) ~= "table" or type(payload.id) ~= "string" then
			return
		end
		if payload.request_id ~= state.request_id then
			return
		end
		for idx, item in ipairs(state.shortcut_items) do
			if item.id == payload.id then
				state.capturing_shortcut_index = if state.capturing_shortcut_index == idx then 0 else idx
				state.focused_index = idx
				return
			end
		end
	elseif action_id == "set_shortcut_trigger" then
		if state.mode ~= "global-shortcuts" or state.request_id == "" or type(payload) ~= "table" or type(payload.id) ~= "string" then
			return
		end
		if payload.request_id ~= state.request_id then
			return
		end
		local next_trigger = if type(payload.trigger) == "string" then trim(payload.trigger) else ""
		for _, item in ipairs(state.shortcut_items) do
			if item.id == payload.id then
				item.trigger = next_trigger
				recompute_shortcut_conflicts(state)
				state.capturing_shortcut_index = 0
				state.selected_ids = { encode_shortcut_decisions(state.shortcut_items) }
				return
			end
		end
	elseif action_id == "switch_tab" then
		local val: string? = nil
		if type(payload) == "string" then
			val = payload
		elseif type(payload) == "table" then
			if type(payload.value) == "string" then
				val = payload.value
			elseif type(payload.tab) == "string" then
				val = payload.tab
			end
		end
		if val == "monitor" then
			switch_tab(state, "monitor")
		elseif val == "window" then
			switch_tab(state, "window")
		end
	elseif action_id == "select_candidate" or action_id == "confirm_candidate" then
		-- Consecutive requests can offer identical source IDs.
		if type(payload) ~= "table" or payload.request_id ~= state.request_id or state.request_id == "" then
			return
		end
		if action_id == "confirm_candidate" and state.multiple then
			return
		end
		-- Ignore queued pointer events for cards no longer on this tab.
		for index, cand in ipairs(visible_candidates(state)) do
			if cand.id == payload.id then
				state.focused_index = index
				select_single(state, cand.id)
				if action_id == "confirm_candidate" then
					confirm_and_close(state)
				end
				return
			end
		end
	elseif action_id == "remove_selection" then
		if type(payload) ~= "table" or payload.request_id ~= state.request_id or state.request_id == "" then
			return
		end
		if type(payload.id) == "string" then
			remove_selection(state, payload.id)
		end
	elseif action_id == "clear_selection" then
		if type(payload) ~= "table" or payload.request_id ~= state.request_id or state.request_id == "" then
			return
		end
		state.selected_ids = {}
	elseif action_id == "toggle_persist" then
		if state.allow_persist then
			if type(payload) == "table" and type(payload.checked) == "boolean" then
				state.persist = payload.checked
			elseif type(payload) == "table" and type(payload.value) == "boolean" then
				state.persist = payload.value
			elseif type(payload) == "boolean" then
				state.persist = payload
			else
				state.persist = not state.persist
			end
		end
	end
end

-- Declarative Modal Renderer

local function format_candidate_labels(cand: PortalCandidateItem): (string, string?)
	if cand.kind == "monitor" then
		local dims = if cand.width > 0 and cand.height > 0
			then (tostring(cand.width) .. "×" .. tostring(cand.height))
			else ""
		local secondary: string? = if cand.subtitle ~= "" and cand.subtitle ~= dims
			then cand.subtitle
			elseif dims ~= "" then dims
			else nil
		return cand.title, secondary
	else
		local secondary = if cand.app_id ~= nil and cand.app_id ~= ""
			then cand.app_id
			elseif cand.subtitle ~= "" then cand.subtitle
			else "Application window"
		return cand.title, secondary
	end
end

local function selected_by_kind(state: PortalPickerState): ({ PortalCandidateItem }, { PortalCandidateItem })
	local by_id: { [string]: PortalCandidateItem } = {}
	for _, cand in ipairs(state.candidates) do
		by_id[cand.id] = cand
	end
	local monitors: { PortalCandidateItem } = {}
	local windows: { PortalCandidateItem } = {}
	for _, id in ipairs(state.selected_ids) do
		local cand = by_id[id]
		if cand ~= nil then
			if cand.kind == "monitor" then
				table.insert(monitors, cand)
			else
				table.insert(windows, cand)
			end
		end
	end
	return monitors, windows
end

local function pluralize(count: number, singular: string, plural: string): string
	return tostring(count) .. " " .. (if count == 1 then singular else plural)
end

-- Keep active choices visible even when navigating or scrolling away from them.
local function selection_summary_parts(state: PortalPickerState): (string, string?, string)
	local monitors, windows = selected_by_kind(state)
	local total = #monitors + #windows
	if total == 1 then
		local only = if #monitors == 1 then monitors[1] else windows[1]
		if only.kind == "monitor" then
			return "Entire screen: ", only.title, "monitor"
		end
		return "Window: ", only.title, "app-window"
	end
	if total > 1 then
		local parts: { string } = {}
		if #monitors > 0 then
			table.insert(parts, pluralize(#monitors, "display", "displays"))
		end
		if #windows > 0 then
			table.insert(parts, pluralize(#windows, "window", "windows"))
		end
		return "Selected: " .. table.concat(parts, ", "), nil, if #monitors > 0 then "monitor" else "app-window"
	end
	local empty_msg = if state.multiple then "Choose one or more sources to share" else "Choose a screen or window to share"
	return empty_msg, nil, if state.active_tab == "window" then "app-window" else "monitor"
end

local function selection_subtitle(state: PortalPickerState): string
	local prefix, value = selection_summary_parts(state)
	if value ~= nil then
		return prefix .. value
	end
	return prefix
end

local function estimate_monitor_row_height(
	cand: PortalCandidateItem,
	inner_width: number,
	row_h: number,
	scale: number
): number
	local dims_w = 0
	if cand.width > 0 and cand.height > 0 then
		local dims_chars = #tostring(cand.width) + #tostring(cand.height) + 1
		dims_w = math.ceil(dims_chars * 6.5 * scale) + SUMMARY_ITEM_GAP
	end
	local fixed_w = SUMMARY_ROW_CHROME_H
		+ (SUMMARY_ICON_SIZE + SUMMARY_ITEM_GAP)
		+ (SUMMARY_REMOVE_SIZE + SUMMARY_ITEM_GAP)
		+ dims_w
	local title_w = math.max(24, inner_width - fixed_w)
	local chars_per_line = math.max(1, math.floor(title_w / (7 * scale)))
	local title_len = utf8.len(cand.title) or #cand.title
	local lines = math.max(1, math.ceil(title_len / chars_per_line))
	local line_h = math.ceil(16 * scale)
	return math.max(row_h, lines * line_h + SUMMARY_ROW_CHROME_V)
end

local function selection_summary_metrics(
	monitors: { PortalCandidateItem },
	windows: { PortalCandidateItem },
	inner_width: number,
	scale: number
): (number, number, number, number)
	local header_h = math.max(20, math.ceil(16 * scale) + 4)
	local row_h = math.max(
		SUMMARY_REMOVE_SIZE + SUMMARY_ROW_CHROME_V,
		math.ceil(16 * scale) + SUMMARY_ROW_CHROME_V
	)
	local visible_windows = math.min(#windows, 2)
	local monitors_h = 0
	for i, cand in ipairs(monitors) do
		if i > 1 then
			monitors_h = monitors_h + SUMMARY_ROW_GAP
		end
		monitors_h = monitors_h + estimate_monitor_row_height(cand, inner_width, row_h, scale)
	end
	local windows_h = if visible_windows > 0
		then visible_windows * row_h + (visible_windows - 1) * SUMMARY_ROW_GAP
		else 0
	local total_h = SUMMARY_CHROME_V + header_h
		+ (if monitors_h > 0 then SUMMARY_ROW_GAP + monitors_h else 0)
		+ (if windows_h > 0 then SUMMARY_ROW_GAP + windows_h else 0)
	return header_h, row_h, windows_h, total_h
end

local function render_selection_row(
	state: PortalPickerState,
	cand: PortalCandidateItem,
	row_width: number,
	row_h: number,
	card_radius: number
): ViewNode
	local is_monitor = cand.kind == "monitor"
	local name_props: TextProps = {
		key = "portal-selection-name:" .. cand.id,
		color = "text.strong",
		font_size = 11,
		font_weight = if is_monitor then "semibold" else "medium",
		flex = 1,
		min_width = 0,
		wrap = is_monitor,
		ellipsize = not is_monitor,
	}
	local icon_node: ViewNode = if not is_monitor and cand.icon_path ~= nil and cand.icon_path ~= ""
		then ui.image({
			key = "portal-selection-icon:" .. cand.id,
			source = cand.icon_path,
			width = SUMMARY_ICON_SIZE,
			height = SUMMARY_ICON_SIZE,
			fit = "contain",
			placeholder_bg = "transparent",
		})
		elseif not is_monitor and cand.icon_name ~= nil and cand.icon_name ~= ""
		then ui.icon({
			key = "portal-selection-icon:" .. cand.id,
			name = cand.icon_name,
			size = SUMMARY_ICON_SIZE,
			color = "text.muted",
		})
		else ui.icon({
			key = "portal-selection-icon:" .. cand.id,
			glyph = if is_monitor then "󰍹" else "󰖯",
			size = SUMMARY_ICON_SIZE,
			color = if is_monitor then "accent" else "text.muted",
		})
	local row_children: { ViewNode } = {
		icon_node,
		ui.text(cand.title, name_props),
	}
	if is_monitor and cand.width > 0 and cand.height > 0 then
		table.insert(
			row_children,
			ui.text(tostring(cand.width) .. "×" .. tostring(cand.height), {
				key = "portal-selection-dims:" .. cand.id,
				color = "text.strong",
				font_size = 10,
			})
		)
	end
	table.insert(
		row_children,
		ui.button({
			key = "portal-selection-remove:" .. cand.id,
			label = "×",
			variant = "ghost",
			width = SUMMARY_REMOVE_SIZE,
			height = SUMMARY_REMOVE_SIZE,
			padding = 0,
			font_size = 12,
			tooltip = "Remove " .. cand.title,
			a11y_label = "Remove " .. cand.title,
			on_press = ui.action("remove_selection", {
				id = cand.id,
				request_id = state.request_id,
			}),
		})
	)
	local container_props: ContainerProps = {
		key = "portal-selection-item:" .. cand.id,
		width = row_width,
		height = if is_monitor then nil else row_h,
		min_height = if is_monitor then row_h else nil,
		padding = { v = SUMMARY_ROW_PAD_V, h = SUMMARY_ROW_PAD_H },
		gap = SUMMARY_ITEM_GAP,
		radius = math.max(0, card_radius - 2),
		bg = if is_monitor then "accent.bg" else "surface.opaque",
		border_color = if is_monitor then "accent" else "border.subtle",
		border_width = SUMMARY_ROW_BORDER,
		align = "center",
	}
	return ui.row(container_props, row_children)
end

local function render_selection_summary(
	state: PortalPickerState,
	monitors: { PortalCandidateItem },
	windows: { PortalCandidateItem },
	width: number,
	scale: number,
	card_radius: number
): (ViewNode, number)
	local inner_width = math.max(80, width - SUMMARY_CHROME_H)
	local header_h, row_h, windows_h, total_h = selection_summary_metrics(monitors, windows, inner_width, scale)
	local total = #monitors + #windows
	local children: { ViewNode } = {
		ui.row({
			key = "portal-selection-summary-header",
			width = inner_width,
			height = header_h,
			align = "center",
			justify = "space-between",
			gap = 8,
		}, {
			ui.text("Selected (" .. tostring(total) .. ")", {
				key = "portal-selection-summary-title",
				color = "text.strong",
				font_size = 11,
				font_weight = "semibold",
				flex = 1,
				min_width = 0,
				ellipsize = true,
			}),
			ui.button({
				key = "portal-selection-clear-btn",
				label = "Clear",
				variant = "ghost",
				height = header_h,
				padding = { v = 0, h = 6 },
				font_size = 10,
				tooltip = "Clear selected sources",
				a11y_label = "Clear selected sources",
				on_press = ui.action("clear_selection", {
					request_id = state.request_id,
				}),
			}),
		}),
	}
	if #monitors > 0 then
		local mon_rows: { ViewNode } = {}
		for _, cand in ipairs(monitors) do
			table.insert(mon_rows, render_selection_row(state, cand, inner_width, row_h, card_radius))
		end
		table.insert(
			children,
			ui.col({
				key = "portal-selection-monitors",
				width = inner_width,
				gap = SUMMARY_ROW_GAP,
			}, mon_rows)
		)
	end
	if #windows > 0 then
		local win_rows: { ViewNode } = {}
		for _, cand in ipairs(windows) do
			table.insert(win_rows, render_selection_row(state, cand, inner_width, row_h, card_radius))
		end
		table.insert(
			children,
			ui.scroll({
				key = "portal-selection-windows-scroll",
				width = inner_width,
				max_height = windows_h,
				axis = "vertical",
			}, {
				ui.col({
					key = "portal-selection-windows",
					width = inner_width,
					gap = SUMMARY_ROW_GAP,
				}, win_rows),
			})
		)
	end
	return ui.col({
		key = "portal-selection-summary",
		width = width,
		padding = { v = SUMMARY_PAD_V, h = SUMMARY_PAD_H },
		gap = SUMMARY_ROW_GAP,
		radius = card_radius,
		bg = "surface.raised",
		border_color = "border",
		border_width = SUMMARY_BORDER,
	}, children), total_h
end

local function estimate_requester_height(requester_id: string, content_width: number, scale: number): number
	local label_h = math.ceil(16 * scale)
	local chars_per_line = math.max(1, math.floor(content_width / (7.6 * scale)))
	local id_len = utf8.len(requester_id) or #requester_id
	local lines = math.max(1, math.ceil(id_len / chars_per_line))
	local id_h = lines * math.ceil(18 * scale)
	return label_h + 2 + id_h
end

local function render_tab_item(
	kind: "monitor" | "window",
	label: string,
	icon_name: string,
	active: boolean,
	tab_width: number,
	inner_tab_radius: number
): ViewNode
	local fg = if active then "text.accent" else "text.base"
	local bar_width = math.max(0, tab_width - 2 * inner_tab_radius)
	local bar_radius = if inner_tab_radius > 0 then 1 else 0
	local tab_inner = ui.row({
		key = "portal-source-tabs-inner-" .. kind,
		width = tab_width,
		padding = { v = 5, h = 10 },
		gap = 6,
		align = "center",
		justify = "center",
	}, {
		ui.icon({
			key = "portal-source-tabs-icon-" .. kind,
			name = icon_name,
			size = 14,
			color = fg,
		}),
		ui.text(label, {
			key = "portal-source-tabs-label-" .. kind,
			color = fg,
			font_size = 12,
			font_weight = if active then "semibold" else "medium",
			min_width = 0,
			ellipsize = true,
		}),
	})
	return ui.col({
		key = "portal-source-tabs-" .. kind,
		width = tab_width,
		align = "center",
		bg = if active then "accent.bg" else "transparent",
		hover_bg = "hover",
		radius = inner_tab_radius,
		border_width = 0,
		clip = true,
		a11y_label = label,
		on_press = ui.action("switch_tab", { value = kind }),
	}, {
		tab_inner,
		ui.box({
			key = "portal-source-tabs-bar-" .. kind,
			width = bar_width,
			height = 2,
			radius = bar_radius,
			bg = if active then "surface.accent" else "transparent",
		}),
	})
end

local function render_check_badge(
	state: PortalPickerState,
	cand: PortalCandidateItem,
	selected: boolean,
	body_bg: string,
	card_width: number
): ViewNode?
	if not (selected or state.multiple) then
		return nil
	end
	if selected then
		return ui.icon({
			key = "portal-card-check:" .. cand.id,
			name = "circle-check",
			size = 18,
			color = "text.accent",
			x = math.max(4, card_width - 28),
			y = 10,
		})
	end
	return ui.box({
		key = "portal-card-check:" .. cand.id,
		width = 18,
		height = 18,
		radius = 9,
		bg = body_bg,
		border_color = "text.muted",
		border_width = 1,
		x = math.max(4, card_width - 28),
		y = 10,
	})
end

local function render_candidate_card(
	state: PortalPickerState,
	cand: PortalCandidateItem,
	selected: boolean,
	focused: boolean,
	body_bg: string,
	card_width: number,
	card_height: number,
	thumb_height: number,
	card_radius: number,
	thumb_radius: number
): ViewNode
	local primary_lbl, secondary_lbl = format_candidate_labels(cand)
	local has_thumb = cand.thumbnail_path ~= nil and cand.thumbnail_path ~= ""
	local border_w = if focused then 2 else 1
	local border_color = if selected then "accent" elseif focused then "text.strong" else "text.muted"
	local card_bg = if selected then "accent.bg" elseif focused then "surface.raised" else body_bg
	local icon_name = if cand.kind == "window" then "app-window" else "monitor"
	local icon_color = if selected then "text.accent" else "text.base"
	local inner_w = math.max(40, card_width - 2 * border_w)

	local body: ViewNode
	if has_thumb and cand.thumbnail_path ~= nil then
		local thumb_w = math.max(24, inner_w - 2 * CARD_PAD)
		local cand_icon_path = cand.icon_path
		local cand_icon_name = cand.icon_name
		local has_win_icon = cand.kind == "window"
			and ((cand_icon_path ~= nil and cand_icon_path ~= "") or (cand_icon_name ~= nil and cand_icon_name ~= ""))
		local title_node = ui.text(primary_lbl, {
			key = "portal-card-title:" .. cand.id,
			color = "text.strong",
			font_size = 12,
			font_weight = "semibold",
			flex = if has_win_icon then 1 else nil,
			min_width = if has_win_icon then 0 else nil,
			ellipsize = true,
		})
		local title_row: ViewNode = if cand.kind == "window" and cand_icon_path ~= nil and cand_icon_path ~= ""
			then ui.row({
				key = "portal-card-title-row:" .. cand.id,
				width = thumb_w,
				gap = 6,
				align = "center",
			}, {
				ui.image({
					key = "portal-card-icon:" .. cand.id,
					source = cand_icon_path,
					width = 16,
					height = 16,
					fit = "contain",
					placeholder_bg = "transparent",
				}),
				title_node,
			})
			elseif cand.kind == "window" and cand_icon_name ~= nil and cand_icon_name ~= ""
			then ui.row({
				key = "portal-card-title-row:" .. cand.id,
				width = thumb_w,
				gap = 6,
				align = "center",
			}, {
				ui.icon({
					key = "portal-card-icon:" .. cand.id,
					name = cand_icon_name,
					size = 16,
					color = "text.base",
				}),
				title_node,
			})
			else title_node
		local meta_children: { ViewNode } = {
			title_row,
		}
		if secondary_lbl ~= nil and secondary_lbl ~= "" then
			table.insert(
				meta_children,
				ui.text(secondary_lbl, {
					key = "portal-card-subtitle:" .. cand.id,
					color = "text.base",
					font_size = 10,
					ellipsize = true,
				})
			)
		end
		body = ui.col({
			key = "portal-card-body:" .. cand.id,
			width = inner_w,
			padding = CARD_PAD,
			gap = 8,
		}, {
			ui.image({
				key = "portal-thumb-img:" .. cand.id,
				source = cand.thumbnail_path,
				width = thumb_w,
				height = thumb_height,
				fit = "cover",
				radius = thumb_radius,
				placeholder_bg = "surface.raised",
			}),
			ui.col({
				key = "portal-card-meta:" .. cand.id,
				width = thumb_w,
				gap = 2,
			}, meta_children),
		})
	else
		local cand_icon_path = cand.icon_path
		local cand_icon_name = cand.icon_name
		local fallback_icon: ViewNode = if cand.kind == "window" and cand_icon_path ~= nil and cand_icon_path ~= ""
			then ui.image({
				key = "portal-thumb-icon:" .. cand.id,
				source = cand_icon_path,
				width = 28,
				height = 28,
				fit = "contain",
				radius = thumb_radius,
				placeholder_bg = "transparent",
			})
			else ui.icon({
				key = "portal-thumb-icon:" .. cand.id,
				name = if cand.kind == "window" and cand_icon_name ~= nil and cand_icon_name ~= ""
					then cand_icon_name
					else icon_name,
				size = 28,
				color = icon_color,
			})
		local center_children: { ViewNode } = {
			fallback_icon,
			ui.text(primary_lbl, {
				key = "portal-card-title:" .. cand.id,
				color = "text.strong",
				font_size = 13,
				font_weight = "semibold",
				align = "center",
				width = math.max(24, inner_w - 24),
				ellipsize = true,
			}),
		}
		if secondary_lbl ~= nil and secondary_lbl ~= "" then
			table.insert(
				center_children,
				ui.text(secondary_lbl, {
					key = "portal-card-subtitle:" .. cand.id,
					color = "text.base",
					font_size = 11,
					align = "center",
					width = math.max(24, inner_w - 24),
					ellipsize = true,
				})
			)
		end
		body = ui.col({
			key = "portal-thumb-fallback:" .. cand.id,
			width = inner_w,
			min_height = card_height,
			padding = { v = 12, h = 12 },
			gap = 6,
			align = "center",
			justify = "center",
		}, center_children)
	end

	local stack_children: { ViewNode } = { body }
	local badge = render_check_badge(state, cand, selected, body_bg, card_width)
	if badge ~= nil then
		table.insert(stack_children, badge)
	end

	local source = { id = cand.id, request_id = state.request_id }
	return ui.col({
		key = "portal-card:" .. cand.id,
		width = card_width,
		padding = 0,
		radius = card_radius,
		bg = card_bg,
		border_color = border_color,
		border_width = border_w,
		hover_border = if selected then "accent" else "text.strong",
		on_press = ui.action("select_candidate", source),
		on_double_press = ui.action("confirm_candidate", source),
	}, {
		ui.stack({
			key = "portal-card-stack:" .. cand.id,
			width = inner_w,
			min_height = if has_thumb then nil else card_height,
		}, stack_children),
	})
end

local function render_footer_summary(state: PortalPickerState, stacked: boolean, content_width: number): ViewNode
	local prefix, value, icon_name = selection_summary_parts(state)
	local text_node: ViewNode
	if value ~= nil then
		text_node = ui.row({
			key = "portal-footer-summary-pair",
			flex = 1,
			min_width = 0,
			align = "center",
			gap = 0,
		}, {
			ui.text(prefix, {
				key = "portal-footer-summary-prefix",
				color = "text.base",
				font_size = 12,
				font_weight = "normal",
			}),
			ui.text(value, {
				key = "portal-footer-summary-value",
				color = "text.strong",
				font_size = 12,
				font_weight = "semibold",
				flex = 1,
				min_width = 0,
				ellipsize = true,
			}),
		})
	else
		text_node = ui.text(prefix, {
			key = "portal-footer-summary-text",
			color = "text.base",
			font_size = 12,
			font_weight = "normal",
			flex = 1,
			min_width = 0,
			ellipsize = true,
		})
	end
	local summary_props: ContainerProps = {
		key = "portal-footer-summary",
		width = if stacked then content_width else nil,
		flex = if stacked then nil else 1,
		min_width = 0,
		align = "center",
		gap = 8,
		a11y_label = selection_subtitle(state),
	}
	return ui.row(summary_props, {
		ui.icon({
			key = "portal-footer-icon",
			name = icon_name,
			size = 15,
			color = "text.base",
		}),
		text_node,
	})
end

local function render_wallpaper_preview_modal(state: PortalPickerState, ctx: any): ViewNode
	local corner_radius: number = if type(ctx.corner_radius) == "number" then ctx.corner_radius else 12
	local radius = math.min(math.max(0, corner_radius), 12)
	local card_radius = math.min(radius, 8)
	local thumb_radius = math.max(0, card_radius - 2)
	local is_light = ctx.is_light == true

	local border_w: number = if type(ctx.card_border_width) == "number" and ctx.card_border_width >= 0
		then math.ceil(ctx.card_border_width)
		else 1
	local outer_w = math.floor(math.min(560, math.max(320, ctx.monitor_width or 1920) * 0.90))
	local outer_h = math.floor(math.max(240, ctx.monitor_height or 1080) * 0.82)
	local width = math.max(160, outer_w - 2 * border_w)
	local inner_radius = math.max(0, radius - border_w)
	local content_width = math.max(160, width - 2 * BODY_PAD_H)
	local scale = math.max(1, ctx.font_scale or 1)
	local chrome_bg = if is_light then "surface.opaque" else "surface.deep"
	local body_bg = if is_light then "surface.raised" else "surface.base"

	local wp: WallpaperPreviewItem = state.wallpaper
		or {
			target = "both",
			filename = "Selected image",
			preview_path = nil,
			width = 0,
			height = 0,
		}
	local requester_id = if state.app_id ~= "" then state.app_id else "Unknown application"
	local target_label = wallpaper_target_label(wp.target)
	local target_icon = if wp.target == "lockscreen" then "lock" else "monitor"
	local header_h = math.max(40, math.ceil(22 * scale) + 2 * CHROME_PAD_V)
	local requester_h = estimate_requester_height(requester_id, content_width, scale)
	local stack_footer = width < 420 * scale
	local footer_h = if stack_footer
		then math.max(84, 32 + math.ceil(20 * scale) + 10 + 2 * CHROME_PAD_V)
		else math.max(48, 32 + 2 * CHROME_PAD_V)
	local meta_h = math.max(36, math.ceil(36 * scale))
	local fixed = header_h + 1 + 2 * BODY_PAD_V + requester_h + SECTION_GAP + meta_h + SECTION_GAP + 1 + footer_h
	local preview_height = math.clamp(outer_h - fixed, 120, 260)
	local dims_label = if wp.width > 0 and wp.height > 0
		then (tostring(wp.width) .. "×" .. tostring(wp.height))
		else ""

	local header = ui.row({
		key = "portal-header",
		width = width,
		padding = { v = CHROME_PAD_V, h = CHROME_PAD_H },
		gap = 10,
		align = "center",
		bg = chrome_bg,
		corners = { tl = inner_radius, tr = inner_radius, br = 0, bl = 0 },
	}, {
		ui.icon({
			key = "portal-header-icon",
			name = "image",
			size = 18,
			color = "text.accent",
		}),
		ui.text("Set wallpaper", {
			key = "portal-title",
			color = "text.strong",
			font_size = 16,
			font_weight = "bold",
			flex = 1,
			min_width = 0,
			wrap = true,
		}),
	})

	local requester_block = ui.col({
		key = "portal-requester",
		width = content_width,
		gap = 2,
	}, {
		ui.text("Requested by", {
			key = "portal-requester-label",
			color = "text.muted",
			font_size = 12,
			font_weight = "normal",
		}),
		ui.text(requester_id, {
			key = "portal-requester-id",
			color = "text.strong",
			font_size = 13,
			font_weight = "semibold",
			width = content_width,
			min_width = 0,
			wrap = true,
		}),
	})

	local preview_frame: ViewNode
	if wp.preview_path ~= nil and wp.preview_path ~= "" then
		local inner_img_w = math.max(80, content_width - 2 * CARD_PAD)
		local inner_img_h = math.max(80, preview_height - 2 * CARD_PAD)
		preview_frame = ui.box({
			key = "portal-wallpaper-preview-frame",
			width = content_width,
			height = preview_height,
			padding = CARD_PAD,
			radius = card_radius,
			bg = chrome_bg,
			border_color = "border.subtle",
			border_width = 1,
			align = "center",
			justify = "center",
		}, {
			ui.image({
				key = "portal-wallpaper-preview-img",
				source = wp.preview_path,
				width = inner_img_w,
				height = inner_img_h,
				fit = "contain",
				radius = thumb_radius,
				placeholder_bg = chrome_bg,
			}),
		})
	else
		preview_frame = ui.col({
			key = "portal-wallpaper-preview-fallback",
			width = content_width,
			height = math.min(180, preview_height),
			padding = 12,
			gap = 8,
			radius = card_radius,
			bg = chrome_bg,
			border_color = "border.subtle",
			border_width = 1,
			align = "center",
			justify = "center",
		}, {
			ui.icon({
				key = "portal-wallpaper-preview-icon",
				name = "image",
				size = 28,
				color = "text.muted",
			}),
			ui.text(wp.filename, {
				key = "portal-wallpaper-preview-name",
				color = "text.strong",
				font_size = 13,
				font_weight = "semibold",
				align = "center",
				width = math.max(24, content_width - 24),
				ellipsize = true,
			}),
		})
	end

	local file_meta_children: { ViewNode } = {
		ui.text(wp.filename, {
			key = "portal-wallpaper-filename",
			color = "text.strong",
			font_size = 12,
			font_weight = "semibold",
			flex = 1,
			min_width = 0,
			ellipsize = true,
		}),
	}
	if dims_label ~= "" then
		table.insert(
			file_meta_children,
			ui.text(dims_label, {
				key = "portal-wallpaper-dims",
				color = "text.base",
				font_size = 12,
			})
		)
	end

	local meta_block = ui.col({
		key = "portal-wallpaper-meta",
		width = content_width,
		gap = 4,
	}, {
		ui.row({
			key = "portal-wallpaper-file-row",
			width = content_width,
			align = "center",
			justify = "space-between",
			gap = 8,
		}, file_meta_children),
		ui.row({
			key = "portal-wallpaper-target-row",
			width = content_width,
			align = "center",
			gap = 6,
		}, {
			ui.icon({
				key = "portal-wallpaper-target-icon",
				name = target_icon,
				size = 14,
				color = "text.accent",
			}),
			ui.text(target_label, {
				key = "portal-wallpaper-target-label",
				color = "text.base",
				font_size = 12,
				flex = 1,
				min_width = 0,
				ellipsize = true,
			}),
		}),
	})

	local body_max_h = math.max(120, outer_h - header_h - footer_h - 2)
	local body = ui.scroll({
		key = "portal-body-scroll",
		width = width,
		max_height = body_max_h,
		axis = "vertical",
	}, {
		ui.col({
			key = "portal-body",
			width = width,
			padding = { v = BODY_PAD_V, h = BODY_PAD_H },
			gap = SECTION_GAP,
			bg = body_bg,
		}, {
			requester_block,
			preview_frame,
			meta_block,
		}),
	})

	local footer_summary = ui.row({
		key = "portal-footer-summary",
		width = if stack_footer then content_width else nil,
		flex = if stack_footer then nil else 1,
		min_width = 0,
		align = "center",
		gap = 8,
		a11y_label = "Apply to " .. target_label,
	}, {
		ui.icon({
			key = "portal-footer-icon",
			name = target_icon,
			size = 15,
			color = "text.base",
		}),
		ui.text("Apply to: " .. target_label, {
			key = "portal-footer-summary-text",
			color = "text.base",
			font_size = 12,
			flex = 1,
			min_width = 0,
			ellipsize = true,
		}),
	})

	local footer_actions = ui.row({
		key = "portal-footer-actions",
		width = if stack_footer then content_width else nil,
		align = "center",
		justify = if stack_footer then "end" else nil,
		gap = 8,
	}, {
		ui.button({
			key = "portal-cancel-btn",
			label = "Cancel",
			a11y_label = "Cancel wallpaper change",
			variant = "default",
			bg = body_bg,
			color = "text.strong",
			border_width = if state.wallpaper_focus == "cancel" then 2 else 1,
			border_color = if state.wallpaper_focus == "cancel" then "border.focus" else "text.muted",
			hover_bg = "hover",
			padding = { v = 6, h = 14 },
			font_size = 12,
			on_press = ui.action("cancel", { request_id = state.request_id }),
		}),
		ui.button({
			key = "portal-apply-btn",
			label = "Apply",
			a11y_label = "Apply wallpaper",
			variant = "default",
			bg = "surface.accent",
			color = "text.inverse",
			border_width = if state.wallpaper_focus == "apply" then 2 else 1,
			border_color = if state.wallpaper_focus == "apply" then "border.focus" else "surface.accent",
			padding = { v = 6, h = 16 },
			font_size = 12,
			on_press = ui.action("confirm_wallpaper", { request_id = state.request_id }),
		}),
	})

	local footer_props: ContainerProps = {
		key = "portal-footer",
		width = width,
		padding = { v = CHROME_PAD_V, h = CHROME_PAD_H },
		align = if stack_footer then "start" else "center",
		justify = if stack_footer then nil else "space-between",
		gap = if stack_footer then 10 else 12,
		bg = chrome_bg,
		corners = { tl = 0, tr = 0, br = inner_radius, bl = inner_radius },
	}
	local footer_children: { ViewNode } = { footer_summary, footer_actions }
	local footer = if stack_footer
		then ui.col(footer_props, footer_children)
		else ui.row(footer_props, footer_children)

	return ui.col({
		key = "kylver-portal-picker-modal",
		width = outer_w,
		padding = border_w,
		gap = 0,
	}, {
		header,
		ui.separator({ key = "portal-header-sep", width = width }),
		body,
		ui.separator({ key = "portal-footer-sep", width = width }),
		footer,
	})
end

local function render_shortcut_row(
	item: ShortcutApprovalItem,
	idx: number,
	state: PortalPickerState,
	content_width: number,
	card_radius: number,
	chrome_bg: string
): ViewNode
	local capturing = state.capturing_shortcut_index == idx
	local focused = state.focused_index == idx
	local chip_label = if capturing
		then "Press keys…"
		elseif item.trigger ~= "" then item.trigger
		else "Unbound"
	local chip_border = if capturing
		then "border.focus"
		elseif item.conflict ~= nil then "text.danger"
		else "border.subtle"
	local chip_bg = if capturing then "surface.accent" else chrome_bg
	local chip_color = if capturing then "text.inverse" else "text.strong"

	local row_children: { ViewNode } = {
		ui.row({
			key = "portal-shortcut-row-top:" .. item.id,
			width = math.max(120, content_width - 20),
			align = "center",
			justify = "space-between",
			gap = 12,
		}, {
			ui.col({
				key = "portal-shortcut-meta:" .. item.id,
				flex = 1,
				min_width = 0,
				gap = 2,
			}, {
				ui.text(item.description, {
					key = "portal-shortcut-desc:" .. item.id,
					color = "text.strong",
					font_size = 13,
					font_weight = "semibold",
					ellipsize = true,
				}),
				ui.text(item.id, {
					key = "portal-shortcut-id:" .. item.id,
					color = "text.base",
					font_size = 11,
					ellipsize = true,
				}),
			}),
			ui.row({
				key = "portal-shortcut-controls:" .. item.id,
				align = "center",
				gap = 8,
			}, {
				ui.button({
					key = "portal-shortcut-capture:" .. item.id,
					label = chip_label,
					a11y_label = "Rebind shortcut " .. item.description,
					variant = "default",
					bg = chip_bg,
					color = chip_color,
					border_width = 1,
					border_color = chip_border,
					padding = { v = 5, h = 10 },
					font_size = 12,
					on_press = ui.action("capture_shortcut", { request_id = state.request_id, id = item.id }),
				}),
				ui.toggle({
					key = "portal-shortcut-toggle:" .. item.id,
					label = "",
					a11y_label = "Enable shortcut " .. item.description,
					checked = item.enabled,
					on_change = ui.action("toggle_shortcut", { request_id = state.request_id, id = item.id }),
				}),
			}),
		}),
	}

	if capturing then
		table.insert(
			row_children,
			ui.row({
				key = "portal-shortcut-quick-picks:" .. item.id,
				align = "center",
				gap = 6,
			}, {
				ui.button({
					key = "portal-shortcut-mouse4:" .. item.id,
					label = "Mouse 4",
					a11y_label = "Bind " .. item.description .. " to Mouse 4",
					variant = "default",
					bg = chrome_bg,
					color = "text.base",
					border_width = 1,
					border_color = "border.subtle",
					min_height = 24,
					padding = { v = 5, h = 10 },
					font_size = 11,
					on_press = ui.action("set_shortcut_trigger", { request_id = state.request_id, id = item.id, trigger = "BTN_SIDE" }),
				}),
				ui.button({
					key = "portal-shortcut-mouse5:" .. item.id,
					label = "Mouse 5",
					a11y_label = "Bind " .. item.description .. " to Mouse 5",
					variant = "default",
					bg = chrome_bg,
					color = "text.base",
					border_width = 1,
					border_color = "border.subtle",
					min_height = 24,
					padding = { v = 5, h = 10 },
					font_size = 11,
					on_press = ui.action("set_shortcut_trigger", { request_id = state.request_id, id = item.id, trigger = "BTN_EXTRA" }),
				}),
				ui.button({
					key = "portal-shortcut-clear:" .. item.id,
					label = "Clear",
					a11y_label = "Clear binding for " .. item.description,
					variant = "default",
					bg = chrome_bg,
					color = "text.base",
					border_width = 1,
					border_color = "border.subtle",
					min_height = 24,
					padding = { v = 5, h = 10 },
					font_size = 11,
					on_press = ui.action("set_shortcut_trigger", { request_id = state.request_id, id = item.id, trigger = "" }),
				}),
			})
		)
	end

	if item.conflict ~= nil then
		table.insert(
			row_children,
			ui.text("Conflicts with " .. item.conflict, {
				key = "portal-shortcut-conflict:" .. item.id,
				color = "text.danger",
				font_size = 11,
				width = math.max(120, content_width - 20),
				wrap = true,
			})
		)
	end

	return ui.col({
		key = "portal-shortcut-row:" .. item.id,
		width = content_width,
		padding = { v = 8, h = 10 },
		gap = 6,
		radius = card_radius,
		bg = chrome_bg,
		border_width = 1,
		border_color = if focused then "border.focus" elseif item.conflict ~= nil then "text.danger" else "border.subtle",
	}, row_children)
end

local function render_global_shortcuts_modal(state: PortalPickerState, ctx: any): any
	local corner_radius: number = if type(ctx.corner_radius) == "number" then ctx.corner_radius else 12
	local radius = math.min(math.max(0, corner_radius), 12)
	local card_radius = math.min(radius, 8)
	local is_light = ctx.is_light == true
	local border_w: number = if type(ctx.card_border_width) == "number" and ctx.card_border_width >= 0
		then math.ceil(ctx.card_border_width)
		else 1
	local outer_w = math.floor(math.min(560, math.max(320, ctx.monitor_width or 1920) * 0.90))
	local outer_h = math.floor(math.max(240, ctx.monitor_height or 1080) * 0.80)
	local width = math.max(160, outer_w - 2 * border_w)
	local inner_radius = math.max(0, radius - border_w)
	local content_width = math.max(160, width - 2 * BODY_PAD_H)
	local chrome_bg = if is_light then "surface.opaque" else "surface.deep"
	local body_bg = if is_light then "surface.raised" else "surface.base"
	local requester_id = if state.app_id ~= "" then state.app_id else "Unknown application"
	local heading = if state.shortcuts_configure_only then "Configure app shortcuts" else "Allow global shortcuts"
	local confirm_label = if state.shortcuts_configure_only then "Save" else "Allow"

	local header = ui.row({
		key = "portal-header",
		width = width,
		padding = { v = CHROME_PAD_V, h = CHROME_PAD_H },
		gap = 10,
		align = "center",
		bg = chrome_bg,
		corners = { tl = inner_radius, tr = inner_radius, br = 0, bl = 0 },
	}, {
		ui.icon({
			key = "portal-header-icon",
			name = "keyboard",
			size = 18,
			color = "text.accent",
		}),
		ui.text(heading, {
			key = "portal-title",
			color = "text.strong",
			font_size = 16,
			font_weight = "bold",
			flex = 1,
			min_width = 0,
			wrap = true,
		}),
	})

	local body_children: { ViewNode } = {
		ui.col({
			key = "portal-requester",
			width = content_width,
			gap = 2,
		}, {
			ui.text("Requested by", {
				key = "portal-requester-label",
				color = "text.muted",
				font_size = 12,
			}),
			ui.text(requester_id, {
				key = "portal-requester-id",
				color = "text.strong",
				font_size = 13,
				font_weight = "semibold",
				width = content_width,
				wrap = true,
			}),
		}),
	}

	if #state.shortcut_items == 0 then
		table.insert(
			body_children,
			ui.box({
				key = "portal-shortcuts-empty",
				width = content_width,
				height = 96,
				bg = chrome_bg,
				border_color = "border.subtle",
				border_width = 1,
				radius = card_radius,
				align = "center",
				justify = "center",
			}, {
				ui.text("No shortcuts requested", {
					key = "portal-shortcuts-empty-label",
					color = "text.base",
					font_size = 13,
				}),
			})
		)
	else
		local rows: { ViewNode } = {}
		for idx, item in ipairs(state.shortcut_items) do
			table.insert(rows, render_shortcut_row(item, idx, state, content_width, card_radius, chrome_bg))
		end
		table.insert(
			body_children,
			ui.scroll({
				key = "portal-shortcuts-scroll",
				width = content_width,
				max_height = math.clamp(outer_h - 210, 120, 380),
				axis = "vertical",
			}, {
				ui.col({
					key = "portal-shortcuts-list",
					width = content_width,
					gap = 8,
				}, rows),
			})
		)
	end

	local body = ui.col({
		key = "portal-body",
		width = width,
		padding = { v = BODY_PAD_V, h = BODY_PAD_H },
		gap = SECTION_GAP,
		bg = body_bg,
	}, body_children)

	local footer = ui.row({
		key = "portal-footer",
		width = width,
		padding = { v = CHROME_PAD_V, h = CHROME_PAD_H },
		align = "center",
		justify = "space-between",
		gap = 12,
		bg = chrome_bg,
		corners = { tl = 0, tr = 0, br = inner_radius, bl = inner_radius },
	}, {
		ui.text("Click a shortcut to rebind or press Esc to cancel capture", {
			key = "portal-shortcuts-hint",
			color = "text.base",
			font_size = 11,
			flex = 1,
			min_width = 0,
			ellipsize = true,
		}),
		ui.row({
			key = "portal-footer-actions",
			align = "center",
			gap = 8,
		}, {
			ui.button({
				key = "portal-cancel-btn",
				label = "Cancel",
				a11y_label = "Cancel shortcut approval",
				variant = "default",
				bg = body_bg,
				color = "text.strong",
				border_width = 1,
				border_color = "text.muted",
				hover_bg = "hover",
				padding = { v = 6, h = 14 },
				font_size = 12,
				on_press = ui.action("cancel", { request_id = state.request_id }),
			}),
			ui.button({
				key = "portal-shortcuts-confirm-btn",
				label = confirm_label,
				a11y_label = confirm_label .. " global shortcuts",
				variant = "default",
				bg = "surface.accent",
				color = "text.inverse",
				border_width = 1,
				border_color = "surface.accent",
				padding = { v = 6, h = 16 },
				font_size = 12,
				on_press = ui.action("confirm_shortcuts", { request_id = state.request_id }),
			}),
		}),
	})

	return ui.col({
		key = "kylver-portal-picker-modal",
		width = outer_w,
		padding = border_w,
		gap = 0,
	}, {
		header,
		ui.separator({ key = "portal-header-sep", width = width }),
		body,
		ui.separator({ key = "portal-footer-sep", width = width }),
		footer,
	})
end

local function render_device_permission_row(
	state: PortalPickerState,
	bit: number,
	icon_name: string,
	title: string,
	desc: string,
	content_width: number,
	card_radius: number,
	chrome_bg: string,
	focused: boolean
): ViewNode
	local checked = bit32.band(state.rd_granted_devices, bit) ~= 0
	return ui.row({
		key = "portal-rd-device:" .. tostring(bit),
		width = content_width,
		padding = { v = 8, h = 10 },
		gap = 10,
		align = "center",
		justify = "space-between",
		radius = card_radius,
		bg = chrome_bg,
		border_width = if focused then 2 else 1,
		border_color = if focused then "border.focus" elseif checked then "accent" else "border.subtle",
	}, {
		ui.row({
			key = "portal-rd-device-info:" .. tostring(bit),
			flex = 1,
			min_width = 0,
			gap = 10,
			align = "center",
		}, {
			ui.icon({
				key = "portal-rd-device-icon:" .. tostring(bit),
				name = icon_name,
				size = 16,
				color = if checked then "text.accent" else "text.muted",
			}),
			ui.col({
				key = "portal-rd-device-text:" .. tostring(bit),
				flex = 1,
				min_width = 0,
				gap = 2,
			}, {
				ui.text(title, {
					key = "portal-rd-device-title:" .. tostring(bit),
					color = "text.strong",
					font_size = 13,
					font_weight = "semibold",
				}),
				ui.text(desc, {
					key = "portal-rd-device-desc:" .. tostring(bit),
					color = "text.base",
					font_size = 11,
					wrap = true,
				}),
			}),
		}),
		ui.toggle({
			key = "portal-rd-device-toggle:" .. tostring(bit),
			label = "",
			a11y_label = title,
			checked = checked,
			on_change = ui.action("toggle_device", { request_id = state.request_id, bit = bit }),
		}),
	})
end

local function render_device_permissions_section(
	state: PortalPickerState,
	content_width: number,
	card_radius: number,
	chrome_bg: string,
	scale: number
): (ViewNode?, number)
	if (state.mode ~= "remote-desktop" and state.mode ~= "input-capture") or state.rd_requested_devices == 0 then
		return nil, 0
	end
	local is_capture = state.mode == "input-capture"
	local section_title = if is_capture then "Captured input" else "Control permissions"
	local rows: { ViewNode } = {
		ui.text(section_title, {
			key = "portal-rd-section-label",
			color = "text.base",
			font_size = 11,
			font_weight = "bold",
		}),
	}
	local bits = requested_device_bits(state)
	local focused_bit = if not state.rd_has_screencast then bits[state.rd_device_focus_index] else nil
	local row_count = 0
	if bit32.band(state.rd_requested_devices, DEVICE_KEYBOARD) ~= 0 then
		row_count = row_count + 1
		table.insert(rows, render_device_permission_row(
			state,
			DEVICE_KEYBOARD,
			"keyboard",
			"Keyboard",
			if is_capture then "Share keystrokes when captured" else "Send keystrokes and keyboard shortcuts",
			content_width,
			card_radius,
			chrome_bg,
			focused_bit == DEVICE_KEYBOARD
		))
	end
	if bit32.band(state.rd_requested_devices, DEVICE_POINTER) ~= 0 then
		row_count = row_count + 1
		table.insert(rows, render_device_permission_row(
			state,
			DEVICE_POINTER,
			"mouse-pointer",
			"Pointer",
			if is_capture then "Share mouse movement, clicks, and scrolling" else "Move the cursor, click, and scroll",
			content_width,
			card_radius,
			chrome_bg,
			focused_bit == DEVICE_POINTER
		))
	end
	if not is_capture and bit32.band(state.rd_requested_devices, DEVICE_TOUCH) ~= 0 then
		row_count = row_count + 1
		table.insert(rows, render_device_permission_row(
			state,
			DEVICE_TOUCH,
			"hand",
			"Touchscreen",
			"Send touch gestures and taps",
			content_width,
			card_radius,
			chrome_bg,
			focused_bit == DEVICE_TOUCH
		))
	end
	local approx_h = math.ceil((18 + row_count * 58) * scale)
	return ui.col({
		key = "portal-rd-permissions",
		width = content_width,
		gap = 6,
	}, rows), approx_h
end

function M.render_modal(state: PortalPickerState, modal_ctx: any): any
	local ctx: any = if type(modal_ctx) == "table" then modal_ctx else {}
	if state.mode == "wallpaper-preview" then
		return render_wallpaper_preview_modal(state, ctx)
	end
	if state.mode == "global-shortcuts" then
		return render_global_shortcuts_modal(state, ctx)
	end
	local is_remote = state.mode == "remote-desktop"
	local is_capture = state.mode == "input-capture"
	local show_sources = (not is_remote and not is_capture) or state.rd_has_screencast
	local corner_radius: number = if type(ctx.corner_radius) == "number" then ctx.corner_radius else 12
	local radius = math.min(math.max(0, corner_radius), 12)
	local card_radius = math.min(radius, 8)
	local tab_radius = math.min(radius, 6)
	local thumb_radius = math.max(0, card_radius - 2)
	local is_light = ctx.is_light == true

	local border_w: number = if type(ctx.card_border_width) == "number" and ctx.card_border_width >= 0
		then math.ceil(ctx.card_border_width)
		else 1
	-- Match manifest width inside the host card's border so dividers span edge to edge.
	local outer_w = math.floor(math.min(560, math.max(320, ctx.monitor_width or 1920) * 0.90))
	local outer_h = math.floor(math.max(240, ctx.monitor_height or 1080) * 0.82)
	local width = math.max(160, outer_w - 2 * border_w)
	local inner_radius = math.max(0, radius - border_w)
	local content_width = math.max(160, width - 2 * BODY_PAD_H)
	local scale = math.max(1, ctx.font_scale or 1)
	local chrome_bg = if is_light then "surface.opaque" else "surface.deep"
	local body_bg = if is_light then "surface.raised" else "surface.base"

	local requester_id = if state.app_id ~= "" then state.app_id else "Unknown application"
	local perms_node, perms_height = render_device_permissions_section(state, content_width, card_radius, chrome_bg, scale)
	local tabs = show_sources and state.allow_monitors and state.allow_windows
	local header_h = math.max(40, math.ceil(22 * scale) + 2 * CHROME_PAD_V)
	local requester_h = estimate_requester_height(requester_id, content_width, scale)
	local monitors, windows = selected_by_kind(state)
	local show_summary = show_sources and state.multiple and (#monitors + #windows > 0)
	local summary_node: ViewNode? = nil
	local summary_height = 0
	if show_summary then
		summary_node, summary_height = render_selection_summary(state, monitors, windows, content_width, scale, card_radius)
	end
	local stack_footer = width < 420 * scale
	local footer_h = if stack_footer
		then math.max(84, 32 + math.ceil(20 * scale) + 10 + 2 * CHROME_PAD_V)
		else math.max(48, 32 + 2 * CHROME_PAD_V)
	local fixed = header_h + 1 + 2 * BODY_PAD_V + requester_h + SECTION_GAP
		+ (if perms_node ~= nil then perms_height + SECTION_GAP else 0)
		+ (if tabs then math.ceil(18 * scale) + 14 + SECTION_GAP else 0)
		+ (if show_summary then summary_height + SECTION_GAP else 0)
		+ (if state.allow_persist then 30 + SECTION_GAP else 0)
		+ 1 + footer_h
	local grid_height = math.clamp(outer_h - fixed, 64, 420)
	local card_width = math.floor((content_width - GRID_GAP) / GRID_COLUMNS)
	local card_height = math.min(90, math.max(80, math.floor(grid_height)))
	local thumb_width = math.max(24, card_width - 2 * CARD_PAD - 2)
	local thumb_height = math.min(math.ceil(thumb_width * 9 / 16), math.max(16, grid_height - 26 - math.ceil(28 * scale)))

	local heading = if is_capture
		then "Allow input capture"
		elseif is_remote and state.rd_has_screencast
		then "Share screen & allow remote control"
		elseif is_remote then "Allow remote control"
		else "Share your screen"
	local header_icon = if is_remote or is_capture then "monitor-smartphone" else "screen-share"

	local header = ui.row({
		key = "portal-header",
		width = width,
		padding = { v = CHROME_PAD_V, h = CHROME_PAD_H },
		gap = 10,
		align = "center",
		bg = chrome_bg,
		corners = { tl = inner_radius, tr = inner_radius, br = 0, bl = 0 },
	}, {
		ui.icon({
			key = "portal-header-icon",
			name = header_icon,
			size = 18,
			color = "text.accent",
		}),
		ui.text(heading, {
			key = "portal-title",
			color = "text.strong",
			font_size = 16,
			font_weight = "bold",
			flex = 1,
			min_width = 0,
			wrap = true,
		}),
	})

	local requester_block = ui.col({
		key = "portal-requester",
		width = content_width,
		gap = 2,
	}, {
		ui.text("Requested by", {
			key = "portal-requester-label",
			color = "text.muted",
			font_size = 12,
			font_weight = "normal",
		}),
		ui.text(requester_id, {
			key = "portal-requester-id",
			color = "text.strong",
			font_size = 13,
			font_weight = "semibold",
			width = content_width,
			min_width = 0,
			wrap = true,
		}),
	})

	local body_children: { any } = { requester_block }
	if perms_node ~= nil then
		table.insert(body_children, perms_node)
	end

	if tabs then
		local mon_count = count_by_kind(state.candidates, "monitor")
		local win_count = count_by_kind(state.candidates, "window")
		local tab_inner_w = math.max(80, content_width - 6)
		local mon_tab_w = math.floor(tab_inner_w / 2)
		local win_tab_w = tab_inner_w - mon_tab_w
		local inner_tab_radius = math.max(0, tab_radius - 3)
		table.insert(
			body_children,
			ui.row({
				key = "portal-source-tabs",
				width = content_width,
				padding = 3,
				bg = chrome_bg,
				radius = tab_radius,
				clip = true,
				border_color = "border.subtle",
				border_width = 1,
			}, {
				render_tab_item(
					"monitor",
					"Monitors (" .. tostring(mon_count) .. ")",
					"monitor",
					state.active_tab == "monitor",
					mon_tab_w,
					inner_tab_radius
				),
				render_tab_item(
					"window",
					"Windows (" .. tostring(win_count) .. ")",
					"app-window",
					state.active_tab == "window",
					win_tab_w,
					inner_tab_radius
				),
			})
		)
	end

	if show_sources then
		local vis = visible_candidates(state)
		if #vis == 0 then
			local empty_msg = if state.active_tab == "window"
				then "No shareable windows available"
				else "No monitors available"
			table.insert(
				body_children,
				ui.box({
					key = "portal-empty-state",
					width = content_width,
					height = math.min(180, grid_height),
					bg = body_bg,
					border_color = "text.muted",
					border_width = 1,
					radius = card_radius,
					align = "center",
					justify = "center",
				}, {
					ui.text(empty_msg, {
						key = "portal-empty-label",
						color = "text.base",
						font_size = 13,
					}),
				})
			)
		else
			local cards: { any } = {}
			for idx, cand in ipairs(vis) do
				local selected = is_selected(state, cand.id)
				local focused = idx == state.focused_index
				table.insert(
					cards,
					render_candidate_card(
						state,
						cand,
						selected,
						focused,
						body_bg,
						card_width,
						card_height,
						thumb_height,
						card_radius,
						thumb_radius
					)
				)
			end

			table.insert(
				body_children,
				ui.scroll({
					key = "portal-candidate-scroll",
					width = content_width,
					max_height = grid_height,
					axis = "vertical",
				}, {
					ui.grid({
						key = "portal-candidate-grid",
						width = content_width,
						columns = GRID_COLUMNS,
						row_gap = GRID_GAP,
						col_gap = GRID_GAP,
					}, cards),
				})
			)
		end
	end

	if summary_node ~= nil then
		table.insert(body_children, summary_node)
	end

	if state.allow_persist then
		table.insert(
			body_children,
			ui.toggle({
				key = "portal-persist-toggle",
				width = content_width,
				padding = 0,
				label = "Remember this selection",
				checked = state.persist,
				on_change = ui.action("toggle_persist"),
			})
		)
	end

	local body_max_h = math.max(120, outer_h - header_h - footer_h - 2)
	local body_col = ui.col({
		key = "portal-body",
		width = width,
		padding = { v = BODY_PAD_V, h = BODY_PAD_H },
		gap = SECTION_GAP,
		bg = body_bg,
	}, body_children)
	local body = if is_remote or is_capture
		then ui.scroll({
			key = "portal-body-scroll",
			width = width,
			max_height = body_max_h,
			axis = "vertical",
		}, { body_col })
		else body_col

	local can_share = if is_remote or is_capture then can_confirm_remote_desktop(state) else #state.selected_ids >= 1
	local share_label = if is_remote and state.rd_has_screencast
		then (if state.rd_granted_devices > 0 then "Share & Allow" else "Share")
		elseif is_remote or is_capture then "Allow"
		elseif state.multiple and #state.selected_ids > 1
		then ("Share (" .. tostring(#state.selected_ids) .. ")")
		else "Share"
	local confirm_action = if is_capture
		then ui.action("confirm_input_capture", { request_id = state.request_id })
		elseif is_remote
		then ui.action("confirm_remote_desktop", { request_id = state.request_id })
		else ui.action("confirm")

	local footer_actions = ui.row({
		key = "portal-footer-actions",
		width = if stack_footer then content_width else nil,
		align = "center",
		justify = if stack_footer then "end" else nil,
		gap = 8,
	}, {
		ui.button({
			key = "portal-cancel-btn",
			label = "Cancel",
			variant = "default",
			bg = body_bg,
			color = "text.strong",
			border_width = 1,
			border_color = "text.muted",
			hover_bg = "hover",
			padding = { v = 6, h = 14 },
			font_size = 12,
			on_press = ui.action("cancel", { request_id = state.request_id }),
		}),
		ui.button({
			key = "portal-share-btn",
			label = share_label,
			variant = "default",
			disabled = not can_share,
			bg = if can_share then "surface.accent" else "surface.opaque",
			color = if can_share then "text.inverse" else "text.strong",
			border_width = 1,
			border_color = if can_share then "surface.accent" else "text.muted",
			opacity = if can_share then 1 else 0.85,
			padding = { v = 6, h = 16 },
			font_size = 12,
			on_press = confirm_action,
		}),
	})

	local footer_props: ContainerProps = {
		key = "portal-footer",
		width = width,
		padding = { v = CHROME_PAD_V, h = CHROME_PAD_H },
		align = if stack_footer then "start" else "center",
		justify = if stack_footer then nil else "space-between",
		gap = if stack_footer then 10 else 12,
		bg = chrome_bg,
		corners = { tl = 0, tr = 0, br = inner_radius, bl = inner_radius },
	}
	local footer_summary_node = if is_capture or (is_remote and not state.rd_has_screencast)
		then ui.row({
			key = "portal-footer-summary",
			width = if stack_footer then content_width else nil,
			flex = if stack_footer then nil else 1,
			min_width = 0,
			align = "center",
			gap = 8,
		}, {
			ui.icon({
				key = "portal-footer-icon",
				name = "shield-alert",
				size = 15,
				color = "text.base",
			}),
			ui.text(
				if is_capture
					then ("Release anytime with " .. state.ic_release_chord)
					else "Control access can be stopped anytime",
				{
					key = "portal-footer-summary-text",
					color = "text.base",
					font_size = 12,
					flex = 1,
					min_width = 0,
					ellipsize = true,
				}
			),
		})
		else render_footer_summary(state, stack_footer, content_width)
	local footer_children: { ViewNode } = {
		footer_summary_node,
		footer_actions,
	}
	local footer = if stack_footer
		then ui.col(footer_props, footer_children)
		else ui.row(footer_props, footer_children)

	return ui.col({
		key = "kylver-portal-picker-modal",
		width = outer_w,
		padding = border_w,
		gap = 0,
	}, {
		header,
		ui.separator({ key = "portal-header-sep", width = width }),
		body,
		ui.separator({ key = "portal-footer-sep", width = width }),
		footer,
	})
end

return M
