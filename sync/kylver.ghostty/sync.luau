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

	local cursor = hex6(t.surface.accent)
	local vars: { [string]: any } = {
		theme_name = t.name,
		tone = t.tone,
		bg = hex6(t.surface.base),
		fg = hex6(t.text.strong),
		cursor = cursor,
		cursor_text = kylver.color.readable_on(cursor, "#111827", "#ffffff"),
		selection_bg = hex6(t.palette.selection),
		selection_fg = hex6(t.text.strong),
		ansi = t.ansi,
	}

	local rendered = kylver.template.render(ctx.templates["templates/theme.tmpl"], vars)

	local config_lines: { string } = {
		"theme = kylver",
	}
	if sync_font then
		table.insert(config_lines, "font-family = " .. t.typography.mono)
		table.insert(config_lines, string.format("font-size = %.1f", t.typography.base_size))
	end
	if sync_opacity then
		local opacity = if opacity_override > 0.0
			then math.min(1.0, math.max(0.1, opacity_override))
			else t.transparency.surface_opacity
		table.insert(config_lines, string.format("background-opacity = %.2f", opacity))
	end

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/ghostty/themes/kylver",
				content = rendered,
			},
			{
				kind = "managed_block",
				path = "$XDG_CONFIG_HOME/ghostty/config",
				marker = "kylver.ghostty",
				comment = "#",
				content = table.concat(config_lines, "\n"),
				create_if_missing = false,
			},
		},
		reload = {
			{
				kind = "signal",
				process = "ghostty",
				signal = "USR2",
			},
		},
	}
end

return Sync
