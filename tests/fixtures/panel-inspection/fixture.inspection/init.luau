--!strict
-- SPDX-License-Identifier: MIT

local M = {}

function M.init()
	return {}
end

function M.render_bar(): ViewNode
	return ui.row({ width = 540, align = "center", gap = 4 }, {
		ui.button({ key = "private-button-key", label = "Check panel", on_press = "check" }),
		ui.text_field({
			key = "private-plain-key",
			a11y_label = "private-plain-label",
			width = 180,
			value = "fixture-plain",
			on_change = "edit",
		}),
		ui.text_field({
			key = "private-secret-key",
			a11y_label = "private-secret-label",
			width = 180,
			value = "fixture-secret",
			secret = true,
			on_change = "edit",
		}),
	})
end

function M.on_action() end

return M
