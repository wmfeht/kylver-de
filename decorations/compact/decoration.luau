--!strict
-- SPDX-License-Identifier: MIT

return {
	base = {
		titlebar = {
			enabled = true,
			height = 30,
			padding_x = 6,
			title_align = "left",
			button_side = "right",
			buttons = { "minimize", "maximize", "close" },
			button_style = "pills",
			button_size = 24,
			button_gap = 4,
			background = "raised",
			divider = "subtle",
			show_icon = true,
			show_focus_dot = false,
			show_title = true,
		},
		tab_strip = {
			enabled = true,
			height = 30,
			padding_x = 6,
			padding_y = 2,
			gap = 2,
			style = "compact",
			close_visibility = "hover",
			close_size = 24,
			indicator_height = 2,
			compact_indicator_thickness = 3,
			background = "raised",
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
				background = "base",
			},
			tab_strip = {
				background = "base",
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
