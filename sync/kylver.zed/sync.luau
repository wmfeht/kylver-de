--!strict
-- SPDX-License-Identifier: MIT


local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

local function alpha(color: string, opacity: number): string
	return kylver.color.with_alpha(hex6(color), opacity)
end

local function dim(color: string, bg: string): string
	return kylver.color.blend(hex6(color), bg, 0.25)
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local sync_theme = ctx.settings.sync_theme ~= false

	local ops: { SyncOp } = {}

	if sync_theme then
		local bg = hex6(t.surface.base)
		local chrome_bg = hex6(t.surface.bar)
		local elevated_bg = hex6(t.surface.elevated)
		local fg = hex6(t.text.base)
		local fg_strong = hex6(t.text.strong)
		local muted = hex6(t.text.muted)
		local accent = hex6(t.text.accent)

		local hover_bg = hex6(t.surface.raised)
		if hover_bg == bg then
			hover_bg = kylver.color.blend(bg, fg, 0.08)
		end

		local red = hex6(t.ansi.red)
		local green = hex6(t.ansi.green)
		local yellow = hex6(t.ansi.yellow)
		local blue = hex6(t.ansi.blue)
		local magenta = hex6(t.ansi.magenta)
		local cyan = hex6(t.ansi.cyan)

		local vars: { [string]: any } = {
			appearance = if t.is_light then "light" else "dark",
			bg = bg,
			chrome_bg = chrome_bg,
			elevated_bg = elevated_bg,
			hover_bg = hover_bg,
			fg = fg,
			fg_strong = fg_strong,
			muted = muted,
			accent = accent,
			border = alpha(fg, 0.12),
			border_variant = alpha(fg, 0.08),
			accent_20 = alpha(accent, 0.20),
			accent_40 = alpha(accent, 0.40),
			scroll_thumb = alpha(fg, 0.18),
			scroll_thumb_hover = alpha(fg, 0.25),
			scroll_thumb_active = alpha(fg, 0.35),
			red = red,
			red_20 = alpha(red, 0.20),
			red_40 = alpha(red, 0.40),
			green = green,
			green_20 = alpha(green, 0.20),
			green_40 = alpha(green, 0.40),
			yellow = yellow,
			yellow_20 = alpha(yellow, 0.20),
			yellow_40 = alpha(yellow, 0.40),
			blue = blue,
			blue_20 = alpha(blue, 0.20),
			magenta = magenta,
			magenta_20 = alpha(magenta, 0.20),
			cyan = cyan,
			cyan_20 = alpha(cyan, 0.20),
			ansi_black = hex6(t.ansi.black),
			ansi_bright_black = hex6(t.ansi.bright_black),
			ansi_dim_black = dim(t.ansi.black, bg),
			ansi_red = red,
			ansi_bright_red = hex6(t.ansi.bright_red),
			ansi_dim_red = dim(t.ansi.red, bg),
			ansi_green = green,
			ansi_bright_green = hex6(t.ansi.bright_green),
			ansi_dim_green = dim(t.ansi.green, bg),
			ansi_yellow = yellow,
			ansi_bright_yellow = hex6(t.ansi.bright_yellow),
			ansi_dim_yellow = dim(t.ansi.yellow, bg),
			ansi_blue = blue,
			ansi_bright_blue = hex6(t.ansi.bright_blue),
			ansi_dim_blue = dim(t.ansi.blue, bg),
			ansi_magenta = magenta,
			ansi_bright_magenta = hex6(t.ansi.bright_magenta),
			ansi_dim_magenta = dim(t.ansi.magenta, bg),
			ansi_cyan = cyan,
			ansi_bright_cyan = hex6(t.ansi.bright_cyan),
			ansi_dim_cyan = dim(t.ansi.cyan, bg),
			ansi_white = hex6(t.ansi.white),
			ansi_bright_white = hex6(t.ansi.bright_white),
			ansi_dim_white = dim(t.ansi.white, bg),
		}

		local rendered = kylver.template.render(ctx.templates["templates/kylver.json.tmpl"], vars)
		ops[#ops + 1] = {
			kind = "write",
			path = "$XDG_CONFIG_HOME/zed/themes/kylver.json",
			content = rendered,
		}

		local settings: MergeJsonOp = {
			kind = "merge_json",
			path = "$XDG_CONFIG_HOME/zed/settings.json",
			patch = {
				theme = {
					mode = if t.is_light then "light" else "dark",
					light = "Kylver",
					dark = "Kylver",
				},
			},
			create_if_missing = false,
		}
		ops[#ops + 1] = settings
	end

	return {
		ops = ops,
	}
end

return Sync
