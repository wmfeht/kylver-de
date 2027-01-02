--!strict
-- SPDX-License-Identifier: MIT

type Sample = {
	time_ms: number,
	percent: number,
	gap: boolean?,
}

type Theme = {
	surface: { base: string, raised: string, accent: string, scrim: string },
	text: { strong: string, base: string, muted: string, accent: string, warning: string },
	border: { subtle: string },
	typography: { sans: string, mono: string, font_scale: number },
	radius: { sm: number, md: number },
}

type Context = {
	theme: Theme,
	clock: { time: string },
	snapshots: { [string]: any }?,
}

type Model = {
	samples: { Sample },
	paused: boolean,
	available: boolean,
	last_ok_ms: number?,
	last_ok_label: string?,
	frozen_end_ms: number?,
	pending_gap: boolean,
}

type CpuPayload = {
	available: boolean?,
	percent: number?,
	sample_time_ms: number?,
	time_ms: number?,
	label: string?,
}

type Msg =
	| { tag: "Pause" }
	| {
		tag: "CpuSample",
		value: CpuPayload?,
		sample_ms: number?,
		sample_time_ms: number?,
		available: boolean?,
	}

type Effect = { kind: string }

local WINDOW_MS = 60000
local GAP_THRESHOLD_MS = 5000
local PLOT_X = 12
local PLOT_Y = 44
local PLOT_W = 296
local PLOT_H = 80

local function init(_ctx: Context): (Model, { Effect })
	return {
		samples = {},
		paused = false,
		available = false,
		last_ok_ms = nil,
		last_ok_label = nil,
		frozen_end_ms = nil,
		pending_gap = false,
	}, {}
end

local function subscriptions(m: Model, _ctx: Context)
	if m.paused then
		return {}
	end
	return { { kind = "service", key = "cpu", source = "system.cpu", tag = "CpuSample" } }
end

local function last_sample_time(samples: { Sample }): number?
	if #samples == 0 then
		return nil
	end
	return samples[#samples].time_ms
end

local function prune_samples(samples: { Sample }, end_ms: number): { Sample }
	local cutoff = end_ms - WINDOW_MS
	local out: { Sample } = {}
	for _, s in samples do
		if s.time_ms >= cutoff then
			table.insert(out, s)
		end
	end
	return out
end

local function update(m: Model, msg: Msg, ctx: Context): (Model, { Effect })
	if msg.tag == "Pause" then
		local next_paused = not m.paused
		return {
			samples = m.samples,
			paused = next_paused,
			available = m.available,
			last_ok_ms = m.last_ok_ms,
			last_ok_label = m.last_ok_label,
			frozen_end_ms = if next_paused then (m.frozen_end_ms or last_sample_time(m.samples)) else nil,
			pending_gap = if next_paused then m.pending_gap else true,
		}, {}
	end

	if m.paused then
		return m, {}
	end

	local payload = msg.value
	local is_available = false
	if msg.available == false then
		is_available = false
	elseif payload ~= nil and payload.available == false then
		is_available = false
	elseif payload ~= nil and type(payload.percent) == "number" then
		is_available = true
	end

	if not is_available then
		return {
			samples = m.samples,
			paused = m.paused,
			available = false,
			last_ok_ms = m.last_ok_ms,
			last_ok_label = m.last_ok_label,
			frozen_end_ms = m.frozen_end_ms,
			pending_gap = true,
		}, {}
	end

	local raw_pct = if payload ~= nil and payload.percent ~= nil then payload.percent else 0
	local pct = math.clamp(raw_pct, 0, 100)
	local t_ms = if payload ~= nil and type(payload.sample_time_ms) == "number"
		then payload.sample_time_ms
		elseif payload ~= nil and type(payload.time_ms) == "number" then payload.time_ms
		elseif type(msg.sample_ms) == "number" then msg.sample_ms
		elseif type(msg.sample_time_ms) == "number" then msg.sample_time_ms
		else (if m.last_ok_ms ~= nil then m.last_ok_ms + 1000 else 1000)

	local samples = prune_samples(m.samples, t_ms)
	table.insert(samples, {
		time_ms = t_ms,
		percent = pct,
		gap = m.pending_gap,
	})
	local label = if payload ~= nil and type(payload.label) == "string"
		then payload.label
		else ctx.clock.time

	return {
		samples = samples,
		paused = m.paused,
		available = true,
		last_ok_ms = t_ms,
		last_ok_label = label,
		frozen_end_ms = m.frozen_end_ms,
		pending_gap = false,
	}, {}
end

local function build_segments(samples: { Sample }, end_ms: number): { { { number } } }
	local start_ms = end_ms - WINDOW_MS
	local segments: { { { number } } } = {}
	local current: { { number } } = {}
	local prev_t: number? = nil

	for _, s in samples do
		local break_run = s.gap == true or (prev_t ~= nil and (s.time_ms - prev_t) > GAP_THRESHOLD_MS)
		if break_run and #current > 0 then
			table.insert(segments, current)
			current = {}
		end
		local frac = math.clamp((s.time_ms - start_ms) / WINDOW_MS, 0, 1)
		local px = PLOT_X + frac * PLOT_W
		local py = PLOT_Y + (1 - math.clamp(s.percent, 0, 100) / 100) * PLOT_H
		table.insert(current, { px, py })
		prev_t = s.time_ms
	end

	if #current > 0 then
		table.insert(segments, current)
	end
	return segments
end

local function append_plot_nodes(children: { any }, m: Model, theme: Theme)
	local end_ms = if m.paused and m.frozen_end_ms ~= nil
		then m.frozen_end_ms
		else (last_sample_time(m.samples) or 0)
	local segments = build_segments(m.samples, end_ms)

	for idx, seg in segments do
		if #seg >= 2 then
			table.insert(children, {
				kind = "polyline",
				key = "series-" .. tostring(idx),
				points = seg,
				stroke = {
					color = theme.text.accent,
					width = 2,
					cap = "round",
					join = "round",
				},
			})
		elseif #seg == 1 then
			local pt = seg[1]
			table.insert(children, {
				kind = "circle",
				key = "dot-" .. tostring(idx),
				cx = pt[1],
				cy = pt[2],
				r = 2.5,
				fill = theme.text.accent,
			})
		end
	end
end

local function view(m: Model, ctx: Context)
	local theme = ctx.theme
	local font = theme.typography
	local scale = if font.font_scale > 0 then font.font_scale else 1
	local control_label = if m.paused then "Resume" else "Pause"
	local readout = "—"
	if #m.samples > 0 then
		local latest = m.samples[#m.samples]
		readout = string.format("%d%%", math.floor(latest.percent + 0.5))
	end

	local children: { any } = {
		{
			kind = "rect",
			key = "plot-backing",
			box = { PLOT_X, PLOT_Y, PLOT_W, PLOT_H },
			radius = theme.radius.sm,
			fill = {
				kind = "linear",
				angle_deg = 180,
				stops = {
					{ pos = 0, color = "#00000000" },
					{ pos = 1, color = "#00000033" },
				},
			},
			stroke = { color = theme.border.subtle, width = 1 },
		},
		{
			kind = "rect",
			key = "readout-backing",
			box = { 12, 8, 76, 28 },
			radius = theme.radius.sm,
			fill = theme.surface.base,
		},
		{
			kind = "text",
			key = "value",
			x = 50,
			y = 22,
			align = "center",
			text = if m.available then readout else (if #m.samples > 0 then readout else "—"),
			font = font.mono,
			size = 15 * math.min(scale, 1.2),
			color = theme.text.strong,
			tabular = true,
			max_width = 64,
		},
		{
			kind = "rect",
			key = "pause-backing",
			box = { 232, 8, 76, 28 },
			radius = theme.radius.sm,
			fill = theme.surface.base,
			stroke = { color = theme.border.subtle, width = 1 },
		},
		{
			kind = "text",
			key = "pause-label",
			x = 270,
			y = 22,
			align = "center",
			text = control_label,
			font = font.sans,
			size = 12 * math.min(scale, 1.2),
			color = theme.text.strong,
			max_width = 64,
		},
		{
			kind = "button",
			key = "pause-toggle",
			box = { 232, 8, 76, 28 },
			label = control_label,
			pressed = m.paused,
			on_activate = { tag = "Pause" },
		},
	}

	if #m.samples > 0 then
		append_plot_nodes(children, m, theme)
	end

	if not m.available then
		local suffix = if m.last_ok_label ~= nil then " · Last " .. m.last_ok_label else ""
		table.insert(children, {
			kind = "rect",
			key = "unavailable-backing",
			box = { 24, 68, 272, 28 },
			radius = theme.radius.sm,
			fill = theme.surface.base,
		})
		table.insert(children, {
			kind = "text",
			key = "unavailable",
			x = 160,
			y = 82,
			align = "center",
			text = "CPU readings unavailable" .. suffix,
			font = font.sans,
			size = 12 * math.min(scale, 1.15),
			color = theme.text.warning,
			max_width = 256,
		})
	end

	return {
		kind = "scene",
		key = "root",
		box = { 0, 0, 320, 140 },
		children = children,
	}
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
