--!strict
-- SPDX-License-Identifier: MIT

type WorkspaceEntry = {
	id: number,
	name: string,
	layout_id: string,
	window_count: number,
	active: boolean,
	urgent: boolean,
}

type DisplaySlot = {
	id: number,
	label: string,
	layout_id: string,
	occupied: boolean,
	active: boolean,
	urgent: boolean,
}

type WorkspacesConfig = {
	min_slots: number?,
	workspace_count: number?,
	show_layout_badge: boolean,
}

type WorkspacesState = {
	config: WorkspacesConfig,
	snapshot_workspace_count: number?,
	live_workspace_count: number?,
	-- The compositor's focused workspace.
	active_workspace: number,
	-- Per-output workspace slices keyed by connector name (e.g. "HDMI-A-1").
	output_workspaces: { [string]: number },
	output_layouts: { [string]: string },
	output_workspace_lists: { [string]: { WorkspaceEntry } },
	output_workspace_maps: { [string]: { [number]: WorkspaceEntry } },
	workspace_switching: string,
	active_layout: string,
	available_layouts: { string },
	workspaces_by_id: { [number]: WorkspaceEntry },
	workspaces_list: { WorkspaceEntry },
}

local EXT_ID = "kylver.workspaces"
local DEFAULT_LAYOUT = "master"

local LAYOUT_GLYPHS: { [string]: string } = {
	master = "󰯌",
	dwindle = "󰕮",
	scroll = "󰝥",
	floating = "󰔶",
}

local LAYOUT_SVGS: { [string]: string } = {
	master = "layout-master",
	dwindle = "layout-dwindle",
	scroll = "layout-scroll",
	floating = "layout-floating",
}

local LAYOUT_LABELS: { [string]: string } = {
	master = "Master",
	dwindle = "Dwindle",
	scroll = "Scroll",
	floating = "Floating",
}

local M = {}

local function clamp_workspace_count(raw: any): number?
	if type(raw) ~= "number" then
		return nil
	end
	return math.clamp(math.floor(raw + 0.5), 1, 10)
end

local function normalize_config(raw: any): WorkspacesConfig
	local cfg = if type(raw) == "table" then raw else {}
	local min_slots = clamp_workspace_count(cfg.min_slots)
	local workspace_count = clamp_workspace_count(cfg.workspace_count)
	if workspace_count == nil and type(cfg.shell) == "table" then
		workspace_count = clamp_workspace_count(cfg.shell.workspace_count)
	end
	local show_layout_badge = cfg.show_layout_badge ~= false
	return {
		min_slots = min_slots,
		workspace_count = workspace_count,
		show_layout_badge = show_layout_badge,
	}
end

local function effective_slot_count(state: WorkspacesState): number
	if state.config.min_slots ~= nil then
		return state.config.min_slots
	end
	if state.live_workspace_count ~= nil then
		return state.live_workspace_count
	end
	if state.snapshot_workspace_count ~= nil then
		return state.snapshot_workspace_count
	end
	if state.config.workspace_count ~= nil then
		return state.config.workspace_count
	end
	return 5
end

local function normalize_layout_slug(layout_id: string): string
	local trimmed = string.match(layout_id, "^%s*(.-)%s*$") or ""
	if trimmed == "" then
		return ""
	end
	local short = string.match(trimmed, "([^%.]+)$") or trimmed
	local lower = string.lower(short)
	if string.sub(lower, 1, 7) == "layout-" then
		return string.sub(lower, 8)
	end
	return lower
end

local function layout_glyph(layout_id: string): string
	local key = normalize_layout_slug(layout_id)
	return LAYOUT_GLYPHS[key] or "󰕮"
end

local function layout_svg(layout_id: string): string
	local key = normalize_layout_slug(layout_id)
	return LAYOUT_SVGS[key] or "layout-grid"
end

local function layout_label(layout_id: string): string
	local key = normalize_layout_slug(layout_id)
	if key == "" then
		return "Master"
	end
	return LAYOUT_LABELS[key] or key
end

local function parse_workspace_entries(
	raw_list: any,
	fallback_layout: string
): ({ [number]: WorkspaceEntry }, { WorkspaceEntry }, WorkspaceEntry?)
	local by_id: { [number]: WorkspaceEntry } = {}
	local list: { WorkspaceEntry } = {}
	local first_active: WorkspaceEntry? = nil
	if type(raw_list) ~= "table" then
		return by_id, list, first_active
	end
	for _, raw_item in ipairs(raw_list) do
		local item: any = raw_item
		if type(item) == "table" and type(item.id) == "number" then
			local id = math.floor(item.id)
			local entry: WorkspaceEntry = {
				id = id,
				name = if type(item.name) == "string" and item.name ~= "" then item.name else tostring(id),
				layout_id = if type(item.layout_id) == "string" and item.layout_id ~= ""
					then item.layout_id
					else fallback_layout,
				window_count = if type(item.window_count) == "number" then math.max(0, math.floor(item.window_count)) else 0,
				active = item.active == true,
				urgent = item.urgent == true,
			}
			by_id[id] = entry
			table.insert(list, entry)
			if entry.active and first_active == nil then
				first_active = entry
			end
		end
	end
	table.sort(list, function(a: WorkspaceEntry, b: WorkspaceEntry): boolean
		return a.id < b.id
	end)
	return by_id, list, first_active
end

local function apply_workspaces_list(state: WorkspacesState, raw_list: { WorkspaceSnapshot })
	if type(raw_list) ~= "table" then
		return
	end
	local by_id, list, first_active = parse_workspace_entries(raw_list, state.active_layout)
	if first_active ~= nil then
		state.active_workspace = first_active.id
		if first_active.layout_id ~= "" then
			state.active_layout = first_active.layout_id
		end
	end
	state.workspaces_by_id = by_id
	state.workspaces_list = list
end

-- The snapshot's `active_workspace` is the focused workspace object; older payloads send its id.
local function focused_workspace_id(raw: any): number?
	local id = if type(raw) == "table" then raw.id else raw
	if type(id) == "number" and id > 0 then
		return math.floor(id)
	end
	return nil
end

local function apply_outputs_workspaces(state: WorkspacesState, raw_outputs: any)
	local ws_map: { [string]: number } = {}
	local layout_map: { [string]: string } = {}
	local lists: { [string]: { WorkspaceEntry } } = {}
	local maps: { [string]: { [number]: WorkspaceEntry } } = {}
	for _, out in ipairs(raw_outputs) do
		if type(out) == "table" and type(out.name) == "string" then
			local out_layout = if type(out.active_layout) == "string" and out.active_layout ~= ""
				then out.active_layout
				else state.active_layout
			if type(out.active_workspace) == "number" and out.active_workspace > 0 then
				ws_map[out.name] = math.floor(out.active_workspace)
			end
			layout_map[out.name] = out_layout
			if type(out.workspaces) == "table" then
				local by_id, list, _ = parse_workspace_entries(out.workspaces, out_layout)
				maps[out.name] = by_id
				lists[out.name] = list
			end
		end
	end
	state.output_workspaces = ws_map
	state.output_layouts = layout_map
	state.output_workspace_lists = lists
	state.output_workspace_maps = maps
end

local function apply_snapshot(state: WorkspacesState, snap: any)
	if type(snap) ~= "table" then
		return
	end
	if type(snap.workspace_switching) == "string" and snap.workspace_switching ~= "" then
		state.workspace_switching = snap.workspace_switching
	end
	local snap_ws_count = clamp_workspace_count(snap.workspace_count)
	if snap_ws_count ~= nil then
		if snap.connected ~= false then
			if snap_ws_count ~= state.snapshot_workspace_count or state.live_workspace_count == nil then
				state.live_workspace_count = snap_ws_count
			end
			state.snapshot_workspace_count = snap_ws_count
		elseif state.live_workspace_count == nil then
			state.live_workspace_count = snap_ws_count
		end
	end
	if type(snap.workspaces) == "table" then
		apply_workspaces_list(state, snap.workspaces)
	end
	local focused = focused_workspace_id(snap.active_workspace)
	if focused ~= nil then
		state.active_workspace = focused
	end
	if type(snap.outputs) == "table" then
		apply_outputs_workspaces(state, snap.outputs)
	end
	if type(snap.active_layout) == "string" and snap.active_layout ~= "" then
		state.active_layout = snap.active_layout
	end
	if type(snap.available_layouts) == "table" then
		local layouts: { string } = {}
		for _, item in ipairs(snap.available_layouts) do
			if type(item) == "string" and item ~= "" then
				table.insert(layouts, item)
			end
		end
		if #layouts > 0 then
			state.available_layouts = layouts
		end
	end
end

local function refresh_compositor(state: WorkspacesState)
	local ok_snap, snap = pcall(shell.compositor.snapshot)
	if ok_snap and type(snap) == "table" then
		apply_snapshot(state, snap)
		return
	end

	local ok_layout, active_layout = pcall(shell.compositor.active_layout)
	if ok_layout and type(active_layout) == "string" and active_layout ~= "" then
		state.active_layout = active_layout
	end

	local ok_ws, ws_list = pcall(shell.compositor.workspaces)
	if ok_ws and type(ws_list) == "table" then
		apply_workspaces_list(state, ws_list)
	end
end

-- The workspace highlighted on `monitor_name`'s bar: the one that output shows, or the focused
-- workspace when the output is unknown.
local function monitor_workspace(state: WorkspacesState, monitor_name: string?): number
	local shown = if monitor_name ~= nil then state.output_workspaces[monitor_name] else nil
	return shown or state.active_workspace
end

local function monitor_layout(state: WorkspacesState, monitor_name: string?): string
	local shown = if monitor_name ~= nil then state.output_layouts[monitor_name] else nil
	if type(shown) == "string" and shown ~= "" then
		return shown
	end
	return state.active_layout
end

local function compute_display_slots(state: WorkspacesState, monitor_name: string?): { DisplaySlot }
	local slots: { DisplaySlot } = {}
	local seen: { [number]: boolean } = {}
	local active_id = monitor_workspace(state, monitor_name)
	local active_layout = monitor_layout(state, monitor_name)
	local by_id = (if monitor_name ~= nil then state.output_workspace_maps[monitor_name] else nil)
		or state.workspaces_by_id
	local list = (if monitor_name ~= nil then state.output_workspace_lists[monitor_name] else nil)
		or state.workspaces_list

	local slot_floor = effective_slot_count(state)
	for id = 1, slot_floor do
		local ws = by_id[id]
		local is_active = active_id == id
		local occupied = ws ~= nil and ws.window_count > 0
		local urgent = ws ~= nil and ws.urgent
		local ws_layout = if ws ~= nil and ws.layout_id ~= "" then ws.layout_id else active_layout
		seen[id] = true
		table.insert(slots, {
			id = id,
			label = if ws ~= nil and ws.name ~= "" then ws.name else tostring(id),
			layout_id = ws_layout,
			occupied = occupied,
			active = is_active,
			urgent = urgent,
		})
	end

	for _, ws in ipairs(list) do
		if not seen[ws.id] and (ws.window_count > 0 or ws.active or ws.urgent or ws.id == active_id) then
			seen[ws.id] = true
			table.insert(slots, {
				id = ws.id,
				label = if ws.name ~= "" then ws.name else tostring(ws.id),
				layout_id = if ws.layout_id ~= "" then ws.layout_id else active_layout,
				occupied = ws.window_count > 0,
				active = ws.id == active_id,
				urgent = ws.urgent,
			})
		end
	end

	table.sort(slots, function(a: DisplaySlot, b: DisplaySlot): boolean
		return a.id < b.id
	end)

	return slots
end

local function extract_wheel_delta(payload: any): number
	if type(payload) == "number" then
		return payload
	end
	if type(payload) == "table" then
		if type(payload.steps_y) == "number" and payload.steps_y ~= 0 then
			return payload.steps_y
		end
		if type(payload.step_y) == "number" and payload.step_y ~= 0 then
			return payload.step_y
		end
		if type(payload.steps) == "number" and payload.steps ~= 0 then
			return payload.steps
		end
		if type(payload.dy) == "number" and payload.dy ~= 0 then
			return payload.dy
		end
		if type(payload.delta_y) == "number" and payload.delta_y ~= 0 then
			return payload.delta_y
		end
		if type(payload.delta) == "number" and payload.delta ~= 0 then
			return payload.delta
		end
	end
	return 0
end

local function next_layout_id(state: WorkspacesState, monitor_name: string?): string
	local list = state.available_layouts
	if #list == 0 then
		return DEFAULT_LAYOUT
	end
	local current = monitor_layout(state, monitor_name)
	for idx, name in ipairs(list) do
		if name == current or normalize_layout_slug(name) == normalize_layout_slug(current) then
			return list[(idx % #list) + 1]
		end
	end
	return list[1]
end

local function json_field(value: JsonValue, key: string): JsonValue
	return if type(value) == "table" then value[key] else nil
end

local function switch_to_workspace(state: WorkspacesState, ws_id: number, monitor_name: string?)
	local normalized = math.max(1, math.floor(ws_id))
	local ok, res
	if monitor_name ~= nil and monitor_name ~= "" then
		local req: { id: number, output: string? } = { id = normalized, output = monitor_name }
		ok, res = pcall(shell.compositor.switch_workspace, req)
	else
		ok, res = pcall(shell.compositor.switch_workspace, normalized)
	end
	if ok and type(json_field(res, "workspaces")) == "table" then
		apply_snapshot(state, res)
		return
	end
	local target_list = if monitor_name ~= nil and monitor_name ~= ""
		then state.output_workspace_lists[monitor_name]
		else state.workspaces_list
	if monitor_name ~= nil and monitor_name ~= "" then
		state.output_workspaces[monitor_name] = normalized
	else
		state.active_workspace = normalized
	end
	if target_list ~= nil then
		for _, ws in ipairs(target_list) do
			ws.active = (ws.id == normalized)
			if ws.active and ws.layout_id ~= "" then
				if monitor_name ~= nil and monitor_name ~= "" then
					state.output_layouts[monitor_name] = ws.layout_id
				else
					state.active_layout = ws.layout_id
				end
			end
		end
	end
	refresh_compositor(state)
end

local function cycle_active_layout(state: WorkspacesState, monitor_name: string?)
	local prev_layout = monitor_layout(state, monitor_name)
	local ok, res
	local opts: { output: string? }? = if monitor_name ~= nil and monitor_name ~= ""
		then { output = monitor_name }
		else nil
	ok, res = pcall(shell.compositor.cycle_layout, opts)
	if ok and (type(json_field(res, "workspaces")) == "table" or type(json_field(res, "active_layout")) == "string") then
		apply_snapshot(state, res)
		return
	elseif ok and type(res) == "string" and res ~= "" then
		if monitor_name ~= nil and monitor_name ~= "" then
			state.output_layouts[monitor_name] = res
		else
			state.active_layout = res
		end
		return
	end
	local fallback_next = next_layout_id(state, monitor_name)
	refresh_compositor(state)
	if monitor_layout(state, monitor_name) == prev_layout then
		if monitor_name ~= nil and monitor_name ~= "" then
			state.output_layouts[monitor_name] = fallback_next
			local out_map = state.output_workspace_maps[monitor_name]
			local out_ws = if out_map ~= nil then out_map[monitor_workspace(state, monitor_name)] else nil
			if out_ws ~= nil then
				out_ws.layout_id = fallback_next
			end
		else
			state.active_layout = fallback_next
			local active_ws = state.workspaces_by_id[state.active_workspace]
			if active_ws ~= nil then
				active_ws.layout_id = fallback_next
			end
		end
	end
end

function M.init(ctx: InitCtx): WorkspacesState
	local cfg = normalize_config(ctx.config)
	local state: WorkspacesState = {
		config = cfg,
		snapshot_workspace_count = nil,
		live_workspace_count = cfg.workspace_count,
		active_workspace = 1,
		output_workspaces = {},
		output_layouts = {},
		output_workspace_lists = {},
		output_workspace_maps = {},
		workspace_switching = "independent",
		active_layout = DEFAULT_LAYOUT,
		available_layouts = { "master", "dwindle", "scroll", "floating" },
		workspaces_by_id = {},
		workspaces_list = {},
	}

	pcall(shell.compositor.on_change, nil)
	pcall(shell.ipc.register, EXT_ID, nil)
	refresh_compositor(state)
	return state
end

local SLOT_SIZE = 24
local SLOT_GAP = 2
local MIN_SLOT_SIZE = 16
local BADGE_WITH_LABEL = 84

-- Leave room for the center cluster and trailing controls. Drop the badge text
-- before compacting the buttons; keep the existing hit targets when they fit.
local function slot_metrics(ctx: MonitorCtx, count: number, badge: boolean): (number, boolean)
	local span = if ctx.vertical then ctx.height else ctx.width
	local budget = if type(span) == "number" and span > 0 then span * 0.4 else math.huge
	local labeled = not ctx.vertical and count * (SLOT_SIZE + SLOT_GAP) + BADGE_WITH_LABEL <= budget
	local buttons = math.max(1, count + (if badge then 1 else 0))
	local extent = math.floor((budget + SLOT_GAP) / buttons) - SLOT_GAP
	return math.clamp(extent, MIN_SLOT_SIZE, SLOT_SIZE), labeled
end

local function render_slot(slot: DisplaySlot, width: number, height: number, monitor_name: string?): ViewNode
	if slot.active then
		local glyph = layout_glyph(slot.layout_id)
		return ui.bar_icon_button({
			key = "ws-" .. tostring(slot.id),
			glyph = glyph,
			svg = layout_svg(slot.layout_id),
			slot = "status",
			active = true,
			opacity = 1.0,
			color = "accent",
			bg = "accent.bg",
			radius = 4,
			width = width,
			height = height,
			tooltip = string.format("Workspace %s (%s) — click to cycle layout", slot.label, layout_label(slot.layout_id)),
			on_press = ui.action("cycle_layout", { id = slot.id, monitor = monitor_name }),
		})
	end

	return ui.bar_icon_button({
		key = "ws-" .. tostring(slot.id),
		label = slot.label,
		slot = "status",
		active = false,
		opacity = if slot.occupied or slot.urgent then 1.0 else 0.55,
		color = if slot.urgent then "urgent" else nil,
		bg = if slot.urgent then "urgent.bg" else nil,
		justify = "center",
		padding = 0,
		radius = 4,
		width = width,
		height = height,
		tooltip = "Switch to workspace " .. slot.label,
		on_press = ui.action("switch_workspace", { id = slot.id, monitor = monitor_name }),
	})
end

local COMPACT_BAR_WIDTH = 720
local COMPACT_VISIBLE_SLOTS = 5

local function compact_slots_for_bar(
	slots: { DisplaySlot },
	ctx: MonitorCtx
): ({ DisplaySlot }, DisplaySlot?)
	local font_scale = if type(ctx.font_scale) == "number" and ctx.font_scale > 0
		then ctx.font_scale
		else 1.0
	if ctx.vertical == true or #slots <= COMPACT_VISIBLE_SLOTS then
		return slots, nil
	end
	if type(ctx.width) ~= "number" or ctx.width <= 0 or ctx.width > COMPACT_BAR_WIDTH * font_scale then
		return slots, nil
	end
	local visible: { DisplaySlot } = {}
	local active_slot: DisplaySlot? = nil
	local active_visible = false
	for idx, slot in ipairs(slots) do
		if idx <= COMPACT_VISIBLE_SLOTS then
			table.insert(visible, slot)
			if slot.active then
				active_visible = true
			end
		elseif slot.active then
			active_slot = slot
		end
	end
	if not active_visible and active_slot ~= nil then
		visible[COMPACT_VISIBLE_SLOTS] = active_slot
	end
	local shown_ids: { [number]: boolean } = {}
	for _, slot in ipairs(visible) do
		shown_ids[slot.id] = true
	end
	local first_hidden: DisplaySlot? = nil
	for _, slot in ipairs(slots) do
		if not shown_ids[slot.id] then
			first_hidden = slot
			break
		end
	end
	return visible, first_hidden
end

function M.render_bar(state: WorkspacesState, monitor_ctx: MonitorCtx): ViewNode
	local monitor_name = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else "primary"
	local vertical = monitor_ctx.vertical == true
	local bar_thickness = if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
		then monitor_ctx.bar_thickness
		else 28

	local all_slots = compute_display_slots(state, monitor_name)
	local slots, first_hidden = compact_slots_for_bar(all_slots, monitor_ctx)
	local hidden_count = #all_slots - #slots
	local compact_badge = hidden_count > 0
	local show_layout_badge = state.config.show_layout_badge and not compact_badge
	local extent, labeled = slot_metrics(monitor_ctx, #slots, show_layout_badge or compact_badge)
	local width = if vertical then bar_thickness else extent
	local height = if vertical then extent else bar_thickness
	local children: { ViewNode } = {}

	for _, slot in ipairs(slots) do
		table.insert(children, render_slot(slot, width, height, monitor_name))
	end

	if compact_badge and first_hidden ~= nil then
		table.insert(
			children,
			ui.bar_icon_button({
				key = "ws-overflow-badge",
				label = "+" .. tostring(hidden_count),
				slot = "status",
				active = false,
				opacity = 0.9,
				padding = { v = 0, h = 4 },
				radius = 4,
				height = height,
				tooltip = tostring(hidden_count) .. " more workspaces (click to switch to " .. first_hidden.label .. ")",
				on_press = ui.action("switch_workspace", { id = first_hidden.id, monitor = monitor_name }),
			})
		)
	end

	if show_layout_badge then
		local active_layout = monitor_layout(state, monitor_name)
		table.insert(
			children,
			ui.bar_icon_button({
				key = "ws-layout-badge",
				glyph = layout_glyph(active_layout),
				svg = layout_svg(active_layout),
				label = if labeled then layout_label(active_layout) else nil,
				slot = "status",
				active = false,
				opacity = 0.85,
				radius = 4,
				width = if labeled then nil else width,
				height = height,
				tooltip = "Active layout: " .. layout_label(active_layout) .. " (click to cycle)",
				on_press = ui.action("cycle_layout", { monitor = monitor_name }),
			})
		)
	end

	local container_props: ContainerProps = {
		key = EXT_ID .. "." .. monitor_name,
		gap = SLOT_GAP,
		align = "center",
		on_wheel = ui.action("wheel_step", { monitor = monitor_name }),
	}

	if vertical then
		return ui.col(container_props, children)
	end
	return ui.row(container_props, children)
end

function M.on_action(state: WorkspacesState, action_id: string, payload: JsonValue)
	local data: { [string]: any } = if type(payload) == "table" then payload :: { [string]: any } else {}

	local monitor = if type(data.monitor) == "string" then data.monitor else nil
	if action_id == "switch_workspace" then
		local raw_id = if type(data.id) == "number" then data.id elseif type(payload) == "number" then payload else nil
		if raw_id ~= nil then
			switch_to_workspace(state, raw_id, monitor)
		end
	elseif action_id == "cycle_layout" then
		cycle_active_layout(state, monitor)
	elseif action_id == "set_layout" then
		local layout_id = if type(data.layout_id) == "string"
			then data.layout_id
			elseif type(payload) == "string" then payload
			else nil
		if layout_id ~= nil and layout_id ~= "" then
			if monitor ~= nil and monitor ~= "" then
				local req: { layout: string, output: string? } = { layout = layout_id, output = monitor }
				pcall(shell.compositor.set_layout, req)
				state.output_layouts[monitor] = layout_id
			else
				pcall(shell.compositor.set_layout, layout_id)
				state.active_layout = layout_id
			end
			refresh_compositor(state)
		end
	elseif action_id == "wheel_step" then
		local delta = extract_wheel_delta(payload)
		if delta == 0 then
			return
		end
		local slots = compute_display_slots(state, monitor)
		if #slots == 0 then
			return
		end
		local current_idx = 1
		for idx, slot in ipairs(slots) do
			if slot.active then
				current_idx = idx
				break
			end
		end
		local step = if delta > 0 then 1 else -1
		local target_idx = math.clamp(current_idx + step, 1, #slots)
		local target = slots[target_idx]
		if target ~= nil and not target.active then
			switch_to_workspace(state, target.id, monitor)
		end
	end
end

function M.on_event(state: WorkspacesState, topic: string, payload: JsonValue): boolean?
	if string.sub(topic, 1, 10) == "compositor" then
		if type(payload) == "table" then
			apply_snapshot(state, payload)
		else
			refresh_compositor(state)
		end
		return true
	end
	return false
end

function M.on_config_changed(state: WorkspacesState, new_config: JsonObject)
	local prev_ws_count = state.config.workspace_count
	local next_cfg = normalize_config(new_config)
	state.config = next_cfg
	if next_cfg.workspace_count ~= nil and (next_cfg.workspace_count ~= prev_ws_count or state.live_workspace_count == nil) then
		state.live_workspace_count = next_cfg.workspace_count
	end
end

function M.on_ipc(state: WorkspacesState, action: string, args: { JsonValue }): JsonValue
	if action == "refresh" then
		refresh_compositor(state)
		return {
			ok = true,
			active_workspace = state.active_workspace,
			active_layout = state.active_layout,
			workspace_count = #state.workspaces_list,
		}
	elseif action == "switch" then
		local target = tonumber(args[1])
		if target == nil then
			return { ok = false, error = "expected numeric workspace id" }
		end
		local raw_monitor = args[2]
		local monitor: string? = if type(raw_monitor) == "string" then raw_monitor else nil
		switch_to_workspace(state, target, monitor)
		return {
			ok = true,
			active_workspace = monitor_workspace(state, monitor),
		}
	elseif action == "cycle_layout" then
		local raw_monitor = args[1]
		local monitor: string? = if type(raw_monitor) == "string" then raw_monitor else nil
		cycle_active_layout(state, monitor)
		return {
			ok = true,
			active_layout = monitor_layout(state, monitor),
		}
	elseif action == "status" then
		return {
			active_workspace = state.active_workspace,
			active_layout = state.active_layout,
			workspace_count = #state.workspaces_list,
		}
	end
	return { ok = false, error = "unknown action: " .. tostring(action) }
end

return M
