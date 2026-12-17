--!strict
-- SPDX-License-Identifier: MIT

-- kylver.keyboard-layout/init.luau
-- Compact XKB keyboard layout & Fcitx5 input method indicator with click cycling,
-- quick-switcher popup card, and IPC control (zero idle timers, zero process spawning).

local Panel = require("panel")

type ClickAction = Panel.ClickAction
type KeyboardLayoutConfig = Panel.KeyboardLayoutConfig
type XkbLayoutItem = Panel.XkbLayoutItem
type XkbStateData = Panel.XkbStateData
type Fcitx5ImItem = Panel.Fcitx5ImItem
type Fcitx5StateData = Panel.Fcitx5StateData
type KeyboardLayoutState = Panel.KeyboardLayoutState

local EXT_ID = "kylver.keyboard-layout"
local IPC_ALIAS = "keyboard-layout"
local TOPIC_KBD_LAYOUT = "compositor.keyboard_layout_changed"

local M = {}

local function trim(value: any): string
	return Panel.trim(value)
end

local function normalize_config(raw: any): KeyboardLayoutConfig
	local cfg: { [string]: any } = if type(raw) == "table" then raw else {}
	local click_action: ClickAction = if cfg.click_action == "panel" then "panel" else "cycle"
	return {
		always_show = cfg.always_show == true,
		click_action = click_action,
	}
end

local function parse_non_negative_int(raw: any): number?
	local val: any = raw
	if type(val) == "table" then
		local tbl: { [string]: any } = val
		val = tbl.index
	end

	if type(val) == "number" then
		if val ~= val or val == math.huge or val == -math.huge then
			return nil
		end
		if val < 0 or val > 4294967295 or math.floor(val) ~= val then
			return nil
		end
		return val
	elseif type(val) == "string" then
		local cleaned = trim(val)
		if cleaned == "" or string.match(cleaned, "^%d+$") == nil then
			return nil
		end
		local n = tonumber(cleaned)
		if n == nil or n ~= n or n == math.huge or n == -math.huge then
			return nil
		end
		if n < 0 or n > 4294967295 or math.floor(n) ~= n then
			return nil
		end
		return n
	end

	return nil
end

local function extract_monitor(payload: any): string?
	if type(payload) == "string" then
		local cleaned = trim(payload)
		return if cleaned ~= "" then cleaned else nil
	end
	if type(payload) == "table" then
		local tbl: { [string]: any } = payload
		if type(tbl.monitor) == "string" and trim(tbl.monitor) ~= "" then
			return trim(tbl.monitor)
		end
		if type(tbl.monitor_name) == "string" and trim(tbl.monitor_name) ~= "" then
			return trim(tbl.monitor_name)
		end
	end
	return nil
end

local function extract_im_name(raw: any): string?
	local val: any = raw
	if type(val) == "table" then
		local tbl: { [string]: any } = val
		val = tbl.name or tbl.im or tbl.im_name
	end
	if type(val) ~= "string" then
		return nil
	end
	local cleaned = trim(val)
	if cleaned == "" then
		return nil
	end
	return cleaned
end

local function call_succeeded(ok: boolean, res: any): boolean
	if not ok or res == false then
		return false
	end
	if type(res) == "table" then
		local tbl: { [string]: any } = res
		if tbl.ok == false then
			return false
		end
	end
	return true
end

local function looks_like_xkb_table(raw: any): boolean
	if type(raw) ~= "table" then
		return false
	end
	local tbl: { [string]: any } = raw
	return type(tbl.layouts) == "table"
		or type(tbl.active_short_code) == "string"
		or type(tbl.active_name) == "string"
		or type(tbl.active_index) == "number"
end

local function extract_xkb_table(raw: any): { [string]: any }?
	if type(raw) ~= "table" then
		return nil
	end
	local tbl: { [string]: any } = raw
	if type(tbl.input) == "table" then
		local inp: { [string]: any } = tbl.input
		if looks_like_xkb_table(inp.keyboard) then
			return inp.keyboard
		end
	end
	if looks_like_xkb_table(tbl.xkb) then
		return tbl.xkb
	end
	if looks_like_xkb_table(tbl.keyboard) then
		return tbl.keyboard
	end
	if looks_like_xkb_table(tbl) then
		return tbl
	end
	return nil
end

local function compute_xkb_fingerprint(xkb: XkbStateData): string
	local parts: { string } = {
		tostring(xkb.active_index),
		xkb.active_name,
		xkb.active_short_code,
		tostring(#xkb.layouts),
	}
	for _, item in ipairs(xkb.layouts) do
		table.insert(
			parts,
			string.format("%d|%s|%s|%s|%s", item.index, item.code, item.variant, item.name, item.short_code)
		)
	end
	return table.concat(parts, ";")
end

local function apply_xkb_snapshot(state: KeyboardLayoutState, raw: any): boolean
	local src = extract_xkb_table(raw)
	if src == nil then
		return false
	end

	local layouts: { XkbLayoutItem } = state.xkb.layouts
	if type(src.layouts) == "table" then
		local next_layouts: { XkbLayoutItem } = {}
		local raw_layouts: { any } = src.layouts
		for i, entry in ipairs(raw_layouts) do
			if type(entry) == "table" then
				local et: { [string]: any } = entry
				local idx_opt = parse_non_negative_int(et.index)
				local idx = if idx_opt ~= nil then idx_opt else (i - 1)
				local code = trim(et.code)
				local variant = trim(et.variant)
				local name = trim(et.name)
				local short_code = trim(et.short_code)
				if short_code == "" then
					short_code = Panel.short_code_for_xkb(name, if code ~= "" then code else nil)
				end
				if name == "" then
					name = if code ~= "" then code else short_code
				end
				table.insert(next_layouts, {
					index = idx,
					code = code,
					variant = variant,
					name = name,
					short_code = short_code,
				})
			elseif type(entry) == "string" then
				local name = trim(entry)
				if name ~= "" then
					table.insert(next_layouts, {
						index = i - 1,
						code = "",
						variant = "",
						name = name,
						short_code = Panel.short_code_for_xkb(name, nil),
					})
				end
			end
		end
		layouts = next_layouts
	end

	local active_index = state.xkb.active_index
	local parsed_idx = parse_non_negative_int(src.active_index)
	local idx_changed = parsed_idx ~= nil and parsed_idx ~= state.xkb.active_index
	if parsed_idx ~= nil then
		active_index = parsed_idx
	end

	local has_explicit_name = type(src.active_name) == "string"
	local active_name = if has_explicit_name
		then trim(src.active_name)
		elseif idx_changed then ""
		else state.xkb.active_name

	local name_changed = has_explicit_name and active_name ~= state.xkb.active_name
	local active_short_code = if type(src.active_short_code) == "string"
		then trim(src.active_short_code)
		elseif idx_changed or name_changed then ""
		else state.xkb.active_short_code

	-- Match active entry when short_code or name was omitted in a partial payload.
	local matched: XkbLayoutItem? = nil
	for _, item in ipairs(layouts) do
		if item.index == active_index then
			matched = item
			break
		end
	end
	if matched == nil then
		matched = layouts[active_index + 1]
	end

	if active_name == "" and matched ~= nil then
		active_name = matched.name
	end
	if active_short_code == "" then
		if matched ~= nil and matched.short_code ~= "" then
			active_short_code = matched.short_code
		elseif active_name ~= "" then
			local cfg_code: string? = if matched ~= nil and matched.code ~= "" then matched.code else nil
			active_short_code = Panel.short_code_for_xkb(active_name, cfg_code)
		end
	end

	state.xkb = {
		active_index = active_index,
		active_name = active_name,
		active_short_code = active_short_code,
		layouts = layouts,
	}

	local next_fp = compute_xkb_fingerprint(state.xkb)
	if next_fp ~= state.xkb_fingerprint then
		state.xkb_fingerprint = next_fp
		return true
	end
	return false
end

local function is_fcitx5_snapshot(raw: any): boolean
	if type(raw) ~= "table" then
		return false
	end
	local tbl: { [string]: any } = raw
	return tbl.available ~= nil
		or type(tbl.active_im) == "string"
		or type(tbl.short_label) == "string"
		or type(tbl.is_ime_active) == "boolean"
		or type(tbl.input_methods) == "table"
		or type(tbl.groups) == "table"
end

local function normalize_fcitx5_items(raw_list: any): { Fcitx5ImItem }
	local out: { Fcitx5ImItem } = {}
	if type(raw_list) ~= "table" then
		return out
	end
	local list_any: { any } = raw_list
	for _, entry in ipairs(list_any) do
		if type(entry) == "table" then
			local et: { [string]: any } = entry
			local name = trim(et.name)
			if name ~= "" then
				local layout = trim(et.layout)
				local short_label = Panel.ime_short_label(name, et.short_label)
				local is_keyboard = if type(et.is_keyboard) == "boolean"
					then et.is_keyboard
					else not Panel.is_ime_name(name)
				table.insert(out, {
					name = name,
					layout = layout,
					short_label = short_label,
					is_keyboard = is_keyboard,
				})
			end
		elseif type(entry) == "string" then
			local name = trim(entry)
			if name ~= "" then
				table.insert(out, {
					name = name,
					layout = "",
					short_label = Panel.ime_short_label(name, nil),
					is_keyboard = not Panel.is_ime_name(name),
				})
			end
		end
	end
	return out
end

local function compute_fcitx5_fingerprint(fcitx: Fcitx5StateData): string
	local parts: { string } = {
		if fcitx.available then "1" else "0",
		fcitx.active_im,
		fcitx.short_label,
		if fcitx.is_ime_active then "1" else "0",
		tostring(#fcitx.input_methods),
	}
	for _, im in ipairs(fcitx.input_methods) do
		table.insert(
			parts,
			string.format("%s|%s|%s|%s", im.name, im.layout, im.short_label, if im.is_keyboard then "1" else "0")
		)
	end
	return table.concat(parts, ";")
end

local function apply_fcitx5_snapshot(state: KeyboardLayoutState, raw: any): boolean
	if not is_fcitx5_snapshot(raw) then
		return false
	end
	local tbl: { [string]: any } = raw

	local available = if tbl.available ~= nil then (tbl.available == true) else state.fcitx5.available
	local active_im = if type(tbl.active_im) == "string" then trim(tbl.active_im) else state.fcitx5.active_im
	local is_ime_active: boolean
	if type(tbl.is_ime_active) == "boolean" then
		is_ime_active = tbl.is_ime_active
	elseif type(tbl.active_im) == "string" then
		is_ime_active = Panel.is_ime_name(active_im)
	else
		is_ime_active = state.fcitx5.is_ime_active
	end

	local short_label: string
	if type(tbl.short_label) == "string" then
		short_label = Panel.ime_short_label(active_im, tbl.short_label)
	elseif type(tbl.active_im) == "string" then
		short_label = Panel.ime_short_label(active_im, nil)
	else
		short_label = state.fcitx5.short_label
	end

	local input_methods = state.fcitx5.input_methods
	if type(tbl.input_methods) == "table" then
		input_methods = normalize_fcitx5_items(tbl.input_methods)
	elseif type(tbl.groups) == "table" then
		local groups_any: { any } = tbl.groups
		if #groups_any > 0 and type(groups_any[1]) == "table" then
			local first_grp: { [string]: any } = groups_any[1]
			if type(first_grp.items) == "table" then
				input_methods = normalize_fcitx5_items(first_grp.items)
			end
		end
	end
	-- Fallback to first group's items when `input_methods` was empty but `groups` was populated.
	if #input_methods == 0 and type(tbl.groups) == "table" then
		local groups_any: { any } = tbl.groups
		if #groups_any > 0 and type(groups_any[1]) == "table" then
			local first_grp: { [string]: any } = groups_any[1]
			if type(first_grp.items) == "table" then
				input_methods = normalize_fcitx5_items(first_grp.items)
			end
		end
	end

	if not available then
		is_ime_active = false
	end

	state.fcitx5 = {
		available = available,
		active_im = active_im,
		short_label = short_label,
		is_ime_active = is_ime_active,
		input_methods = input_methods,
	}

	local next_fp = compute_fcitx5_fingerprint(state.fcitx5)
	if next_fp ~= state.fcitx5_fingerprint then
		state.fcitx5_fingerprint = next_fp
		return true
	end
	return false
end

local function refresh_xkb(state: KeyboardLayoutState)
	local ok_snap, snap: any = pcall(shell.compositor.snapshot)
	if ok_snap and extract_xkb_table(snap) ~= nil then
		apply_xkb_snapshot(state, snap)
		return
	end
	local ok_inp, inp: any = pcall(shell.compositor.input_snapshot)
	if ok_inp and extract_xkb_table(inp) ~= nil then
		apply_xkb_snapshot(state, inp)
	end
end

local function refresh_fcitx5(state: KeyboardLayoutState)
	local ok, snap: any = pcall(shell.fcitx5.status)
	if ok and is_fcitx5_snapshot(snap) then
		apply_fcitx5_snapshot(state, snap)
	end
end

local function open_panel(state: KeyboardLayoutState, monitor: string?): boolean
	local ok, res: any = pcall(shell.ui.open_panel, EXT_ID, monitor)
	if not call_succeeded(ok, res) then
		return false
	end
	local visible = true
	if type(res) == "table" then
		local res_tbl: { [string]: any } = res
		if type(res_tbl.visible) == "boolean" then
			visible = res_tbl.visible
		end
	end
	if visible then
		state.panel_open = true
		state.panel_open_by_monitor = {}
		if type(monitor) == "string" and monitor ~= "" then
			state.panel_open_by_monitor[monitor] = true
		end
	else
		state.panel_open = false
		state.panel_open_by_monitor = {}
	end
	return true
end

local function close_panel(state: KeyboardLayoutState): boolean
	local ok, res: any = pcall(shell.ui.close_panel, EXT_ID)
	if not call_succeeded(ok, res) then
		return false
	end
	state.panel_open = false
	state.panel_open_by_monitor = {}
	return true
end

local function sync_toggle_panel(state: KeyboardLayoutState, monitor: string?): boolean
	local ok, res: any = pcall(shell.ui.toggle_panel, EXT_ID, monitor)
	if not call_succeeded(ok, res) then
		return false
	end
	local next_open = not state.panel_open
	if type(res) == "table" then
		local res_tbl: { [string]: any } = res
		if type(res_tbl.visible) == "boolean" then
			next_open = res_tbl.visible
		end
	end
	if next_open then
		state.panel_open = true
		state.panel_open_by_monitor = {}
		if type(monitor) == "string" and monitor ~= "" then
			state.panel_open_by_monitor[monitor] = true
		end
	else
		state.panel_open = false
		state.panel_open_by_monitor = {}
	end
	return true
end

local function cycle_xkb(state: KeyboardLayoutState): boolean
	local ok, res: any = pcall(shell.compositor.cycle_xkb_layout)
	if not call_succeeded(ok, res) then
		return false
	end
	if extract_xkb_table(res) ~= nil then
		apply_xkb_snapshot(state, res)
	end
	return true
end

local function cycle_fcitx5(state: KeyboardLayoutState): boolean
	local ok, res: any = pcall(shell.fcitx5.cycle)
	if not call_succeeded(ok, res) then
		return false
	end
	if is_fcitx5_snapshot(res) then
		apply_fcitx5_snapshot(state, res)
	else
		refresh_fcitx5(state)
	end
	return true
end

local function cycle_primary(state: KeyboardLayoutState): (boolean, string)
	if Panel.has_multi_fcitx5(state) then
		return cycle_fcitx5(state), "fcitx5"
	end
	return cycle_xkb(state), "xkb"
end

local function select_xkb_layout(state: KeyboardLayoutState, index: number): boolean
	local ok, res: any = pcall(shell.compositor.set_xkb_layout, index)
	if not call_succeeded(ok, res) then
		return false
	end
	if extract_xkb_table(res) ~= nil then
		apply_xkb_snapshot(state, res)
		return true
	end
	-- Optimistically reflect the selected slot until compositor.keyboard_layout_changed confirms.
	for _, item in ipairs(state.xkb.layouts) do
		if item.index == index then
			state.xkb.active_index = item.index
			state.xkb.active_name = item.name
			state.xkb.active_short_code = item.short_code
			state.xkb_fingerprint = compute_xkb_fingerprint(state.xkb)
			return true
		end
	end
	if #state.xkb.layouts == 0 then
		state.xkb.active_index = index
		state.xkb_fingerprint = compute_xkb_fingerprint(state.xkb)
	end
	return true
end

local function select_fcitx5_im(state: KeyboardLayoutState, name: string): boolean
	local ok, res: any = pcall(shell.fcitx5.set_im, name)
	if not call_succeeded(ok, res) then
		return false
	end
	if is_fcitx5_snapshot(res) then
		apply_fcitx5_snapshot(state, res)
	else
		refresh_fcitx5(state)
	end
	return true
end

local function build_status_payload(state: KeyboardLayoutState): JsonValue
	local resolved = Panel.resolve_indicator(state)
	local layouts_out: { JsonValue } = {}
	for _, entry in ipairs(state.xkb.layouts) do
		local item: JsonObject = {
			index = entry.index,
			code = entry.code,
			variant = entry.variant,
			name = entry.name,
			short_code = entry.short_code,
		}
		table.insert(layouts_out, item)
	end

	local ims_out: { JsonValue } = {}
	for _, im in ipairs(state.fcitx5.input_methods) do
		local item: JsonObject = {
			name = im.name,
			layout = im.layout,
			short_label = im.short_label,
			is_keyboard = im.is_keyboard,
		}
		table.insert(ims_out, item)
	end

	local xkb_obj: JsonObject = {
		active_index = state.xkb.active_index,
		active_name = state.xkb.active_name,
		active_short_code = state.xkb.active_short_code,
		layout_count = #state.xkb.layouts,
		layouts = layouts_out,
	}
	local fcitx5_obj: JsonObject = {
		available = state.fcitx5.available,
		active_im = state.fcitx5.active_im,
		short_label = state.fcitx5.short_label,
		is_ime_active = state.fcitx5.is_ime_active,
		im_count = #state.fcitx5.input_methods,
		input_methods = ims_out,
	}

	local status: JsonObject = {
		ok = true,
		visible = Panel.should_show_bar(state),
		always_show = state.config.always_show,
		click_action = state.config.click_action,
		panel_open = state.panel_open,
		label = resolved.label,
		name = resolved.name,
		source = resolved.source,
		ime_active = resolved.ime_active,
		xkb = xkb_obj,
		fcitx5 = fcitx5_obj,
	}
	return status
end

function M.init(ctx: InitCtx): KeyboardLayoutState
	local state: KeyboardLayoutState = {
		config = normalize_config(ctx.config),
		xkb = {
			active_index = 0,
			active_name = "",
			active_short_code = "",
			layouts = {},
		},
		fcitx5 = {
			available = false,
			active_im = "",
			short_label = "",
			is_ime_active = false,
			input_methods = {},
		},
		panel_open = false,
		panel_open_by_monitor = {},
		xkb_fingerprint = "",
		fcitx5_fingerprint = "",
		destroyed = false,
	}

	pcall(shell.compositor.on_change)
	pcall(shell.on, TOPIC_KBD_LAYOUT)
	pcall(shell.fcitx5.on_change)
	pcall(shell.ipc.register, EXT_ID)
	pcall(shell.ipc.register, IPC_ALIAS)

	refresh_xkb(state)
	refresh_fcitx5(state)
	return state
end

function M.render_bar(state: KeyboardLayoutState, monitor_ctx: MonitorCtx): ViewNode?
	if state.destroyed then
		return nil
	end

	local mon: string? = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else nil

	local was_any_open = false
	for _, is_open in pairs(state.panel_open_by_monitor) do
		if is_open then
			was_any_open = true
			break
		end
	end

	local mon_open = monitor_ctx.panel_open == true
	if mon ~= nil then
		state.panel_open_by_monitor[mon] = mon_open
	end

	local any_open = false
	for _, is_open in pairs(state.panel_open_by_monitor) do
		if is_open then
			any_open = true
			break
		end
	end

	if any_open and not state.panel_open then
		state.panel_open = true
	elseif was_any_open and not any_open then
		state.panel_open = false
	end

	return Panel.render_bar(state, monitor_ctx)
end

function M.render_panel(state: KeyboardLayoutState, panel_ctx: PanelCtx): ViewNode?
	if state.destroyed then
		return nil
	end
	if not state.panel_open then
		state.panel_open = true
		state.panel_open_by_monitor = {}
	end
	if type(panel_ctx.monitor_name) == "string" and panel_ctx.monitor_name ~= "" then
		state.panel_open_by_monitor[panel_ctx.monitor_name] = true
	end
	return Panel.render(state, panel_ctx)
end

function M.on_key(state: KeyboardLayoutState, key_event: ModalKeyEvent): boolean?
	if state.destroyed then
		return false
	end
	local raw: any = key_event
	local key: string? = if type(raw) == "table" and type(raw.key) == "string" then raw.key else nil
	if key == "Escape" or key == "Esc" then
		close_panel(state)
		return true
	end
	return false
end

function M.on_action(state: KeyboardLayoutState, action_id: string, payload: JsonValue)
	if state.destroyed then
		return
	end
	local raw: any = payload

	if action_id == "cycle" or action_id == "cycle_primary" then
		cycle_primary(state)
	elseif action_id == "cycle_xkb" then
		cycle_xkb(state)
	elseif action_id == "toggle_panel" then
		sync_toggle_panel(state, extract_monitor(raw))
	elseif action_id == "open_panel" then
		open_panel(state, extract_monitor(raw))
	elseif action_id == "close_panel" then
		close_panel(state)
	elseif action_id == "primary_click" then
		if state.config.click_action == "panel" then
			sync_toggle_panel(state, extract_monitor(raw))
		else
			cycle_primary(state)
		end
	elseif action_id == "secondary_click" then
		if state.config.click_action == "panel" then
			cycle_primary(state)
		else
			sync_toggle_panel(state, extract_monitor(raw))
		end
	elseif action_id == "select_xkb_layout" or action_id == "set_layout" then
		local idx = parse_non_negative_int(raw)
		if idx ~= nil then
			select_xkb_layout(state, idx)
		end
	elseif action_id == "select_fcitx5_im" or action_id == "set_im" then
		local name = extract_im_name(raw)
		if name ~= nil then
			select_fcitx5_im(state, name)
		end
	end
end

function M.on_event(state: KeyboardLayoutState, topic: string, payload: JsonValue): boolean?
	if state.destroyed then
		return false
	end
	local raw: any = payload

	if topic == TOPIC_KBD_LAYOUT then
		if extract_xkb_table(raw) ~= nil then
			return apply_xkb_snapshot(state, raw)
		end
		refresh_xkb(state)
		return true
	elseif topic == "compositor.changed" then
		if extract_xkb_table(raw) ~= nil then
			return apply_xkb_snapshot(state, raw)
		end
		return false
	elseif topic == "fcitx5.changed" or string.sub(topic, 1, 6) == "fcitx5" then
		if is_fcitx5_snapshot(raw) then
			return apply_fcitx5_snapshot(state, raw)
		end
		refresh_fcitx5(state)
		return true
	end
	return false
end

function M.on_config_changed(state: KeyboardLayoutState, new_config: JsonObject)
	if state.destroyed then
		return
	end
	state.config = normalize_config(new_config)
end

function M.on_ipc(state: KeyboardLayoutState, action: string, args: { JsonValue }): JsonValue
	if state.destroyed then
		return { ok = false, error = "extension destroyed" }
	end

	local arg1: any = if type(args) == "table" then args[1] else nil

	if action == "status" then
		return build_status_payload(state)
	elseif action == "refresh" then
		refresh_xkb(state)
		refresh_fcitx5(state)
		return build_status_payload(state)
	elseif action == "cycle" then
		local target = string.lower(trim(arg1))
		local ok: boolean
		local backend: string
		if target == "xkb" then
			ok = cycle_xkb(state)
			backend = "xkb"
		elseif target == "fcitx5" then
			ok = cycle_fcitx5(state)
			backend = "fcitx5"
		else
			ok, backend = cycle_primary(state)
		end
		local resolved = Panel.resolve_indicator(state)
		return {
			ok = ok,
			backend = backend,
			label = resolved.label,
			name = resolved.name,
			ime_active = resolved.ime_active,
		}
	elseif action == "set_layout" then
		local idx = parse_non_negative_int(arg1)
		if idx == nil then
			return {
				ok = false,
				error = "set_layout requires a non-negative integer index",
			}
		end
		local ok = select_xkb_layout(state, idx)
		local resolved = Panel.resolve_indicator(state)
		return {
			ok = ok,
			index = idx,
			active_index = state.xkb.active_index,
			active_name = state.xkb.active_name,
			active_short_code = state.xkb.active_short_code,
			label = resolved.label,
		}
	elseif action == "set_im" then
		local name = extract_im_name(arg1)
		if name == nil then
			return {
				ok = false,
				error = "set_im requires a non-empty input method name",
			}
		end
		local ok = select_fcitx5_im(state, name)
		local resolved = Panel.resolve_indicator(state)
		return {
			ok = ok,
			name = name,
			active_im = state.fcitx5.active_im,
			short_label = state.fcitx5.short_label,
			is_ime_active = state.fcitx5.is_ime_active,
			label = resolved.label,
		}
	elseif action == "open" or action == "show" then
		local mon = extract_monitor(arg1)
		local ok = open_panel(state, mon)
		return {
			ok = ok,
			visible = state.panel_open,
			open = state.panel_open,
		}
	elseif action == "close" or action == "hide" then
		local ok = close_panel(state)
		return {
			ok = ok,
			visible = state.panel_open,
			open = state.panel_open,
		}
	elseif action == "toggle" then
		local mon = extract_monitor(arg1)
		local ok = sync_toggle_panel(state, mon)
		return {
			ok = ok,
			visible = state.panel_open,
			open = state.panel_open,
		}
	end

	return {
		ok = false,
		error = "unknown action: " .. tostring(action),
	}
end

function M.destroy(state: KeyboardLayoutState)
	state.destroyed = true
	state.panel_open = false
	state.panel_open_by_monitor = {}
end

return M
