--!strict

local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local sync_theme = ctx.settings.sync_theme ~= false
	local sync_fonts = ctx.settings.sync_fonts ~= false

	local patch: { [string]: any } = {}

	if sync_theme then
		local hint = t.external.zed
		local hint_theme = if hint ~= nil and type(hint.theme) == "string" and hint.theme ~= ""
			then hint.theme
			else nil
		local hint_light = if hint ~= nil and type(hint.light) == "string" and hint.light ~= ""
			then hint.light
			else nil
		local hint_dark = if hint ~= nil and type(hint.dark) == "string" and hint.dark ~= ""
			then hint.dark
			else nil

		local light_theme = if t.is_light
			then (hint_theme or hint_light or "One Light")
			else (hint_light or "One Light")
		local dark_theme = if not t.is_light
			then (hint_theme or hint_dark or "One Dark")
			else (hint_dark or "One Dark")

		patch.theme = {
			mode = if t.is_light then "light" else "dark",
			light = light_theme,
			dark = dark_theme,
		}

		patch["experimental.theme_overrides"] = {
			background = hex6(t.surface.base),
			["surface.background"] = hex6(t.surface.raised),
			["elevated_surface.background"] = hex6(t.surface.elevated),
			["status_bar.background"] = hex6(t.surface.bar),
			["title_bar.background"] = hex6(t.surface.bar),
			["panel.background"] = hex6(t.surface.bar),
			["editor.background"] = hex6(t.surface.base),
			["editor.foreground"] = hex6(t.text.base),
			border = hex6(t.border.base),
			["border.variant"] = hex6(t.border.subtle),
			["border.focused"] = hex6(t.border.accent),
			text = hex6(t.text.strong),
			["text.muted"] = hex6(t.text.muted),
			["text.accent"] = hex6(t.text.accent),
			["terminal.background"] = hex6(t.surface.base),
			["terminal.foreground"] = hex6(t.text.strong),
			["terminal.ansi.black"] = hex6(t.ansi.black),
			["terminal.ansi.red"] = hex6(t.ansi.red),
			["terminal.ansi.green"] = hex6(t.ansi.green),
			["terminal.ansi.yellow"] = hex6(t.ansi.yellow),
			["terminal.ansi.blue"] = hex6(t.ansi.blue),
			["terminal.ansi.magenta"] = hex6(t.ansi.magenta),
			["terminal.ansi.cyan"] = hex6(t.ansi.cyan),
			["terminal.ansi.white"] = hex6(t.ansi.white),
			["terminal.ansi.bright_black"] = hex6(t.ansi.bright_black),
			["terminal.ansi.bright_red"] = hex6(t.ansi.bright_red),
			["terminal.ansi.bright_green"] = hex6(t.ansi.bright_green),
			["terminal.ansi.bright_yellow"] = hex6(t.ansi.bright_yellow),
			["terminal.ansi.bright_blue"] = hex6(t.ansi.bright_blue),
			["terminal.ansi.bright_magenta"] = hex6(t.ansi.bright_magenta),
			["terminal.ansi.bright_cyan"] = hex6(t.ansi.bright_cyan),
			["terminal.ansi.bright_white"] = hex6(t.ansi.bright_white),
		}
	end

	if sync_fonts then
		patch.ui_font_family = t.typography.sans
		patch.buffer_font_family = t.typography.mono
		patch.ui_font_size = t.typography.base_size
		patch.buffer_font_size = t.typography.base_size
	end

	local ops: { SyncOp } = {}
	if sync_theme or sync_fonts then
		table.insert(ops, {
			kind = "merge_json",
			path = "$XDG_CONFIG_HOME/zed/settings.json",
			patch = patch,
			create_if_missing = false,
		})
	end

	return {
		ops = ops,
	}
end

return Sync
