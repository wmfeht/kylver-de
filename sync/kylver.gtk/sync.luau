--!strict
-- SPDX-License-Identifier: MIT


local Sync = {}

local function hex6(color: string): string
	local c = kylver.color.rgb(color)
	return string.format("#%02x%02x%02x", c.r, c.g, c.b)
end

function Sync.reduce(ctx: SyncContext): SyncPlan
	local t = ctx.theme
	local ops: { SyncOp } = {}

	local sync_gsettings = ctx.settings.sync_gsettings ~= false
	local sync_gtk_css = ctx.settings.sync_gtk_css ~= false
	local inject_gtk_css = ctx.settings.inject_gtk_css ~= false
	local sync_fonts = ctx.settings.sync_fonts ~= false
	local sync_cursor = ctx.settings.sync_cursor ~= false

	local font_size = math.max(6, math.floor(t.typography.base_size + 0.5))
	local sans_font = string.format("%s %d", t.typography.sans, font_size)
	local mono_font = string.format("%s %d", t.typography.mono, font_size)

	-- Emit all file mutations before GSettings so GTK INI/CSS stay in sync even when
	-- gsettings-desktop-schemas is absent.
	local ini_settings: { [string]: string | number | boolean } = {
		["gtk-application-prefer-dark-theme"] = not t.is_light,
		["gtk-enable-animations"] = t.motion.animations_enabled,
	}
	if sync_fonts then
		ini_settings["gtk-font-name"] = sans_font
	end
	if sync_cursor then
		if ctx.input.cursor_theme ~= "" then
			ini_settings["gtk-cursor-theme-name"] = ctx.input.cursor_theme
		end
		ini_settings["gtk-cursor-theme-size"] = ctx.input.cursor_size
	end
	if ctx.appearance.icon_theme ~= nil and ctx.appearance.icon_theme ~= "" then
		ini_settings["gtk-icon-theme-name"] = ctx.appearance.icon_theme
	end

	local ini_sections: { [string]: { [string]: string | number | boolean } } = {
		Settings = ini_settings,
	}

	table.insert(ops, {
		kind = "merge_ini",
		path = "$XDG_CONFIG_HOME/gtk-3.0/settings.ini",
		sections = ini_sections,
		create_if_missing = true,
	})
	table.insert(ops, {
		kind = "merge_ini",
		path = "$XDG_CONFIG_HOME/gtk-4.0/settings.ini",
		sections = ini_sections,
		create_if_missing = true,
	})

	if sync_gtk_css then
		local accent_bg = hex6(t.surface.accent)
		local danger_bg = hex6(t.text.danger)
		local warning_bg = hex6(t.text.warning)
		local success_bg = hex6(t.text.success)

		local vars: { [string]: any } = {
			theme_name = t.name,
			tone = t.tone,
			accent_bg = accent_bg,
			accent_fg = kylver.color.readable_on(accent_bg, "#111827", "#ffffff"),
			text_accent = hex6(t.text.accent),
			window_bg = hex6(t.surface.base),
			window_fg = hex6(t.text.strong),
			view_bg = hex6(t.surface.raised),
			view_fg = hex6(t.text.base),
			headerbar_bg = hex6(t.surface.bar),
			headerbar_fg = hex6(t.text.strong),
			card_bg = hex6(t.surface.raised),
			card_fg = hex6(t.text.base),
			dialog_bg = hex6(t.surface.elevated),
			dialog_fg = hex6(t.text.strong),
			popover_bg = hex6(t.surface.overlay),
			popover_fg = hex6(t.text.strong),
			sidebar_bg = hex6(t.surface.bar),
			sidebar_fg = hex6(t.text.base),
			border_subtle = hex6(t.border.subtle),
			border_base = hex6(t.border.base),
			text_muted = hex6(t.text.muted),
			danger_bg = danger_bg,
			danger_fg = kylver.color.readable_on(danger_bg, "#111827", "#ffffff"),
			warning_bg = warning_bg,
			warning_fg = kylver.color.readable_on(warning_bg, "#111827", "#ffffff"),
			success_bg = success_bg,
			success_fg = kylver.color.readable_on(success_bg, "#111827", "#ffffff"),
			shade = kylver.color.rgba_css(t.surface.scrim, if t.is_light then 0.08 else 0.36),
		}

		local rendered_css = kylver.template.render(ctx.templates["templates/gtk-colors.css.tmpl"], vars)
		table.insert(ops, {
			kind = "write",
			path = "$XDG_CONFIG_HOME/gtk-3.0/kylver-colors.css",
			content = rendered_css,
		})
		table.insert(ops, {
			kind = "write",
			path = "$XDG_CONFIG_HOME/gtk-4.0/kylver-colors.css",
			content = rendered_css,
		})

		if inject_gtk_css then
			table.insert(ops, {
				kind = "managed_block",
				path = "$XDG_CONFIG_HOME/gtk-3.0/gtk.css",
				marker = "kylver.gtk",
				comment = "/*",
				placement = "top",
				create_if_missing = false,
				content = '@import url("kylver-colors.css");',
			})
			table.insert(ops, {
				kind = "managed_block",
				path = "$XDG_CONFIG_HOME/gtk-4.0/gtk.css",
				marker = "kylver.gtk",
				comment = "/*",
				placement = "top",
				create_if_missing = false,
				content = '@import url("kylver-colors.css");',
			})
		end
	end

	if sync_gsettings then
		table.insert(ops, {
			kind = "gsettings",
			schema = "org.gnome.desktop.interface",
			key = "color-scheme",
			value = ctx.appearance.color_scheme,
		})
		table.insert(ops, {
			kind = "gsettings",
			schema = "org.gnome.desktop.interface",
			key = "enable-animations",
			value = t.motion.animations_enabled,
		})

		if sync_fonts then
			table.insert(ops, {
				kind = "gsettings",
				schema = "org.gnome.desktop.interface",
				key = "font-name",
				value = sans_font,
			})
			table.insert(ops, {
				kind = "gsettings",
				schema = "org.gnome.desktop.interface",
				key = "monospace-font-name",
				value = mono_font,
			})
		end

		if sync_cursor then
			if ctx.input.cursor_theme ~= "" then
				table.insert(ops, {
					kind = "gsettings",
					schema = "org.gnome.desktop.interface",
					key = "cursor-theme",
					value = ctx.input.cursor_theme,
				})
			end
			table.insert(ops, {
				kind = "gsettings",
				schema = "org.gnome.desktop.interface",
				key = "cursor-size",
				value = ctx.input.cursor_size,
			})
		end

		if ctx.appearance.icon_theme ~= nil and ctx.appearance.icon_theme ~= "" then
			table.insert(ops, {
				kind = "gsettings",
				schema = "org.gnome.desktop.interface",
				key = "icon-theme",
				value = ctx.appearance.icon_theme,
			})
		end
	end

	return {
		ops = ops,
	}
end

return Sync
