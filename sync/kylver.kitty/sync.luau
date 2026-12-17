--!strict
-- SPDX-License-Identifier: MIT


local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local sync_font = ctx.settings.sync_font ~= false
	local sync_opacity = ctx.settings.sync_opacity ~= false
	local opacity_override = if type(ctx.settings.opacity_override) == "number"
		then ctx.settings.opacity_override
		else 0.0
	local palette_style = if ctx.settings.palette_style == "muted" then "muted" else "semantic"

	local ansi_colors: { [number]: string } = {}
	local raw_ansi = {
		t.ansi.black,
		t.ansi.red,
		t.ansi.green,
		t.ansi.yellow,
		t.ansi.blue,
		t.ansi.magenta,
		t.ansi.cyan,
		t.ansi.white,
		t.ansi.bright_black,
		t.ansi.bright_red,
		t.ansi.bright_green,
		t.ansi.bright_yellow,
		t.ansi.bright_blue,
		t.ansi.bright_magenta,
		t.ansi.bright_cyan,
		t.ansi.bright_white,
	}
	for i = 1, #raw_ansi do
		local idx = i - 1
		local base_hex = hex6(raw_ansi[i])
		if palette_style == "muted" and ((idx >= 1 and idx <= 6) or (idx >= 9 and idx <= 14)) then
			ansi_colors[idx] = hex6(kylver.color.blend(base_hex, t.text.base, 0.22))
		else
			ansi_colors[idx] = base_hex
		end
	end

	local opacity = if opacity_override > 0.0
		then math.min(1.0, math.max(0.1, opacity_override))
		else t.transparency.surface_opacity

	local cursor = hex6(t.surface.accent)
	local tab_active_bg = hex6(t.surface.accent)

	local vars: { [string]: any } = {
		theme_name = t.name,
		tone = t.tone,
		palette_style = palette_style,
		bg = hex6(t.surface.base),
		fg = hex6(t.text.strong),
		cursor = cursor,
		cursor_text = kylver.color.readable_on(cursor, "#111827", "#ffffff"),
		selection_bg = hex6(t.palette.selection),
		selection_fg = hex6(t.text.strong),
		url_color = hex6(t.text.accent),
		active_border = hex6(t.border.accent),
		inactive_border = hex6(t.border.subtle),
		bell_border = hex6(t.text.warning),
		tab_bar_bg = hex6(t.surface.bar),
		tab_active_bg = tab_active_bg,
		tab_active_fg = kylver.color.readable_on(tab_active_bg, "#111827", "#ffffff"),
		tab_inactive_bg = hex6(t.surface.raised),
		tab_inactive_fg = hex6(t.text.muted),
		font_line = if sync_font then ("font_family " .. t.typography.mono) else "# font sync disabled",
		font_size_line = if sync_font
			then string.format("font_size %.1f", t.typography.base_size)
			else "# font size sync disabled",
		opacity_line = if sync_opacity
			then string.format("background_opacity %.2f", opacity)
			else "# opacity sync disabled",
		ansi = ansi_colors,
	}

	local rendered = kylver.template.render(ctx.templates["templates/theme.conf.tmpl"], vars)

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
				content = rendered,
			},
			{
				kind = "managed_block",
				path = "$XDG_CONFIG_HOME/kitty/kitty.conf",
				marker = "kylver.kitty",
				comment = "#",
				content = "include kylver-theme.conf",
				create_if_missing = false,
			},
		},
		reload = {
			{
				kind = "signal",
				process = "kitty",
				signal = "USR1",
			},
		},
	}
end

return Sync
