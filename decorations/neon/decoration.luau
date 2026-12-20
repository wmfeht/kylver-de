--!strict
-- SPDX-License-Identifier: MIT


-- Bundled `kylver.neon` window decoration pack.
-- Showcases rotating conic gradient borders + dual-layer outer/inner accent glow via Rune.

return {
	base = {
		radius = { token = "base_radius", scale = 2.5, continuous = true },
		border = {
			width = 2,
			placement = "outside",
			color = "border.subtle",
		},
		shadows = {
			{
				x = 0,
				y = 10,
				blur = 24,
				spread = 0,
				color = "#000000",
				opacity = 0.45,
				punch_out = true,
			},
		},
		glow = {},
		transition = { enabled = true, stiffness = 420, damping = 34 },
	},
	rules = {
		{
			when = { focused = true },
			border = {
				width = 2.5,
				placement = "outside",
				gradient = {
					kind = "conic",
					angle_deg = 45,
					speed_deg_per_sec = 42,
					stops = {
						{ pos = 0.00, color = "border.accent" },
						{ pos = 0.35, color = "#cba6f7" },
						{ pos = 0.65, color = "#74c7ec" },
						{ pos = 1.00, color = "border.accent" },
					},
				},
			},
			glow = {
				{
					placement = "outer",
					blur = 24,
					spread = 2,
					color = "surface.accent",
					opacity = 0.34,
					pulse = {
						period = 4.0,
						min_opacity = 0.24,
						max_opacity = 0.40,
					},
				},
				{
					placement = "inner",
					blur = 6,
					spread = 0,
					color = "border.accent",
					opacity = 0.20,
				},
			},
		},
		{
			when = { grabbed = true },
			border = {
				width = 3,
				placement = "outside",
				gradient = {
					kind = "linear",
					angle_deg = 45,
					stops = {
						{ pos = 0.0, color = "text.warning" },
						{ pos = 1.0, color = "border.danger" },
					},
				},
			},
			glow = {
				{
					placement = "outer",
					blur = 26,
					spread = 2,
					color = "text.warning",
					opacity = 0.38,
				},
			},
		},
		{
			when = { drop_target = true },
			borders = {
				{
					width = 3,
					placement = "outside",
					color = "text.success",
				},
				{
					width = 1.5,
					placement = "inside",
					color = { token = "border.accent", alpha = 0.85 },
				},
			},
			glow = {
				{
					placement = "outer",
					blur = 24,
					spread = 2.5,
					color = "text.success",
					opacity = 0.38,
					pulse = {
						period = 1.6,
						min_opacity = 0.26,
						max_opacity = 0.46,
					},
				},
				{
					placement = "inner",
					blur = 8,
					spread = 0,
					color = "text.success",
					opacity = 0.22,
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
					gradient = {
						kind = "conic",
						angle_deg = 45,
						speed_deg_per_sec = 42,
						stops = {
							{ pos = 0.00, color = "border.accent" },
							{ pos = 0.35, color = "#cba6f7" },
							{ pos = 0.65, color = "#74c7ec" },
							{ pos = 1.00, color = "border.accent" },
						},
					},
				},
				glow = {
					{
						placement = "outer",
						blur = 26,
						spread = 2,
						color = "surface.accent",
						opacity = 0.38,
					},
					{
						placement = "inner",
						blur = 6,
						spread = 0,
						color = "border.accent",
						opacity = 0.22,
					},
				},
			}
		elseif ctx.overview_hovered then
			return {
				enabled = true,
				border = {
					width = 2,
					placement = "outside",
					color = { token = "border.accent", alpha = 0.75 },
				},
				glow = {
					{
						placement = "outer",
						blur = 16,
						spread = 1,
						color = "surface.accent",
						opacity = 0.20,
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
