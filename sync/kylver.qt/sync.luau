--!strict
-- SPDX-License-Identifier: MIT


local Sync = {}

local function argb(hex: string, alpha: number?): string
	return kylver.color.argb_hex(hex, alpha or 1.0)
end

local function rgb_csv(hex: string): string
	local c = kylver.color.rgb(hex)
	return string.format("%d,%d,%d", c.r, c.g, c.b)
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local ops: { SyncOp } = {}

	local sync_qt5ct = ctx.settings.sync_qt5ct ~= false
	local sync_qt6ct = ctx.settings.sync_qt6ct ~= false
	local sync_kdeglobals = ctx.settings.sync_kdeglobals ~= false

	local highlight_fg = kylver.color.readable_on(t.surface.accent, "#111827", "#ffffff")
	local midlight = kylver.color.blend(t.surface.raised, t.surface.elevated, 0.5)
	local dark_shadow = kylver.color.blend(t.surface.base, t.border.subtle, 0.5)
	local placeholder = kylver.color.blend(t.text.muted, t.surface.base, 0.25)

	-- Qt QPalette 21-role order:
	-- 0 WindowText, 1 Button, 2 Light, 3 Midlight, 4 Dark, 5 Mid, 6 Text, 7 BrightText,
	-- 8 ButtonText, 9 Base, 10 Window, 11 Shadow, 12 Highlight, 13 HighlightedText,
	-- 14 Link, 15 LinkVisited, 16 AlternateBase, 17 NoRole, 18 ToolTipBase,
	-- 19 ToolTipText, 20 PlaceholderText
	local active_list = {
		argb(t.text.strong),
		argb(t.surface.raised),
		argb(t.surface.elevated),
		argb(midlight),
		argb(dark_shadow),
		argb(t.border.base),
		argb(t.text.base),
		argb(t.text.strong),
		argb(t.text.strong),
		argb(t.surface.raised),
		argb(t.surface.base),
		argb(t.surface.bar),
		argb(t.surface.accent),
		argb(highlight_fg),
		argb(t.text.accent),
		argb(t.ansi.magenta),
		argb(t.surface.bar),
		argb(t.surface.base),
		argb(t.surface.elevated),
		argb(t.text.strong),
		argb(placeholder),
	}

	local disabled_list = {
		argb(t.text.muted),
		argb(t.surface.base),
		argb(t.surface.raised),
		argb(t.surface.raised),
		argb(dark_shadow),
		argb(t.border.subtle),
		argb(t.text.muted),
		argb(t.text.muted),
		argb(t.text.muted),
		argb(t.surface.base),
		argb(t.surface.base),
		argb(t.surface.bar),
		argb(t.border.subtle),
		argb(t.text.muted),
		argb(t.text.muted),
		argb(t.text.muted),
		argb(t.surface.bar),
		argb(t.surface.base),
		argb(t.surface.elevated),
		argb(t.text.muted),
		argb(t.text.muted),
	}

	local inactive_list = {
		argb(t.text.base),
		argb(t.surface.raised),
		argb(t.surface.elevated),
		argb(midlight),
		argb(dark_shadow),
		argb(t.border.subtle),
		argb(t.text.base),
		argb(t.text.strong),
		argb(t.text.base),
		argb(t.surface.raised),
		argb(t.surface.base),
		argb(t.surface.bar),
		argb(t.palette.selection),
		argb(t.text.strong),
		argb(t.text.accent),
		argb(t.ansi.magenta),
		argb(t.surface.bar),
		argb(t.surface.base),
		argb(t.surface.elevated),
		argb(t.text.strong),
		argb(placeholder),
	}

	local rendered_scheme = kylver.template.render(ctx.templates["templates/kylver.conf.tmpl"], {
		theme_name = t.name,
		tone = t.tone,
		active_colors = table.concat(active_list, ", "),
		disabled_colors = table.concat(disabled_list, ", "),
		inactive_colors = table.concat(inactive_list, ", "),
	})

	if sync_qt5ct then
		table.insert(ops, {
			kind = "write",
			path = "$XDG_CONFIG_HOME/qt5ct/colors/kylver.conf",
			content = rendered_scheme,
		})
		local qt5_sections: { [string]: { [string]: string | number | boolean } } = {
			Appearance = {
				custom_palette = true,
				color_scheme_path = ctx.paths.config_home .. "/qt5ct/colors/kylver.conf",
			},
		}
		table.insert(ops, {
			kind = "merge_ini",
			path = "$XDG_CONFIG_HOME/qt5ct/qt5ct.conf",
			sections = qt5_sections,
			create_if_missing = false,
		})
	end

	if sync_qt6ct then
		table.insert(ops, {
			kind = "write",
			path = "$XDG_CONFIG_HOME/qt6ct/colors/kylver.conf",
			content = rendered_scheme,
		})
		local qt6_sections: { [string]: { [string]: string | number | boolean } } = {
			Appearance = {
				custom_palette = true,
				color_scheme_path = ctx.paths.config_home .. "/qt6ct/colors/kylver.conf",
			},
		}
		table.insert(ops, {
			kind = "merge_ini",
			path = "$XDG_CONFIG_HOME/qt6ct/qt6ct.conf",
			sections = qt6_sections,
			create_if_missing = false,
		})
	end

	if sync_kdeglobals then
		local kde_sections: { [string]: { [string]: string | number | boolean } } = {
			General = {
				ColorScheme = "Kylver (" .. t.name .. ")",
				Name = "Kylver (" .. t.name .. ")",
				AccentColor = rgb_csv(t.surface.accent),
			},
			["Colors:Window"] = {
				BackgroundNormal = rgb_csv(t.surface.base),
				BackgroundAlternate = rgb_csv(t.surface.bar),
				ForegroundNormal = rgb_csv(t.text.strong),
				ForegroundInactive = rgb_csv(t.text.muted),
				ForegroundActive = rgb_csv(t.text.accent),
				ForegroundLink = rgb_csv(t.text.accent),
				ForegroundNegative = rgb_csv(t.text.danger),
				ForegroundNeutral = rgb_csv(t.text.warning),
				ForegroundPositive = rgb_csv(t.text.success),
				DecorationFocus = rgb_csv(t.border.accent),
				DecorationHover = rgb_csv(t.border.base),
			},
			["Colors:View"] = {
				BackgroundNormal = rgb_csv(t.surface.raised),
				BackgroundAlternate = rgb_csv(t.surface.base),
				ForegroundNormal = rgb_csv(t.text.base),
				ForegroundInactive = rgb_csv(t.text.muted),
				ForegroundActive = rgb_csv(t.text.accent),
				ForegroundLink = rgb_csv(t.text.accent),
				ForegroundNegative = rgb_csv(t.text.danger),
				ForegroundNeutral = rgb_csv(t.text.warning),
				ForegroundPositive = rgb_csv(t.text.success),
				DecorationFocus = rgb_csv(t.border.accent),
				DecorationHover = rgb_csv(t.border.base),
			},
			["Colors:Button"] = {
				BackgroundNormal = rgb_csv(t.surface.raised),
				BackgroundAlternate = rgb_csv(t.surface.elevated),
				ForegroundNormal = rgb_csv(t.text.strong),
				ForegroundInactive = rgb_csv(t.text.muted),
				ForegroundActive = rgb_csv(t.text.accent),
				DecorationFocus = rgb_csv(t.border.accent),
				DecorationHover = rgb_csv(t.border.base),
			},
			["Colors:Selection"] = {
				BackgroundNormal = rgb_csv(t.surface.accent),
				BackgroundAlternate = rgb_csv(t.palette.selection),
				ForegroundNormal = rgb_csv(highlight_fg),
				ForegroundInactive = rgb_csv(t.text.base),
			},
			["Colors:Tooltip"] = {
				BackgroundNormal = rgb_csv(t.surface.elevated),
				BackgroundAlternate = rgb_csv(t.surface.raised),
				ForegroundNormal = rgb_csv(t.text.strong),
				ForegroundInactive = rgb_csv(t.text.muted),
			},
			["Colors:Header"] = {
				BackgroundNormal = rgb_csv(t.surface.bar),
				BackgroundAlternate = rgb_csv(t.surface.base),
				ForegroundNormal = rgb_csv(t.text.strong),
				ForegroundInactive = rgb_csv(t.text.muted),
			},
			WM = {
				activeBackground = rgb_csv(t.surface.bar),
				activeForeground = rgb_csv(t.text.strong),
				inactiveBackground = rgb_csv(t.surface.base),
				inactiveForeground = rgb_csv(t.text.muted),
			},
		}
		table.insert(ops, {
			kind = "merge_ini",
			path = "$XDG_CONFIG_HOME/kdeglobals",
			sections = kde_sections,
			create_if_missing = false,
		})
	end

	return {
		ops = ops,
	}
end

return Sync
