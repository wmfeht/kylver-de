// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_luau::desktop::{
    DesktopClock, DesktopContext, DesktopThemeSnapshot, DesktopValue, DesktopWidgetInstance,
};
use kylver_tokens::{SemanticTokens, ThemeSnapshot};

pub(super) const BASE_UNIX: i64 = 1_798_828_976;

pub(super) struct CtxSpec<'a> {
    pub(super) unix_s: i64,
    pub(super) time: &'a str,
    pub(super) tz: &'a str,
    pub(super) rev: u64,
    pub(super) light: bool,
}

impl<'a> CtxSpec<'a> {
    pub(super) const fn dark(unix_s: i64, time: &'a str) -> Self {
        Self {
            unix_s,
            time,
            tz: "UTC",
            rev: 1,
            light: false,
        }
    }
}

pub(super) const STATEFUL_REPLAY_SCRIPT: &str = r##"
local upvalue_counter = 0

local function init(ctx)
    upvalue_counter = upvalue_counter + 1
    return {
        clock = ctx.clock,
        calm = false,
        upvalue = upvalue_counter,
        theme_rev = ctx.theme.revision,
    }, {}
end

local function subscriptions(_m, _ctx)
    return {
        { kind = "wall_clock", key = "seconds", step_ms = 1000, tag = "Tick" },
    }
end

local function update(m, msg, ctx)
    upvalue_counter = upvalue_counter + 1
    if msg.tag == "Tick" then
        return {
            clock = msg.clock,
            calm = m.calm,
            upvalue = upvalue_counter,
            theme_rev = ctx.theme.revision,
        }, {}
    end
    return {
        clock = m.clock,
        calm = not m.calm,
        upvalue = upvalue_counter,
        theme_rev = ctx.theme.revision,
    }, {}
end

local function view(m, ctx)
    local phase = (m.clock.unix_s % 8) * math.pi / 4
    local live = ctx.theme.motion.animations_enabled and not m.calm
    local x = if live then 0.5 + 0.18 * math.cos(phase) else 0.5
    local y = if live then 0.5 + 0.18 * math.sin(phase) else 0.5
    return {
        kind = "scene", key = "root", box = { 0, 0, 320, 320 },
        children = {
            {
                kind = "circle", key = "sea", cx = 160, cy = 160, r = 160,
                opacity = if m.calm then 0.35 else 1.0,
                fill = {
                    kind = "mesh", rows = 3, cols = 3,
                    points = {
                        { x = 0, y = 0, color = ctx.theme.text.accent },
                        { x = x, y = 0, color = ctx.theme.surface.accent },
                        { x = 1, y = 0, color = "#9877fd" },
                        { x = 0, y = y, color = ctx.theme.surface.accent },
                        { x = x, y = y, color = ctx.theme.text.accent },
                        { x = 1, y = y, color = "#9877fd" },
                        { x = 0, y = 1, color = "#9877fdb3" },
                        { x = x, y = 1, color = "#ffae97" },
                        { x = 1, y = 1, color = "#ffae9740" },
                    },
                },
                tween = { fields = { "fill.points", "opacity" }, ms = 900, ease = "linear" },
            },
            {
                kind = "text", key = "time", x = 160, y = 158,
                text = m.clock.time, color = ctx.theme.text.strong,
                font = ctx.theme.typography.mono,
                size = 24 * ctx.theme.typography.font_scale,
            },
            {
                kind = "button", key = "mode", box = { 76, 76, 168, 168 },
                label = "Calm", pressed = m.calm, on_activate = { tag = "Toggle" },
            },
        },
    }
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;

pub(super) const STATIC_THEME_SCRIPT: &str = r##"
local function init(ctx)
    local ok1 = pcall(function() ctx.theme.name = "mutated" end)
    local ok2 = pcall(function() ctx.theme.surface.base = "#000000ff" end)
    local ok3 = pcall(function() ctx.theme.text.accent = "#000000ff" end)
    local ok4 = pcall(function() ctx.theme.border.subtle = "#000000ff" end)
    local ok5 = pcall(function() ctx.theme.typography.sans = "Evil" end)
    local ok6 = pcall(function() ctx.theme.space.md = 99 end)
    local ok7 = pcall(function() ctx.theme.radius.md = 99 end)
    local ok8 = pcall(function() ctx.theme.motion.animations_enabled = false end)
    local ok9 = pcall(function() ctx.theme.transparency.enabled = false end)
    local ok10 = pcall(function() ctx.theme.effects.shadow_enabled = false end)
    assert(not (ok1 or ok2 or ok3 or ok4 or ok5 or ok6 or ok7 or ok8 or ok9 or ok10),
        "nested ctx.theme tables must be immutable")
    return { init_calls = 1 }, {}
end

local function subscriptions(_m, _ctx)
    return {}
end

local function update(m, _msg, ctx)
    local ok = pcall(function() ctx.theme.surface.accent = "#123456ff" end)
    assert(not ok, "ctx.theme must stay immutable in update")
    return m, {}
end

local function view(_m, ctx)
    return {
        kind = "scene", key = "root", box = { 0, 0, 120, 60 },
        children = {
            { kind = "rect", key = "bg", box = { 0, 0, 120, 60 }, fill = ctx.theme.surface.base },
            { kind = "text", key = "lbl", x = 10, y = 20, text = ctx.theme.name, color = ctx.theme.text.strong },
        },
    }
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;

pub(super) const MODEL_SCRIPT: &str = r##"
local function copy_model(m)
    return {
        ticks = m.ticks,
        every_count = m.every_count,
        missed = m.missed,
        frames = m.frames,
        last_dt = m.last_dt,
        shots = m.shots,
        last_shot = m.last_shot,
        ctx_events = m.ctx_events,
        theme_rev = m.theme_rev,
        activates = m.activates,
        changes = m.changes,
        last_gain = m.last_gain,
        req_done = m.req_done,
        show_btn = m.show_btn,
        timer_count = m.timer_count,
        extra_shot = m.extra_shot,
    }
end

local function init(ctx)
    return {
        ticks = 0,
        every_count = 0,
        missed = -1,
        frames = 0,
        last_dt = -1,
        shots = 0,
        last_shot = "",
        ctx_events = 0,
        theme_rev = ctx.theme.revision,
        activates = 0,
        changes = 0,
        last_gain = 0.5,
        req_done = 0,
        show_btn = true,
        timer_count = 2,
        extra_shot = false,
    }, {}
end

local function subscriptions(m, _ctx)
    local subs = {
        { kind = "wall_clock", key = "clk", step_ms = 1000, tag = "Tick" },
        { kind = "every", key = "poll", interval_ms = 1000, tag = "Poll" },
        { kind = "frames", key = "anim", max_hz = 30, purpose = "decorative", tag = "Frame" },
        { kind = "context_changed", key = "ctx", fields = { "theme", "timezone" }, tag = "CtxChanged" },
    }
    for i = 3, m.timer_count do
        table.insert(subs, {
            kind = "every",
            key = "t" .. tostring(i),
            interval_ms = 5000,
            tag = "ExtraTick",
        })
    end
    return subs
end

local function update(m, msg, ctx)
    local next = copy_model(m)
    if msg.tag == "Tick" then
        next.ticks = next.ticks + 1
        return next, {}
    elseif msg.tag == "Poll" then
        next.every_count = next.every_count + 1
        next.missed = msg.missed
        return next, {}
    elseif msg.tag == "Frame" then
        next.frames = next.frames + 1
        next.last_dt = msg.dt_ms
        return next, {}
    elseif msg.tag == "CtxChanged" then
        next.ctx_events = next.ctx_events + 1
        next.theme_rev = ctx.theme.revision
        return next, {}
    elseif msg.tag == "ShotA" or msg.tag == "ShotB" or msg.tag == "ShotSwap" then
        next.shots = next.shots + 1
        next.last_shot = msg.tag
        return next, {}
    elseif msg.tag == "ToggleBtn" then
        next.show_btn = not next.show_btn
        next.activates = next.activates + 1
        return next, {}
    elseif msg.tag == "Gain" then
        next.changes = next.changes + 1
        next.last_gain = msg.gain
        return next, {}
    elseif msg.tag == "Loaded" then
        next.req_done = next.req_done + 1
        return next, {}
    elseif msg.tag == "ArmShotA" then
        return next, { { kind = "after", key = "shot", delay_ms = 500, tag = "ShotA" } }
    elseif msg.tag == "ArmShotB" then
        return next, { { kind = "after", key = "shot", delay_ms = 500, tag = "ShotB" } }
    elseif msg.tag == "CancelShot" then
        return next, { { kind = "cancel", key = "shot" } }
    elseif msg.tag == "Fill7" then
        next.timer_count = 7
        return next, {
            { kind = "cancel", key = "shot" },
            { kind = "cancel", key = "s2" },
            { kind = "after", key = "s1", delay_ms = 500, tag = "ShotA" },
        }
    elseif msg.tag == "SwapAfterCancel" then
        next.extra_shot = true
        return next, {
            { kind = "after", key = "s2", delay_ms = 500, tag = "ShotSwap" },
            { kind = "cancel", key = "s1" },
        }
    elseif msg.tag == "OverflowTimers" then
        next.timer_count = 8
        return next, { { kind = "after", key = "s_over", delay_ms = 500, tag = "ShotA" } }
    elseif msg.tag == "StartReq" then
        return next, { { kind = "request", key = "cpu_req", source = "system.cpu", tag = "Loaded" } }
    elseif msg.tag == "Fail" then
        error("forced fault")
    end
    return next, {}
end

local function view(m, ctx)
    local children = {
        { kind = "text", key = "hdr", x = 8, y = 12, text = ctx.clock.time, color = ctx.theme.text.strong },
    }
    if m.show_btn then
        table.insert(children, {
            kind = "button", key = "btn", box = { 0, 0, 40, 24 },
            label = "Btn", on_activate = { tag = "ToggleBtn" },
        })
        table.insert(children, {
            kind = "slider", key = "sld", box = { 0, 26, 60, 20 },
            label = "Gain", min = 0, max = 1, value = m.last_gain,
            on_change = { tag = "Gain", include = "gain" },
        })
    end
    local cmds = {
        { "cmd_arm_a", "ArmShotA" },
        { "cmd_arm_b", "ArmShotB" },
        { "cmd_cancel", "CancelShot" },
        { "cmd_fill7", "Fill7" },
        { "cmd_swap", "SwapAfterCancel" },
        { "cmd_over", "OverflowTimers" },
        { "cmd_req", "StartReq" },
        { "cmd_fail", "Fail" },
    }
    for i, pair in ipairs(cmds) do
        table.insert(children, {
            kind = "button", key = pair[1],
            box = { 64, (i - 1) * 10, 20, 8 },
            label = pair[2], on_activate = { tag = pair[2] },
        })
    end
    return {
        kind = "scene", key = "root", box = { 0, 0, 120, 120 },
        children = children,
    }
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;

pub(super) const CANDIDATE_V2_SCRIPT: &str = r##"
local function init(ctx)
    return { version = 2, theme_rev = ctx.theme.revision }, {
        { kind = "after", key = "v2_shot", delay_ms = 250, tag = "V2Ready" },
    }
end

local function subscriptions()
    return {
        { kind = "wall_clock", key = "clk", step_ms = 60000, tag = "Tick" },
    }
end

local function update(m, _msg, _ctx)
    return m, {}
end

local function view(_m, ctx)
    return {
        kind = "scene", key = "root", box = { 0, 0, 120, 120 },
        children = {
            { kind = "text", key = "v2", x = 10, y = 10, text = "v2", color = ctx.theme.text.accent },
        },
    }
end

return { init = init, subscriptions = subscriptions, update = update, view = view }
"##;

pub(super) const FAILING_CANDIDATE_SCRIPT: &str = r#"
local function init()
    error("bad candidate init")
end
local function subscriptions() return {} end
local function update(m) return m, {} end
local function view() return { kind = "scene", key = "root", box = { 0, 0, 10, 10 }, children = {} } end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;

pub(super) struct PermProbe<'a> {
    pub(super) effects: &'a str,
    pub(super) subs: &'a str,
}

pub(super) fn perm_denied_script(probe: PermProbe<'_>) -> String {
    format!(
        r#"
local function init() return {{}}, {{ {} }} end
local function subscriptions() return {{ {} }} end
local function update(m) return m, {{}} end
local function view() return {{ kind = "scene", key = "root", box = {{ 0, 0, 10, 10 }}, children = {{}} }} end
return {{ init = init, subscriptions = subscriptions, update = update, view = view }}
"#,
        probe.effects, probe.subs
    )
}

pub(super) const FAILING_UPDATE_SCRIPT: &str = r#"
local function init()
    return { ok = true }, {}
end
local function subscriptions()
    return {
        { kind = "wall_clock", key = "clk", step_ms = 1000, tag = "Clk" },
        { kind = "every", key = "poll", interval_ms = 1000, tag = "Poll" },
        { kind = "frames", key = "anim", max_hz = 30, purpose = "decorative", tag = "Frame" },
    }
end
local function update(m, msg)
    if msg.tag == "StartReq" then
        return m, { { kind = "request", key = "r1", source = "system.cpu", tag = "ReqDone" } }
    end
    error("atomic rollback test failure")
end
local function view()
    return {
        kind = "scene", key = "root", box = { 0, 0, 100, 100 },
        children = {
            { kind = "button", key = "req", box = { 0, 0, 40, 20 }, label = "Req", on_activate = { tag = "StartReq" } },
        },
    }
end
return { init = init, subscriptions = subscriptions, update = update, view = view }
"#;

pub(super) fn build_context(spec: CtxSpec<'_>) -> DesktopContext {
    let mut tokens = SemanticTokens::dark_default();
    tokens.is_light = spec.light;
    tokens.name = if spec.light {
        "Light Test"
    } else {
        "Dark Test"
    }
    .to_owned();
    tokens.typography.sans = if spec.light {
        "Inter"
    } else {
        "FiraCode Nerd Font"
    }
    .to_owned();
    tokens.typography.mono = "FiraCode Nerd Font".to_owned();
    tokens.typography.base_size = 12.0;
    tokens.motion.animations_enabled = true;
    let snap = ThemeSnapshot {
        tokens,
        revision: spec.rev,
        active_preset: if spec.light {
            "light-test"
        } else {
            "dark-test"
        }
        .to_owned(),
        wallpaper_config: Default::default(),
    };
    DesktopContext {
        clock: DesktopClock {
            unix_s: spec.unix_s,
            time: spec.time.to_owned(),
            weekday: "Fri".to_owned(),
            date: "1 Jan".to_owned(),
            timezone: Some(spec.tz.to_owned()),
        },
        theme: DesktopThemeSnapshot::from_snapshot(&snap),
        settings: BTreeMap::new(),
        bounds: [0.0, 0.0, 320.0, 320.0],
        scale: 1.0,
        locale: "en-US".to_owned(),
        permissions: BTreeMap::new(),
        snapshots: BTreeMap::new(),
    }
}

#[derive(Clone, Copy)]
pub(super) enum ModelKey {
    Upvalue,
    InitCalls,
    Shots,
    Activates,
    Changes,
    ThemeRev,
    ShowBtn,
    LastDt,
    Ticks,
    EveryCount,
    Frames,
    ReqDone,
}

impl ModelKey {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Upvalue => "upvalue",
            Self::InitCalls => "init_calls",
            Self::Shots => "shots",
            Self::Activates => "activates",
            Self::Changes => "changes",
            Self::ThemeRev => "theme_rev",
            Self::ShowBtn => "show_btn",
            Self::LastDt => "last_dt",
            Self::Ticks => "ticks",
            Self::EveryCount => "every_count",
            Self::Frames => "frames",
            Self::ReqDone => "req_done",
        }
    }
}

pub(super) fn model_field(inst: &DesktopWidgetInstance, key: ModelKey) -> Option<DesktopValue> {
    inst.model()
        .as_record()
        .and_then(|m| m.get(key.as_str()))
        .cloned()
}

pub(super) fn model_f64(inst: &DesktopWidgetInstance, key: ModelKey) -> Option<f64> {
    model_field(inst, key).and_then(|v| v.as_f64())
}

pub(super) fn model_str(inst: &DesktopWidgetInstance, key: ModelKey) -> Option<String> {
    model_field(inst, key).and_then(|v| v.as_str().map(str::to_owned))
}

pub(super) fn model_bool(inst: &DesktopWidgetInstance, key: ModelKey) -> Option<bool> {
    model_field(inst, key).and_then(|v| v.as_bool())
}
