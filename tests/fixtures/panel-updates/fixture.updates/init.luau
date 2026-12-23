--!strict
-- SPDX-License-Identifier: MIT

local M = {}

type State = { tick: number }

function M.init(): State
	shell.timer.every_ms(1000, "fixture.tick", nil)
	return { tick = 0 }
end

function M.on_event(state: State, topic: string): boolean
	if topic ~= "fixture.tick" then
		return false
	end
	state.tick += 1
	return true
end

function M.render_bar(state: State): ViewNode
	return ui.button({ key = "private-tick-key", label = "Tick " .. state.tick, on_press = "check" })
end

function M.on_action() end

return M
