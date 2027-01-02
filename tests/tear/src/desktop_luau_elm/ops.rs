// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::Path;

use kylver_luau::desktop::{
    CorrelationId, DesktopClock, DesktopModuleBundle, DesktopScene, DesktopValue,
    DesktopWidgetInstance, MAX_LIVE_TIMERS, QueuedEvent, ReconciledSubscription,
};
use kylver_luau::{DesktopPermissionTable, ExtensionManifest, compile_desktop_permissions};

use super::DesktopLuauElmApp;
use super::scripts::{
    BASE_UNIX, CANDIDATE_V2_SCRIPT, CtxSpec, FAILING_CANDIDATE_SCRIPT, MODEL_SCRIPT, ModelKey,
    build_context, model_bool, model_f64, model_str,
};

type StepRes = Result<(), (String, String)>;

fn fail(name: &str, msg: impl Into<String>) -> StepRes {
    Err((name.to_owned(), msg.into()))
}

fn err_pair(name: &str, err: impl std::fmt::Display) -> (String, String) {
    (name.to_owned(), err.to_string())
}

pub(super) fn make_model_permissions() -> Result<DesktopPermissionTable, String> {
    let manifest_toml = r#"
id = "local.model"
name = "Model"
version = "1.0.0"
kinds = ["desktop"]
capabilities = ["ui", "clock", "timer", "system"]
[desktop]
api = 1
preferred_size = [120, 120]
min_size = [60, 60]
[permissions.services]
read = ["system.cpu"]
"#;
    let manifest = ExtensionManifest::from_toml_str(manifest_toml, Path::new("manifest.toml"))
        .map_err(|e| e.to_string())?;
    compile_desktop_permissions(&manifest).map_err(|e| e.to_string())
}

pub(super) fn make_model_instance() -> Result<DesktopWidgetInstance, String> {
    let perms = make_model_permissions()?;
    let bundle = DesktopModuleBundle::compile_from_source("local.model", MODEL_SCRIPT)
        .map_err(|e| e.to_string())?;
    let ctx = build_context(CtxSpec::dark(BASE_UNIX, "18:42:56"));
    let (inst, _) =
        DesktopWidgetInstance::mount_with_permissions("inst-1", (bundle, Some(perms)), ctx, 0)
            .map_err(|e| e.to_string())?;
    Ok(inst)
}

fn ensure_active(app: &mut DesktopLuauElmApp) {
    if app.inst.is_quarantined() {
        app.inst.clear_quarantine();
    }
}

fn activate_cmd(inst: &mut DesktopWidgetInstance, key: &str, tag: &str, now_ms: u64) -> StepRes {
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: key.to_owned(),
            tag: tag.to_owned(),
        },
        now_ms,
    )
    .map(|_| ())
    .map_err(|e| err_pair(tag, e))
}

fn active_shot_rev(inst: &DesktopWidgetInstance, key: &str) -> Result<u64, (String, String)> {
    inst.one_shots()
        .get(key)
        .map(|s| s.revision)
        .ok_or_else(|| err_pair("shot-missing", format!("one-shot '{key}' not scheduled")))
}

pub(super) fn check_common_invariants(app: &DesktopLuauElmApp) -> StepRes {
    let live = app.inst.live_timer_count();
    if live > MAX_LIVE_TIMERS {
        return fail(
            "timer-limit-exceeded",
            format!("live_timer_count {live} > {MAX_LIVE_TIMERS}"),
        );
    }
    if app.inst.generation() == 0 {
        return fail("invalid-generation", "generation dropped to 0");
    }
    Ok(())
}

pub(super) fn op_arm_and_replace_one_shot(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    activate_cmd(&mut app.inst, "cmd_arm_a", "ArmShotA", app.now_ms)?;
    let old_rev = active_shot_rev(&app.inst, "shot")?;

    app.now_ms += 100;
    activate_cmd(&mut app.inst, "cmd_arm_b", "ArmShotB", app.now_ms)?;
    let new_rev = active_shot_rev(&app.inst, "shot")?;
    if new_rev <= old_rev {
        return fail(
            "shot-rev-not-bumped",
            format!("new rev {new_rev} <= old rev {old_rev}"),
        );
    }

    let shots_before = model_f64(&app.inst, ModelKey::Shots);
    let stale = QueuedEvent::OneShot {
        key: "shot".to_owned(),
        revision: old_rev,
        tag: "ShotA".to_owned(),
    };
    app.inst
        .dispatch_event(stale, app.now_ms + 50)
        .map_err(|e| err_pair("stale-shot", e))?;
    if model_f64(&app.inst, ModelKey::Shots) != shots_before {
        return fail(
            "stale-oneshot-delivered",
            format!("replaced one-shot rev {old_rev} fired while active rev is {new_rev}"),
        );
    }
    Ok(())
}

pub(super) fn op_swap_after_cancel_at_limit(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    let mut inst = make_model_instance().map_err(|e| err_pair("swap-mount", e))?;
    activate_cmd(&mut inst, "cmd_fill7", "Fill7", app.now_ms)?;
    if inst.live_timer_count() != MAX_LIVE_TIMERS {
        return fail(
            "fill7-count",
            format!("expected 8 live timers, got {}", inst.live_timer_count()),
        );
    }

    app.now_ms += 50;
    activate_cmd(&mut inst, "cmd_swap", "SwapAfterCancel", app.now_ms)?;
    if !inst.one_shots().contains_key("s2") {
        return fail(
            "validated-oneshot-dropped",
            "After{s2} + Cancel{s1} at MAX_LIVE_TIMERS=8 dropped s2",
        );
    }
    if inst.one_shots().contains_key("s1") {
        return fail("cancel-failed", "s1 was not canceled");
    }
    Ok(())
}

pub(super) fn op_overflow_timer_limit(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    let before_model = app.inst.model().clone();
    let res = activate_cmd(&mut app.inst, "cmd_over", "OverflowTimers", app.now_ms);
    if res.is_ok() {
        return fail("timer-overflow-accepted", "9 live timers accepted");
    }
    if app.inst.model() != &before_model {
        return fail(
            "timer-overflow-mutated",
            "model changed after overflow rejection",
        );
    }
    app.inst.clear_quarantine();
    Ok(())
}

struct CounterSnap {
    ticks: Option<f64>,
    every: Option<f64>,
    frames: Option<f64>,
    reqs: Option<f64>,
}

impl CounterSnap {
    fn capture(inst: &DesktopWidgetInstance) -> Self {
        Self {
            ticks: model_f64(inst, ModelKey::Ticks),
            every: model_f64(inst, ModelKey::EveryCount),
            frames: model_f64(inst, ModelKey::Frames),
            reqs: model_f64(inst, ModelKey::ReqDone),
        }
    }

    fn matches(&self, other: &Self) -> bool {
        self.ticks == other.ticks
            && self.every == other.every
            && self.frames == other.frames
            && self.reqs == other.reqs
    }
}

fn stale_source_events(inst: &DesktopWidgetInstance, now_ms: u64) -> [QueuedEvent; 4] {
    [
        QueuedEvent::WallClockTick {
            key: "clk".to_owned(),
            revision: 0,
            clock: DesktopClock {
                unix_s: BASE_UNIX + 500,
                time: "00:00:00".to_owned(),
                weekday: "Fri".to_owned(),
                date: "1 Jan".to_owned(),
                timezone: Some("UTC".to_owned()),
            },
        },
        QueuedEvent::EveryTick {
            key: "poll".to_owned(),
            revision: 0,
            now_ms: now_ms + 2_000,
        },
        QueuedEvent::FrameSample {
            key: "anim".to_owned(),
            revision: 0,
            now_ms: now_ms + 2_000,
        },
        QueuedEvent::EffectResult {
            correlation: CorrelationId {
                id: inst.id().to_owned(),
                generation: inst.generation() + 99,
                key: "cpu_req".to_owned(),
                revision: 1,
            },
            ok: true,
            value: Some(DesktopValue::Number(7.0)),
            error: None,
        },
    ]
}

pub(super) fn op_stale_timer_and_request_races(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    let before = CounterSnap::capture(&app.inst);
    for ev in stale_source_events(&app.inst, app.now_ms) {
        app.inst
            .dispatch_event(ev, app.now_ms)
            .map_err(|e| err_pair("stale-ev", e))?;
    }
    if !before.matches(&CounterSnap::capture(&app.inst)) {
        return fail(
            "stale-delivery-applied",
            "stale revision or generation mutated model",
        );
    }
    Ok(())
}

pub(super) fn op_removed_node_and_change_guard(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    if model_bool(&app.inst, ModelKey::ShowBtn) == Some(true) {
        activate_cmd(&mut app.inst, "btn", "ToggleBtn", app.now_ms)?;
    }
    let activates_before = model_f64(&app.inst, ModelKey::Activates);
    let changes_before = model_f64(&app.inst, ModelKey::Changes);
    activate_cmd(&mut app.inst, "btn", "ToggleBtn", app.now_ms)?;
    let chg_removed = QueuedEvent::Change {
        node_key: "sld".to_owned(),
        tag: "Gain".to_owned(),
        include: Some("gain".to_owned()),
        value: DesktopValue::Number(0.9),
    };
    app.inst
        .dispatch_event(chg_removed, app.now_ms)
        .map_err(|e| err_pair("chg-removed", e))?;
    let counts_ok = model_f64(&app.inst, ModelKey::Activates) == activates_before
        && model_f64(&app.inst, ModelKey::Changes) == changes_before;
    if !counts_ok {
        return fail(
            "removed-node-handled",
            "removed button or slider accepted event",
        );
    }
    verify_change_tag_guard(app)
}

fn verify_change_tag_guard(app: &mut DesktopLuauElmApp) -> StepRes {
    let perms = make_model_permissions().map_err(|e| err_pair("re-mount-perms", e))?;
    let bundle = DesktopModuleBundle::compile_from_source("local.model", MODEL_SCRIPT)
        .map_err(|e| err_pair("re-mount-compile", e))?;
    app.inst
        .reload_candidate(bundle, Some(perms), app.now_ms)
        .map_err(|e| err_pair("re-mount-reload", e))?;
    let forged = QueuedEvent::Change {
        node_key: "sld".to_owned(),
        tag: "Gain".to_owned(),
        include: Some("tag".to_owned()),
        value: DesktopValue::String("Forged".to_owned()),
    };
    app.inst
        .dispatch_event(forged, app.now_ms)
        .map_err(|e| err_pair("chg-tag", e))?;
    if model_f64(&app.inst, ModelKey::Changes) != Some(0.0) {
        return fail(
            "change-tag-overwrite",
            "Change with include='tag' was accepted",
        );
    }
    Ok(())
}

fn timer_unchanged(before: &ReconciledSubscription, after: &ReconciledSubscription) -> bool {
    after.anchor_ms == before.anchor_ms
        && after.next_due_ms == before.next_due_ms
        && after.revision == before.revision
}

pub(super) fn op_theme_refresh_preserves_timers(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    let init_poll = app.inst.subscriptions()["poll"].clone();
    let next_rev = app.theme_rev + 1;
    app.theme_rev = next_rev;
    let next_ctx = build_context(CtxSpec {
        unix_s: app.inst.context().clock.unix_s,
        time: &app.inst.context().clock.time,
        tz: app
            .inst
            .context()
            .clock
            .timezone
            .as_deref()
            .unwrap_or("UTC"),
        rev: next_rev,
        light: next_rev.is_multiple_of(2),
    });
    app.inst
        .dispatch_event(
            QueuedEvent::ContextRefresh {
                context: Box::new(next_ctx),
            },
            app.now_ms,
        )
        .map_err(|e| err_pair("theme-refresh", e))?;
    if !timer_unchanged(&init_poll, &app.inst.subscriptions()["poll"]) {
        return fail(
            "theme-restarted-timer",
            "theme refresh restarted identical every timer",
        );
    }
    if model_str(&app.inst, ModelKey::ThemeRev).as_deref() != Some(&next_rev.to_string()) {
        return fail(
            "theme-ctx-not-delivered",
            "context_changed missed new theme revision",
        );
    }
    Ok(())
}

pub(super) fn op_calendar_dst_clock_jump(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    let rev = app.inst.subscriptions()["clk"].revision;
    let samples = [
        (BASE_UNIX - 3_600, "17:42:56", "UTC"),
        (BASE_UNIX + 7_200, "01:30:00", "America/New_York"),
        (BASE_UNIX + 10_800, "01:30:00", "America/New_York"),
    ];
    for (i, (unix_s, time, tz)) in samples.into_iter().enumerate() {
        app.now_ms += 1_000;
        app.inst
            .dispatch_event(
                QueuedEvent::WallClockTick {
                    key: "clk".to_owned(),
                    revision: rev,
                    clock: DesktopClock {
                        unix_s,
                        time: time.to_owned(),
                        weekday: "Sun".to_owned(),
                        date: "1 Nov".to_owned(),
                        timezone: Some(tz.to_owned()),
                    },
                },
                app.now_ms,
            )
            .map_err(|e| err_pair("dst-tick", e))?;
        if app.inst.context().clock.unix_s != unix_s {
            return fail("dst-unix-lost", format!("sample {i} lost distinct unix_s"));
        }
    }
    Ok(())
}

fn hide_and_verify_disarmed(app: &mut DesktopLuauElmApp, poll_rev: u64) -> StepRes {
    app.inst.set_visible(false, app.now_ms + 100, None);
    let model_hidden = app.inst.model().clone();
    app.inst
        .dispatch_event(
            QueuedEvent::EveryTick {
                key: "poll".to_owned(),
                revision: poll_rev,
                now_ms: app.now_ms + 10_000,
            },
            app.now_ms + 10_000,
        )
        .map_err(|e| err_pair("sr-hidden-every", e))?;
    if app.inst.model() != &model_hidden {
        return fail("hidden-every-delivered", "every tick fired while hidden");
    }
    Ok(())
}

fn resume_and_verify_recovery(app: &mut DesktopLuauElmApp, anim_rev: u64) -> StepRes {
    app.now_ms += 60_000;
    let fresh_clk = DesktopClock {
        unix_s: BASE_UNIX + 60,
        time: "18:43:56".to_owned(),
        weekday: "Fri".to_owned(),
        date: "1 Jan".to_owned(),
        timezone: Some("UTC".to_owned()),
    };
    app.inst.set_visible(true, app.now_ms, Some(fresh_clk));
    if !app.inst.take_snap_pending() {
        return fail(
            "resume-no-snap",
            "stale transitions not flagged to snap on resume",
        );
    }
    let shots_before = model_f64(&app.inst, ModelKey::Shots).unwrap_or(0.0);
    while let Some(res) = app.inst.drain_next(app.now_ms) {
        res.map_err(|e| err_pair("sr-drain", e))?;
    }
    let shots_after = model_f64(&app.inst, ModelKey::Shots).unwrap_or(0.0);
    if (shots_after - (shots_before + 1.0)).abs() > 1e-6 {
        return fail(
            "resume-oneshot-count",
            format!("expected +1 one-shot on resume, got {shots_before} -> {shots_after}"),
        );
    }
    app.inst
        .dispatch_event(
            QueuedEvent::FrameSample {
                key: "anim".to_owned(),
                revision: anim_rev,
                now_ms: app.now_ms + 50,
            },
            app.now_ms + 50,
        )
        .map_err(|e| err_pair("sr-frame-resume", e))?;
    if model_f64(&app.inst, ModelKey::LastDt) != Some(0.0) {
        return fail(
            "resume-frame-debt",
            "first frame after resume did not reset dt_ms to 0",
        );
    }
    Ok(())
}

pub(super) fn op_suspend_resume(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    activate_cmd(&mut app.inst, "cmd_arm_a", "ArmShotA", app.now_ms)?;
    let anim_rev = app.inst.subscriptions()["anim"].revision;
    let poll_rev = app.inst.subscriptions()["poll"].revision;
    app.inst
        .dispatch_event(
            QueuedEvent::FrameSample {
                key: "anim".to_owned(),
                revision: anim_rev,
                now_ms: app.now_ms + 50,
            },
            app.now_ms + 50,
        )
        .map_err(|e| err_pair("sr-frame1", e))?;
    hide_and_verify_disarmed(app, poll_rev)?;
    resume_and_verify_recovery(app, anim_rev)
}

pub(super) fn op_fault_quarantine_window(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    let base = app.now_ms + 1_000;
    for offset in [0u64, 15_000, 30_001] {
        let _ = activate_cmd(&mut app.inst, "cmd_fail", "Fail", base + offset);
    }
    if app.inst.is_quarantined() {
        return fail(
            "premature-quarantine",
            "faults outside 30s window quarantined instance",
        );
    }
    app.inst.clear_quarantine();
    let wbase = base + 100_000;
    for offset in [0u64, 15_000, 30_000] {
        let _ = activate_cmd(&mut app.inst, "cmd_fail", "Fail", wbase + offset);
    }
    if !app.inst.is_quarantined() {
        return fail(
            "missed-quarantine",
            "3 faults within 30s did not quarantine instance",
        );
    }
    app.now_ms = wbase + 31_000;
    app.inst.clear_quarantine();
    Ok(())
}

struct LiveSnapshot {
    generation: u64,
    model: DesktopValue,
    subs: BTreeMap<String, ReconciledSubscription>,
    scene: DesktopScene,
}

impl LiveSnapshot {
    fn capture(inst: &DesktopWidgetInstance) -> Self {
        Self {
            generation: inst.generation(),
            model: inst.model().clone(),
            subs: inst.subscriptions().clone(),
            scene: inst.scene().clone(),
        }
    }

    fn matches(&self, inst: &DesktopWidgetInstance) -> bool {
        inst.generation() == self.generation
            && inst.model() == &self.model
            && inst.subscriptions() == &self.subs
            && inst.scene() == &self.scene
    }
}

pub(super) fn op_hot_reload_atomic(app: &mut DesktopLuauElmApp) -> StepRes {
    ensure_active(app);
    let before = LiveSnapshot::capture(&app.inst);
    let bad = DesktopModuleBundle::compile_from_source("local.model", FAILING_CANDIDATE_SCRIPT)
        .map_err(|e| err_pair("bad-cand-compile", e))?;
    if app.inst.reload_candidate(bad, None, app.now_ms).is_ok() {
        return fail(
            "bad-reload-accepted",
            "failing candidate generation was accepted",
        );
    }
    if !before.matches(&app.inst) {
        return fail(
            "bad-reload-mutated",
            "failing reload mutated live instance state",
        );
    }
    let v2 = DesktopModuleBundle::compile_from_source("local.model", CANDIDATE_V2_SCRIPT)
        .map_err(|e| err_pair("v2-compile", e))?;
    let out = app
        .inst
        .reload_candidate(v2, None, app.now_ms)
        .map_err(|e| err_pair("v2-reload", e))?;
    if out.generation != before.generation + 1 || !out.emitted_effects.is_empty() {
        return fail(
            "v2-reload-bad-out",
            "valid reload bumped generation wrongly or leaked effects",
        );
    }
    if !app.inst.one_shots().contains_key("v2_shot") {
        return fail(
            "v2-shot-missing",
            "valid reload missed candidate init one-shot",
        );
    }
    app.inst = make_model_instance().map_err(|e| err_pair("restore-model", e))?;
    Ok(())
}
