--!strict
-- SPDX-License-Identifier: MIT


-- Bundled `kylver.minimal` window decoration pack.
-- Crisp 1px structural hairline borders with zero drop-shadow or glow bleed.

return {
	base = {
		radius = { token = "base_radius", scale = 1.0, continuous = false },
		border = {
			width = 1,
			placement = "outside",
			color = "border.subtle",
		},
		shadows = {},
		glow = {},
		transition = { enabled = true, stiffness = 560, damping = 42 },
	},
	rules = {
		{
			when = { focused = true },
			border = {
				width = 1,
				placement = "outside",
				color = "border.accent",
			},
		},
		{
			when = { grabbed = true },
			border = {
				width = 2,
				placement = "outside",
				color = "text.warning",
			},
		},
		{
			when = { drop_target = true },
			border = {
				width = 2,
				placement = "outside",
				color = "text.success",
			},
			glow = {},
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
					width = 2,
					placement = "outside",
					color = "border.accent",
				},
			}
		elseif ctx.overview_hovered then
			return {
				enabled = true,
				border = {
					width = 1.5,
					placement = "outside",
					color = { token = "border.accent", alpha = 0.65 },
				},
			}
		end
		return {
			enabled = true,
			border = {
				width = 1,
				placement = "outside",
				color = "border.subtle",
			},
		}
	end,
}
