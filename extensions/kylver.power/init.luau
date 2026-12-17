--!strict
-- SPDX-License-Identifier: MIT

-- kylver.power
-- Battery indicator, 24h usage chart, hardware-gated charge limit controls,
-- power profile selector, and session power actions.

local Panel = require("panel")

type PowerState = Panel.PowerState

local EXT_ID = "kylver.power"
local PROFILE_ORDER = { "power-saver", "balanced", "performance" }
local DEFAULT_CHARGE_LIMIT_MIN = 50
local DEFAULT_CHARGE_LIMIT_MAX = 95
local DEFAULT_CHARGE_LIMIT_PERCENT = 80

local M = {}

local function as_table(val: any): { [string]: any }
	if type(val) == "table" then
		return val
	end
	return {}
end

local function extract_error_message(ok: boolean, res: any, fallback: string): string?
	if not ok then
		local cleaned = string.gsub(tostring(res or ""), "^%s*", "")
		if cleaned ~= "" then
			return cleaned
		end
		return fallback
	end
	if type(res) == "table" and res.ok == false then
		if type(res.error) == "string" and res.error ~= "" then
			return res.error
		elseif type(res.message) == "string" and res.message ~= "" then
			return res.message
		end
		return fallback
	end
	return nil
end

local function apply_capabilities(state: PowerState, caps: any)
	if type(caps) ~= "table" then
		return
	end
	if type(caps.can_suspend) == "boolean" then
		state.capabilities.can_suspend = caps.can_suspend
	end
	if type(caps.can_reboot) == "boolean" then
		state.capabilities.can_reboot = caps.can_reboot
	end
	if type(caps.can_poweroff) == "boolean" then
		state.capabilities.can_poweroff = caps.can_poweroff
	end
end

local function normalize_session_action(raw: any): SessionPowerAction?
	if type(raw) ~= "string" then
		return nil
	end
	local lower = string.lower(raw)
	if lower == "lock" then
		return "lock"
	elseif lower == "suspend" then
		return "suspend"
	elseif lower == "logout" then
		return "logout"
	elseif lower == "reboot" then
		return "reboot"
	elseif lower == "shutdown" then
		return "shutdown"
	end
	return nil
end

local function is_session_action_allowed(state: PowerState, action: SessionPowerAction): boolean
	if action == "suspend" then
		return state.capabilities.can_suspend == true
	elseif action == "reboot" then
		return state.capabilities.can_reboot == true
	elseif action == "shutdown" then
		return state.capabilities.can_poweroff == true
	end
	return true
end

local function apply_charge_limit_snapshot(state: PowerState, cl: any)
	if type(cl) ~= "table" then
		return
	end
	if cl.supported ~= nil then
		state.charge_limit_supported = cl.supported == true
	end
	if type(cl.writable) == "boolean" then
		state.charge_limit_writable = cl.writable
	elseif cl.supported == false then
		state.charge_limit_writable = false
	elseif cl.supported == true then
		state.charge_limit_writable = true
	end
	if cl.enabled ~= nil then
		state.charge_limit_enabled = cl.enabled == true
	end
	if type(cl.min_percent) == "number" and cl.min_percent > 0 then
		state.charge_limit_min_percent = math.clamp(math.floor(cl.min_percent + 0.5), 1, 100)
	end
	if type(cl.max_percent) == "number" and cl.max_percent > 0 then
		state.charge_limit_max_percent =
			math.clamp(math.floor(cl.max_percent + 0.5), state.charge_limit_min_percent, 100)
	end
	if type(cl.percent) == "number" and cl.percent > 0 then
		state.charge_limit_percent = math.clamp(
			math.floor(cl.percent + 0.5),
			state.charge_limit_min_percent,
			state.charge_limit_max_percent
		)
	end
	if cl.top_up_active ~= nil then
		state.top_up_once = cl.top_up_active == true
	end
	if type(cl.device) == "string" and cl.device ~= "" then
		state.charge_limit_device = cl.device
	elseif cl.supported == false then
		state.charge_limit_device = nil
	end
end

local function apply_power_snapshot(state: PowerState, snap: any)
	if type(snap) ~= "table" then
		return
	end
	if snap.available ~= nil then
		state.available = snap.available == true
	end
	if snap.on_battery ~= nil then
		state.on_battery = snap.on_battery == true
	end

	local b = if type(snap.battery) == "table" then snap.battery else snap
	if b.is_present ~= nil then
		state.battery.is_present = b.is_present == true
	end
	if type(b.percentage) == "number" then
		state.battery.percentage = b.percentage
	end
	if type(b.state) == "string" then
		state.battery.state = string.lower(b.state)
		if
			state.battery.state == "fully-charged"
			or state.battery.state == "discharging"
			or state.battery.state == "pending-discharge"
			or state.battery.state == "empty"
		then
			state.top_up_once = false
		end
	end
	if type(b.time_to_empty) == "number" then
		state.battery.time_to_empty = b.time_to_empty
	end
	if type(b.time_to_full) == "number" then
		state.battery.time_to_full = b.time_to_full
	end
	if type(b.energy) == "number" then
		state.battery.energy = b.energy
	end
	if type(b.energy_rate) == "number" then
		state.battery.energy_rate = b.energy_rate
	end
	if type(b.energy_full) == "number" then
		state.battery.energy_full = b.energy_full
	end
	if type(b.energy_full_design) == "number" then
		state.battery.energy_full_design = b.energy_full_design
	end
	if type(b.capacity) == "number" then
		state.battery.capacity = b.capacity
	end

	if type(snap.charge_limit) == "table" then
		apply_charge_limit_snapshot(state, snap.charge_limit)
	else
		if snap.charge_limit_supported ~= nil then
			state.charge_limit_supported = snap.charge_limit_supported == true
			if not state.charge_limit_supported then
				state.charge_limit_writable = false
			elseif type(snap.charge_limit_writable) == "boolean" then
				state.charge_limit_writable = snap.charge_limit_writable
			else
				state.charge_limit_writable = true
			end
		elseif snap.charge_limit_enabled == true then
			-- Backwards-compatible fallback for legacy mocks that only expose
			-- top-level charge_limit_enabled/charge_limit_percent fields.
			state.charge_limit_supported = true
			if type(snap.charge_limit_writable) == "boolean" then
				state.charge_limit_writable = snap.charge_limit_writable
			else
				state.charge_limit_writable = true
			end
		end
		if snap.charge_limit_enabled ~= nil then
			state.charge_limit_enabled = snap.charge_limit_enabled == true
		end
		if type(snap.charge_limit_percent) == "number" and snap.charge_limit_percent > 0 then
			state.charge_limit_percent = math.clamp(
				math.floor(snap.charge_limit_percent + 0.5),
				state.charge_limit_min_percent,
				state.charge_limit_max_percent
			)
		end
		if snap.top_up_active ~= nil then
			state.top_up_once = snap.top_up_active == true
		end
	end

	if type(snap.usage_24h) == "table" and #snap.usage_24h > 0 then
		state.usage_24h = snap.usage_24h
	end
	if type(snap.power_profiles) == "table" then
		if snap.power_profiles.available ~= nil then
			state.profiles_available = snap.power_profiles.available == true
		end
		if type(snap.power_profiles.active_profile) == "string" and snap.power_profiles.active_profile ~= "" then
			state.active_profile = snap.power_profiles.active_profile
		end
		if type(snap.power_profiles.profiles) == "table" then
			state.profiles = snap.power_profiles.profiles
		end
	end
	if type(snap.capabilities) == "table" then
		apply_capabilities(state, snap.capabilities)
	end
end

local function refresh_capabilities(state: PowerState)
	local ok_caps, caps = pcall(shell.power.capabilities)
	if ok_caps and type(caps) == "table" then
		apply_capabilities(state, caps)
	end
end

local function refresh_power(state: PowerState)
	local ok_state, snap = pcall(shell.power.state)
	if ok_state and type(snap) == "table" then
		apply_power_snapshot(state, snap)
	end

	local ok_act, active = pcall(shell.power.active_profile)
	if ok_act and type(active) == "string" and active ~= "" then
		state.active_profile = active
		state.profiles_available = true
	end

	local ok_list, list = pcall(shell.power.profiles)
	if ok_list and type(list) == "table" then
		if #list > 0 then
			state.profiles = list
			state.profiles_available = true
		elseif not state.profiles_available then
			state.profiles = {}
		end
	end

	refresh_capabilities(state)
end

local function sync_toggle_panel(state: PowerState, monitor: string?)
	local ok_t, res = pcall(shell.ui.toggle_panel, EXT_ID, monitor)
	local next_open = not state.panel_open
	if ok_t and type(res) == "table" then
		local res_tbl = as_table(res)
		if type(res_tbl.visible) == "boolean" then
			next_open = res_tbl.visible
		end
	end
	if next_open then
		state.status_message = nil
		state.panel_open = true
		state.panel_open_by_monitor[monitor or "primary"] = true
		refresh_power(state)
	else
		state.panel_open = false
		state.panel_open_by_monitor = {}
	end
end

local function set_profile(state: PowerState, profile: string)
	if profile == "" then
		return
	end
	local ok, res = pcall(shell.power.set_profile, profile)
	local err_msg = extract_error_message(ok, res, "Failed to change power profile")
	if err_msg ~= nil then
		state.status_message = err_msg
		return
	end
	state.status_message = nil
	state.active_profile = profile
end

local function apply_charge_limit_change(state: PowerState, enabled: boolean, percent: number): boolean
	if not state.charge_limit_supported or not state.charge_limit_writable then
		return false
	end
	local clamped = math.clamp(
		math.floor(percent + 0.5),
		state.charge_limit_min_percent,
		state.charge_limit_max_percent
	)
	local ok, res = pcall(shell.power.set_charge_limit, enabled, clamped)
	local err_msg = extract_error_message(ok, res, "Failed to update battery charge limit")
	if err_msg ~= nil then
		state.status_message = err_msg
		return false
	end
	state.status_message = nil
	state.charge_limit_enabled = enabled
	state.charge_limit_percent = clamped
	if not enabled then
		state.top_up_once = false
	end
	if type(res) == "table" then
		local res_tbl = as_table(res)
		if type(res_tbl.charge_limit) == "table" then
			apply_charge_limit_snapshot(state, res_tbl.charge_limit)
		else
			apply_charge_limit_snapshot(state, res_tbl)
		end
	end
	return true
end

local function apply_top_up_change(state: PowerState, desired: boolean): boolean
	if not state.charge_limit_supported or not state.charge_limit_writable then
		return false
	end
	if desired and not state.charge_limit_enabled then
		return false
	end
	local ok: boolean
	local res: any
	local fallback: string
	if desired then
		ok, res = pcall(shell.power.top_up_once)
		fallback = "Failed to start one-time 100% top-up"
	else
		ok, res = pcall(shell.power.cancel_top_up)
		fallback = "Failed to cancel one-time 100% top-up"
	end
	local err_msg = extract_error_message(ok, res, fallback)
	if err_msg ~= nil then
		state.status_message = err_msg
		return false
	end
	state.status_message = nil
	state.top_up_once = desired
	if type(res) == "table" then
		local res_tbl = as_table(res)
		if type(res_tbl.charge_limit) == "table" then
			apply_charge_limit_snapshot(state, res_tbl.charge_limit)
		else
			apply_charge_limit_snapshot(state, res_tbl)
		end
	end
	return true
end

function M.init(ctx: InitCtx): PowerState
	local cfg = ctx.config or {}
	local state: PowerState = {
		config = cfg,
		show_percentage = cfg.show_percentage ~= false,
		available = false,
		on_battery = false,
		battery = {
			is_present = false,
			percentage = 0,
			state = "unknown",
			time_to_empty = 0,
			time_to_full = 0,
			energy = 0,
			energy_rate = 0,
			energy_full = 0,
			energy_full_design = 0,
			capacity = 100,
		},
		profiles_available = false,
		active_profile = "balanced",
		profiles = {},
		charge_limit_supported = false,
		charge_limit_writable = false,
		charge_limit_enabled = false,
		charge_limit_percent = DEFAULT_CHARGE_LIMIT_PERCENT,
		charge_limit_min_percent = DEFAULT_CHARGE_LIMIT_MIN,
		charge_limit_max_percent = DEFAULT_CHARGE_LIMIT_MAX,
		charge_limit_device = nil,
		top_up_once = false,
		status_message = nil,
		usage_24h = {},
		hovered_bucket_idx = nil,
		capabilities = {
			can_suspend = true,
			can_reboot = true,
			can_poweroff = true,
		},
		panel_open = false,
		panel_open_by_monitor = {},
	}

	pcall(shell.power.on_change, nil)
	pcall(shell.ipc.register, EXT_ID, nil)
	refresh_power(state)
	return state
end

function M.render_bar(state: PowerState, monitor_ctx: MonitorCtx): ViewNode?
	local mon = if type(monitor_ctx.monitor_name) == "string" and monitor_ctx.monitor_name ~= ""
		then monitor_ctx.monitor_name
		else "primary"
	local was_open = state.panel_open
	local mon_open = monitor_ctx.panel_open == true
	state.panel_open_by_monitor[mon] = mon_open
	local any_open = false
	for _, open in pairs(state.panel_open_by_monitor) do
		if open then
			any_open = true
			break
		end
	end
	state.panel_open = any_open
	if any_open and not was_open then
		state.status_message = nil
		refresh_capabilities(state)
	end

	local tooltip = Panel.bar_tooltip(state)
	local power_label = "Power & Session: " .. tooltip
	if not state.battery.is_present then
		local has_profiles = state.profiles_available and #state.profiles > 0
		local glyph = if has_profiles then Panel.profile_glyph(state.active_profile) else "󰐥"
		local bar_w: number? = if monitor_ctx.vertical == true
			then (if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
				then monitor_ctx.bar_thickness
				else 32)
			else nil
		return ui.bar_icon_button({
			key = "power_bar_btn",
			a11y_label = if has_profiles then power_label else tooltip,
			glyph = glyph,
			slot = "icon",
			width = bar_w,
			active = mon_open,
			tooltip = tooltip,
			on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
		})
	end

	local pct = math.clamp(state.battery.percentage or 0, 0, 100)
	local rounded = math.floor(pct + 0.5)
	local low = (state.battery.state == "discharging" and pct <= 10)
	local label: string? = if state.show_percentage then string.format("%d%%", rounded) else nil

	if monitor_ctx.vertical == true then
		local fg_color: string? = if low then "urgent" elseif mon_open then "accent" else nil
		local bar_w = if type(monitor_ctx.bar_thickness) == "number" and monitor_ctx.bar_thickness > 0
			then monitor_ctx.bar_thickness
			else 32
		local col_children: { ViewNode } = {
			ui.icon({
				glyph = Panel.battery_glyph(state.battery),
				size = 13,
				color = fg_color,
			}),
		}
		if label ~= nil then
			table.insert(
				col_children,
				ui.text(label, {
					font_size = 9.5,
					font_weight = "medium",
					color = fg_color or "bar.fg",
				})
			)
		end
		return ui.col({
			key = "power_bar_btn",
			a11y_label = power_label,
			width = bar_w,
			align = "center",
			justify = "center",
			gap = 1,
			padding = { v = 4, h = 2 },
			radius = 6,
			bg = if mon_open then "accent.bg" else nil,
			hover_bg = "hover",
			tooltip = tooltip,
			on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
			on_secondary_press = "toggle_show_percentage",
		}, col_children)
	end

	return ui.bar_icon_button({
		key = "power_bar_btn",
		a11y_label = power_label,
		glyph = Panel.battery_glyph(state.battery),
		label = label,
		slot = "icon",
		active = mon_open,
		color = if low then "urgent" else nil,
		tooltip = tooltip,
		on_press = ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name }),
		on_secondary_press = "toggle_show_percentage",
	})
end

function M.render_panel(state: PowerState, panel_ctx: PanelCtx): ViewNode
	refresh_capabilities(state)
	return Panel.render(state, panel_ctx)
end

function M.on_action(state: PowerState, action_id: string, payload: JsonValue)
	local p = as_table(payload)

	if action_id == "toggle_panel" then
		local monitor: string? = if type(p.monitor) == "string" and p.monitor ~= "" then p.monitor else nil
		sync_toggle_panel(state, monitor)
	elseif action_id == "toggle_show_percentage" then
		state.show_percentage = not state.show_percentage
		local ok, updated = pcall(shell.config.update_self, { show_percentage = state.show_percentage })
		if ok and type(updated) == "table" then
			state.config = updated
		end
	elseif action_id == "toggle_charge_limit" then
		local next_enabled = not state.charge_limit_enabled
		if type(payload) == "boolean" then
			next_enabled = payload
		elseif type(p.checked) == "boolean" then
			next_enabled = p.checked
		end
		local pct = if type(p.percent) == "number" then p.percent else state.charge_limit_percent
		apply_charge_limit_change(state, next_enabled, pct)
	elseif action_id == "set_charge_limit_percent" then
		local raw_pct: any = if type(payload) == "table" then (p.value or p.selected or p.percent) else payload
		local pct = tonumber(raw_pct)
		if pct ~= nil then
			apply_charge_limit_change(state, true, pct)
		end
	elseif action_id == "top_up_once" then
		local desired = not state.top_up_once
		if type(payload) == "boolean" then
			desired = payload
		elseif type(p.checked) == "boolean" then
			desired = p.checked
		end
		apply_top_up_change(state, desired)
	elseif action_id == "set_power_profile" then
		local prof = if type(payload) == "table" then (p.value or p.selected or p.profile) else payload
		if type(prof) == "string" and prof ~= "" then
			set_profile(state, prof)
		end
	elseif action_id == "session_action" then
		local raw_action: any = if type(payload) == "table" then (p.action or p.value) else payload
		local action = normalize_session_action(raw_action)
		if action ~= nil and is_session_action_allowed(state, action) then
			state.panel_open = false
			state.panel_open_by_monitor = {}
			pcall(shell.ui.close_panel, EXT_ID)
			pcall(shell.power.session_action, action, false)
		end
	elseif action_id == "chart_hover" then
		if type(p.index) == "number" then
			state.hovered_bucket_idx = p.index
		else
			state.hovered_bucket_idx = nil
		end
	elseif action_id == "panel_key" or action_id == "key" then
		local key = if type(payload) == "table" then tostring(p.key or "") else tostring(payload or "")
		if key == "Escape" then
			state.panel_open = false
			state.panel_open_by_monitor = {}
			pcall(shell.ui.close_panel, EXT_ID)
		elseif state.profiles_available or #state.profiles > 0 then
			local list = if #state.profiles > 0 then state.profiles else PROFILE_ORDER
			if key == "h" or key == "Left" then
				local idx = 1
				for i, prof in ipairs(list) do
					if prof == state.active_profile then
						idx = i
						break
					end
				end
				set_profile(state, list[if idx <= 1 then #list else idx - 1])
			elseif key == "l" or key == "Right" then
				local idx = 1
				for i, prof in ipairs(list) do
					if prof == state.active_profile then
						idx = i
						break
					end
				end
				set_profile(state, list[if idx >= #list then 1 else idx + 1])
			elseif key == "1" then
				set_profile(state, "power-saver")
			elseif key == "2" then
				set_profile(state, "balanced")
			elseif key == "3" then
				set_profile(state, "performance")
			end
		end
	end
end

function M.on_event(state: PowerState, topic: string, payload: JsonValue): boolean?
	if string.sub(topic, 1, 5) == "power" then
		if type(payload) == "table" then
			apply_power_snapshot(state, payload)
		else
			refresh_power(state)
		end
		return true
	end
	return false
end

function M.on_ipc(state: PowerState, action: string, args: { JsonValue }): JsonValue
	if action == "status" then
		return {
			is_present = state.battery.is_present,
			percentage = state.battery.percentage,
			state = state.battery.state,
			on_battery = state.on_battery,
			active_profile = state.active_profile,
			charge_limit_supported = state.charge_limit_supported,
			charge_limit_writable = state.charge_limit_writable,
			charge_limit_enabled = state.charge_limit_enabled,
			charge_limit_percent = state.charge_limit_percent,
			top_up_active = state.top_up_once,
			status_message = state.status_message,
			show_percentage = state.show_percentage,
		}
	elseif action == "toggle" then
		sync_toggle_panel(state, nil)
		return { open = state.panel_open }
	elseif action == "profile" then
		local arg1 = args[1]
		if type(arg1) == "string" then
			set_profile(state, arg1)
			return { active_profile = state.active_profile }
		end
	elseif action == "charge_limit" then
		if not state.charge_limit_supported or not state.charge_limit_writable then
			return {
				ok = false,
				error = if not state.charge_limit_supported
					then "charge limit is not supported by this hardware"
					else "charge limit is read-only; configure udev permissions to edit",
			}
		end
		local arg1 = args[1]
		local arg2 = args[2]
		local enabled = if type(arg1) == "boolean" then arg1 else not state.charge_limit_enabled
		local pct = if type(arg2) == "number" then arg2 else state.charge_limit_percent
		local ok = apply_charge_limit_change(state, enabled, pct)
		return {
			ok = ok,
			error = state.status_message,
			charge_limit_enabled = state.charge_limit_enabled,
			charge_limit_percent = state.charge_limit_percent,
		}
	end
	return { ok = false, error = "unknown action: " .. tostring(action) }
end

function M.on_config_changed(state: PowerState, new_config: JsonObject)
	state.config = new_config or {}
	state.show_percentage = state.config.show_percentage ~= false
end

return M
