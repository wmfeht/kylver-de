--!strict
-- SPDX-License-Identifier: MIT

-- kylver.polkit/init.luau
-- Native PolicyKit1 authentication modal and LUKS encrypted drive unlock dialog.
--
-- Security invariants:
--   * Never render plaintext passwords — always display UTF-8 bullet dots (`•`).
--   * Never log or return `state.password` via IPC or diagnostics.
--   * Immediately wipe `state.password = ""` before submit and on error, cancel, close, and destroy.

local MODAL_ID = "kylver.polkit"
local BULLET = "•"

export type PolkitIdentityItem = {
	kind: string,
	uid: number?,
	username: string,
}

export type DetailEntry = {
	label: string,
	value: string,
}

export type PolkitState = {
	mode: "polkit" | "drive_unlock",
	opened: boolean,
	pending: boolean,
	cookie: string,
	action_id: string,
	message: string,
	icon_name: string,
	prompt_text: string,
	details: { [string]: string },
	details_expanded: boolean,
	identities: { PolkitIdentityItem },
	selected_identity: string,
	drive_device: string,
	drive_label: string,
	password: string,
	authenticating: boolean,
	error_text: string,
	error_seq: number,
}

local M = {}

--------------------------------------------------------------------------------
-- UTF-8 & Security Helpers
--------------------------------------------------------------------------------

local function trim(s: string): string
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function utf8_char_len(s: string): number
	local count = 0
	local n = #s
	for i = 1, n do
		local b = string.byte(s, i)
		if b ~= nil and (b < 0x80 or b >= 0xC0) then
			count += 1
		end
	end
	return count
end

local function pop_utf8_char(s: string): string
	local len = #s
	if len == 0 then
		return ""
	end
	local i = len
	while i > 1 do
		local b = string.byte(s, i)
		if b ~= nil and b >= 0x80 and b <= 0xBF then
			i -= 1
		else
			break
		end
	end
	return string.sub(s, 1, i - 1)
end

local function is_printable_text(text: string): boolean
	local n = #text
	if n == 0 then
		return false
	end
	for i = 1, n do
		local b = string.byte(text, i)
		if b == nil or b < 0x20 or b == 0x7F then
			return false
		end
	end
	return true
end

local function mask_password(password: string): string
	local n = utf8_char_len(password)
	if n <= 0 then
		return ""
	end
	return string.rep(BULLET, n)
end

local function wipe_password(state: PolkitState)
	state.password = ""
end

local function set_error(state: PolkitState, msg: string)
	state.error_text = msg
	state.error_seq += 1
end

--------------------------------------------------------------------------------
-- Prompt Parsing & State Sync
--------------------------------------------------------------------------------

local function parse_identities(raw: { string | JsonObject }?): { PolkitIdentityItem }
	local out: { PolkitIdentityItem } = {}
	if type(raw) ~= "table" then
		return out
	end
	local seen: { [string]: boolean } = {}
	for _, item in ipairs(raw) do
		if type(item) == "string" and item ~= "" then
			if not seen[item] then
				seen[item] = true
				table.insert(out, {
					kind = "unix-user",
					uid = nil,
					username = item,
				})
			end
		elseif type(item) == "table" then
			local uname = item.username or item.name
			if type(uname) == "string" and uname ~= "" and not seen[uname] then
				seen[uname] = true
				table.insert(out, {
					kind = if type(item.kind) == "string" and item.kind ~= "" then item.kind else "unix-user",
					uid = if type(item.uid) == "number" then item.uid else nil,
					username = uname,
				})
			end
		end
	end
	return out
end

local function drive_action_id(raw: any, device: string): string
	local id = if type(raw) == "string" then trim(raw) else ""
	return if id == device or string.sub(id, 1, 1) == "/" then "" else id
end

local function parse_details(raw: any, device: string): { [string]: string }
	local out: { [string]: string } = {}
	if type(raw) ~= "table" then
		return out
	end
	for k, v in pairs(raw) do
		if type(k) == "string" and k ~= "" and type(v) == "string" then
			local val = trim(v)
			if val ~= "" and val ~= device then
				out[k] = val
			end
		end
	end
	return out
end

local function has_identity(identities: { PolkitIdentityItem }, username: string): boolean
	if username == "" then
		return false
	end
	for _, id in ipairs(identities) do
		if id.username == username then
			return true
		end
	end
	return false
end

local function parse_prompt_status(raw: any): (boolean, string)
	if type(raw) == "string" then
		local lower = string.lower(raw)
		if lower == "authenticating" then
			return true, ""
		elseif lower == "error" then
			return false, "Authentication failed. Please try again."
		end
		return false, ""
	elseif type(raw) == "table" then
		local st = raw.state
		if type(st) == "string" then
			local lower = string.lower(st)
			if lower == "authenticating" then
				return true, ""
			elseif lower == "error" then
				local msg = raw.message or raw.error
				if type(msg) == "string" and trim(msg) ~= "" then
					return false, trim(msg)
				end
				return false, "Authentication failed. Please try again."
			end
		end
	end
	return false, ""
end

local function fetch_active_prompt(): any
	local ok, res = pcall(shell.polkit.active)
	if ok and type(res) == "table" and type(res.cookie) == "string" and res.cookie ~= "" then
		return res
	end
	return nil
end

local function matching_drive_prompt(device: string, cookie: string): any
	local active = fetch_active_prompt()
	if active == nil or (cookie ~= "" and active.cookie ~= cookie) then
		return nil
	end
	local kind = active.kind
	if type(kind) ~= "table" or kind.device ~= device then
		return nil
	end
	return if kind.kind == "drive-unlock" or kind.kind == "drive_unlock" then active else nil
end

local function build_detail_entries(state: PolkitState): { DetailEntry }
	local entries: { DetailEntry } = {}
	if state.action_id ~= "" then
		table.insert(entries, { label = "Action", value = state.action_id })
	end
	if state.drive_device ~= "" then
		table.insert(entries, { label = "Device", value = state.drive_device })
	end
	local program = state.details["program"]
	if type(program) == "string" and program ~= "" then
		table.insert(entries, { label = "Program", value = program })
	end
	local command_line = state.details["command_line"]
	if type(command_line) == "string" and command_line ~= "" then
		table.insert(entries, { label = "Command", value = command_line })
	end

	local extra_keys: { string } = {}
	for k, _ in pairs(state.details) do
		if k ~= "program" and k ~= "command_line" then
			table.insert(extra_keys, k)
		end
	end
	table.sort(extra_keys)
	for _, k in ipairs(extra_keys) do
		local v = state.details[k]
		if type(v) == "string" and v ~= "" then
			table.insert(entries, { label = k, value = v })
		end
	end

	return entries
end

local function apply_active_prompt(state: PolkitState, prompt: any)
	local cookie = if type(prompt.cookie) == "string" then prompt.cookie else ""
	local is_new_cookie = cookie ~= state.cookie

	local kind_tbl = if type(prompt.kind) == "table" then prompt.kind else nil
	local kind_tag = if kind_tbl ~= nil and type(kind_tbl.kind) == "string"
		then kind_tbl.kind
		elseif type(prompt.kind) == "string" then prompt.kind
		else "polkit"

	if kind_tag == "drive-unlock" or kind_tag == "drive_unlock" then
		local dev = if kind_tbl ~= nil and type(kind_tbl.device) == "string" then kind_tbl.device else ""
		local lbl = if kind_tbl ~= nil and type(kind_tbl.label) == "string" and trim(kind_tbl.label) ~= ""
			then trim(kind_tbl.label)
			else (if dev ~= "" then dev else "Encrypted Drive")
		state.mode = "drive_unlock"
		state.drive_device = dev
		state.drive_label = lbl
		state.message = if type(prompt.message) == "string" and trim(prompt.message) ~= ""
			then trim(prompt.message)
			else ("Unlock " .. lbl)
		state.action_id = drive_action_id(prompt.action_id, dev)
		state.identities = {}
		state.selected_identity = ""
		state.prompt_text = if type(prompt.prompt_text) == "string" and trim(prompt.prompt_text) ~= ""
			then trim(prompt.prompt_text)
			else "Enter passphrase..."
	else
		state.mode = "polkit"
		state.drive_device = ""
		state.drive_label = ""
		state.action_id = if type(prompt.action_id) == "string" then trim(prompt.action_id) else ""
		state.message = if type(prompt.message) == "string" and trim(prompt.message) ~= ""
			then trim(prompt.message)
			else "Authentication is required"
		state.icon_name = if type(prompt.icon_name) == "string" then prompt.icon_name else ""
		state.prompt_text = if type(prompt.prompt_text) == "string" and trim(prompt.prompt_text) ~= ""
			then trim(prompt.prompt_text)
			else "Enter password..."

		local ids = parse_identities(prompt.identities)
		state.identities = ids
		local incoming_sel = if type(prompt.selected_identity) == "string" then prompt.selected_identity else ""
		if is_new_cookie then
			if incoming_sel ~= "" then
				state.selected_identity = incoming_sel
			elseif #ids > 0 then
				state.selected_identity = ids[1].username
			else
				state.selected_identity = ""
			end
		else
			if not has_identity(ids, state.selected_identity) then
				if incoming_sel ~= "" then
					state.selected_identity = incoming_sel
				elseif #ids > 0 then
					state.selected_identity = ids[1].username
				else
					state.selected_identity = ""
				end
			elseif incoming_sel ~= "" and has_identity(ids, incoming_sel) then
				state.selected_identity = incoming_sel
			end
		end
	end

	state.details = parse_details(prompt.details, state.drive_device)
	state.cookie = cookie
	state.pending = cookie ~= ""

	local is_auth, status_err = parse_prompt_status(prompt.status)
	if is_new_cookie then
		wipe_password(state)
		state.details_expanded = false
		state.authenticating = is_auth
		state.error_seq = 0
		if status_err ~= "" then
			set_error(state, status_err)
		else
			state.error_text = ""
		end
	else
		state.authenticating = is_auth
		if status_err ~= "" then
			wipe_password(state)
			if status_err ~= state.error_text then
				set_error(state, status_err)
			end
		elseif is_auth then
			state.error_text = ""
		end
	end
end

local function extract_active_from_payload(payload: any): (boolean, any)
	if type(payload) ~= "table" then
		return false, nil
	end
	if type(payload.cookie) == "string" and payload.cookie ~= "" then
		return true, payload
	end
	if payload.active ~= nil then
		if type(payload.active) == "table" and type(payload.active.cookie) == "string" then
			return true, payload.active
		end
		return true, nil
	end
	if payload.registered ~= nil or type(payload.queue) == "table" then
		-- PolkitSnapshot with `active = nil`
		return true, nil
	end
	return false, nil
end

local function cycle_identity(state: PolkitState, delta: number)
	if state.mode ~= "polkit" or #state.identities <= 1 then
		return
	end
	local cur_idx = 1
	for i, id in ipairs(state.identities) do
		if id.username == state.selected_identity then
			cur_idx = i
			break
		end
	end
	local count = #state.identities
	local next_idx = ((cur_idx - 1 + delta) % count) + 1
	local next_user = state.identities[next_idx].username
	state.selected_identity = next_user
	if state.cookie ~= "" then
		pcall(shell.polkit.select_identity, state.cookie, next_user)
	end
end

local function cancel_and_close(state: PolkitState, reason: string)
	wipe_password(state)
	local cookie = state.cookie
	local was_pending = state.pending
	state.pending = false
	state.cookie = ""
	state.authenticating = false
	state.error_text = ""
	state.details_expanded = false
	if was_pending and cookie ~= "" then
		pcall(shell.polkit.cancel, cookie)
		local next_prompt = fetch_active_prompt()
		if next_prompt ~= nil and next_prompt.cookie ~= cookie then
			apply_active_prompt(state, next_prompt)
			state.opened = true
			return
		end
	end
	state.opened = false
	pcall(shell.ui.close_modal, MODAL_ID, reason)
end

local function is_submit_success(res: any): boolean
	if res == true then
		return true
	end
	if type(res) == "table" then
		if res.ok == true or res.success == true or res.outcome == "succeeded" then
			return true
		end
	end
	return false
end

local function is_submit_cancelled(res: any): boolean
	if type(res) == "table" and res.outcome == "cancelled" then
		return true
	end
	return false
end

local function is_submit_pending(res: any): boolean
	if type(res) == "table" then
		if res.pending == true or res.outcome == "pending" or res.status == "authenticating" then
			return true
		end
	end
	return false
end

local function extract_submit_error(ok: boolean, res: any, fallback: string): string
	if not ok then
		local err_str = trim(tostring(res))
		if err_str ~= "" then
			return err_str
		end
		return fallback
	end
	if type(res) == "table" then
		local candidate = res.error or res.message
		if type(candidate) == "string" and trim(candidate) ~= "" then
			return trim(candidate)
		end
	elseif type(res) == "string" and trim(res) ~= "" then
		return trim(res)
	end
	return fallback
end

local function submit_active(state: PolkitState)
	if state.authenticating then
		return
	end

	-- Extract secret and immediately wipe `state.password` before any host call
	local secret = state.password
	wipe_password(state)

	if secret == "" then
		set_error(
			state,
			if state.mode == "drive_unlock" then "Passphrase is required" else "Password is required"
		)
		return
	end

	state.authenticating = true
	state.error_text = ""

	if state.mode == "drive_unlock" then
		if state.cookie == "" then
			if state.drive_device == "" then
				secret = ""
				state.authenticating = false
				set_error(state, "Block device path is required")
				return
			end
			local label = if state.drive_label ~= "" then state.drive_label else state.drive_device
			local ok_u, cookie_res = pcall(shell.polkit.unlock_drive, state.drive_device, label)
			if not ok_u or type(cookie_res) ~= "string" or trim(cookie_res) == "" then
				secret = ""
				state.authenticating = false
				wipe_password(state)
				set_error(state, extract_submit_error(ok_u, cookie_res, "Failed to initiate drive unlock."))
				return
			end
			state.cookie = trim(cookie_res)
			state.pending = true
		end

		local submitted_cookie = state.cookie
		local ok, res = pcall(shell.polkit.submit, submitted_cookie, "", secret)
		secret = ""

		if ok and is_submit_success(res) then
			state.authenticating = false
			wipe_password(state)
			local next_prompt = fetch_active_prompt()
			if next_prompt ~= nil and next_prompt.cookie ~= submitted_cookie then
				apply_active_prompt(state, next_prompt)
			else
				state.pending = false
				state.cookie = ""
				state.opened = false
				pcall(shell.ui.close_modal, MODAL_ID, "apply")
			end
			return
		elseif ok and is_submit_cancelled(res) then
			state.authenticating = false
			wipe_password(state)
			local next_prompt = fetch_active_prompt()
			if next_prompt ~= nil and next_prompt.cookie ~= submitted_cookie then
				apply_active_prompt(state, next_prompt)
			else
				state.pending = false
				state.cookie = ""
				state.opened = false
				pcall(shell.ui.close_modal, MODAL_ID, "escape")
			end
			return
		elseif ok and is_submit_pending(res) then
			return
		else
			state.authenticating = false
			wipe_password(state)
			set_error(state, extract_submit_error(ok, res, "Incorrect passphrase. Please try again."))
			return
		end
	end

	-- System Polkit authentication mode
	if state.cookie == "" then
		secret = ""
		state.authenticating = false
		set_error(state, "No active authentication request")
		return
	end

	local submitted_cookie = state.cookie
	local identity = state.selected_identity
	local ok, res = pcall(shell.polkit.submit, submitted_cookie, identity, secret)
	secret = ""

	if ok and is_submit_success(res) then
		state.authenticating = false
		wipe_password(state)
		local next_prompt = fetch_active_prompt()
		if next_prompt ~= nil and next_prompt.cookie ~= submitted_cookie then
			apply_active_prompt(state, next_prompt)
		else
			state.pending = false
			state.cookie = ""
			state.opened = false
			pcall(shell.ui.close_modal, MODAL_ID, "apply")
		end
	elseif ok and is_submit_cancelled(res) then
		state.authenticating = false
		wipe_password(state)
		local next_prompt = fetch_active_prompt()
		if next_prompt ~= nil and next_prompt.cookie ~= submitted_cookie then
			apply_active_prompt(state, next_prompt)
		else
			state.pending = false
			state.cookie = ""
			state.opened = false
			pcall(shell.ui.close_modal, MODAL_ID, "escape")
		end
	elseif ok and is_submit_pending(res) then
		-- Wait for `polkit.changed` event to settle authentication status
		return
	else
		state.authenticating = false
		wipe_password(state)
		set_error(state, extract_submit_error(ok, res, "Authentication failed. Please try again."))
	end
end

--------------------------------------------------------------------------------
-- Lifecycle Hooks
--------------------------------------------------------------------------------

function M.init(_ctx: any): PolkitState
	pcall(shell.polkit.on_change, nil)
	pcall(shell.ipc.register, "polkit", nil)
	return {
		mode = "polkit",
		opened = false,
		pending = false,
		cookie = "",
		action_id = "",
		message = "Authentication is required",
		icon_name = "",
		prompt_text = "Enter password...",
		details = {},
		details_expanded = false,
		identities = {},
		selected_identity = "",
		drive_device = "",
		drive_label = "",
		password = "",
		authenticating = false,
		error_text = "",
		error_seq = 0,
	}
end

function M.on_open(state: PolkitState, args: any, _modal_ctx: any): any
	wipe_password(state)
	state.authenticating = false
	state.error_text = ""
	state.error_seq = 0
	state.details_expanded = false
	state.opened = true

	local tbl = if type(args) == "table" then args else {}
	local req_mode = if type(tbl.mode) == "string" then tbl.mode else ""

	if req_mode == "drive_unlock" or req_mode == "drive-unlock" then
		local device = if type(tbl.device) == "string" then trim(tbl.device) else ""
		local label = if type(tbl.label) == "string" and trim(tbl.label) ~= ""
			then trim(tbl.label)
			else (if device ~= "" then device else "Encrypted Drive")
		local cookie = if type(tbl.cookie) == "string" then trim(tbl.cookie) else ""
		local action_id = drive_action_id(tbl.action_id, device)

		-- Direct unlock commands can supply the cookie without the agent's action ID.
		if cookie == "" or action_id == "" then
			local active = matching_drive_prompt(device, cookie)
			if active ~= nil then
				cookie = active.cookie
				if action_id == "" then
					action_id = drive_action_id(active.action_id, device)
				end
			end
		end

		state.mode = "drive_unlock"
		state.drive_device = device
		state.drive_label = label
		state.cookie = cookie
		state.pending = true
		state.action_id = action_id
		state.message = "Unlock " .. label
		state.icon_name = "drive-harddisk-encrypted"
		state.prompt_text = "Enter passphrase..."
		state.details = parse_details(tbl.details, device)
		state.identities = {}
		state.selected_identity = ""
		return { cancel = false }
	end

	-- System Polkit prompt mode
	local active = fetch_active_prompt()
	if active ~= nil then
		apply_active_prompt(state, active)
		return { cancel = false }
	end

	-- Fallback to explicit args when opened directly in tests or IPC
	if type(tbl.cookie) == "string" and tbl.cookie ~= "" then
		apply_active_prompt(state, tbl)
		return { cancel = false }
	end

	state.mode = "polkit"
	state.cookie = ""
	state.pending = false
	state.action_id = ""
	state.drive_device = ""
	state.drive_label = ""
	state.prompt_text = "Enter password..."
	state.message = "Authentication is required"
	state.details = {}
	state.identities = {}
	state.selected_identity = ""
	return { cancel = false }
end

function M.on_close(state: PolkitState, reason: string)
	wipe_password(state)
	state.opened = false
	state.authenticating = false
	state.error_text = ""
	state.error_seq = 0
	state.details_expanded = false

	local cookie = state.cookie
	local was_pending = state.pending
	state.pending = false
	state.cookie = ""

	if was_pending and cookie ~= "" and reason ~= "apply" and reason ~= "polkit-cleared" then
		pcall(shell.polkit.cancel, cookie)
	end
end

function M.destroy(state: PolkitState)
	wipe_password(state)
	local cookie = state.cookie
	local was_pending = state.pending
	state.pending = false
	state.cookie = ""
	state.opened = false
	if was_pending and cookie ~= "" then
		pcall(shell.polkit.cancel, cookie)
	end
end

function M.on_event(state: PolkitState, topic: string, payload: any): boolean
	if topic ~= "polkit.changed" then
		return false
	end

	if not state.opened then
		-- Zero idle work or host IPC queries while modal is closed
		return false
	end

	local has_payload, active = extract_active_from_payload(payload)
	if not has_payload then
		active = fetch_active_prompt()
	end

	if active ~= nil then
		apply_active_prompt(state, active)
		return true
	end

	-- No active prompt left in PolkitAgent
	if state.mode == "drive_unlock" and state.cookie == "" then
		-- Standalone drive_unlock modal (not backed by a PolkitAgent cookie)
		return false
	end

	if state.pending or state.cookie ~= "" then
		wipe_password(state)
		state.pending = false
		state.cookie = ""
		state.authenticating = false
		state.opened = false
		pcall(shell.ui.close_modal, MODAL_ID, "polkit-cleared")
		return true
	end

	return false
end

function M.on_key(state: PolkitState, ev: any): boolean
	if type(ev) ~= "table" then
		return false
	end
	local key = if type(ev.key) == "string" then ev.key else ""
	local text = if type(ev.text) == "string" then ev.text else nil
	local shift = ev.shift == true
	local ctrl = ev.ctrl == true
	local alt = ev.alt == true
	local super_mod = (ev.super == true) or (ev.meta == true)

	if key == "Escape" or key == "Esc" then
		cancel_and_close(state, "escape")
		return true
	end

	if ctrl and (key == "d" or key == "D") then
		state.details_expanded = not state.details_expanded
		return true
	end

	-- Block duplicate submit and edits while authentication is in flight
	if state.authenticating then
		return true
	end

	if key == "Enter" or key == "Return" or key == "KP_Enter" then
		submit_active(state)
		return true
	elseif key == "Tab" or key == "ISO_Left_Tab" then
		if state.mode == "polkit" and #state.identities > 1 then
			local delta = if shift or key == "ISO_Left_Tab" then -1 else 1
			cycle_identity(state, delta)
		end
		return true
	elseif key == "Backspace" then
		if state.password ~= "" then
			state.password = pop_utf8_char(state.password)
		end
		return true
	elseif ctrl and (key == "u" or key == "U") then
		wipe_password(state)
		state.error_text = ""
		return true
	end

	if text ~= nil and not ctrl and not alt and not super_mod and is_printable_text(text) then
		state.password = state.password .. text
		state.error_text = ""
		return true
	end

	return false
end

function M.on_action(state: PolkitState, action_id: string, payload: any)
	if action_id == "submit" then
		submit_active(state)
	elseif action_id == "cancel" then
		cancel_and_close(state, "escape")
	elseif action_id == "toggle_details" then
		state.details_expanded = not state.details_expanded
	elseif action_id == "select_identity" then
		if not state.authenticating and state.mode == "polkit" and type(payload) == "table" then
			local uname = payload.username
			if type(uname) == "string" and has_identity(state.identities, uname) then
				state.selected_identity = uname
				if state.cookie ~= "" then
					pcall(shell.polkit.select_identity, state.cookie, uname)
				end
			end
		end
	elseif action_id == "cycle_identity" then
		if not state.authenticating then
			cycle_identity(state, 1)
		end
	end
end

function M.on_ipc(state: PolkitState, action: string, args: any): any
	if action == "ping" then
		return "ok"
	elseif action == "state" then
		local id_names: { string } = {}
		for i, id in ipairs(state.identities) do
			id_names[i] = id.username
		end
		-- Security: NEVER expose `state.password` plaintext, only its UTF-8 length
		return {
			mode = state.mode,
			opened = state.opened,
			pending = state.pending,
			cookie = state.cookie,
			action_id = state.action_id,
			message = state.message,
			selected_identity = state.selected_identity,
			identities = id_names,
			drive_device = state.drive_device,
			drive_label = state.drive_label,
			details_expanded = state.details_expanded,
			password_len = utf8_char_len(state.password),
			authenticating = state.authenticating,
			error_text = state.error_text,
			error_seq = state.error_seq,
		}
	elseif action == "unlockDrive" or action == "unlock_drive" then
		local device = if type(args) == "table" and type(args[1]) == "string" then trim(args[1]) else ""
		local label = if type(args) == "table" and type(args[2]) == "string" and trim(args[2]) ~= ""
			then trim(args[2])
			else device
		if device == "" then
			return "error: device is required"
		end
		local ok_u, cookie_res = pcall(shell.polkit.unlock_drive, device, label)
		if not ok_u or type(cookie_res) ~= "string" or trim(cookie_res) == "" then
			return "error: " .. extract_submit_error(ok_u, cookie_res, "unlock_drive failed")
		end
		pcall(shell.ui.open_modal, MODAL_ID, {
			mode = "drive_unlock",
			device = device,
			label = label,
			cookie = trim(cookie_res),
		}, nil)
		return "ok"
	elseif action == "open" then
		local open_args = if type(args) == "table" and type(args[1]) == "table" then args[1] else nil
		pcall(shell.ui.open_modal, MODAL_ID, open_args, nil)
		return "ok"
	end
	return "error: unknown action '" .. action .. "'"
end

--------------------------------------------------------------------------------
-- Declarative Modal Renderer
--------------------------------------------------------------------------------

function M.render_modal(state: PolkitState, modal_ctx: any): any
	local ctx: any = if type(modal_ctx) == "table" then modal_ctx else {}
	local corner_radius: number = if type(ctx.corner_radius) == "number" then ctx.corner_radius else 12
	local reduce_motion = ctx.reduce_motion == true
	local radius = math.min(math.max(0, corner_radius), 12)
	local field_radius = math.min(radius, 8)
	-- Match the manifest's logical width cap and the card frame's 14px padding.
	local inner_width = math.min(420, math.max(320, ctx.monitor_width or 1920) * 0.90) - 2 * 14
	local has_error = state.error_text ~= ""
	local is_drive = state.mode == "drive_unlock"

	local header_icon = if is_drive then "󰋊" else "󰌾"
	local header_title = if state.message ~= ""
		then state.message
		elseif is_drive then ("Unlock " .. (if state.drive_label ~= "" then state.drive_label else "Encrypted Drive"))
		else "Authentication is required"
	local header_subtitle = if is_drive then state.drive_device else state.action_id

	local header_children: { any } = {
		ui.text(header_title, {
			key = "polkit-title",
			color = "text.strong",
			font_size = 15,
			font_weight = "semibold",
			wrap = true,
		}),
	}
	if header_subtitle ~= "" then
		table.insert(
			header_children,
			ui.text(header_subtitle, {
				key = "polkit-subtitle",
				color = "text.muted",
				font_size = 11,
				ellipsize = true,
			})
		)
	end

	local header = ui.row({
		key = "polkit-header",
		width = inner_width,
		align = "center",
		gap = 12,
	}, {
		ui.box({
			key = "polkit-icon-badge",
			width = 40,
			height = 40,
			radius = field_radius,
			bg = if has_error then "urgent.bg" else "accent.bg",
			border_color = if has_error then "danger" else "accent",
			border_width = 1,
			align = "center",
			justify = "center",
		}, {
			ui.icon({
				key = "polkit-icon",
				glyph = header_icon,
				size = 18,
				color = if has_error then "danger" else "accent.fg",
			}),
		}),
		ui.col({
			key = "polkit-header-text",
			flex = 1,
			min_width = 0,
			gap = 3,
		}, header_children),
	})

	local body_children: { any } = { header }

	-- Collapsible Vendor / Technical Details Disclosure (hidden by default)
	local detail_entries = build_detail_entries(state)
	if #detail_entries > 0 then
		local details_label = if state.details_expanded then "Details ▾" else "Details ▸"
		local details_col_children: { any } = {
			ui.row({
				key = "polkit-details-header",
				width = inner_width,
				align = "center",
				justify = "space-between",
				gap = 8,
			}, {
				ui.button({
					key = "polkit-details-toggle",
					label = details_label,
					variant = "ghost",
					padding = { v = 3, h = 8 },
					font_size = 11,
					on_press = ui.action("toggle_details"),
				}),
				ui.text("Ctrl+D", {
					key = "polkit-details-shortcut",
					color = "text.muted",
					font_size = 10,
				}),
			}),
		}

		if state.details_expanded then
			local detail_rows: { any } = {}
			for idx, entry in ipairs(detail_entries) do
				table.insert(
					detail_rows,
					ui.row({
						key = "polkit-detail-row:" .. tostring(idx),
						width = inner_width - 20,
						align = "start",
						gap = 8,
					}, {
						ui.text(entry.label .. ":", {
							key = "polkit-detail-key:" .. tostring(idx),
							color = "text.muted",
							font_size = 11,
							font_weight = "medium",
						}),
						ui.text(entry.value, {
							key = "polkit-detail-val:" .. tostring(idx),
							color = "text.strong",
							font_size = 11,
							flex = 1,
							min_width = 0,
							wrap = true,
						}),
					})
				)
			end
			table.insert(
				details_col_children,
				ui.col({
					key = "polkit-details-panel",
					width = inner_width,
					bg = "surface.raised",
					border_color = "border",
					border_width = 1,
					radius = field_radius,
					padding = { v = 8, h = 10 },
					gap = 4,
				}, detail_rows)
			)
		end

		table.insert(
			body_children,
			ui.col({
				key = "polkit-details-section",
				width = inner_width,
				gap = 6,
			}, details_col_children)
		)
	end

	-- Identity selector (Polkit mode)
	if not is_drive and #state.identities > 0 then
		if #state.identities == 1 then
			table.insert(
				body_children,
				ui.row({
					key = "polkit-single-identity",
					width = inner_width,
					align = "center",
					gap = 6,
					padding = { v = 5, h = 10 },
					radius = field_radius,
					bg = "surface.raised",
				}, {
					ui.icon({
						key = "polkit-user-icon",
						glyph = "󰀄",
						size = 13,
						color = "text.muted",
					}),
					ui.text(state.selected_identity, {
						key = "polkit-user-name",
						color = "text.strong",
						font_size = 12,
						font_weight = "medium",
					}),
				})
			)
		else
			local pills: { any } = {}
			for i, id in ipairs(state.identities) do
				local is_active = id.username == state.selected_identity
				table.insert(
					pills,
					ui.button({
						key = "polkit-identity:" .. tostring(i) .. ":" .. id.username,
						label = id.username,
						variant = if is_active then "pill" else "ghost",
						active = is_active,
						disabled = state.authenticating,
						padding = { v = 4, h = 10 },
						font_size = 12,
						on_press = ui.action("select_identity", { username = id.username }),
					})
				)
			end
			table.insert(
				body_children,
				ui.row({
					key = "polkit-identity-selector",
					width = inner_width,
					align = "center",
					justify = "space-between",
					gap = 8,
				}, {
					ui.row({
						key = "polkit-identity-pills",
						align = "center",
						gap = 6,
						flex = 1,
						min_width = 0,
					}, pills),
					ui.text("Tab", {
						key = "polkit-identity-tab-hint",
						color = "text.muted",
						font_size = 10,
					}),
				})
			)
		end
	end

	-- Masked password field (NEVER renders plaintext) with shake effect on error
	local masked = mask_password(state.password)
	local has_input = #masked > 0
	local placeholder = if state.authenticating
		then (if is_drive then "Unlocking..." else "Verifying...")
		elseif state.prompt_text ~= "" then state.prompt_text
		elseif is_drive then "Enter passphrase..."
		else "Enter password..."

	local shake_effect: EffectSequenceSpec? = if (not reduce_motion) and state.error_seq > 0
		then { preset = "shake" :: EffectSequencePreset, amplitude = 8, trigger = state.error_seq }
		else nil

	local password_box = ui.row({
		key = "polkit-password-field",
		width = inner_width,
		height = 42,
		bg = "surface.raised",
		border_color = if has_error then "danger" elseif state.authenticating then "border" else "accent",
		border_width = 1.5,
		radius = field_radius,
		padding = { h = 12 },
		gap = 10,
		align = "center",
		effect_sequence = shake_effect,
	}, {
		ui.icon({
			key = "polkit-password-icon",
			glyph = if is_drive then "󰌋" else "󰌆",
			size = 14,
			color = if has_error then "danger" elseif has_input then "accent" else "text.muted",
		}),
		ui.text(if has_input then masked else placeholder, {
			key = "polkit-password-display",
			flex = 1,
			min_width = 0,
			color = if has_input then "text.strong" else "text.muted",
			font_size = if has_input then 16 else 13,
			ellipsize = true,
		}),
	})
	table.insert(body_children, password_box)

	-- Authenticating / verifying progress banner
	if state.authenticating then
		table.insert(
			body_children,
			ui.col({
				key = "polkit-verifying-banner",
				width = inner_width,
				gap = 6,
			}, {
				ui.progress({
					key = "polkit-verifying-progress",
					width = inner_width,
					fraction = 0.65,
					pulsing = true,
					height = 4,
					color = "accent",
				}),
				ui.text(if is_drive then "Unlocking encrypted drive..." else "Verifying credentials...", {
					key = "polkit-verifying-label",
					color = "text.muted",
					font_size = 11,
				}),
			})
		)
	end

	-- Error banner
	if has_error then
		table.insert(
			body_children,
			ui.row({
				key = "polkit-error-banner",
				width = inner_width,
				bg = "urgent.bg",
				border_color = "danger",
				border_width = 1,
				radius = field_radius,
				padding = { v = 8, h = 10 },
				gap = 8,
				align = "center",
			}, {
				ui.icon({
					key = "polkit-error-icon",
					glyph = "󰀪",
					size = 14,
					color = "danger",
				}),
				ui.text(state.error_text, {
					key = "polkit-error-text",
					flex = 1,
					min_width = 0,
					color = "danger",
					font_size = 12,
					wrap = true,
				}),
			})
		)
	end

	table.insert(body_children, ui.separator({ key = "polkit-footer-sep", width = inner_width }))

	-- Action buttons + keyboard hint
	local submit_label = if state.authenticating
		then (if is_drive then "Unlocking..." else "Verifying...")
		elseif is_drive then "Unlock"
		else "Authenticate"

	local multi_user = not is_drive and #state.identities > 1
	local hint_text = if multi_user
		then "Enter submit · Tab switch user · Esc cancel"
		else "Enter submit · Esc cancel"

	-- Give shortcuts their own line when they would compete with the actions.
	local stacked = multi_user or inner_width < 350 * (ctx.font_scale or 1)
	local footer_container: typeof(ui.col) = if stacked then ui.col else ui.row
	local footer = footer_container({
		key = "polkit-footer",
		width = inner_width,
		align = if stacked then "end" else "center",
		justify = "space-between",
		gap = if stacked then 6 else 12,
	}, {
		ui.text(hint_text, {
			key = "polkit-footer-hint",
			color = "text.muted",
			font_size = 11,
			width = if stacked then inner_width else nil,
			flex = if stacked then nil else 1,
			min_width = 0,
			wrap = true,
		}),
		ui.row({
			key = "polkit-footer-actions",
			align = "center",
			gap = 8,
		}, {
			ui.button({
				key = "polkit-cancel-btn",
				label = "Cancel",
				variant = "ghost",
				padding = { v = 6, h = 12 },
				font_size = 12,
				on_press = ui.action("cancel"),
			}),
			ui.button({
				key = "polkit-submit-btn",
				label = submit_label,
				variant = "primary",
				disabled = state.authenticating,
				padding = { v = 6, h = 14 },
				font_size = 12,
				on_press = ui.action("submit"),
			}),
		}),
	})
	table.insert(body_children, footer)

	return ui.col({
		key = "kylver-polkit-modal",
		width = inner_width,
		gap = 12,
	}, body_children)
end

return M
