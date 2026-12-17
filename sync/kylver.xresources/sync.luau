--!strict
-- SPDX-License-Identifier: MIT


local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local sync_cursor = ctx.settings.sync_cursor ~= false
	local sync_colors = ctx.settings.sync_colors ~= false
	local sync_dpi = ctx.settings.sync_dpi ~= false
	local run_xrdb = ctx.settings.run_xrdb == true

	local lines: { string } = {
		string.format("! Theme: %s (tone: %s)", t.name, t.tone),
	}

	if sync_cursor then
		if ctx.input.cursor_theme ~= "" then
			table.insert(lines, "Xcursor.theme: " .. ctx.input.cursor_theme)
		end
		table.insert(lines, string.format("Xcursor.size: %d", ctx.input.cursor_size))
	end

	if sync_dpi then
		table.insert(lines, string.format("Xft.dpi: %d", math.floor(ctx.appearance.font_dpi + 0.5)))
	end

	if sync_colors then
		table.insert(lines, "*.background: " .. hex6(t.surface.base))
		table.insert(lines, "*.foreground: " .. hex6(t.text.strong))
		table.insert(lines, "*.cursorColor: " .. hex6(t.surface.accent))

		local ansi_keys = {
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
		for i = 1, #ansi_keys do
			table.insert(lines, string.format("*.color%d: %s", i - 1, hex6(ansi_keys[i])))
		end
	end

	local ops: { SyncOp } = {
		{
			kind = "managed_block",
			path = "$HOME/.Xresources",
			marker = "kylver.xresources",
			comment = "!",
			content = table.concat(lines, "\n"),
			create_if_missing = true,
		},
	}

	local reload: { ReloadAction } = {}
	if run_xrdb then
		table.insert(reload, {
			kind = "command",
			program = "xrdb",
			args = { "-merge", ctx.paths.home .. "/.Xresources" },
		})
	end

	return {
		ops = ops,
		reload = reload,
	}
end

return Sync
