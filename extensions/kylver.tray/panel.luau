--!strict
-- SPDX-License-Identifier: MIT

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

export type InlineMenuState = {
	item_key: string?,
	item_id: string?,
	item_title: string?,
	root: any,
	expanded_submenu_ids: { number },
	focus_kind: ("app" | "menu")?,
	focus_app_key: string?,
	focus_menu_id: number?,
	return_label: string?,
}

export type NavStop = {
	kind: "app" | "menu",
	key: string,
	app_key: string,
	app_id: string,
	app_title: string,
	has_menu: boolean,
	only_menu: boolean,
	menu_id: number?,
	has_submenu: boolean,
	depth: number,
}

local Panel = {}

local DEFAULT_DBUSMENU_WIDTH = 240
local DEFAULT_MANAGE_WIDTH = 330
local DEFAULT_PANEL_MAX_HEIGHT = 440

local FALLBACK_APP_ICONS: { [string]: string } = {
	discord = "message-square",
	obs = "video",
	["obs-studio"] = "video",
	steam = "gamepad-2",
	syncthing = "refresh",
	tailscale = "network",
	dropbox = "cloud",
	["folder-open"] = "folder-open",
	["media-playback-pause"] = "pause",
	["preferences-system"] = "settings",
}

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
		return panel_ctx.max_height
	end
	return fallback
end

local function resolve_font_scale(panel_ctx: PanelCtx?): number
	if type(panel_ctx) == "table" and type(panel_ctx.font_scale) == "number" and panel_ctx.font_scale > 0 then
		return math.max(0.75, math.min(2.5, panel_ctx.font_scale))
	end
	return 1.0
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

function Panel.item_has_menu(item: TrayItemEntry): boolean
	if item.has_menu ~= nil then
		return item.has_menu == true
	end
	return type(item.menu_path) == "string" and item.menu_path ~= "" and item.menu_path ~= "/"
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
	local has_menu = Panel.item_has_menu(item)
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

local function list_contains(list: { string }, target: string): boolean
	local needle = string.lower(target)
	for _, entry in ipairs(list) do
		if string.lower(entry) == needle then
			return true
		end
	end
	return false
end

local function number_list_contains(list: { number }, target: number): boolean
	for _, entry in ipairs(list) do
		if entry == target then
			return true
		end
	end
	return false
end

local function resolve_fallback_icon(name: string?): string?
	if type(name) ~= "string" or name == "" then
		return nil
	end
	local lower = string.lower(name)
	return FALLBACK_APP_ICONS[lower] or name
end

local function render_item_icon(item: TrayItemEntry, size: number, tint: string?): ViewNode
	if type(item.icon_path) == "string" and item.icon_path ~= "" then
		return ui.image({
			source = item.icon_path,
			width = size,
			height = size,
			symbolic_tint = item.is_symbolic == true,
			color = if item.is_symbolic == true then tint or "bar.fg" else nil,
			fit = "contain",
		})
	end
	local resolved = resolve_fallback_icon(item.icon_name) or resolve_fallback_icon(item.id)
	if type(resolved) == "string" and resolved ~= "" then
		return ui.icon({
			name = resolved,
			size = size,
			width = size,
			height = size,
			color = tint or "text.base",
		})
	end
	return ui.icon({
		name = "info",
		size = size,
		width = size,
		height = size,
		color = tint or "text.base",
	})
end

local function render_keycap(key: string, label: string?, icon_name: string?, scale: number): ViewNode
	local cap_child: ViewNode
	if type(icon_name) == "string" and icon_name ~= "" then
		cap_child = ui.icon({
			name = icon_name,
			size = 12 * scale,
			color = "text.strong",
		})
	else
		cap_child = ui.text(label or "", {
			font_size = 11,
			font_weight = "medium",
			color = "text.strong",
		})
	end
	return ui.row({
		key = key,
		bg = "surface.raised",
		border_width = 1,
		border_color = "border.base",
		radius = 3,
		min_width = 24 * scale,
		height = 20 * scale,
		padding = { h = 6 * scale, v = 1 * scale },
		align = "center",
		justify = "center",
	}, { cap_child })
end

local function render_footer_hint(
	key: string,
	cap_label: string?,
	cap_icon: string?,
	dest_label: string,
	scale: number
): ViewNode
	return ui.row({
		key = key,
		min_width = 0,
		align = "center",
		gap = 8 * scale,
	}, {
		render_keycap(key .. ":cap", cap_label, cap_icon, scale),
		ui.text(dest_label, {
			font_size = 11,
			color = "text.base",
			ellipsize = true,
			min_width = 0,
		}),
	})
end

local function render_return_footer(
	key_prefix: string,
	width: number,
	esc_label: string,
	left_label: string?,
	scale: number
): ViewNode
	local children: { ViewNode } = {
		render_footer_hint(key_prefix .. "-esc", "Esc", nil, esc_label, scale),
	}
	if type(left_label) == "string" and left_label ~= "" then
		table.insert(children, ui.spacer({ flex = 1 }))
		table.insert(children, render_footer_hint(key_prefix .. "-left", nil, "arrow-left", left_label, scale))
	end
	return ui.col({
		key = key_prefix .. "-footer-wrap",
		width = width,
		gap = 0,
	}, {
		ui.separator({ key = key_prefix .. "-footer-sep", width = width }),
		ui.row({
			key = key_prefix .. "-footer",
			width = width,
			min_height = 30 * scale,
			padding = { top = 8 * scale, bottom = 0, left = 2 * scale, right = 2 * scale },
			align = "center",
			gap = 8 * scale,
		}, children),
	})
end

local function find_menu_entry_label(entries: { TrayMenuEntry }, target_id: number): string?
	for _, entry in ipairs(entries) do
		if entry.id == target_id then
			local label = Panel.clean_label(entry.label)
			return if label ~= "" then label else nil
		end
		if type(entry.children) == "table" then
			local found = find_menu_entry_label(entry.children :: { TrayMenuEntry }, target_id)
			if found ~= nil then
				return found
			end
		end
	end
	return nil
end

function Panel.footer_targets(inline: InlineMenuState?): (string, string?)
	local esc_label = "Close"
	local left_label: string? = nil
	if inline ~= nil then
		if type(inline.item_key) == "string" and inline.item_key ~= "" then
			local depth = #inline.expanded_submenu_ids
			if depth > 1 then
				local parent_id = inline.expanded_submenu_ids[depth - 1]
				local parent_label = find_menu_entry_label(Panel.extract_children(inline.root), parent_id)
				local fallback = if type(inline.item_title) == "string" and inline.item_title ~= ""
					then inline.item_title
					else "Menu"
				local parent = parent_label or fallback
				esc_label = parent
				left_label = parent
			elseif depth == 1 then
				local parent = if type(inline.item_title) == "string" and inline.item_title ~= ""
					then inline.item_title
					else "Menu"
				esc_label = parent
				left_label = parent
			else
				esc_label = "System Tray"
				left_label = "System Tray"
			end
		elseif type(inline.return_label) == "string" and inline.return_label ~= "" then
			esc_label = inline.return_label
			left_label = inline.return_label
		end
	end
	return esc_label, left_label
end

local function collect_menu_stops(
	entries: { TrayMenuEntry },
	expanded_submenu_ids: { number },
	app_key: string,
	app_id: string,
	app_title: string,
	depth: number,
	out: { NavStop }
)
	for _, entry in ipairs(entries) do
		if entry.visible ~= false and entry.is_separator ~= true then
			local label = Panel.clean_label(entry.label)
			local has_submenu = type(entry.children) == "table" and #entry.children > 0
			if (label ~= "" or has_submenu) and entry.enabled ~= false then
				table.insert(out, {
					kind = "menu" :: "menu",
					key = "tray-inline-menu-item:" .. tostring(entry.id),
					app_key = app_key,
					app_id = app_id,
					app_title = app_title,
					has_menu = true,
					only_menu = false,
					menu_id = entry.id,
					has_submenu = has_submenu,
					depth = depth,
				})
				if has_submenu and number_list_contains(expanded_submenu_ids, entry.id) then
					collect_menu_stops(
						entry.children :: { TrayMenuEntry },
						expanded_submenu_ids,
						app_key,
						app_id,
						app_title,
						depth + 1,
						out
					)
				end
			end
		end
	end
end

function Panel.build_nav_stops(items: { TrayItemEntry }, inline: InlineMenuState?): { NavStop }
	local out: { NavStop } = {}
	local expanded_key = if inline ~= nil then inline.item_key else nil
	local expanded_ids = if inline ~= nil then inline.expanded_submenu_ids else {}
	local menu_root = if inline ~= nil then inline.root else nil
	for _, item in ipairs(items) do
		local key = Panel.instance_key(item)
		local target = Panel.target_id(item)
		local title = Panel.display_name(item)
		local has_menu = Panel.item_has_menu(item)
		table.insert(out, {
			kind = "app" :: "app",
			key = "tray-manage-row:" .. key,
			app_key = key,
			app_id = target,
			app_title = title,
			has_menu = has_menu,
			only_menu = item.item_is_menu == true or item.only_menu == true,
			menu_id = nil,
			has_submenu = false,
			depth = 0,
		})
		if expanded_key == key and menu_root ~= nil then
			collect_menu_stops(
				Panel.extract_children(menu_root),
				expanded_ids,
				key,
				target,
				title,
				1,
				out
			)
		end
	end
	return out
end

function Panel.render_dbusmenu(
	item_title: string?,
	root: any,
	stack: { MenuStackFrame },
	panel_ctx: PanelCtx?,
	item_config_id: string?,
	is_pinned: boolean?,
	focus_menu_id: number?
): ViewNode
	local inner_width = resolve_panel_width(panel_ctx, DEFAULT_DBUSMENU_WIDTH)
	local inner_max_height = resolve_panel_max_height(panel_ctx, DEFAULT_PANEL_MAX_HEIGHT)
	local scale = resolve_font_scale(panel_ctx)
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
			local focused = focus_menu_id ~= nil and focus_menu_id == entry.id and not disabled
			local icon_str: string? = nil
			if checked then
				icon_str = "check"
			elseif type(entry.icon_name) == "string" and entry.icon_name ~= "" then
				icon_str = resolve_fallback_icon(entry.icon_name)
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
					bg = if focused then "accent.bg" else nil,
					border_width = 2,
					border_color = if focused then "border.focus" else "transparent",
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
				color = "text.base",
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
				icon = "pin",
				on_press = ui.action("menu_toggle_pin", { id = item_config_id }),
			})
		)
	end

	local esc_label = if #stack > 0 then (item_title or "Back") else "Close"
	local left_label: string? = if #stack > 0 then (item_title or "Back") else nil
	local footer_reserve = 42 * scale
	local scroll_max = math.max(40, inner_max_height - footer_reserve)

	return ui.col({
		key = "tray-dbusmenu-popup",
		width = inner_width,
		max_height = inner_max_height,
		gap = 6 * scale,
	}, {
		ui.scroll({
			key = "tray-dbusmenu-scroll",
			width = inner_width,
			axis = "vertical",
			max_height = scroll_max,
			clip = true,
			gap = 2,
		}, rows),
		render_return_footer("tray-dbusmenu", inner_width, esc_label, left_label, scale),
	})
end

local function render_inline_menu_entries(
	entries: { TrayMenuEntry },
	inline: InlineMenuState,
	depth: number,
	scale: number
): { ViewNode }
	local out: { ViewNode } = {}
	local prev_was_separator = true
	for idx, entry in ipairs(entries) do
		if is_visible_entry(entry) then
			if entry.is_separator == true then
				if not prev_was_separator then
					table.insert(
						out,
						ui.separator({
							key = "tray-inline-menu-sep:" .. tostring(depth) .. ":" .. tostring(idx),
							margin = { left = (if depth == 0 then 22 else 10) * scale, right = 12 * scale, top = 2, bottom = 2 },
						})
					)
					prev_was_separator = true
				end
			else
				prev_was_separator = false
				local label = Panel.clean_label(entry.label)
				local disabled = entry.enabled == false
				local has_submenu = type(entry.children) == "table" and #entry.children > 0
				local submenu_open = has_submenu and number_list_contains(inline.expanded_submenu_ids, entry.id)
				local focused = inline.focus_kind == "menu" and inline.focus_menu_id == entry.id and not disabled
				local checked = entry.toggle_state == 1
				local row_key = "tray-inline-menu-item:" .. tostring(entry.id)

				local icon_name: string? = nil
				if checked then
					icon_name = "check"
				elseif type(entry.icon_name) == "string" and entry.icon_name ~= "" then
					icon_name = resolve_fallback_icon(entry.icon_name)
				end

				local icon_color = if disabled
					then "text.faint"
					elseif submenu_open or focused then "text.accent"
					else "text.base"
				local text_color = if disabled
					then "text.faint"
					elseif submenu_open then "text.accent"
					else "text.strong"
				local text_weight: FontWeight = if submenu_open or focused then "semibold" else "normal"

				local children: { ViewNode } = {}
				if type(icon_name) == "string" and icon_name ~= "" then
					table.insert(
						children,
						ui.icon({
							name = icon_name,
							size = 15 * scale,
							color = icon_color,
						})
					)
				end
				table.insert(
					children,
					ui.text(label, {
						key = row_key .. ":label",
						flex = 1,
						min_width = 0,
						font_size = 12,
						font_weight = text_weight,
						color = text_color,
						ellipsize = true,
					})
				)
				if has_submenu then
					table.insert(
						children,
						ui.icon({
							name = if submenu_open then "chevron-down" else "chevron-right",
							size = 14 * scale,
							color = if submenu_open or focused then "text.accent" else "text.base",
						})
					)
				elseif focused then
					table.insert(
						children,
						ui.icon({
							name = "corner-down-left",
							size = 14 * scale,
							color = "text.accent",
						})
					)
				end

				local on_press: ActionRef? = nil
				if not disabled then
					if has_submenu then
						on_press = ui.action("inline_toggle_submenu", { menu_id = entry.id })
					else
						on_press = ui.action("menu_click_item", { menu_id = entry.id })
					end
				end

				table.insert(
					out,
					ui.row({
						key = row_key,
						a11y_label = label,
						min_height = 32 * scale,
						margin = { left = (if depth == 0 then 14 else 0) * scale, right = (if depth == 0 then 11 else 0) * scale },
						padding = { h = 10 * scale, v = 5 * scale },
						gap = 10 * scale,
						align = "center",
						radius = 6,
						bg = if focused then "accent.bg" else "transparent",
						border_width = 2,
						border_color = if focused then "border.focus" else "transparent",
						hover_bg = if disabled then nil else "bg.hover",
						on_press = on_press,
					}, children)
				)

				if submenu_open then
					local nested_rows = render_inline_menu_entries(
						entry.children :: { TrayMenuEntry },
						inline,
						depth + 1,
						scale
					)
					table.insert(
						out,
						ui.row({
							key = "tray-inline-submenu:" .. tostring(entry.id),
							gap = 0,
							padding = { left = (if depth == 0 then 32 else 12) * scale, right = (if depth == 0 then 11 else 0) * scale, top = 2, bottom = 2 },
						}, {
							ui.box({
								width = 2,
								bg = "border.base",
								margin = { right = 8 * scale, top = 2, bottom = 2 },
							}, {}),
							ui.col({
								flex = 1,
								min_width = 0,
								gap = 2,
							}, nested_rows),
						})
					)
				end
			end
		end
	end

	while #out > 0 and out[#out].__node == "separator" do
		table.remove(out)
	end
	return out
end

local function render_inline_menu_panel(inline: InlineMenuState, scale: number): ViewNode
	local rows = render_inline_menu_entries(Panel.extract_children(inline.root), inline, 0, scale)
	if #rows == 0 then
		rows = {
			ui.text("No menu actions", {
				key = "tray-inline-menu-empty",
				color = "text.base",
				font_size = 12,
				padding = { v = 8 * scale, h = 24 * scale },
			}),
		}
	end
	return ui.col({
		key = "tray-inline-menu-box",
		bg = "surface.deep",
		padding = { top = 6 * scale, bottom = 8 * scale, left = 0, right = 0 },
		gap = 2,
	}, rows)
end

function Panel.render_manage(
	items: { TrayItemEntry },
	pinned: { string },
	hidden: { string },
	panel_ctx: PanelCtx?,
	inline: InlineMenuState?
): ViewNode
	local inner_width = resolve_panel_width(panel_ctx, DEFAULT_MANAGE_WIDTH)
	local inner_max_height = resolve_panel_max_height(panel_ctx, DEFAULT_PANEL_MAX_HEIGHT)
	local scale = resolve_font_scale(panel_ctx)
	local rows: { ViewNode } = {}

	if #items == 0 then
		table.insert(
			rows,
			ui.col({
				key = "tray-manage-empty-box",
				width = inner_width - 2,
				align = "center",
				justify = "center",
				padding = { v = 20 * scale, h = 12 * scale },
				gap = 8 * scale,
			}, {
				ui.icon({
					name = "inbox",
					size = 18 * scale,
					color = "text.base",
				}),
				ui.text("No tray applications running", {
					key = "tray-manage-empty",
					font_size = 12,
					color = "text.base",
				}),
			})
		)
	else
		for _, item in ipairs(items) do
			local is_pinned = list_contains(pinned, item.id)
			local is_hidden = list_contains(hidden, item.id)
			local display_name = Panel.display_name(item)
			local key = Panel.instance_key(item)
			local has_menu = Panel.item_has_menu(item)
			local is_expanded = inline ~= nil and inline.item_key == key and inline.root ~= nil
			local is_focused = inline ~= nil and inline.focus_kind == "app" and inline.focus_app_key == key

			local app_props: ContainerProps = {
				key = "tray-manage-app:" .. key,
				flex = 1,
				min_width = 0,
				align = "center",
				gap = 10 * scale,
				min_height = 28 * scale,
				tooltip = display_name,
			}
			Panel.item_actions(app_props, item, if panel_ctx then panel_ctx.monitor_name else nil)

			local icon_tint = if is_expanded then "text.accent" else "bar.fg"
			local label_color = "text.strong"

			local row_children: { ViewNode } = {
				ui.row(app_props, {
					render_item_icon(item, 18, icon_tint),
					ui.text(display_name, {
						key = "tray-manage-label:" .. key,
						flex = 1,
						min_width = 0,
						font_size = 12,
						font_weight = "semibold",
						color = label_color,
						ellipsize = true,
					}),
				}),
				ui.button({
					key = "tray-manage-hide:" .. key,
					label = "",
					a11y_label = if is_hidden then `Show {display_name} in tray` else `Hide {display_name} from tray`,
					icon = if is_hidden then "eye-off" else "eye",
					width = 28,
					height = 28,
					padding = { h = 2, v = 2 },
					gap = 0,
					justify = "center",
					align = "center",
					variant = "ghost",
					active = false,
					tooltip = if is_hidden then "Show in tray" else "Hide from tray",
					on_press = ui.action("manage_toggle_hide", { id = item.id }),
				}),
				ui.button({
					key = "tray-manage-pin:" .. key,
					label = "",
					a11y_label = pin_label(display_name, is_pinned),
					icon = "pin",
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
			}
			if has_menu then
				table.insert(
					row_children,
					ui.row({
						key = "tray-manage-expand:" .. key,
						a11y_label = if is_expanded then `Collapse {display_name} menu` else `Expand {display_name} menu`,
						width = 24,
						height = 28,
						radius = 6,
						justify = "center",
						align = "center",
						hover_bg = "bg.hover",
						tooltip = if is_expanded then "Collapse menu" else "Open menu",
						on_press = ui.action("inline_toggle_app", {
							key = key,
							id = Panel.target_id(item),
							title = display_name,
							has_menu = has_menu,
						}),
					}, {
						ui.icon({
							name = if is_expanded then "chevron-down" else "chevron-right",
							size = 14 * scale,
							color = if is_expanded then "text.accent" else "text.base",
						}),
					})
				)
			end

			local border_w = if is_focused then 2 else 0
			local accent_w = if is_expanded and not is_focused then 3 else 0
			local pad_v = math.max(0, 5 * scale - border_w)
			local pad_l = math.max(0, 12 * scale - border_w - accent_w)
			local pad_r = math.max(0, 8 * scale - border_w)
			table.insert(
				rows,
				ui.row({
					key = "tray-manage-row:" .. key,
					min_height = 38 * scale,
					align = "stretch",
					gap = 0,
					padding = { top = 0, bottom = 0, left = 0, right = 0 },
					radius = if is_focused then 6 else 0,
					bg = if is_expanded then "fill.highlight" else "transparent",
					border_width = border_w,
					border_color = if is_focused then "border.focus" else "transparent",
					hover_bg = if is_expanded then nil else "bg.hover",
				}, {
					ui.box({
						key = "tray-manage-accent:" .. key,
						width = accent_w,
						bg = if accent_w > 0 then "border.focus" else "transparent",
					}, {}),
					ui.row({
						flex = 1,
						min_width = 0,
						align = "center",
						gap = 4 * scale,
						padding = { top = pad_v, bottom = pad_v, left = pad_l, right = pad_r },
					}, row_children),
				})
			)

			if is_expanded and inline ~= nil then
				table.insert(rows, render_inline_menu_panel(inline, scale))
			end
		end
	end

	local count_text = if #items == 1 then "1 item" else `{#items} items`
	local header = ui.row({
		key = "tray-manage-header",
		width = inner_width,
		min_height = 24 * scale,
		align = "center",
		gap = 8 * scale,
		padding = { h = 2 * scale, v = 2 * scale },
	}, {
		ui.icon({
			name = "launcher",
			size = 15 * scale,
			color = "text.accent",
		}),
		ui.text("System Tray", {
			key = "tray-manage-title",
			flex = 1,
			min_width = 0,
			font_size = 14,
			font_weight = "bold",
			color = "text.strong",
			ellipsize = true,
		}),
		if #items > 0
			then ui.text(count_text, {
				key = "tray-manage-count",
				font_size = 11,
				color = "text.base",
			})
			else ui.spacer({ flex = 0 }),
	})

	local esc_label, left_label = Panel.footer_targets(inline)
	local chrome_reserve = (28 + 38 + 20) * scale
	local scroll_max = math.max(48, inner_max_height - chrome_reserve)

	local card = ui.col({
		key = "tray-manage-card",
		width = inner_width,
		bg = "surface.raised",
		border_width = 1,
		border_color = "border.subtle",
		radius = 8,
		clip = true,
		padding = { top = 4 * scale, bottom = 4 * scale, left = 0, right = 0 },
		gap = 0,
	}, rows)

	return ui.col({
		key = "tray-manage-popup",
		width = inner_width,
		max_height = inner_max_height,
		gap = 8 * scale,
	}, {
		header,
		ui.scroll({
			key = "tray-manage-scroll",
			width = inner_width,
			axis = "vertical",
			max_height = scroll_max,
			clip = true,
			gap = 0,
		}, { card }),
		render_return_footer("tray-manage", inner_width, esc_label, left_label, scale),
	})
end

return Panel
