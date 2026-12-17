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
		url_color = hex6(t.text.accent),
		font_line = if sync_font
			then string.format("font=%s:size=%.1f", t.typography.mono, t.typography.base_size)
			else "# font sync disabled",
		alpha_line = if sync_opacity
			then string.format("alpha=%.2f", t.transparency.surface_opacity)
			else "alpha=1.00",
		ansi = t.ansi,
	}

	local rendered = kylver.template.render(ctx.templates["templates/theme.ini.tmpl"], vars)
	local include_path = ctx.paths.config_home .. "/foot/kylver-theme.ini"

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/foot/kylver-theme.ini",
				content = rendered,
			},
			{
				kind = "managed_block",
				path = "$XDG_CONFIG_HOME/foot/foot.ini",
				marker = "kylver.foot",
				comment = "#",
				placement = "top",
				content = "[main]\ninclude=" .. include_path,
				create_if_missing = false,
			},
		},
	}
end

return Sync
