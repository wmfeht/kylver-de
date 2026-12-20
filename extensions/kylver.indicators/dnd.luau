--!strict
-- SPDX-License-Identifier: MIT

-- kylver.indicators/dnd.luau
-- Revealable Do Not Disturb indicator wired to native `shell.notifications`.

export type RenderCtx = {
	vertical: boolean,
	reduce_motion: boolean,
}

export type SubState = {
	active: boolean,
}

local M = {
	id = "dnd",
	glyph = "󰂛",
	urgent = false,
	reveal_when_inactive = true,
	clickable = true,
}

local function extract_dnd(val: any): boolean?
	if type(val) == "boolean" then
		return val
	end
	if type(val) == "table" then
		if type(val.dnd) == "boolean" then
			return val.dnd
		end
		if type(val.enabled) == "boolean" then
			return val.enabled
		end
	end
	return nil
end

function M.init(): SubState
	local sub: SubState = {
		active = false,
	}
	pcall(shell.notifications.on_change, nil)
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local ok, res: any = pcall(shell.notifications.is_dnd)
	if ok then
		local dnd = extract_dnd(res)
		if dnd ~= nil then
			sub.active = dnd
			return
		end
	end
	sub.active = false
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number, _render_ctx: RenderCtx): ViewNode
	local payload: JsonObject = { id = M.id }
	return ui.bar_icon_button({
		key = "indicator.dnd",
		glyph = M.glyph,
		slot = "status",
		active = sub.active,
		opacity = opacity,
		tooltip = if sub.active then "Do Not Disturb: On" else "Do Not Disturb: Off",
		on_press = ui.action("indicator_click", payload),
	})
end

function M.on_click(sub: SubState)
	local ok, res: any = pcall(shell.notifications.toggle_dnd)
	if ok then
		local dnd = extract_dnd(res)
		if dnd ~= nil then
			sub.active = dnd
		else
			M.refresh(sub)
		end
	end
end

function M.on_event(sub: SubState, topic: string, payload: any): boolean
	if topic ~= "notifications.changed" then
		return false
	end
	local prev = sub.active
	local dnd = extract_dnd(payload)
	if dnd ~= nil then
		sub.active = dnd
	else
		M.refresh(sub)
	end
	return sub.active ~= prev
end

function M.on_ipc(sub: SubState, action: string, _args: { JsonValue }): JsonValue
	if action == "toggle" then
		M.on_click(sub)
	elseif action == "on" or action == "enable" then
		local ok, res: any = pcall(shell.notifications.set_dnd, true)
		if ok then
			local dnd = extract_dnd(res)
			sub.active = if dnd ~= nil then dnd else true
		end
	elseif action == "off" or action == "disable" then
		local ok, res: any = pcall(shell.notifications.set_dnd, false)
		if ok then
			local dnd = extract_dnd(res)
			sub.active = if dnd ~= nil then dnd else false
		end
	elseif action == "refresh" then
		M.refresh(sub)
	elseif action ~= "status" then
		local err: JsonObject = {
			ok = false,
			error = "unknown dnd action: " .. tostring(action),
		}
		return err
	end
	local out: JsonObject = {
		ok = true,
		dnd = sub.active,
		active = sub.active,
	}
	return out
end

return M
