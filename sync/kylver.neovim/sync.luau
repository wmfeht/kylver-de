--!strict
-- SPDX-License-Identifier: MIT


local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

local function sanitize_comment(value: string): string
	local cleaned = string.gsub(value, "[\r\n]+", " ")
	return cleaned
end

local function lua_quote(value: string): string
	local escaped = string.gsub(value, "\\", "\\\\")
	escaped = string.gsub(escaped, '"', '\\"')
	escaped = string.gsub(escaped, "\n", "\\n")
	escaped = string.gsub(escaped, "\r", "\\r")
	return '"' .. escaped .. '"'
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local prefer_native = ctx.settings.prefer_native_theme ~= false
	local transparent_bg = ctx.settings.transparent_bg == true

	local hint = t.external.neovim
	local colorscheme_lit = "nil"
	if prefer_native and t.tone == "default" and hint ~= nil then
		local scheme = hint.colorscheme
		if type(scheme) == "string" and scheme ~= "" then
			colorscheme_lit = lua_quote(scheme)
		end
	end

	local background = if t.is_light then "light" else "dark"
	if hint ~= nil and (hint.background == "light" or hint.background == "dark") then
		background = hint.background
	end

	local vars: { [string]: any } = {
		theme_name = sanitize_comment(t.name),
		slug = sanitize_comment(t.slug),
		tone = sanitize_comment(t.tone),
		name_lit = lua_quote(t.name),
		slug_lit = lua_quote(t.slug),
		tone_lit = lua_quote(t.tone),
		background_lit = lua_quote(background),
		is_light = t.is_light,
		transparent_bg = transparent_bg,
		colorscheme_lit = colorscheme_lit,
		surface_base = hex6(t.surface.base),
		surface_raised = hex6(t.surface.raised),
		surface_bar = hex6(t.surface.bar),
		surface_elevated = hex6(t.surface.elevated),
		surface_overlay = hex6(t.surface.overlay),
		surface_accent = hex6(t.surface.accent),
		surface_scrim = hex6(t.surface.scrim),
		border_subtle = hex6(t.border.subtle),
		border_base = hex6(t.border.base),
		border_accent = hex6(t.border.accent),
		border_danger = hex6(t.border.danger),
		text_strong = hex6(t.text.strong),
		text_base = hex6(t.text.base),
		text_muted = hex6(t.text.muted),
		text_accent = hex6(t.text.accent),
		text_danger = hex6(t.text.danger),
		text_warning = hex6(t.text.warning),
		text_success = hex6(t.text.success),
		palette_background = hex6(t.palette.background),
		palette_foreground = hex6(t.palette.foreground),
		palette_accent = hex6(t.palette.accent),
		palette_selection = hex6(t.palette.selection),
		palette_muted = hex6(t.palette.muted),
		ansi = t.ansi,
	}

	local rendered = kylver.template.render(ctx.templates["templates/kylver_theme.lua.tmpl"], vars)

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/nvim/lua/kylver_theme.lua",
				content = rendered,
			},
		},
	}
end

return Sync
