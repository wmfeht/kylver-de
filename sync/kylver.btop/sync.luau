--!strict
-- SPDX-License-Identifier: MIT


local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local transparent = ctx.settings.transparent_background == true

	local selected_bg = hex6(t.surface.accent)
	local vars: { [string]: any } = {
		theme_name = t.name,
		tone = t.tone,
		main_bg = if transparent then "" else hex6(t.surface.base),
		main_fg = hex6(t.text.base),
		title = hex6(t.text.strong),
		hi_fg = hex6(t.text.accent),
		selected_bg = selected_bg,
		selected_fg = kylver.color.readable_on(selected_bg, "#111827", "#ffffff"),
		inactive_fg = hex6(t.text.muted),
		graph_text = hex6(t.text.muted),
		meter_bg = hex6(t.surface.raised),
		proc_misc = hex6(t.text.accent),
		cpu_box = hex6(t.border.accent),
		mem_box = hex6(t.text.success),
		net_box = hex6(t.ansi.magenta),
		proc_box = hex6(t.border.base),
		div_line = hex6(t.border.subtle),
		red = hex6(t.text.danger),
		orange = hex6(t.palette.orange),
		yellow = hex6(t.text.warning),
		green = hex6(t.text.success),
		cyan = hex6(t.ansi.cyan),
		blue = hex6(t.ansi.blue),
		magenta = hex6(t.ansi.magenta),
	}

	local rendered = kylver.template.render(ctx.templates["templates/kylver.theme.tmpl"], vars)
	local conf_lines = {
		'color_theme = "kylver"',
		"theme_background = " .. if transparent then "False" else "True",
	}

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/btop/themes/kylver.theme",
				content = rendered,
			},
			{
				kind = "managed_block",
				path = "$XDG_CONFIG_HOME/btop/btop.conf",
				marker = "kylver.btop",
				comment = "#",
				content = table.concat(conf_lines, "\n"),
				create_if_missing = false,
			},
		},
		reload = {
			{
				kind = "signal",
				process = "btop",
				signal = "USR2",
			},
		},
	}
end

return Sync
