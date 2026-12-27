--!strict
-- SPDX-License-Identifier: MIT

local Card = require("./card")
local Carousel = require("./carousel")

type ThemeEntry = Card.ThemeEntry
type ThemePalette = Card.ThemePalette
type ThemePickerState = Card.ThemePickerState

local MODAL_ID = "kylver.theme-picker"
local PREFETCH_RADIUS = 4
local PREFETCH_MAX_PX = 960
local LARGE_IMAGE_BYTES = Card.LARGE_IMAGE_BYTES
local THUMB_FALLBACK_TOPIC = "theme_picker.thumb_fallback"
local THUMB_FALLBACK_DELAY_MS = 600

local M = {}

local function resolve_bool_setting(cfg: any, key: string, default_val: boolean): boolean
	if type(cfg) == "table" then
		local val = cfg[key]
		if type(val) == "boolean" then
			return val
		end
	end
	return default_val
end

local function is_deletable_user_theme(state: ThemePickerState, entry: ThemeEntry?): boolean
	if entry == nil then
		return false
	end
	if entry.is_user ~= true or entry.is_stock == true or entry.is_active == true then
		return false
	end
	if entry.deletable == true then
		return true
	end
	return state.preview_active
		and state.preview_slug == entry.slug
		and state.deletable_slugs[entry.slug] == true
end

local function update_deletable_slugs(state: ThemePickerState, reset: boolean)
	local prev = state.deletable_slugs
	local next_map: { [string]: boolean } = {}
	for _, entry in ipairs(state.themes) do
		if reset or entry.slug ~= state.preview_slug or entry.deletable == true then
			if entry.deletable == true then
				next_map[entry.slug] = true
			end
		elseif state.preview_active and prev[entry.slug] == true then
			next_map[entry.slug] = true
		end
	end
	state.deletable_slugs = next_map
end

local function cancel_fallback_timer(state: ThemePickerState)
	state.fallback_timer_gen += 1
	if state.fallback_timer_id ~= nil then
		local tid = state.fallback_timer_id
		state.fallback_timer_id = nil
		pcall(shell.timer.cancel, tid)
	end
end

local function schedule_fallback_timer(state: ThemePickerState)
	if not state.opened or state.fallback_timer_id ~= nil then
		return
	end
	state.fallback_timer_gen += 1
	local expected_gen = state.fallback_timer_gen
	local ok, tid = pcall(shell.timer.after_ms, THUMB_FALLBACK_DELAY_MS, THUMB_FALLBACK_TOPIC, nil)
	if ok and type(tid) == "string" and tid ~= "" then
		if state.opened and state.fallback_timer_gen == expected_gen then
			state.fallback_timer_id = tid
		else
			pcall(shell.timer.cancel, tid)
		end
	end
end

local function mark_visible_direct_fallback(state: ThemePickerState)
	local total = #state.filtered
	if total == 0 or state.selected < 1 or state.selected > total then
		return
	end
	local first_idx = math.max(1, state.selected - PREFETCH_RADIUS)
	local last_idx = math.min(total, state.selected + PREFETCH_RADIUS)
	for idx = first_idx, last_idx do
		local entry = state.filtered[idx]
		local safe_preview = Card.sanitize_local_image_path(entry.preview_path)
		local safe_thumb = Card.sanitize_local_image_path(entry.thumbnail_path)
		if
			safe_preview ~= nil
			and safe_thumb == nil
			and entry.preview_file_size ~= nil
			and entry.preview_file_size > LARGE_IMAGE_BYTES
		then
			state.allow_direct_fallback[safe_preview] = true
		end
	end
end

local function normalize_theme_list(raw: { ThemeEntry }): { ThemeEntry }
	local out: { ThemeEntry } = {}
	if type(raw) ~= "table" then
		return out
	end
	for _, item in ipairs(raw) do
		if type(item) == "table" and type(item.slug) == "string" and item.slug ~= "" then
			local palette: ThemePalette = if type(item.palette) == "table" then item.palette else {}
			table.insert(out, {
				slug = item.slug,
				name = if type(item.name) == "string" and item.name ~= "" then item.name else item.slug,
				dir = if type(item.dir) == "string" then item.dir else "",
				is_user = item.is_user == true,
				is_stock = item.is_stock == true,
				deletable = item.deletable == true,
				is_active = item.is_active == true,
				is_light = item.is_light == true,
				preview_path = Card.sanitize_local_image_path(item.preview_path),
				preview_file_size = if type(item.preview_file_size) == "number"
					then item.preview_file_size
					else nil,
				thumbnail_path = Card.sanitize_local_image_path(item.thumbnail_path),
				background_count = if type(item.background_count) == "number" then item.background_count else 0,
				palette = palette,
			})
		end
	end
	return out
end

local function fetch_themes_checked(): (boolean, { ThemeEntry })
	local ok, result = pcall(shell.theme.list)
	if ok and type(result) == "table" then
		return true, normalize_theme_list(result)
	end
	return false, {}
end

local function find_index_by_slug(list: { ThemeEntry }, slug: string?): number?
	if slug == nil or slug == "" then
		return nil
	end
	for i, entry in ipairs(list) do
		if entry.slug == slug then
			return i
		end
	end
	return nil
end

local function reconcile_confirm_delete(state: ThemePickerState)
	local target = state.confirm_delete
	if target == nil then
		return
	end
	local idx = find_index_by_slug(state.themes, target.slug)
	if idx == nil then
		state.confirm_delete = nil
		state.confirm_choice = "cancel"
		return
	end
	local refreshed = state.themes[idx]
	if is_deletable_user_theme(state, refreshed) then
		state.confirm_delete = refreshed
	else
		state.confirm_delete = nil
		state.confirm_choice = "cancel"
	end
end

local function find_active_index(list: { ThemeEntry }): number
	for i, entry in ipairs(list) do
		if entry.is_active == true then
			return i
		end
	end
	return if #list > 0 then 1 else 0
end

local function current_entry(state: ThemePickerState): ThemeEntry?
	if state.selected >= 1 and state.selected <= #state.filtered then
		return state.filtered[state.selected]
	end
	return nil
end

local function rebuild_filtered(state: ThemePickerState, preferred_slug: string?, prefer_active: boolean)
	local query = string.lower(state.filter)
	local filtered: { ThemeEntry } = {}

	if query == "" then
		for _, entry in ipairs(state.themes) do
			table.insert(filtered, entry)
		end
	else
		for _, entry in ipairs(state.themes) do
			local name_l = string.lower(entry.name)
			local slug_l = string.lower(entry.slug)
			if string.find(name_l, query, 1, true) ~= nil or string.find(slug_l, query, 1, true) ~= nil then
				table.insert(filtered, entry)
			end
		end
	end

	state.filtered = filtered
	if #filtered == 0 then
		state.selected = 0
		return
	end

	local kept = find_index_by_slug(filtered, preferred_slug)
	if kept ~= nil then
		state.selected = kept
	elseif prefer_active then
		state.selected = find_active_index(filtered)
	else
		state.selected = math.clamp(if state.selected > 0 then state.selected else 1, 1, #filtered)
	end
end

local function prefetch_window(state: ThemePickerState)
	if not state.opened then
		return
	end
	local total = #state.filtered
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
		local entry = state.filtered[idx]
		local safe_preview = Card.sanitize_local_image_path(entry.preview_path)
		local safe_thumb = Card.sanitize_local_image_path(entry.thumbnail_path)
		if safe_preview ~= nil and not seen[safe_preview] then
			seen[safe_preview] = true
			table.insert(paths, safe_preview)
			if
				safe_thumb == nil
				and entry.preview_file_size ~= nil
				and entry.preview_file_size > LARGE_IMAGE_BYTES
				and state.allow_direct_fallback[safe_preview] ~= true
			then
				needs_fallback = true
			end
		end
	end

	-- Prioritize [active, active+1, active-1, active+2, active-2, ...]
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

local function theme_call_succeeded(ok: boolean, result: JsonValue): boolean
	return ok and (type(result) ~= "table" or (result :: JsonObject).ok ~= false)
end

local function apply_preview(state: ThemePickerState, slug: string)
	local ok, res = pcall(shell.theme.preview_colors, slug)
	if theme_call_succeeded(ok, res) then
		state.preview_active = true
		state.preview_slug = slug
	end
end

local function revert_preview(state: ThemePickerState)
	if state.preview_active then
		state.preview_active = false
		state.preview_slug = nil
		pcall(shell.theme.preview_colors, nil)
	end
end

local function sync_live_preview_on_navigate(state: ThemePickerState)
	if not state.live_preview_on_navigate then
		return
	end
	local entry = current_entry(state)
	if entry ~= nil and state.preview_slug ~= entry.slug then
		apply_preview(state, entry.slug)
	end
end

local function select_index(state: ThemePickerState, next_idx: number)
	local total = #state.filtered
	if total == 0 then
		state.selected = 0
		return
	end
	local clamped = math.clamp(next_idx, 1, total)
	if clamped ~= state.selected then
		state.selected = clamped
		prefetch_window(state)
		sync_live_preview_on_navigate(state)
	end
end

local function step_selection(state: ThemePickerState, delta: number)
	if #state.filtered == 0 then
		state.selected = 0
		return
	end
	select_index(state, state.selected + delta)
end

local function apply_selected(state: ThemePickerState, keep_open: boolean)
	local entry = current_entry(state)
	if entry == nil then
		return
	end
	local ok, res = pcall(shell.theme.apply, entry.slug)
	if not theme_call_succeeded(ok, res) then
		return
	end
	-- Committing the theme supersedes any transient preview
	state.preview_active = false
	state.preview_slug = nil
	-- Reflect active checkmark immediately for keep-open workflows
	for _, item in ipairs(state.themes) do
		item.is_active = item.slug == entry.slug
	end
	if not keep_open then
		state.opened = false
		cancel_fallback_timer(state)
		pcall(shell.ui.close_modal, MODAL_ID, "apply")
	end
end

local function confirm_delete_now(state: ThemePickerState)
	local target = state.confirm_delete
	state.confirm_delete = nil
	state.confirm_choice = "cancel"
	if target == nil or not is_deletable_user_theme(state, target) then
		return
	end
	local slug = target.slug
	if state.preview_active and state.preview_slug == slug then
		revert_preview(state)
	end
	local ok, res = pcall(shell.theme.remove, slug)
	if not theme_call_succeeded(ok, res) then
		local list_ok, refreshed = fetch_themes_checked()
		if list_ok then
			state.themes = refreshed
			update_deletable_slugs(state, false)
		end
		rebuild_filtered(state, slug, false)
		prefetch_window(state)
		return
	end

	-- Refresh catalog immediately so the removed theme disappears even before fs watch fires
	local prev_idx = state.selected
	local list_ok, refreshed = fetch_themes_checked()
	if list_ok then
		state.themes = refreshed
	end
	local remaining: { ThemeEntry } = {}
	for _, entry in ipairs(state.themes) do
		if entry.slug ~= slug then
			table.insert(remaining, entry)
		end
	end
	state.themes = remaining
	update_deletable_slugs(state, false)
	rebuild_filtered(state, nil, false)
	if #state.filtered > 0 then
		state.selected = math.clamp(prev_idx, 1, #state.filtered)
		prefetch_window(state)
	end
end

local function pop_utf8_char(s: string): string
	local len = #s
	if len == 0 then
		return ""
	end
	local i = len
	while i > 1 do
		local b = string.byte(s, i)
		-- UTF-8 continuation bytes are 10xxxxxx (0x80..0xBF)
		if b ~= nil and b >= 0x80 and b <= 0xBF then
			i -= 1
		else
			break
		end
	end
	return string.sub(s, 1, i - 1)
end

local function is_printable_text(text: string): boolean
	if #text == 0 then
		return false
	end
	local b = string.byte(text, 1)
	if b == nil or b < 0x20 or b == 0x7F then
		return false
	end
	return true
end

function M.init(ctx: any): ThemePickerState
	shell.on("theme.changed")
	shell.on("theme.catalog_changed")
	shell.on("theme.thumbnail_ready")
	shell.on(THUMB_FALLBACK_TOPIC)
	pcall(shell.ipc.register, MODAL_ID, nil)
	pcall(shell.ipc.register, "theme-picker", nil)

	local cfg: any = if type(ctx) == "table" then ctx.config else nil
	local _, themes = fetch_themes_checked()
	local state: ThemePickerState = {
		themes = themes,
		filtered = {},
		selected = 0,
		filter = "",
		preview_active = false,
		preview_slug = nil,
		deletable_slugs = {},
		confirm_delete = nil,
		confirm_choice = "cancel",
		drag_start_index = nil,
		last_hero_w = 520,
		diffuse_backdrop = resolve_bool_setting(cfg, "diffuse_backdrop", true),
		live_preview_on_navigate = resolve_bool_setting(cfg, "live_preview_on_navigate", true),
		allow_direct_fallback = {},
		fallback_timer_id = nil,
		fallback_timer_gen = 0,
		opened = false,
	}
	update_deletable_slugs(state, true)
	rebuild_filtered(state, nil, true)
	return state
end

function M.on_config_changed(state: ThemePickerState, new_config: any)
	state.diffuse_backdrop = resolve_bool_setting(new_config, "diffuse_backdrop", true)
	state.live_preview_on_navigate = resolve_bool_setting(new_config, "live_preview_on_navigate", true)
end

function M.on_open(state: ThemePickerState, args: any, _modal_ctx: any): ModalOpenOutcome
	cancel_fallback_timer(state)
	revert_preview(state)
	state.opened = true
	state.allow_direct_fallback = {}
	local list_ok, refreshed = fetch_themes_checked()
	if list_ok then
		state.themes = refreshed
	end
	state.filter = if type(args) == "table" and type(args.filter) == "string" then args.filter else ""
	state.confirm_delete = nil
	state.confirm_choice = "cancel"
	state.preview_active = false
	state.preview_slug = nil
	state.drag_start_index = nil
	update_deletable_slugs(state, true)

	rebuild_filtered(state, nil, true)
	prefetch_window(state)
	return { cancel = false }
end

function M.on_close(state: ThemePickerState, reason: string)
	state.opened = false
	cancel_fallback_timer(state)
	state.allow_direct_fallback = {}
	if reason ~= "apply" and state.preview_active then
		revert_preview(state)
	else
		state.preview_active = false
		state.preview_slug = nil
	end
	state.confirm_delete = nil
	state.confirm_choice = "cancel"
	state.drag_start_index = nil
end

function M.destroy(state: ThemePickerState)
	state.opened = false
	cancel_fallback_timer(state)
	revert_preview(state)
end

function M.render_modal(state: ThemePickerState, modal_ctx: any): ViewNode
	return Carousel.render(state, modal_ctx)
end

local function clear_filter(state: ThemePickerState)
	if state.filter == "" then
		return
	end
	local prev = current_entry(state)
	local prev_slug = if prev ~= nil then prev.slug else nil
	state.filter = ""
	rebuild_filtered(state, prev_slug, prev == nil)
	prefetch_window(state)
	local next_cur = current_entry(state)
	if next_cur ~= nil and next_cur.slug ~= prev_slug then
		sync_live_preview_on_navigate(state)
	end
end

function M.on_key(state: ThemePickerState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end

	local key = if type(ev.key) == "string" then ev.key else ""
	local text: string? = if type(ev.text) == "string" then ev.text else nil
	local shift = ev.shift == true
	local ctrl = ev.ctrl == true
	local alt = ev.alt == true
	local super_mod = (ev.super == true) or (ev.meta == true)

	-- Inline delete confirmation captures all keys while open
	if state.confirm_delete ~= nil then
		if key == "Escape" or key == "Esc" then
			state.confirm_delete = nil
			state.confirm_choice = "cancel"
			return true
		elseif
			key == "ArrowLeft"
			or key == "Left"
			or key == "h"
			or key == "ArrowRight"
			or key == "Right"
			or key == "l"
			or key == "Tab"
		then
			state.confirm_choice = if state.confirm_choice == "cancel" then "delete" else "cancel"
			return true
		elseif key == "Enter" or key == "Return" or key == "KP_Enter" or key == "Space" or key == " " then
			if state.confirm_choice == "delete" then
				confirm_delete_now(state)
			else
				state.confirm_delete = nil
				state.confirm_choice = "cancel"
			end
			return true
		end
		return true
	end

	if key == "Escape" or key == "Esc" then
		if state.filter ~= "" then
			clear_filter(state)
			return true
		end
		revert_preview(state)
		state.opened = false
		cancel_fallback_timer(state)
		pcall(shell.ui.close_modal, MODAL_ID, "escape")
		return true
	end

	if key == "ArrowLeft" or key == "Left" then
		step_selection(state, -1)
		return true
	elseif key == "ArrowRight" or key == "Right" then
		step_selection(state, 1)
		return true
	elseif key == "Tab" then
		step_selection(state, if shift then -1 else 1)
		return true
	elseif key == "Home" then
		if #state.filtered > 0 then
			select_index(state, 1)
		end
		return true
	elseif key == "End" then
		if #state.filtered > 0 then
			select_index(state, #state.filtered)
		end
		return true
	elseif key == "Enter" or key == "Return" or key == "KP_Enter" then
		apply_selected(state, shift)
		return true
	elseif key == "Backspace" then
		if state.filter ~= "" then
			local prev = current_entry(state)
			local prev_slug = if prev ~= nil then prev.slug else nil
			state.filter = pop_utf8_char(state.filter)
			rebuild_filtered(state, prev_slug, false)
			prefetch_window(state)
			local next_cur = current_entry(state)
			if next_cur ~= nil and next_cur.slug ~= prev_slug then
				sync_live_preview_on_navigate(state)
			end
		end
		return true
	elseif key == "Delete" then
		local cur = current_entry(state)
		if is_deletable_user_theme(state, cur) then
			state.confirm_delete = cur
			state.confirm_choice = "cancel"
		end
		return true
	end

	-- Navigate with Left/Right or Tab/Shift+Tab. Rune sends typed h/l as text,
	-- so only synthetic key-only events use the legacy h/l navigation shortcuts.
	if not ctrl and not alt and not super_mod and not shift and (text == nil or text == "") then
		if key == "h" then
			step_selection(state, -1)
			return true
		elseif key == "l" then
			step_selection(state, 1)
			return true
		end
	end

	-- Space toggles live color preview when filter is empty; inside an active filter it types a space
	local is_space = (key == "Space" or key == " " or text == " ")
	if is_space and not ctrl and not alt and not super_mod and state.filter == "" then
		local cur = current_entry(state)
		if cur ~= nil then
			if state.preview_active and state.preview_slug == cur.slug then
				revert_preview(state)
			else
				apply_preview(state, cur.slug)
			end
		end
		return true
	end

	if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
		local prev = current_entry(state)
		local prev_slug = if prev ~= nil then prev.slug else nil
		state.filter = state.filter .. text
		rebuild_filtered(state, prev_slug, false)
		prefetch_window(state)
		local next_cur = current_entry(state)
		if next_cur ~= nil and next_cur.slug ~= prev_slug then
			sync_live_preview_on_navigate(state)
		end
		return true
	end

	return false
end

function M.on_action(state: ThemePickerState, action_id: string, payload: any)
	if action_id == "toggle_modal" then
		pcall(shell.ui.toggle_modal, MODAL_ID, nil, nil)
		return
	elseif action_id == "confirm_delete_cancel" then
		state.confirm_delete = nil
		state.confirm_choice = "cancel"
		return
	elseif action_id == "confirm_delete_apply" then
		confirm_delete_now(state)
		return
	end

	-- Ignore carousel pointer actions while delete confirmation is open
	if state.confirm_delete ~= nil then
		return
	end

	if action_id == "prev_card" then
		step_selection(state, -1)
	elseif action_id == "next_card" then
		step_selection(state, 1)
	elseif action_id == "clear_filter" then
		clear_filter(state)
	elseif action_id == "select_card" then
		if type(payload) ~= "table" or type(payload.index) ~= "number" then
			return
		end
		local idx = math.floor(payload.index)
		if idx < 1 or idx > #state.filtered then
			return
		end
		if idx == state.selected then
			apply_selected(state, false)
		else
			select_index(state, idx)
		end
	elseif action_id == "select_dot" then
		if type(payload) == "table" and type(payload.index) == "number" then
			local idx = math.clamp(math.floor(payload.index), 1, math.max(1, #state.filtered))
			if #state.filtered > 0 then
				select_index(state, idx)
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
			if start_idx ~= nil and type(payload.dx) == "number" and #state.filtered > 0 then
				local threshold = math.max(64, math.floor(state.last_hero_w * 0.22))
				local ratio = payload.dx / threshold
				local offset = if ratio >= 0 then math.floor(ratio + 0.5) else math.ceil(ratio - 0.5)
				local target = math.clamp(start_idx - offset, 1, #state.filtered)
				select_index(state, target)
			end
		elseif phase == "up" then
			local start_idx = state.drag_start_index
			if payload.cancelled == true and start_idx ~= nil and #state.filtered > 0 then
				local reverted = math.clamp(start_idx, 1, #state.filtered)
				select_index(state, reverted)
			end
			state.drag_start_index = nil
		end
	end
end

function M.on_event(state: ThemePickerState, topic: string, payload: any)
	if topic == "theme.changed" or topic == "theme.catalog_changed" then
		local cur = current_entry(state)
		local list_ok, refreshed = fetch_themes_checked()
		if list_ok then
			state.themes = refreshed
			update_deletable_slugs(state, false)
		end
		reconcile_confirm_delete(state)
		rebuild_filtered(state, if cur then cur.slug else nil, cur == nil)
		if state.opened then
			prefetch_window(state)
		end
	elseif topic == "theme.thumbnail_ready" then
		if not state.opened then
			return
		end
		if type(payload) == "table" then
			local safe_source = Card.sanitize_local_image_path(payload.source_path)
			local safe_thumb = Card.sanitize_local_image_path(payload.thumbnail_path)
			if safe_source ~= nil and safe_thumb ~= nil then
				for _, entry in ipairs(state.themes) do
					if entry.preview_path == safe_source then
						entry.thumbnail_path = safe_thumb
					end
				end
				return
			end
		end
		local cur = current_entry(state)
		local list_ok, refreshed = fetch_themes_checked()
		if list_ok then
			state.themes = refreshed
			update_deletable_slugs(state, false)
			reconcile_confirm_delete(state)
			rebuild_filtered(state, if cur then cur.slug else nil, cur == nil)
		end
	elseif topic == THUMB_FALLBACK_TOPIC then
		if not state.opened or state.fallback_timer_id == nil then
			return
		end
		if type(payload) == "table" and type(payload.timer_id) == "string" and payload.timer_id ~= "" then
			if payload.timer_id ~= state.fallback_timer_id then
				return
			end
		end
		state.fallback_timer_id = nil
		state.fallback_timer_gen += 1
		mark_visible_direct_fallback(state)
	end
end

function M.on_ipc(state: ThemePickerState, action: string, args: any): any
	if action == "open" then
		local open_args: any = nil
		if type(args) == "table" then
			if type(args[1]) == "table" then
				open_args = args[1]
			elseif type(args[1]) == "string" and args[1] ~= "" then
				open_args = { filter = args[1] }
			end
		end
		pcall(shell.ui.open_modal, MODAL_ID, open_args, nil)
		return { ok = true, modal_id = MODAL_ID }
	elseif action == "close" then
		revert_preview(state)
		state.opened = false
		cancel_fallback_timer(state)
		pcall(shell.ui.close_modal, MODAL_ID, "ipc")
		return { ok = true, modal_id = MODAL_ID }
	elseif action == "toggle" then
		pcall(shell.ui.toggle_modal, MODAL_ID, nil, nil)
		return { ok = true, modal_id = MODAL_ID }
	elseif action == "status" or action == "state" then
		local cur = current_entry(state)
		return {
			ok = true,
			opened = state.opened,
			count = #state.themes,
			filtered = #state.filtered,
			selected = state.selected,
			selected_slug = if cur ~= nil then cur.slug else nil,
			selected_name = if cur ~= nil then cur.name else nil,
			filter = state.filter,
			preview_active = state.preview_active,
			preview_slug = state.preview_slug,
			confirm_delete_slug = if state.confirm_delete ~= nil then state.confirm_delete.slug else nil,
			confirm_choice = state.confirm_choice,
			diffuse_backdrop = state.diffuse_backdrop,
			live_preview_on_navigate = state.live_preview_on_navigate,
			has_fallback_timer = state.fallback_timer_id ~= nil,
		}
	elseif action == "ping" then
		return "ok"
	end
	return { ok = false, error = "unknown action '" .. action .. "'" }
end

local function active_bar_theme(state: ThemePickerState): ThemeEntry?
	if state.preview_active and state.preview_slug ~= nil then
		local preview_idx = find_index_by_slug(state.themes, state.preview_slug)
		if preview_idx ~= nil then
			return state.themes[preview_idx]
		end
	end
	for _, entry in ipairs(state.themes) do
		if entry.is_active == true then
			return entry
		end
	end
	return state.themes[1]
end

function M.render_bar(state: ThemePickerState, monitor_ctx: any): ViewNode
	local vertical = type(monitor_ctx) == "table" and monitor_ctx.vertical == true
	local active = active_bar_theme(state)

	local swatch_bg = "surface.base"
	local swatch_accent = "accent"
	local swatch_fg = "text.strong"
	local swatch_border = "border.base"
	local tooltip = "Theme Picker"
	if active ~= nil then
		local is_light = active.is_light == true
		swatch_bg = Card.palette_color(active.palette, "background", is_light)
		swatch_accent = Card.palette_color(active.palette, "accent", is_light)
		swatch_fg = Card.palette_color(active.palette, "foreground", is_light)
		swatch_border = if is_light then "#00000033" else "#ffffff33"
		local status = if state.preview_active then ", preview" elseif active.is_active then ", active" else ""
		tooltip = "Theme Picker — " .. active.name .. status
	end

	local palette_icon = ui.icon({
		key = "theme-picker-bar-icon",
		name = "palette",
		size = 14,
		color = if state.opened then "accent.fg" else "bar.fg",
	})

	local swatch_pill = ui.row({
		key = "theme-picker-bar-swatch",
		align = "center",
		justify = "center",
		gap = 2,
		padding = { v = 2, h = 3 },
		radius = 999,
		bg = swatch_bg,
		border_width = 1,
		border_color = swatch_border,
	}, {
		ui.box({
			key = "theme-picker-bar-swatch-accent",
			width = 6,
			height = 6,
			radius = 999,
			bg = swatch_accent,
		}),
		ui.box({
			key = "theme-picker-bar-swatch-fg",
			width = 6,
			height = 6,
			radius = 999,
			bg = swatch_fg,
		}),
	})

	local container_props: ContainerProps = {
		key = "theme-picker-bar-widget",
		align = "center",
		justify = "center",
		gap = if vertical then 3 else 5,
		padding = if vertical then { v = 4, h = 4 } else { v = 3, h = 7 },
		radius = 6,
		bg = if state.opened then "accent.bg" else nil,
		hover_bg = "hover",
		tooltip = tooltip,
		on_press = ui.action("toggle_modal"),
	}

	if vertical then
		return ui.col(container_props, { palette_icon, swatch_pill })
	end
	return ui.row(container_props, { palette_icon, swatch_pill })
end

return M
