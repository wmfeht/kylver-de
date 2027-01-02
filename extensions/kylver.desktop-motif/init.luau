--!strict
-- SPDX-License-Identifier: MIT

type Theme = {
	surface: { accent: string, base: string },
	text: { accent: string },
}

type Context = {
	theme: Theme,
}

type Model = {}
type Msg = { tag: string }
type Effect = { kind: string }

local function init(_ctx: Context): (Model, { Effect })
	return {}, {}
end

local function subscriptions(_m: Model, _ctx: Context)
	return {}
end

local function update(m: Model, _msg: Msg, _ctx: Context): (Model, { Effect })
	return m, {}
end

local function view(_m: Model, ctx: Context)
	local theme = ctx.theme
	return {
		kind = "scene",
		key = "root",
		box = { 0, 0, 160, 160 },
		children = {
			{
				kind = "group",
				key = "breath-group",
				loop = {
					key = "breath",
					field = "opacity",
					period_ms = 4000,
					direction = "forward",
					rest = 0.65,
					keyframes = {
						{ offset = 0, value = 0.45 },
						{ offset = 0.5, value = 0.85 },
						{ offset = 1, value = 0.45 },
					},
				},
				children = {
					{
						kind = "circle",
						key = "halo",
						cx = 80,
						cy = 80,
						r = 68,
						fill = {
							kind = "radial",
							cx = 0.5,
							cy = 0.5,
							r = 0.5,
							stops = {
								{ pos = 0, color = theme.text.accent },
								{ pos = 1, color = "#00000000" },
							},
						},
					},
					{
						kind = "circle",
						key = "ring",
						cx = 80,
						cy = 80,
						r = 38,
						stroke = { color = theme.surface.accent, width = 3 },
					},
				},
			},
		},
	}
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
