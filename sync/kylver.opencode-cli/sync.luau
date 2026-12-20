--!strict
-- SPDX-License-Identifier: MIT

local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

local function make_hue_scale(base_color: string, bright_color: string, bg: string, deep_bg: string, fg_strong: string): { [string]: string }
	local c200 = hex6(base_color)
	local c100 = hex6(kylver.color.blend(hex6(bright_color), fg_strong, 0.22))
	return {
		["100"] = c100,
		["200"] = c200,
		["300"] = hex6(kylver.color.blend(c200, bg, 0.14)),
		["400"] = hex6(kylver.color.blend(c200, bg, 0.28)),
		["500"] = hex6(kylver.color.blend(c200, bg, 0.44)),
		["600"] = hex6(kylver.color.blend(c200, bg, 0.60)),
		["700"] = hex6(kylver.color.blend(c200, bg, 0.74)),
		["800"] = hex6(kylver.color.blend(c200, deep_bg, 0.85)),
		["900"] = hex6(kylver.color.blend(c200, deep_bg, 0.93)),
	}
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local is_light = t.is_light

	local select_theme = ctx.settings.select_theme ~= false
	local surface_style = if type(ctx.settings.surface_style) == "string"
		then ctx.settings.surface_style
		else "layered"
	local accent_source = if type(ctx.settings.accent_source) == "string"
		then ctx.settings.accent_source
		else "surface"

	local base_bg = hex6(t.surface.base)
	local bar_bg = hex6(t.surface.bar)
	local raised_bg = hex6(t.surface.raised)
	local elevated_bg = hex6(t.surface.elevated)
	local fg_strong = hex6(t.text.strong)
	local fg_base = hex6(t.text.base)
	local fg_muted = hex6(t.text.muted)
	local border = hex6(t.border.base)

	local deep_bg = if surface_style == "unified" then base_bg else bar_bg
	if surface_style == "layered" and deep_bg == base_bg then
		deep_bg = if is_light then hex6(kylver.color.darken(base_bg, 0.04)) else hex6(kylver.color.darken(base_bg, 0.05))
	end

	local step_raised = if raised_bg == base_bg
		then hex6(kylver.color.blend(base_bg, fg_base, if is_light then 0.04 else 0.06))
		else raised_bg
	local step_elevated = if elevated_bg == step_raised
		then hex6(kylver.color.blend(step_raised, fg_base, if is_light then 0.05 else 0.08))
		else elevated_bg

	local accent = if accent_source == "text" then hex6(t.text.accent) else hex6(t.surface.accent)
	local accent_bright = hex6(kylver.color.blend(accent, fg_strong, 0.20))

	local red = hex6(t.ansi.red)
	local green = hex6(t.ansi.green)
	local yellow = hex6(t.ansi.yellow)
	local blue = hex6(t.ansi.blue)
	local purple = hex6(t.ansi.magenta)
	local cyan = hex6(t.ansi.cyan)
	local orange = hex6(t.palette.orange or kylver.color.blend(red, yellow, 0.50))

	local gray = {
		["100"] = fg_strong,
		["200"] = fg_base,
		["300"] = hex6(kylver.color.blend(fg_base, fg_muted, 0.50)),
		["400"] = fg_muted,
		["500"] = border,
		["600"] = step_elevated,
		["700"] = step_raised,
		["800"] = base_bg,
		["900"] = deep_bg,
	}

	local scrollbar = hex6(kylver.color.blend(border, fg_muted, 0.35))
	local selection_bg = hex6(kylver.color.blend(base_bg, accent, if is_light then 0.22 else 0.28))
	local find_match_bg = hex6(kylver.color.blend(base_bg, yellow, if is_light then 0.24 else 0.22))
	local diff_added_bg = hex6(kylver.color.blend(base_bg, green, if is_light then 0.16 else 0.18))
	local diff_removed_bg = hex6(kylver.color.blend(base_bg, red, if is_light then 0.16 else 0.18))
	local diff_added_ln_bg = hex6(kylver.color.blend(deep_bg, green, if is_light then 0.12 else 0.13))
	local diff_removed_ln_bg = hex6(kylver.color.blend(deep_bg, red, if is_light then 0.12 else 0.13))

	local on_accent = hex6(kylver.color.readable_on(accent, deep_bg, fg_strong))
	local on_danger = hex6(kylver.color.readable_on(red, deep_bg, fg_strong))

	local mode = if is_light then "light" else "dark"

	local vars: { [string]: any } = {
		mode = mode,
		on_accent = on_accent,
		on_danger = on_danger,
		selection_bg = selection_bg,
		scrollbar = scrollbar,
		diff_added_bg = diff_added_bg,
		diff_removed_bg = diff_removed_bg,
		diff_added_ln_bg = diff_added_ln_bg,
		diff_removed_ln_bg = diff_removed_ln_bg,
		find_match_bg = find_match_bg,
		gray = gray,
		red = make_hue_scale(red, t.ansi.bright_red, base_bg, deep_bg, fg_strong),
		orange = make_hue_scale(orange, kylver.color.blend(t.ansi.bright_red, t.ansi.bright_yellow, 0.50), base_bg, deep_bg, fg_strong),
		yellow = make_hue_scale(yellow, t.ansi.bright_yellow, base_bg, deep_bg, fg_strong),
		green = make_hue_scale(green, t.ansi.bright_green, base_bg, deep_bg, fg_strong),
		cyan = make_hue_scale(cyan, t.ansi.bright_cyan, base_bg, deep_bg, fg_strong),
		blue = make_hue_scale(blue, t.ansi.bright_blue, base_bg, deep_bg, fg_strong),
		purple = make_hue_scale(purple, t.ansi.bright_magenta, base_bg, deep_bg, fg_strong),
		accent = make_hue_scale(accent, accent_bright, base_bg, deep_bg, fg_strong),
	}

	local rendered = kylver.template.render(ctx.templates["templates/kylver.json.tmpl"], vars)

	local ops: { SyncOp } = {
		{
			kind = "write",
			path = "$XDG_CONFIG_HOME/opencode/themes/kylver.json",
			content = rendered,
		},
	}

	if select_theme then
		local merge: MergeJsonOp = {
			kind = "merge_json",
			path = "$XDG_CONFIG_HOME/opencode/cli.json",
			patch = {
				theme = {
					name = "kylver",
					mode = mode,
				},
			},
			create_if_missing = true,
		}
		table.insert(ops, merge)
	end

	return {
		ops = ops,
	}
end

return Sync
