--!strict
-- SPDX-License-Identifier: MIT

-- kylver.theme-picker/confirm.luau
-- Compact inline delete confirmation dialog (340px, pop spring) rendered only
-- when the user presses Delete on a deletable custom user theme.

local Card = require("./card")

type ThemeEntry = Card.ThemeEntry

local Confirm = {}

local function resolve_radius(corner_radius: number, max_radius: number): number
	if corner_radius <= 0 then
		return 0
	end
	return math.min(corner_radius, max_radius)
end

function Confirm.render(target: ThemeEntry, choice: string, modal_ctx: any): ViewNode
	local corner_radius: number = if type(modal_ctx) == "table" and type(modal_ctx.corner_radius) == "number"
		then modal_ctx.corner_radius
		else 12
	local reduce_motion: boolean = type(modal_ctx) == "table" and modal_ctx.reduce_motion == true
	local card_radius = resolve_radius(corner_radius, 12)

	local panel_motion: SpringSpec = if reduce_motion then "none" else "pop"
	local panel_transition: TransitionSpec? = if reduce_motion
		then nil
		else {
			opacity = 0.0,
			scale = 0.92,
			enter_spring = "pop",
			exit_spring = "snap",
		}

	local cancel_variant: ButtonVariant = if choice == "cancel" then "primary" else "ghost"

	return ui.col({
		key = "theme-delete-confirm",
		width = 340,
		padding = { v = 20, h = 24 },
		gap = 16,
		align = "center",
		justify = "center",
		bg = "surface.base",
		backdrop_blur = 14,
		radius = card_radius,
		surface_effects = "panel",
		z_index = 200,
		motion = panel_motion,
		transition = panel_transition,
	}, {
		ui.text(string.format('Remove "%s"?', target.name), {
			key = "theme-delete-title",
			font_size = 15,
			font_weight = "semibold",
			color = "text.strong",
			align = "center",
			wrap = true,
		}),
		ui.row({
			key = "theme-delete-actions",
			gap = 10,
			align = "center",
			justify = "center",
		}, {
			ui.button({
				key = "theme-delete-cancel",
				label = "Cancel",
				variant = cancel_variant,
				active = choice == "cancel",
				on_press = "confirm_delete_cancel",
			}),
			ui.button({
				key = "theme-delete-apply",
				label = "Delete",
				variant = "danger",
				active = choice == "delete",
				on_press = "confirm_delete_apply",
			}),
		}),
	})
end

return Confirm
