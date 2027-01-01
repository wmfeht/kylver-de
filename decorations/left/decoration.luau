--!strict
-- SPDX-License-Identifier: MIT

return {
	base = {
		titlebar = {
			enabled = true,
			height = 38,
			padding_x = 10,
			title_align = "center",
			button_side = "left",
			buttons = { "close", "minimize", "maximize" },
			button_style = "dots",
			button_size = 24,
			button_gap = 6,
			background = "bar",
			divider = "subtle",
			show_icon = false,
			show_focus_dot = false,
			show_title = true,
		},
		tab_strip = {
			enabled = true,
			height = 36,
			padding_x = 8,
			padding_y = 2,
			gap = 2,
			style = "folders",
			close_visibility = "active",
			close_size = 24,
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
