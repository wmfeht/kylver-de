--!strict
-- SPDX-License-Identifier: MIT

-- kylver.tray
-- StatusNotifierItem system tray bar strip and DBusMenu / Manage Tray dropdown panel.

local Panel = require("panel")

type TrayItemEntry = Panel.TrayItemEntry
type MenuStackFrame = Panel.MenuStackFrame

type TrayState = {
	items: { TrayItemEntry },
	pinned: { string },
	hidden: { string },
	hide_shell_owned: boolean,
	hovered_by_monitor: { [string]: boolean },
	drawer_extent_by_monitor: { [string]: number },
	drawer_page_by_monitor: { [string]: number },
	popup_mode: ("manage" | "dbusmenu")?,
	saw_host_panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	menu_item_id: string?,
	menu_config_id: string?,
	menu_item_title: string?,
	menu_root: any,
	menu_stack: { MenuStackFrame },
}

local SHELL_OWNED_TRAY_IDS: { [string]: boolean } = {
	["nm-applet"] = true,
	blueman = true,
	["blueman-tray"] = true,
}

local function copy_string_list(raw: any, fallback: { string }): { string }
	if type(raw) ~= "table" then
		local out: { string } = {}
		for _, v in ipairs(fallback) do
			table.insert(out, v)
		end
		return out
	end
	local out: { string } = {}
	for _, v in ipairs(raw) do
		if type(v) == "string" and v ~= "" then
			table.insert(out, v)
		end
	end
	return out
end

local function list_contains(list: { string }, value: string): boolean
	local needle = string.lower(value)
	for _, entry in ipairs(list) do
		if string.lower(entry) == needle then
			return true
		end
	end
	return false
end

local function list_add_unique(list: { string }, value: string): { string }
	local out: { string } = {}
	for _, entry in ipairs(list) do
		table.insert(out, entry)
	end
	if not list_contains(out, value) then
		table.insert(out, value)
	end
	return out
end

local function list_remove(list: { string }, value: string): { string }
	local needle = string.lower(value)
	local out: { string } = {}
	for _, entry in ipairs(list) do
		if string.lower(entry) ~= needle then
			table.insert(out, entry)
		end
	end
	return out
end

local function is_passive(item: TrayItemEntry): boolean
	return string.lower(tostring(item.status or "active")) == "passive"
end

local function is_shell_owned(item_id: string, hide_shell_owned: boolean): boolean
	if not hide_shell_owned then
		return false
	end
	return SHELL_OWNED_TRAY_IDS[string.lower(item_id)] == true
end

local function item_tooltip(item: TrayItemEntry): string
	if type(item.tooltip_title) == "string" then
		local trimmed = (string.gsub(item.tooltip_title, "^%s*(.-)%s*$", "%1"))
		if trimmed ~= "" and not Panel.is_raw_status_icon_id(trimmed) then
			return trimmed
		end
	end
	return Panel.display_name(item)
end

local function filter_managed_items(items: { TrayItemEntry }, hide_shell_owned: boolean): { TrayItemEntry }
	local out: { TrayItemEntry } = {}
	for _, item in ipairs(items) do
		if type(item.id) == "string" and item.id ~= "" then
			if not is_passive(item) and not is_shell_owned(item.id, hide_shell_owned) then
				table.insert(out, item)
			end
		end
	end
	return out
end

local function refresh_items(state: TrayState)
	local ok, raw = pcall(shell.tray.items)
	if ok and type(raw) == "table" then
		if type((raw :: any).items) == "table" then
			state.items = (raw :: any).items :: { TrayItemEntry }
		else
			state.items = raw :: { TrayItemEntry }
		end
	else
		state.items = {}
	end
end

local function apply_config(state: TrayState, cfg: JsonObject?)
	if type(cfg) ~= "table" then
		return
	end
	if cfg.pinned ~= nil then
		state.pinned = copy_string_list(cfg.pinned, {})
	end
	if cfg.hidden ~= nil then
		state.hidden = copy_string_list(cfg.hidden, {})
	end
	if cfg.hide_shell_owned ~= nil then
		state.hide_shell_owned = cfg.hide_shell_owned == true
	end
end

local function tray_icon_size(bar_thickness: number): number
	return math.max(18, math.floor(bar_thickness * 0.65))
end

local function tray_slot_extent(bar_thickness: number): number
	return math.max(27, tray_icon_size(bar_thickness) + 8)
end

local function slot_limit(ctx: MonitorCtx, stride: number, gap: number): number
	if not ctx.vertical then
		return math.huge
	end
	-- The measured span includes the status-slot chevron and its leading gap.
	-- Budget pins and drawer together; standalone Luau hosts may omit the hint.
	-- Leave one pixel of slack. If a neighbour grows until the track is full,
	-- release a slot on the next layout rather than preserving a clipped sibling.
	local available = (ctx.available_bar_span or ctx.height) - 24 * ctx.font_scale - gap - 1
	return math.max(0, math.floor(available / stride))
end

local function chevron_glyph(vertical: boolean, open: boolean): string
	if vertical then
		return if open then "chevron-down" else "chevron-up"
	end
	return if open then ">" else "<"
end

local function render_tray_icon(item: TrayItemEntry, icon_size: number): ViewNode
	if type(item.icon_path) == "string" and item.icon_path ~= "" then
		return ui.image({
			source = item.icon_path,
			width = icon_size,
			height = icon_size,
			symbolic_tint = item.is_symbolic == true,
			color = if item.is_symbolic == true then "bar.fg" else nil,
			fit = "contain",
		})
	end
	if type(item.icon_name) == "string" and item.icon_name ~= "" then
		return ui.icon({
			name = item.icon_name,
			size = icon_size,
			color = if item.is_symbolic == true then "bar.fg" else nil,
		})
	end
	return ui.icon({
		glyph = "\u{f059}",
		size = icon_size,
		color = "bar.fg",
	})
end

local function render_tray_item_slot(
	item: TrayItemEntry,
	bar_thickness: number,
	is_vertical: boolean,
	monitor_name: string,
	interactive: boolean
): ViewNode
	local slot_extent = tray_slot_extent(bar_thickness)
	local props: ContainerProps = {
		key = "tray-item:" .. Panel.instance_key(item),
		width = if is_vertical then bar_thickness else slot_extent,
		height = if is_vertical then slot_extent else bar_thickness,
		align = "center",
		justify = "center",
	}
	local icon = render_tray_icon(item, tray_icon_size(bar_thickness))
	if not interactive then
		return ui.box(props, { icon })
	end

	Panel.item_actions(props, item, monitor_name)
	props.tooltip = item_tooltip(item)
	props.on_wheel = ui.action("item_scroll", { id = Panel.target_id(item), item_id = item.id })
	return ui.box(props, { icon })
end

local function resolve_config_id(state: TrayState, target_id: string, explicit_item_id: any): string?
	if type(explicit_item_id) == "string" and explicit_item_id ~= "" then
		return explicit_item_id
	end
	for _, item in ipairs(state.items) do
		if Panel.target_id(item) == target_id or item.id == target_id then
			return item.id
		end
	end
	return nil
end

local function clear_menu_state(state: TrayState)
	state.popup_mode = nil
	state.saw_host_panel_open = false
	state.panel_open_by_monitor = {}
	state.menu_item_id = nil
	state.menu_config_id = nil
	state.menu_item_title = nil
	state.menu_root = nil
	state.menu_stack = {}
end

local function close_active_popup(state: TrayState)
	local prev_mode = state.popup_mode
	clear_menu_state(state)
	if prev_mode ~= nil then
		pcall(shell.ui.close_popup, prev_mode)
	end
end

local function open_item_menu(
	state: TrayState,
	target_id: string,
	item_config_id: string?,
	title: string?,
	has_menu: boolean,
	monitor: string?
)
	if not has_menu then
		close_active_popup(state)
		pcall(shell.tray.context_menu_fallback, target_id, 0, 0)
		return
	end

	if state.popup_mode == "dbusmenu" and state.menu_item_id == target_id then
		close_active_popup(state)
		return
	end

	local ok, tree = pcall(shell.tray.open_dbusmenu, target_id)
	if ok and type(tree) == "table" then
		local prev_mode = state.popup_mode
		state.popup_mode = "dbusmenu"
		state.saw_host_panel_open = false
		state.panel_open_by_monitor = {}
		state.menu_item_id = target_id
		state.menu_config_id = item_config_id
		state.menu_item_title = title
		state.menu_root = tree
		state.menu_stack = {}
		local ok_open, res = pcall(shell.ui.open_popup, "dbusmenu", monitor)
		if not ok_open or (type(res) == "table" and (res :: any).visible == false) then
			clear_menu_state(state)
			if prev_mode ~= nil then
				pcall(shell.ui.close_popup, prev_mode)
			end
		end
	else
		close_active_popup(state)
		pcall(shell.tray.context_menu_fallback, target_id, 0, 0)
	end
end

local M = {}

function M.init(ctx: InitCtx): TrayState
	local state: TrayState = {
		items = {},
		pinned = copy_string_list(ctx.config.pinned, {}),
		hidden = copy_string_list(ctx.config.hidden, {}),
		hide_shell_owned = if ctx.config.hide_shell_owned ~= nil
			then ctx.config.hide_shell_owned == true
			else true,
		hovered_by_monitor = {},
		drawer_extent_by_monitor = {},
		drawer_page_by_monitor = {},
		popup_mode = nil,
		saw_host_panel_open = false,
		panel_open_by_monitor = {},
		menu_item_id = nil,
		menu_config_id = nil,
		menu_item_title = nil,
		menu_root = nil,
		menu_stack = {},
	}

	shell.on("bar.unmounted")
	pcall(shell.tray.on_change, nil)
	refresh_items(state)
	return state
end

function M.on_event(state: TrayState, topic: string, payload: JsonValue): boolean?
	if topic == "bar.unmounted" and type(payload) == "string" then
		state.hovered_by_monitor[payload] = nil
		state.drawer_extent_by_monitor[payload] = nil
		state.drawer_page_by_monitor[payload] = nil
		state.panel_open_by_monitor[payload] = nil
		return true
	end
	if string.sub(topic, 1, 4) == "tray" then
		if type(payload) == "table" and type((payload :: any).items) == "table" then
			state.items = (payload :: any).items :: { TrayItemEntry }
		else
			refresh_items(state)
		end

		if state.popup_mode == "dbusmenu" and type(state.menu_item_id) == "string" then
			local still_exists = false
			for _, item in ipairs(state.items) do
				if Panel.target_id(item) == state.menu_item_id and not is_passive(item) then
					still_exists = true
					break
				end
			end
			if not still_exists then
				clear_menu_state(state)
				pcall(shell.ui.close_popup, "dbusmenu")
			end
		end
		return true
	end
	return false
end

function M.on_config_changed(state: TrayState, new_config: JsonObject)
	apply_config(state, new_config)
end

function M.render_bar(state: TrayState, monitor_ctx: MonitorCtx): ViewNode
	local mon = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else "primary"
	local mon_open = monitor_ctx.panel_open == true
	state.panel_open_by_monitor[mon] = mon_open
	local any_open = false
	for _, open in pairs(state.panel_open_by_monitor) do
		if open then
			any_open = true
			break
		end
	end
	if any_open then
		state.saw_host_panel_open = true
	elseif state.saw_host_panel_open then
		clear_menu_state(state)
	end

	local managed = filter_managed_items(state.items, state.hide_shell_owned)
	local overflow: { TrayItemEntry } = {}
	local pinned_nodes: { ViewNode } = {}
	local drawer_nodes: { ViewNode } = {}
	local drawer_ids: { string } = {}

	local is_vertical = monitor_ctx.vertical == true
	local thickness = monitor_ctx.bar_thickness or 28
	local drawer_open = state.hovered_by_monitor[mon] == true or (state.popup_mode ~= nil) or any_open
	local gap = 2
	local stride = tray_slot_extent(thickness) + gap
	local limit = slot_limit(monitor_ctx, stride, gap)

	for _, item in ipairs(managed) do
		if not list_contains(state.hidden, item.id) then
			if #pinned_nodes < limit and list_contains(state.pinned, item.id) then
				table.insert(pinned_nodes, render_tray_item_slot(item, thickness, is_vertical, mon, true))
			else
				table.insert(overflow, item)
			end
		end
	end

	-- Page only on the chevron: the icons retain their native SNI wheel actions.
	-- If pins fill the budget, the manager still exposes every application's actions.
	local capacity = math.min(#overflow, limit - #pinned_nodes)
	local pages = if capacity > 0 then math.ceil(#overflow / capacity) else 1
	local page = (state.drawer_page_by_monitor[mon] or 0) % pages
	local first = page * capacity + 1
	for index = first, math.min(first + capacity - 1, #overflow) do
		local item = overflow[index]
		local key = Panel.instance_key(item)
		table.insert(drawer_ids, `{#key}:{key}`)
		table.insert(drawer_nodes, render_tray_item_slot(item, thickness, is_vertical, mon, drawer_open))
	end

	local container_fn: typeof(ui.row) = if is_vertical then ui.col else ui.row
	local extent = if drawer_open then math.max(0, #drawer_nodes * stride - gap) else 0
	-- Hold the old space outside the hover target until Rune reports a fully
	-- collapsed clip. Reopening moves that space back inside and drops the callback.
	if drawer_open or monitor_ctx.reduce_motion then
		state.drawer_extent_by_monitor[mon] = extent
	end
	local held = if drawer_open then 0 else state.drawer_extent_by_monitor[mon] or 0
	local drawer_slot = container_fn({
		key = "tray-drawer-slot",
		align = "center",
		gap = gap,
		translate_x = if not drawer_open and not is_vertical then 8 else 0,
		translate_y = if not drawer_open and is_vertical then 8 else 0,
	}, drawer_nodes)

	local drawer_wrapper = container_fn({
		key = "tray-drawer",
		align = "center",
		justify = "end",
		width = if (not drawer_open and not is_vertical) then 0 else nil,
		height = if (not drawer_open and is_vertical) then 0 else nil,
		clip = true,
		motion = { duration = 0.22, bounce = 0.0 },
		opacity = if drawer_open then 1.0 else 0.0,
		on_collapsed = if held > 0 then ui.action("drawer_collapsed", { monitor = mon }) else nil,
	}, { drawer_slot })

	-- Keep the trailing edge at the chevron across hover and popup changes.
	-- Snap the clip and its hit targets together when slots change size or owner.
	local anchor = container_fn({
		key = `tray-drawer-anchor:{#pinned_nodes}:{thickness}:{is_vertical}:{table.concat(drawer_ids)}`,
		width = if is_vertical then nil else 0,
		height = if is_vertical then 0 else nil,
		margin = if is_vertical then { top = extent } else { left = extent },
		justify = "end",
	}, { drawer_wrapper })

	local chevron = ui.bar_icon_button({
		key = "tray-chevron",
		glyph = chevron_glyph(is_vertical, drawer_open),
		slot = "status",
		active = state.popup_mode == "manage",
		tooltip = if pages > 1 then `Manage tray · Scroll for more ({page + 1}/{pages})` else "Manage tray",
		on_wheel = if pages > 1 then ui.action("drawer_page", { monitor = mon, pages = pages }) else nil,
		on_press = ui.action("toggle_manage", { monitor = mon }),
		on_secondary_press = ui.action("toggle_manage", { monitor = mon }),
	})

	local root_children: { ViewNode } = {
		anchor,
		chevron,
	}
	for _, node in ipairs(pinned_nodes) do
		table.insert(root_children, node)
	end

	return container_fn({
		key = "tray-root",
		align = "center",
		gap = gap,
		margin = if is_vertical then { top = held } else { left = held },
		on_hover_change = ui.action("hover_change", { monitor = mon }),
	}, root_children)
end

function M.render_panel(state: TrayState, panel_ctx: PanelCtx): ViewNode
	local mode: string? = state.popup_mode
	if panel_ctx.panel_id == "manage" or panel_ctx.panel_id == "dbusmenu" then
		mode = panel_ctx.panel_id
	end

	if mode == "dbusmenu" and state.menu_root ~= nil then
		local is_pinned = type(state.menu_config_id) == "string"
			and state.menu_config_id ~= ""
			and list_contains(state.pinned, state.menu_config_id)
		return Panel.render_dbusmenu(
			state.menu_item_title,
			state.menu_root,
			state.menu_stack,
			panel_ctx,
			state.menu_config_id,
			is_pinned
		)
	end

	local managed = filter_managed_items(state.items, state.hide_shell_owned)
	return Panel.render_manage(managed, state.pinned, state.hidden, panel_ctx)
end

function M.on_action(state: TrayState, action_id: string, payload: JsonValue)
	local p: { [string]: any } = if type(payload) == "table" then payload :: { [string]: any } else {}

	if action_id == "hover_change" then
		local mon = if type(p.monitor) == "string" then p.monitor else "primary"
		state.hovered_by_monitor[mon] = p.hovered == true
	elseif action_id == "drawer_page" and type(p.monitor) == "string" and type(p.pages) == "number" and p.pages > 1 then
		local step = tonumber(p.steps_y) or 0
		if step == 0 then
			step = tonumber(p.steps_x) or 0
		end
		local page = state.drawer_page_by_monitor[p.monitor] or 0
		state.drawer_page_by_monitor[p.monitor] = (page - math.sign(step)) % p.pages
	elseif action_id == "drawer_collapsed" and type(p.monitor) == "string" then
		state.drawer_extent_by_monitor[p.monitor] = 0
	elseif action_id == "toggle_manage" then
		if state.popup_mode == "manage" then
			close_active_popup(state)
		else
			local prev_mode = state.popup_mode
			local monitor: string? = if type(p.monitor) == "string" and p.monitor ~= ""
				then p.monitor
				else nil
			clear_menu_state(state)
			state.popup_mode = "manage"
			local ok_open, res = pcall(shell.ui.open_popup, "manage", monitor)
			if not ok_open or (type(res) == "table" and (res :: any).visible == false) then
				clear_menu_state(state)
				if prev_mode ~= nil then
					pcall(shell.ui.close_popup, prev_mode)
				end
			end
		end
	elseif action_id == "item_activate" then
		local target_id = tostring(p.id or "")
		if target_id == "" then
			return
		end
		local monitor: string? = if type(p.monitor) == "string" and p.monitor ~= ""
			then p.monitor
			else nil
		if p.only_menu == true then
			open_item_menu(
				state,
				target_id,
				resolve_config_id(state, target_id, p.item_id),
				p.title,
				p.has_menu == true,
				monitor
			)
		else
			if state.popup_mode ~= nil then
				close_active_popup(state)
			end
			pcall(shell.tray.activate, target_id, 0, 0)
		end
	elseif action_id == "item_context_menu" then
		local target_id = tostring(p.id or "")
		if target_id == "" then
			return
		end
		local monitor: string? = if type(p.monitor) == "string" and p.monitor ~= ""
			then p.monitor
			else nil
		open_item_menu(
			state,
			target_id,
			resolve_config_id(state, target_id, p.item_id),
			p.title,
			p.has_menu == true,
			monitor
		)
	elseif action_id == "item_secondary_activate" then
		local target_id = tostring(p.id or "")
		if target_id ~= "" then
			pcall(shell.tray.secondary_activate, target_id, 0, 0)
		end
	elseif action_id == "item_scroll" then
		local target_id = tostring(p.id or "")
		if target_id == "" then
			return
		end
		local orientation = "vertical"
		local delta = 0
		local sx = tonumber(p.steps_x) or tonumber(p.step_x)
		local sy = tonumber(p.steps_y) or tonumber(p.step_y)
		if sx ~= nil and sx ~= 0 and (sy == nil or sy == 0) then
			orientation = "horizontal"
			delta = sx
		elseif sy ~= nil and sy ~= 0 then
			delta = sy
		elseif type(p.steps) == "number" and p.steps ~= 0 then
			delta = p.steps
		elseif type(p.dy) == "number" and p.dy ~= 0 then
			delta = p.dy
		elseif type(p.dx) == "number" and p.dx ~= 0 then
			orientation = "horizontal"
			delta = p.dx
		elseif type(p.delta) == "number" and p.delta ~= 0 then
			delta = p.delta
		end
		if delta ~= 0 then
			pcall(shell.tray.scroll, target_id, delta, orientation)
		end
	elseif action_id == "menu_push_submenu" then
		local menu_id = p.menu_id
		if type(menu_id) == "number" and state.menu_root ~= nil then
			local current = Panel.current_children(state.menu_root, state.menu_stack)
			local label, children = Panel.find_submenu(current, menu_id)
			if children ~= nil then
				table.insert(state.menu_stack, {
					menu_id = menu_id,
					label = label or tostring(p.label or ""),
					children = children,
				})
			end
		end
	elseif action_id == "menu_back" then
		if #state.menu_stack > 0 then
			table.remove(state.menu_stack)
		end
	elseif action_id == "menu_click_item" then
		local menu_id = p.menu_id
		if type(menu_id) == "number" and type(state.menu_item_id) == "string" then
			pcall(shell.tray.click_menu_item, state.menu_item_id, menu_id)
			clear_menu_state(state)
			pcall(shell.ui.close_popup, "dbusmenu")
		end
	elseif action_id == "menu_toggle_pin" then
		local item_id = p.id
		if type(item_id) == "string" and item_id ~= "" then
			if list_contains(state.pinned, item_id) then
				state.pinned = list_remove(state.pinned, item_id)
			else
				state.pinned = list_add_unique(state.pinned, item_id)
				state.hidden = list_remove(state.hidden, item_id)
			end
			pcall(shell.config.update_self, {
				pinned = state.pinned,
				hidden = state.hidden,
			})
			clear_menu_state(state)
			pcall(shell.ui.close_popup, "dbusmenu")
		end
	elseif action_id == "manage_toggle_hide" then
		local item_id = p.id
		if type(item_id) == "string" and item_id ~= "" then
			if list_contains(state.hidden, item_id) then
				state.hidden = list_remove(state.hidden, item_id)
			else
				state.hidden = list_add_unique(state.hidden, item_id)
				state.pinned = list_remove(state.pinned, item_id)
			end
			pcall(shell.config.update_self, {
				pinned = state.pinned,
				hidden = state.hidden,
			})
		end
	elseif action_id == "manage_toggle_pin" then
		local item_id = p.id
		if type(item_id) == "string" and item_id ~= "" then
			if list_contains(state.pinned, item_id) then
				state.pinned = list_remove(state.pinned, item_id)
			else
				state.pinned = list_add_unique(state.pinned, item_id)
				state.hidden = list_remove(state.hidden, item_id)
			end
			pcall(shell.config.update_self, {
				pinned = state.pinned,
				hidden = state.hidden,
			})
		end
	end
end

return M
