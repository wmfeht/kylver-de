--!strict
-- SPDX-License-Identifier: MIT

-- kylver.wallpaper-picker/init.luau
-- Standalone modal Wallpaper Picker with widescreen 16:9 spring coverflow carousel.

local Card = require("card")
local Carousel = require("carousel")

type WallpaperEntry = Card.WallpaperEntry
type WallpaperOutputTarget = Card.WallpaperOutputTarget
type WallpaperPickerState = Card.WallpaperPickerState

local MODAL_ID = "kylver.wallpaper-picker"
local PREFETCH_RADIUS = 4
local PREFETCH_MAX_PX = 960
local LARGE_IMAGE_BYTES = 1048576
local THUMB_FALLBACK_TOPIC = "thumb_fallback"
local THUMB_FALLBACK_DELAY_MS = 600

local M = {}

local function cancel_fallback_timer(state: WallpaperPickerState)
	if state.fallback_timer_id ~= nil then
		pcall(shell.timer.cancel, state.fallback_timer_id)
		state.fallback_timer_id = nil
	end
end

local function mark_visible_direct_fallback(state: WallpaperPickerState)
	local total = #state.wallpapers
	if total == 0 or state.selected < 1 or state.selected > total then
		return
	end
	local first_idx = math.max(1, state.selected - PREFETCH_RADIUS)
	local last_idx = math.min(total, state.selected + PREFETCH_RADIUS)
	for idx = first_idx, last_idx do
		local entry = state.wallpapers[idx]
		if
			entry.is_video ~= true
			and (entry.thumbnail_path == nil or entry.thumbnail_path == "")
			and entry.file_size ~= nil
			and entry.file_size > LARGE_IMAGE_BYTES
		then
			state.allow_direct_fallback[entry.path] = true
		end
	end
end

local function schedule_fallback_timer(state: WallpaperPickerState)
	if state.fallback_timer_id ~= nil then
		return
	end
	local ok, tid = pcall(shell.timer.after_ms, THUMB_FALLBACK_DELAY_MS, THUMB_FALLBACK_TOPIC, nil)
	if ok and type(tid) == "string" and tid ~= "" then
		state.fallback_timer_id = tid
	else
		mark_visible_direct_fallback(state)
	end
end

local function resolve_diffuse_backdrop(cfg: any): boolean
	if type(cfg) == "table" and type(cfg.diffuse_backdrop) == "boolean" then
		return cfg.diffuse_backdrop
	end
	return true
end

local function normalize_wallpapers(raw: { BackgroundEntry }): { WallpaperEntry }
	local out: { WallpaperEntry } = {}
	if type(raw) ~= "table" then
		return out
	end
	for _, item in ipairs(raw) do
		if type(item) == "table" and type(item.path) == "string" and item.path ~= "" then
			table.insert(out, {
				path = item.path,
				filename = if type(item.filename) == "string" then item.filename else "",
				label = if type(item.label) == "string" then item.label else "",
				theme_slug = if type(item.theme_slug) == "string" then item.theme_slug else "",
				is_user = item.is_user == true,
				is_video = item.is_video == true,
				is_hdr = item.is_hdr == true,
				is_active = item.is_active == true,
				thumbnail_path = if type(item.thumbnail_path) == "string" and item.thumbnail_path ~= ""
					then item.thumbnail_path
					else nil,
				width = if type(item.width) == "number" then item.width else nil,
				height = if type(item.height) == "number" then item.height else nil,
				file_size = if type(item.file_size) == "number" then item.file_size else nil,
			})
		end
	end
	return out
end

local function fetch_wallpapers(opts: BackgroundsOpts): { WallpaperEntry }
	local ok, result = pcall(shell.theme.backgrounds, opts)
	if ok then
		return normalize_wallpapers(result)
	end
	return {}
end

local function find_index_by_path(list: { WallpaperEntry }, path: string?): number?
	if path == nil or path == "" then
		return nil
	end
	for i, entry in ipairs(list) do
		if entry.path == path then
			return i
		end
	end
	return nil
end

local function find_active_index(list: { WallpaperEntry }): number
	for i, entry in ipairs(list) do
		if entry.is_active == true then
			return i
		end
	end
	return if #list > 0 then 1 else 0
end

local function current_entry(state: WallpaperPickerState): WallpaperEntry?
	if state.selected >= 1 and state.selected <= #state.wallpapers then
		return state.wallpapers[state.selected]
	end
	return nil
end

local function prefetch_window(state: WallpaperPickerState)
	local total = #state.wallpapers
	if total == 0 or state.selected < 1 or state.selected > total then
		return
	end

	local paths: { string } = {}
	local seen: { [string]: boolean } = {}
	local needs_fallback = false
	local function push_idx(idx: number)
		if idx < 1 or idx > total then
			return
		end
		local entry = state.wallpapers[idx]
		local path = entry.path
		if path ~= "" and not seen[path] then
			seen[path] = true
			table.insert(paths, path)
			if
				entry.is_video ~= true
				and (entry.thumbnail_path == nil or entry.thumbnail_path == "")
				and entry.file_size ~= nil
				and entry.file_size > LARGE_IMAGE_BYTES
				and state.allow_direct_fallback[path] ~= true
			then
				needs_fallback = true
			end
		end
	end

	push_idx(state.selected)
	for offset = 1, PREFETCH_RADIUS do
		push_idx(state.selected + offset)
		push_idx(state.selected - offset)
	end

	if #paths > 0 then
		pcall(shell.theme.prefetch_thumbnails, paths, PREFETCH_MAX_PX)
	end
	if needs_fallback then
		schedule_fallback_timer(state)
	end
end

local function step_selection(state: WallpaperPickerState, delta: number)
	local total = #state.wallpapers
	if total == 0 then
		state.selected = 0
		return
	end
	local next_idx = math.clamp(state.selected + delta, 1, total)
	if next_idx ~= state.selected then
		state.selected = next_idx
		prefetch_window(state)
	end
end

local function is_valid_mode(raw: any): boolean
	return raw == "same" or raw == "per-monitor" or raw == "span"
end

local function fetch_wallpaper_mode(): string
	local ok, result = pcall(shell.theme.wallpaper_mode)
	if ok and type(result) == "string" and is_valid_mode(result) then
		return result
	end
	return "same"
end

local function normalize_string_list(raw: any): { string }
	local out: { string } = {}
	if type(raw) ~= "table" then
		return out
	end
	for _, item in ipairs(raw :: { any }) do
		if type(item) == "string" and item ~= "" then
			table.insert(out, item)
		end
	end
	return out
end

local function fetch_wallpaper_dirs(): {
	dirs: { string },
	user_dirs: { string },
	primary_dir: string?,
	can_choose_image: boolean,
	can_open_folder: boolean,
}
	local ok, result = pcall(shell.theme.wallpaper_dirs)
	if not ok or type(result) ~= "table" then
		return {
			dirs = {},
			user_dirs = {},
			primary_dir = nil,
			can_choose_image = false,
			can_open_folder = false,
		}
	end
	local primary = if type(result.primary_dir) == "string" and result.primary_dir ~= ""
		then result.primary_dir
		else nil
	return {
		dirs = normalize_string_list(result.dirs),
		user_dirs = normalize_string_list(result.user_dirs),
		primary_dir = primary,
		can_choose_image = result.can_choose_image == true,
		can_open_folder = result.can_open_folder == true,
	}
end

local function apply_wallpaper_dirs(state: WallpaperPickerState)
	local info = fetch_wallpaper_dirs()
	state.wallpaper_dirs = info.dirs
	state.user_wallpaper_dirs = info.user_dirs
	state.primary_wallpaper_dir = info.primary_dir
	state.can_choose_image = info.can_choose_image
	state.can_open_folder = info.can_open_folder
end

local function optional_non_empty_string(raw: any): string?
	if type(raw) == "string" and raw ~= "" then
		return raw
	end
	return nil
end

local function has_output(outputs: { WallpaperOutputTarget }, name: string): boolean
	for _, out in ipairs(outputs) do
		if out.name == name then
			return true
		end
	end
	return false
end

local function resolve_mirror_source(mirrored: { [string]: string }, name: string): string
	local current = name
	local seen: { [string]: boolean } = {}
	while not seen[current] do
		seen[current] = true
		local parent = mirrored[current]
		if type(parent) == "string" and parent ~= "" then
			current = parent
		else
			break
		end
	end
	return current
end

local function fetch_wallpaper_outputs(): {
	available: boolean,
	mode: string?,
	outputs: { WallpaperOutputTarget },
	mirrored: { [string]: string },
	default_wallpaper: string?,
	span_wallpaper: string?,
}
	local ok, result = pcall(shell.theme.wallpaper_outputs)
	if not ok or type(result) ~= "table" then
		return {
			available = false,
			mode = nil,
			outputs = {},
			mirrored = {},
			default_wallpaper = nil,
			span_wallpaper = nil,
		}
	end
	local outputs: { WallpaperOutputTarget } = {}
	if type(result.outputs) == "table" then
		for _, item in ipairs(result.outputs :: { any }) do
			if type(item) == "table" then
				local row: { [string]: any } = item
				local name = optional_non_empty_string(row.name)
				if name ~= nil then
					table.insert(outputs, {
						name = name,
						wallpaper = optional_non_empty_string(row.wallpaper),
						source = optional_non_empty_string(row.source),
					})
				end
			end
		end
	end
	local mirrored: { [string]: string } = {}
	if type(result.mirrored) == "table" then
		for k, v in pairs(result.mirrored :: { [any]: any }) do
			if type(k) == "string" and k ~= "" and type(v) == "string" and v ~= "" then
				mirrored[k] = v
			end
		end
	end
	local mode: string? = if type(result.mode) == "string" and is_valid_mode(result.mode)
		then result.mode
		else nil
	return {
		available = result.available == true,
		mode = mode,
		outputs = outputs,
		mirrored = mirrored,
		default_wallpaper = optional_non_empty_string(result.default_wallpaper),
		span_wallpaper = optional_non_empty_string(result.span_wallpaper),
	}
end

local function reconcile_target_output(state: WallpaperPickerState)
	if not state.outputs_available then
		if
			type(state.target_output) == "string"
			and state.target_output ~= ""
			and state.target_output ~= "all"
		then
			state.fallback_output = state.target_output
		end
		return
	end
	state.fallback_output = nil
	if state.target_output == "all" then
		return
	end
	if type(state.target_output) == "string" and state.target_output ~= "" then
		local resolved = resolve_mirror_source(state.mirrored_outputs, state.target_output)
		if has_output(state.outputs, resolved) then
			state.target_output = resolved
			return
		end
	end
	state.target_output = if #state.outputs > 0 then state.outputs[1].name else nil
end

local function apply_wallpaper_outputs(state: WallpaperPickerState, sync_mode: boolean?)
	local info = fetch_wallpaper_outputs()
	state.outputs = info.outputs
	state.outputs_available = info.available
	state.mirrored_outputs = info.mirrored
	state.default_wallpaper = info.default_wallpaper
	state.span_wallpaper = info.span_wallpaper
	if sync_mode and info.mode ~= nil then
		state.mode = info.mode
	end
	reconcile_target_output(state)
end

local function resolve_initial_target(
	outputs: { WallpaperOutputTarget },
	outputs_available: boolean,
	mirrored: { [string]: string },
	opened_monitor: string?
): (string?, string?)
	if type(opened_monitor) == "string" and opened_monitor ~= "" then
		local resolved = resolve_mirror_source(mirrored, opened_monitor)
		if has_output(outputs, resolved) then
			return resolved, nil
		end
		if outputs_available then
			if #outputs > 0 then
				return outputs[1].name, nil
			end
			return nil, nil
		end
		return resolved, resolved
	end
	if #outputs > 0 then
		return outputs[1].name, nil
	end
	return nil, nil
end

local function find_applied_index(state: WallpaperPickerState): number
	local known, target_path = Card.target_wallpaper(state)
	if known then
		local idx = find_index_by_path(state.wallpapers, target_path)
		if idx ~= nil then
			return idx
		end
		return if #state.wallpapers > 0 then 1 else 0
	end
	return find_active_index(state.wallpapers)
end

local function apply_selected(state: WallpaperPickerState, keep_open: boolean)
	local entry = current_entry(state)
	if entry == nil then
		return
	end
	if state.mode == "per-monitor" and type(state.target_output) == "string" and state.target_output ~= "" then
		pcall(shell.theme.set_background, entry.path, {
			output = state.target_output,
			mode = state.mode,
		})
	elseif state.mode == "span" then
		pcall(shell.theme.set_background, entry.path, { mode = "span" })
	else
		pcall(shell.theme.set_background, entry.path, nil)
	end
	if keep_open then
		apply_wallpaper_outputs(state)
	else
		pcall(shell.ui.close_modal, MODAL_ID, "apply")
	end
end

function M.init(ctx: any): WallpaperPickerState
	shell.on("background.changed")
	shell.on("theme.changed")
	shell.on("theme.thumbnail_ready")
	shell.on("theme.wallpaper_imported")
	shell.on(THUMB_FALLBACK_TOPIC)

	local opts: BackgroundsOpts = {}
	local wallpapers = fetch_wallpapers(opts)
	local out_info = fetch_wallpaper_outputs()
	local dir_info = fetch_wallpaper_dirs()
	local initial_target, fallback_output =
		resolve_initial_target(out_info.outputs, out_info.available, out_info.mirrored, nil)
	local state: WallpaperPickerState = {
		wallpapers = wallpapers,
		selected = find_active_index(wallpapers),
		query_opts = opts,
		drag_start_index = nil,
		last_hero_w = 640,
		diffuse_backdrop = resolve_diffuse_backdrop(if type(ctx) == "table" then ctx.config else nil),
		allow_direct_fallback = {},
		fallback_timer_id = nil,
		opened = false,
		mode = fetch_wallpaper_mode(),
		outputs = out_info.outputs,
		outputs_available = out_info.available,
		mirrored_outputs = out_info.mirrored,
		default_wallpaper = out_info.default_wallpaper,
		span_wallpaper = out_info.span_wallpaper,
		fallback_output = fallback_output,
		target_output = initial_target,
		wallpaper_dirs = dir_info.dirs,
		user_wallpaper_dirs = dir_info.user_dirs,
		primary_wallpaper_dir = dir_info.primary_dir,
		can_choose_image = dir_info.can_choose_image,
		can_open_folder = dir_info.can_open_folder,
	}
	state.selected = find_applied_index(state)
	return state
end

function M.on_config_changed(state: WallpaperPickerState, new_config: any)
	state.diffuse_backdrop = resolve_diffuse_backdrop(new_config)
end

function M.on_open(state: WallpaperPickerState, args: any, modal_ctx: any): any
	local opts: BackgroundsOpts = {}
	if type(args) == "table" then
		if type(args.theme) == "string" and args.theme ~= "" then
			opts.theme = args.theme
		end
		if args.all_themes == true then
			opts.all_themes = true
		end
	end
	cancel_fallback_timer(state)
	state.opened = true
	state.allow_direct_fallback = {}
	state.query_opts = opts
	state.wallpapers = fetch_wallpapers(opts)
	state.drag_start_index = nil
	state.mode = fetch_wallpaper_mode()
	apply_wallpaper_outputs(state)
	apply_wallpaper_dirs(state)
	local opened_mon = if type(modal_ctx) == "table" and type(modal_ctx.monitor_name) == "string"
		then modal_ctx.monitor_name
		else nil
	local target, fallback =
		resolve_initial_target(state.outputs, state.outputs_available, state.mirrored_outputs, opened_mon)
	state.target_output = target
	state.fallback_output = fallback
	state.selected = find_applied_index(state)

	prefetch_window(state)
	return { cancel = false }
end

function M.on_close(state: WallpaperPickerState, _reason: string)
	state.opened = false
	cancel_fallback_timer(state)
	state.allow_direct_fallback = {}
	state.drag_start_index = nil
end

function M.destroy(state: WallpaperPickerState)
	state.opened = false
	cancel_fallback_timer(state)
end

function M.render_modal(state: WallpaperPickerState, modal_ctx: any): any
	return Carousel.render(state, modal_ctx)
end

function M.on_key(state: WallpaperPickerState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end

	local key = if type(ev.key) == "string" then ev.key else ""
	local shift = ev.shift == true

	if key == "Escape" or key == "Esc" then
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
		return true
	elseif key == "ArrowLeft" or key == "Left" or key == "h" then
		step_selection(state, -1)
		return true
	elseif key == "ArrowRight" or key == "Right" or key == "l" then
		step_selection(state, 1)
		return true
	elseif key == "Tab" then
		step_selection(state, if shift then -1 else 1)
		return true
	elseif key == "Home" then
		if #state.wallpapers > 0 and state.selected ~= 1 then
			state.selected = 1
			prefetch_window(state)
		end
		return true
	elseif key == "End" then
		if #state.wallpapers > 0 and state.selected ~= #state.wallpapers then
			state.selected = #state.wallpapers
			prefetch_window(state)
		end
		return true
	elseif key == "Enter" or key == "Return" then
		apply_selected(state, shift)
		return true
	end

	return false
end

function M.on_action(state: WallpaperPickerState, action_id: string, payload: any)
	if action_id == "toggle_modal" then
		pcall(shell.ui.toggle_modal, MODAL_ID, nil, nil)
		return
	elseif action_id == "close_picker" then
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
		return
	elseif action_id == "choose_image" then
		pcall(shell.theme.choose_wallpaper_image)
		return
	elseif action_id == "open_folder" then
		pcall(shell.theme.open_wallpaper_folder)
		return
	elseif action_id == "select_card" then
		if type(payload) ~= "table" or type(payload.index) ~= "number" then
			return
		end
		local idx = math.floor(payload.index)
		if idx < 1 or idx > #state.wallpapers then
			return
		end
		if idx == state.selected then
			apply_selected(state, false)
		else
			state.selected = idx
			prefetch_window(state)
		end
	elseif action_id == "set_mode" then
		if type(payload) ~= "table" or type(payload.mode) ~= "string" then
			return
		end
		local next_mode = payload.mode
		if is_valid_mode(next_mode) then
			state.mode = next_mode
			pcall(shell.theme.set_wallpaper_mode, next_mode)
			apply_wallpaper_outputs(state, false)
		end
	elseif action_id == "set_target_output" then
		if type(payload) == "table" and type(payload.output) == "string" and payload.output ~= "" then
			if payload.output == "all" then
				state.target_output = "all"
			else
				state.target_output = resolve_mirror_source(state.mirrored_outputs, payload.output)
			end
		end
	elseif action_id == "select_dot" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.clamp(math.floor(payload.index), 1, math.max(1, #state.wallpapers))
			if #state.wallpapers > 0 and idx ~= state.selected then
				state.selected = idx
				prefetch_window(state)
			end
		end
	elseif action_id == "carousel_wheel" then
		if type(payload) ~= "table" then
			return
		end
		local delta = 0
		if type(payload.steps_x) == "number" and payload.steps_x ~= 0 then
			delta = payload.steps_x
		elseif type(payload.step_x) == "number" and payload.step_x ~= 0 then
			delta = payload.step_x
		elseif type(payload.steps_y) == "number" and payload.steps_y ~= 0 then
			delta = payload.steps_y
		elseif type(payload.step_y) == "number" and payload.step_y ~= 0 then
			delta = payload.step_y
		elseif type(payload.steps) == "number" and payload.steps ~= 0 then
			delta = payload.steps
		elseif type(payload.dx) == "number" and payload.dx ~= 0 then
			delta = payload.dx
		elseif type(payload.dy) == "number" and payload.dy ~= 0 then
			delta = payload.dy
		end
		if delta > 0 then
			step_selection(state, 1)
		elseif delta < 0 then
			step_selection(state, -1)
		end
	elseif action_id == "carousel_drag" then
		if type(payload) ~= "table" then
			return
		end
		local phase = payload.phase
		if phase == "down" then
			state.drag_start_index = state.selected
		elseif phase == "move" then
			local start_idx = state.drag_start_index
			if start_idx ~= nil and type(payload.dx) == "number" and #state.wallpapers > 0 then
				local threshold = math.max(72, math.floor(state.last_hero_w * 0.22))
				local ratio = payload.dx / threshold
				local offset = if ratio >= 0 then math.floor(ratio + 0.5) else math.ceil(ratio - 0.5)
				local target = math.clamp(start_idx - offset, 1, #state.wallpapers)
				if target ~= state.selected then
					state.selected = target
					prefetch_window(state)
				end
			end
		elseif phase == "up" then
			local start_idx = state.drag_start_index
			if payload.cancelled == true and start_idx ~= nil and #state.wallpapers > 0 then
				local reverted = math.clamp(start_idx, 1, #state.wallpapers)
				if reverted ~= state.selected then
					state.selected = reverted
					prefetch_window(state)
				end
			end
			state.drag_start_index = nil
		end
	end
end

function M.on_event(state: WallpaperPickerState, topic: string, payload: any)
	if not state.opened then
		return
	end
	if topic == "background.changed" or topic == "theme.changed" then
		local cur = current_entry(state)
		state.wallpapers = fetch_wallpapers(state.query_opts)
		apply_wallpaper_outputs(state, true)
		local kept = find_index_by_path(state.wallpapers, if cur then cur.path else nil)
		if kept ~= nil then
			state.selected = kept
		else
			state.selected = find_applied_index(state)
		end
		prefetch_window(state)
	elseif topic == "theme.wallpaper_imported" then
		state.wallpapers = fetch_wallpapers(state.query_opts)
		local imported_path = if type(payload) == "table" and type(payload.path) == "string"
			then payload.path
			else nil
		local imported_idx = find_index_by_path(state.wallpapers, imported_path)
		state.selected = if imported_idx ~= nil then imported_idx else find_active_index(state.wallpapers)
		prefetch_window(state)
	elseif topic == "theme.thumbnail_ready" then
		if
			type(payload) == "table"
			and type(payload.source_path) == "string"
			and type(payload.thumbnail_path) == "string"
		then
			for _, entry in ipairs(state.wallpapers) do
				if entry.path == payload.source_path then
					entry.thumbnail_path = payload.thumbnail_path
				end
			end
		else
			local cur = current_entry(state)
			state.wallpapers = fetch_wallpapers(state.query_opts)
			local kept = find_index_by_path(state.wallpapers, if cur then cur.path else nil)
			state.selected = if kept ~= nil then kept else find_active_index(state.wallpapers)
		end
	elseif topic == THUMB_FALLBACK_TOPIC then
		state.fallback_timer_id = nil
		mark_visible_direct_fallback(state)
	end
end

return M
