--!strict
-- SPDX-License-Identifier: MIT

-- The 12 px discs are centered in square targets. Touching targets keep the gaps clickable.
local height = 28
local pitch = 20

return {
	base = {
		titlebar = {
			enabled = true,
			height = height,
			padding_x = (height - pitch) / 2,
			title_align = "center",
			button_side = "left",
			buttons = { "close", "minimize", "maximize" },
			button_style = "dots",
			button_size = pitch,
			button_gap = 0,
			background = "surface.elevated",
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
			when = { focused = false, is_light = false },
			titlebar = {
				background = { token = "surface.elevated", lighten = -0.045 },
			},
		},
		{
			when = { focused = false, is_light = true },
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
