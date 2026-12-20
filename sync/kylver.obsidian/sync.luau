--!strict
-- SPDX-License-Identifier: MIT

local Sync = {}

local THEME_MANIFEST_JSON = [[{
  "name": "Kylver",
  "version": "1.0.0",
  "minAppVersion": "1.0.0",
  "author": "Kylver",
  "description": "Automatically synced from your active Kylver desktop theme, tone, typography, and roundness."
}
]]

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

local function rgb_csv(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("%d, %d, %d", c.r, c.g, c.b)
end

local function hsl_components(color: string): (number, number, number)
	local c = kylver.color.rgb_f(color)
	local max_c = math.max(c.r, c.g, c.b)
	local min_c = math.min(c.r, c.g, c.b)
	local delta = max_c - min_c
	local l = (max_c + min_c) / 2

	local h = 0
	local s = 0
	if delta > 1e-6 then
		s = delta / (1 - math.abs(2 * l - 1))
		if max_c == c.r then
			h = ((c.g - c.b) / delta) % 6
		elseif max_c == c.g then
			h = ((c.b - c.r) / delta) + 2
		else
			h = ((c.r - c.g) / delta) + 4
		end
		h = h * 60
		if h < 0 then
			h = h + 360
		end
	end

	return math.floor(h + 0.5) % 360, math.floor(s * 100 + 0.5), math.floor(l * 100 + 0.5)
end

local function shift_hover(color: string, is_light: boolean, delta: number): string
	local base = hex6(color)
	if is_light then
		return hex6(kylver.color.darken(base, delta))
	end
	return hex6(kylver.color.lighten(base, delta))
end

local function escape_css_font(name: string): string
	local escaped = string.gsub(name, "\\", "\\\\")
	escaped = string.gsub(escaped, '"', '\\"')
	return '"' .. escaped .. '"'
end

local function px(value: number): string
	return string.format("%dpx", math.max(0, math.floor(value + 0.5)))
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local is_light = t.is_light
	local sync_fonts = ctx.settings.sync_fonts ~= false
	local sync_roundness = ctx.settings.sync_roundness ~= false
	local colored_headings = ctx.settings.colored_headings ~= false
	local sync_syntax = ctx.settings.sync_syntax ~= false
	local accent_source = if type(ctx.settings.accent_source) == "string"
		then ctx.settings.accent_source
		else "surface"

	local bg = hex6(t.surface.base)
	local bar_bg = hex6(t.surface.bar)
	local raised_bg = hex6(t.surface.raised)
	local elevated_bg = hex6(t.surface.elevated)
	local dark_bg = hex6(t.palette.dark_background)

	local fg = hex6(t.text.base)
	local fg_strong = hex6(t.text.strong)
	local fg_muted = hex6(t.text.muted)
	local fg_faint = hex6(kylver.color.blend(fg_muted, bg, 0.38))

	if raised_bg == bg then
		raised_bg = hex6(kylver.color.blend(bg, fg, if is_light then 0.04 else 0.06))
	end
	if elevated_bg == raised_bg then
		elevated_bg = hex6(kylver.color.blend(raised_bg, fg, if is_light then 0.05 else 0.08))
	end

	local accent = if accent_source == "text" then hex6(t.text.accent) else hex6(t.surface.accent)
	local accent_hover = shift_hover(accent, is_light, 0.06)
	local text_accent = hex6(t.text.accent)
	local text_accent_hover = shift_hover(text_accent, is_light, 0.06)
	local accent_h, accent_s, accent_l = hsl_components(accent)

	local border_subtle = hex6(t.border.subtle)
	local border_base = hex6(t.border.base)
	local border_accent = hex6(t.border.accent)

	local red = hex6(t.ansi.red)
	local green = hex6(t.ansi.green)
	local yellow = hex6(t.ansi.yellow)
	local blue = hex6(t.ansi.blue)
	local magenta = hex6(t.ansi.magenta)
	local cyan = hex6(t.ansi.cyan)
	local orange = hex6(t.palette.orange)
	local pink = hex6(kylver.color.blend(magenta, red, 0.45))

	local danger = hex6(t.text.danger)
	local danger_hover = shift_hover(danger, is_light, 0.06)
	local warning = hex6(t.text.warning)
	local success = hex6(t.text.success)

	local h1 = if colored_headings then red else fg_strong
	local h2 = if colored_headings then green else fg_strong
	local h3 = if colored_headings then yellow else fg_strong
	local h4 = if colored_headings then blue else fg_strong
	local h5 = if colored_headings then magenta else fg_strong
	local h6 = if colored_headings then cyan else fg_strong

	local body_blocks: { string } = {}
	if sync_fonts then
		local sans = escape_css_font(t.typography.sans)
		local mono = escape_css_font(t.typography.mono)
		table.insert(
			body_blocks,
			table.concat({
				"  /* Typography (synced from Kylver) */",
				string.format("  --font-interface-theme: %s, sans-serif;", sans),
				string.format("  --font-text-theme: %s, sans-serif;", sans),
				string.format("  --font-monospace-theme: %s, monospace;", mono),
			}, "\n")
		)
	end

	if sync_roundness then
		local unit = t.base_radius * t.roundness
		local r_s = px(unit)
		local r_m = px(unit * 1.5)
		local r_l = px(unit * 2.5)
		local r_xl = px(unit * 3.5)
		table.insert(
			body_blocks,
			table.concat({
				"  /* Corner radii (synced from Kylver base_radius * roundness) */",
				string.format("  --radius-s: %s;", r_s),
				string.format("  --radius-m: %s;", r_m),
				string.format("  --radius-l: %s;", r_l),
				string.format("  --radius-xl: %s;", r_xl),
				string.format("  --input-radius: %s;", r_s),
				string.format("  --button-radius: %s;", r_s),
				string.format("  --tab-radius: %s;", r_s),
				string.format("  --tab-radius-active: %s;", r_s),
				string.format("  --checkbox-radius: %s;", px(unit * 0.75)),
				string.format("  --callout-radius: %s;", r_m),
				string.format("  --modal-radius: %s;", r_l),
				string.format("  --prompt-radius: %s;", r_l),
			}, "\n")
		)
	end

	if not t.motion.animations_enabled then
		table.insert(
			body_blocks,
			table.concat({
				"  /* Reduced motion (synced from Kylver motion.animations_enabled) */",
				"  --anim-duration-none: 0ms;",
				"  --anim-duration-superfast: 0ms;",
				"  --anim-duration-fast: 0ms;",
				"  --anim-duration-moderate: 0ms;",
				"  --anim-duration-slow: 0ms;",
			}, "\n")
		)
	end

	local body_extras = if #body_blocks > 0 then "\n\n" .. table.concat(body_blocks, "\n\n") else ""

	local syntax_vars_block = ""
	local syntax_rules_block = ""
	if sync_syntax then
		syntax_vars_block = "\n\n"
			.. table.concat({
				"  /* Code & syntax tokens */",
				string.format("  --code-normal: %s;", cyan),
				string.format("  --code-background: %s;", raised_bg),
				string.format("  --code-comment: %s;", fg_muted),
				string.format("  --code-function: %s;", blue),
				string.format("  --code-important: %s;", orange),
				string.format("  --code-keyword: %s;", red),
				string.format("  --code-operator: %s;", blue),
				string.format("  --code-property: %s;", cyan),
				string.format("  --code-punctuation: %s;", fg_muted),
				string.format("  --code-string: %s;", green),
				string.format("  --code-tag: %s;", magenta),
				string.format("  --code-value: %s;", yellow),
			}, "\n")

		syntax_rules_block = "\n\n"
			.. table.concat({
				"/* CodeMirror syntax highlighting */",
				".cm-s-obsidian span.cm-keyword { color: var(--code-keyword); }",
				".cm-s-obsidian span.cm-string, .cm-s-obsidian span.cm-string-2 { color: var(--code-string); }",
				".cm-s-obsidian span.cm-number, .cm-s-obsidian span.cm-atom { color: var(--code-value); }",
				".cm-s-obsidian span.cm-comment { color: var(--code-comment); font-style: italic; }",
				".cm-s-obsidian span.cm-operator { color: var(--code-operator); }",
				".cm-s-obsidian span.cm-def, .cm-s-obsidian span.cm-variable-2 { color: var(--code-function); }",
				".cm-s-obsidian span.cm-property { color: var(--code-property); }",
				".cm-s-obsidian span.cm-tag, .cm-s-obsidian span.cm-meta { color: var(--code-tag); }",
				".markdown-rendered code { color: var(--code-normal); background-color: var(--code-background); }",
			}, "\n")
	end

	local vars: { [string]: any } = {
		theme_name = t.name,
		tone = t.tone,
		mode = if is_light then "light" else "dark",
		accent_h = accent_h,
		accent_s = accent_s,
		accent_l = accent_l,
		bg = bg,
		bar_bg = bar_bg,
		raised_bg = raised_bg,
		elevated_bg = elevated_bg,
		dark_bg = dark_bg,
		hover_bg = kylver.color.rgba_css(fg, if is_light then 0.06 else 0.08),
		active_hover_bg = kylver.color.rgba_css(accent, if is_light then 0.16 else 0.20),
		border_subtle = border_subtle,
		border_base = border_base,
		border_accent = border_accent,
		box_shadow = kylver.color.rgba_css(t.surface.scrim, if is_light then 0.12 else 0.40),
		modal_cover = kylver.color.rgba_css(t.surface.scrim, if is_light then 0.35 else 0.65),
		fg = fg,
		fg_strong = fg_strong,
		fg_muted = fg_muted,
		fg_faint = fg_faint,
		accent = accent,
		accent_hover = accent_hover,
		text_accent = text_accent,
		text_accent_hover = text_accent_hover,
		text_on_accent = kylver.color.readable_on(accent, "#111827", "#ffffff"),
		text_on_accent_inverted = kylver.color.readable_on(bg, "#111827", "#ffffff"),
		selection_bg = kylver.color.rgba_css(accent, if is_light then 0.22 else 0.28),
		highlight_bg = kylver.color.rgba_css(yellow, if is_light then 0.30 else 0.24),
		danger = danger,
		danger_hover = danger_hover,
		danger_rgb = rgb_csv(danger),
		warning = warning,
		success = success,
		success_rgb = rgb_csv(success),
		red = red,
		red_rgb = rgb_csv(red),
		orange = orange,
		orange_rgb = rgb_csv(orange),
		yellow = yellow,
		yellow_rgb = rgb_csv(yellow),
		green = green,
		green_rgb = rgb_csv(green),
		cyan = cyan,
		cyan_rgb = rgb_csv(cyan),
		blue = blue,
		blue_rgb = rgb_csv(blue),
		magenta = magenta,
		magenta_rgb = rgb_csv(magenta),
		pink = pink,
		pink_rgb = rgb_csv(pink),
		h1 = h1,
		h2 = h2,
		h3 = h3,
		h4 = h4,
		h5 = h5,
		h6 = h6,
		link_color = blue,
		link_hover = shift_hover(blue, is_light, 0.07),
		link_unresolved = fg_muted,
		tag_bg = kylver.color.rgba_css(cyan, if is_light then 0.12 else 0.16),
		tag_bg_hover = kylver.color.rgba_css(cyan, if is_light then 0.20 else 0.26),
		tag_border = kylver.color.rgba_css(cyan, if is_light then 0.28 else 0.34),
		blockquote_bg = kylver.color.rgba_css(accent, if is_light then 0.05 else 0.07),
		scrollbar_thumb = kylver.color.rgba_css(fg, if is_light then 0.18 else 0.20),
		scrollbar_thumb_hover = kylver.color.rgba_css(fg, if is_light then 0.30 else 0.34),
		body_extras = body_extras,
		syntax_vars_block = syntax_vars_block,
		syntax_rules_block = syntax_rules_block,
	}

	local rendered_css = kylver.template.render(ctx.templates["templates/theme.css.tmpl"], vars)

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/obsidian/themes/Kylver/manifest.json",
				content = THEME_MANIFEST_JSON,
			},
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/obsidian/themes/Kylver/theme.css",
				content = rendered_css,
			},
		},
	}
end

return Sync
