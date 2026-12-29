--!strict
-- SPDX-License-Identifier: MIT

type PerfConfig = {
	show_fps: boolean,
	show_cpu: boolean,
}

type PerfState = {
	config: PerfConfig,
	fps: number,
	output_fps: { [string]: number },
	cpu_tenths: number,
}

local M = {}

local function normalize_config(raw: any): PerfConfig
	local cfg = if type(raw) == "table" then raw else {}
	return {
		show_fps = cfg.show_fps ~= false,
		show_cpu = cfg.show_cpu ~= false,
	}
end

local function apply_output_fps(state: PerfState, outputs: any): boolean
	if type(outputs) ~= "table" then
		return false
	end
	local next_output_fps: { [string]: number } = {}
	local changed = false
	for _, out in outputs do
		if
			type(out) == "table"
			and type(out.name) == "string"
			and out.name ~= ""
			and type(out.fps) == "number"
		then
			local value = math.max(0, math.floor(out.fps + 0.5))
			next_output_fps[out.name] = value
			if state.output_fps[out.name] ~= value then
				changed = true
			end
		end
	end
	for name in state.output_fps do
		if next_output_fps[name] == nil then
			changed = true
			break
		end
	end
	state.output_fps = next_output_fps
	return changed
end

local function apply_snapshot(state: PerfState, snap: any): boolean
	if type(snap) ~= "table" then
		return false
	end
	local prev_fps = state.fps
	local prev_cpu = state.cpu_tenths
	if type(snap.compositor_fps) == "number" then
		state.fps = math.max(0, math.floor(snap.compositor_fps + 0.5))
	end
	if type(snap.compositor_cpu_tenths) == "number" then
		state.cpu_tenths = math.max(0, math.floor(snap.compositor_cpu_tenths + 0.5))
	end
	local output_fps_changed = apply_output_fps(state, snap.outputs)
	local fps_changed = state.config.show_fps and (state.fps ~= prev_fps or output_fps_changed)
	local cpu_changed = state.config.show_cpu and state.cpu_tenths ~= prev_cpu
	return fps_changed or cpu_changed
end

local function resolve_fps(state: PerfState, ctx: any): number
	local monitor_name = if type(ctx) == "table" and type(ctx.monitor_name) == "string"
		then ctx.monitor_name
		else nil
	if monitor_name ~= nil and state.output_fps[monitor_name] ~= nil then
		return state.output_fps[monitor_name]
	end
	return state.fps
end

local function format_cpu(tenths: number): string
	local whole = math.floor(tenths / 10)
	local frac = tenths % 10
	return string.format("%d.%d%%", whole, frac)
end

function M.init(): PerfState
	local state: PerfState = {
		config = normalize_config(shell.config.get()),
		fps = 0,
		output_fps = {},
		cpu_tenths = 0,
	}

	local ok, snap = pcall(shell.compositor.snapshot)
	if ok then
		apply_snapshot(state, snap)
	end

	pcall(shell.compositor.on_change, nil)

	return state
end

function M.on_config_changed(state: PerfState, cfg: any)
	state.config = normalize_config(cfg)
end

function M.on_event(state: PerfState, topic: string, payload: any): boolean
	if topic == "compositor.changed" or string.sub(topic, 1, 11) == "compositor." then
		return apply_snapshot(state, payload)
	end
	return false
end

-- build_styled_text clamps the scaled font to at least six logical pixels.
local MIN_FONT_SIZE = 6

-- Allow a little over the embedded mono font's 0.6 em advance per cell.
local function vertical_size(width: number, cells: number): number
	return math.min(10, width / (0.625 * cells))
end

local function vertical_metric(
	key: string,
	first: string,
	second: string,
	width: number,
	font_scale: number
): ViewNode
	local size = vertical_size(width, math.max(#first, #second))
	-- Keep the digits together. Move the percent sign down before shrinking the label.
	if size * font_scale < MIN_FONT_SIZE and #second > #first and string.sub(second, -1) == "%" then
		local number = string.sub(second, 1, -2)
		second = number .. "\n%"
		size = vertical_size(width, #number)
	end
	-- At 8pt even three cells can exceed the bar. Fit the minimum-size glyphs as a group.
	local scale = size * font_scale / MIN_FONT_SIZE
	return ui.text(first .. "\n" .. second, {
		key = key,
		align = "center",
		font_family = "mono",
		font_size = size,
		scale = if scale < 1 then scale else nil,
		font_weight = "medium",
		color = "bar.fg",
	})
end

function M.render_bar(state: PerfState, ctx: any): any
	local show_fps = state.config.show_fps
	local show_cpu = state.config.show_cpu
	if not show_fps and not show_cpu then
		return nil
	end

	local fps = resolve_fps(state, ctx)
	local fps_str = string.format("%d FPS", fps)
	local cpu_str = format_cpu(state.cpu_tenths)
	local details: { string } = {}
	if show_fps then
		table.insert(details, "Compositor: " .. fps_str)
	end
	if show_cpu then
		table.insert(details, "kylver CPU: " .. cpu_str)
	end
	local tooltip = table.concat(details, " · ")
	local thickness = if ctx and ctx.bar_thickness and ctx.bar_thickness > 0 then ctx.bar_thickness else 30
	local font_scale = if ctx and ctx.font_scale and ctx.font_scale > 0 then ctx.font_scale else 1

	if ctx and ctx.vertical then
		-- The renderer scales font sizes, but the bar thickness already includes that scale.
		local width = (thickness - 1) / font_scale
		local rows: { any } = {}
		if show_fps then
			table.insert(rows, vertical_metric("perf_fps_v", tostring(fps), "FPS", width, font_scale))
		end
		if show_cpu then
			local cpu = if vertical_size(width, #cpu_str) < 8
				then string.format("%d%%", math.round(state.cpu_tenths / 10))
				else cpu_str
			table.insert(rows, vertical_metric("perf_cpu_v", "CPU", cpu, width, font_scale))
		end
		return ui.col({
			key = "kylver_perf_bar_v",
			width = thickness - 1,
			align = "center",
			gap = 3,
			padding = { v = 2, h = 0 },
			tooltip = tooltip,
		}, rows)
	end

	-- Rune's line height is 1.25 em. Leave a pixel clear on each side of the pill.
	local available = thickness - 2
	local line_scale = 1.25 * font_scale
	local size = math.min(11, available / line_scale)
	local padding = math.clamp((available - size * line_scale) / 2, 0, 2)
	local items: { any } = {}
	if show_fps then
		table.insert(
			items,
			ui.text(fps_str, {
				key = "perf_fps",
				font_size = size,
				font_weight = "medium",
				color = "bar.fg",
				tabular_nums = true,
			})
		)
	end
	if show_fps and show_cpu then
		table.insert(
			items,
			ui.text("·", {
				key = "perf_sep",
				font_size = size,
				color = "text.muted",
			})
		)
	end
	if show_cpu then
		table.insert(
			items,
			ui.text("CPU " .. cpu_str, {
				key = "perf_cpu",
				font_size = size,
				font_weight = "medium",
				color = "bar.fg",
				tabular_nums = true,
			})
		)
	end

	return ui.row({
		key = "kylver_perf_bar",
		align = "center",
		gap = 5,
		padding = { h = 6, v = padding },
		radius = 4,
		bg = "surface.raised",
		tooltip = tooltip,
	}, items)
end

return M
