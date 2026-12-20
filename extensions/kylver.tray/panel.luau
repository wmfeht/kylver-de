--!strict
-- SPDX-License-Identifier: MIT

-- kylver.tray/panel.luau
-- DBusMenu dropdown and Manage Tray panel builders.

export type TrayItemEntry = {
	service_key: string?,
	bus_name: string?,
	object_path: string?,
	id: string,
	title: string?,
	status: string?,
	icon_name: string?,
	icon_theme_path: string?,
	icon_path: string?,
	is_symbolic: boolean?,
	tooltip_title: string?,
	tooltip_description: string?,
	item_is_menu: boolean?,
	only_menu: boolean?,
	menu_path: string?,
	has_menu: boolean?,
}

export type TrayMenuEntry = {
	id: number,
	label: string?,
	enabled: boolean?,
	visible: boolean?,
	icon_name: string?,
	toggle_type: string?,
	toggle_state: number?,
	is_separator: boolean?,
	children: { TrayMenuEntry }?,
}

export type MenuStackFrame = {
	menu_id: number,
	label: string,
	children: { TrayMenuEntry },
}

local Panel = {}

local DEFAULT_DBUSMENU_WIDTH = 220
local DEFAULT_MANAGE_WIDTH = 276
local DEFAULT_PANEL_MAX_HEIGHT = 400

local function trim(raw: string?): string
	if type(raw) ~= "string" then
		return ""
	end
	return (string.gsub(raw, "^%s*(.-)%s*$", "%1"))
end

local function resolve_panel_width(panel_ctx: PanelCtx?, fallback: number): number
	if type(panel_ctx) == "table" and type(panel_ctx.width) == "number" and panel_ctx.width > 0 then
		return panel_ctx.width
	end
	return fallback
end

local function resolve_panel_max_height(panel_ctx: PanelCtx?, fallback: number): number
	if type(panel_ctx) == "table" and type(panel_ctx.max_height) == "number" and panel_ctx.max_height > 0 then
		return math.min(panel_ctx.max_height, fallback)
	end
	return fallback
end

local function strip_status_icon_suffix(raw: string): (string, boolean)
	local lower = string.lower(raw)
	local start_idx = string.find(lower, "_status_icon_%d+$")
	if start_idx == nil then
		start_idx = string.find(lower, "_status_icon$")
	end
	if start_idx == nil or start_idx <= 1 then
		return raw, false
	end
	local prefix = trim(string.sub(raw, 1, start_idx - 1))
	if prefix == "" then
		return raw, false
	end
	return prefix, true
end

function Panel.is_raw_status_icon_id(raw: string): boolean
	local _, stripped = strip_status_icon_suffix(raw)
	return stripped
end

local function clean_fallback_name(raw: string): string
	local prefix, stripped = strip_status_icon_suffix(raw)
	if not stripped then
		return raw
	end
	local cleaned = trim((string.gsub(prefix, "[_%-]+", " ")))
	if cleaned == "" then
		return raw
	end
	if cleaned == string.lower(cleaned) then
		return string.upper(string.sub(cleaned, 1, 1)) .. string.sub(cleaned, 2)
	end
	return cleaned
end

function Panel.display_name(item: TrayItemEntry): string
	local title = trim(item.title)
	if title ~= "" and not Panel.is_raw_status_icon_id(title) then
		return title
	end

	local tooltip = trim(item.tooltip_title)
	if tooltip ~= "" and not Panel.is_raw_status_icon_id(tooltip) then
		return tooltip
	end

	if title ~= "" then
		return clean_fallback_name(title)
	end

	local id = trim(item.id)
	if id ~= "" then
		return clean_fallback_name(id)
	end

	return item.id
end

-- Rune and SNI actions identify instances; preferences always use the application ID.
function Panel.target_id(item: TrayItemEntry): string
	local service = item.service_key
	return if type(service) == "string" and service ~= "" then service else item.id
end

function Panel.instance_key(item: TrayItemEntry): string
	local service = item.service_key
	if type(service) ~= "string" or service == "" then
		return item.id
	end
	return `{#item.id}:{item.id}{#service}:{service}`
end

local function pin_label(name: string, pinned: boolean?): string
	return if pinned then `Unpin {name} from bar` else `Pin {name} to bar`
end

-- The scrollable manager is also the overflow surface on short bars. Keep the
-- same activation and menu targets there, leaving wheel events for the list.
function Panel.item_actions(props: ContainerProps, item: TrayItemEntry, monitor: string?)
	local target = Panel.target_id(item)
	local title = Panel.display_name(item)
	local has_menu = item.has_menu
	if has_menu == nil then
		has_menu = type(item.menu_path) == "string" and item.menu_path ~= "" and item.menu_path ~= "/"
	end
	props.a11y_label = title
	props.on_press = ui.action("item_activate", {
		id = target,
		item_id = item.id,
		title = title,
		only_menu = item.item_is_menu == true or item.only_menu == true,
		has_menu = has_menu,
		monitor = monitor,
	})
	props.on_secondary_press = ui.action("item_context_menu", {
		id = target,
		item_id = item.id,
		title = title,
		has_menu = has_menu,
		monitor = monitor,
	})
	props.on_middle_press = ui.action("item_secondary_activate", { id = target, item_id = item.id })
end

function Panel.clean_label(raw: string?): string
	if type(raw) ~= "string" then
		return ""
	end
	local placeholder = "\0"
	local escaped = string.gsub(raw, "__", placeholder)
	local stripped = string.gsub(escaped, "_", "")
	return (string.gsub(stripped, placeholder, "_"))
end

function Panel.extract_children(tree: any): { TrayMenuEntry }
	if type(tree) ~= "table" then
		return {}
	end
	if type(tree.children) == "table" then
		return tree.children :: { TrayMenuEntry }
	end
	if #tree > 0 then
		return tree :: { TrayMenuEntry }
	end
	return {}
end

function Panel.current_children(root: any, stack: { MenuStackFrame }): { TrayMenuEntry }
	if #stack > 0 then
		return stack[#stack].children
	end
	return Panel.extract_children(root)
end

function Panel.find_submenu(entries: { TrayMenuEntry }, menu_id: number): (string?, { TrayMenuEntry }?)
	for _, entry in ipairs(entries) do
		if entry.id == menu_id and type(entry.children) == "table" and #entry.children > 0 then
			return Panel.clean_label(entry.label), entry.children
		end
	end
	return nil, nil
end

local function is_visible_entry(entry: TrayMenuEntry): boolean
	if entry.visible == false then
		return false
	end
	if entry.is_separator == true then
		return true
	end
	local label = Panel.clean_label(entry.label)
	return label ~= "" or (type(entry.children) == "table" and #entry.children > 0)
end

function Panel.render_dbusmenu(
	item_title: string?,
	root: any,
	stack: { MenuStackFrame },
	panel_ctx: PanelCtx?,
	item_config_id: string?,
	is_pinned: boolean?
): ViewNode
	local inner_width = resolve_panel_width(panel_ctx, DEFAULT_DBUSMENU_WIDTH)
	local inner_max_height = resolve_panel_max_height(panel_ctx, DEFAULT_PANEL_MAX_HEIGHT)
	local entries = Panel.current_children(root, stack)
	local rows: { ViewNode } = {}

	if #stack > 0 then
		local top_frame = stack[#stack]
		table.insert(
			rows,
			ui.menu_row({
				key = "tray-menu-back",
				label = "‹ Back",
				trailing_text = if top_frame.label ~= "" then top_frame.label else nil,
				on_press = ui.action("menu_back"),
			})
		)
		table.insert(rows, ui.separator({ key = "tray-menu-back-sep" }))
	elseif type(item_title) == "string" and item_title ~= "" then
		table.insert(
			rows,
			ui.section_header({
				key = "tray-menu-title",
				title = item_title,
			})
		)
		table.insert(rows, ui.separator({ key = "tray-menu-title-sep" }))
	end

	local visible_entries: { TrayMenuEntry } = {}
	for _, entry in ipairs(entries) do
		if is_visible_entry(entry) then
			table.insert(visible_entries, entry)
		end
	end

	local prev_was_separator = true
	local item_rows: { ViewNode } = {}
	for idx, entry in ipairs(visible_entries) do
		if entry.is_separator == true then
			if not prev_was_separator then
				table.insert(item_rows, ui.separator({ key = "tray-menu-sep:" .. tostring(idx) }))
				prev_was_separator = true
			end
		else
			prev_was_separator = false
			local label = Panel.clean_label(entry.label)
			local disabled = entry.enabled == false
			local has_submenu = type(entry.children) == "table" and #entry.children > 0
			local checked = entry.toggle_state == 1
			local icon_str: string? = nil
			if checked then
				icon_str = "✓"
			elseif type(entry.icon_name) == "string" and entry.icon_name ~= "" then
				icon_str = entry.icon_name
			end

			local press_action: ActionRef? = nil
			if not disabled then
				if has_submenu then
					press_action = ui.action("menu_push_submenu", {
						menu_id = entry.id,
						label = label,
					})
				else
					press_action = ui.action("menu_click_item", {
						menu_id = entry.id,
					})
				end
			end

			table.insert(
				item_rows,
				ui.menu_row({
					key = "tray-menu-item:" .. tostring(entry.id),
					label = label,
					icon = icon_str,
					checked = checked,
					has_submenu = has_submenu,
					disabled = disabled,
					opacity = if disabled then 0.45 else 1.0,
					on_press = press_action,
				})
			)
		end
	end

	while #item_rows > 0 and item_rows[#item_rows].__node == "separator" do
		table.remove(item_rows)
	end

	if #item_rows == 0 then
		table.insert(
			rows,
			ui.text("No menu actions", {
				key = "tray-menu-empty",
				opacity = 0.6,
				padding = { v = 8, h = 10 },
			})
		)
	else
		for _, r in ipairs(item_rows) do
			table.insert(rows, r)
		end
	end

	if #stack == 0 and type(item_config_id) == "string" and item_config_id ~= "" then
		table.insert(rows, ui.separator({ key = "tray-menu-pin-sep" }))
		table.insert(
			rows,
			ui.menu_row({
				key = "tray-menu-toggle-pin",
				label = if is_pinned == true then "Unpin from bar" else "Pin to bar",
				a11y_label = pin_label(item_title or item_config_id, is_pinned),
				icon = "󰐃",
				on_press = ui.action("menu_toggle_pin", { id = item_config_id }),
			})
		)
	end

	return ui.col({
		key = "tray-dbusmenu-popup",
		width = inner_width,
		max_height = inner_max_height,
		gap = 2,
	}, {
		ui.scroll({
			key = "tray-dbusmenu-scroll",
			width = inner_width,
			axis = "vertical",
			max_height = inner_max_height,
			clip = true,
			gap = 2,
		}, rows),
	})
end

local function list_contains(list: { string }, target: string): boolean
	local needle = string.lower(target)
	for _, entry in ipairs(list) do
		if string.lower(entry) == needle then
			return true
		end
	end
	return false
end

local function render_item_icon(item: TrayItemEntry, size: number): ViewNode
	if type(item.icon_path) == "string" and item.icon_path ~= "" then
		return ui.image({
			source = item.icon_path,
			width = size,
			height = size,
			symbolic_tint = item.is_symbolic == true,
			color = if item.is_symbolic == true then "bar.fg" else nil,
			fit = "contain",
		})
	end
	if type(item.icon_name) == "string" and item.icon_name ~= "" then
		return ui.icon({
			name = item.icon_name,
			size = size,
			width = size,
			height = size,
			color = if item.is_symbolic == true then "bar.fg" else nil,
		})
	end
	return ui.icon({
		glyph = "\u{f059}",
		size = size,
		width = size,
		height = size,
		color = "bar.fg",
	})
end

function Panel.render_manage(
	items: { TrayItemEntry },
	pinned: { string },
	hidden: { string },
	panel_ctx: PanelCtx?
): ViewNode
	local inner_width = resolve_panel_width(panel_ctx, DEFAULT_MANAGE_WIDTH)
	local inner_max_height = resolve_panel_max_height(panel_ctx, DEFAULT_PANEL_MAX_HEIGHT)
	local rows: { ViewNode } = {}

	if #items == 0 then
		table.insert(
			rows,
			ui.col({
				key = "tray-manage-empty-box",
				width = inner_width,
				align = "center",
				justify = "center",
				padding = { v = 16, h = 8 },
				gap = 6,
			}, {
				ui.icon({
					glyph = "\u{f01c}",
					size = 18,
					color = "text.muted",
					opacity = 0.6,
				}),
				ui.text("No tray applications running", {
					key = "tray-manage-empty",
					font_size = 12,
					color = "text.muted",
				}),
			})
		)
	else
		for _, item in ipairs(items) do
			local is_pinned = list_contains(pinned, item.id)
			local is_hidden = list_contains(hidden, item.id)
			local display_name = Panel.display_name(item)
			local key = Panel.instance_key(item)
			local app: ContainerProps = {
				key = "tray-manage-app:" .. key,
				flex = 1,
				min_width = 0,
				align = "center",
				gap = 8,
				height = 28,
				tooltip = display_name,
			}
			Panel.item_actions(app, item, if panel_ctx then panel_ctx.monitor_name else nil)

			table.insert(
				rows,
				ui.row({
					key = "tray-manage-row:" .. key,
					width = inner_width,
					align = "center",
					gap = 8,
					padding = { v = 4, h = 6 },
					radius = 6,
					hover_bg = "bg.hover",
				}, {
					ui.row(app, {
						render_item_icon(item, 18),
						ui.text(display_name, {
							key = "tray-manage-label:" .. key,
							flex = 1,
							min_width = 0,
							font_size = 12,
							ellipsize = true,
						}),
					}),
					ui.button({
						key = "tray-manage-hide:" .. key,
						label = "",
						a11y_label = if is_hidden then `Show {display_name} in tray` else `Hide {display_name} from tray`,
						icon = if is_hidden then "\u{f070}" else "\u{f06e}",
						width = 28,
						height = 28,
						padding = { h = 2, v = 2 },
						gap = 0,
						justify = "center",
						align = "center",
						variant = if is_hidden then "ghost" else "default",
						active = false,
						tooltip = if is_hidden then "Show in tray" else "Hide from tray",
						on_press = ui.action("manage_toggle_hide", { id = item.id }),
					}),
					ui.button({
						key = "tray-manage-pin:" .. key,
						label = "",
						a11y_label = pin_label(display_name, is_pinned),
						icon = "\u{f08d}",
						width = 28,
						height = 28,
						padding = { h = 2, v = 2 },
						gap = 0,
						justify = "center",
						align = "center",
						variant = if is_pinned then "primary" else "ghost",
						active = is_pinned,
						tooltip = if is_pinned then "Unpin from bar" else "Pin to bar",
						on_press = ui.action("manage_toggle_pin", { id = item.id }),
					}),
				})
			)
		end
	end

	return ui.col({
		key = "tray-manage-popup",
		width = inner_width,
		max_height = inner_max_height,
		gap = 6,
	}, {
		ui.section_header({
			key = "tray-manage-header",
			width = inner_width,
			title = "System Tray",
			trailing = if #items > 0
				then ui.text(tostring(#items), {
					font_size = 11,
					color = "text.muted",
				})
				else nil,
		}),
		ui.separator({ key = "tray-manage-sep", width = inner_width }),
		ui.scroll({
			key = "tray-manage-scroll",
			width = inner_width,
			axis = "vertical",
			max_height = math.max(40, inner_max_height - 44),
			clip = true,
			gap = 2,
		}, rows),
	})
end

return Panel
