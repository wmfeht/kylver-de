--!strict
-- SPDX-License-Identifier: MIT

local Panel = require("panel")

type NotificationActionEntry = Panel.NotificationActionEntry
type NotificationEntry = Panel.NotificationEntry
type NotificationsState = Panel.NotificationsState

local M = {}

local EXT_ID = "kylver.notifications"
local HISTORY_FETCH_LIMIT = 100

local function normalize_action(raw: any): NotificationActionEntry?
	if type(raw) ~= "table" or type(raw.key) ~= "string" or raw.key == "" then
		return nil
	end
	local label = if type(raw.label) == "string" and raw.label ~= "" then raw.label else raw.key
	local icon_name = if type(raw.icon_name) == "string" and raw.icon_name ~= "" then raw.icon_name else nil
	return {
		key = raw.key,
		label = label,
		icon_name = icon_name,
	}
end

local function normalize_entry(raw: any, active_ids: { [number]: boolean }): NotificationEntry?
	if type(raw) ~= "table" or type(raw.id) ~= "number" then
		return nil
	end
	local id = math.floor(raw.id)
	local actions: { NotificationActionEntry } = {}
	if type(raw.actions) == "table" then
		for _, raw_act in ipairs(raw.actions) do
			local act = normalize_action(raw_act)
			if act ~= nil then
				table.insert(actions, act)
			end
		end
	end

	local glyph: string? = nil
	if type(raw.glyph) == "string" and raw.glyph ~= "" then
		glyph = raw.glyph
	elseif type(raw.overlay) == "table" and type(raw.overlay.glyph) == "string" and raw.overlay.glyph ~= "" then
		glyph = raw.overlay.glyph
	end

	local body_plain = if type(raw.body_plain) == "string"
		then raw.body_plain
		elseif type(raw.body) == "string" then raw.body
		else ""

	local urgency = if type(raw.urgency) == "string" and raw.urgency ~= ""
		then string.lower(raw.urgency)
		else "normal"

	return {
		id = id,
		app_name = if type(raw.app_name) == "string" then raw.app_name else "",
		desktop_entry = if type(raw.desktop_entry) == "string" and raw.desktop_entry ~= ""
			then raw.desktop_entry
			else nil,
		source_origin = if type(raw.source_origin) == "string" and raw.source_origin ~= ""
			then raw.source_origin
			else nil,
		category = if type(raw.category) == "string" and raw.category ~= "" then raw.category else nil,
		app_icon = if type(raw.app_icon) == "string" and raw.app_icon ~= "" then raw.app_icon else nil,
		app_icon_path = if type(raw.app_icon_path) == "string" and raw.app_icon_path ~= ""
			then raw.app_icon_path
			else nil,
		app_icon_symbolic = raw.app_icon_symbolic == true,
		image_path = if type(raw.image_path) == "string" and raw.image_path ~= "" then raw.image_path else nil,
		summary = if type(raw.summary) == "string" then raw.summary else "",
		body_plain = body_plain,
		urgency = urgency,
		actions = actions,
		glyph = glyph,
		created_at_ms = if type(raw.created_at_ms) == "number" then math.floor(raw.created_at_ms) else 0,
		silenced = raw.silenced == true,
		read = raw.read == true,
		is_active = raw.is_active == true or active_ids[id] == true,
	}
end

local function compute_fingerprint(state: NotificationsState): string
	local parts: { string } = {
		if state.owned_dbus then "1" else "0",
		state.owner_name or "",
		if state.dnd then "1" else "0",
		tostring(state.active_count),
		tostring(state.unread_count),
		"M:" .. table.concat(Panel.muted_apps(state), ","),
		"H:" .. tostring(#state.history),
	}

	for _, item in ipairs(state.history) do
		table.insert(
			parts,
			string.format(
				"%d|%s|%s|%s|%d|%s",
				item.id,
				item.app_name,
				item.summary,
				item.urgency,
				item.created_at_ms,
				if item.read then "1" else "0"
			)
		)
	end

	return table.concat(parts, ";")
end

local function update_fingerprint(state: NotificationsState): boolean
	local next_fp = compute_fingerprint(state)
	local changed = next_fp ~= state.fingerprint
	state.fingerprint = next_fp
	return changed
end

local function apply_status_table(state: NotificationsState, status: any)
	if type(status) ~= "table" then
		return
	end
	if type(status.owned_dbus) == "boolean" then
		state.owned_dbus = status.owned_dbus
	elseif type(status.dbus_owned) == "boolean" then
		state.owned_dbus = status.dbus_owned
	end
	if type(status.owner_name) == "string" and status.owner_name ~= "" then
		state.owner_name = status.owner_name
	elseif status.owner_name == nil and (status.owned_dbus == true or status.dbus_owned == true) then
		state.owner_name = nil
	end
	if type(status.dnd) == "boolean" then
		state.dnd = status.dnd
	end
	if type(status.active_count) == "number" then
		state.active_count = math.max(0, math.floor(status.active_count))
	end
	if type(status.unread_count) == "number" then
		state.unread_count = math.max(0, math.floor(status.unread_count))
	end
	if type(status.muted_apps) == "table" then
		local muted: { [string]: boolean } = {}
		for _, app in ipairs(status.muted_apps) do
			if type(app) == "string" and app ~= "" then
				muted[string.lower(app)] = true
			end
		end
		state.muted_apps = muted
	end
end

local function apply_active_list(state: NotificationsState, list: any)
	if type(list) ~= "table" then
		return
	end
	local ids: { [number]: boolean } = {}
	local count = 0
	for _, raw in ipairs(list) do
		if type(raw) == "table" and type(raw.id) == "number" then
			ids[math.floor(raw.id)] = true
			count += 1
		end
	end
	state.active_ids = ids
	state.active_count = count
end

local function apply_history_list(state: NotificationsState, list: any)
	if type(list) ~= "table" then
		return
	end
	local entries: { NotificationEntry } = {}
	for _, raw in ipairs(list) do
		local entry = normalize_entry(raw, state.active_ids)
		if entry ~= nil then
			table.insert(entries, entry)
		end
	end
	state.history = entries
end

local function refresh_all(state: NotificationsState): boolean
	local ok_status, status = pcall(shell.notifications.status)
	if ok_status and type(status) == "table" then
		apply_status_table(state, status)
	else
		local ok_dnd, dnd = pcall(shell.notifications.is_dnd)
		if ok_dnd and type(dnd) == "boolean" then
			state.dnd = dnd
		end
	end

	local ok_active, active = pcall(shell.notifications.list_active)
	if ok_active and type(active) == "table" then
		apply_active_list(state, active)
	end

	local ok_hist, hist = pcall(shell.notifications.list_history, HISTORY_FETCH_LIMIT)
	if ok_hist and type(hist) == "table" then
		apply_history_list(state, hist)
	end

	return update_fingerprint(state)
end

local function is_notification_payload(payload: any): boolean
	if type(payload) ~= "table" then
		return false
	end
	return payload.owned_dbus ~= nil
		or payload.dbus_owned ~= nil
		or payload.dnd ~= nil
		or payload.unread_count ~= nil
		or payload.active_count ~= nil
		or type(payload.muted_apps) == "table"
		or type(payload.history) == "table"
		or type(payload.active) == "table"
		or type(payload.active_toasts) == "table"
end

local function apply_event_payload(state: NotificationsState, payload: any): boolean
	if not is_notification_payload(payload) then
		return refresh_all(state)
	end

	apply_status_table(state, payload)

	local has_active = type(payload.active) == "table" or type(payload.active_toasts) == "table"
	if type(payload.active) == "table" then
		apply_active_list(state, payload.active)
	elseif type(payload.active_toasts) == "table" then
		apply_active_list(state, payload.active_toasts)
	end

	if type(payload.history) == "table" then
		apply_history_list(state, payload.history)
	else
		if not has_active then
			local ok_active, active = pcall(shell.notifications.list_active)
			if ok_active and type(active) == "table" then
				apply_active_list(state, active)
			end
		end
		local ok_hist, hist = pcall(shell.notifications.list_history, HISTORY_FETCH_LIMIT)
		if ok_hist and type(hist) == "table" then
			apply_history_list(state, hist)
		end
	end

	return update_fingerprint(state)
end

local function record_viewed_ids(state: NotificationsState)
	if not state.panel_open then
		return
	end
	for _, item in ipairs(state.history) do
		if not item.read and not Panel.is_item_muted(state, item) then
			state.viewed_ids[item.id] = true
		end
	end
end

local function mark_item_read_local(state: NotificationsState, id: number): boolean
	state.viewed_ids[id] = nil
	for _, item in ipairs(state.history) do
		if item.id == id and not item.read then
			item.read = true
			state.unread_count = math.max(0, state.unread_count - 1)
			return true
		end
	end
	return false
end

local function mark_item_read(state: NotificationsState, id: number): boolean
	local ok, marked = pcall(shell.notifications.mark_read, id)
	if ok and marked == true then
		mark_item_read_local(state, id)
		update_fingerprint(state)
		return true
	end
	return false
end

local function mark_all_items_read(state: NotificationsState): boolean
	local ok = pcall(shell.notifications.mark_all_read)
	if ok then
		state.unread_count = 0
		state.viewed_ids = {}
		for _, item in ipairs(state.history) do
			if not Panel.is_item_muted(state, item) then
				item.read = true
			end
		end
		update_fingerprint(state)
	end
	return ok
end

local function handle_panel_opened(state: NotificationsState, should_refresh: boolean)
	state.panel_open = true
	if should_refresh then
		refresh_all(state)
	end
	record_viewed_ids(state)
end

local function handle_panel_closed(state: NotificationsState)
	state.panel_open = false
	state.saw_host_panel_open = false
	state.panel_open_by_monitor = {}

	local unread_by_id: { [number]: boolean } = {}
	for _, item in ipairs(state.history) do
		if not item.read then
			unread_by_id[item.id] = true
		end
	end

	local ids_to_mark: { number } = {}
	for id, viewed in pairs(state.viewed_ids) do
		if viewed and unread_by_id[id] then
			table.insert(ids_to_mark, id)
		end
	end
	state.viewed_ids = {}

	if #ids_to_mark == 0 then
		return
	end

	table.sort(ids_to_mark)
	local ok, marked = pcall(shell.notifications.mark_read_ids, ids_to_mark)
	if ok and type(marked) == "number" and marked > 0 then
		if marked == #ids_to_mark then
			for _, id in ipairs(ids_to_mark) do
				mark_item_read_local(state, id)
			end
			update_fingerprint(state)
		else
			refresh_all(state)
		end
	end
end

local function remove_local_history_id(state: NotificationsState, id: number)
	local next_hist: { NotificationEntry } = {}
	local unread = 0
	for _, item in ipairs(state.history) do
		if item.id ~= id then
			table.insert(next_hist, item)
			if not item.read then
				unread += 1
			end
		end
	end
	state.history = next_hist
	state.unread_count = unread
	state.active_ids[id] = nil
	state.viewed_ids[id] = nil
end

local function set_dnd_state(state: NotificationsState, desired: boolean?)
	local ok: boolean
	local res: any
	if desired ~= nil then
		ok, res = pcall(shell.notifications.set_dnd, desired)
	else
		ok, res = pcall(shell.notifications.toggle_dnd)
	end
	if ok and type(res) == "boolean" then
		state.dnd = res
		update_fingerprint(state)
	else
		refresh_all(state)
	end
end

function M.init(ctx: InitCtx): NotificationsState
	local cfg = ctx.config or {}
	local group_by_app = cfg.group_by_app ~= false
	local state: NotificationsState = {
		config = cfg,
		show_unread_count = cfg.show_unread_count ~= false,
		group_by_app = group_by_app,
		view_mode = if group_by_app then "grouped" else "all",
		view_mode_overridden = false,
		owned_dbus = true,
		owner_name = nil,
		dnd = false,
		active_count = 0,
		unread_count = 0,
		active_ids = {},
		muted_apps = {},
		history = {},
		collapsed_groups = {},
		viewed_ids = {},
		panel_open = false,
		saw_host_panel_open = false,
		panel_open_by_monitor = {},
		fingerprint = "",
		destroyed = false,
	}

	pcall(shell.notifications.on_change, nil)
	pcall(shell.ipc.register, EXT_ID, nil)
	refresh_all(state)
	return state
end

function M.render_bar(state: NotificationsState, monitor_ctx: MonitorCtx): ViewNode?
	if state.destroyed then
		return nil
	end
	local mon = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else "primary"
	local was_open = state.panel_open
	local was_host_open = state.panel_open_by_monitor[mon] == true
	state.panel_open_by_monitor[mon] = monitor_ctx.panel_open == true
	local any_open = false
	for _, open in pairs(state.panel_open_by_monitor) do
		if open then
			any_open = true
			break
		end
	end
	if any_open then
		state.saw_host_panel_open = true
		if not was_open then
			handle_panel_opened(state, false)
		end
	elseif state.saw_host_panel_open or (was_host_open and was_open) then
		handle_panel_closed(state)
	end
	return Panel.render_bar(state, monitor_ctx)
end

function M.render_panel(state: NotificationsState, panel_ctx: PanelCtx): ViewNode?
	if state.destroyed then
		return nil
	end
	record_viewed_ids(state)
	return Panel.render(state, panel_ctx, nil)
end

function M.on_action(state: NotificationsState, action_id: string, payload: JsonValue)
	if state.destroyed then
		return
	end
	local p: { [string]: any } = if type(payload) == "table" then payload :: { [string]: any } else {}

	if action_id == "toggle_panel" then
		local monitor: string? = if type(p.monitor) == "string" then p.monitor else nil
		local next_open = not state.panel_open
		pcall(shell.ui.toggle_panel, EXT_ID, monitor)
		if next_open then
			handle_panel_opened(state, true)
		else
			handle_panel_closed(state)
		end
	elseif action_id == "toggle_dnd" then
		local desired: boolean? = nil
		if type(payload) == "boolean" then
			desired = payload
		elseif type(p.checked) == "boolean" then
			desired = p.checked
		end
		set_dnd_state(state, desired)
	elseif action_id == "set_view_mode" then
		local value: string? = nil
		if type(payload) == "string" then
			value = payload
		elseif type(p.value) == "string" then
			value = p.value
		end
		if value == "all" or value == "unread" or value == "grouped" then
			state.view_mode = value
			state.view_mode_overridden = true
		end
	elseif action_id == "toggle_group" then
		local group_key = if type(p.group) == "string"
			then p.group
			elseif type(payload) == "string" then payload
			else nil
		if group_key ~= nil and group_key ~= "" then
			state.collapsed_groups[group_key] = not (state.collapsed_groups[group_key] == true)
		end
	elseif action_id == "dismiss_group" then
		if type(p.ids) == "table" then
			for _, raw_id in ipairs(p.ids) do
				local id = tonumber(raw_id)
				if id ~= nil then
					local nid = math.floor(id)
					local ok = pcall(shell.notifications.remove_history, nid)
					if ok then
						remove_local_history_id(state, nid)
					end
				end
			end
			refresh_all(state)
		end
	elseif action_id == "invoke_notification" then
		local id = if type(payload) == "table" then tonumber(p.id) else tonumber(payload)
		if id ~= nil then
			local nid = math.floor(id)
			pcall(shell.notifications.invoke, nid)
			mark_item_read(state, nid)
			refresh_all(state)
		end
	elseif action_id == "invoke_action" then
		local id = tonumber(p.id)
		local key = p.key
		if id ~= nil and type(key) == "string" and key ~= "" then
			local nid = math.floor(id)
			pcall(shell.notifications.invoke_action, nid, key)
			mark_item_read(state, nid)
			refresh_all(state)
		end
	elseif action_id == "mark_read" then
		local id = if type(payload) == "table" then tonumber(p.id) else tonumber(payload)
		if id ~= nil then
			mark_item_read(state, math.floor(id))
			refresh_all(state)
		end
	elseif action_id == "mark_all_read" then
		mark_all_items_read(state)
		refresh_all(state)
	elseif action_id == "remove_history" then
		local id = if type(payload) == "table" then tonumber(p.id) else tonumber(payload)
		if id ~= nil then
			local nid = math.floor(id)
			local ok = pcall(shell.notifications.remove_history, nid)
			if ok then
				remove_local_history_id(state, nid)
			end
			refresh_all(state)
		end
	elseif action_id == "clear_history" then
		local ok = pcall(shell.notifications.clear_history)
		if ok then
			local kept: { NotificationEntry } = {}
			for _, item in ipairs(state.history) do
				if Panel.is_item_muted(state, item) then
					table.insert(kept, item)
				end
			end
			state.history = kept
			state.unread_count = 0
			state.viewed_ids = {}
		end
		refresh_all(state)
	elseif action_id == "toggle_app_muted" then
		if type(p.app_name) == "string" and p.app_name ~= "" then
			local app_name = p.app_name
			local app_key = string.lower(app_name)
			local desired = if type(p.muted) == "boolean"
				then p.muted
				else not (state.muted_apps[app_key] == true)
			local ok = pcall(shell.notifications.set_app_muted, app_name, desired)
			if ok then
				state.muted_apps[app_key] = if desired then true else nil
			end
			refresh_all(state)
		end
	elseif action_id == "send_test" then
		pcall(shell.notifications.send_test)
		refresh_all(state)
	elseif action_id == "open_settings" then
		pcall(shell.ui.open_settings, "notifications")
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then tostring(p.key or "") else tostring(payload or "")
		if key == "Escape" then
			handle_panel_closed(state)
			pcall(shell.ui.close_panel, EXT_ID)
		elseif key == "d" or key == "D" then
			set_dnd_state(state, nil)
		elseif key == "r" or key == "R" then
			refresh_all(state)
		end
	end
end

function M.on_event(state: NotificationsState, topic: string, payload: JsonValue): boolean
	if state.destroyed then
		return false
	end
	if topic == "notifications.changed" then
		return apply_event_payload(state, payload)
	end
	return false
end

function M.on_ipc(state: NotificationsState, action: string, args: { JsonValue }): JsonValue
	if state.destroyed then
		return { ok = false, error = "extension destroyed" }
	end

	if action == "status" then
		return {
			ok = true,
			owned_dbus = state.owned_dbus,
			owner_name = state.owner_name,
			dnd = state.dnd,
			active_count = state.active_count,
			history_count = #Panel.visible_history(state),
			unread_count = Panel.visible_unread_count(state),
			panel_open = state.panel_open,
		}
	elseif action == "toggle" then
		local next_open = not state.panel_open
		if next_open then
			handle_panel_opened(state, true)
		else
			handle_panel_closed(state)
		end
		pcall(shell.ui.toggle_panel, EXT_ID, nil)
		return { ok = true, open = state.panel_open }
	elseif action == "toggle_dnd" then
		set_dnd_state(state, nil)
		return { ok = true, dnd = state.dnd }
	elseif action == "clear" then
		local ok = pcall(shell.notifications.clear_history)
		if ok then
			state.history = {}
			state.unread_count = 0
			state.viewed_ids = {}
		end
		refresh_all(state)
		return { ok = ok, history_count = #state.history }
	elseif action == "dismiss" then
		local raw_id = tonumber(args[1])
		local id: number? = if raw_id ~= nil then math.floor(raw_id) else nil
		local ok, res = pcall(shell.notifications.dismiss, id)
		if ok and res == true and id ~= nil then
			mark_item_read(state, id)
		end
		refresh_all(state)
		return { ok = ok, dismissed = res == true }
	end

	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: NotificationsState, new_config: JsonObject)
	state.config = new_config or {}
	state.show_unread_count = state.config.show_unread_count ~= false
	state.group_by_app = state.config.group_by_app ~= false
	if not state.view_mode_overridden then
		state.view_mode = if state.group_by_app then "grouped" else "all"
	end
end

function M.destroy(state: NotificationsState)
	state.destroyed = true
	state.panel_open = false
end

return M
