--!strict
-- SPDX-License-Identifier: MIT

return {
	base = {
		titlebar = {
			enabled = true,
			height = 41,
			padding_x = 8,
			title_align = "left",
			button_side = "right",
			buttons = { "pin", "minimize", "maximize", "close" },
			button_style = "icons",
			button_size = 32,
			button_gap = 4,
			background = "bar",
			divider = "subtle",
			show_icon = true,
			show_focus_dot = true,
			show_title = true,
		},
		tab_strip = {
			enabled = true,
			height = 41,
			padding_x = 8,
			padding_y = 2,
			gap = 4,
			style = "pills",
			close_visibility = "always",
			close_size = 32,
			indicator_height = 2,
			compact_indicator_thickness = 4,
			background = "bar",
			divider = "subtle",
			show_icon = true,
			show_title = true,
			truncate = "ellipsis",
		},
	},
	rules = {
		{
			when = { focused = false },
			titlebar = {
				background = "raised",
			},
		},
		{
			when = { urgent = true },
			titlebar = {
				divider = "accent",
			},
			tab_strip = {
				divider = "accent",
				urgent_indicator = "border.danger",
			},
		},
	},
}
