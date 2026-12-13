--!strict
-- kylver.keyboard-layout/panel.luau
-- XKB keyboard layout & Fcitx5 input method resolution helpers, bar indicator,
-- and quick-switcher popup card ViewNode builders.

export type ClickAction = "cycle" | "panel"

export type KeyboardLayoutConfig = {
	always_show: boolean,
	click_action: ClickAction,
}

export type XkbLayoutItem = {
	index: number,
	code: string,
	variant: string,
	name: string,
	short_code: string,
}

export type XkbStateData = {
	active_index: number,
	active_name: string,
	active_short_code: string,
	layouts: { XkbLayoutItem },
}

export type Fcitx5ImItem = {
	name: string,
	layout: string,
	short_label: string,
	is_keyboard: boolean,
}

export type Fcitx5StateData = {
	available: boolean,
	active_im: string,
	short_label: string,
	is_ime_active: boolean,
	input_methods: { Fcitx5ImItem },
}

export type ResolvedIndicator = {
	label: string,
	name: string,
	source: "fcitx5" | "xkb" | "none",
	ime_active: boolean,
}

export type KeyboardLayoutState = {
	config: KeyboardLayoutConfig,
	xkb: XkbStateData,
	fcitx5: Fcitx5StateData,
	panel_open: boolean,
	panel_open_by_monitor: { [string]: boolean },
	xkb_fingerprint: string,
	fcitx5_fingerprint: string,
	destroyed: boolean,
}

local EXT_ID = "kylver.keyboard-layout"

-- 42 built-in XKB layout prefix codes matching `kylver-compositor::xkb_state::BUILTIN_XKB_CODES`
-- and RuneShell `omarchy.keyboard-layout`.
local BUILTIN_XKB_CODES: { { prefix: string, code: string } } = {
	{ prefix = "english", code = "EN" },
	{ prefix = "german", code = "DE" },
	{ prefix = "french", code = "FR" },
	{ prefix = "spanish", code = "ES" },
	{ prefix = "italian", code = "IT" },
	{ prefix = "portuguese", code = "PT" },
	{ prefix = "russian", code = "RU" },
	{ prefix = "ukrainian", code = "UA" },
	{ prefix = "polish", code = "PL" },
	{ prefix = "dutch", code = "NL" },
	{ prefix = "swedish", code = "SE" },
	{ prefix = "norwegian", code = "NO" },
	{ prefix = "danish", code = "DK" },
	{ prefix = "finnish", code = "FI" },
	{ prefix = "czech", code = "CZ" },
	{ prefix = "slovak", code = "SK" },
	{ prefix = "hungarian", code = "HU" },
	{ prefix = "romanian", code = "RO" },
	{ prefix = "turkish", code = "TR" },
	{ prefix = "greek", code = "GR" },
	{ prefix = "hebrew", code = "IL" },
	{ prefix = "arabic", code = "AR" },
	{ prefix = "japanese", code = "JP" },
	{ prefix = "korean", code = "KR" },
	{ prefix = "chinese", code = "CN" },
	{ prefix = "vietnamese", code = "VN" },
	{ prefix = "thai", code = "TH" },
	{ prefix = "persian", code = "IR" },
	{ prefix = "icelandic", code = "IS" },
	{ prefix = "estonian", code = "EE" },
	{ prefix = "latvian", code = "LV" },
	{ prefix = "lithuanian", code = "LT" },
	{ prefix = "croatian", code = "HR" },
	{ prefix = "serbian", code = "RS" },
	{ prefix = "slovenian", code = "SI" },
	{ prefix = "bulgarian", code = "BG" },
	{ prefix = "swiss", code = "CH" },
	{ prefix = "belgian", code = "BE" },
	{ prefix = "austrian", code = "AT" },
	{ prefix = "canadian", code = "CA" },
	{ prefix = "brazilian", code = "BR" },
	{ prefix = "latin american", code = "LA" },
}

local IME_GLYPHS: { [string]: string } = {
	mozc = "あ",
	anthy = "あ",
	kkc = "あ",
	skk = "あ",
	hangul = "한",
	pinyin = "拼",
	libpinyin = "拼",
	rime = "拼",
	shuangpin = "拼",
	wubi = "拼",
	wbx = "拼",
	chewing = "注",
	bopomofo = "注",
	cangjie5 = "倉",
	cangjie = "倉",
	cangjie3 = "倉",
	quick5 = "倉",
	quick3 = "倉",
}

local IME_DISPLAY_NAMES: { [string]: string } = {
	mozc = "Mozc",
	anthy = "Anthy",
	kkc = "KKC",
	skk = "SKK",
	hangul = "Hangul",
	pinyin = "Pinyin",
	libpinyin = "LibPinyin",
	rime = "Rime",
	shuangpin = "Shuangpin",
	wubi = "Wubi",
	wbx = "Wubi",
	chewing = "Chewing",
	bopomofo = "Bopomofo",
	cangjie5 = "Cangjie5",
	cangjie = "Cangjie",
	cangjie3 = "Cangjie3",
	quick5 = "Quick5",
	quick3 = "Quick3",
}

local Panel = {}

function Panel.trim(value: any): string
	if type(value) ~= "string" then
		return ""
	end
	local s = string.gsub(value, "^%s+", "")
	local out = string.gsub(s, "%s+$", "")
	return out
end

function Panel.is_ime_name(im_name: string): boolean
	local lower = string.lower(Panel.trim(im_name))
	return lower ~= "" and string.sub(lower, 1, 9) ~= "keyboard-"
end

function Panel.short_code_for_xkb(layout_name: string, configured_code: string?): string
	if type(configured_code) == "string" then
		local base = Panel.trim(configured_code)
		local paren_pos = string.find(base, "(", 1, true)
		if paren_pos ~= nil then
			base = Panel.trim(string.sub(base, 1, paren_pos - 1))
		end
		local letters = string.gsub(base, "[^%a]", "")
		if #letters >= 2 then
			return string.upper(string.sub(letters, 1, math.min(3, #letters)))
		end
	end

	local cleaned = Panel.trim(layout_name)
	if cleaned ~= "" then
		local lower = string.lower(cleaned)
		for _, entry in ipairs(BUILTIN_XKB_CODES) do
			if string.sub(lower, 1, #entry.prefix) == entry.prefix then
				return entry.code
			end
		end
		local letters = string.gsub(cleaned, "[^%a]", "")
		if #letters >= 1 then
			return string.upper(string.sub(letters, 1, math.min(3, #letters)))
		end
	end

	return ""
end

function Panel.ime_short_label(im_name: string, explicit_short: string?): string
	local short = Panel.trim(explicit_short)
	if short ~= "" then
		return short
	end
	local lower = string.lower(Panel.trim(im_name))
	if lower == "" then
		return ""
	end
	if IME_GLYPHS[lower] ~= nil then
		return IME_GLYPHS[lower]
	end
	if string.sub(lower, 1, 9) == "keyboard-" then
		local rest = string.sub(lower, 10)
		local primary = string.match(rest, "^([^-]+)") or rest
		return string.upper(string.sub(primary, 1, math.min(3, #primary)))
	end
	local alnum = string.gsub(Panel.trim(im_name), "[^%w]", "")
	if #alnum > 0 then
		return string.upper(string.sub(alnum, 1, math.min(3, #alnum)))
	end
	return ""
end

function Panel.im_display_name(im_name: string, layout: string?): string
	local trimmed = Panel.trim(im_name)
	if trimmed == "" then
		return "Input Method"
	end
	local lower = string.lower(trimmed)
	if IME_DISPLAY_NAMES[lower] ~= nil then
		return IME_DISPLAY_NAMES[lower]
	end
	if string.sub(lower, 1, 9) == "keyboard-" then
		local rest = string.sub(lower, 10)
		local code = string.match(rest, "^([^-]+)") or rest
		local variant = string.match(rest, "^[^-]+%-(.+)$")
		local code_upper = string.upper(code)
		if variant ~= nil and variant ~= "" then
			return string.format("Keyboard (%s · %s)", code_upper, variant)
		end
		return string.format("Keyboard (%s)", code_upper)
	end
	local layout_trimmed = Panel.trim(layout)
	local pretty = string.upper(string.sub(trimmed, 1, 1)) .. string.sub(trimmed, 2)
	if layout_trimmed ~= "" and string.lower(layout_trimmed) ~= lower then
		return string.format("%s (%s)", pretty, string.upper(layout_trimmed))
	end
	return pretty
end

local function find_active_xkb_entry(xkb: XkbStateData): XkbLayoutItem?
	for _, entry in ipairs(xkb.layouts) do
		if entry.index == xkb.active_index then
			return entry
		end
	end
	local by_pos = xkb.layouts[xkb.active_index + 1]
	if by_pos ~= nil then
		return by_pos
	end
	return xkb.layouts[1]
end

function Panel.has_multi_fcitx5(state: KeyboardLayoutState): boolean
	return state.fcitx5.available and #state.fcitx5.input_methods > 1
end

function Panel.should_show_bar(state: KeyboardLayoutState): boolean
	if state.config.always_show then
		return true
	end
	if #state.xkb.layouts > 1 then
		return true
	end
	if Panel.has_multi_fcitx5(state) then
		return true
	end
	return false
end

function Panel.resolve_indicator(state: KeyboardLayoutState): ResolvedIndicator
	local fcitx = state.fcitx5
	if fcitx.available and fcitx.is_ime_active then
		local ime_label = Panel.ime_short_label(fcitx.active_im, fcitx.short_label)
		if ime_label ~= "" then
			return {
				label = ime_label,
				name = Panel.im_display_name(fcitx.active_im, nil),
				source = "fcitx5",
				ime_active = true,
			}
		end
	end

	local xkb = state.xkb
	local active_entry = find_active_xkb_entry(xkb)

	local xkb_code = Panel.trim(xkb.active_short_code)
	if xkb_code == "" and active_entry ~= nil then
		xkb_code = Panel.trim(active_entry.short_code)
	end
	if xkb_code == "" then
		local name_src = if Panel.trim(xkb.active_name) ~= ""
			then xkb.active_name
			elseif active_entry ~= nil then active_entry.name
			else ""
		local code_src: string? = if active_entry ~= nil and active_entry.code ~= "" then active_entry.code else nil
		xkb_code = Panel.short_code_for_xkb(name_src, code_src)
	end

	local xkb_name = Panel.trim(xkb.active_name)
	if xkb_name == "" and active_entry ~= nil then
		xkb_name = Panel.trim(active_entry.name)
		if xkb_name == "" then
			xkb_name = Panel.trim(active_entry.code)
		end
	end

	if xkb_code ~= "" then
		return {
			label = xkb_code,
			name = if xkb_name ~= "" then xkb_name else xkb_code,
			source = "xkb",
			ime_active = false,
		}
	end

	if fcitx.available and Panel.trim(fcitx.active_im) ~= "" then
		local fb_label = Panel.ime_short_label(fcitx.active_im, fcitx.short_label)
		if fb_label ~= "" then
			return {
				label = fb_label,
				name = Panel.im_display_name(fcitx.active_im, nil),
				source = "fcitx5",
				ime_active = fcitx.is_ime_active,
			}
		end
	end

	return {
		label = if state.config.always_show then "KB" else "",
		name = "Keyboard Layout",
		source = "none",
		ime_active = false,
	}
end

function Panel.bar_tooltip(state: KeyboardLayoutState, resolved: ResolvedIndicator): string
	local active_desc = resolved.name
	if resolved.ime_active and resolved.label ~= "" then
		active_desc = string.format("%s (%s)", resolved.name, resolved.label)
	elseif active_desc == "" then
		active_desc = "Keyboard Layout"
	end

	local hint = if state.config.click_action == "panel"
		then "Click for switcher · Right-click to cycle"
		else "Click to cycle · Right-click for switcher"

	return string.format("%s · %s", active_desc, hint)
end

function Panel.render_bar(state: KeyboardLayoutState, monitor_ctx: MonitorCtx): ViewNode?
	if not Panel.should_show_bar(state) then
		return nil
	end

	local resolved = Panel.resolve_indicator(state)
	if resolved.label == "" then
		return nil
	end

	local vertical = monitor_ctx.vertical == true
	local mon: string? = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else nil
	local mon_open = monitor_ctx.panel_open == true
	local bar_thickness = if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
		then monitor_ctx.bar_thickness
		else 32

	local action_payload: JsonObject = if mon ~= nil then { monitor = mon } else {}
	local cycle_action = ui.action("cycle", action_payload)
	local panel_action = ui.action("toggle_panel", action_payload)

	local on_press = if state.config.click_action == "panel" then panel_action else cycle_action
	local on_secondary = if state.config.click_action == "panel" then cycle_action else panel_action

	return ui.bar_icon_button({
		key = EXT_ID .. ".chip",
		slot = "status",
		label = resolved.label,
		active = mon_open,
		color = if resolved.ime_active then "accent" else "bar.fg",
		width = if vertical then math.max(24, bar_thickness - 6) else nil,
		height = if vertical then 24 else nil,
		font_size = if vertical then 10 else 11,
		font_weight = "semibold",
		tooltip = Panel.bar_tooltip(state, resolved),
		on_press = on_press,
		on_secondary_press = on_secondary,
		on_middle_press = ui.action("cycle_xkb"),
	})
end

function Panel.render(state: KeyboardLayoutState, panel_ctx: PanelCtx): ViewNode
	local width = if type(panel_ctx.width) == "number" and panel_ctx.width > 0 then panel_ctx.width else 260
	local max_height = if type(panel_ctx.max_height) == "number" and panel_ctx.max_height > 0
		then panel_ctx.max_height
		else 380

	local resolved = Panel.resolve_indicator(state)
	local hero_trailing: ViewNode? = nil
	if resolved.label ~= "" then
		hero_trailing = ui.box({
			key = "kbd-hero-badge",
			padding = { v = 3, h = 8 },
			radius = 6,
			bg = if resolved.ime_active then "accent.bg" else "surface.elevated",
			align = "center",
			justify = "center",
		}, {
			ui.text(resolved.label, {
				key = "kbd-hero-badge-text",
				font_size = 11,
				font_weight = "semibold",
				color = if resolved.ime_active then "accent" else "text.primary",
			}),
		})
	end

	local body_children: { ViewNode } = {}

	-- Section 1: Keyboard Layouts (XKB)
	table.insert(
		body_children,
		ui.section_header({
			key = "kbd-xkb-header",
			title = "Keyboard Layouts",
		})
	)

	if #state.xkb.layouts > 0 then
		for _, entry in ipairs(state.xkb.layouts) do
			local label = if entry.name ~= ""
				then entry.name
				elseif entry.code ~= "" then entry.code
				else entry.short_code
			if label == "" then
				label = "Layout " .. tostring(entry.index + 1)
			end
			local short_badge = if entry.short_code ~= ""
				then entry.short_code
				else Panel.short_code_for_xkb(entry.name, entry.code)
			local subtitle: string? = nil
			if entry.variant ~= "" then
				subtitle = if entry.code ~= ""
					then string.format("%s (%s)", entry.code, entry.variant)
					else entry.variant
			elseif entry.code ~= "" and string.lower(entry.code) ~= string.lower(label) then
				subtitle = entry.code
			end
			local is_active = (entry.index == state.xkb.active_index)

			table.insert(
				body_children,
				ui.menu_row({
					key = "kbd-xkb-row:" .. tostring(entry.index),
					label = label,
					subtitle = subtitle,
					trailing_text = if short_badge ~= "" then short_badge else nil,
					checked = is_active,
					on_press = ui.action("select_xkb_layout", { index = entry.index }),
				})
			)
		end
	elseif Panel.trim(state.xkb.active_name) ~= "" or Panel.trim(state.xkb.active_short_code) ~= "" then
		local active_label = if Panel.trim(state.xkb.active_name) ~= ""
			then Panel.trim(state.xkb.active_name)
			else Panel.trim(state.xkb.active_short_code)
		local active_badge = if Panel.trim(state.xkb.active_short_code) ~= ""
			then Panel.trim(state.xkb.active_short_code)
			else Panel.short_code_for_xkb(state.xkb.active_name, nil)
		table.insert(
			body_children,
			ui.menu_row({
				key = "kbd-xkb-row:active",
				label = active_label,
				trailing_text = if active_badge ~= "" then active_badge else nil,
				checked = true,
				disabled = true,
			})
		)
	else
		table.insert(
			body_children,
			ui.text("No keyboard layouts configured", {
				key = "kbd-xkb-empty",
				font_size = 12,
				color = "text.muted",
			})
		)
	end

	-- Section 2: Input Methods (Fcitx5) — shown only when available with configured IMs.
	if state.fcitx5.available and #state.fcitx5.input_methods > 0 then
		table.insert(body_children, ui.separator({ key = "kbd-fcitx5-sep" }))
		table.insert(
			body_children,
			ui.section_header({
				key = "kbd-fcitx5-header",
				title = "Input Methods (Fcitx5)",
			})
		)

		for _, im in ipairs(state.fcitx5.input_methods) do
			local display_name = Panel.im_display_name(im.name, im.layout)
			local short_badge = Panel.ime_short_label(im.name, im.short_label)
			local is_active = (im.name == state.fcitx5.active_im)
			local subtitle: string? = if im.name ~= "" and string.lower(im.name) ~= string.lower(display_name)
				then im.name
				else nil

			table.insert(
				body_children,
				ui.menu_row({
					key = "kbd-fcitx5-row:" .. im.name,
					label = display_name,
					subtitle = subtitle,
					trailing_text = if short_badge ~= "" then short_badge else nil,
					checked = is_active,
					color = if is_active and not im.is_keyboard then "accent" else nil,
					on_press = ui.action("select_fcitx5_im", { name = im.name }),
				})
			)
		end
	end

	return ui.col({
		key = EXT_ID .. ".panel",
		width = width,
		max_height = max_height,
		padding = 12,
		gap = 8,
	}, {
		ui.panel_hero({
			key = EXT_ID .. ".hero",
			icon = "󰌌",
			title = "Keyboard Layout",
			subtitle = if resolved.name ~= "" then resolved.name else "No layout configured",
			trailing = hero_trailing,
		}),
		ui.scroll({
			key = EXT_ID .. ".scroll",
			axis = "vertical",
			flex = 1,
			gap = 6,
		}, body_children),
	})
end

return Panel
