--!strict
-- SPDX-License-Identifier: MIT

local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

local function clamp_int(value: number, lo: number, hi: number): number
	local rounded = math.floor(value + 0.5)
	if rounded < lo then
		return lo
	end
	if rounded > hi then
		return hi
	end
	return rounded
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local is_light = t.is_light

	local select_theme = ctx.settings.select_theme ~= false
	local sync_font = ctx.settings.sync_font ~= false
	local sync_roundness = ctx.settings.sync_roundness ~= false
	local sync_motion = ctx.settings.sync_motion ~= false
	local sync_transparency = ctx.settings.sync_transparency == true
	local surface_style = if type(ctx.settings.surface_style) == "string"
		then ctx.settings.surface_style
		else "layered"
	local accent_source = if type(ctx.settings.accent_source) == "string"
		then ctx.settings.accent_source
		else "surface"

	local base_bg = hex6(t.surface.base)
	local bar_bg = hex6(t.surface.bar)
	local raised_bg = hex6(t.surface.raised)
	local fg = hex6(t.text.base)
	local dim_text = hex6(t.text.muted)
	local accent = if accent_source == "text" then hex6(t.text.accent) else hex6(t.surface.accent)
	local danger = hex6(t.text.danger)
	local border = hex6(t.border.base)

	local surface = base_bg
	if surface_style == "layered" then
		surface = bar_bg
		if surface == base_bg then
			surface = raised_bg
		end
	elseif surface_style == "raised" then
		surface = raised_bg
	end

	-- Quiet neutral control surface (`bg_button_neutral`, `surface_base`).
	local muted = raised_bg
	if muted == base_bg then
		muted = hex6(kylver.color.blend(base_bg, fg, if is_light then 0.06 else 0.08))
	end

	-- Selection fill (`look.fill.highlight`).
	local highlight = hex6(t.palette.selection)
	if highlight == base_bg or highlight == muted then
		highlight = hex6(kylver.color.blend(base_bg, accent, if is_light then 0.18 else 0.24))
	end

	local vars: { [string]: any } = {
		theme_name = t.name,
		mode = if is_light then "light" else "dark",
		tone = t.tone,
		surface_style = surface_style,
		background = base_bg,
		surface = surface,
		text = fg,
		accent = accent,
		danger = danger,
		muted = muted,
		highlight = highlight,
		border = border,
		dim_text = dim_text,
		syntax_keyword = hex6(t.ansi.magenta),
		syntax_string = hex6(t.ansi.green),
		syntax_constant = hex6(t.palette.orange),
		syntax_type = hex6(t.ansi.cyan),
		syntax_preprocessor = hex6(t.ansi.yellow),
	}

	local rendered_theme = kylver.template.render(ctx.templates["templates/kylver.toml.tmpl"], vars)

	local ops: { SyncOp } = {
		{
			kind = "write",
			path = "$XDG_CONFIG_HOME/strata/themes/kylver.toml",
			content = rendered_theme,
		},
	}

	local settings_patch: { [string]: any } = {}
	local has_settings_patch = false

	if select_theme then
		settings_patch.mode = "theme"
		settings_patch.theme = "kylver"
		has_settings_patch = true
	end

	if sync_font then
		if t.typography.sans ~= "" then
			settings_patch.interface_font = t.typography.sans
		end
		settings_patch.text_size = clamp_int(t.typography.base_size, 8, 48)
		has_settings_patch = true
	end

	if sync_roundness then
		settings_patch.corner_roundness = clamp_int(t.roundness * 100, 0, 200)
		has_settings_patch = true
	end

	if sync_motion then
		settings_patch.reduce_motion = not t.motion.animations_enabled
		has_settings_patch = true
	end

	if sync_transparency then
		local bg_trans = clamp_int((1 - t.transparency.surface_opacity) * 100, 0, 100)
		local raised_trans = clamp_int((1 - t.transparency.raised_opacity) * 100, 0, 100)
		settings_patch.transparency_enabled = bg_trans > 0 or raised_trans > 0
		settings_patch.background_transparency = bg_trans
		settings_patch.raised_surface_transparency = raised_trans
		settings_patch.frosted_glass = t.transparency.frosted_glass
		has_settings_patch = true
	end

	if has_settings_patch then
		local merge: MergeTomlOp = {
			kind = "merge_toml",
			path = "$XDG_CONFIG_HOME/strata/settings.toml",
			patch = settings_patch,
			create_if_missing = false,
		}
		table.insert(ops, merge)
	end

	return {
		ops = ops,
	}
end

return Sync
