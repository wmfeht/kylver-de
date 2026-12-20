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
		muted = hex6(t.text.muted),
		cursor = cursor,
		cursor_text = kylver.color.readable_on(cursor, "#111827", "#ffffff"),
		accent_text = hex6(t.text.accent),
		selection_bg = hex6(t.palette.selection),
		selection_fg = hex6(t.text.strong),
		ansi = t.ansi,
	}

	local rendered = kylver.template.render(ctx.templates["templates/theme.toml.tmpl"], vars)

	local patch: { [string]: any } = {
		general = {
			import = { "kylver-theme.toml" },
		},
	}
	if sync_font then
		patch.font = {
			normal = {
				family = t.typography.mono,
			},
			size = t.typography.base_size,
		}
	end
	if sync_opacity then
		patch.window = {
			opacity = t.transparency.surface_opacity,
		}
	end

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/alacritty/kylver-theme.toml",
				content = rendered,
			},
			{
				kind = "merge_toml",
				path = "$XDG_CONFIG_HOME/alacritty/alacritty.toml",
				patch = patch,
				create_if_missing = false,
				append_arrays = { "general.import" },
			},
		},
	}
end

return Sync
