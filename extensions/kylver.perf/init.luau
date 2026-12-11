--!strict
-- kylver.perf
-- Live compositor frame rate (FPS) and kylver process CPU load bar readout.

type PerfConfig = {
	show_fps: boolean,
	show_cpu: boolean,
}

type PerfState = {
	config: PerfConfig,
	fps: number,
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

local function apply_snapshot(state: PerfState, snap: any)
	if type(snap) ~= "table" then
		return
	end
	if type(snap.compositor_fps) == "number" then
		state.fps = math.max(0, math.floor(snap.compositor_fps + 0.5))
	end
	if type(snap.compositor_cpu_tenths) == "number" then
		state.cpu_tenths = math.max(0, math.floor(snap.compositor_cpu_tenths + 0.5))
	end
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
		cpu_tenths = 0,
	}

	local ok, snap = pcall(shell.compositor.snapshot)
	if ok then
		apply_snapshot(state, snap)
	end

	shell.compositor.on_change(function(payload: any)
		apply_snapshot(state, payload)
	end)

	return state
end

function M.on_config_change(state: PerfState, cfg: any)
	state.config = normalize_config(cfg)
end

function M.on_event(state: PerfState, topic: string, payload: any)
	if topic == "compositor.changed" or string.sub(topic, 1, 11) == "compositor." then
		apply_snapshot(state, payload)
	end
end

function M.render_bar(state: PerfState, ctx: any): any
	local show_fps = state.config.show_fps
	local show_cpu = state.config.show_cpu
	if not show_fps and not show_cpu then
		return nil
	end

	local fps_str = string.format("%d FPS", state.fps)
	local cpu_str = format_cpu(state.cpu_tenths)
	local tooltip = string.format("Compositor: %d FPS · kylver CPU: %s", state.fps, cpu_str)

	if ctx and ctx.vertical then
		local rows: { any } = {}
		if show_fps then
			table.insert(
				rows,
				ui.text(tostring(state.fps), {
					key = "perf_fps_v",
					font_size = 10,
					font_weight = "medium",
					color = "bar.fg",
					tabular_nums = true,
				})
			)
		end
		if show_cpu then
			table.insert(
				rows,
				ui.text(cpu_str, {
					key = "perf_cpu_v",
					font_size = 10,
					color = "text.muted",
					tabular_nums = true,
				})
			)
		end
		return ui.col({
			key = "kylver_perf_bar_v",
			align = "center",
			gap = 1,
			padding = { v = 2, h = 4 },
			tooltip = tooltip,
		}, rows)
	end

	local items: { any } = {}
	if show_fps then
		table.insert(
			items,
			ui.text(fps_str, {
				key = "perf_fps",
				font_size = 11,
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
				font_size = 11,
				color = "text.muted",
			})
		)
	end
	if show_cpu then
		table.insert(
			items,
			ui.text("CPU " .. cpu_str, {
				key = "perf_cpu",
				font_size = 11,
				font_weight = "medium",
				color = "text.muted",
				tabular_nums = true,
			})
		)
	end

	return ui.row({
		key = "kylver_perf_bar",
		align = "center",
		gap = 5,
		padding = { h = 6, v = 2 },
		radius = 4,
		bg = "surface.raised",
		tooltip = tooltip,
	}, items)
end

return M
