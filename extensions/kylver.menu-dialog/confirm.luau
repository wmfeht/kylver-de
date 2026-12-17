--!strict
-- SPDX-License-Identifier: MIT

-- kylver.menu-dialog/confirm.luau
-- Compact framed confirmation dialog for destructive session actions and generic confirmations.

export type ConfirmFocus = "confirm" | "cancel"
export type ConfirmKeyOutcome = "handled" | "confirm" | "cancel" | "unhandled"
export type ConfirmSessionAction = "" | "lock" | "logout" | "suspend" | "reboot" | "shutdown"

export type ConfirmActionMeta = {
	icon: string,
	title: string,
	detail: string,
	confirm_label: string,
}

export type ConfirmState = {
	session_action: ConfirmSessionAction,
	icon: string,
	title: string,
	detail: string,
	confirm_label: string,
	cancel_label: string,
	focus: ConfirmFocus,
	countdown_secs: number,
	countdown_remaining: number,
	timer_id: string?,
	timer_gen: number,
}

local Confirm = {}

local function trim(s: string): string
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

local function normalize_session_action(raw: any): ConfirmSessionAction
	if type(raw) ~= "string" then
		return ""
	end
	local norm = string.lower(trim(raw))
	if norm == "shutdown" or norm == "poweroff" or norm == "power-off" or norm == "power_off" then
		return "shutdown"
	elseif norm == "reboot" or norm == "restart" then
		return "reboot"
	elseif norm == "logout" or norm == "log-out" or norm == "log_out" or norm == "exit" then
		return "logout"
	elseif norm == "suspend" or norm == "sleep" then
		return "suspend"
	elseif norm == "lock" then
		return "lock"
	end
	return ""
end

function Confirm.metadata_for_action(action: ConfirmSessionAction): ConfirmActionMeta
	if action == "shutdown" then
		return {
			icon = "󰐥",
			title = "Shut Down System?",
			detail = "All open applications will be closed and the system will power off.",
			confirm_label = "Shut Down",
		}
	elseif action == "reboot" then
		return {
			icon = "󰜉",
			title = "Reboot System?",
			detail = "All open applications will be closed and the system will restart.",
			confirm_label = "Reboot",
		}
	elseif action == "logout" then
		return {
			icon = "󰍃",
			title = "Log Out of Kylver?",
			detail = "Your active Wayland session and open applications will be closed.",
			confirm_label = "Log Out",
		}
	elseif action == "suspend" then
		return {
			icon = "󰤄",
			title = "Suspend System?",
			detail = "The system will enter low-power sleep mode.",
			confirm_label = "Suspend",
		}
	elseif action == "lock" then
		return {
			icon = "󰌾",
			title = "Lock Session?",
			detail = "Lock the current session.",
			confirm_label = "Lock",
		}
	end
	return {
		icon = "󰀪",
		title = "Confirm Action?",
		detail = "Are you sure you want to continue?",
		confirm_label = "Confirm",
	}
end

function Confirm.default_state(): ConfirmState
	local meta = Confirm.metadata_for_action("")
	return {
		session_action = "",
		icon = meta.icon,
		title = meta.title,
		detail = meta.detail,
		confirm_label = meta.confirm_label,
		cancel_label = "Cancel",
		focus = "confirm",
		countdown_secs = 0,
		countdown_remaining = 0,
		timer_id = nil,
		timer_gen = 0,
	}
end

function Confirm.from_args(tbl: { [string]: any }, fallback_action: string?, prev_gen: number?): ConfirmState
	local action = normalize_session_action(tbl.session_action or tbl.sessionAction or tbl.action or fallback_action)
	local meta = Confirm.metadata_for_action(action)

	local icon = if type(tbl.icon) == "string" and trim(tbl.icon) ~= "" then trim(tbl.icon) else meta.icon
	local title = if type(tbl.title) == "string" and trim(tbl.title) ~= ""
		then trim(tbl.title)
		elseif type(tbl.prompt) == "string" and trim(tbl.prompt) ~= "" then trim(tbl.prompt)
		else meta.title
	local detail = if type(tbl.detail) == "string"
		then trim(tbl.detail)
		elseif type(tbl.message) == "string" then trim(tbl.message)
		else meta.detail
	local confirm_label = if type(tbl.confirm_label) == "string" and trim(tbl.confirm_label) ~= ""
		then trim(tbl.confirm_label)
		elseif type(tbl.confirmLabel) == "string" and trim(tbl.confirmLabel) ~= "" then trim(tbl.confirmLabel)
		else meta.confirm_label
	local cancel_label = if type(tbl.cancel_label) == "string" and trim(tbl.cancel_label) ~= ""
		then trim(tbl.cancel_label)
		elseif type(tbl.cancelLabel) == "string" and trim(tbl.cancelLabel) ~= "" then trim(tbl.cancelLabel)
		else "Cancel"

	local raw_focus = tbl.default_focus or tbl.defaultFocus
	local focus: ConfirmFocus = "confirm"
	if type(raw_focus) == "string" and string.lower(trim(raw_focus)) == "cancel" then
		focus = "cancel"
	end

	local raw_countdown = tbl.countdown_secs or tbl.countdownSecs or tbl.countdown
	local countdown_secs = 0
	if type(raw_countdown) == "number" and raw_countdown == raw_countdown and raw_countdown > 0 and raw_countdown < math.huge then
		countdown_secs = math.floor(raw_countdown)
	end

	return {
		session_action = action,
		icon = icon,
		title = title,
		detail = detail,
		confirm_label = confirm_label,
		cancel_label = cancel_label,
		focus = focus,
		countdown_secs = countdown_secs,
		countdown_remaining = countdown_secs,
		timer_id = nil,
		timer_gen = if type(prev_gen) == "number" then prev_gen else 0,
	}
end

function Confirm.on_key(confirm: ConfirmState, ev: any): ConfirmKeyOutcome
	if type(ev) ~= "table" then
		return "unhandled"
	end
	local key = if type(ev.key) == "string" then ev.key else ""

	if key == "Escape" or key == "Esc" then
		return "cancel"
	elseif
		key == "Left"
		or key == "ArrowLeft"
		or key == "Right"
		or key == "ArrowRight"
		or key == "h"
		or key == "H"
		or key == "l"
		or key == "L"
		or key == "Tab"
	then
		confirm.focus = if confirm.focus == "confirm" then "cancel" else "confirm"
		return "handled"
	elseif key == "Enter" or key == "Return" then
		if confirm.focus == "confirm" then
			return "confirm"
		end
		return "cancel"
	end

	return "unhandled"
end

function Confirm.render(confirm: ConfirmState, modal_ctx: any, width_override: number?): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = type(modal_ctx) == "table" and modal_ctx.reduce_motion == true
	local card_radius = resolve_radius(corner_radius, 12)
	local card_width = if type(width_override) == "number" and width_override >= 380 and width_override <= 420
		then math.floor(width_override)
		else 400

	local icon_color = if confirm.session_action == "lock" or confirm.session_action == "suspend"
		then "accent"
		else "danger"

	local children: { ViewNode } = {
		ui.text(confirm.icon, {
			key = "menu-confirm-icon",
			font_size = 28,
			color = icon_color,
			align = "center",
		}),
		ui.text(confirm.title, {
			key = "menu-confirm-title",
			font_size = 15,
			font_weight = "semibold",
			color = "text.strong",
			align = "center",
			wrap = true,
		}),
	}

	if confirm.detail ~= "" then
		table.insert(
			children,
			ui.text(confirm.detail, {
				key = "menu-confirm-detail",
				font_size = 13,
				color = "text.muted",
				align = "center",
				wrap = true,
			})
		)
	end

	if confirm.countdown_remaining > 0 then
		table.insert(
			children,
			ui.text(string.format("Proceeding automatically in %ds...", confirm.countdown_remaining), {
				key = "menu-confirm-countdown",
				font_size = 12,
				font_weight = "medium",
				color = "warning",
				align = "center",
			})
		)
	end

	local cancel_variant: ButtonVariant = if confirm.focus == "cancel" then "primary" else "ghost"

	table.insert(
		children,
		ui.row({
			key = "menu-confirm-actions",
			gap = 10,
			align = "center",
			justify = "center",
		}, {
			ui.button({
				key = "menu-confirm-cancel",
				label = confirm.cancel_label,
				variant = cancel_variant,
				active = confirm.focus == "cancel",
				on_press = "confirm_cancel",
			}),
			ui.button({
				key = "menu-confirm-apply",
				label = confirm.confirm_label,
				variant = "danger",
				active = confirm.focus == "confirm",
				on_press = "confirm_apply",
			}),
		})
	)

	table.insert(
		children,
		ui.text("←/→ or Tab switch · Enter execute · Esc cancel", {
			key = "menu-confirm-hint",
			font_size = 11,
			color = "text.muted",
			align = "center",
		})
	)

	local transition_spec: TransitionSpec? = nil
	if not reduce_motion then
		transition_spec = {
			opacity = 0.0,
			scale = 0.92,
			enter_spring = "pop",
			exit_spring = "snap",
		}
	end
	local motion_spec: SpringSpec = if reduce_motion then "none" else "pop"

	return ui.col({
		key = "menu-dialog-confirm",
		width = card_width,
		padding = { v = 20, h = 24 },
		gap = 16,
		align = "center",
		justify = "center",
		radius = card_radius,
		motion = motion_spec,
		transition = transition_spec,
	}, children)
end

return Confirm
