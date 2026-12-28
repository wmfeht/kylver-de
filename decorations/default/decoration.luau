--!strict
-- SPDX-License-Identifier: MIT

return {
	base = {
		radius = { token = "base_radius", scale = 2.0, continuous = true },
		border = {
			width = 1,
			placement = "outside",
			color = "border.base",
		},
		shadows = {
			{
				x = 0,
				y = 2,
				blur = 5,
				spread = -1,
				color = "#0f1821",
				opacity = 0.24,
				punch_out = true,
			},
			{
				x = 0,
				y = 7,
				blur = 22,
				spread = -1,
				color = "#0f1821",
				opacity = 0.26,
				punch_out = true,
			},
		},
		glow = {},
		transition = { enabled = true, stiffness = 420, damping = 34 },
	},
	rules = {
		{
			when = { focused = true },
			borders = {},
			shadows = {
				{
					x = 0,
					y = 2,
					blur = 5,
					spread = 1,
					color = "#101c26",
					opacity = 0.65,
					punch_out = true,
				},
				{
					x = 0,
					y = 8,
					blur = 22,
					spread = 2,
					color = "#101c26",
					opacity = 0.45,
					punch_out = true,
				},
			},
			glow = {},
		},
		{
			when = { moving = true },
			border = {
				width = 1,
				placement = "outside",
				color = "text.muted",
			},
			shadows = {
				{
					x = 0,
					y = 1,
					blur = 4,
					spread = -1,
					color = "#0f1821",
					opacity = 0.18,
					punch_out = true,
				},
				{
					x = 0,
					y = 4,
					blur = 12,
					spread = -1,
					color = "#0f1821",
					opacity = 0.18,
					punch_out = true,
				},
			},
			glow = {},
		},
		{
			when = { grabbed = true },
			border = {
				width = 2,
				placement = "outside",
				color = "text.warning",
			},
			shadows = {
				{
					x = 0,
					y = 4,
					blur = 9,
					spread = -1,
					color = "#0f1821",
					opacity = 0.30,
					punch_out = true,
				},
				{
					x = 0,
					y = 14,
					blur = 32,
					spread = -3,
					color = "#0f1821",
					opacity = 0.38,
					punch_out = true,
				},
			},
			glow = {},
		},
		{
			when = { drop_target = true },
			border = {
				width = 3,
				placement = "outside",
				color = "text.success",
			},
			glow = {
				{
					placement = "outer",
					blur = 18,
					spread = 1.5,
					color = "text.success",
					opacity = 0.30,
					pulse = {
						period = 1.8,
						min_opacity = 0.22,
						max_opacity = 0.38,
					},
				},
				{
					placement = "inner",
					blur = 6,
					spread = 0,
					color = "text.success",
					opacity = 0.16,
				},
			},
		},
		{
			when = { floating = true },
			shadows = {
				{
					x = 0,
					y = 14,
					blur = 30,
					spread = 0,
					color = "#000000",
					opacity = 0.48,
					punch_out = true,
				},
				{
					x = 0,
					y = 3,
					blur = 8,
					spread = 0,
					color = "#000000",
					opacity = 0.28,
					punch_out = true,
				},
			},
		},
		{
			when = { fullscreen = true },
			enabled = false,
		},
		{
			when = { decoration_style = "none" },
			enabled = false,
		},
	},
	resolve = function(ctx: any): any
		if not ctx.in_overview then
			return nil
		end
		if ctx.overview_selected then
			return {
				enabled = true,
				border = {
					width = 3,
					placement = "outside",
					color = "border.accent",
				},
				glow = {
					{
						placement = "outer",
						blur = 22,
						spread = 2,
						color = "surface.accent",
						opacity = 0.34,
					},
					{
						placement = "inner",
						blur = 5,
						spread = 0,
						color = "border.accent",
						opacity = 0.18,
					},
				},
			}
		elseif ctx.overview_hovered then
			return {
				enabled = true,
				border = {
					width = 2,
					placement = "outside",
					color = { token = "border.accent", alpha = 0.72 },
				},
				glow = {
					{
						placement = "outer",
						blur = 14,
						spread = 1,
						color = "surface.accent",
						opacity = 0.16,
					},
				},
			}
		end
		return {
			enabled = true,
			border = {
				width = 2,
				placement = "outside",
				color = "border.subtle",
			},
			glow = {},
		}
	end,
}
