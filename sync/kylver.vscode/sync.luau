--!strict
-- SPDX-License-Identifier: MIT


local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local sync_colors = ctx.settings.sync_color_customizations ~= false
	local sync_font = ctx.settings.sync_font ~= false

	local hint = t.external.vscode
	local vscode_theme = if hint ~= nil and type(hint.theme) == "string" and hint.theme ~= ""
		then hint.theme
		else (if t.is_light then "Default Light Modern" else "Default Dark Modern")

	local patch: { [string]: any } = {
		["workbench.colorTheme"] = vscode_theme,
	}

	if sync_colors then
		patch["workbench.colorCustomizations"] = {
			["editor.background"] = hex6(t.surface.base),
			["editor.foreground"] = hex6(t.text.base),
			["editor.selectionBackground"] = hex6(t.palette.selection),
			["sideBar.background"] = hex6(t.surface.bar),
			["sideBar.foreground"] = hex6(t.text.base),
			["sideBar.border"] = hex6(t.border.subtle),
			["activityBar.background"] = hex6(t.surface.bar),
			["activityBar.foreground"] = hex6(t.text.strong),
			["statusBar.background"] = hex6(t.surface.bar),
			["statusBar.foreground"] = hex6(t.text.strong),
			["titleBar.activeBackground"] = hex6(t.surface.bar),
			["titleBar.activeForeground"] = hex6(t.text.strong),
			["panel.background"] = hex6(t.surface.raised),
			["panel.border"] = hex6(t.border.subtle),
			focusBorder = hex6(t.border.accent),
			["terminal.background"] = hex6(t.surface.base),
			["terminal.foreground"] = hex6(t.text.strong),
			["terminalCursor.foreground"] = hex6(t.surface.accent),
			["terminal.ansiBlack"] = hex6(t.ansi.black),
			["terminal.ansiRed"] = hex6(t.ansi.red),
			["terminal.ansiGreen"] = hex6(t.ansi.green),
			["terminal.ansiYellow"] = hex6(t.ansi.yellow),
			["terminal.ansiBlue"] = hex6(t.ansi.blue),
			["terminal.ansiMagenta"] = hex6(t.ansi.magenta),
			["terminal.ansiCyan"] = hex6(t.ansi.cyan),
			["terminal.ansiWhite"] = hex6(t.ansi.white),
			["terminal.ansiBrightBlack"] = hex6(t.ansi.bright_black),
			["terminal.ansiBrightRed"] = hex6(t.ansi.bright_red),
			["terminal.ansiBrightGreen"] = hex6(t.ansi.bright_green),
			["terminal.ansiBrightYellow"] = hex6(t.ansi.bright_yellow),
			["terminal.ansiBrightBlue"] = hex6(t.ansi.bright_blue),
			["terminal.ansiBrightMagenta"] = hex6(t.ansi.bright_magenta),
			["terminal.ansiBrightCyan"] = hex6(t.ansi.bright_cyan),
			["terminal.ansiBrightWhite"] = hex6(t.ansi.bright_white),
		}
	end

	if sync_font then
		patch["editor.fontFamily"] = t.typography.mono
		patch["editor.fontSize"] = t.typography.base_size
		patch["terminal.integrated.fontFamily"] = t.typography.mono
	end

	return {
		ops = {
			{
				kind = "merge_json",
				path = "$XDG_CONFIG_HOME/Code/User/settings.json",
				patch = patch,
				create_if_missing = false,
			},
			{
				kind = "merge_json",
				path = "$XDG_CONFIG_HOME/Code - OSS/User/settings.json",
				patch = patch,
				create_if_missing = false,
			},
		},
	}
end

return Sync
