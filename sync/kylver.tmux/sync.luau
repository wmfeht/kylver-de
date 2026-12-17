--!strict
-- SPDX-License-Identifier: MIT


local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

local function escape_tmux_double_quoted(value: string): string
	local escaped = string.gsub(value, "\\", "\\\\")
	escaped = string.gsub(escaped, '"', '\\"')
	escaped = string.gsub(escaped, "%$", "\\$")
	return escaped
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local status_position = if ctx.settings.status_position == "top" then "top" else "bottom"
	local live_reload = ctx.settings.live_reload == true

	local accent_bg = hex6(t.surface.accent)
	local danger = hex6(t.text.danger)
	local vars: { [string]: any } = {
		theme_name = t.name,
		tone = t.tone,
		status_position = status_position,
		bar_bg = hex6(t.surface.bar),
		raised_bg = hex6(t.surface.raised),
		elevated_bg = hex6(t.surface.elevated),
		fg = hex6(t.text.strong),
		muted = hex6(t.text.muted),
		accent_bg = accent_bg,
		accent_fg = kylver.color.readable_on(accent_bg, "#111827", "#ffffff"),
		accent_text = hex6(t.text.accent),
		border_subtle = hex6(t.border.subtle),
		border_accent = hex6(t.border.accent),
		selection_bg = hex6(t.palette.selection),
		warning = hex6(t.text.warning),
		danger = danger,
		danger_fg = kylver.color.readable_on(danger, "#111827", "#ffffff"),
	}

	local rendered = kylver.template.render(ctx.templates["templates/theme.conf.tmpl"], vars)
	local theme_file_abs = ctx.paths.config_home .. "/tmux/kylver-theme.conf"
	local source_line = string.format('source-file -q "%s"', escape_tmux_double_quoted(theme_file_abs))

	local reload: { ReloadAction } = {}
	if live_reload then
		reload[#reload + 1] = {
			kind = "command",
			program = "tmux",
			args = { "source-file", theme_file_abs },
		}
	end

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/tmux/kylver-theme.conf",
				content = rendered,
			},
			{
				kind = "managed_block",
				path = "$XDG_CONFIG_HOME/tmux/tmux.conf",
				marker = "kylver.tmux",
				comment = "#",
				content = source_line,
				create_if_missing = false,
			},
			{
				kind = "managed_block",
				path = "$HOME/.tmux.conf",
				marker = "kylver.tmux",
				comment = "#",
				content = source_line,
				create_if_missing = false,
			},
		},
		reload = reload,
	}
end

return Sync
