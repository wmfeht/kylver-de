--!strict
-- SPDX-License-Identifier: MIT

type Clock = {
	unix_s: number,
	time: string,
	weekday: string,
	date: string,
}

type Theme = {
	surface: { base: string, accent: string },
	text: { accent: string, strong: string, base: string },
	typography: { sans: string, mono: string, font_scale: number },
	motion: { animations_enabled: boolean },
}

type Settings = {
	intensity: number?,
}

type Context = {
	clock: Clock,
	settings: Settings,
	theme: Theme,
	bounds: { number },
}

type Model = {
	clock: Clock,
	calm: boolean,
}

type Msg = { tag: "Tick", clock: Clock } | { tag: "Toggle" }
type Effect = { kind: string }

local function init(ctx: Context): (Model, { Effect })
	return { clock = ctx.clock, calm = false }, {}
end

local function subscriptions(_m: Model, _ctx: Context)
	return { { kind = "wall_clock", key = "seconds", step_ms = 1000, tag = "Tick" } }
end

local function update(m: Model, msg: Msg, _ctx: Context): (Model, { Effect })
	if msg.tag == "Tick" then
		return { clock = msg.clock, calm = m.calm }, {}
	end
	return { clock = m.clock, calm = not m.calm }, {}
end

local function point(x: number, y: number, color: string)
	return { x = x, y = y, color = color }
end

local function truncate_label(label: string, max_chars: number): string
	local char_len = utf8.len(label)
	if char_len == nil or char_len <= max_chars then
		return label
	end
	if max_chars <= 1 then
		local end_byte = utf8.offset(label, max_chars + 1)
		return if end_byte ~= nil then string.sub(label, 1, end_byte - 1) else label
	end
	local cut_byte = utf8.offset(label, max_chars)
	if cut_byte == nil then
		return label
	end
	return string.sub(label, 1, cut_byte - 1) .. "…"
end

local function view(m: Model, ctx: Context)
	local phase = (m.clock.unix_s % 8) * math.pi / 4
	local theme = ctx.theme
	local font = theme.typography
	local scale = if font.font_scale > 0 then font.font_scale else 1
	local intensity = if ctx.settings.intensity ~= nil then ctx.settings.intensity else 1
	local live = theme.motion.animations_enabled and not m.calm
	local x = if live then 0.5 + 0.18 * math.cos(phase) else 0.5
	local y = if live then 0.5 + 0.18 * math.sin(phase) else 0.5

	local mesh = {
		kind = "mesh",
		rows = 3,
		cols = 3,
		points = {
			point(0, 0, theme.text.accent),
			point(x, 0, theme.surface.accent),
			point(1, 0, "#9877fd"),
			point(0, y, theme.surface.accent),
			point(x, y, theme.text.accent),
			point(1, y, "#9877fd"),
			point(0, 1, "#9877fdb3"),
			point(x, 1, "#ffae97"),
			point(1, 1, "#ffae9740"),
		},
	}

	local date_chars = utf8.len(m.clock.date) or #m.clock.date
	local compact = scale > 1.25 or date_chars > 12
	local day_y = if compact then 96 else 106
	local time_y = if compact then 154 else 158
	local date_y = if compact then 218 else 212
	local time_size = (if compact then 50 else 66) * math.min(scale, 1.35)
	local day_size = 14 * math.min(scale, 1.25)
	local date_size = (if compact then 14 else 16) * math.min(scale, 1.2)
	local date_text = if compact then truncate_label(m.clock.date, 16) else m.clock.date
	local day_text = if compact then truncate_label(m.clock.weekday, 3) else m.clock.weekday

	return {
		kind = "scene",
		key = "root",
		box = { 0, 0, 320, 320 },
		children = {
			{
				kind = "circle",
				key = "sea",
				cx = 160,
				cy = 160,
				r = 160,
				fill = mesh,
				opacity = intensity * (if m.calm then 0.35 else 1),
				tween = { fields = { "fill.points", "opacity" }, ms = 900, ease = "linear" },
			},
			{ kind = "circle", key = "face", cx = 160, cy = 160, r = 120, fill = theme.surface.base },
			{
				kind = "text",
				key = "day",
				x = 160,
				y = day_y,
				align = "center",
				text = day_text,
				font = font.sans,
				size = day_size,
				color = theme.text.accent,
				max_width = 180,
			},
			{
				kind = "text",
				key = "time",
				x = 160,
				y = time_y,
				align = "center",
				text = m.clock.time,
				font = font.mono,
				size = time_size,
				color = theme.text.strong,
				tabular = true,
				max_width = 216,
			},
			{
				kind = "text",
				key = "date",
				x = 160,
				y = date_y,
				align = "center",
				text = date_text,
				font = font.sans,
				size = date_size,
				color = theme.text.base,
				max_width = 184,
			},
			{
				kind = "button",
				key = "mode",
				box = { 76, 76, 168, 168 },
				label = "Calm colors",
				pressed = m.calm,
				on_activate = { tag = "Toggle" },
			},
		},
	}
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
