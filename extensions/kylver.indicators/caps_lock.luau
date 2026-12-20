--!strict
-- SPDX-License-Identifier: MIT

-- kylver.indicators/caps_lock.luau
-- Transient Caps Lock alert pill wired to `shell.compositor` `keyboard_locks.caps_lock`
-- (with `xkb.caps_lock` fallback). Never revealable when inactive; non-clickable.

export type RenderCtx = {
	vertical: boolean,
	reduce_motion: boolean,
}

export type SubState = {
	active: boolean,
}

local M = {
	id = "caps_lock",
	glyph = "󰪛",
	urgent = true,
	reveal_when_inactive = false,
	clickable = false,
}

local function extract_caps_lock(val: any): boolean?
	if type(val) == "boolean" then
		return val
	end
	if type(val) == "table" then
		if type(val.keyboard_locks) == "table" and type(val.keyboard_locks.caps_lock) == "boolean" then
			return val.keyboard_locks.caps_lock
		end
		if type(val.xkb) == "table" and type(val.xkb.caps_lock) == "boolean" then
			return val.xkb.caps_lock
		end
		if type(val.caps_lock) == "boolean" then
			return val.caps_lock
		end
	end
	return nil
end

function M.init(): SubState
	local sub: SubState = {
		active = false,
	}
	pcall(shell.compositor.on_change, nil)
	M.refresh(sub)
	return sub
end

function M.refresh(sub: SubState)
	local ok, snap: any = pcall(shell.compositor.snapshot)
	if ok then
		local caps = extract_caps_lock(snap)
		if caps ~= nil then
			sub.active = caps
			return
		end
	end
	sub.active = false
end

function M.is_active(sub: SubState): boolean
	return sub.active
end

function M.render(sub: SubState, opacity: number, render_ctx: RenderCtx): ViewNode
	return ui.bar_icon_button({
		key = "indicator.caps_lock",
		glyph = M.glyph,
		label = if render_ctx.vertical then nil else "CAPS",
		slot = "status",
		active = sub.active,
		color = "urgent",
		opacity = opacity,
		tooltip = "Caps Lock: On",
	})
end

function M.on_event(sub: SubState, topic: string, payload: any): boolean
	if topic ~= "compositor.changed" then
		return false
	end
	local prev = sub.active
	if payload == nil then
		M.refresh(sub)
		return sub.active ~= prev
	end
	local caps = extract_caps_lock(payload)
	if caps ~= nil then
		sub.active = caps
		return sub.active ~= prev
	end
	return false
end

function M.on_ipc(sub: SubState, action: string, _args: { JsonValue }): JsonValue
	if action == "refresh" then
		M.refresh(sub)
	elseif action ~= "status" then
		local err: JsonObject = {
			ok = false,
			error = "caps_lock indicator is read-only: " .. tostring(action),
		}
		return err
	end
	local out: JsonObject = {
		ok = true,
		caps_lock = sub.active,
		active = sub.active,
	}
	return out
end

return M
