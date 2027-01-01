--!strict
-- SPDX-License-Identifier: MIT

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
	has_prompt: boolean,
	has_received_prompt: boolean,
	echo_on: boolean,
	info_message: string,
	session_active: boolean,
	details: { [string]: string },
	details_expanded: boolean,
	requester_id: string,
	requester_name: string,
	requester_pid: number?,
	expected_reason: string,
	identities: { PolkitIdentityItem },
	selected_identity: string,
	drive_device: string,
	drive_label: string,
	password: string,
	authenticating: boolean,
	submitting: boolean,
	error_text: string,
	error_seq: number,
}

local M = {}

-- UTF-8 & Security Helpers

local function trim(s: string): string
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function sanitize_ascii_fallback(raw: string): string
	local out: { string } = {}
	for i = 1, #raw do
		local b = string.byte(raw, i)
		if b ~= nil and b >= 0x20 and b < 0x7F then
			table.insert(out, string.char(b))
		end
	end
	return trim(table.concat(out))
end

local function is_forbidden_codepoint(cp: number): boolean
	return cp < 0x20
		or (cp >= 0x7F and cp <= 0x9F)
		or (cp >= 0x200B and cp <= 0x200F)
		or (cp >= 0x2028 and cp <= 0x202E)
		or (cp >= 0x2066 and cp <= 0x2069)
		or cp == 0xFEFF
end

local function sanitize_display_text(raw: string): string
	if raw == "" then
		return ""
	end
	local ok, cleaned = pcall(function(): string
		local out: { string } = {}
		for _, cp in utf8.codes(raw) do
			if not is_forbidden_codepoint(cp) then
				table.insert(out, utf8.char(cp))
			end
		end
		return trim(table.concat(out))
	end)
	if ok and type(cleaned) == "string" then
		return cleaned
	end
	return sanitize_ascii_fallback(raw)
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

local function strip_trailing_colon(s: string): string
	return (string.gsub(trim(s), ":%s*$", ""))
end

local function is_fingerprint_message(msg: string): boolean
	if msg == "" then
		return false
	end
	local lower = string.lower(msg)
	return string.find(lower, "finger", 1, true) ~= nil
		or string.find(lower, "fprint", 1, true) ~= nil
		or string.find(lower, "biometric", 1, true) ~= nil
end

local function is_promptless_wait(state: PolkitState): boolean
	return state.mode == "polkit"
		and not state.has_prompt
		and (state.session_active or (state.info_message ~= "" and not state.has_received_prompt))
end

local function reset_pam_state(state: PolkitState)
	state.has_prompt = false
	state.has_received_prompt = false
	state.echo_on = false
	state.info_message = ""
	state.session_active = false
	state.submitting = false
end

local function reset_attribution(state: PolkitState)
	state.requester_id = ""
	state.requester_name = ""
	state.requester_pid = nil
	state.expected_reason = ""
end

local function parse_requester(raw: any): (string, string, number?)
	if type(raw) == "string" then
		local name = sanitize_display_text(raw)
		if name ~= "" then
			return "", name, nil
		end
		return "", "", nil
	end
	if type(raw) ~= "table" then
		return "", "", nil
	end
	local name = if type(raw.name) == "string" then sanitize_display_text(raw.name) else ""
	if name == "" then
		return "", "", nil
	end
	local id = if type(raw.id) == "string" then sanitize_display_text(raw.id) else ""
	local pid = if type(raw.pid) == "number" then raw.pid else nil
	return id, name, pid
end

local function format_command_line(state: PolkitState): string
	local cmd = state.details["command_line"]
	if type(cmd) == "string" then
		local clean = sanitize_display_text(cmd)
		if clean ~= "" then
			return clean
		end
	end
	local prog = state.details["program"]
	if type(prog) == "string" then
		local clean = sanitize_display_text(prog)
		if clean ~= "" then
			return clean
		end
	end
	return sanitize_display_text(state.action_id)
end

-- Prompt Parsing & State Sync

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
			local key = sanitize_display_text(k)
			local val = sanitize_display_text(v)
			if key ~= "" and val ~= "" and val ~= device then
				out[key] = val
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
			return false, "Authentication failed. Try again."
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
				if type(msg) == "string" then
					local clean = sanitize_display_text(msg)
					if clean ~= "" then
						return false, clean
					end
				end
				return false, "Authentication failed. Try again."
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
	if state.requester_name ~= "" and state.message ~= "" then
		table.insert(entries, { label = "Message", value = state.message })
	end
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

	local raw_prompt = if type(prompt.prompt_text) == "string"
		then sanitize_display_text(prompt.prompt_text)
		else ""
	local has_prompt = raw_prompt ~= ""
	local was_session_active = state.session_active
	state.has_prompt = has_prompt
	state.echo_on = prompt.echo_on == true
	state.info_message = if type(prompt.info_message) == "string"
		then sanitize_display_text(prompt.info_message)
		else ""
	state.session_active = prompt.session_active == true
	if is_new_cookie then
		state.has_received_prompt = has_prompt
	elseif has_prompt then
		state.has_received_prompt = true
	elseif (not was_session_active) and state.session_active then
		state.has_received_prompt = false
	end

	if kind_tag == "drive-unlock" or kind_tag == "drive_unlock" then
		local dev = if kind_tbl ~= nil and type(kind_tbl.device) == "string" then kind_tbl.device else ""
		local raw_lbl = if kind_tbl ~= nil and type(kind_tbl.label) == "string"
			then sanitize_display_text(kind_tbl.label)
			else ""
		local lbl = if raw_lbl ~= ""
			then raw_lbl
			else (if dev ~= "" then dev else "Encrypted Drive")
		state.mode = "drive_unlock"
		state.drive_device = dev
		state.drive_label = lbl
		local drive_msg = if type(prompt.message) == "string"
			then sanitize_display_text(prompt.message)
			else ""
		state.message = if drive_msg ~= "" then drive_msg else ("Unlock " .. lbl)
		state.action_id = drive_action_id(prompt.action_id, dev)
		state.identities = {}
		state.selected_identity = ""
		state.echo_on = false
		state.prompt_text = if has_prompt then raw_prompt else "Enter passphrase..."
		reset_attribution(state)
	else
		state.mode = "polkit"
		state.drive_device = ""
		state.drive_label = ""
		state.action_id = if type(prompt.action_id) == "string"
			then sanitize_display_text(prompt.action_id)
			else ""
		local polkit_msg = if type(prompt.message) == "string"
			then sanitize_display_text(prompt.message)
			else ""
		state.message = if polkit_msg ~= "" then polkit_msg else "Authentication is required"
		state.icon_name = if type(prompt.icon_name) == "string" then prompt.icon_name else ""
		state.prompt_text = if has_prompt then raw_prompt else "Enter password..."
		local req_id, req_name, req_pid = parse_requester(prompt.requester)
		state.requester_id = req_id
		state.requester_name = req_name
		state.requester_pid = req_pid
		state.expected_reason = if type(prompt.expected_reason) == "string"
			then sanitize_display_text(prompt.expected_reason)
			else ""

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
	local inline_err = if type(prompt.error_message) == "string"
		then sanitize_display_text(prompt.error_message)
		else ""
	local effective_err = if status_err ~= "" then status_err else inline_err
	if is_new_cookie then
		wipe_password(state)
		state.details_expanded = false
		state.authenticating = is_auth
		state.submitting = false
		state.error_seq = 0
		if effective_err ~= "" then
			set_error(state, effective_err)
		else
			state.error_text = ""
		end
	else
		state.authenticating = is_auth
		if not is_auth then
			state.submitting = false
		end
		if effective_err ~= "" then
			if status_err ~= "" or effective_err ~= state.error_text then
				wipe_password(state)
			end
			if effective_err ~= state.error_text then
				set_error(state, effective_err)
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
	if next_user ~= state.selected_identity then
		wipe_password(state)
		reset_pam_state(state)
		state.prompt_text = "Enter password..."
		state.authenticating = false
		state.error_text = ""
	end
	state.selected_identity = next_user
	if state.cookie ~= "" then
		pcall(shell.polkit.select_identity, state.cookie, next_user)
	end
end

local function cancel_and_close(state: PolkitState, reason: string)
	wipe_password(state)
	reset_pam_state(state)
	local cookie = state.cookie
	local was_pending = state.pending
	state.pending = false
	state.cookie = ""
	state.authenticating = false
	state.error_text = ""
	state.details_expanded = false
	reset_attribution(state)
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

local function is_submit_needs_input(res: any): boolean
	if type(res) == "table" and res.outcome == "needs-input" then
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
		local err_str = sanitize_display_text(tostring(res))
		if err_str ~= "" then
			return err_str
		end
		return fallback
	end
	if type(res) == "table" then
		local candidate = res.error or res.message
		if type(candidate) == "string" then
			local clean = sanitize_display_text(candidate)
			if clean ~= "" then
				return clean
			end
		end
	elseif type(res) == "string" then
		local clean = sanitize_display_text(res)
		if clean ~= "" then
			return clean
		end
	end
	return fallback
end

local function retry_active(state: PolkitState)
	if state.submitting or state.mode ~= "polkit" or state.cookie == "" then
		return
	end
	wipe_password(state)
	local ok_r, started = pcall(shell.polkit.retry, state.cookie)
	if ok_r and started == true then
		state.error_text = ""
		state.authenticating = true
		state.session_active = true
		state.has_prompt = false
		state.has_received_prompt = false
		state.echo_on = false
		state.info_message = ""
	else
		set_error(state, extract_submit_error(ok_r, started, "Failed to restart authentication."))
	end
end

local function apply_needs_input(state: PolkitState, res: any)
	state.submitting = false
	state.authenticating = false
	state.session_active = true
	state.has_prompt = true
	state.has_received_prompt = true
	state.echo_on = res.echo_on == true
	local clean_prompt = if type(res.prompt_text) == "string"
		then sanitize_display_text(res.prompt_text)
		else ""
	state.prompt_text = if clean_prompt ~= "" then clean_prompt else "Enter response..."
	if type(res.info_message) == "string" then
		state.info_message = sanitize_display_text(res.info_message)
	end
	wipe_password(state)
	local clean_err = if type(res.error_message) == "string"
		then sanitize_display_text(res.error_message)
		else ""
	if clean_err ~= "" then
		set_error(state, clean_err)
	else
		state.error_text = ""
	end
end

local function submit_active(state: PolkitState)
	if state.submitting or state.authenticating then
		return
	end
	if is_promptless_wait(state) then
		if not state.session_active then
			retry_active(state)
		end
		return
	end

	-- Extract secret and immediately wipe `state.password` before any host call
	local secret = state.password
	wipe_password(state)

	local allow_empty = state.mode == "polkit" and state.has_prompt and state.echo_on
	if secret == "" and not allow_empty then
		set_error(
			state,
			if state.mode == "drive_unlock" then "Passphrase is required" else "Password is required"
		)
		return
	end

	state.submitting = true
	state.authenticating = true
	state.error_text = ""

	if state.mode == "drive_unlock" then
		if state.cookie == "" then
			if state.drive_device == "" then
				secret = ""
				state.submitting = false
				state.authenticating = false
				set_error(state, "Block device path is required")
				return
			end
			local label = if state.drive_label ~= "" then state.drive_label else state.drive_device
			local ok_u, cookie_res = pcall(shell.polkit.unlock_drive, state.drive_device, label)
			if not ok_u or type(cookie_res) ~= "string" or trim(cookie_res) == "" then
				secret = ""
				state.submitting = false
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
			state.submitting = false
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
			state.submitting = false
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
			state.submitting = false
			state.authenticating = false
			wipe_password(state)
			set_error(state, extract_submit_error(ok, res, "Incorrect passphrase. Please try again."))
			return
		end
	end

	-- System Polkit authentication mode
	if state.cookie == "" then
		secret = ""
		state.submitting = false
		state.authenticating = false
		set_error(state, "No active authentication request")
		return
	end

	local submitted_cookie = state.cookie
	local identity = state.selected_identity
	local ok, res = pcall(shell.polkit.submit, submitted_cookie, identity, secret)
	secret = ""

	if ok and is_submit_success(res) then
		state.submitting = false
		state.authenticating = false
		reset_pam_state(state)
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
	elseif ok and is_submit_needs_input(res) then
		apply_needs_input(state, res)
	elseif ok and is_submit_cancelled(res) then
		state.submitting = false
		state.authenticating = false
		reset_pam_state(state)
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
		state.submitting = false
		state.authenticating = false
		state.session_active = false
		wipe_password(state)
		set_error(state, extract_submit_error(ok, res, "Authentication failed. Try again."))
	end
end

-- Lifecycle Hooks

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
		has_prompt = false,
		has_received_prompt = false,
		echo_on = false,
		info_message = "",
		session_active = false,
		details = {},
		details_expanded = false,
		requester_id = "",
		requester_name = "",
		requester_pid = nil,
		expected_reason = "",
		identities = {},
		selected_identity = "",
		drive_device = "",
		drive_label = "",
		password = "",
		authenticating = false,
		submitting = false,
		error_text = "",
		error_seq = 0,
	}
end

function M.on_open(state: PolkitState, args: any, _modal_ctx: any): any
	wipe_password(state)
	reset_pam_state(state)
	state.authenticating = false
	state.error_text = ""
	state.error_seq = 0
	state.details_expanded = false
	state.opened = true

	local tbl = if type(args) == "table" then args else {}
	local req_mode = if type(tbl.mode) == "string" then tbl.mode else ""

	if req_mode == "drive_unlock" or req_mode == "drive-unlock" then
		local device = if type(tbl.device) == "string" then sanitize_display_text(tbl.device) else ""
		local raw_label = if type(tbl.label) == "string" then sanitize_display_text(tbl.label) else ""
		local label = if raw_label ~= ""
			then raw_label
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
		reset_attribution(state)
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
	reset_attribution(state)
	state.identities = {}
	state.selected_identity = ""
	return { cancel = false }
end

function M.on_close(state: PolkitState, reason: string)
	wipe_password(state)
	reset_pam_state(state)
	reset_attribution(state)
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
	reset_pam_state(state)
	reset_attribution(state)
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
		reset_pam_state(state)
		reset_attribution(state)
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

	-- Block duplicate submits and edits while a submitted response is in flight
	if state.submitting then
		return true
	end

	if key == "Tab" or key == "ISO_Left_Tab" then
		if state.mode == "polkit" and #state.identities > 1 then
			local delta = if shift or key == "ISO_Left_Tab" then -1 else 1
			cycle_identity(state, delta)
		end
		return true
	end

	local promptless = is_promptless_wait(state)
	if key == "Enter" or key == "Return" or key == "KP_Enter" then
		if promptless then
			if not state.session_active then
				retry_active(state)
			end
		elseif not state.authenticating then
			submit_active(state)
		end
		return true
	end

	if promptless or state.authenticating then
		return true
	end

	if key == "Backspace" then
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
	elseif action_id == "retry" then
		retry_active(state)
	elseif action_id == "cancel" then
		cancel_and_close(state, "escape")
	elseif action_id == "toggle_details" then
		state.details_expanded = not state.details_expanded
	elseif action_id == "select_identity" then
		if not state.submitting and state.mode == "polkit" and type(payload) == "table" then
			local uname = if type(payload.username) == "string" then payload.username else payload.value
			if type(uname) == "string" and has_identity(state.identities, uname) then
				if uname ~= state.selected_identity then
					wipe_password(state)
					reset_pam_state(state)
					state.prompt_text = "Enter password..."
					state.authenticating = false
					state.error_text = ""
				end
				state.selected_identity = uname
				if state.cookie ~= "" then
					pcall(shell.polkit.select_identity, state.cookie, uname)
				end
			end
		end
	elseif action_id == "cycle_identity" then
		if not state.submitting then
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
			prompt_text = state.prompt_text,
			has_prompt = state.has_prompt,
			echo_on = state.echo_on,
			info_message = state.info_message,
			session_active = state.session_active,
			selected_identity = state.selected_identity,
			identities = id_names,
			drive_device = state.drive_device,
			drive_label = state.drive_label,
			details_expanded = state.details_expanded,
			requester_id = state.requester_id,
			requester_name = state.requester_name,
			requester_pid = state.requester_pid,
			expected_reason = state.expected_reason,
			password_len = utf8_char_len(state.password),
			authenticating = state.authenticating,
			error_text = state.error_text,
			error_seq = state.error_seq,
		}
	elseif action == "unlockDrive" or action == "unlock_drive" then
		local device = if type(args) == "table" and type(args[1]) == "string" then trim(args[1]) else ""
		local raw_label = if type(args) == "table" and type(args[2]) == "string"
			then sanitize_display_text(args[2])
			else ""
		local label = if raw_label ~= "" then raw_label else sanitize_display_text(device)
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

-- Declarative Modal Renderer

local function resolve_xkb_label(ctx: any): string
	if type(ctx.xkb_layout) == "string" then
		local trimmed = trim(ctx.xkb_layout)
		if trimmed ~= "" then
			return trimmed
		end
	end
	return "US"
end

local function build_details_toggle(state: PolkitState, keycap_radius: number): any
	local chevron = if state.details_expanded then "chevron-down" else "chevron-right"
	return ui.row({
		key = "polkit-details-toggle",
		align = "center",
		gap = 6,
		padding = { v = 3, h = 4 },
		a11y_label = if state.details_expanded then "Hide details" else "Show details",
		on_press = ui.action("toggle_details"),
	}, {
		ui.icon({
			key = "polkit-details-chevron",
			name = chevron,
			size = 13,
			color = "auth.muted",
		}),
		ui.text("Details", {
			key = "polkit-details-label",
			color = "auth.muted",
			font_size = 12,
			font_weight = "medium",
		}),
		ui.box({
			key = "polkit-details-shortcut",
			bg = "auth.field.bg",
			border_color = "auth.border",
			border_width = 1,
			radius = keycap_radius,
			padding = { v = 2, h = 6 },
			align = "center",
			justify = "center",
		}, {
			ui.text("Ctrl+D", {
				key = "polkit-details-shortcut-text",
				color = "auth.strong",
				font_size = 10.5,
				font_weight = "medium",
			}),
		}),
	})
end

local function build_agent_row(agent_name: string, inner_width: number, keycap_radius: number): any
	return ui.row({
		key = "polkit-agent-row",
		width = inner_width,
		align = "center",
	}, {
		ui.row({
			key = "polkit-agent-badge",
			bg = "auth.field.bg",
			border_color = "auth.border",
			border_width = 1,
			radius = keycap_radius,
			padding = { v = 2, h = 6 },
			align = "center",
			gap = 5,
			a11y_label = "Requested by " .. agent_name,
		}, {
			ui.icon({
				key = "polkit-agent-badge-icon",
				name = "terminal",
				size = 12,
				color = "auth.muted",
			}),
			ui.text(agent_name, {
				key = "polkit-agent-badge-label",
				color = "auth.strong",
				font_size = 11,
				font_weight = "semibold",
			}),
		}),
	})
end

local function build_reason_banner(reason: string, inner_width: number, field_radius: number): any
	return ui.row({
		key = "polkit-reason-banner",
		width = inner_width,
		bg = "auth.field.bg",
		border_color = "auth.border",
		border_width = 1,
		radius = field_radius,
		padding = { h = 10, v = 7 },
		gap = 7,
		align = "center",
		a11y_label = "Reported reason: " .. reason,
	}, {
		ui.icon({
			key = "polkit-reason-icon",
			name = "info",
			size = 14,
			color = "auth.muted",
		}),
		ui.col({
			key = "polkit-reason-content",
			flex = 1,
			min_width = 0,
			gap = 1,
		}, {
			ui.text("Reported reason:", {
				key = "polkit-reason-label",
				color = "auth.muted",
				font_size = 10.5,
				font_weight = "semibold",
			}),
			ui.text(reason, {
				key = "polkit-reason-text",
				color = "auth.strong",
				font_size = 12,
				wrap = true,
			}),
		}),
	})
end

local function build_header_band(
	state: PolkitState,
	is_drive: boolean,
	card_width: number,
	inner_width: number,
	font_scale: number,
	keycap_radius: number,
	field_radius: number,
	has_details: boolean
): any
	local has_agent = (not is_drive) and state.requester_name ~= ""
	local has_reason = (not is_drive) and state.expected_reason ~= ""
	local target_user = if has_agent and type(state.details["user"]) == "string"
		then state.details["user"]
		else ""
	local header_icon = if is_drive then "hard-drive" elseif has_agent then "terminal" else "lock"
	local header_title = if has_agent and target_user ~= ""
		then ("Authorize " .. state.requester_name .. " to run command as " .. target_user)
		elseif has_agent then ("Authorize " .. state.requester_name .. " to run command")
		elseif state.message ~= "" then state.message
		elseif is_drive then ("Unlock " .. (if state.drive_label ~= "" then state.drive_label else "Encrypted Drive"))
		else "Authentication is required"
	local header_subtitle = if is_drive
		then state.drive_device
		elseif has_agent then format_command_line(state)
		else state.action_id

	local title_children: { any } = {
		ui.text(header_title, {
			key = "polkit-title",
			color = "auth.strong",
			font_size = 15,
			font_weight = "semibold",
			wrap = true,
		}),
	}
	if header_subtitle ~= "" then
		table.insert(
			title_children,
			ui.text(header_subtitle, {
				key = "polkit-subtitle",
				color = "auth.muted",
				font_family = if has_agent then "mono" else nil,
				font_size = 11.5,
				wrap = true,
			})
		)
	end

	local identity_row_children: { any } = {
		ui.icon({
			key = "polkit-icon",
			name = header_icon,
			size = 20,
			color = "auth.icon",
		}),
		ui.col({
			key = "polkit-header-text",
			flex = 1,
			min_width = 0,
			gap = 2,
		}, title_children),
	}

	local stack_details = has_details and (inner_width < 340 * font_scale)
	if has_details and not stack_details then
		table.insert(identity_row_children, build_details_toggle(state, keycap_radius))
	end

	local band_children: { any } = {
		ui.row({
			key = "polkit-header-main",
			width = inner_width,
			align = "center",
			gap = 12,
		}, identity_row_children),
	}
	if stack_details then
		table.insert(
			band_children,
			ui.row({
				key = "polkit-header-details-row",
				width = inner_width,
				justify = "end",
				align = "center",
			}, {
				build_details_toggle(state, keycap_radius),
			})
		)
	end
	if has_agent then
		table.insert(band_children, build_agent_row(state.requester_name, inner_width, keycap_radius))
	end
	if has_reason then
		table.insert(band_children, build_reason_banner(state.expected_reason, inner_width, field_radius))
	end

	return ui.col({
		key = "polkit-header",
		width = card_width,
		bg = "auth.band",
		padding = { h = 20, v = 14 },
		gap = 8,
	}, band_children)
end

local function build_details_panel(
	detail_entries: { DetailEntry },
	inner_width: number,
	field_radius: number,
	font_scale: number
): any
	local key_min_width = math.ceil(58 * font_scale)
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
					min_width = key_min_width,
					color = "auth.muted",
					font_size = 11,
					font_weight = "medium",
				}),
				ui.text(entry.value, {
					key = "polkit-detail-val:" .. tostring(idx),
					color = "auth.strong",
					font_family = "mono",
					font_size = 11,
					flex = 1,
					min_width = 0,
					wrap = true,
				}),
			})
		)
	end
	return ui.col({
		key = "polkit-details-panel",
		width = inner_width,
		bg = "auth.field.bg",
		border_color = "auth.border",
		border_width = 1,
		radius = field_radius,
		padding = { v = 8, h = 10 },
		gap = 4,
	}, detail_rows)
end

local function build_identity_section(
	state: PolkitState,
	inner_width: number,
	field_radius: number
): any
	local control: any
	if #state.identities == 1 then
		control = ui.row({
			key = "polkit-single-identity",
			width = inner_width,
			height = 38,
			align = "center",
			gap = 8,
			padding = { h = 12 },
			radius = field_radius,
			bg = "auth.dropdown.bg",
			border_color = "auth.border",
			border_width = 1,
		}, {
			ui.icon({
				key = "polkit-user-icon",
				name = "user",
				size = 15,
				color = "auth.muted",
			}),
			ui.text(state.selected_identity, {
				key = "polkit-user-name",
				color = "auth.strong",
				font_size = 12.5,
				font_weight = "medium",
				flex = 1,
				min_width = 0,
				ellipsize = true,
			}),
		})
	else
		local options: { ChoiceOption } = {}
		for _, id in ipairs(state.identities) do
			table.insert(options, id.username)
		end
		control = ui.dropdown({
			key = "polkit-identity-dropdown",
			width = inner_width,
			height = 38,
			icon = "user",
			icon_color = "auth.muted",
			bg = "auth.dropdown.bg",
			border_color = "auth.border",
			border_width = 1,
			radius = field_radius,
			color = "auth.strong",
			selected = state.selected_identity,
			options = options,
			disabled = state.submitting,
			on_change = ui.action("select_identity"),
		})
	end

	return ui.col({
		key = "polkit-identity-selector",
		width = inner_width,
		gap = 6,
	}, {
		ui.text("Account", {
			key = "polkit-identity-label",
			color = "auth.strong",
			font_size = 12.5,
			font_weight = "bold",
		}),
		control,
	})
end

local function resolve_input_label(state: PolkitState, is_drive: boolean): string
	if state.has_prompt then
		local cleaned = strip_trailing_colon(state.prompt_text)
		if cleaned ~= "" then
			return cleaned
		end
	end
	return if is_drive then "Passphrase" else "Password"
end

local function build_cue_row(
	state: PolkitState,
	is_drive: boolean,
	caps_lock: boolean,
	xkb_layout: string,
	inner_width: number,
	font_scale: number
): any
	local stack_cues = caps_lock and inner_width < 310 * font_scale
	local pw_label = ui.text(resolve_input_label(state, is_drive), {
		key = "polkit-password-label",
		flex = if stack_cues then nil else 1,
		min_width = 0,
		color = "auth.strong",
		font_size = 12.5,
		font_weight = "bold",
		wrap = true,
	})

	local cues: { any } = {
		ui.row({
			key = "polkit-xkb-badge",
			align = "center",
			gap = 5,
		}, {
			ui.icon({
				key = "polkit-xkb-icon",
				name = "keyboard",
				size = 14,
				color = "auth.muted",
			}),
			ui.text(xkb_layout, {
				key = "polkit-xkb-label",
				color = "auth.muted",
				font_family = "mono",
				font_size = 12,
				font_weight = "semibold",
			}),
		}),
	}
	if caps_lock then
		table.insert(
			cues,
			ui.row({
				key = "polkit-caps-lock-badge",
				align = "center",
				gap = 5,
			}, {
				ui.icon({
					key = "polkit-caps-lock-icon",
					name = "alert-triangle",
					size = 14,
					color = "auth.warning",
				}),
				ui.text("Caps Lock is on", {
					key = "polkit-caps-lock-label",
					color = "auth.warning",
					font_size = 12,
					font_weight = "semibold",
				}),
			})
		)
	end

	local cue_cluster = ui.row({
		key = "polkit-cues",
		align = "center",
		gap = 12,
	}, cues)

	if stack_cues then
		return ui.col({
			key = "polkit-cue-row",
			width = inner_width,
			gap = 4,
		}, { pw_label, cue_cluster })
	end
	return ui.row({
		key = "polkit-cue-row",
		width = inner_width,
		align = "center",
		justify = "space-between",
		gap = 8,
	}, { pw_label, cue_cluster })
end

local function build_password_field(
	state: PolkitState,
	is_drive: boolean,
	inner_width: number,
	field_radius: number,
	reduce_motion: boolean
): any
	local display_value = if state.echo_on then state.password else mask_password(state.password)
	local has_input = #display_value > 0
	local placeholder = if state.authenticating
		then (if is_drive then "Unlocking..." else "Verifying...")
		elseif state.prompt_text ~= "" then state.prompt_text
		elseif is_drive then "Enter passphrase..."
		else "Enter password..."

	local caret_radius = if field_radius <= 0 then 0 else 1
	local caret = ui.box({
		key = "polkit-password-caret",
		width = 2,
		height = 18,
		radius = caret_radius,
		bg = "auth.field.focus",
	})

	local content_children: { any } = {}
	if state.authenticating then
		table.insert(
			content_children,
			ui.text(placeholder, {
				key = "polkit-password-display",
				flex = 1,
				min_width = 0,
				color = "auth.muted",
				font_size = 13,
				ellipsize = true,
			})
		)
	elseif has_input then
		table.insert(
			content_children,
			ui.text(display_value, {
				key = "polkit-password-display",
				min_width = 0,
				color = "auth.strong",
				font_size = if state.echo_on then 13 else 16,
				ellipsize = true,
			})
		)
		table.insert(content_children, caret)
	else
		table.insert(content_children, caret)
		table.insert(
			content_children,
			ui.text(placeholder, {
				key = "polkit-password-display",
				flex = 1,
				min_width = 0,
				color = "auth.muted",
				font_size = 13,
				ellipsize = true,
			})
		)
	end

	local shake_effect: EffectSequenceSpec? = if (not reduce_motion) and state.error_seq > 0
		then { preset = "shake" :: EffectSequencePreset, amplitude = 8, trigger = state.error_seq }
		else nil

	return ui.row({
		key = "polkit-password-field",
		width = inner_width,
		height = 42,
		bg = "auth.field.bg",
		border_color = if state.authenticating then "auth.border" else "auth.field.focus",
		border_width = 2,
		radius = field_radius,
		padding = { h = 12 },
		gap = 8,
		align = "center",
		effect_sequence = shake_effect,
	}, {
		ui.icon({
			key = "polkit-password-icon",
			name = "key",
			size = 16,
			color = "auth.strong",
		}),
		ui.row({
			key = "polkit-password-content",
			flex = 1,
			min_width = 0,
			align = "center",
			gap = 6,
			clip = true,
		}, content_children),
	})
end

local function build_info_banner(
	text: string,
	is_biometric: boolean,
	inner_width: number,
	field_radius: number
): any
	return ui.row({
		key = "polkit-info-banner",
		width = inner_width,
		bg = "auth.field.bg",
		border_color = "auth.border",
		border_width = 1,
		radius = field_radius,
		padding = { h = 12, v = 10 },
		gap = 8,
		align = "center",
	}, {
		ui.icon({
			key = "polkit-info-icon",
			name = if is_biometric then "shield" else "info",
			size = 16,
			color = "auth.icon",
		}),
		ui.text(text, {
			key = "polkit-info-text",
			flex = 1,
			min_width = 0,
			color = "auth.strong",
			font_size = 12.5,
			wrap = true,
		}),
	})
end

local function build_clamshell_banner(
	inner_width: number,
	promptless: boolean,
	can_switch_account: boolean
): any
	local notice = if promptless and can_switch_account
		then "Laptop lid is closed. Open the lid to use the fingerprint reader, or switch account."
		elseif promptless then "Laptop lid is closed. Open the lid to use the fingerprint reader."
		else "Laptop lid is closed — open it to use the fingerprint reader."
	return ui.row({
		key = "polkit-clamshell-banner",
		width = inner_width,
		gap = 7,
		align = "center",
	}, {
		ui.icon({
			key = "polkit-clamshell-icon",
			name = "alert-triangle",
			size = 15,
			color = "auth.warning",
		}),
		ui.text(notice, {
			key = "polkit-clamshell-text",
			flex = 1,
			min_width = 0,
			color = "auth.warning",
			font_size = 12,
			wrap = true,
		}),
	})
end

local function build_footer(
	state: PolkitState,
	is_drive: boolean,
	promptless: boolean,
	card_width: number,
	field_radius: number
): any
	local actions: { any } = {
		ui.button({
			key = "polkit-cancel-btn",
			label = "Cancel",
			variant = "default",
			bg = "auth.band",
			color = "auth.strong",
			border_color = "auth.border",
			border_width = 1,
			radius = field_radius,
			padding = { h = 14 },
			font_size = 12.5,
			font_weight = "medium",
			on_press = ui.action("cancel"),
		}),
	}
	if promptless then
		if not state.session_active then
			table.insert(
				actions,
				ui.button({
					key = "polkit-retry-btn",
					label = "Try again",
					variant = "primary",
					bg = "auth.submit.bg",
					color = "auth.submit.fg",
					border_color = "auth.submit.border",
					border_width = 1,
					radius = field_radius,
					disabled = state.submitting,
					padding = { h = 16 },
					font_size = 12.5,
					font_weight = "medium",
					on_press = ui.action("retry"),
				})
			)
		end
	else
		local submit_label = if state.authenticating
			then (if is_drive then "Unlocking..." else "Verifying...")
			elseif is_drive then "Unlock"
			else "Authenticate"
		table.insert(
			actions,
			ui.button({
				key = "polkit-submit-btn",
				label = submit_label,
				variant = "primary",
				bg = "auth.submit.bg",
				color = "auth.submit.fg",
				border_color = "auth.submit.border",
				border_width = 1,
				radius = field_radius,
				disabled = state.authenticating,
				padding = { h = 16 },
				font_size = 12.5,
				font_weight = "medium",
				on_press = ui.action("submit"),
			})
		)
	end

	return ui.row({
		key = "polkit-footer",
		width = card_width,
		bg = "auth.band",
		padding = { h = 20, v = 12 },
		align = "center",
		justify = "end",
	}, {
		ui.row({
			key = "polkit-footer-actions",
			align = "center",
			gap = 10,
		}, actions),
	})
end

function M.render_modal(state: PolkitState, modal_ctx: any): any
	local ctx: any = if type(modal_ctx) == "table" then modal_ctx else {}
	local corner_radius: number = if type(ctx.corner_radius) == "number" then ctx.corner_radius else 12
	local font_scale: number = if type(ctx.font_scale) == "number" and ctx.font_scale > 0
		then ctx.font_scale
		else 1
	local reduce_motion = ctx.reduce_motion == true
	local caps_lock = ctx.caps_lock == true
	local lid_closed = ctx.lid_closed == true
	local xkb_layout = resolve_xkb_label(ctx)

	local radius = math.min(math.max(0, corner_radius), 12)
	local field_radius = if radius <= 0 then 0 else math.min(radius, 6)
	local keycap_radius = if radius <= 0 then 0 else 3
	local card_width = math.min(500, math.max(320, (ctx.monitor_width or 1920) * 0.90))
	local inner_width = card_width - 2 * 20
	local has_error = state.error_text ~= ""
	local is_drive = state.mode == "drive_unlock"
	local promptless = is_promptless_wait(state)
	local fingerprint_active = is_fingerprint_message(state.info_message)
		or is_fingerprint_message(state.prompt_text)
	local show_clamshell = lid_closed and not is_drive and fingerprint_active
	local detail_entries = build_detail_entries(state)
	local has_details = #detail_entries > 0

	local body_children: { any } = {}
	if has_details and state.details_expanded then
		table.insert(body_children, build_details_panel(detail_entries, inner_width, field_radius, font_scale))
	end
	if not is_drive and #state.identities > 0 then
		table.insert(body_children, build_identity_section(state, inner_width, field_radius))
	end

	local password_section_children: { any } = {}
	if state.info_message ~= "" or promptless then
		local info_text = if state.info_message ~= ""
			then state.info_message
			else "Waiting for authentication..."
		table.insert(
			password_section_children,
			build_info_banner(info_text, fingerprint_active, inner_width, field_radius)
		)
	end
	if show_clamshell then
		table.insert(
			password_section_children,
			build_clamshell_banner(inner_width, promptless, #state.identities > 1)
		)
	end
	if not promptless then
		table.insert(
			password_section_children,
			build_cue_row(state, is_drive, caps_lock, xkb_layout, inner_width, font_scale)
		)
		table.insert(
			password_section_children,
			build_password_field(state, is_drive, inner_width, field_radius, reduce_motion)
		)
	end

	if state.authenticating then
		local verifying_text = if is_drive
			then "Unlocking encrypted drive..."
			elseif promptless and state.info_message ~= "" then "Waiting for verification..."
			else "Verifying credentials..."
		table.insert(
			password_section_children,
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
				ui.text(verifying_text, {
					key = "polkit-verifying-label",
					color = "auth.muted",
					font_size = 11,
				}),
			})
		)
	end

	if has_error then
		table.insert(
			password_section_children,
			ui.row({
				key = "polkit-error-banner",
				width = inner_width,
				gap = 7,
				align = "center",
			}, {
				ui.icon({
					key = "polkit-error-icon",
					name = "shield-alert",
					size = 15,
					color = "auth.danger",
				}),
				ui.text(state.error_text, {
					key = "polkit-error-text",
					flex = 1,
					min_width = 0,
					color = "auth.danger",
					font_size = 12,
					wrap = true,
				}),
			})
		)
	end

	table.insert(
		body_children,
		ui.col({
			key = "polkit-password-section",
			width = inner_width,
			gap = 8,
		}, password_section_children)
	)

	local footer = build_footer(state, is_drive, promptless, card_width, field_radius)

	return ui.col({
		key = "kylver-polkit-modal",
		width = card_width,
		bg = "auth.surface",
		gap = 0,
	}, {
		build_header_band(
			state,
			is_drive,
			card_width,
			inner_width,
			font_scale,
			keycap_radius,
			field_radius,
			has_details
		),
		ui.box({ key = "polkit-header-sep", width = card_width, height = 1, bg = "auth.divider" }),
		ui.col({
			key = "polkit-body",
			width = card_width,
			bg = "auth.surface",
			padding = { h = 20, v = 16 },
			gap = 14,
		}, body_children),
		ui.box({ key = "polkit-footer-sep", width = card_width, height = 1, bg = "auth.divider" }),
		footer,
	})
end

return M
