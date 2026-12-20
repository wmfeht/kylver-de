// SPDX-License-Identifier: MIT

pub(super) const REFERENCE_CACHE: &str = r#"
local prev_ctx = nil
local prev_defaults = nil
local M = {}

local function record(ctx)
    local same_ctx = (ctx == prev_ctx)
    local same_defaults = (ctx.defaults == prev_defaults)
    prev_ctx = ctx
    prev_defaults = ctx.defaults
    return same_ctx, same_defaults
end

function M.init_workspace(ctx)
    local same_ctx, same_defaults = record(ctx)
    return {
        init_same_ctx = same_ctx,
        init_same_defaults = same_defaults,
        last_same_ctx = false,
        last_same_defaults = false,
        event_hits = 0,
        command_hits = 0,
        overview_hits = 0,
        compute_hits = 0,
        defaults_hits = 0,
    }
end

function M.on_event(state, _event, ctx)
    local same_ctx, same_defaults = record(ctx)
    state.last_same_ctx = same_ctx
    state.last_same_defaults = same_defaults
    if same_ctx then state.event_hits += 1 end
    if same_defaults then state.defaults_hits += 1 end
    return state, { handled = true }
end

function M.on_command(state, _command, _args, ctx)
    local same_ctx, same_defaults = record(ctx)
    state.last_same_ctx = same_ctx
    state.last_same_defaults = same_defaults
    if same_ctx then state.command_hits += 1 end
    if same_defaults then state.defaults_hits += 1 end
    return state, { handled = true }
end

function M.overview_order(state, ctx)
    local same_ctx, same_defaults = record(ctx)
    state.last_same_ctx = same_ctx
    state.last_same_defaults = same_defaults
    if same_ctx then state.overview_hits += 1 end
    if same_defaults then state.defaults_hits += 1 end
    local ids = {}
    for i = 1, #ctx.windows do
        ids[i] = ctx.windows[i].id
    end
    return ids
end

function M.compute(ctx, state)
    local same_ctx, same_defaults = record(ctx)
    state.last_same_ctx = same_ctx
    state.last_same_defaults = same_defaults
    if same_ctx then state.compute_hits += 1 end
    if same_defaults then state.defaults_hits += 1 end
    local out = {}
    for i, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = {
                x = if same_ctx then 1 else 0,
                y = if same_defaults then 1 else 0,
                width = 400 + i * 10,
                height = 300 + ctx.defaults.extra_height,
            },
            z_index = state.compute_hits * 100 + state.event_hits * 10 + state.command_hits + state.overview_hits,
        }
    end
    return out
end

return M
"#;

pub(super) const INPUT_CACHE: &str = r#"
local prev_ctx = nil
local prev_defaults = nil
local M = {}

function M.compute(ctx)
    local same_ctx = (ctx == prev_ctx)
    local same_defaults = (ctx.defaults == prev_defaults)
    prev_ctx = ctx
    prev_defaults = ctx.defaults

    local w1 = ctx.windows[1]
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = {
                x = if same_ctx then 1 else 0,
                y = if same_defaults then 1 else 0,
                width = ctx.output.width,
                height = w1.committed.height,
            },
            z_index = #ctx.windows * 1000
                + ctx.workspace * 100
                + ctx.gaps.outer
                + ctx.gaps.inner
                + ctx.gaps.top_inset
                + #w1.title
                + #w1.app_id
                + (if w1.focused then 1 else 0)
                + (if w1.floating then 2 else 0)
                + (if w1.fullscreen then 4 else 0)
                + (ctx.focused_id or 0),
            scale = math.clamp(ctx.master_ratio + w1.weight * 0.1, 0.05, 4.0),
        }
    end
    return out
end

return M
"#;

pub(super) const READONLY: &str = r#"
local M = {}

function M.on_command(_state, command, _args, ctx)
    if command == "ctx" then
        ctx.master_ratio = 0.99
    elseif command == "output" then
        ctx.output.width = 1
    elseif command == "gaps" then
        ctx.gaps.inner = 999
    elseif command == "windows" then
        ctx.windows[3] = {}
    elseif command == "window_entry" then
        ctx.windows[1].weight = 99
    elseif command == "committed" then
        ctx.windows[1].committed.width = 1
    elseif command == "defaults" then
        ctx.defaults.preset = "mutated"
    end
    return nil, { handled = true }
end

function M.compute(ctx)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = {
                x = ctx.gaps.inner,
                y = ctx.defaults.value,
                width = ctx.output.width,
                height = w.committed.height,
            },
        }
    end
    return out
end

return M
"#;

pub(super) const STATELESS: &str = r#"
local M = {}

function M.compute(ctx)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = { x = 0, y = 0, width = ctx.output.width, height = ctx.output.height },
        }
    end
    return out
end

return M
"#;

pub(super) const NORMALIZATION: &str = r#"
local M = {}

function M.init_workspace(ctx)
    return { workspace = ctx.workspace, count = 0 }
end

function M.on_event(state, _event, _ctx)
    state.count += 1
    return state, { handled = true }
end

function M.compute(ctx, state)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = { x = state.count, y = 0, width = 400, height = 300 },
        }
    end
    return out
end

return M
"#;

pub(super) const GRID: &str = r#"
local M = {}

function M.init_workspace(_ctx)
    return { tag = 42 }
end

function M.compute(ctx, _state)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = { rect = { x = 0, y = 0, width = 800, height = 600 } }
    end
    return out
end

function M.compute_overview(state, ctx)
    if #ctx.items == 0 then
        return nil
    end
    assert(ctx.workspace == 1, "expected workspace 1")
    assert(ctx.output.width == 1600 and ctx.output.height == 900, "output size mismatch")
    assert(ctx.top_inset == 32, "top_inset mismatch")
    assert(ctx.top_hud_inset == 56, "top_hud_inset mismatch")
    assert(ctx.defaults.cols == 2, "defaults mismatch")
    assert(state ~= nil and state.tag == 42, "workspace state missing")

    local poses = {}
    for idx, item in ipairs(ctx.items) do
        poses[item.id] = {
            rect = {
                x = (idx - 1) * 500 + 40,
                y = ctx.top_inset + ctx.top_hud_inset + 20,
                width = item.width,
                height = item.height,
            },
            scale = if item.selected then 0.55 else 0.45,
            opacity = if item.selected then 1.0 else 0.85,
            z_index = if item.selected then 50 else 10 + idx,
        }
    end
    return {
        poses = poses,
        camera_x = 12.5,
    }
end

return M
"#;

pub(super) fn invalid_pose(x: &str, scale: &str) -> String {
    format!(
        r#"
local M = {{}}
function M.compute(ctx)
    local out = {{}}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = {{ rect = {{ x = 0, y = 0, width = 800, height = 600 }} }}
    end
    return out
end
function M.compute_overview(_state, ctx)
    local poses = {{}}
    for _, item in ipairs(ctx.items) do
        poses[item.id] = {{
            rect = {{ x = {x}, y = 100, width = item.width, height = item.height }},
            scale = {scale},
        }}
    end
    return {{ poses = poses }}
end
return M
"#
    )
}
