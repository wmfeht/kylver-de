--!strict
-- SPDX-License-Identifier: MIT

local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

local function hex8(color: string): string
	return kylver.color.with_alpha(hex6(color), 1.0)
end

local function alpha(color: string, opacity: number): string
	return kylver.color.with_alpha(hex6(color), opacity)
end

local function json_escape(s: string): string
	local out = string.gsub(s, "\\", "\\\\")
	out = string.gsub(out, "\"", "\\\"")
	out = string.gsub(out, "\n", "\\n")
	out = string.gsub(out, "\r", "\\r")
	out = string.gsub(out, "\t", "\\t")
	return out
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local is_light = t.is_light

	local surface_style = if type(ctx.settings.surface_style) == "string"
		then ctx.settings.surface_style
		else "layered"
	local accent_source = if type(ctx.settings.accent_source) == "string"
		then ctx.settings.accent_source
		else "surface"
	local strata_chrome = ctx.settings.strata_chrome ~= false

	local bg_base = hex6(t.surface.base)
	local bg_bar = hex6(t.surface.bar)
	local bg_raised = hex6(t.surface.raised)
	local bg_elevated = hex6(t.surface.elevated)
	local bg_overlay = hex6(t.surface.overlay)

	local fg_strong = hex6(t.text.strong)
	local fg_base = hex6(t.text.base)
	local fg_muted = hex6(t.text.muted)
	local fg_faint = hex6(kylver.color.blend(fg_muted, bg_base, 0.34))

	local border_base = hex6(t.border.base)
	local border_subtle = hex6(t.border.subtle)

	local accent = if accent_source == "text" then hex6(t.text.accent) else hex6(t.surface.accent)
	local accent_text = hex6(t.text.accent)
	local accent_hover = hex6(
		if is_light then kylver.color.darken(accent, 0.08) else kylver.color.lighten(accent, 0.08)
	)

	local red = hex6(t.ansi.red)
	local green = hex6(t.ansi.green)
	local yellow = hex6(t.ansi.yellow)
	local blue = hex6(t.ansi.blue)
	local magenta = hex6(t.ansi.magenta)
	local cyan = hex6(t.ansi.cyan)
	local orange = hex6(t.palette.orange or kylver.color.blend(red, yellow, 0.50))

	local success = hex6(t.text.success)
	local warning = hex6(t.text.warning)
	local danger = hex6(t.text.danger)
	local info = if string.lower(cyan) == string.lower(accent) then blue else cyan

	local bg_deep = bg_base
	if surface_style == "layered" then
		bg_deep = bg_bar
		if bg_deep == bg_base then
			bg_deep = hex6(kylver.color.darken(bg_base, if is_light then 0.03 else 0.05))
		end
	elseif surface_style == "raised" then
		bg_deep = bg_raised
	end

	local step_01 = if bg_raised == bg_base
		then hex6(kylver.color.blend(bg_base, fg_base, if is_light then 0.03 else 0.05))
		else bg_raised
	local step_02 = if bg_elevated == step_01
		then hex6(kylver.color.blend(step_01, fg_base, if is_light then 0.04 else 0.07))
		else bg_elevated
	local step_03 = if bg_overlay == step_02
		then hex6(kylver.color.blend(step_02, fg_base, if is_light then 0.05 else 0.08))
		else bg_overlay
	local step_04 = hex6(kylver.color.blend(step_03, fg_base, if is_light then 0.06 else 0.09))

	local on_accent = hex6(kylver.color.readable_on(accent, bg_deep, fg_strong))
	local on_inverse = hex6(kylver.color.readable_on(fg_strong, bg_deep, fg_strong))

	local hover_tint = if strata_chrome
		then alpha(accent, 0.15)
		else alpha(fg_base, if is_light then 0.06 else 0.08)
	local press_tint = if strata_chrome
		then alpha(accent, 0.22)
		else alpha(fg_base, if is_light then 0.10 else 0.14)

	local v1 = {
		text_stronger = hex8(fg_strong),
		text_strong = hex8(fg_strong),
		text_base = hex8(fg_base),
		text_weak = hex8(fg_muted),
		text_weaker = hex8(fg_faint),
		background_stronger = hex8(bg_deep),
		surface_raised_stronger_non_alpha = hex8(if strata_chrome then step_01 else step_02),
		surface_raised_base_hover = hover_tint,
		icon_base = hex8(if strata_chrome then accent else fg_base),
		icon_weak_base = if strata_chrome then alpha(accent, 0.80) else hex8(fg_muted),
		icon_warning_base = hex8(warning),
		icon_interactive_base = hex8(accent),
		syntax_comment = hex8(fg_muted),
		syntax_string = hex8(green),
		syntax_keyword = hex8(magenta),
		syntax_primitive = hex8(blue),
		syntax_property = hex8(cyan),
		syntax_type = hex8(yellow),
		syntax_constant = hex8(orange),
		syntax_punctuation = hex8(fg_base),
		syntax_operator = hex8(cyan),
		syntax_regexp = hex8(orange),
		syntax_info = hex8(info),
		syntax_variable = hex8(red),
		syntax_diff_add = hex8(green),
		syntax_diff_delete = hex8(red),
		markdown_heading = hex8(blue),
		markdown_strong = hex8(fg_strong),
		markdown_emph = hex8(yellow),
		markdown_quote = hex8(fg_muted),
		markdown_code = hex8(green),
	}

	local v2 = {
		bg_base = hex8(bg_base),
		bg_deep = hex8(bg_deep),
		bg_layer_01 = hex8(step_01),
		bg_layer_02 = hex8(step_02),
		bg_layer_03 = hex8(step_03),
		bg_layer_04 = hex8(step_04),
		bg_contrast = hex8(fg_strong),
		bg_accent = hex8(accent),
		bg_button_neutral = if strata_chrome then "#00000000" else hex8(step_02),
		bg_icon_button_contrast = alpha(fg_strong, 0.14),
		bg_inverse = hex8(fg_strong),
		bg_code_path = alpha(accent, 0.14),

		text_base = hex8(fg_base),
		text_muted = hex8(fg_muted),
		text_faint = hex8(fg_faint),
		text_accent = hex8(accent_text),
		text_accent_hover = hex8(accent_hover),
		text_inverse = hex8(on_inverse),
		text_contrast = hex8(on_accent),
		text_code_accent = hex8(accent_text),
		text_code_path = hex8(cyan),

		icon_base = hex8(if strata_chrome then accent else fg_base),
		icon_muted = if strata_chrome then alpha(accent, 0.80) else hex8(fg_muted),
		icon_faint = hex8(if strata_chrome then fg_muted else fg_faint),
		icon_contrast = hex8(on_accent),
		icon_inverse = hex8(on_inverse),
		icon_accent = hex8(accent),
		icon_accent_hover = hex8(accent_hover),

		border_base = if strata_chrome then alpha(border_base, 0.60) else hex8(border_base),
		border_muted = if strata_chrome then alpha(border_base, 0.28) else hex8(border_subtle),
		border_strong = hex8(border_base),
		border_inverse = alpha(on_inverse, 0.24),
		border_focus = hex8(accent),

		overlay_hover = hover_tint,
		overlay_pressed = press_tint,
		overlay_contrast_hover = alpha(on_accent, 0.14),
		overlay_contrast_pressed = alpha(on_accent, 0.22),
		overlay_scrim = alpha(hex6(t.surface.scrim), 0.56),

		state_bg_info = alpha(info, 0.16),
		state_fg_info = hex8(info),
		state_border_info = alpha(info, 0.45),
		state_bg_success = alpha(success, 0.16),
		state_fg_success = hex8(success),
		state_border_success = alpha(success, 0.45),
		state_bg_danger = alpha(danger, 0.16),
		state_fg_danger = hex8(danger),
		state_border_danger = alpha(danger, 0.45),
		state_bg_warning = alpha(warning, 0.16),
		state_fg_warning = hex8(warning),
		state_border_warning = alpha(warning, 0.45),

		agent_plan = hex8(blue),
		agent_build = hex8(accent),
		agent_explore = hex8(cyan),
		agent_review = hex8(magenta),
		agent_writer = hex8(green),

		illust_01 = hex8(step_01),
		illust_02 = hex8(step_02),
		illust_03 = hex8(step_03),

		blue_400 = hex8(kylver.color.blend(blue, bg_base, 0.30)),
		blue_500 = hex8(blue),
		blue_700 = hex8(kylver.color.blend(blue, fg_strong, 0.18)),
		blue_1100 = hex8(kylver.color.blend(blue, bg_deep, 0.72)),
		grey_300 = hex8(step_03),
		grey_500 = hex8(border_base),
		grey_700 = hex8(fg_muted),
		grey_800 = hex8(fg_base),
		red_500 = hex8(red),
		red_600 = hex8(kylver.color.blend(red, bg_base, 0.20)),
		red_800 = hex8(kylver.color.blend(red, fg_strong, 0.12)),
		red_900 = hex8(red),
		red_1200 = hex8(kylver.color.blend(red, bg_deep, 0.75)),
		yellow_900 = hex8(warning),

		alpha_dark_4 = if strata_chrome then "#00000000" else "#0000000a",
		alpha_dark_8 = if strata_chrome then "#00000000" else "#00000014",
		alpha_dark_10 = if strata_chrome then "#00000000" else "#0000001a",
		alpha_dark_12 = if strata_chrome then alpha(border_base, 0.35) else "#0000001f",
		alpha_dark_14 = if strata_chrome then alpha(border_base, 0.54) else "#00000024",
		alpha_dark_30 = if strata_chrome then "#00000000" else "#0000004d",
		alpha_dark_40 = if strata_chrome then "#00000000" else "#00000066",
		alpha_light_6 = if strata_chrome then alpha(fg_base, 0.06) else "#ffffff0f",
		alpha_light_10 = if strata_chrome and not is_light then alpha(accent, 0.22) else "#ffffff1a",
		alpha_light_16 = if strata_chrome then alpha(border_base, 0.60) else "#ffffff29",
		alpha_light_20 = if strata_chrome then alpha(border_base, 0.54) else "#ffffff33",
		alpha_light_40 = alpha(fg_strong, 0.40),
	}

	local vars: { [string]: any } = {
		theme_name = json_escape(t.name),
		theme_slug = json_escape(t.slug),
		mode = if is_light then "light" else "dark",
		tone = json_escape(t.tone),
		pal = {
			neutral = bg_base,
			ink = fg_base,
			primary = accent,
			accent = magenta,
			interactive = accent_text,
			success = success,
			warning = warning,
			error = danger,
			info = info,
			diff_add = green,
			diff_delete = red,
		},
		v1 = v1,
		v2 = v2,
	}

	local rendered = kylver.template.render(ctx.templates["templates/kylver-desktop-theme.json.tmpl"], vars)

	return {
		ops = {
			{
				kind = "write",
				path = "$XDG_CONFIG_HOME/opencode/kylver-desktop-theme.json",
				content = rendered,
			},
		},
	}
end

return Sync
