--!strict
-- SPDX-License-Identifier: MIT

export type ConfirmFocus = "confirm" | "cancel"
export type ConfirmKeyOutcome = "handled" | "confirm" | "cancel" | "unhandled"
export type ConfirmSessionAction = "" | "lock" | "logout" | "suspend" | "reboot" | "shutdown"

export type ConfirmActionMeta = {
	icon: string,
	title: string,
	detail: string,
	secondary: string,
	confirm_label: string,
}

export type ConfirmState = {
	session_action: ConfirmSessionAction,
	icon: string,
	title: string,
	detail: string,
	secondary: string,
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

local function resolve_width(base_width: number, modal_ctx: any): number
	if type(modal_ctx) == "table" and type(modal_ctx.monitor_width) == "number" and modal_ctx.monitor_width > 0 then
		local usable = math.max(240, math.floor(modal_ctx.monitor_width * 0.90) - 30)
		return math.min(base_width, usable)
	end
	return base_width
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
			icon = "power",
			title = "Shut Down System?",
			detail = "All open applications will close and the system will power off.",
			secondary = "Unsaved changes may be lost.",
			confirm_label = "Shut Down",
		}
	elseif action == "reboot" then
		return {
			icon = "refresh",
			title = "Reboot System?",
			detail = "All open applications will close and the system will restart.",
			secondary = "Unsaved changes may be lost.",
			confirm_label = "Reboot",
		}
	elseif action == "logout" then
		return {
			icon = "log-out",
			title = "Log Out of Kylver?",
			detail = "Your active Wayland session and open applications will be closed.",
			secondary = "Unsaved changes may be lost.",
			confirm_label = "Log Out",
		}
	elseif action == "suspend" then
		return {
			icon = "moon",
			title = "Suspend System?",
			detail = "The system will enter low-power sleep mode.",
			secondary = "",
			confirm_label = "Suspend",
		}
	elseif action == "lock" then
		return {
			icon = "lock",
			title = "Lock Session?",
			detail = "Lock the current session.",
			secondary = "",
			confirm_label = "Lock",
		}
	end
	return {
		icon = "warning",
		title = "Confirm Action?",
		detail = "Are you sure you want to continue?",
		secondary = "",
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
		secondary = meta.secondary,
		confirm_label = meta.confirm_label,
		cancel_label = "Cancel",
		focus = "cancel",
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
	local secondary = if type(tbl.secondary) == "string"
		then trim(tbl.secondary)
		elseif type(tbl.warning) == "string" then trim(tbl.warning)
		else meta.secondary
	local confirm_label = if type(tbl.confirm_label) == "string" and trim(tbl.confirm_label) ~= ""
		then trim(tbl.confirm_label)
		elseif type(tbl.confirmLabel) == "string" and trim(tbl.confirmLabel) ~= "" then trim(tbl.confirmLabel)
		else meta.confirm_label
	local cancel_label = if type(tbl.cancel_label) == "string" and trim(tbl.cancel_label) ~= ""
		then trim(tbl.cancel_label)
		elseif type(tbl.cancelLabel) == "string" and trim(tbl.cancelLabel) ~= "" then trim(tbl.cancelLabel)
		else "Cancel"

	local raw_focus = tbl.default_focus or tbl.defaultFocus
	local focus: ConfirmFocus = "cancel"
	if type(raw_focus) == "string" and string.lower(trim(raw_focus)) == "confirm" then
		focus = "confirm"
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
		secondary = secondary,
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

local function focus_ring_wrap(key: string, focused: boolean, ring_radius: number, button: ViewNode): ViewNode
	return ui.box({
		key = key,
		border_color = if focused then "border.focus" else "transparent",
		border_width = 2,
		padding = 4,
		margin = { top = -4, right = -4, bottom = -4, left = -4 },
		radius = ring_radius,
	}, { button })
end

local function render_keycap_hint(keycap_radius: number, cancel_label: string): ViewNode
	return ui.row({
		key = "menu-confirm-hint",
		align = "center",
		gap = 6,
	}, {
		ui.box({
			key = "menu-confirm-hint-keycap",
			bg = "surface.base",
			border_color = "text.muted",
			border_width = 1,
			radius = keycap_radius,
			padding = { v = 3, h = 7 },
		}, {
			ui.text("Esc", {
				color = "text.strong",
				font_size = 11,
				font_weight = "medium",
			}),
		}),
		ui.text(cancel_label, {
			color = "text.muted",
			font_size = 11,
		}),
	})
end

function Confirm.render(confirm: ConfirmState, modal_ctx: any, width_override: number?): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = type(modal_ctx) == "table" and modal_ctx.reduce_motion == true
	local card_radius = resolve_radius(corner_radius, 12)
	local button_radius = resolve_radius(corner_radius, 6)
	local ring_radius = resolve_radius(corner_radius, 9)
	local keycap_radius = resolve_radius(corner_radius, 4)

	local base_width = if type(width_override) == "number" and width_override >= 240
		then math.floor(width_override)
		else 440
	local card_width = resolve_width(base_width, modal_ctx)
	local narrow = card_width < 340

	local is_destructive = confirm.session_action == "shutdown"
		or confirm.session_action == "reboot"
		or confirm.session_action == "logout"
		or confirm.session_action == ""

	local header = ui.row({
		key = "menu-confirm-header",
		align = "center",
		gap = 8,
	}, {
		ui.icon({
			key = "menu-confirm-icon",
			name = confirm.icon,
			size = 16,
			color = "text.strong",
		}),
		ui.text(confirm.title, {
			key = "menu-confirm-title",
			font_size = 15,
			font_weight = "semibold",
			color = "text.strong",
			flex = 1,
			wrap = true,
		}),
	})

	local body_children: { ViewNode } = {}
	if confirm.detail ~= "" then
		table.insert(
			body_children,
			ui.text(confirm.detail, {
				key = "menu-confirm-detail",
				font_size = 13,
				color = "text.base",
				wrap = true,
			})
		)
	end
	if confirm.secondary ~= "" then
		table.insert(
			body_children,
			ui.text(confirm.secondary, {
				key = "menu-confirm-secondary",
				font_size = 13,
				color = "text.muted",
				wrap = true,
			})
		)
	end
	if confirm.countdown_remaining > 0 then
		table.insert(
			body_children,
			ui.text(string.format("Proceeding automatically in %ds...", confirm.countdown_remaining), {
				key = "menu-confirm-countdown",
				font_size = 12,
				font_weight = "medium",
				color = "warning",
				wrap = true,
			})
		)
	end

	local cancel_btn = focus_ring_wrap(
		"menu-confirm-cancel-ring",
		confirm.focus == "cancel",
		ring_radius,
		ui.button({
			key = "menu-confirm-cancel",
			label = confirm.cancel_label,
			variant = "default",
			bg = "surface.base",
			color = "text.strong",
			border_color = if confirm.focus == "cancel" then "text.base" else "text.muted",
			border_width = 1,
			radius = button_radius,
			on_press = "confirm_cancel",
		})
	)

	local apply_variant: ButtonVariant = if is_destructive then "danger" else "primary"
	local apply_btn = focus_ring_wrap(
		"menu-confirm-apply-ring",
		confirm.focus == "confirm",
		ring_radius,
		ui.button({
			key = "menu-confirm-apply",
			label = confirm.confirm_label,
			icon = confirm.icon,
			variant = apply_variant,
			bg = if is_destructive then "danger.bg" else "accent",
			color = if is_destructive then "text.strong" else "text.inverse",
			border_color = if is_destructive then "border.danger" else "accent",
			border_width = 1,
			radius = button_radius,
			on_press = "confirm_apply",
		})
	)

	local actions = ui.row({
		key = "menu-confirm-actions",
		gap = 12,
		align = "center",
	}, { cancel_btn, apply_btn })

	local children: { ViewNode } = { header }
	if #body_children > 0 then
		table.insert(
			children,
			ui.col({
				key = "menu-confirm-body",
				gap = 10,
			}, body_children)
		)
	end

	if narrow then
		table.insert(
			children,
			ui.col({
				key = "menu-confirm-footer",
				gap = 12,
				padding = { top = 8 },
			}, {
				ui.row({
					key = "menu-confirm-actions-wrap",
					justify = "end",
					align = "center",
				}, { actions }),
				render_keycap_hint(keycap_radius, confirm.cancel_label),
			})
		)
	else
		table.insert(
			children,
			ui.row({
				key = "menu-confirm-footer",
				align = "center",
				justify = "space-between",
				gap = 8,
				padding = { top = 8 },
			}, {
				render_keycap_hint(keycap_radius, confirm.cancel_label),
				actions,
			})
		)
	end

	local transition_spec: TransitionSpec? = if reduce_motion
		then nil
		else {
			opacity = 0.0,
			scale = 0.92,
			enter_spring = "pop",
			exit_spring = "snap",
		}
	local motion_spec: SpringSpec = if reduce_motion then "none" else "pop"

	return ui.col({
		key = "menu-dialog-confirm",
		width = card_width,
		padding = 4,
		gap = 20,
		radius = card_radius,
		motion = motion_spec,
		transition = transition_spec,
	}, children)
end

return Confirm
