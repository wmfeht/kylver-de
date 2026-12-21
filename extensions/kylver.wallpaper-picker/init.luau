--!strict
-- SPDX-License-Identifier: MIT

-- kylver.wallpaper-picker/init.luau
-- Standalone modal Wallpaper Picker with widescreen 16:9 spring coverflow carousel.

local Card = require("card")
local Carousel = require("carousel")

type WallpaperEntry = Card.WallpaperEntry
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

local function fetch_wallpaper_mode(): string
	local ok, result = pcall(shell.theme.wallpaper_mode)
	if ok and (result == "same" or result == "per-monitor" or result == "span") then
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

local function fetch_output_names(): { string }
	local out: { string } = {}
	local ok, result = pcall(shell.monitor.call, "outputs", nil)
	if not ok or type(result) ~= "table" then
		return out
	end
	for _, item in ipairs(result :: { any }) do
		if type(item) == "table" then
			local row: { [string]: any } = item
			local enabled = row.enabled ~= false
			local mirror_of = row.mirror_of
			local is_independent = enabled and (mirror_of == nil or mirror_of == "")
			local name = if type(row.name) == "string" then row.name else ""
			if is_independent and name ~= "" then
				table.insert(out, name)
			end
		end
	end
	return out
end

local function resolve_initial_target(outputs: { string }, opened_monitor: string?): string?
	if type(opened_monitor) == "string" and opened_monitor ~= "" then
		for _, name in ipairs(outputs) do
			if name == opened_monitor then
				return name
			end
		end
		return opened_monitor
	end
	if #outputs > 0 then
		return outputs[1]
	end
	return nil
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
	if not keep_open then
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
	local outputs = fetch_output_names()
	local dir_info = fetch_wallpaper_dirs()
	return {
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
		outputs = outputs,
		target_output = resolve_initial_target(outputs, nil),
		wallpaper_dirs = dir_info.dirs,
		user_wallpaper_dirs = dir_info.user_dirs,
		primary_wallpaper_dir = dir_info.primary_dir,
		can_choose_image = dir_info.can_choose_image,
		can_open_folder = dir_info.can_open_folder,
	}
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
	state.selected = find_active_index(state.wallpapers)
	state.drag_start_index = nil
	state.mode = fetch_wallpaper_mode()
	state.outputs = fetch_output_names()
	apply_wallpaper_dirs(state)
	local opened_mon = if type(modal_ctx) == "table" and type(modal_ctx.monitor_name) == "string"
		then modal_ctx.monitor_name
		else nil
	state.target_output = resolve_initial_target(state.outputs, opened_mon)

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
		if next_mode == "same" or next_mode == "per-monitor" or next_mode == "span" then
			state.mode = next_mode
			pcall(shell.theme.set_wallpaper_mode, next_mode)
		end
	elseif action_id == "set_target_output" then
		if type(payload) == "table" and type(payload.output) == "string" and payload.output ~= "" then
			state.target_output = payload.output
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
		local kept = find_index_by_path(state.wallpapers, if cur then cur.path else nil)
		if kept ~= nil then
			state.selected = kept
		else
			state.selected = find_active_index(state.wallpapers)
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
