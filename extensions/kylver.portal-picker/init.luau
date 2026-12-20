--!strict
-- SPDX-License-Identifier: MIT

-- kylver.portal-picker/init.luau
-- Interactive XDG Desktop Portal ScreenCast monitor and window source picker modal.

local MODAL_ID = "kylver.portal-picker"
local FRAME_INSET = 15 -- 14px card padding plus a pixel for the border.
local GRID_COLUMNS = 2
local GRID_GAP = 12
local SECTION_GAP = 12

export type PortalCandidateItem = {
	id: string,
	kind: "monitor" | "window",
	title: string,
	subtitle: string,
	app_id: string?,
	width: number,
	height: number,
	thumbnail_path: string?,
}

export type PortalPickerState = {
	opened: boolean,
	resolved: boolean,
	request_id: string,
	app_id: string,
	allow_monitors: boolean,
	allow_windows: boolean,
	multiple: boolean,
	allow_persist: boolean,
	cursor_mode: number,
	candidates: { PortalCandidateItem },
	active_tab: "monitor" | "window",
	focused_index: number,
	selected_ids: { string },
	persist: boolean,
}

local M = {}

--------------------------------------------------------------------------------
-- Parsing & Selection Helpers
--------------------------------------------------------------------------------

local function trim(s: string): string
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function parse_candidates(raw: { PortalCandidate }?): { PortalCandidateItem }
	local out: { PortalCandidateItem } = {}
	if type(raw) ~= "table" then
		return out
	end
	local seen: { [string]: boolean } = {}
	for _, item in ipairs(raw) do
		if type(item) == "table" and type(item.id) == "string" and item.id ~= "" and not seen[item.id] then
			seen[item.id] = true
			local raw_kind = if type(item.kind) == "string" then string.lower(item.kind) else "monitor"
			local kind: "monitor" | "window" = if raw_kind == "window" then "window" else "monitor"
			local thumb = if type(item.thumbnail_path) == "string" and trim(item.thumbnail_path) ~= ""
				then trim(item.thumbnail_path)
				else nil
			local app_id = if type(item.app_id) == "string" and trim(item.app_id) ~= ""
				then trim(item.app_id)
				else nil
			table.insert(out, {
				id = item.id,
				kind = kind,
				title = if type(item.title) == "string" and trim(item.title) ~= "" then trim(item.title) else item.id,
				subtitle = if type(item.subtitle) == "string" then trim(item.subtitle) else "",
				app_id = app_id,
				width = if type(item.width) == "number" and item.width > 0 then math.floor(item.width) else 0,
				height = if type(item.height) == "number" and item.height > 0 then math.floor(item.height) else 0,
				thumbnail_path = thumb,
			})
		end
	end
	return out
end

local function permitted(state: PortalPickerState, cand: PortalCandidateItem): boolean
	return if cand.kind == "monitor" then state.allow_monitors else state.allow_windows
end

local function visible_candidates(state: PortalPickerState): { PortalCandidateItem }
	local out: { PortalCandidateItem } = {}
	for _, cand in ipairs(state.candidates) do
		if cand.kind == state.active_tab and permitted(state, cand) then
			table.insert(out, cand)
		end
	end
	return out
end

-- A refresh can remove a source, revoke a kind or force a tab change.
local function reconcile_selection(state: PortalPickerState)
	local allowed: { [string]: boolean } = {}
	for _, cand in ipairs(state.candidates) do
		allowed[cand.id] = permitted(state, cand) and (state.multiple or cand.kind == state.active_tab)
	end
	local kept: { string } = {}
	for _, id in ipairs(state.selected_ids) do
		if allowed[id] then
			table.insert(kept, id)
		end
	end
	state.selected_ids = kept
end

local function clamp_focus(state: PortalPickerState, count: number)
	state.focused_index = if count == 0 then 0 else math.clamp(state.focused_index, 1, count)
end

local function is_selected(state: PortalPickerState, id: string): boolean
	for _, sid in ipairs(state.selected_ids) do
		if sid == id then
			return true
		end
	end
	return false
end

local function toggle_selection(state: PortalPickerState, id: string)
	if id == "" then
		return
	end
	if state.multiple then
		for i, sid in ipairs(state.selected_ids) do
			if sid == id then
				table.remove(state.selected_ids, i)
				return
			end
		end
		table.insert(state.selected_ids, id)
	else
		if #state.selected_ids == 1 and state.selected_ids[1] == id then
			state.selected_ids = {}
		else
			state.selected_ids = { id }
		end
	end
end

local function select_single(state: PortalPickerState, id: string)
	if id == "" then
		return
	end
	if state.multiple then
		toggle_selection(state, id)
	else
		state.selected_ids = { id }
	end
end

local function count_by_kind(candidates: { PortalCandidateItem }, kind: "monitor" | "window"): number
	local count = 0
	for _, cand in ipairs(candidates) do
		if cand.kind == kind then
			count += 1
		end
	end
	return count
end

local function fetch_active_request(): any
	local ok, res = pcall(shell.portal.active)
	if ok and type(res) == "table" and type(res.request_id) == "string" and res.request_id ~= "" then
		return res
	end
	return nil
end

local function apply_request(state: PortalPickerState, req: any)
	local req_id = if type(req.request_id) == "string" then trim(req.request_id) else ""
	local is_new = req_id ~= state.request_id

	state.request_id = req_id
	state.resolved = false
	state.app_id = if type(req.app_id) == "string" then trim(req.app_id) else ""
	state.allow_monitors = if type(req.allow_monitors) == "boolean" then req.allow_monitors else true
	state.allow_windows = if type(req.allow_windows) == "boolean" then req.allow_windows else true
	if not state.allow_monitors and not state.allow_windows then
		state.allow_monitors = true
	end
	local multiple = req.multiple == true
	if state.multiple ~= multiple then
		state.selected_ids = {}
	end
	state.multiple = multiple
	state.allow_persist = req.allow_persist == true
	state.cursor_mode = if type(req.cursor_mode) == "number" then req.cursor_mode else 1
	state.candidates = parse_candidates(req.candidates)

	if is_new then
		state.selected_ids = {}
		state.persist = false
		if state.allow_monitors and not state.allow_windows then
			state.active_tab = "monitor"
		elseif state.allow_windows and not state.allow_monitors then
			state.active_tab = "window"
		elseif count_by_kind(state.candidates, "monitor") > 0 then
			state.active_tab = "monitor"
		elseif count_by_kind(state.candidates, "window") > 0 then
			state.active_tab = "window"
		else
			state.active_tab = "monitor"
		end
		state.focused_index = 1
	else
		if state.active_tab == "monitor" and not state.allow_monitors then
			state.active_tab = "window"
		elseif state.active_tab == "window" and not state.allow_windows then
			state.active_tab = "monitor"
		end
		reconcile_selection(state)
	end

	clamp_focus(state, #visible_candidates(state))
end

local function extract_active_from_payload(payload: any): (boolean, any)
	if type(payload) ~= "table" then
		return false, nil
	end
	if type(payload.request_id) == "string" and payload.request_id ~= "" then
		return true, payload
	end
	if payload.active ~= nil then
		if type(payload.active) == "table" and type(payload.active.request_id) == "string" then
			return true, payload.active
		end
		return true, nil
	end
	if type(payload.queue_len) == "number" then
		return true, nil
	end
	return false, nil
end

local function switch_tab(state: PortalPickerState, target: "monitor" | "window")
	if target == "monitor" and not state.allow_monitors then
		return
	end
	if target == "window" and not state.allow_windows then
		return
	end
	if state.active_tab ~= target then
		if not state.multiple then
			state.selected_ids = {}
		end
		state.active_tab = target
		state.focused_index = 1
		clamp_focus(state, #visible_candidates(state))
	end
end

local function toggle_tab(state: PortalPickerState)
	if not (state.allow_monitors and state.allow_windows) then
		return
	end
	if state.active_tab == "monitor" then
		switch_tab(state, "window")
	else
		switch_tab(state, "monitor")
	end
end

local function cancel_and_close(state: PortalPickerState, reason: string)
	local req_id = state.request_id
	local should_cancel = req_id ~= "" and not state.resolved
	state.resolved = true
	state.selected_ids = {}
	state.persist = false
	if should_cancel then
		pcall(shell.portal.cancel, req_id)
		local next_req = fetch_active_request()
		if next_req ~= nil and next_req.request_id ~= req_id then
			apply_request(state, next_req)
			state.opened = true
			return
		end
	end
	state.request_id = ""
	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, reason)
end

local function confirm_and_close(state: PortalPickerState)
	if state.request_id == "" or #state.selected_ids == 0 then
		return
	end
	local req_id = state.request_id
	local chosen: { string } = {}
	for i, sid in ipairs(state.selected_ids) do
		chosen[i] = sid
	end
	local persist = state.allow_persist and state.persist
	state.resolved = true
	pcall(shell.portal.confirm, req_id, chosen, persist)

	local next_req = fetch_active_request()
	if next_req ~= nil and next_req.request_id ~= req_id then
		apply_request(state, next_req)
		state.opened = true
		return
	end

	state.request_id = ""
	state.selected_ids = {}
	state.persist = false
	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, "apply")
end

--------------------------------------------------------------------------------
-- Lifecycle Hooks
--------------------------------------------------------------------------------

function M.init(_ctx: any): PortalPickerState
	pcall(shell.portal.on_change, nil)
	return {
		opened = false,
		resolved = false,
		request_id = "",
		app_id = "",
		allow_monitors = true,
		allow_windows = true,
		multiple = false,
		allow_persist = false,
		cursor_mode = 1,
		candidates = {},
		active_tab = "monitor",
		focused_index = 0,
		selected_ids = {},
		persist = false,
	}
end

function M.on_open(state: PortalPickerState, args: any, _modal_ctx: any): any
	state.opened = true
	state.resolved = false
	state.selected_ids = {}
	state.persist = false

	local active = fetch_active_request()
	if active ~= nil then
		apply_request(state, active)
		return { cancel = false }
	end

	if type(args) == "table" and type(args.request_id) == "string" and trim(args.request_id) ~= "" then
		apply_request(state, args)
		return { cancel = false }
	end

	state.request_id = ""
	state.app_id = ""
	state.candidates = {}
	state.focused_index = 0
	return { cancel = false }
end

function M.on_close(state: PortalPickerState, reason: string)
	local req_id = state.request_id
	local should_cancel = req_id ~= ""
		and not state.resolved
		and reason ~= "apply"
		and reason ~= "portal-cancelled"

	state.opened = false
	state.resolved = true
	state.request_id = ""
	state.selected_ids = {}
	state.persist = false

	if should_cancel then
		pcall(shell.portal.cancel, req_id)
	end
end

function M.destroy(state: PortalPickerState)
	local req_id = state.request_id
	local should_cancel = req_id ~= "" and not state.resolved
	state.opened = false
	state.resolved = true
	state.request_id = ""
	state.selected_ids = {}
	state.persist = false
	if should_cancel then
		pcall(shell.portal.cancel, req_id)
	end
end

function M.on_event(state: PortalPickerState, topic: string, payload: any): boolean
	if topic ~= "portal.changed" then
		return false
	end

	if not state.opened then
		return false
	end

	local has_payload, active = extract_active_from_payload(payload)
	if not has_payload then
		active = fetch_active_request()
	end

	if active ~= nil then
		apply_request(state, active)
		return true
	end

	if state.request_id ~= "" then
		state.resolved = true
		state.request_id = ""
		state.selected_ids = {}
		state.persist = false
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "portal-cancelled")
		return true
	end

	return false
end

local ARROW_DELTA: { [string]: number? } = {
	ArrowLeft = -1,
	Left = -1,
	ArrowRight = 1,
	Right = 1,
	ArrowUp = -GRID_COLUMNS,
	Up = -GRID_COLUMNS,
	ArrowDown = GRID_COLUMNS,
	Down = GRID_COLUMNS,
}

function M.on_key(state: PortalPickerState, ev: any): (boolean, string?)
	if type(ev) ~= "table" then
		return false, nil
	end
	local key = if type(ev.key) == "string" then ev.key else ""
	local space = key == "Space" or key == " " or ev.text == " "
	local delta = ARROW_DELTA[key]

	if key == "Escape" or key == "Esc" then
		cancel_and_close(state, "escape")
		return true, nil
	elseif key == "Enter" or key == "Return" or key == "KP_Enter" then
		confirm_and_close(state)
		return true, nil
	elseif key == "Tab" or key == "ISO_Left_Tab" then
		toggle_tab(state)
	elseif not delta and not space then
		return false, nil
	end

	local vis = visible_candidates(state)
	if delta then
		state.focused_index += delta
		clamp_focus(state, #vis)
	end
	local focused = vis[state.focused_index]
	if focused == nil then
		return true, nil
	end
	if space then
		toggle_selection(state, focused.id)
	end
	return true, "portal-card:" .. focused.id
end

function M.on_action(state: PortalPickerState, action_id: string, payload: any)
	if action_id == "cancel" then
		cancel_and_close(state, "escape")
	elseif action_id == "confirm" then
		confirm_and_close(state)
	elseif action_id == "switch_tab" then
		local val: string? = nil
		if type(payload) == "string" then
			val = payload
		elseif type(payload) == "table" then
			if type(payload.value) == "string" then
				val = payload.value
			elseif type(payload.tab) == "string" then
				val = payload.tab
			end
		end
		if val == "monitor" then
			switch_tab(state, "monitor")
		elseif val == "window" then
			switch_tab(state, "window")
		end
	elseif action_id == "select_candidate" or action_id == "confirm_candidate" then
		-- Consecutive requests can offer identical source IDs.
		if type(payload) ~= "table" or payload.request_id ~= state.request_id or state.request_id == "" then
			return
		end
		if action_id == "confirm_candidate" and state.multiple then
			return
		end
		-- Ignore queued pointer events for cards no longer on this tab.
		for index, cand in ipairs(visible_candidates(state)) do
			if cand.id == payload.id then
				state.focused_index = index
				select_single(state, cand.id)
				if action_id == "confirm_candidate" then
					confirm_and_close(state)
				end
				return
			end
		end
	elseif action_id == "toggle_persist" then
		if state.allow_persist then
			if type(payload) == "table" and type(payload.checked) == "boolean" then
				state.persist = payload.checked
			elseif type(payload) == "table" and type(payload.value) == "boolean" then
				state.persist = payload.value
			elseif type(payload) == "boolean" then
				state.persist = payload
			else
				state.persist = not state.persist
			end
		end
	end
end

--------------------------------------------------------------------------------
-- Declarative Modal Renderer
--------------------------------------------------------------------------------

local function format_candidate_labels(cand: PortalCandidateItem): (string, string)
	if cand.kind == "monitor" then
		local dims = if cand.width > 0 and cand.height > 0
			then (tostring(cand.width) .. "×" .. tostring(cand.height))
			else cand.subtitle
		local primary = if dims ~= "" then (cand.title .. " · " .. dims) else cand.title
		local secondary = if cand.subtitle ~= "" and cand.subtitle ~= dims then cand.subtitle else "Display output"
		return primary, secondary
	else
		local secondary = if cand.app_id ~= nil and cand.app_id ~= ""
			then cand.app_id
			elseif cand.subtitle ~= "" then cand.subtitle
			else "Application window"
		return cand.title, secondary
	end
end

-- Keep a single choice visible even when navigating or scrolling away from it.
local function selection_subtitle(state: PortalPickerState): string
	if #state.selected_ids == 1 then
		for _, cand in ipairs(state.candidates) do
			if cand.id == state.selected_ids[1] then
				local prefix = if cand.kind == "monitor" then "Selected monitor: " else "Selected window: "
				return prefix .. cand.title
			end
		end
	end
	return if state.multiple then "Choose one or more sources to share" else "Choose a screen or window to share"
end

function M.render_modal(state: PortalPickerState, modal_ctx: any): any
	local ctx: any = if type(modal_ctx) == "table" then modal_ctx else {}
	local corner_radius: number = if type(ctx.corner_radius) == "number" then ctx.corner_radius else 12
	local radius = math.min(math.max(0, corner_radius), 12)
	local card_radius = math.min(radius, 8)
	local thumb_radius = math.max(0, card_radius - 2)

	-- Match the manifest constraints in logical pixels, including the host card insets.
	local width = math.floor(math.min(560, math.max(320, ctx.monitor_width or 1920) * 0.90)) - 2 * FRAME_INSET
	local height = math.floor(math.max(240, ctx.monitor_height or 1080) * 0.82) - 2 * FRAME_INSET
	local scale = math.max(1, ctx.font_scale or 1)
	local tabs = state.allow_monitors and state.allow_windows
	local header_height = math.max(40, math.ceil(33 * scale) + 2)
	-- Header, divider and footer plus optional tab and persistence rows.
	local fixed = header_height + 1 + 32 + 3 * SECTION_GAP
		+ (if tabs then 30 + SECTION_GAP else 0)
		+ (if state.allow_persist then 30 + SECTION_GAP else 0)
	local grid_height = math.clamp(height - fixed, 48, 420)
	local card_width = math.floor((width - GRID_GAP) / GRID_COLUMNS)
	local thumb_width = card_width - 18
	local thumb_height = math.min(math.ceil(thumb_width * 9 / 16), math.max(16, grid_height - 26 - math.ceil(28 * scale)))

	local header_title = if state.app_id ~= ""
		then (state.app_id .. " wants to share your screen")
		else "Select a screen or window to share"

	local header = ui.row({
		key = "portal-header",
		width = width,
		align = "center",
		gap = 12,
	}, {
		ui.box({
			key = "portal-header-icon-badge",
			width = 40,
			height = 40,
			radius = card_radius,
			bg = "accent.bg",
			border_color = "accent",
			border_width = 1,
			align = "center",
			justify = "center",
		}, {
			ui.icon({
				key = "portal-header-icon",
				glyph = if state.active_tab == "window" then "󰖯" else "󰍹",
				size = 18,
				color = "accent.fg",
			}),
		}),
		ui.col({
			key = "portal-header-text",
			flex = 1,
			min_width = 0,
			gap = 2,
		}, {
			ui.text(header_title, {
				key = "portal-title",
				color = "text.strong",
				font_size = 15,
				font_weight = "semibold",
				ellipsize = true,
			}),
			ui.text(selection_subtitle(state), {
				key = "portal-subtitle",
				color = "text.muted",
				font_size = 11,
				ellipsize = true,
			}),
		}),
	})

	local body_children: { any } = { header }

	-- Segmented tab switcher (only shown when both Monitors and Windows are permitted)
	if tabs then
		local mon_count = count_by_kind(state.candidates, "monitor")
		local win_count = count_by_kind(state.candidates, "window")
		table.insert(
			body_children,
			ui.segmented({
				key = "portal-source-tabs",
				width = width,
				bg = "surface.opaque",
				selected = state.active_tab,
				options = {
					{ value = "monitor", label = "Monitors (" .. tostring(mon_count) .. ")" },
					{ value = "window", label = "Windows (" .. tostring(win_count) .. ")" },
				},
				on_change = ui.action("switch_tab"),
			})
		)
	end

	-- Candidate 2-column scrollable grid
	local vis = visible_candidates(state)
	if #vis == 0 then
		local empty_msg = if state.active_tab == "window"
			then "No shareable windows available"
			else "No monitors available"
		table.insert(
			body_children,
			ui.box({
				key = "portal-empty-state",
				width = width,
				height = math.min(180, grid_height),
				bg = "surface.raised",
				border_color = "border",
				border_width = 1,
				radius = card_radius,
				align = "center",
				justify = "center",
			}, {
				ui.text(empty_msg, {
					key = "portal-empty-label",
					color = "text.base",
					font_size = 13,
				}),
			})
		)
	else
		local cards: { any } = {}
		for idx, cand in ipairs(vis) do
			local selected = is_selected(state, cand.id)
			local focused = idx == state.focused_index
			local primary_lbl, secondary_lbl = format_candidate_labels(cand)

			local preview_node: any
			if cand.thumbnail_path ~= nil and cand.thumbnail_path ~= "" then
				preview_node = ui.image({
					key = "portal-thumb-img:" .. cand.id,
					source = cand.thumbnail_path,
					width = thumb_width,
					height = thumb_height,
					fit = "cover",
					radius = thumb_radius,
					placeholder_bg = "surface.raised",
				})
			else
				preview_node = ui.box({
					key = "portal-thumb-fallback:" .. cand.id,
					width = thumb_width,
					height = thumb_height,
					bg = "surface.raised",
					radius = thumb_radius,
					align = "center",
					justify = "center",
				}, {
					ui.icon({
						key = "portal-thumb-icon:" .. cand.id,
						glyph = if cand.kind == "window" then "󰖯" else "󰍹",
						size = 32,
						color = if selected then "accent" else "text.muted",
					}),
				})
			end

			local meta_row_children: { any } = {
				ui.col({
					key = "portal-card-meta:" .. cand.id,
					flex = 1,
					min_width = 0,
					gap = 2,
				}, {
					ui.text(primary_lbl, {
						key = "portal-card-title:" .. cand.id,
						color = "text.strong",
						font_size = 12,
						font_weight = "semibold",
						ellipsize = true,
					}),
					ui.text(secondary_lbl, {
						key = "portal-card-subtitle:" .. cand.id,
						color = "text.base",
						font_size = 10,
						ellipsize = true,
					}),
				}),
			}

			if state.multiple or selected then
				table.insert(
					meta_row_children,
					ui.box({
						key = "portal-card-check:" .. cand.id,
						width = 20,
						height = 20,
						radius = 6,
						bg = "surface.opaque",
						border_color = if selected then "accent" else "border",
						border_width = 1,
						align = "center",
						justify = "center",
					}, {
						ui.text(if selected then "✓" else "", {
							key = "portal-card-check-glyph:" .. cand.id,
							color = "text.strong",
							font_size = 11,
							font_weight = "bold",
						}),
					})
				)
			end

			local source = { id = cand.id, request_id = state.request_id }
			local card = ui.col({
				key = "portal-card:" .. cand.id,
				width = card_width,
				padding = 8,
				gap = 8,
				radius = card_radius,
				bg = if selected then "accent.bg" elseif focused then "surface.raised" else "surface.opaque",
				border_color = if selected or focused then "accent" else "border",
				border_width = if focused then 2 else 1,
				hover_border = "accent",
				on_press = ui.action("select_candidate", source),
				on_double_press = ui.action("confirm_candidate", source),
			}, {
				preview_node,
				ui.row({
					key = "portal-card-footer:" .. cand.id,
					width = thumb_width,
					align = "center",
					gap = 8,
				}, meta_row_children),
			})
			table.insert(cards, card)
		end

		table.insert(
			body_children,
			ui.scroll({
				key = "portal-candidate-scroll",
				width = width,
				max_height = grid_height,
				axis = "vertical",
			}, {
				ui.grid({
					key = "portal-candidate-grid",
					width = width,
					columns = GRID_COLUMNS,
					row_gap = GRID_GAP,
					col_gap = GRID_GAP,
				}, cards),
			})
		)
	end

	-- Optional persistence toggle
	if state.allow_persist then
		table.insert(
			body_children,
			ui.toggle({
				key = "portal-persist-toggle",
				width = width,
				label = "Remember this selection",
				checked = state.persist,
				on_change = ui.action("toggle_persist"),
			})
		)
	end

	table.insert(body_children, ui.separator({ key = "portal-footer-sep", width = width }))

	local can_share = #state.selected_ids >= 1
	local share_label = if state.multiple and #state.selected_ids > 1
		then ("Share (" .. tostring(#state.selected_ids) .. ")")
		else "Share"
	local hint_text = if width < 440 * scale then "Space select · Enter share"
		elseif tabs then "Arrows navigate · Space select · Tab switch · Enter share · Esc cancel"
		else "Arrows navigate · Space select · Enter share · Esc cancel"

	local footer = ui.row({
		key = "portal-footer",
		width = width,
		align = "center",
		justify = "space-between",
		gap = 12,
	}, {
		ui.text(hint_text, {
			key = "portal-footer-hint",
			color = "text.muted",
			font_size = 10,
			flex = 1,
			min_width = 0,
			ellipsize = true,
		}),
		ui.row({
			key = "portal-footer-actions",
			align = "center",
			gap = 8,
		}, {
			ui.button({
				key = "portal-cancel-btn",
				label = "Cancel",
				variant = "ghost",
				padding = { v = 6, h = 12 },
				font_size = 12,
				on_press = ui.action("cancel"),
			}),
			ui.button({
				key = "portal-share-btn",
				label = share_label,
				-- Keep the neutral button's high-contrast ink; indicate readiness with the fill and border.
				variant = "default",
				disabled = not can_share,
				bg = if can_share then "accent.bg" else "surface.opaque",
				border_color = if can_share then "accent" else "border.subtle",
				hover_bg = "surface.raised",
				opacity = if can_share then 1 else 0.85,
				padding = { v = 6, h = 14 },
				font_size = 12,
				on_press = ui.action("confirm"),
			}),
		}),
	})
	table.insert(body_children, footer)

	return ui.col({
		key = "kylver-portal-picker-modal",
		width = width,
		gap = SECTION_GAP,
	}, body_children)
end

return M
