--!strict
-- SPDX-License-Identifier: MIT

local Sync = {}

local MOUNTAIN_ROWS: { string } = {
	"               ▄             ",
	"              ▟█▙            ",
	"             ▟███▙           ",
	"            ▟█▛▀██▙          ",
	"       ▄   ▟█▀   ▀█▙         ",
	"      ▟█▙ ▟█▀  ▄  ▀█▙        ",
	"     ▟███▟█▀  ▟█▙  ▀█▙  ▄    ",
	"    ▟█▀▝██▀  ▟███▙  ▀█▙▟█▙   ",
	"   ▟█▀  ▀   ▟█▀ ▀█▙  ▀██▀█▙  ",
	"  ▟█▀  ▄   ▟█▀   ▀█▙  ▀▀ ▀█▙ ",
	" ▟█▀ ▄█▀  ▟█▀     ▀█▙  ▀▙ ▀█▙",
	"▀▀  ▀▀   ▀▀         ▀▀  ▀▀ ▀▀",
}

local function sgr_fg(color: RgbColor): string
	return string.format("38;2;%d;%d;%d", color.r, color.g, color.b)
end

local function blend_channel(a: number, b: number, t: number): number
	return math.floor(a * (1 - t) + b * t + 0.5)
end

local function build_logo_source(strong: RgbColor, accent: RgbColor): string
	local lines: { string } = {}
	for i, row in ipairs(MOUNTAIN_ROWS) do
		local t = math.min(1, 0.12 * (i - 1))
		local r = blend_channel(strong.r, accent.r, t)
		local g = blend_channel(strong.g, accent.g, t)
		local b = blend_channel(strong.b, accent.b, t)
		lines[i] = string.format("\x1b[38;2;%d;%d;%dm%s\x1b[0m", r, g, b, row)
	end
	return table.concat(lines, "\n")
end

local function sanitize_theme_name(name: string): string
	return (string.gsub(name, "[%c]", " "))
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local use_layout_preset = ctx.settings.use_layout_preset == true

	local strong = kylver.color.rgb(t.text.strong)
	local accent = kylver.color.rgb(t.text.accent)

	local patch: { [string]: any } = {
		logo = {
			type = "data-raw",
			source = build_logo_source(strong, accent),
			padding = {
				right = 3,
			},
		},
		display = {
			brightColor = false,
			color = {
				keys = sgr_fg(accent),
				title = sgr_fg(strong),
			},
		},
	}

	if use_layout_preset then
		patch.modules = {
			"title",
			"separator",
			"os",
			{ type = "de", key = "Desktop" },
			{ type = "wm", key = "Session" },
			"shell",
			"terminal",
			{ type = "terminalfont", key = "Font" },
			{ type = "custom", key = "Theme", format = sanitize_theme_name(t.name) },
			"break",
			{ type = "colors", symbol = "circle" },
		}
	end

	return {
		ops = {
			{
				kind = "merge_json",
				path = "$XDG_CONFIG_HOME/fastfetch/config.jsonc",
				patch = patch,
				create_if_missing = true,
			},
		},
	}
end

return Sync
