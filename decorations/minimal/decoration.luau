--!strict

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
}
